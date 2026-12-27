//! # pdf-core — DocKosha's native PDF engine
//!
//! Zone 1 (pure Rust, lopdf/pdf-writer): assembly, watermarking, metadata,
//! generation, redaction, page text and page images. Zone 2 (pdfium, BSD-licensed): rasterization, text
//! extraction, legacy redaction cross-validation, forms.
//!
//! All operations take and return `&[u8]`/`Vec<u8>` PDF bytes so the crate
//! stays IO-agnostic and embeddable (service, N-API, or WASM for Zone 1).

pub mod assembly;
pub(crate) mod content_tokens;
pub mod embed_font;
pub mod error;
#[cfg(feature = "pdfium")]
pub mod extract;
pub mod fonts;
#[cfg(feature = "pdfium")]
pub mod forms;
pub mod generate;
pub(crate) mod image_check;
pub(crate) mod inline_image;
pub mod meta;
pub mod output_limit;
pub mod page_find;
pub mod page_images;
pub mod page_reason;
pub mod page_text;
pub(crate) mod page_visibility;
pub(crate) mod pdf_load;
#[cfg(feature = "pdfium")]
pub mod pdfium;
pub(crate) mod prune;
#[cfg(feature = "pdfium")]
pub mod raster;
#[cfg(feature = "pdfium")]
pub mod redact;
pub(crate) mod redact_audit;
pub(crate) mod redact_bars;
pub(crate) mod redact_cff;
pub(crate) mod redact_copies;
pub(crate) mod redact_document;
pub(crate) mod redact_extras;
pub(crate) mod redact_fonts;
pub(crate) mod redact_glyph_names;
pub(crate) mod redact_ir;
pub(crate) mod redact_lines;
pub(crate) mod redact_outline;
pub(crate) mod redact_places;
pub mod redact_pure;
pub(crate) mod redact_rebuild;
pub(crate) mod redact_select;
pub(crate) mod redact_shapes;
pub(crate) mod redact_spans;
pub(crate) mod redact_truetype;
pub(crate) mod redact_type1;
pub mod redact_types;
pub(crate) mod redact_write;
pub mod testkit;
pub mod watermark;

pub use error::{PdfCoreError, Result};
