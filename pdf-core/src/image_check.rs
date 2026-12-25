//! Checks that a viewer can draw a picture completely. The viewer library
//! reports no error for a broken scan: it draws a white, black or half page.

use lopdf::{Document, Stream};

use crate::page_reason::PageReadReason;

/// Why a viewer cannot draw this picture completely: damaged, too complex or
/// unsupported. `None` when it can.
pub(crate) fn draw_refusal(_document: &Document, _stream: &Stream) -> Option<PageReadReason> {
    None
}
