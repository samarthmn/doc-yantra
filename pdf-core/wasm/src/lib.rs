//! WebAssembly bindings for pdf-core Zone 1 (assembly, watermark, generate,
//! meta). The watermark entry points accept the SAME JSON payload DocKosha
//! sends to DocYantra's `/docyantra/pdf/merge` endpoint — the parser below is
//! a faithful port of `parseWatermark` in
//! `doc-yantra/src/modules/pdf/pdf.service.ts` — so callers can switch
//! between the HTTP service and this module without reshaping data.

use base64::Engine;
use js_sys::{Array, Object, Reflect, Uint8Array};
use serde::Deserialize;
use wasm_bindgen::prelude::*;

use pdf_core::page_find::{PhraseLine, PhraseQuery, PhraseResult};
use pdf_core::page_images::{
    ImageLimits, ImagePlacement, MappedRegion, PageImageInfo, PageImages, PercentRegion, PixelRect,
    PointRect, RegionInput,
};
use pdf_core::page_reason::PageReadReason;
use pdf_core::page_text::{PageFailure, PageGeometry};
use pdf_core::redact_types::PageRotation;
use pdf_core::watermark::{Pattern, StampPosition, WatermarkImage, WatermarkSpec};
use pdf_core::{PdfCoreError, redact_types::RedactArea};
use serde_json::{Value, json};

const DEFAULT_COLOR: [u8; 3] = [0x4B, 0x55, 0x63];
const DEFAULT_ROTATION_DEG: f64 = -40.0;

/// Every recoverable failure crosses the wasm boundary as a machine-readable
/// JSON envelope in the `JsError` message: `{"dy":1,"code":…,"message":…}`.
/// `code` is the discriminant consumers branch on (never message prose);
/// `message` keeps the exact legacy text so message-matching callers stay
/// stable; `detail` carries the crate-internal sub-code when one exists.
fn envelope(code: &str, message: &str, detail: Option<&str>) -> JsError {
    let mut payload = serde_json::json!({ "dy": 1, "code": code, "message": message });
    if let Some(detail) = detail {
        payload["detail"] = serde_json::Value::from(detail);
    }
    JsError::new(&payload.to_string())
}

fn core_err(error: PdfCoreError) -> JsError {
    envelope(
        error.stable_code(),
        &error.to_string(),
        error.machine_detail(),
    )
}

fn invalid(message: &str) -> JsError {
    envelope("invalid_input", message, None)
}

fn internal_err(e: impl std::fmt::Display) -> JsError {
    envelope("internal_error", &e.to_string(), None)
}

fn redact_err(error: PdfCoreError) -> JsError {
    let code = error.stable_code();
    let detail = error.machine_detail();
    // Preserve the historical redaction message shapes exactly.
    let message = match &error {
        PdfCoreError::Unsupported(message) => format!("unsupported:{message}"),
        _ => error.to_string(),
    };
    envelope(code, &message, detail)
}

/// Hard ceilings on inputs handed to the wasm engine (Y-6). wasm32 linear
/// memory is capped and practical OOM happens well before that; a merge
/// additionally holds every input plus the merged copy at once. Oversized
/// inputs are rejected here as a NORMAL `JsError` (never an uncatchable trap)
/// instead of risking an OOM-abort that poisons the instance — see the
/// panic/trap contract in CONSUMING.md. These are backstops for direct
/// consumers; operations which still have a service implementation may use it
/// as their fallback, while redaction must be retried with a smaller input.
const MAX_INPUT_BYTES: usize = 100 * 1024 * 1024; // 100 MiB per document
const MAX_MERGE_TOTAL_BYTES: usize = 200 * 1024 * 1024; // 200 MiB per merge set
const MAX_FONT_BYTES: usize = 32 * 1024 * 1024; // 32 MiB per registered face
const MAX_REDACTION_AREAS: usize = 800;

fn guard_input_size(len: usize, limit: usize, what: &str) -> Result<(), JsError> {
    if len > limit {
        return Err(envelope(
            "resource_limit",
            &format!(
                "{what} is {len} bytes, over the {} MiB in-process limit",
                limit / (1024 * 1024)
            ),
            None,
        ));
    }
    Ok(())
}

/// Refuses a serialized result that exceeds the engine output budget before
/// the bytes cross the wasm boundary (the worker layer re-checks the same cap
/// before transferring to the main thread).
fn guard_output(bytes: Vec<u8>) -> Result<Vec<u8>, JsError> {
    pdf_core::output_limit::ensure_output_within_limit(
        bytes.len(),
        pdf_core::output_limit::MAX_OUTPUT_BYTES,
    )
    .map_err(core_err)?;
    Ok(bytes)
}

#[wasm_bindgen(start)]
pub fn init() {
    console_error_panic_hook::set_once();
}

/// Engine version, for logging/diagnostics on the JS side.
#[wasm_bindgen]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

// ---------------------------------------------------------------------------
// DocYantra watermark payload (parseWatermark port)
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct WatermarkPayload {
    pattern: Option<String>,
    rotation_deg: Option<f64>,
    x_spacing_pt: Option<f64>,
    y_spacing_pt: Option<f64>,
    offset_x_pt: Option<f64>,
    offset_y_pt: Option<f64>,
    lines: Option<Vec<serde_json::Value>>,
    color: Option<String>,
    font_size_pt: Option<f64>,
    opacity: Option<f64>,
    content_type: Option<String>,
    image: Option<ImagePayload>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ImagePayload {
    data_url: Option<String>,
    width_pt: Option<f64>,
    height_pt: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedactAreaPayload {
    page_index: u32,
    left: f64,
    top: f64,
    width: f64,
    height: f64,
}

impl From<RedactAreaPayload> for RedactArea {
    fn from(area: RedactAreaPayload) -> Self {
        Self {
            page_index: area.page_index,
            left: area.left,
            top: area.top,
            width: area.width,
            height: area.height,
        }
    }
}

/// Ports DocYantra's `parseHexColor`: 3- or 6-digit hex (with or without
/// leading '#'); anything else falls back to the default gray #4B5563.
fn parse_hex_color(value: Option<&str>) -> [u8; 3] {
    let raw = value.unwrap_or("").trim();
    if raw.is_empty() {
        return DEFAULT_COLOR;
    }
    let hex = raw.strip_prefix('#').unwrap_or(raw);
    let expanded: String = match hex.len() {
        3 if hex.chars().all(|c| c.is_ascii_hexdigit()) => {
            hex.chars().flat_map(|c| [c, c]).collect()
        }
        6 if hex.chars().all(|c| c.is_ascii_hexdigit()) => hex.to_string(),
        _ => return DEFAULT_COLOR,
    };
    let n = u32::from_str_radix(&expanded, 16).unwrap_or(0x4B5563);
    [(n >> 16) as u8, (n >> 8) as u8, n as u8]
}

fn parse_data_url(data_url: &str) -> Option<Vec<u8>> {
    // Mirrors: /^data:image\/[a-zA-Z+]+;base64,(.+)$/
    let rest = data_url.strip_prefix("data:image/")?;
    let (subtype, payload) = rest.split_once(";base64,")?;
    if subtype.is_empty() || !subtype.chars().all(|c| c.is_ascii_alphabetic() || c == '+') {
        return None;
    }
    if payload.is_empty() {
        return None;
    }
    base64::engine::general_purpose::STANDARD
        .decode(payload)
        .ok()
}

/// Builds a [WatermarkSpec] from the DocYantra payload JSON plus optional
/// out-of-band image bytes (the multipart `watermarkImage` equivalent, which
/// takes precedence over `image.dataUrl` exactly like DocYantra).
fn spec_from_payload(
    watermark_json: &str,
    watermark_image: Option<Vec<u8>>,
) -> Result<WatermarkSpec, String> {
    let payload: WatermarkPayload = serde_json::from_str(watermark_json)
        .map_err(|_| "Invalid watermark payload (must be JSON)".to_string())?;

    let lines: Vec<String> = payload
        .lines
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
        .collect();

    let pattern_raw = payload.pattern.as_deref().unwrap_or("single");
    let pattern = if pattern_raw == "grid" || pattern_raw == "diagonal_grid" {
        Pattern::Grid
    } else {
        Pattern::Single
    };
    let rotation_deg = payload
        .rotation_deg
        .unwrap_or(if pattern_raw == "diagonal_grid" {
            DEFAULT_ROTATION_DEG
        } else {
            0.0
        });

    let kind = match payload.content_type.as_deref() {
        Some("image") => "image",
        Some("hybrid") => "hybrid",
        _ => "text",
    };

    let (image_bytes, image_w, image_h) = {
        let (w, h) = payload
            .image
            .as_ref()
            .map(|i| (i.width_pt, i.height_pt))
            .unwrap_or((None, None));
        let bytes = match watermark_image {
            Some(bytes) if !bytes.is_empty() => Some(bytes),
            _ => payload
                .image
                .as_ref()
                .and_then(|i| i.data_url.as_deref())
                .and_then(parse_data_url),
        };
        (bytes, w, h)
    };

    if kind != "text" && image_bytes.is_none() {
        return Err("Image watermark type requires watermarkImage or image.dataUrl".to_string());
    }

    // parseWatermark's effectiveLines: image-only keeps lines empty; any
    // other kind falls back to CONFIDENTIAL when no lines are present.
    let effective_lines: Vec<String> = if kind == "image" {
        Vec::new()
    } else if lines.is_empty() {
        vec!["CONFIDENTIAL".to_string()]
    } else {
        lines
    };

    // pdf-core derives text/image/hybrid from (image, lines) presence, and
    // DocYantra never draws text for contentType=image — so image-only specs
    // pass empty lines, matching the TS drawAt behavior.
    let image = if kind == "text" {
        None
    } else {
        image_bytes.map(|bytes| WatermarkImage {
            bytes,
            // Absent payload values become NaN so pdf-core's clamp falls
            // back to DocYantra's 180pt default.
            width_pt: image_w.unwrap_or(f64::NAN),
            height_pt: image_h.unwrap_or(f64::NAN),
        })
    };

    Ok(WatermarkSpec {
        pattern,
        rotation_deg: if rotation_deg.is_finite() {
            rotation_deg
        } else {
            0.0
        },
        // Absent spacing = auto (page-proportional Letter-calibrated grid);
        // explicit payload values keep the historical fixed lattice.
        x_spacing_pt: payload.x_spacing_pt.unwrap_or(f64::NAN),
        y_spacing_pt: payload.y_spacing_pt.unwrap_or(f64::NAN),
        offset_x_pt: payload.offset_x_pt.unwrap_or(0.0),
        offset_y_pt: payload.offset_y_pt.unwrap_or(0.0),
        lines: effective_lines,
        color: parse_hex_color(payload.color.as_deref()),
        font_size_pt: payload.font_size_pt.unwrap_or(14.0),
        opacity: payload.opacity.unwrap_or(0.65),
        image,
    })
}

// ---------------------------------------------------------------------------
// Exports
// ---------------------------------------------------------------------------

/// Adds an embeddable font to the process-global registry. The generated JS
/// glue applies the same limit before copying `bytes` into wasm linear memory;
/// this Rust check is defense in depth for direct wasm callers.
#[wasm_bindgen]
pub fn register_font(bytes: &[u8]) -> Result<(), JsError> {
    if bytes.len() > MAX_FONT_BYTES {
        return Err(envelope(
            "resource_limit",
            &format!(
                "font is {} bytes, over the 32 MiB in-process limit",
                bytes.len()
            ),
            None,
        ));
    }
    pdf_core::embed_font::register_font(bytes).map_err(core_err)
}

/// Merges one or more PDFs and optionally applies a watermark — the local
/// equivalent of DocYantra's `POST /docyantra/pdf/merge`. `watermark_json`
/// is the same JSON string the app puts in the multipart `watermark` field;
/// `watermark_image` is the optional `watermarkImage` file's bytes.
#[wasm_bindgen]
pub fn merge_pdfs(
    pdfs: Vec<js_sys::Uint8Array>,
    watermark_json: Option<String>,
    watermark_image: Option<Vec<u8>>,
) -> Result<Vec<u8>, JsError> {
    if pdfs.is_empty() {
        return Err(invalid("At least one PDF is required"));
    }
    // Size-check BEFORE copying into linear memory (Y-6).
    let total: usize = pdfs.iter().map(|p| p.length() as usize).sum();
    guard_input_size(total, MAX_MERGE_TOTAL_BYTES, "merge input set")?;
    for (index, p) in pdfs.iter().enumerate() {
        guard_input_size(
            p.length() as usize,
            MAX_INPUT_BYTES,
            &format!("PDF {}", index + 1),
        )?;
    }
    if let Some(bytes) = watermark_image.as_ref() {
        guard_input_size(bytes.len(), MAX_INPUT_BYTES, "watermark image")?;
    }
    let buffers: Vec<Vec<u8>> = pdfs.iter().map(|p| p.to_vec()).collect();
    for (index, bytes) in buffers.iter().enumerate() {
        let pages = pdf_core::meta::page_count(bytes).map_err(|e| {
            envelope(
                e.stable_code(),
                &format!("PDF {} is not valid: {e}", index + 1),
                e.machine_detail(),
            )
        })?;
        if pages == 0 {
            return Err(invalid(&format!("PDF {} is empty", index + 1)));
        }
    }

    let merged: Vec<u8> = if buffers.len() == 1 {
        // Single input passes through untouched (DocYantra parity); the
        // watermark step below still applies when a payload is present.
        buffers.into_iter().next().unwrap_or_default()
    } else {
        let refs: Vec<&[u8]> = buffers.iter().map(Vec::as_slice).collect();
        pdf_core::assembly::merge(&refs).map_err(core_err)?
    };

    match watermark_json {
        Some(json) if !json.trim().is_empty() => {
            let spec = spec_from_payload(&json, watermark_image).map_err(|e| invalid(&e))?;
            pdf_core::watermark::apply_watermark(&merged, &spec)
                .map_err(core_err)
                .and_then(guard_output)
        }
        _ => guard_output(merged),
    }
}

/// Applies a DocYantra-payload watermark to a single PDF.
#[wasm_bindgen]
pub fn apply_watermark(
    pdf: &[u8],
    watermark_json: &str,
    watermark_image: Option<Vec<u8>>,
) -> Result<Vec<u8>, JsError> {
    guard_input_size(pdf.len(), MAX_INPUT_BYTES, "PDF")?;
    if let Some(bytes) = watermark_image.as_ref() {
        guard_input_size(bytes.len(), MAX_INPUT_BYTES, "watermark image")?;
    }
    let spec = spec_from_payload(watermark_json, watermark_image).map_err(|e| invalid(&e))?;
    pdf_core::watermark::apply_watermark(pdf, &spec)
        .map_err(core_err)
        .and_then(guard_output)
}

/// Permanently redacts service-compatible percentage areas from a PDF.
///
/// `areas_json` must be an array of
/// `{pageIndex,left,top,width,height}` objects measured on displayed pages.
#[wasm_bindgen]
pub fn redact_pdf(pdf: &[u8], areas_json: &str) -> Result<Vec<u8>, JsError> {
    let areas = parse_redact_areas(pdf, areas_json)?;
    let output = pdf_core::redact_pure::redact_pure(pdf, &areas).map_err(redact_err)?;
    guard_output(output.pdf)
}

/// Permanently redacts service-compatible percentage areas and returns the
/// complete core report, including conservative whole-object removal notices.
/// This additive export preserves `redact_pdf` compatibility for callers that
/// only consume rewritten PDF bytes.
#[wasm_bindgen]
pub fn redact_pdf_with_report(pdf: &[u8], areas_json: &str) -> Result<JsValue, JsError> {
    let areas = parse_redact_areas(pdf, areas_json)?;
    let output = pdf_core::redact_pure::redact_pure(pdf, &areas).map_err(redact_err)?;
    let pdf_bytes = guard_output(output.pdf)?;

    let report = Object::new();
    Reflect::set(
        &report,
        &JsValue::from_str("pdf"),
        &Uint8Array::from(pdf_bytes.as_slice()).into(),
    )
    .map_err(|_| JsError::new("could not construct redaction report"))?;
    Reflect::set(
        &report,
        &JsValue::from_str("pageCount"),
        &JsValue::from_f64(f64::from(output.page_count)),
    )
    .map_err(|_| JsError::new("could not construct redaction report"))?;
    let warnings = Array::new();
    for warning in output.warnings {
        let item = Object::new();
        Reflect::set(
            &item,
            &JsValue::from_str("code"),
            &JsValue::from_str(warning.code.as_str()),
        )
        .map_err(|_| JsError::new("could not construct redaction warning code"))?;
        Reflect::set(
            &item,
            &JsValue::from_str("page"),
            &JsValue::from_f64(f64::from(warning.page)),
        )
        .map_err(|_| JsError::new("could not construct redaction warning page"))?;
        Reflect::set(
            &item,
            &JsValue::from_str("kind"),
            &JsValue::from_str(warning.kind.as_str()),
        )
        .map_err(|_| JsError::new("could not construct redaction warning kind"))?;
        Reflect::set(
            &item,
            &JsValue::from_str("message"),
            &JsValue::from_str(&warning.message),
        )
        .map_err(|_| JsError::new("could not construct redaction warning message"))?;
        warnings.push(&item);
    }
    Reflect::set(&report, &JsValue::from_str("warnings"), &warnings.into())
        .map_err(|_| JsError::new("could not construct redaction report"))?;
    Ok(report.into())
}

fn parse_redact_areas(pdf: &[u8], areas_json: &str) -> Result<Vec<RedactArea>, JsError> {
    guard_input_size(pdf.len(), MAX_INPUT_BYTES, "PDF")?;
    guard_input_size(areas_json.len(), MAX_INPUT_BYTES, "redaction JSON")?;
    let payload: Vec<RedactAreaPayload> = serde_json::from_str(areas_json)
        .map_err(|_| invalid("Invalid redaction payload (must be a JSON array)"))?;
    if payload.is_empty() {
        return Err(invalid("redactions must be a non-empty array"));
    }
    guard_redact_area_count(payload.len()).map_err(core_err)?;
    for (index, area) in payload.iter().enumerate() {
        if area.left < 0.0 || area.top < 0.0 || area.width <= 0.0 || area.height <= 0.0 {
            return Err(invalid(&format!(
                "redactions[{index}] must have positive size and non-negative position"
            )));
        }
        if area.left > 100.0 || area.top > 100.0 || area.width > 100.0 || area.height > 100.0 {
            return Err(invalid(&format!(
                "redactions[{index}] values must be within 0..100"
            )));
        }
        if area.left + area.width > 100.0 || area.top + area.height > 100.0 {
            return Err(invalid(&format!("redactions[{index}] exceeds page bounds")));
        }
    }
    Ok(payload.into_iter().map(Into::into).collect())
}

fn guard_redact_area_count(count: usize) -> pdf_core::Result<()> {
    if count > MAX_REDACTION_AREAS {
        return Err(PdfCoreError::ResourceLimit(format!(
            "redaction area count {count} exceeds limit {MAX_REDACTION_AREAS}"
        )));
    }
    Ok(())
}

/// CSV bytes → paginated PDF table (replaces the csv→HTML→Chromium route,
/// which forced landscape:'true' — landscape Letter matches that output).
#[wasm_bindgen]
pub fn csv_to_pdf(csv: &[u8]) -> Result<Vec<u8>, JsError> {
    guard_input_size(csv.len(), MAX_INPUT_BYTES, "CSV")?;
    let opts = pdf_core::generate::DocOptions {
        page_size: pdf_core::generate::PageSize::LetterLandscape,
        ..pdf_core::generate::DocOptions::default()
    };
    pdf_core::generate::csv_to_pdf(csv, &opts)
        .map_err(core_err)
        .and_then(guard_output)
}

/// Markdown → PDF (replaces the md→HTML→Chromium route).
#[wasm_bindgen]
pub fn markdown_to_pdf(markdown: &str) -> Result<Vec<u8>, JsError> {
    guard_input_size(markdown.len(), MAX_INPUT_BYTES, "Markdown")?;
    pdf_core::generate::markdown_to_pdf(markdown, &pdf_core::generate::DocOptions::default())
        .map_err(core_err)
        .and_then(guard_output)
}

/// Plain text → PDF.
#[wasm_bindgen]
pub fn text_to_pdf(text: &str) -> Result<Vec<u8>, JsError> {
    guard_input_size(text.len(), MAX_INPUT_BYTES, "text")?;
    pdf_core::generate::text_to_pdf(text, &pdf_core::generate::DocOptions::default())
        .map_err(core_err)
        .and_then(guard_output)
}

/// Page count of a PDF (errors on invalid/encrypted documents).
#[wasm_bindgen]
pub fn page_count(pdf: &[u8]) -> Result<u32, JsError> {
    guard_input_size(pdf.len(), MAX_INPUT_BYTES, "PDF")?;
    pdf_core::meta::page_count(pdf).map_err(core_err)
}

/// Structural validation; returns `{"pageCount":n,"version":"1.7","encrypted":false}`.
#[wasm_bindgen]
pub fn validate_pdf(pdf: &[u8]) -> Result<String, JsError> {
    guard_input_size(pdf.len(), MAX_INPUT_BYTES, "PDF")?;
    let info = pdf_core::meta::validate(pdf).map_err(core_err)?;
    Ok(format!(
        "{{\"pageCount\":{},\"version\":{},\"encrypted\":{}}}",
        info.page_count,
        serde_json::to_string(&info.version).map_err(internal_err)?,
        info.encrypted
    ))
}

// ---------------------------------------------------------------------------
// DK-23: page tools, stamps, metadata and images to PDF. Each PDF export
// takes `(pdf, options_json)` like `redact_pdf`; page numbers are 1-based.
// ---------------------------------------------------------------------------

/// Largest options JSON the page-tool exports accept.
const MAX_OPTIONS_JSON_BYTES: usize = 1024 * 1024;
/// Most parts `split_pdf` makes and most pictures `images_to_pdf` takes.
const MAX_PARTS_OR_PICTURES: usize = 1_000;
/// Longest page list `extract_pages`, `delete_pages`, `reorder_pages` and
/// `rotate_pages` accept.
const MAX_PAGE_LIST: usize = 10_000;

fn parse_options<T: serde::de::DeserializeOwned>(
    pdf_len: usize,
    options_json: &str,
    what: &str,
) -> Result<T, JsError> {
    guard_input_size(pdf_len, MAX_INPUT_BYTES, "PDF")?;
    guard_input_size(
        options_json.len(),
        MAX_OPTIONS_JSON_BYTES,
        &format!("{what} options"),
    )?;
    serde_json::from_str(options_json).map_err(|e| invalid(&format!("invalid {what} options: {e}")))
}

fn guard_page_list(len: usize) -> Result<(), JsError> {
    if len > MAX_PAGE_LIST {
        return Err(envelope(
            "resource_limit",
            &format!("page list has {len} entries, over the {MAX_PAGE_LIST} limit"),
            None,
        ));
    }
    Ok(())
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "kebab-case")]
enum PositionPayload {
    BottomRight,
    BottomCenter,
    BottomLeft,
    TopRight,
    TopCenter,
    TopLeft,
}

impl From<PositionPayload> for StampPosition {
    fn from(position: PositionPayload) -> Self {
        match position {
            PositionPayload::BottomRight => StampPosition::BottomRight,
            PositionPayload::BottomCenter => StampPosition::BottomCenter,
            PositionPayload::BottomLeft => StampPosition::BottomLeft,
            PositionPayload::TopRight => StampPosition::TopRight,
            PositionPayload::TopCenter => StampPosition::TopCenter,
            PositionPayload::TopLeft => StampPosition::TopLeft,
        }
    }
}

const DEFAULT_STAMP_SIZE_PT: f64 = 10.0;

fn stamp_size(font_size_pt: Option<f64>) -> Result<f64, JsError> {
    let size = font_size_pt.unwrap_or(DEFAULT_STAMP_SIZE_PT);
    if !size.is_finite() || !(6.0..=72.0).contains(&size) {
        return Err(invalid("fontSizePt must be between 6 and 72"));
    }
    Ok(size)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StampOptions {
    #[serde(default)]
    template: Option<String>,
    #[serde(default)]
    position: Option<PositionPayload>,
    #[serde(default)]
    font_size_pt: Option<f64>,
    #[serde(default)]
    start_at: Option<u32>,
}

/// Stamps page numbers. Options: `{"template": "Page {page} of {total}",
/// "position": "bottom-right", "fontSizePt": 6..72, "startAt": 1}`, each
/// optional (defaults `{page}`, bottom-right, 10, 1).
#[wasm_bindgen]
pub fn stamp_page_numbers(pdf: &[u8], options_json: &str) -> Result<Vec<u8>, JsError> {
    let options: StampOptions = parse_options(pdf.len(), options_json, "stamp")?;
    let size = stamp_size(options.font_size_pt)?;
    pdf_core::watermark::stamp_page_numbers(
        pdf,
        options.template.as_deref().unwrap_or("{page}"),
        options.position.map(Into::into).unwrap_or_default(),
        size,
        options.start_at.unwrap_or(1),
    )
    .map_err(core_err)
    .and_then(guard_output)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BatesOptions {
    #[serde(default)]
    prefix: Option<String>,
    #[serde(default)]
    suffix: Option<String>,
    #[serde(default)]
    digits: Option<u32>,
    #[serde(default)]
    start_at: Option<u32>,
    #[serde(default)]
    position: Option<PositionPayload>,
    #[serde(default)]
    font_size_pt: Option<f64>,
}

/// Stamps Bates numbers `<prefix><number><suffix>`. Options: `{"prefix",
/// "suffix", "digits": 1..16, "startAt", "position", "fontSizePt"}`, each
/// optional (defaults "", "", 6, 1, bottom-right, 10).
#[wasm_bindgen]
pub fn stamp_bates(pdf: &[u8], options_json: &str) -> Result<Vec<u8>, JsError> {
    let options: BatesOptions = parse_options(pdf.len(), options_json, "Bates")?;
    let size = stamp_size(options.font_size_pt)?;
    pdf_core::watermark::stamp_bates(
        pdf,
        options.prefix.as_deref().unwrap_or(""),
        options.suffix.as_deref().unwrap_or(""),
        options.digits.unwrap_or(6),
        options.start_at.unwrap_or(1),
        options.position.map(Into::into).unwrap_or_default(),
        size,
    )
    .map_err(core_err)
    .and_then(guard_output)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PagesOptions {
    pages: Vec<u32>,
}

/// A new PDF with only `{"pages": [1, 3]}`, in that order, rebuilt from those
/// pages only.
#[wasm_bindgen]
pub fn extract_pages(pdf: &[u8], options_json: &str) -> Result<Vec<u8>, JsError> {
    let options: PagesOptions = parse_options(pdf.len(), options_json, "extract")?;
    guard_page_list(options.pages.len())?;
    pdf_core::assembly::extract_pages(pdf, &options.pages)
        .map_err(core_err)
        .and_then(guard_output)
}

/// A new PDF without `{"pages": [2]}`, rebuilt from the kept pages only.
#[wasm_bindgen]
pub fn delete_pages(pdf: &[u8], options_json: &str) -> Result<Vec<u8>, JsError> {
    let options: PagesOptions = parse_options(pdf.len(), options_json, "delete")?;
    guard_page_list(options.pages.len())?;
    pdf_core::assembly::delete_pages(pdf, &options.pages)
        .map_err(core_err)
        .and_then(guard_output)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrderOptions {
    order: Vec<u32>,
}

/// Reorders pages to `{"order": [3, 1, 2]}` (every page exactly once).
#[wasm_bindgen]
pub fn reorder_pages(pdf: &[u8], options_json: &str) -> Result<Vec<u8>, JsError> {
    let options: OrderOptions = parse_options(pdf.len(), options_json, "reorder")?;
    guard_page_list(options.order.len())?;
    pdf_core::assembly::reorder_pages(pdf, &options.order)
        .map_err(core_err)
        .and_then(guard_output)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RotateOptions {
    pages: Vec<u32>,
    degrees: i32,
}

/// Turns `{"pages": [2], "degrees": 90 | 180 | 270}` clockwise.
#[wasm_bindgen]
pub fn rotate_pages(pdf: &[u8], options_json: &str) -> Result<Vec<u8>, JsError> {
    let options: RotateOptions = parse_options(pdf.len(), options_json, "rotate")?;
    guard_page_list(options.pages.len())?;
    if !matches!(options.degrees, 90 | 180 | 270) {
        return Err(invalid("degrees must be 90, 180 or 270"));
    }
    pdf_core::assembly::rotate_pages(pdf, Some(&options.pages), options.degrees)
        .map_err(core_err)
        .and_then(guard_output)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoOptions {}

/// Splits a PDF into one PDF per page (options `{}`); returns an array of
/// byte arrays. More than 1,000 pages, or parts adding up to more than
/// 200 MiB, fail with `resource_limit`.
#[wasm_bindgen]
pub fn split_pdf(pdf: &[u8], options_json: &str) -> Result<JsValue, JsError> {
    let _: NoOptions = parse_options(pdf.len(), options_json, "split")?;
    let parts =
        pdf_core::assembly::split_limited(pdf, MAX_PARTS_OR_PICTURES, MAX_MERGE_TOTAL_BYTES)
            .map_err(core_err)?;
    let array = Array::new();
    for part in parts {
        array.push(&Uint8Array::from(part.as_slice()).into());
    }
    Ok(array.into())
}

/// Reads metadata (options `{}`): `{"title", "author", "subject",
/// "keywords", "creator", "producer", "hasXmp"}`, missing fields as `null`.
/// Files that open without a password are read.
#[wasm_bindgen]
pub fn get_metadata(pdf: &[u8], options_json: &str) -> Result<JsValue, JsError> {
    let _: NoOptions = parse_options(pdf.len(), options_json, "metadata")?;
    let report = pdf_core::meta::read_metadata(pdf).map_err(core_err)?;
    let out = Object::new();
    let metadata = &report.metadata;
    for (key, value) in [
        ("title", &metadata.title),
        ("author", &metadata.author),
        ("subject", &metadata.subject),
        ("keywords", &metadata.keywords),
        ("creator", &metadata.creator),
        ("producer", &metadata.producer),
    ] {
        let value = value.as_deref().map_or(JsValue::NULL, JsValue::from_str);
        Reflect::set(&out, &JsValue::from_str(key), &value)
            .map_err(|_| JsError::new("could not construct metadata"))?;
    }
    Reflect::set(
        &out,
        &JsValue::from_str("hasXmp"),
        &JsValue::from_bool(report.has_xmp),
    )
    .map_err(|_| JsError::new("could not construct metadata"))?;
    Ok(out.into())
}

/// A string sets the field, `null` clears it, a missing key leaves it alone.
fn field_update<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<pdf_core::meta::FieldUpdate, D::Error> {
    Ok(match Option::<String>::deserialize(deserializer)? {
        Some(value) => pdf_core::meta::FieldUpdate::Set(value),
        None => pdf_core::meta::FieldUpdate::Clear,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MetadataOptions {
    #[serde(default, deserialize_with = "field_update")]
    title: pdf_core::meta::FieldUpdate,
    #[serde(default, deserialize_with = "field_update")]
    author: pdf_core::meta::FieldUpdate,
    #[serde(default, deserialize_with = "field_update")]
    subject: pdf_core::meta::FieldUpdate,
    #[serde(default, deserialize_with = "field_update")]
    keywords: pdf_core::meta::FieldUpdate,
    #[serde(default, deserialize_with = "field_update")]
    creator: pdf_core::meta::FieldUpdate,
    #[serde(default, deserialize_with = "field_update")]
    producer: pdf_core::meta::FieldUpdate,
}

/// Writes metadata `{"title", "author", "subject", "keywords", "creator",
/// "producer"}`: a string sets, `null` clears, a missing key keeps. An
/// existing XMP packet is kept in step with the Info dictionary.
#[wasm_bindgen]
pub fn set_metadata(pdf: &[u8], options_json: &str) -> Result<Vec<u8>, JsError> {
    let options: MetadataOptions = parse_options(pdf.len(), options_json, "metadata")?;
    let update = pdf_core::meta::MetadataUpdate {
        title: options.title,
        author: options.author,
        subject: options.subject,
        keywords: options.keywords,
        creator: options.creator,
        producer: options.producer,
    };
    pdf_core::meta::update_metadata(pdf, &update)
        .map_err(core_err)
        .and_then(guard_output)
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "camelCase")]
enum PageSizePayload {
    Letter,
    LetterLandscape,
    A4,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PictureOptions {
    #[serde(default)]
    page_size: Option<PageSizePayload>,
    #[serde(default)]
    margin_pt: Option<f64>,
}

/// One picture per page (PNG, JPEG, WebP, GIF, TIFF), taken the way
/// `merge_pdfs` takes PDFs. Options: `{"pageSize": "letter" |
/// "letterLandscape" | "a4", "marginPt": number}`, each optional. More than
/// 1,000 pictures, a picture over 50 megapixels, or a PDF over 200 MiB fail
/// with `resource_limit`.
#[wasm_bindgen]
pub fn images_to_pdf(
    images: Vec<js_sys::Uint8Array>,
    options_json: &str,
) -> Result<Vec<u8>, JsError> {
    if images.is_empty() {
        return Err(invalid("At least one picture is required"));
    }
    if images.len() > MAX_PARTS_OR_PICTURES {
        return Err(envelope(
            "resource_limit",
            &format!(
                "{} pictures, over the {MAX_PARTS_OR_PICTURES} picture limit",
                images.len()
            ),
            None,
        ));
    }
    // Size-check BEFORE copying into linear memory (Y-6).
    let total: usize = images.iter().map(|p| p.length() as usize).sum();
    guard_input_size(total, MAX_MERGE_TOTAL_BYTES, "picture set")?;
    for (index, picture) in images.iter().enumerate() {
        guard_input_size(
            picture.length() as usize,
            MAX_INPUT_BYTES,
            &format!("picture {}", index + 1),
        )?;
    }
    guard_input_size(
        options_json.len(),
        MAX_OPTIONS_JSON_BYTES,
        "picture options",
    )?;
    let options: PictureOptions = serde_json::from_str(options_json)
        .map_err(|e| invalid(&format!("invalid picture options: {e}")))?;
    let defaults = pdf_core::generate::DocOptions::default();
    let opts = pdf_core::generate::DocOptions {
        page_size: match options.page_size {
            Some(PageSizePayload::LetterLandscape) => pdf_core::generate::PageSize::LetterLandscape,
            Some(PageSizePayload::A4) => pdf_core::generate::PageSize::A4,
            Some(PageSizePayload::Letter) | None => pdf_core::generate::PageSize::Letter,
        },
        margin_pt: options.margin_pt.unwrap_or(defaults.margin_pt),
        ..defaults
    };
    let buffers: Vec<Vec<u8>> = images.iter().map(|p| p.to_vec()).collect();
    let refs: Vec<&[u8]> = buffers.iter().map(Vec::as_slice).collect();
    pdf_core::generate::images_to_pdf_limited(
        &refs,
        &opts,
        MAX_PARTS_OR_PICTURES,
        MAX_MERGE_TOTAL_BYTES,
    )
    .map_err(core_err)
    .and_then(guard_output)
}

// ---------------------------------------------------------------------------
// DK-82 items 16 and 17: page text, page images and region mapping. Pages are
// zero-based here (`pageIndexes`, `pageIndex`), like redaction areas. Results
// are plain objects with camelCase keys; per-page problems are reported on the
// page (`failure`), document problems as the usual error envelope.
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PageTextOptionsPayload {
    #[serde(default)]
    page_indexes: Option<Vec<u32>>,
    #[serde(default)]
    regions: Vec<RedactAreaPayload>,
    #[serde(default)]
    phrases: Vec<PhraseQueryPayload>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PhraseQueryPayload {
    page_index: u32,
    text: String,
}

impl From<PhraseQueryPayload> for PhraseQuery {
    fn from(phrase: PhraseQueryPayload) -> Self {
        Self {
            page_index: phrase.page_index,
            text: phrase.text,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PageImagesOptionsPayload {
    #[serde(default)]
    page_indexes: Option<Vec<u32>>,
    #[serde(default)]
    max_pixels: Option<u64>,
    #[serde(default)]
    max_image_bytes: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PageImageOptionsPayload {
    page_index: u32,
    image_index: u32,
    #[serde(default)]
    max_pixels: Option<u64>,
    #[serde(default)]
    max_image_bytes: Option<usize>,
}

fn image_limits(max_pixels: Option<u64>, max_image_bytes: Option<usize>) -> ImageLimits {
    let defaults = ImageLimits::default();
    ImageLimits {
        max_pixels: max_pixels.unwrap_or(defaults.max_pixels),
        max_image_bytes: max_image_bytes.unwrap_or(defaults.max_image_bytes),
    }
}

fn json_to_js(value: &Value) -> Result<JsValue, JsError> {
    let text = value.to_string();
    pdf_core::output_limit::ensure_output_within_limit(
        text.len(),
        pdf_core::output_limit::MAX_OUTPUT_BYTES,
    )
    .map_err(core_err)?;
    js_sys::JSON::parse(&text).map_err(|_| internal_err("could not construct result object"))
}

fn geometry_json(geometry: &PageGeometry) -> Value {
    let (width, height) = geometry.displayed_size();
    json!({
        "box": {
            "left": geometry.box_left,
            "bottom": geometry.box_bottom,
            "width": geometry.width,
            "height": geometry.height,
        },
        "rotation": geometry.rotation_degrees(),
        "displayedWidth": width,
        "displayedHeight": height,
    })
}

fn optional_geometry_json(geometry: Option<&PageGeometry>) -> Value {
    geometry.map_or(Value::Null, geometry_json)
}

fn failure_json(failure: Option<&PageFailure>) -> Value {
    failure.map_or(Value::Null, |failure| {
        json!({
            "kind": failure.kind.as_str(),
            "code": failure.code,
            "message": failure.message,
        })
    })
}

fn reason_json(reason: Option<PageReadReason>) -> Value {
    reason.map_or(Value::Null, |reason| Value::from(reason.as_str()))
}

fn percent_json(region: &PercentRegion) -> Value {
    json!({
        "left": region.left,
        "top": region.top,
        "width": region.width,
        "height": region.height,
    })
}

fn points_json(rect: &PointRect) -> Value {
    json!({
        "left": rect.left,
        "bottom": rect.bottom,
        "width": rect.width,
        "height": rect.height,
    })
}

fn pixels_json(rect: Option<&PixelRect>) -> Value {
    rect.map_or(Value::Null, |rect| {
        json!({
            "x": rect.x,
            "y": rect.y,
            "width": rect.width,
            "height": rect.height,
        })
    })
}

fn phrase_line_json(line: &PhraseLine) -> Value {
    json!({
        "area": percent_json(&line.area),
        "redactArea": percent_json(&line.redact_area),
    })
}

fn phrase_json(phrase: &PhraseResult) -> Value {
    let places: Vec<Value> = phrase
        .places
        .iter()
        .map(|place| json!({ "lines": place.lines.iter().map(phrase_line_json).collect::<Vec<_>>() }))
        .collect();
    json!({
        "index": phrase.index,
        "pageIndex": phrase.page_index,
        "reason": reason_json(phrase.reason),
        "places": places,
    })
}

fn image_info_json(image: &PageImageInfo) -> Value {
    json!({
        "imageIndex": image.image_index,
        "origin": image.origin.as_str(),
        "pixelWidth": image.pixel_width,
        "pixelHeight": image.pixel_height,
        "bitsPerComponent": image.bits_per_component,
        "colorSpace": image.color_space,
        "filters": image.filters,
        "hasMask": image.has_mask,
        "matrix": image.matrix,
        "points": points_json(&image.points),
        "percent": percent_json(&image.percent),
        "status": image.status.as_str(),
        "reason": image.reason,
        "format": image.format.map(|format| format.as_str()),
        "mimeType": image.format.map(|format| format.mime_type()),
        "byteLength": image.byte_length,
        "drawRefusal": reason_json(image.draw_refusal),
    })
}

fn page_images_json(page: &PageImages) -> Value {
    json!({
        "pageIndex": page.page_index,
        "page": optional_geometry_json(page.geometry.as_ref()),
        "failure": failure_json(page.failure.as_ref()),
        "hasVisibleText": page.has_visible_text,
        "needsRecognition": page.needs_recognition,
        "reason": reason_json(page.reason),
        "hasCommentText": page.has_comment_text,
        "imageAvailable": page.image_available,
        "empty": page.empty,
        "images": page.images.iter().map(image_info_json).collect::<Vec<_>>(),
        "leftOutImages": page.left_out_images,
    })
}

/// Reads the visible text of each page. Options (each optional):
/// `{"pageIndexes": [0, 1], "regions": [{"pageIndex", "left", "top",
/// "width", "height"}], "phrases": [{"pageIndex", "text"}]}` — zero-based
/// pages (default all, at most 2,000 per call), up to 800 displayed-percent
/// regions on those pages whose text is also returned, and up to 200 phrases
/// to find on those pages. Result: `{pageCount, pages: [{pageIndex, page,
/// failure, text, hasVisibleText, imageOnly, needsRecognition, reason,
/// hasCommentText, empty, visibleImages, leftOut: {invisible, clipped,
/// covered, outsidePage, unmapped}}], regions: [{index, pageIndex, failure,
/// text, glyphCount, hiddenGlyphCount}], phrases: [{index, pageIndex, reason,
/// places: [{lines: [{area, redactArea}]}]}]}`.
#[wasm_bindgen]
pub fn page_text(pdf: &[u8], options_json: &str) -> Result<JsValue, JsError> {
    let options: PageTextOptionsPayload = parse_options(pdf.len(), options_json, "page text")?;
    if let Some(pages) = &options.page_indexes {
        guard_page_list(pages.len())?;
    }
    if options.regions.len() > pdf_core::page_text::MAX_REGION_QUERIES {
        return Err(envelope(
            "resource_limit",
            &format!(
                "{} regions, over the {} region limit",
                options.regions.len(),
                pdf_core::page_text::MAX_REGION_QUERIES
            ),
            None,
        ));
    }
    if options.phrases.len() > pdf_core::page_find::MAX_PHRASES_PER_CALL {
        return Err(envelope(
            "resource_limit",
            &format!(
                "{} phrases, over the {} phrase limit",
                options.phrases.len(),
                pdf_core::page_find::MAX_PHRASES_PER_CALL
            ),
            None,
        ));
    }
    let core_options = pdf_core::page_text::PageTextOptions {
        pages: options.page_indexes,
        regions: options.regions.into_iter().map(Into::into).collect(),
        phrases: options.phrases.into_iter().map(Into::into).collect(),
    };
    let document = pdf_core::page_text::page_text(pdf, &core_options).map_err(core_err)?;
    let pages: Vec<Value> = document
        .pages
        .iter()
        .map(|page| {
            json!({
                "pageIndex": page.page_index,
                "page": optional_geometry_json(page.geometry.as_ref()),
                "failure": failure_json(page.failure.as_ref()),
                "text": page.text,
                "hasVisibleText": page.has_visible_text,
                "imageOnly": page.image_only,
                "needsRecognition": page.needs_recognition,
                "reason": reason_json(page.reason),
                "hasCommentText": page.has_comment_text,
                "empty": page.empty,
                "visibleImages": page.visible_images,
                "leftOut": {
                    "invisible": page.left_out.invisible,
                    "clipped": page.left_out.clipped,
                    "covered": page.left_out.covered,
                    "outsidePage": page.left_out.outside_page,
                    "unmapped": page.left_out.unmapped,
                },
            })
        })
        .collect();
    let regions: Vec<Value> = document
        .regions
        .iter()
        .map(|region| {
            json!({
                "index": region.index,
                "pageIndex": region.page_index,
                "failure": failure_json(region.failure.as_ref()),
                "text": region.text,
                "glyphCount": region.glyph_count,
                "hiddenGlyphCount": region.hidden_glyph_count,
            })
        })
        .collect();
    json_to_js(&json!({
        "pageCount": document.page_count,
        "pages": pages,
        "regions": regions,
        "phrases": document.phrases.iter().map(phrase_json).collect::<Vec<_>>(),
    }))
}

/// Lists the images each page draws, without bytes. Options (each optional):
/// `{"pageIndexes": [0], "maxPixels": 50000000, "maxImageBytes": 33554432}`
/// (zero-based pages, default all, at most 2,000 pages and 1,000 images per
/// call). Result: `{pageCount, pages: [{pageIndex, page, failure,
/// hasVisibleText, needsRecognition, reason, hasCommentText, imageAvailable,
/// empty, images: [...], leftOutImages}]}`; each image has `status` `ok` |
/// `unreadable` | `too_large` and, when not ok, a `reason`, and a
/// `drawRefusal` when a viewer cannot draw it completely.
#[wasm_bindgen]
pub fn page_images(pdf: &[u8], options_json: &str) -> Result<JsValue, JsError> {
    let options: PageImagesOptionsPayload = parse_options(pdf.len(), options_json, "page images")?;
    if let Some(pages) = &options.page_indexes {
        guard_page_list(pages.len())?;
    }
    let core_options = pdf_core::page_images::PageImagesOptions {
        pages: options.page_indexes,
        limits: image_limits(options.max_pixels, options.max_image_bytes),
    };
    let document = pdf_core::page_images::page_images(pdf, &core_options).map_err(core_err)?;
    json_to_js(&json!({
        "pageCount": document.page_count,
        "pages": document.pages.iter().map(page_images_json).collect::<Vec<_>>(),
    }))
}

/// Returns one image with its bytes. Options: `{"pageIndex", "imageIndex",
/// "maxPixels"?, "maxImageBytes"?}` (indexes as listed by `page_images`).
/// Result: `{pageIndex, page, image, bytes}`; `bytes` is a `Uint8Array` of
/// JPEG or PNG data when `image.status` is `ok`, otherwise `null`.
#[wasm_bindgen]
pub fn page_image(pdf: &[u8], options_json: &str) -> Result<JsValue, JsError> {
    let options: PageImageOptionsPayload = parse_options(pdf.len(), options_json, "page image")?;
    let extracted = pdf_core::page_images::page_image(
        pdf,
        options.page_index,
        options.image_index,
        image_limits(options.max_pixels, options.max_image_bytes),
    )
    .map_err(core_err)?;
    let mut image = image_info_json(&extracted.image);
    if let Some(bytes) = &extracted.bytes {
        image["byteLength"] = Value::from(bytes.len() as u64);
    }
    let result = json_to_js(&json!({
        "pageIndex": extracted.page_index,
        "page": geometry_json(&extracted.geometry),
        "image": image,
    }))?;
    let bytes = match extracted.bytes {
        Some(bytes) => Uint8Array::from(guard_output(bytes)?.as_slice()).into(),
        None => JsValue::NULL,
    };
    Reflect::set(&result, &JsValue::from_str("bytes"), &bytes)
        .map_err(|_| internal_err("could not construct page image"))?;
    Ok(result)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BoxPayload {
    left: f64,
    bottom: f64,
    width: f64,
    height: f64,
}

// `page` and `image` accept the objects `page_images` returns unchanged, so
// their other fields are ignored.
#[derive(Deserialize)]
struct PageGeometryPayload {
    #[serde(rename = "box")]
    page_box: BoxPayload,
    rotation: u16,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImagePlacementPayload {
    matrix: [f64; 6],
    pixel_width: u32,
    pixel_height: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum RegionFrom {
    Percent,
    Points,
    Pixels,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MapRegionPayload {
    page: PageGeometryPayload,
    #[serde(default)]
    image: Option<ImagePlacementPayload>,
    from: RegionFrom,
    region: serde_json::Map<String, Value>,
}

fn region_number(region: &serde_json::Map<String, Value>, key: &str) -> Result<f64, JsError> {
    region
        .get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| invalid(&format!("region.{key} must be a number")))
}

fn region_pixel(region: &serde_json::Map<String, Value>, key: &str) -> Result<u32, JsError> {
    region
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| invalid(&format!("region.{key} must be a whole number of pixels")))
}

fn region_keys(region: &serde_json::Map<String, Value>, keys: [&str; 4]) -> Result<(), JsError> {
    if region.len() != 4 || keys.iter().any(|key| !region.contains_key(*key)) {
        return Err(invalid(&format!(
            "region must have exactly {}",
            keys.join(", ")
        )));
    }
    Ok(())
}

/// Maps a region between displayed-page percent (`{left, top, width,
/// height}`, top-left origin), PDF points (`{left, bottom, width, height}`)
/// and image pixels (`{x, y, width, height}`, top-left origin). Options:
/// `{"page": {"box": {left, bottom, width, height}, "rotation": 0 | 90 | 180
/// | 270}, "image"?: {"matrix": [a, b, c, d, e, f], "pixelWidth",
/// "pixelHeight"}, "from": "percent" | "points" | "pixels", "region": {...}}`
/// (`page` and `image` as returned by `page_images`). Result: `{percent,
/// points, pixels}`; `pixels` is `null` without an image or when the region
/// misses it.
#[wasm_bindgen]
pub fn map_page_region(options_json: &str) -> Result<JsValue, JsError> {
    guard_input_size(
        options_json.len(),
        MAX_OPTIONS_JSON_BYTES,
        "region mapping options",
    )?;
    let payload: MapRegionPayload = serde_json::from_str(options_json)
        .map_err(|e| invalid(&format!("invalid region mapping options: {e}")))?;
    let rotation = match payload.page.rotation {
        0 => PageRotation::None,
        90 => PageRotation::Degrees90,
        180 => PageRotation::Degrees180,
        270 => PageRotation::Degrees270,
        _ => return Err(invalid("page.rotation must be 0, 90, 180 or 270")),
    };
    let geometry = PageGeometry {
        box_left: payload.page.page_box.left,
        box_bottom: payload.page.page_box.bottom,
        width: payload.page.page_box.width,
        height: payload.page.page_box.height,
        rotation,
    };
    let image = payload.image.map(|image| ImagePlacement {
        matrix: image.matrix,
        pixel_width: image.pixel_width,
        pixel_height: image.pixel_height,
    });
    let region = &payload.region;
    let input = match payload.from {
        RegionFrom::Percent => {
            region_keys(region, ["left", "top", "width", "height"])?;
            RegionInput::Percent(PercentRegion {
                left: region_number(region, "left")?,
                top: region_number(region, "top")?,
                width: region_number(region, "width")?,
                height: region_number(region, "height")?,
            })
        }
        RegionFrom::Points => {
            region_keys(region, ["left", "bottom", "width", "height"])?;
            RegionInput::Points(PointRect {
                left: region_number(region, "left")?,
                bottom: region_number(region, "bottom")?,
                width: region_number(region, "width")?,
                height: region_number(region, "height")?,
            })
        }
        RegionFrom::Pixels => {
            region_keys(region, ["x", "y", "width", "height"])?;
            RegionInput::Pixels(PixelRect {
                x: region_pixel(region, "x")?,
                y: region_pixel(region, "y")?,
                width: region_pixel(region, "width")?,
                height: region_pixel(region, "height")?,
            })
        }
    };
    let mapped: MappedRegion =
        pdf_core::page_images::map_region(&geometry, image.as_ref(), input).map_err(core_err)?;
    json_to_js(&json!({
        "percent": percent_json(&mapped.percent),
        "points": points_json(&mapped.points),
        "pixels": pixels_json(mapped.pixels.as_ref()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_color_parsing_matches_docyantra() {
        assert_eq!(parse_hex_color(Some("#4B5563")), [0x4B, 0x55, 0x63]);
        assert_eq!(parse_hex_color(Some("f00")), [0xFF, 0x00, 0x00]);
        assert_eq!(parse_hex_color(Some("not-a-color")), DEFAULT_COLOR);
        assert_eq!(parse_hex_color(None), DEFAULT_COLOR);
    }

    #[test]
    fn data_url_parsing() {
        assert!(parse_data_url("data:image/png;base64,aGVsbG8=").is_some());
        assert!(parse_data_url("data:text/plain;base64,aGVsbG8=").is_none());
        assert!(parse_data_url("data:image/png;base64,").is_none());
    }

    #[test]
    fn diagonal_grid_defaults_rotation() {
        let spec = spec_from_payload(r#"{"pattern":"diagonal_grid"}"#, None).unwrap();
        assert_eq!(spec.rotation_deg, -40.0);
        assert!(matches!(spec.pattern, Pattern::Grid));
        assert_eq!(spec.lines, vec!["CONFIDENTIAL".to_string()]);
    }

    #[test]
    fn image_kind_requires_bytes_and_drops_lines() {
        let json = r#"{"contentType":"image","lines":["ignored"]}"#;
        assert!(spec_from_payload(json, None).is_err());
        let png: &[u8] = &[137, 80, 78, 71];
        let spec = spec_from_payload(json, Some(png.to_vec())).unwrap();
        assert!(spec.lines.is_empty());
        assert!(spec.image.is_some());
    }

    #[test]
    fn hybrid_empty_lines_falls_back_to_confidential() {
        let spec = spec_from_payload(r#"{"contentType":"hybrid"}"#, Some(vec![1, 2, 3])).unwrap();
        assert_eq!(spec.lines, vec!["CONFIDENTIAL".to_string()]);
        assert!(spec.image.is_some());
    }

    #[test]
    fn redaction_area_capacity_uses_resource_limit_code() {
        let error =
            guard_redact_area_count(MAX_REDACTION_AREAS + 1).expect_err("redaction area capacity");
        assert_eq!(error.stable_code(), "resource_limit");
    }
}
