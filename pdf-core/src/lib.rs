//! # pdf-core — DocKosha's native PDF engine
//!
//! Zone 1 (pure Rust, lopdf/pdf-writer): assembly, watermarking, metadata,
//! generation, redaction, page text and page images. Zone 2 (pdfium, BSD-licensed): rasterization, text
//! extraction, legacy redaction cross-validation, forms.
//!
//! All operations take and return `&[u8]`/`Vec<u8>` PDF bytes so the crate
//! stays IO-agnostic and embeddable (service, N-API, or WASM for Zone 1).

pub mod assembly;
pub mod embed_font;
pub mod error;
#[cfg(feature = "pdfium")]
pub mod extract;
pub mod fonts;
#[cfg(feature = "pdfium")]
pub mod forms;
pub mod generate;
pub(crate) mod image_check;
pub mod meta;
pub mod output_limit;
pub mod page_find;
pub mod page_images;
pub mod page_reason;
pub mod page_text;
pub(crate) mod page_visibility;
#[cfg(feature = "pdfium")]
pub mod pdfium;
pub(crate) mod prune;
#[cfg(feature = "pdfium")]
pub mod raster;
#[cfg(feature = "pdfium")]
pub mod redact;
pub(crate) mod redact_document;
pub mod redact_pure;
pub mod redact_types;
pub mod testkit;
pub mod watermark;

pub use error::{PdfCoreError, Result};
