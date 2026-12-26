//! One reason for each page that cannot be read, decided in one place for
//! page text and page images so that the two never disagree.

use crate::error::PdfCoreError;

/// A page whose visible images cover at least this share of it needs
/// recognition even with some visible text: a scanned body with a native
/// header or footer.
const RECOGNITION_IMAGE_SHARE: f64 = 0.25;

/// A page with readable text needs recognition when at least this many of its
/// letters have no known text, and at least one in [`UNKNOWN_LETTERS_SHARE`]
/// letters is such a one. A bullet or a logo does not make it so.
const FEWEST_UNKNOWN_LETTERS: u64 = 20;
const UNKNOWN_LETTERS_SHARE: u64 = 5;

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
    /// The font does not say which letters it shows, for all of the text or for
    /// a good part of it. The rest of the text can be read.
    UnknownLetters,
    /// Shapes, small pictures or comments only.
    NoText,
}

/// What a walked page shows, as far as its reason depends on it.
pub(crate) struct PageFacts {
    /// Whether a reader sees some letter cannot be told.
    pub(crate) unclear: bool,
    /// Nothing visible is drawn.
    pub(crate) empty: bool,
    /// The share of the page, 0 to 1, that its pictures cover.
    pub(crate) image_share: f64,
    /// Visible letters with a known text, spaces aside.
    pub(crate) known_letters: u64,
    /// Visible letters without one.
    pub(crate) unknown_letters: u64,
}

/// The reason of a page that was walked, for page text and page images alike.
/// `None` when its text can be read, or there is nothing to read.
pub(crate) fn decide(facts: PageFacts) -> Option<PageReadReason> {
    if facts.unclear {
        Some(PageReadReason::VisibilityUnclear)
    } else if facts.empty {
        None
    } else if facts.image_share >= RECOGNITION_IMAGE_SHARE {
        Some(PageReadReason::Scan)
    } else if facts.known_letters == 0 {
        Some(if facts.unknown_letters > 0 {
            PageReadReason::UnknownLetters
        } else {
            PageReadReason::NoText
        })
    } else {
        let letters = facts.known_letters + facts.unknown_letters;
        (facts.unknown_letters >= FEWEST_UNKNOWN_LETTERS
            && facts.unknown_letters * UNKNOWN_LETTERS_SHARE >= letters)
            .then_some(PageReadReason::UnknownLetters)
    }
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
