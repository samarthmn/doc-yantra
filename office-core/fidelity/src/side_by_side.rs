//! `fidelity side-by-side` (DK-26): one image per page with the engine's
//! page next to a reference page at the same scale, labelled with the file
//! name, the area and the reference kind, plus contact sheets per area.
//!
//! A reference is an Office export ("Office") or a LibreOffice render
//! ("LibreOffice, not Office"), which only stands in for Office. The images
//! are a visual aid for a person or an agent; nothing is scored.
//!
//! The engine converts each file with the failure list's offline fonts (see
//! `tests/failure-list/convert-one.cjs`), so nothing is downloaded. Labels
//! are drawn by pdfium from a small PDF in the standard Helvetica faces.

use anyhow::{Context, Result, bail};
use fast_image_resize::{
    FilterType as FastFilter, PixelType, ResizeAlg, ResizeOptions, Resizer, images::Image,
};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::{ExtendedColorType, ImageEncoder, Rgb, RgbImage};
use lopdf::content::{Content, Operation};
use lopdf::{Document, Object, Stream, StringFormat, dictionary};
use office_core::{ConvertOptions, OfficeError, OfficeFormat};
use pdf_core::fonts::StandardFont;
use pdf_core::raster::{RenderOptions, render_page};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Pixels per PDF point for both pages of an image (108 dpi).
pub(crate) const DEFAULT_SCALE: f64 = 1.5;
/// The longest side of a contact sheet, in pixels.
pub(crate) const DEFAULT_SHEET_PX: u32 = 4000;
/// The height of one picture on a contact sheet, in pixels.
pub(crate) const DEFAULT_TILE_HEIGHT: u32 = 280;
/// The largest encoded contact sheet, in bytes: under 5 MB, so it can be
/// attached to an issue comment.
pub(crate) const SHEET_MAX_BYTES: usize = 4_900_000;

// Image layout, in pixels.
const MARGIN: u32 = 16;
const GAP: u32 = 24;
const TITLE_HEIGHT: u32 = 40;
const HEAD_HEIGHT: u32 = 28;
/// Where the pages start, under the title and the column heads.
const TOP: u32 = TITLE_HEIGHT + HEAD_HEIGHT;
/// How much of the space above the pages a contact-sheet picture keeps.
const TILE_TOP_KEEP: u32 = 8;

// Contact-sheet layout, in pixels.
const SHEET_MARGIN: u32 = 24;
const SHEET_HEADER: u32 = 104;
const TILE_GAP: u32 = 20;
const CAPTION_HEIGHT: u32 = 28;
const ROW_GAP: u32 = 18;
const SHEET_MIN_WIDTH: u32 = 1600;

const BACKGROUND: [u8; 3] = [0xE4, 0xE7, 0xEB];
const FRAME: [u8; 3] = [0x8C, 0x93, 0x9C];
const INK: [u8; 3] = [0x1A, 0x1D, 0x21];
const PLACEHOLDER: [u8; 3] = [0xF6, 0xD8, 0xD8];

/// The JPEG qualities tried, best first, when a sheet's PNG is too big.
const JPEG_QUALITIES: [u8; 8] = [92, 88, 84, 80, 75, 70, 60, 50];

/// Where a reference PDF came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ReferenceKind {
    /// Exported by Microsoft Word, PowerPoint or Excel.
    Office,
    /// Rendered by LibreOffice: a stand-in, never an Office reference.
    Libreoffice,
}

impl ReferenceKind {
    /// The words every image, sheet and table row uses for the reference.
    pub(crate) fn label(self) -> &'static str {
        match self {
            ReferenceKind::Office => "Office",
            ReferenceKind::Libreoffice => "LibreOffice, not Office",
        }
    }
}

/// One file to draw, as read from the list.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Entry {
    pub(crate) id: String,
    pub(crate) area: String,
    /// The display name on the images (default: the source's file name).
    pub(crate) label: String,
    pub(crate) source: PathBuf,
    pub(crate) format: OfficeFormat,
    pub(crate) reference: PathBuf,
    pub(crate) reference_kind: ReferenceKind,
    /// The source and reference paths as the list writes them.
    pub(crate) source_text: String,
    pub(crate) reference_text: String,
}

/// One list entry as written.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListEntry {
    id: String,
    area: String,
    #[serde(default)]
    label: Option<String>,
    source: PathBuf,
    reference: PathBuf,
    reference_kind: ReferenceKind,
}

/// Reads and checks a side-by-side list. Paths are relative to the list's
/// folder unless absolute. A list with any bad entry is refused whole.
pub(crate) fn read_list(path: &Path) -> Result<Vec<Entry>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("read the side-by-side list {}", path.display()))?;
    let listed: Vec<ListEntry> = serde_json::from_str(&text).with_context(|| {
        format!(
            "parse the side-by-side list {}: a JSON array of objects with id, area, \
             source, reference, reference_kind (\"office\" or \"libreoffice\") and an \
             optional label",
            path.display()
        )
    })?;
    if listed.is_empty() {
        bail!("the side-by-side list {} has no entries", path.display());
    }
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    let mut ids = BTreeSet::new();
    let mut entries = Vec::with_capacity(listed.len());
    for (position, listed) in listed.into_iter().enumerate() {
        let at = format!(
            "{} entry {} ({:?})",
            path.display(),
            position + 1,
            listed.id
        );
        check_name(&listed.id).with_context(|| format!("{at}: id"))?;
        check_name(&listed.area).with_context(|| format!("{at}: area"))?;
        if !ids.insert(listed.id.clone()) {
            bail!("{at}: the id is listed twice");
        }
        let format = office_format(&listed.source).with_context(|| format!("{at}: source"))?;
        let label = match listed.label {
            Some(label) if label.trim().is_empty() => bail!("{at}: the label is empty"),
            Some(label) => label,
            None => listed
                .source
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| listed.id.clone()),
        };
        entries.push(Entry {
            id: listed.id,
            area: listed.area,
            label,
            source: base.join(&listed.source),
            format,
            reference: base.join(&listed.reference),
            reference_kind: listed.reference_kind,
            source_text: listed.source.display().to_string(),
            reference_text: listed.reference.display().to_string(),
        });
    }
    Ok(entries)
}

/// Ids and areas name files and folders: letters, digits, `-`, `_` and `.`,
/// not starting with a dot.
fn check_name(name: &str) -> Result<()> {
    let valid = !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !valid {
        bail!("{name:?} must be 1 to 128 letters, digits, '-', '_' or '.', not starting with '.'");
    }
    Ok(())
}

fn office_format(source: &Path) -> Result<OfficeFormat> {
    let extension = source
        .extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "docx" => Ok(OfficeFormat::Docx),
        "pptx" => Ok(OfficeFormat::Pptx),
        "xlsx" | "xlsm" => Ok(OfficeFormat::Xlsx),
        _ => bail!(
            "{} is not a .docx, .pptx, .xlsx or .xlsm file",
            source.display()
        ),
    }
}

/// Image and contact-sheet settings.
#[derive(Clone, Debug)]
pub(crate) struct Settings {
    pub(crate) scale: f64,
    pub(crate) sheet_px: u32,
    pub(crate) tile_height: u32,
    pub(crate) sheet_max_bytes: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            scale: DEFAULT_SCALE,
            sheet_px: DEFAULT_SHEET_PX,
            tile_height: DEFAULT_TILE_HEIGHT,
            sheet_max_bytes: SHEET_MAX_BYTES,
        }
    }
}

impl Settings {
    fn check(&self) -> Result<()> {
        if !self.scale.is_finite() || !(0.25..=4.0).contains(&self.scale) {
            bail!("--scale must be between 0.25 and 4 pixels per point");
        }
        if !(800..=8000).contains(&self.sheet_px) {
            bail!("--sheet-px must be between 800 and 8000");
        }
        if self.tile_height < 64 || self.tile_height * 2 > self.sheet_px {
            bail!("--tile-height must be at least 64 and at most half of --sheet-px");
        }
        if self.sheet_max_bytes == 0 {
            bail!("the contact-sheet byte limit must be positive");
        }
        Ok(())
    }
}

/// What a run drew.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Summary {
    pub(crate) entries: usize,
    pub(crate) converted: usize,
    pub(crate) refused: usize,
    /// Entries with a problem: no or an unreadable reference, a conversion
    /// failure without a reason code, or a page that could not be drawn.
    pub(crate) errors: usize,
    pub(crate) images: usize,
    pub(crate) sheets: usize,
}

/// The one-line summary printed after a run.
pub(crate) fn summary_line(summary: &Summary, out: &Path) -> String {
    format!(
        "side-by-side: {} files ({} converted, {} refused by the engine, {} with problems), \
         {} images, {} contact sheets. Index: {}",
        summary.entries,
        summary.converted,
        summary.refused,
        summary.errors,
        summary.images,
        summary.sheets,
        out.join("index.md").display()
    )
}

/// The engine's verdict on one entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum EngineStatus {
    Converted,
    Refused,
    Error,
}

/// The state of one entry's reference PDF.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ReferenceStatus {
    Ok,
    Missing,
    Error,
}

#[derive(Serialize)]
struct ImageInfo {
    page: u32,
    /// Relative to the output folder.
    path: String,
    width: u32,
    height: u32,
    bytes: u64,
}

#[derive(Serialize)]
struct IndexEntry {
    id: String,
    area: String,
    label: String,
    source: String,
    reference: String,
    reference_kind: ReferenceKind,
    reference_label: &'static str,
    engine: EngineStatus,
    reason_code: Option<String>,
    detail: Option<String>,
    engine_pages: u32,
    reference_status: ReferenceStatus,
    reference_detail: Option<String>,
    reference_pages: u32,
    /// Pages that could not be drawn.
    problems: Vec<String>,
    images: Vec<ImageInfo>,
}

impl IndexEntry {
    fn has_problem(&self) -> bool {
        self.engine == EngineStatus::Error
            || self.reference_status != ReferenceStatus::Ok
            || !self.problems.is_empty()
    }

    /// The engine column of `index.md` and the problem lines on stdout.
    fn engine_text(&self) -> String {
        match (self.engine, &self.reason_code, &self.detail) {
            (EngineStatus::Converted, _, _) => "converted".to_string(),
            (EngineStatus::Refused, Some(code), Some(detail)) => {
                format!("refused: `{code}` ({detail})")
            }
            (EngineStatus::Refused, Some(code), None) => format!("refused: `{code}`"),
            (_, _, detail) => format!("error: {}", detail.as_deref().unwrap_or("unknown")),
        }
    }
}

#[derive(Serialize)]
struct SheetInfo {
    area: String,
    /// Relative to the output folder.
    path: String,
    format: &'static str,
    jpeg_quality: Option<u8>,
    width: u32,
    height: u32,
    bytes: u64,
    /// The image paths on the sheet, in order.
    pictures: Vec<String>,
}

#[derive(Serialize)]
struct Index<'a> {
    tool: &'static str,
    engine: &'static str,
    scale: f64,
    list: String,
    entries: &'a [IndexEntry],
    sheets: &'a [SheetInfo],
}

/// Draws every entry of the list into `out`: `images/<area>/<id>-p<page>.png`,
/// `sheets/<area>-<n>.png` (or `.jpg`), `index.json` and `index.md`.
pub(crate) fn run(list: &Path, out: &Path, settings: &Settings) -> Result<Summary> {
    settings.check()?;
    crate::ensure_diagnostic_output_outside_corpus(out)?;
    crate::ensure_untracked_output(out, "side-by-side output")?;
    let entries = read_list(list)?;
    for folder in ["images", "sheets"] {
        let path = out.join(folder);
        if path.is_dir()
            && std::fs::read_dir(&path)
                .with_context(|| format!("read {}", path.display()))?
                .next()
                .is_some()
        {
            bail!(
                "{} already holds files from an earlier run; remove it or choose another --out",
                path.display()
            );
        }
    }
    let version = office_core::DocProfile::VERSION;
    let mut drawn = Vec::with_capacity(entries.len());
    for entry in &entries {
        let index_entry = draw_entry(entry, out, settings, version)?;
        if index_entry.has_problem() {
            let mut problems = Vec::new();
            if index_entry.engine == EngineStatus::Error {
                problems.push(index_entry.engine_text());
            }
            if let Some(detail) = &index_entry.reference_detail {
                problems.push(detail.clone());
            }
            problems.extend(index_entry.problems.iter().cloned());
            eprintln!("warning: {}: {}", index_entry.id, problems.join("; "));
        }
        drawn.push(index_entry);
    }
    let sheets = write_sheets(&entries, &drawn, out, settings, version)?;
    let index = Index {
        tool: "fidelity side-by-side",
        engine: version,
        scale: settings.scale,
        list: list.display().to_string(),
        entries: &drawn,
        sheets: &sheets,
    };
    std::fs::write(
        out.join("index.json"),
        format!("{}\n", serde_json::to_string_pretty(&index)?),
    )
    .with_context(|| format!("write {}", out.join("index.json").display()))?;
    std::fs::write(out.join("index.md"), markdown(&index))
        .with_context(|| format!("write {}", out.join("index.md").display()))?;
    Ok(Summary {
        entries: drawn.len(),
        converted: drawn
            .iter()
            .filter(|entry| entry.engine == EngineStatus::Converted)
            .count(),
        refused: drawn
            .iter()
            .filter(|entry| entry.engine == EngineStatus::Refused)
            .count(),
        errors: drawn.iter().filter(|entry| entry.has_problem()).count(),
        images: drawn.iter().map(|entry| entry.images.len()).sum(),
        sheets: sheets.len(),
    })
}

/// What the engine made of an entry.
enum Engine {
    Converted { pdf: Vec<u8>, pages: u32 },
    Refused { code: String, detail: String },
    Failed(String),
}

fn convert_entry(entry: &Entry) -> Engine {
    let source = match std::fs::read(&entry.source) {
        Ok(source) => source,
        Err(error) => return Engine::Failed(format!("read {}: {error}", entry.source.display())),
    };
    let options = match conversion_options(&source, entry.format) {
        Ok(options) => options,
        Err(error) => return Engine::Failed(format!("{error:#}")),
    };
    match office_core::convert(&source, entry.format, &options) {
        Ok(out) => Engine::Converted {
            pages: out.page_count,
            pdf: out.pdf,
        },
        Err(OfficeError::Unsupported { code, detail }) => Engine::Refused {
            code: crate::reason_code_slug(code),
            detail,
        },
        Err(error) => Engine::Failed(format!("conversion failed without a reason code: {error}")),
    }
}

/// The failure list's offline fonts (`tests/failure-list/convert-one.cjs`):
/// the engine's bundled Carlito, Caladea and Liberation faces, the fonts
/// package's Liberation faces, and its four Noto Sans CJK faces when the file
/// asks for CJK. Nothing is downloaded.
fn conversion_options(source: &[u8], format: OfficeFormat) -> Result<ConvertOptions> {
    const CJK: [&str; 4] = [
        "NotoSansCJKsc-Regular.otf",
        "NotoSansCJKtc-Regular.otf",
        "NotoSansCJKjp-Regular.otf",
        "NotoSansCJKkr-Regular.otf",
    ];
    let fonts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/doc-yantra-fonts/fonts");
    let mut options = ConvertOptions::default();
    let wants_cjk = office_core::font_requests(source, format, &options)
        .map(|requests| {
            requests
                .iter()
                .any(|request| request.scripts.iter().any(|script| script == "cjk"))
        })
        .unwrap_or(false);
    let mut names = std::fs::read_dir(&fonts)
        .with_context(|| format!("read the fonts package {}", fonts.display()))?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("Liberation") && name.ends_with(".ttf"))
        .collect::<Vec<_>>();
    names.sort();
    if wants_cjk {
        names.extend(CJK.iter().map(|name| name.to_string()));
    }
    for name in names {
        let path = fonts.join(&name);
        options
            .font_bytes
            .push(std::fs::read(&path).with_context(|| format!("read font {}", path.display()))?);
    }
    Ok(options)
}

/// What an entry's reference PDF is.
enum Reference {
    Ready { pdf: Vec<u8>, pages: u32 },
    Missing(String),
    Failed(String),
}

fn read_reference(entry: &Entry) -> Reference {
    if !entry.reference.is_file() {
        return Reference::Missing(format!("no reference PDF at {}", entry.reference.display()));
    }
    let pdf = match std::fs::read(&entry.reference) {
        Ok(pdf) => pdf,
        Err(error) => {
            return Reference::Failed(format!("read {}: {error}", entry.reference.display()));
        }
    };
    match pdf_core::meta::page_count(&pdf) {
        Ok(0) => Reference::Failed(format!("{} has no pages", entry.reference.display())),
        Ok(pages) => Reference::Ready { pdf, pages },
        Err(error) => Reference::Failed(format!(
            "{} is not a readable PDF: {error}",
            entry.reference.display()
        )),
    }
}

/// Draws one image per page of an entry and describes them.
fn draw_entry(entry: &Entry, out: &Path, settings: &Settings, version: &str) -> Result<IndexEntry> {
    let engine = convert_entry(entry);
    let reference = read_reference(entry);
    let engine_pages = match &engine {
        Engine::Converted { pages, .. } => *pages,
        _ => 0,
    };
    let reference_pages = match &reference {
        Reference::Ready { pages, .. } => *pages,
        _ => 0,
    };
    let folder = out.join("images").join(&entry.area);
    std::fs::create_dir_all(&folder).with_context(|| format!("create {}", folder.display()))?;
    let pages = engine_pages.max(reference_pages).max(1);
    let mut problems = Vec::new();
    let mut images = Vec::new();
    for page in 0..pages {
        let right = match &reference {
            Reference::Ready { pdf, pages } if page < *pages => {
                drawn_page(pdf, page, settings.scale, "reference", &mut problems)
            }
            Reference::Ready { pages, .. } => Err(format!(
                "No page {}: the reference has {pages} page(s).",
                page + 1
            )),
            Reference::Missing(why) => Err(format!("No reference: {why}.")),
            Reference::Failed(why) => Err(format!("Reference unreadable: {why}.")),
        };
        let left = match &engine {
            Engine::Converted { pdf, pages } if page < *pages => {
                drawn_page(pdf, page, settings.scale, "engine", &mut problems)
            }
            Engine::Converted { pages, .. } => Err(format!(
                "No page {}: the engine's PDF has {pages} page(s).",
                page + 1
            )),
            Engine::Refused { code, detail } => {
                Err(format!("The engine refused this file: {code}: {detail}"))
            }
            Engine::Failed(why) => Err(format!("Engine error: {why}")),
        };
        // A missing side takes the other side's size, or a Letter page.
        let fallback = |other: &std::result::Result<RgbImage, String>| match other {
            Ok(image) => image.dimensions(),
            Err(_) => (
                (612.0 * settings.scale).round() as u32,
                (792.0 * settings.scale).round() as u32,
            ),
        };
        let (left_size, right_size) = (fallback(&right), fallback(&left));
        let side = |drawn: std::result::Result<RgbImage, String>, (width, height)| match drawn {
            Ok(image) => Side::Page(image),
            Err(message) => Side::Missing {
                width,
                height,
                message,
            },
        };
        let labels = labels_for(entry, page, pages, version);
        let image = compose(&labels, &side(left, left_size), &side(right, right_size))?;
        let name = format!("{}-p{}.png", entry.id, page + 1);
        let path = folder.join(&name);
        let png = encode_png(&image)?;
        std::fs::write(&path, &png).with_context(|| format!("write {}", path.display()))?;
        images.push(ImageInfo {
            page: page + 1,
            path: format!("images/{}/{name}", entry.area),
            width: image.width(),
            height: image.height(),
            bytes: png.len() as u64,
        });
    }
    let (engine_status, reason_code, detail) = match engine {
        Engine::Converted { .. } => (EngineStatus::Converted, None, None),
        Engine::Refused { code, detail } => (EngineStatus::Refused, Some(code), Some(detail)),
        Engine::Failed(why) => (EngineStatus::Error, None, Some(why)),
    };
    let (reference_status, reference_detail) = match reference {
        Reference::Ready { .. } => (ReferenceStatus::Ok, None),
        Reference::Missing(why) => (ReferenceStatus::Missing, Some(why)),
        Reference::Failed(why) => (ReferenceStatus::Error, Some(why)),
    };
    Ok(IndexEntry {
        id: entry.id.clone(),
        area: entry.area.clone(),
        label: entry.label.clone(),
        source: entry.source_text.clone(),
        reference: entry.reference_text.clone(),
        reference_kind: entry.reference_kind,
        reference_label: entry.reference_kind.label(),
        engine: engine_status,
        reason_code,
        detail,
        engine_pages,
        reference_status,
        reference_detail,
        reference_pages,
        problems,
        images,
    })
}

/// A rendered page, or the placeholder message when pdfium cannot draw it.
fn drawn_page(
    pdf: &[u8],
    page: u32,
    scale: f64,
    side: &str,
    problems: &mut Vec<String>,
) -> std::result::Result<RgbImage, String> {
    render(pdf, page, scale).map_err(|error| {
        let message = format!("Could not draw {side} page {}: {error:#}", page + 1);
        problems.push(message.clone());
        message
    })
}

/// One half of an image: a rendered page, or a placeholder saying why there
/// is none.
pub(crate) enum Side {
    Page(RgbImage),
    Missing {
        width: u32,
        height: u32,
        message: String,
    },
}

impl Side {
    fn size(&self) -> (u32, u32) {
        match self {
            Side::Page(image) => image.dimensions(),
            Side::Missing { width, height, .. } => (*width, *height),
        }
    }
}

/// The words on an image: the title line and the two column heads.
pub(crate) struct Labels {
    pub(crate) title: String,
    pub(crate) left: String,
    pub(crate) right: String,
}

/// The labels of an entry's page (0-based) out of `pages`.
pub(crate) fn labels_for(entry: &Entry, page: u32, pages: u32, version: &str) -> Labels {
    Labels {
        title: format!(
            "{}   |   area: {}   |   page {} of {pages}",
            entry.label,
            entry.area,
            page + 1
        ),
        left: format!("Engine: DocYantra office-core {version}"),
        right: format!("Reference: {}", entry.reference_kind.label()),
    }
}

/// Renders one page (0-based) at `scale` pixels per point.
pub(crate) fn render(pdf: &[u8], page: u32, scale: f64) -> Result<RgbImage> {
    let png = render_page(
        pdf,
        page,
        &RenderOptions {
            scale,
            ..RenderOptions::default()
        },
    )
    .context("render_page")?;
    Ok(image::load_from_memory(&png)
        .context("decode the rendered page")?
        .to_rgb8())
}

/// Puts the engine's side left and the reference right, under the labels,
/// both at their own (equal) scale: pages are copied pixel for pixel.
pub(crate) fn compose(labels: &Labels, left: &Side, right: &Side) -> Result<RgbImage> {
    let (left_width, left_height) = left.size();
    let (right_width, right_height) = right.size();
    let width = MARGIN + left_width + GAP + right_width + MARGIN;
    let height = TOP + left_height.max(right_height) + MARGIN;
    let left_x = MARGIN;
    let right_x = MARGIN + left_width + GAP;

    let mut texts = vec![
        fitted(&labels.title, MARGIN, 27, 18.0, true, width - 2 * MARGIN),
        fitted(
            &labels.left,
            left_x,
            TITLE_HEIGHT + 19,
            14.0,
            true,
            left_width,
        ),
        fitted(
            &labels.right,
            right_x,
            TITLE_HEIGHT + 19,
            14.0,
            true,
            right_width,
        ),
    ];
    let mut rects = Vec::new();
    for (side, x) in [(left, left_x), (right, right_x)] {
        if let Side::Missing {
            width: panel_width,
            height: panel_height,
            message,
        } = side
        {
            rects.push(Rect {
                x,
                y: TOP,
                width: *panel_width,
                height: *panel_height,
                colour: PLACEHOLDER,
            });
            texts.extend(placeholder_text(
                message,
                x,
                TOP,
                *panel_width,
                *panel_height,
            ));
        }
    }
    let mut canvas = chrome(width, height, &rects, &texts)?;
    for (side, x) in [(left, left_x), (right, right_x)] {
        if let Side::Page(image) = side {
            image::imageops::replace(&mut canvas, image, i64::from(x), i64::from(TOP));
        }
        let (side_width, side_height) = side.size();
        frame(&mut canvas, x, TOP, side_width, side_height);
    }
    Ok(canvas)
}

/// The placeholder's message, wrapped and centred top to bottom.
fn placeholder_text(message: &str, x: u32, y: u32, width: u32, height: u32) -> Vec<Text> {
    const SIZE: f64 = 15.0;
    const LINE: u32 = 20;
    let inner = width.saturating_sub(24).max(40);
    let mut lines = wrap(message, SIZE, f64::from(inner));
    let most = (height / LINE).clamp(1, 14) as usize;
    if lines.len() > most {
        lines.truncate(most);
        if let Some(last) = lines.last_mut() {
            last.push('\u{2026}');
        }
    }
    let block = LINE * lines.len() as u32;
    let first = y + height.saturating_sub(block) / 2 + 15;
    lines
        .into_iter()
        .enumerate()
        .map(|(row, line)| fitted(&line, x + 12, first + LINE * row as u32, SIZE, false, inner))
        .collect()
}

/// A 1-pixel frame just outside a `width` × `height` area at (`x`, `y`).
fn frame(canvas: &mut RgbImage, x: u32, y: u32, width: u32, height: u32) {
    let colour = Rgb(FRAME);
    let (canvas_width, canvas_height) = canvas.dimensions();
    let mut put = |px: i64, py: i64| {
        if px >= 0 && py >= 0 && (px as u32) < canvas_width && (py as u32) < canvas_height {
            canvas.put_pixel(px as u32, py as u32, colour);
        }
    };
    let (left, top) = (i64::from(x) - 1, i64::from(y) - 1);
    let (right, bottom) = (i64::from(x + width), i64::from(y + height));
    for px in left..=right {
        put(px, top);
        put(px, bottom);
    }
    for py in top..=bottom {
        put(left, py);
        put(right, py);
    }
}

/// A line of label text, in pixels from the top-left corner.
struct Text {
    x: u32,
    baseline: u32,
    size: f64,
    bold: bool,
    text: String,
}

/// A filled rectangle, in pixels from the top-left corner.
struct Rect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    colour: [u8; 3],
}

fn font(bold: bool) -> StandardFont {
    if bold {
        StandardFont::HelveticaBold
    } else {
        StandardFont::Helvetica
    }
}

/// `text` at `size`, made smaller (to 70%) and then cut with an ellipsis
/// until it fits `max_width` pixels.
fn fitted(text: &str, x: u32, baseline: u32, size: f64, bold: bool, max_width: u32) -> Text {
    let face = font(bold);
    let max_width = f64::from(max_width);
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let width = face.text_width_pt(&clean, size);
    let (text, size) = if width <= max_width {
        (clean, size)
    } else {
        let smaller = (size * max_width / width).max(size * 0.7);
        if face.text_width_pt(&clean, smaller) <= max_width {
            (clean, smaller)
        } else {
            let mut chars: Vec<char> = clean.chars().collect();
            let mut cut = String::new();
            while !chars.is_empty() {
                chars.pop();
                cut = format!("{}\u{2026}", chars.iter().collect::<String>().trim_end());
                if face.text_width_pt(&cut, smaller) <= max_width {
                    break;
                }
            }
            (cut, smaller)
        }
    };
    Text {
        x,
        baseline,
        size,
        bold,
        text,
    }
}

/// Splits `text` into lines no wider than `max_width` at `size`.
fn wrap(text: &str, size: f64, max_width: f64) -> Vec<String> {
    let face = font(false);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let candidate = if line.is_empty() {
            word.to_string()
        } else {
            format!("{line} {word}")
        };
        if face.text_width_pt(&candidate, size) <= max_width {
            line = candidate;
            continue;
        }
        if !line.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
        // A word wider than the line is broken by characters.
        let mut piece = String::new();
        for c in word.chars() {
            let longer = format!("{piece}{c}");
            if !piece.is_empty() && face.text_width_pt(&longer, size) > max_width {
                lines.push(std::mem::take(&mut piece));
                piece.push(c);
            } else {
                piece = longer;
            }
        }
        line = piece;
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// Text as WinAnsi bytes for the standard Helvetica faces.
fn winansi(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| match u32::from(c) {
            code @ (0x20..=0x7E | 0xA0..=0xFF) => code as u8,
            _ => match c {
                '\u{2026}' => 0x85,
                '\u{2018}' => 0x91,
                '\u{2019}' => 0x92,
                '\u{201C}' => 0x93,
                '\u{201D}' => 0x94,
                '\u{2022}' => 0x95,
                '\u{2013}' => 0x96,
                '\u{2014}' => 0x97,
                _ => b'?',
            },
        })
        .collect()
}

fn rgb(colour: [u8; 3]) -> Vec<Object> {
    colour
        .iter()
        .map(|&channel| Object::Real(f32::from(channel) / 255.0))
        .collect()
}

/// Draws the background, rectangles and text of an image or sheet: a PDF
/// the size of the image in points, rendered by pdfium at one pixel per point.
fn chrome(width: u32, height: u32, rects: &[Rect], texts: &[Text]) -> Result<RgbImage> {
    let page_height = f64::from(height);
    let mut operations = vec![
        Operation::new("rg", rgb(BACKGROUND)),
        Operation::new(
            "re",
            vec![
                0.into(),
                0.into(),
                i64::from(width).into(),
                i64::from(height).into(),
            ],
        ),
        Operation::new("f", vec![]),
    ];
    for rect in rects {
        operations.push(Operation::new("rg", rgb(rect.colour)));
        operations.push(Operation::new(
            "re",
            vec![
                i64::from(rect.x).into(),
                (page_height - f64::from(rect.y) - f64::from(rect.height)).into(),
                i64::from(rect.width).into(),
                i64::from(rect.height).into(),
            ],
        ));
        operations.push(Operation::new("f", vec![]));
    }
    operations.push(Operation::new("rg", rgb(INK)));
    for text in texts {
        operations.push(Operation::new("BT", vec![]));
        operations.push(Operation::new(
            "Tf",
            vec![
                Object::Name(if text.bold {
                    b"F2".to_vec()
                } else {
                    b"F1".to_vec()
                }),
                text.size.into(),
            ],
        ));
        operations.push(Operation::new(
            "Td",
            vec![
                i64::from(text.x).into(),
                (page_height - f64::from(text.baseline)).into(),
            ],
        ));
        operations.push(Operation::new(
            "Tj",
            vec![Object::String(winansi(&text.text), StringFormat::Literal)],
        ));
        operations.push(Operation::new("ET", vec![]));
    }
    let content = Content { operations }
        .encode()
        .context("encode the label content")?;

    let mut document = Document::with_version("1.7");
    let pages = document.new_object_id();
    let face = |name: &str| {
        dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => Object::Name(name.as_bytes().to_vec()),
            "Encoding" => "WinAnsiEncoding",
        }
    };
    let regular = document.add_object(face("Helvetica"));
    let bold = document.add_object(face("Helvetica-Bold"));
    let content = document.add_object(Stream::new(dictionary! {}, content));
    let page = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages,
        "MediaBox" => vec![0.into(), 0.into(), i64::from(width).into(), i64::from(height).into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => regular, "F2" => bold } },
        "Contents" => content,
    });
    document.objects.insert(
        pages,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page.into()],
            "Count" => 1,
        }),
    );
    let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    document.trailer.set("Root", catalog);
    let mut pdf = Vec::new();
    document.save_to(&mut pdf).context("write the label PDF")?;
    let drawn = render(&pdf, 0, 1.0).context("draw the labels")?;
    if drawn.dimensions() == (width, height) {
        return Ok(drawn);
    }
    // pdfium rounds the page size; keep the exact image size.
    let mut canvas = RgbImage::from_pixel(width, height, Rgb(BACKGROUND));
    image::imageops::replace(&mut canvas, &drawn, 0, 0);
    Ok(canvas)
}

/// Where one picture goes on a contact sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Placed {
    pub(crate) index: usize,
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

/// One contact sheet's size and pictures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SheetLayout {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) placed: Vec<Placed>,
}

/// Lays pictures of the given sizes out in rows, on as many sheets as needed,
/// in order, each sheet within `settings.sheet_px` on both sides. A picture
/// is `settings.tile_height` tall, or less when it would be wider than a row,
/// and keeps its shape; its caption goes under it.
pub(crate) fn layout_sheets(sizes: &[(u32, u32)], settings: &Settings) -> Vec<SheetLayout> {
    let usable = settings.sheet_px - 2 * SHEET_MARGIN;
    // Rows of (index, width, height), packed left to right.
    let mut rows: Vec<Vec<(usize, u32, u32)>> = Vec::new();
    let mut row_width = 0;
    for (index, &(width, height)) in sizes.iter().enumerate() {
        let (width, height) = (width.max(1), height.max(1));
        let mut tile_height = settings.tile_height;
        let mut tile_width =
            ((f64::from(width) * f64::from(tile_height) / f64::from(height)).round() as u32).max(1);
        if tile_width > usable {
            tile_width = usable;
            tile_height =
                ((f64::from(height) * f64::from(usable) / f64::from(width)).round() as u32).max(1);
        }
        let needed = if row_width == 0 {
            tile_width
        } else {
            row_width + TILE_GAP + tile_width
        };
        match rows.last_mut() {
            Some(row) if needed <= usable => {
                row.push((index, tile_width, tile_height));
                row_width = needed;
            }
            _ => {
                rows.push(vec![(index, tile_width, tile_height)]);
                row_width = tile_width;
            }
        }
    }

    let mut sheets: Vec<SheetLayout> = Vec::new();
    let mut current = SheetLayout {
        width: 0,
        height: 0,
        placed: Vec::new(),
    };
    let mut y = SHEET_HEADER;
    for row in rows {
        let row_height =
            row.iter().map(|&(_, _, height)| height).max().unwrap_or(0) + CAPTION_HEIGHT;
        if !current.placed.is_empty() && y + row_height + SHEET_MARGIN > settings.sheet_px {
            sheets.push(finish_sheet(current, settings));
            current = SheetLayout {
                width: 0,
                height: 0,
                placed: Vec::new(),
            };
            y = SHEET_HEADER;
        }
        let mut x = SHEET_MARGIN;
        for (index, width, height) in row {
            current.placed.push(Placed {
                index,
                x,
                y,
                width,
                height,
            });
            x += width + TILE_GAP;
        }
        current.width = current.width.max(x - TILE_GAP + SHEET_MARGIN);
        current.height = y + row_height + SHEET_MARGIN;
        y += row_height + ROW_GAP;
    }
    if !current.placed.is_empty() {
        sheets.push(finish_sheet(current, settings));
    }
    sheets
}

fn finish_sheet(mut sheet: SheetLayout, settings: &Settings) -> SheetLayout {
    sheet.width = sheet
        .width
        .max(SHEET_MIN_WIDTH.min(settings.sheet_px))
        .min(settings.sheet_px);
    sheet.height = sheet.height.min(settings.sheet_px);
    sheet
}

/// How a contact sheet was encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SheetFormat {
    Png,
    Jpeg { quality: u8 },
}

/// PNG when it fits `max_bytes`, otherwise the best JPEG quality that does.
pub(crate) fn encode_sheet(image: &RgbImage, max_bytes: usize) -> Result<(Vec<u8>, SheetFormat)> {
    let png = encode_png(image)?;
    if png.len() <= max_bytes {
        return Ok((png, SheetFormat::Png));
    }
    for quality in JPEG_QUALITIES {
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, quality)
            .encode_image(image)
            .context("encode a contact sheet as JPEG")?;
        if jpeg.len() <= max_bytes {
            return Ok((jpeg, SheetFormat::Jpeg { quality }));
        }
    }
    bail!(
        "a {} x {} contact sheet does not fit {max_bytes} bytes, even as a JPEG at quality {}",
        image.width(),
        image.height(),
        JPEG_QUALITIES[JPEG_QUALITIES.len() - 1]
    )
}

fn encode_png(image: &RgbImage) -> Result<Vec<u8>> {
    let mut png = Vec::new();
    PngEncoder::new_with_quality(&mut png, CompressionType::Default, PngFilter::Adaptive)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            ExtendedColorType::Rgb8,
        )
        .context("encode a PNG")?;
    Ok(png)
}

/// One picture on a contact sheet: an image's pages, cut below its labels.
struct Picture<'a> {
    entry: &'a Entry,
    drawn: &'a IndexEntry,
    image: &'a ImageInfo,
}

impl Picture<'_> {
    /// The picture's size before scaling.
    fn size(&self) -> (u32, u32) {
        let cut = TOP - TILE_TOP_KEEP;
        (
            self.image.width,
            self.image.height.saturating_sub(cut).max(1),
        )
    }

    fn caption(&self) -> String {
        let mut caption = format!(
            "{}  |  {}",
            self.entry.label,
            self.entry.reference_kind.label()
        );
        if self.drawn.images.len() > 1 {
            caption.push_str(&format!("  |  page {}", self.image.page));
        }
        match self.drawn.engine {
            EngineStatus::Converted => {}
            EngineStatus::Refused => caption.push_str("  |  engine refused"),
            EngineStatus::Error => caption.push_str("  |  engine error"),
        }
        caption
    }

    /// Reads the image back, cuts off its labels and scales it.
    fn tile(&self, out: &Path, width: u32, height: u32) -> Result<RgbImage> {
        let path = out.join(&self.image.path);
        let image = image::open(&path)
            .with_context(|| format!("read {}", path.display()))?
            .to_rgb8();
        let cut = (TOP - TILE_TOP_KEEP).min(image.height().saturating_sub(1));
        let pages = image::imageops::crop_imm(&image, 0, cut, image.width(), image.height() - cut)
            .to_image();
        resize(&pages, width, height)
    }
}

fn resize(source: &RgbImage, width: u32, height: u32) -> Result<RgbImage> {
    let view = Image::from_vec_u8(
        source.width(),
        source.height(),
        source.as_raw().clone(),
        PixelType::U8x3,
    )?;
    let mut scaled = Image::new(width, height, PixelType::U8x3);
    Resizer::new().resize(
        &view,
        &mut scaled,
        &ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FastFilter::Lanczos3)),
    )?;
    RgbImage::from_raw(width, height, scaled.into_vec())
        .context("the resizer returned the wrong number of bytes")
}

/// Writes each area's contact sheets, areas in the order they first appear.
fn write_sheets(
    entries: &[Entry],
    drawn: &[IndexEntry],
    out: &Path,
    settings: &Settings,
    version: &str,
) -> Result<Vec<SheetInfo>> {
    let mut areas: Vec<&str> = Vec::new();
    for entry in entries {
        if !areas.contains(&entry.area.as_str()) {
            areas.push(&entry.area);
        }
    }
    let mut sheets = Vec::new();
    for area in areas {
        let pictures: Vec<Picture> = entries
            .iter()
            .zip(drawn)
            .filter(|(entry, _)| entry.area == area)
            .flat_map(|(entry, drawn)| {
                drawn.images.iter().map(move |image| Picture {
                    entry,
                    drawn,
                    image,
                })
            })
            .collect();
        let sizes: Vec<(u32, u32)> = pictures.iter().map(Picture::size).collect();
        let layouts = layout_sheets(&sizes, settings);
        let count = layouts.len();
        for (number, layout) in layouts.iter().enumerate() {
            let image = draw_sheet(area, number + 1, count, layout, &pictures, out, version)?;
            let (bytes, format) = encode_sheet(&image, settings.sheet_max_bytes)
                .with_context(|| format!("contact sheet {} of {area}", number + 1))?;
            let extension = match format {
                SheetFormat::Png => "png",
                SheetFormat::Jpeg { .. } => "jpg",
            };
            let name = format!("{area}-{}.{extension}", number + 1);
            let path = out.join("sheets").join(&name);
            std::fs::create_dir_all(out.join("sheets"))?;
            std::fs::write(&path, &bytes).with_context(|| format!("write {}", path.display()))?;
            sheets.push(SheetInfo {
                area: area.to_string(),
                path: format!("sheets/{name}"),
                format: match format {
                    SheetFormat::Png => "png",
                    SheetFormat::Jpeg { .. } => "jpeg",
                },
                jpeg_quality: match format {
                    SheetFormat::Png => None,
                    SheetFormat::Jpeg { quality } => Some(quality),
                },
                width: image.width(),
                height: image.height(),
                bytes: bytes.len() as u64,
                pictures: layout
                    .placed
                    .iter()
                    .map(|placed| pictures[placed.index].image.path.clone())
                    .collect(),
            });
        }
    }
    Ok(sheets)
}

fn draw_sheet(
    area: &str,
    number: usize,
    count: usize,
    layout: &SheetLayout,
    pictures: &[Picture],
    out: &Path,
    version: &str,
) -> Result<RgbImage> {
    let text_width = layout.width - 2 * SHEET_MARGIN;
    let mut texts = vec![
        fitted(
            &format!("Contact sheet: {area} ({number} of {count})"),
            SHEET_MARGIN,
            40,
            28.0,
            true,
            text_width,
        ),
        fitted(
            &format!(
                "In each picture, left: the engine's page (DocYantra office-core {version}); \
                 right: the reference page, at the same scale."
            ),
            SHEET_MARGIN,
            68,
            17.0,
            false,
            text_width,
        ),
        fitted(
            "Under each picture: the file, then its reference: Office, or LibreOffice, not Office.",
            SHEET_MARGIN,
            90,
            17.0,
            false,
            text_width,
        ),
    ];
    for placed in &layout.placed {
        texts.push(fitted(
            &pictures[placed.index].caption(),
            placed.x,
            placed.y + placed.height + 20,
            15.0,
            false,
            placed.width,
        ));
    }
    let mut canvas = chrome(layout.width, layout.height, &[], &texts)?;
    for placed in &layout.placed {
        let tile = pictures[placed.index].tile(out, placed.width, placed.height)?;
        image::imageops::replace(&mut canvas, &tile, i64::from(placed.x), i64::from(placed.y));
        frame(&mut canvas, placed.x, placed.y, placed.width, placed.height);
    }
    Ok(canvas)
}

/// Text for one Markdown table cell: no pipes, no line breaks.
fn cell(value: &str) -> String {
    value.replace('|', "\\|").replace(['\r', '\n'], " ")
}

/// `index.md`: what was drawn, with every image's and sheet's size.
fn markdown(index: &Index) -> String {
    let mut out = String::from("# Side-by-side images\n\n");
    out.push_str(&format!(
        "Engine: DocYantra office-core {}. Each image shows the engine's page (left) next to \
         the reference page (right), both at {} pixels per point, under the file name, the \
         area and the reference kind. A reference is an Office export (\"Office\") or a \
         LibreOffice render (\"LibreOffice, not Office\"), which only stands in for Office. \
         Nothing here is scored. List: `{}`.\n\n",
        index.engine,
        index.scale,
        cell(&index.list)
    ));
    out.push_str(
        "| Area | Files | Images | Office | LibreOffice, not Office | Engine refused | With problems |\n\
         | --- | ---: | ---: | ---: | ---: | ---: | ---: |\n",
    );
    let mut areas: Vec<&str> = Vec::new();
    for entry in index.entries {
        if !areas.contains(&entry.area.as_str()) {
            areas.push(&entry.area);
        }
    }
    for area in &areas {
        let entries: Vec<&IndexEntry> = index
            .entries
            .iter()
            .filter(|entry| entry.area == *area)
            .collect();
        let kind = |kind: ReferenceKind| {
            entries
                .iter()
                .filter(|entry| entry.reference_kind == kind)
                .count()
        };
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} |\n",
            cell(area),
            entries.len(),
            entries
                .iter()
                .map(|entry| entry.images.len())
                .sum::<usize>(),
            kind(ReferenceKind::Office),
            kind(ReferenceKind::Libreoffice),
            entries
                .iter()
                .filter(|entry| entry.engine == EngineStatus::Refused)
                .count(),
            entries.iter().filter(|entry| entry.has_problem()).count(),
        ));
    }
    out.push_str("\n## Contact sheets\n\n| Sheet | Area | Pictures | Pixels | Bytes |\n| --- | --- | ---: | --- | ---: |\n");
    for sheet in index.sheets {
        out.push_str(&format!(
            "| `{}` | {} | {} | {} × {} | {} |\n",
            cell(&sheet.path),
            cell(&sheet.area),
            sheet.pictures.len(),
            sheet.width,
            sheet.height,
            sheet.bytes
        ));
    }
    out.push_str("\n## Images\n");
    for area in &areas {
        out.push_str(&format!(
            "\n### {}\n\n| File | Reference | Engine | Pages (engine/reference) | Image | Pixels | Bytes |\n\
             | --- | --- | --- | --- | --- | --- | ---: |\n",
            cell(area)
        ));
        for entry in index.entries.iter().filter(|entry| entry.area == *area) {
            let mut engine = entry.engine_text();
            if let Some(detail) = &entry.reference_detail {
                engine.push_str(&format!("; reference: {detail}"));
            }
            for problem in &entry.problems {
                engine.push_str(&format!("; {problem}"));
            }
            let pages = format!("{}/{}", entry.engine_pages, entry.reference_pages);
            if entry.images.is_empty() {
                out.push_str(&format!(
                    "| {} | {} | {} | {pages} | — | — | — |\n",
                    cell(&entry.label),
                    entry.reference_label,
                    cell(&engine)
                ));
            }
            for image in &entry.images {
                out.push_str(&format!(
                    "| {} | {} | {} | {pages} | `{}` | {} × {} | {} |\n",
                    cell(&entry.label),
                    entry.reference_label,
                    cell(&engine),
                    cell(&image.path),
                    image.width,
                    image.height,
                    image.bytes
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use image::Rgb;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_SCRATCH: AtomicUsize = AtomicUsize::new(0);

    fn repository() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    /// A fresh folder under the repository's `tmp/`.
    fn scratch(label: &str) -> PathBuf {
        let serial = NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed);
        let path = repository().join(format!(
            "tmp/side-by-side-test-{label}-{}-{serial}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create scratch folder");
        path
    }

    fn probe(relative: &str) -> PathBuf {
        repository()
            .join("tests/fixtures/office-probes")
            .join(relative)
    }

    fn engine_pdf_of(path: &Path, format: OfficeFormat) -> Vec<u8> {
        let bytes = std::fs::read(path).expect("read probe");
        office_core::convert(&bytes, format, &office_core::ConvertOptions::default())
            .expect("convert probe")
            .pdf
    }

    fn solid(width: u32, height: u32, colour: [u8; 3]) -> RgbImage {
        RgbImage::from_pixel(width, height, Rgb(colour))
    }

    fn is_dark(pixel: &Rgb<u8>) -> bool {
        pixel.0.iter().all(|&channel| channel < 110)
    }

    #[test]
    fn the_cli_takes_a_list_and_an_output_folder() {
        let parsed = crate::Cli::try_parse_from([
            "fidelity",
            "side-by-side",
            "--list",
            "tmp/list.json",
            "--out",
            "../side-by-side",
        ]);
        assert!(
            parsed.is_ok(),
            "{:?}",
            parsed.err().map(|error| error.to_string())
        );
        assert!(
            crate::Cli::try_parse_from(["fidelity", "side-by-side", "--list", "l.json"]).is_err(),
            "--out is required"
        );
        assert!(
            crate::Cli::try_parse_from(["fidelity", "side-by-side", "--out", "o"]).is_err(),
            "--list is required"
        );
    }

    #[test]
    fn the_reference_kind_is_always_named_in_full() {
        assert_eq!(ReferenceKind::Office.label(), "Office");
        assert_eq!(
            ReferenceKind::Libreoffice.label(),
            "LibreOffice, not Office"
        );
    }

    #[test]
    fn every_image_names_the_file_the_area_and_the_reference_kind() {
        let root = scratch("labels");
        let list = root.join("list.json");
        std::fs::write(
            &list,
            serde_json::json!([{
                "id": "shp-rect", "area": "shapes", "source": "made/shp-rect.pptx",
                "reference": "lo/shp-rect.pdf", "reference_kind": "libreoffice"
            }])
            .to_string(),
        )
        .expect("write list");
        let entry = &read_list(&list).expect("read list")[0];

        let labels = labels_for(entry, 1, 2, "0.0.28");

        assert!(labels.title.contains("shp-rect.pptx"), "{}", labels.title);
        assert!(labels.title.contains("area: shapes"), "{}", labels.title);
        assert!(labels.title.contains("page 2 of 2"), "{}", labels.title);
        assert_eq!(labels.left, "Engine: DocYantra office-core 0.0.28");
        assert_eq!(labels.right, "Reference: LibreOffice, not Office");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn settings_out_of_range_are_refused_before_anything_is_written() {
        let root = scratch("settings");
        let list = root.join("list.json");
        std::fs::write(
            &list,
            serde_json::json!([{
                "id": "a", "area": "controls",
                "source": probe("controls/ctl-pptx-rect.pptx"),
                "reference": "absent.pdf", "reference_kind": "office"
            }])
            .to_string(),
        )
        .expect("write list");
        for settings in [
            Settings {
                scale: 0.0,
                ..Settings::default()
            },
            Settings {
                scale: f64::NAN,
                ..Settings::default()
            },
            Settings {
                sheet_px: 100,
                ..Settings::default()
            },
            Settings {
                tile_height: 3000,
                ..Settings::default()
            },
        ] {
            let out = root.join("out");
            assert!(run(&list, &out, &settings).is_err(), "{settings:?}");
            assert!(!out.exists(), "{settings:?}: nothing was written");
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_list_resolves_paths_against_its_folder() {
        let root = scratch("list");
        let list = root.join("list.json");
        let absolute = probe("controls/ctl-docx-text.docx");
        std::fs::write(
            &list,
            serde_json::json!([
                {
                    "id": "ctl-pptx-rect",
                    "area": "controls",
                    "source": "files/ctl-pptx-rect.pptx",
                    "reference": "libreoffice/ctl-pptx-rect.pdf",
                    "reference_kind": "libreoffice"
                },
                {
                    "id": "corpus-chart",
                    "area": "corpus",
                    "label": "corpus/xlsx/chart/source.xlsx",
                    "source": "files/source.XLSM",
                    "reference": "office/chart.pdf",
                    "reference_kind": "office"
                },
                {
                    "id": "ctl-docx-text",
                    "area": "controls",
                    "source": absolute,
                    "reference": "libreoffice/ctl-docx-text.pdf",
                    "reference_kind": "libreoffice"
                }
            ])
            .to_string(),
        )
        .expect("write list");

        let entries = read_list(&list).expect("read list");

        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].source, root.join("files/ctl-pptx-rect.pptx"));
        assert_eq!(
            entries[0].reference,
            root.join("libreoffice/ctl-pptx-rect.pdf")
        );
        assert_eq!(entries[0].format, OfficeFormat::Pptx);
        assert_eq!(entries[0].label, "ctl-pptx-rect.pptx", "default label");
        assert_eq!(entries[0].reference_kind, ReferenceKind::Libreoffice);
        assert_eq!(entries[1].format, OfficeFormat::Xlsx, "xlsm is a workbook");
        assert_eq!(entries[1].label, "corpus/xlsx/chart/source.xlsx");
        assert_eq!(entries[1].reference_kind, ReferenceKind::Office);
        assert_eq!(entries[2].source, absolute, "absolute paths stay");
        assert_eq!(entries[2].format, OfficeFormat::Docx);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_list_with_a_bad_entry_is_refused_whole() {
        let root = scratch("bad-list");
        let good = serde_json::json!({
            "id": "a", "area": "shapes", "source": "a.pptx",
            "reference": "a.pdf", "reference_kind": "office"
        });
        let with = |field: &str, value: serde_json::Value| {
            let mut entry = good.clone();
            entry[field] = value;
            entry
        };
        let cases = [
            ("empty", serde_json::json!([])),
            ("not a list", serde_json::json!({ "id": "a" })),
            (
                "unknown reference kind",
                serde_json::json!([with("reference_kind", "word".into())]),
            ),
            (
                "duplicate id",
                serde_json::json!([good.clone(), good.clone()]),
            ),
            (
                "id with a folder",
                serde_json::json!([with("id", "../escape".into())]),
            ),
            ("empty area", serde_json::json!([with("area", "".into())])),
            (
                "unknown format",
                serde_json::json!([with("source", "a.odt".into())]),
            ),
            (
                "unknown field",
                serde_json::json!([with("refrence", "typo.pdf".into())]),
            ),
            (
                "no reference",
                serde_json::json!([{
                    "id": "a", "area": "shapes", "source": "a.pptx",
                    "reference_kind": "office"
                }]),
            ),
        ];
        for (name, list) in cases {
            let path = root.join("list.json");
            std::fs::write(&path, list.to_string()).expect("write list");
            assert!(
                read_list(&path).is_err(),
                "{name}: the list must be refused"
            );
        }
        let error = read_list(&root.join("absent.json")).expect_err("a missing list");
        assert!(format!("{error:#}").contains("absent.json"), "{error:#}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn both_pages_are_drawn_at_the_same_scale() {
        let slide = engine_pdf_of(&probe("controls/ctl-pptx-rect.pptx"), OfficeFormat::Pptx);
        let letter = engine_pdf_of(&probe("controls/ctl-docx-text.docx"), OfficeFormat::Docx);

        let slide = render(&slide, 0, 1.5).expect("render the slide");
        let letter = render(&letter, 0, 1.5).expect("render the page");

        assert_eq!(slide.dimensions(), (1440, 810), "960 x 540 pt at 1.5");
        assert_eq!(letter.dimensions(), (918, 1188), "612 x 792 pt at 1.5");
        assert_eq!(
            *letter.get_pixel(5, 5),
            Rgb([255, 255, 255]),
            "pages are drawn on white"
        );
        assert!(render(&[], 0, 1.5).is_err(), "not a PDF");
    }

    #[test]
    fn the_engine_goes_left_and_the_reference_right_under_the_labels() {
        let labels = Labels {
            title: "shp-rect.pptx | area: shapes | page 1 of 1".into(),
            left: "Engine".into(),
            right: "Reference: LibreOffice, not Office".into(),
        };
        let left = Side::Page(solid(300, 200, [200, 30, 30]));
        let right = Side::Page(solid(240, 360, [30, 30, 200]));

        let image = compose(&labels, &left, &right).expect("compose");

        let (width, height) = image.dimensions();
        assert!(
            (300 + 240 + 2..=300 + 240 + 200).contains(&width),
            "{width}"
        );
        assert!((360 + 2..=360 + 200).contains(&height), "{height}");
        let red_near_bottom =
            (0..width).any(|x| *image.get_pixel(x, height - 40) == Rgb([200, 30, 30]));
        assert!(
            !red_near_bottom,
            "the shorter left page does not reach the bottom rows"
        );
        let left_x = (0..width)
            .find(|&x| (0..height).any(|y| *image.get_pixel(x, y) == Rgb([200, 30, 30])))
            .expect("the engine page is drawn");
        let right_x = (0..width)
            .find(|&x| (0..height).any(|y| *image.get_pixel(x, y) == Rgb([30, 30, 200])))
            .expect("the reference page is drawn");
        assert!(
            left_x < right_x,
            "engine left ({left_x}), reference right ({right_x})"
        );
        let top = (0..height)
            .find(|&y| (0..width).any(|x| *image.get_pixel(x, y) == Rgb([30, 30, 200])))
            .expect("reference rows");
        let text = (0..top)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .filter(|&(x, y)| is_dark(image.get_pixel(x, y)))
            .count();
        assert!(
            text > 200,
            "the labels are drawn above the pages ({text} dark pixels)"
        );
        let reference_pixels = image
            .pixels()
            .filter(|pixel| **pixel == Rgb([30, 30, 200]))
            .count();
        assert_eq!(reference_pixels, 240 * 360, "pages are copied, not scaled");
    }

    #[test]
    fn a_missing_side_is_a_placeholder_with_its_reason() {
        let labels = Labels {
            title: "chart.docx | area: charts | page 1 of 1".into(),
            left: "Engine".into(),
            right: "Reference: Office".into(),
        };
        let left = Side::Missing {
            width: 300,
            height: 400,
            message: "Engine refused this file: chart: bubble chart".into(),
        };
        let right = Side::Page(solid(300, 400, [255, 255, 255]));

        let image = compose(&labels, &left, &right).expect("compose");

        let (width, height) = image.dimensions();
        let middle = height / 2;
        let left_half = (0..width / 2)
            .filter(|&x| {
                is_dark(image.get_pixel(x, middle)) || {
                    let pixel = image.get_pixel(x, middle);
                    pixel.0[0] > pixel.0[2] + 20
                }
            })
            .count();
        assert!(left_half > 0, "the placeholder is tinted or carries text");
        // The labels sit above the pages; the reason is written in the
        // placeholder, centred top to bottom.
        let message_rows = (height / 3..height * 2 / 3)
            .filter(|&y| (0..width / 2).any(|x| is_dark(image.get_pixel(x, y))))
            .count();
        assert!(
            message_rows >= 8,
            "the reason is written in the placeholder ({message_rows} rows)"
        );
        let right_dark = (height / 3..height * 2 / 3)
            .filter(|&y| (width / 2 + 20..width).any(|x| is_dark(image.get_pixel(x, y))))
            .count();
        assert_eq!(right_dark, 0, "the reference page beside it is untouched");
    }

    #[test]
    fn contact_sheets_stay_within_the_limit_and_keep_every_picture_once() {
        let settings = Settings {
            sheet_px: 2000,
            tile_height: 200,
            ..Settings::default()
        };
        let mut sizes = vec![(2952, 902); 40];
        sizes.extend(vec![(1880, 1250); 15]);
        sizes.push((9000, 900));

        let sheets = layout_sheets(&sizes, &settings);

        assert!(sheets.len() > 1, "56 pictures need several sheets");
        let mut seen = Vec::new();
        for sheet in &sheets {
            assert!(sheet.width <= 2000 && sheet.height <= 2000, "{sheet:?}");
            for placed in &sheet.placed {
                assert!(placed.x + placed.width <= sheet.width, "{placed:?}");
                assert!(placed.y + placed.height <= sheet.height, "{placed:?}");
                assert!(placed.height <= 200, "{placed:?}");
                let (width, height) = sizes[placed.index];
                let aspect = width as f64 / height as f64;
                let drawn = placed.width as f64 / placed.height as f64;
                assert!(
                    (aspect - drawn).abs() / aspect < 0.02,
                    "{placed:?} keeps its shape"
                );
                seen.push(placed.index);
            }
        }
        assert_eq!(
            seen,
            (0..sizes.len()).collect::<Vec<_>>(),
            "each once, in order"
        );
        assert!(layout_sheets(&[], &settings).is_empty());
    }

    #[test]
    fn a_sheet_too_big_for_png_is_written_as_jpeg_under_the_limit() {
        let plain = solid(400, 300, [255, 255, 255]);
        let (bytes, format) = encode_sheet(&plain, 100_000).expect("encode plain");
        assert_eq!(format, SheetFormat::Png);
        assert!(image::load_from_memory(&bytes).is_ok());

        // Noise does not compress: its PNG is far over the limit.
        let mut seed = 0x2545_f491_u32;
        let noisy = RgbImage::from_fn(400, 300, |_, _| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            Rgb([seed as u8, (seed >> 8) as u8, (seed >> 16) as u8])
        });
        let (bytes, format) = encode_sheet(&noisy, 150_000).expect("encode noise");
        assert!(matches!(format, SheetFormat::Jpeg { .. }), "{format:?}");
        assert!(bytes.len() <= 150_000, "{}", bytes.len());
        assert_eq!(
            image::guess_format(&bytes).expect("format"),
            image::ImageFormat::Jpeg
        );
        assert!(encode_sheet(&noisy, 1_000).is_err(), "nothing fits 1 kB");
    }

    #[test]
    fn a_run_writes_images_sheets_and_an_index() {
        let root = scratch("run");
        let reference = root.join("references");
        std::fs::create_dir_all(&reference).expect("create references");
        let rect = probe("controls/ctl-pptx-rect.pptx");
        std::fs::write(
            reference.join("ctl-pptx-rect.pdf"),
            engine_pdf_of(&rect, OfficeFormat::Pptx),
        )
        .expect("write a stand-in reference");
        let list = root.join("list.json");
        std::fs::write(
            &list,
            serde_json::json!([
                {
                    "id": "ctl-pptx-rect", "area": "controls", "source": rect,
                    "reference": "references/ctl-pptx-rect.pdf",
                    "reference_kind": "libreoffice"
                },
                {
                    "id": "sa-xlsx-list-minimal", "area": "smartart",
                    "source": probe("smartart/sa-xlsx-list-minimal.xlsx"),
                    "reference": "references/ctl-pptx-rect.pdf",
                    "reference_kind": "office"
                },
                {
                    "id": "no-reference", "area": "smartart", "source": rect,
                    "reference": "references/absent.pdf",
                    "reference_kind": "libreoffice"
                }
            ])
            .to_string(),
        )
        .expect("write list");
        let out = root.join("out");

        let summary = run(&list, &out, &Settings::default()).expect("run");

        assert_eq!(
            summary,
            Summary {
                entries: 3,
                converted: 2,
                refused: 1,
                errors: 1,
                images: 3,
                sheets: 2,
            }
        );
        let image = out.join("images/controls/ctl-pptx-rect-p1.png");
        let drawn = image::open(&image).expect("open the image");
        assert!(
            drawn.width() > 2 * 1440 && drawn.height() > 810,
            "{} x {}",
            drawn.width(),
            drawn.height()
        );
        assert!(
            out.join("images/smartart/sa-xlsx-list-minimal-p1.png")
                .is_file()
        );
        assert!(out.join("images/smartart/no-reference-p1.png").is_file());
        for sheet in ["sheets/controls-1.png", "sheets/smartart-1.png"] {
            let path = out.join(sheet);
            let bytes = std::fs::metadata(&path).expect("sheet written").len();
            assert!(bytes as usize <= SHEET_MAX_BYTES, "{sheet}: {bytes}");
            let (width, height) = image::image_dimensions(&path).expect("sheet size");
            assert!(width <= DEFAULT_SHEET_PX && height <= DEFAULT_SHEET_PX);
        }

        let index: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(out.join("index.json")).expect("read index.json"),
        )
        .expect("parse index.json");
        let entries = index["entries"].as_array().expect("entries");
        assert_eq!(entries[0]["engine"], "converted");
        assert_eq!(entries[0]["reference_label"], "LibreOffice, not Office");
        assert_eq!(entries[0]["reference_status"], "ok");
        assert_eq!(
            entries[0]["images"][0]["path"],
            "images/controls/ctl-pptx-rect-p1.png"
        );
        assert_eq!(
            entries[0]["images"][0]["bytes"],
            std::fs::metadata(&image).expect("image size").len()
        );
        assert_eq!(entries[1]["engine"], "refused");
        assert_eq!(entries[1]["reason_code"], "anchored_drawing");
        assert_eq!(entries[1]["reference_label"], "Office");
        assert_eq!(entries[2]["reference_status"], "missing");
        assert_eq!(index["sheets"].as_array().expect("sheets").len(), 2);
        let markdown = std::fs::read_to_string(out.join("index.md")).expect("read index.md");
        for needle in [
            "LibreOffice, not Office",
            "| Office |",
            "images/controls/ctl-pptx-rect-p1.png",
            "sheets/smartart-1.png",
            "`anchored_drawing`",
        ] {
            assert!(
                markdown.contains(needle),
                "{needle} missing from {markdown}"
            );
        }

        let again = run(&list, &out, &Settings::default())
            .expect_err("a second run into the same folder would mix images");
        assert!(format!("{again:#}").contains("images"), "{again:#}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_output_folder_is_never_a_tracked_path() {
        let root = scratch("guard");
        let list = root.join("list.json");
        std::fs::write(
            &list,
            serde_json::json!([{
                "id": "ctl-pptx-rect", "area": "controls",
                "source": probe("controls/ctl-pptx-rect.pptx"),
                "reference": "absent.pdf", "reference_kind": "libreoffice"
            }])
            .to_string(),
        )
        .expect("write list");
        let tracked = Path::new(env!("CARGO_MANIFEST_DIR")).join("side-by-side-guard-test");
        let error = run(&list, &tracked, &Settings::default())
            .expect_err("a tracked repository path is refused");
        assert!(format!("{error:#}").contains("tmp/"), "{error:#}");
        assert!(!tracked.exists(), "nothing was written");
        let corpus = repository().join("tests/fixtures/corpus/side-by-side-guard-test");
        assert!(run(&list, &corpus, &Settings::default()).is_err());
        assert!(!corpus.exists(), "nothing was written");
        std::fs::remove_dir_all(&root).ok();
    }
}
