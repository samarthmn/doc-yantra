//! PPTX layout: master/layout/slide inheritance, shape geometry, text bodies,
//! fills, and tables. One PDF page per slide.
//!
//! Covers all 187 ECMA-376 preset shapes (drawn from Ecma's own table) plus
//! DrawingML custom paths, `p:style` theme references, line styles and
//! arrowheads, placeholder text, fills, pictures, and tables. Unknown presets
//! and guide formulas fail closed through the profile/convert contract.

pub mod assemble;
pub mod geometry;
pub mod inherit;
pub(crate) mod lines;
pub mod presets;
pub mod render;
pub mod style;
pub(crate) mod table_style;
pub mod textbody;

pub use assemble::{PptxDoc, TextDefaults};
pub use render::render_pptx;
