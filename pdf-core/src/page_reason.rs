//! One reason for each page that cannot be read, decided in one place for
//! page text and page images so that the two never disagree.

use crate::error::PdfCoreError;

/// Why a page has no text, or not all of it. A page has a reason exactly when
/// it needs recognition; the first one that applies counts, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageReadReason {
    /// The page's data is broken or cut off.
    Damaged,
    /// Past a limit on size, memory or time.
    TooComplex,
    /// Uses something the engine does not know.
    Unsupported,
    /// The engine cannot tell what a reader sees.
    VisibilityUnclear,
    /// Pictures cover at least a quarter of the page.
    Scan,
    /// The font does not say which letters it shows.
    UnknownLetters,
    /// Shapes, small pictures or comments only.
    NoText,
}

impl PageReadReason {
    /// Stable snake_case name for API consumers.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Damaged => "damaged",
            Self::TooComplex => "too_complex",
            Self::Unsupported => "unsupported",
            Self::VisibilityUnclear => "visibility_unclear",
            Self::Scan => "scan",
            Self::UnknownLetters => "unknown_letters",
            Self::NoText => "no_text",
        }
    }

    /// The reason for a page whose scan failed.
    pub(crate) fn from_error(error: &PdfCoreError) -> Self {
        match error {
            PdfCoreError::ResourceLimit(_) => Self::TooComplex,
            PdfCoreError::Unsupported(_) | PdfCoreError::TextUnsupported { .. } => {
                Self::Unsupported
            }
            _ => Self::Damaged,
        }
    }
}
