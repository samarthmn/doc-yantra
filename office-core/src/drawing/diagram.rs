//! SmartArt from Office's saved drawing (DK-21).
//!
//! Next to a SmartArt diagram's data, Office keeps the drawing it laid the
//! diagram out as (`diagrams/drawingN.xml`): `dsp:sp` shapes with `dsp:style`
//! theme references, their text, and the `dsp:txXfrm` boxes the text sits in.
//! The engine does not lay SmartArt out itself. It draws that saved drawing,
//! in Word and in PowerPoint, with one renderer: each shape is painted by the
//! DK-20 shape code (geometry, theme styles, lines, fills) and its text is
//! laid out by the PowerPoint text engine. SmartArt without a saved drawing
//! refuses with `smart_art`; SmartArt on an Excel sheet stays
//! `anchored_drawing`.

use crate::fonts::{FontDb, matching};
use crate::layout::{GraphicsStyle, ImageId, Item, LinkTarget, Page, Positioned};
use crate::opc::Package;
use crate::oxml::pml::{
    CropRect, DiagramElem, Fill, PictureFill, ShapeProps, TextBody, TextRun, Xfrm,
    parse_diagram_drawing,
};
use crate::oxml::theme::Theme;
use crate::pptx::assemble::{Category, TextDefaults};
use crate::pptx::geometry::{TextBox, evaluate_shape, shaded_picture_fill};
use crate::pptx::render::{
    PaintSource, around_center, compose, group_matrix, is_identity, mirrors, render_shape_paint,
    text_matrix,
};
use crate::pptx::style::{apply_font_ref, apply_shape_style, effect_warnings};
use crate::pptx::textbody::layout_textbody;
use crate::profile::Warning;
use crate::{OfficeError, Result, UnsupportedCode};
use std::collections::HashMap;

const DATA_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.drawingml.diagramData+xml";
const DRAWING_CONTENT_TYPE: &str = "application/vnd.ms-office.drawingml.diagramDrawing+xml";
const IDENTITY: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// Where the groups around a saved shape put what it draws: their composed
/// matrix (frame coordinates), and whether their flips, with the host's
/// mirror around the frame, together mirror it.
#[derive(Clone, Copy)]
struct Placed {
    matrix: [f64; 6],
    mirrored: bool,
}

/// A SmartArt saved drawing: its shapes and the drawing part's
/// relationships.
#[derive(Debug, Clone)]
pub struct DiagramFallback {
    /// The drawing part (`ppt/diagrams/drawing1.xml`, …).
    pub part: String,
    /// The saved shapes, in paint order.
    pub elems: Vec<DiagramElem>,
    /// Relationship map of the drawing part (picture fills, links).
    pub rels: HashMap<String, String>,
}

/// One run of text a saved drawing draws, with the font it asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagramTextRun {
    /// The family the run resolves to (theme fonts resolved; Calibri when the
    /// theme names none).
    pub family: String,
    /// Bold.
    pub bold: bool,
    /// Italic.
    pub italic: bool,
    /// The text (a bullet's characters, or a run's text).
    pub text: String,
}

/// What the SmartArt renderer needs from the document that holds the frame:
/// its fonts and theme, the decoded pictures of the drawing's picture fills,
/// and the format's link policy.
pub trait DiagramHost {
    /// The document's fonts.
    fn fonts(&self) -> &FontDb;
    /// The theme the drawing's colours, styles and fonts resolve against.
    fn theme(&self) -> &Theme;
    /// The decoded image of a picture fill whose relationship `rel_id` is in
    /// the drawing part's `rels`, or the typed reason it cannot be drawn.
    fn picture(
        &self,
        rels: &HashMap<String, String>,
        rel_id: &str,
    ) -> std::result::Result<ImageId, (UnsupportedCode, String)>;
    /// The target of a hyperlink relationship in the drawing part's `rels`,
    /// when the host format's link policy allows it.
    fn link(&self, rels: &HashMap<String, String>, rel_id: &str) -> Option<LinkTarget>;
}

/// The links a SmartArt drawing in Word may carry: `http`, `https` and
/// `mailto` targets.
pub(crate) fn external_link(rels: &HashMap<String, String>, rel_id: &str) -> Option<LinkTarget> {
    let target = rels.get(rel_id)?;
    (target.starts_with("https://")
        || target.starts_with("http://")
        || target.starts_with("mailto:"))
    .then(|| LinkTarget::Url(target.clone()))
}

impl DiagramFallback {
    /// The number of `dsp:sp` shapes in the drawing (groups not counted).
    pub fn shape_count(&self) -> u32 {
        fn count(elems: &[DiagramElem]) -> u32 {
            elems
                .iter()
                .map(|elem| match elem {
                    DiagramElem::Shape { .. } => 1,
                    DiagramElem::Group { children, .. } => count(children),
                })
                .sum()
        }
        count(&self.elems)
    }

    /// The relationship ids of the drawing's picture fills, in paint order.
    pub fn picture_rel_ids(&self) -> Vec<String> {
        fn collect(elems: &[DiagramElem], out: &mut Vec<String>) {
            for elem in elems {
                match elem {
                    DiagramElem::Shape { props, .. } => {
                        if let Some(Fill::Picture(picture)) = &props.fill
                            && !out.contains(&picture.rel_id)
                        {
                            out.push(picture.rel_id.clone());
                        }
                    }
                    DiagramElem::Group { children, .. } => collect(children, out),
                }
            }
        }
        let mut out = Vec::new();
        collect(&self.elems, &mut out);
        out
    }

    /// The text the drawing draws, run by run, with the font each run asks
    /// for once the shapes' `dsp:style` font references apply: what the
    /// profile requests fonts for.
    pub fn text_runs(&self, theme: &Theme) -> Vec<DiagramTextRun> {
        fn collect(elems: &[DiagramElem], theme: &Theme, out: &mut Vec<DiagramTextRun>) {
            for elem in elems {
                match elem {
                    DiagramElem::Shape {
                        props,
                        text: Some(body),
                        ..
                    } => {
                        let mut body = body.clone();
                        apply_font_ref(
                            &mut body,
                            props.style.as_ref().and_then(|style| style.font.as_ref()),
                        );
                        for paragraph in &body.paragraphs {
                            if !paragraph.bullet_none
                                && let Some(bullet) = &paragraph.bullet_char
                            {
                                let first = paragraph.runs.first().cloned().unwrap_or_default();
                                out.push(DiagramTextRun {
                                    text: bullet
                                        .chars()
                                        .map(|ch| {
                                            matching::map_symbol_char("Wingdings", ch as u32)
                                                .unwrap_or(ch)
                                        })
                                        .collect(),
                                    ..text_run(theme, &first)
                                });
                            }
                            for run in &paragraph.runs {
                                out.push(DiagramTextRun {
                                    text: run.text.clone(),
                                    ..text_run(theme, run)
                                });
                            }
                        }
                    }
                    DiagramElem::Shape { .. } => {}
                    DiagramElem::Group { children, .. } => collect(children, theme, out),
                }
            }
        }
        let mut out = Vec::new();
        collect(&self.elems, theme, &mut out);
        out
    }

    /// Draws the saved drawing into a `width` × `height` SmartArt frame.
    /// Items are relative to the frame's top-left corner and keep working
    /// when the host moves them: a turned shape is an [`Item::Styled`] group
    /// at the frame's corner whose transform is in frame coordinates, and
    /// every link stays on the top level. `mirrored` says whether the host
    /// mirrors what the frame draws (a slide frame's flips and its groups'
    /// together); the text counts that mirror with the drawing's own flips,
    /// so it is never drawn mirrored. Warnings (soft effects left out, font
    /// substitutions) go to `warnings`.
    pub fn render(
        &self,
        host: &dyn DiagramHost,
        width: f64,
        height: f64,
        mirrored: bool,
        warnings: &mut Vec<Warning>,
    ) -> Result<Vec<Positioned>> {
        let frame = Xfrm {
            w_pt: width,
            h_pt: height,
            present: true,
            ..Xfrm::default()
        };
        let mut out = Vec::new();
        let placed = Placed {
            matrix: IDENTITY,
            mirrored,
        };
        self.render_elems(host, &self.elems, placed, frame, &mut out, warnings)?;
        Ok(out)
    }

    fn render_elems(
        &self,
        host: &dyn DiagramHost,
        elems: &[DiagramElem],
        placed: Placed,
        frame: Xfrm,
        out: &mut Vec<Positioned>,
        warnings: &mut Vec<Warning>,
    ) -> Result<()> {
        for elem in elems {
            match elem {
                DiagramElem::Group {
                    xfrm,
                    child_space,
                    children,
                } => {
                    let group = group_matrix(*xfrm, *child_space, (0.0, 0.0));
                    let inside = Placed {
                        matrix: compose(placed.matrix, group),
                        mirrored: placed.mirrored != xfrm.is_some_and(mirrors),
                    };
                    self.render_elems(host, children, inside, frame, out, warnings)?;
                }
                DiagramElem::Shape {
                    props,
                    text,
                    text_xfrm,
                } => self.render_shape(
                    host,
                    props,
                    text.as_ref(),
                    *text_xfrm,
                    placed,
                    frame,
                    out,
                    warnings,
                )?,
            }
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "a saved shape is drawn with its host, transform, frame and outputs"
    )]
    fn render_shape(
        &self,
        host: &dyn DiagramHost,
        props: &ShapeProps,
        text: Option<&TextBody>,
        text_xfrm: Option<Xfrm>,
        placed: Placed,
        frame: Xfrm,
        out: &mut Vec<Positioned>,
        warnings: &mut Vec<Warning>,
    ) -> Result<()> {
        // The same checks, in the same order, as a slide's `p:sp`.
        let props = apply_shape_style(props, host.theme());
        if let Some(detail) = props.unsupported.first() {
            // The theme references sit in `dsp:style` here, not `p:style`.
            let detail = match detail.strip_prefix("p:style/") {
                Some(rest) => format!("dsp:style/{rest}"),
                None => detail.clone(),
            };
            return Err(OfficeError::unsupported(
                UnsupportedCode::UnknownElement,
                detail,
            ));
        }
        let xfrm = props.xfrm.unwrap_or(Xfrm {
            w_pt: frame.w_pt,
            h_pt: frame.h_pt,
            present: true,
            ..Xfrm::default()
        });
        let outline = evaluate_shape(&props, xfrm)?;
        if let Some(detail) = shaded_picture_fill(&props, &outline) {
            return Err(OfficeError::unsupported(
                UnsupportedCode::ShapeGeometry,
                detail,
            ));
        }
        if let Some(warp) = props
            .text_warp
            .as_deref()
            .filter(|warp| *warp != "textNoShape" && *warp != "none")
        {
            return Err(OfficeError::unsupported(
                UnsupportedCode::WordArt,
                format!("a:prstTxWarp:{warp}"),
            ));
        }
        push_warnings(warnings, effect_warnings(&props));

        // The shape, painted in its box and turned with its rotation and flips.
        let shape_matrix = compose(
            placed.matrix,
            around_center(
                xfrm.x_pt + xfrm.w_pt / 2.0,
                xfrm.y_pt + xfrm.h_pt / 2.0,
                xfrm.rot_deg,
                xfrm.flip_h,
                xfrm.flip_v,
            ),
        );
        let mut shape = Page::default();
        render_shape_paint(
            &HostPaint(host),
            &self.rels,
            &props,
            &outline,
            xfrm.x_pt,
            xfrm.y_pt,
            xfrm,
            &mut shape,
        )?;
        // The shape's own link goes under its text, so text links win.
        if let Some(rel_id) = &props.hlink {
            let target = host.link(&self.rels, rel_id).ok_or_else(|| {
                OfficeError::unsupported(
                    UnsupportedCode::Hyperlink,
                    format!("unsupported hyperlink relationship {rel_id}"),
                )
            })?;
            shape.items.push(Positioned {
                x_pt: xfrm.x_pt,
                y_pt: xfrm.y_pt,
                item: Item::Link {
                    w_pt: xfrm.w_pt,
                    h_pt: xfrm.h_pt,
                    target,
                },
            });
        }
        place(out, shape.items, shape_matrix);

        let Some(body) = text.filter(|body| !body.paragraphs.is_empty()) else {
            return Ok(());
        };
        check_text(host, &self.rels, body)?;
        let mut body = body.clone();
        apply_font_ref(
            &mut body,
            props.style.as_ref().and_then(|style| style.font.as_ref()),
        );
        // The saved text box is placed in the drawing, not in the shape: it
        // turns by its own rotation only. Without one, the text sits in the
        // geometry's text rectangle and turns with the shape. Either way the
        // letters are never mirrored: when the flips around them mirror, the
        // text is mirrored back about its box's centre, as on a slide.
        let (area, text_transform) = match text_xfrm {
            Some(text_box) => {
                if text_box.flip_h || text_box.flip_v {
                    return Err(OfficeError::unsupported(
                        UnsupportedCode::SmartArt,
                        "SmartArt text box is flipped (dsp:txXfrm@flipH/@flipV)",
                    ));
                }
                let centre = (
                    text_box.x_pt + text_box.w_pt / 2.0,
                    text_box.y_pt + text_box.h_pt / 2.0,
                );
                let turned = compose(
                    placed.matrix,
                    around_center(centre.0, centre.1, text_box.rot_deg, false, false),
                );
                (
                    TextBox {
                        x_pt: text_box.x_pt,
                        y_pt: text_box.y_pt,
                        w_pt: text_box.w_pt,
                        h_pt: text_box.h_pt,
                    },
                    text_matrix(turned, placed.mirrored, centre),
                )
            }
            None => {
                let area = TextBox {
                    x_pt: xfrm.x_pt + outline.text_rect.x_pt,
                    y_pt: xfrm.y_pt + outline.text_rect.y_pt,
                    ..outline.text_rect
                };
                let centre = (area.x_pt + area.w_pt / 2.0, area.y_pt + area.h_pt / 2.0);
                let mirrored = placed.mirrored != mirrors(xfrm);
                (area, text_matrix(shape_matrix, mirrored, centre))
            }
        };
        let mut lines = Vec::new();
        place_text(host, &self.rels, &body, area, warnings, &mut lines)?;
        place(out, lines, text_transform);
        Ok(())
    }
}

/// The family, weight and style a run of saved-drawing text asks for, as
/// the PowerPoint text engine resolves them (`Category::Other`).
fn text_run(theme: &Theme, run: &TextRun) -> DiagramTextRun {
    let family = match run.typeface.as_deref() {
        Some("+mj-lt") => theme.major_latin.clone(),
        Some("+mn-lt") => theme.minor_latin.clone(),
        Some(family) if !family.starts_with('+') => Some(family.to_string()),
        _ => theme.minor_latin.clone(),
    }
    .unwrap_or_else(|| "Calibri".to_string());
    DiagramTextRun {
        family,
        bold: run.bold == Some(true),
        italic: run.italic == Some(true),
        text: String::new(),
    }
}

/// The text refusals a slide's text has, checked before the text is laid
/// out: markup the text engine does not draw, numbering other than `1.`,
/// and links the host's policy does not allow.
fn check_text(
    host: &dyn DiagramHost,
    rels: &HashMap<String, String>,
    body: &TextBody,
) -> Result<()> {
    if let Some(detail) = body.unsupported.first() {
        return Err(OfficeError::unsupported(
            UnsupportedCode::UnknownElement,
            detail.clone(),
        ));
    }
    for paragraph in &body.paragraphs {
        if let Some(detail) = paragraph.unsupported.first() {
            let code = if detail.contains("fld") {
                UnsupportedCode::FieldUnsupported
            } else {
                UnsupportedCode::UnknownElement
            };
            return Err(OfficeError::unsupported(code, detail.clone()));
        }
        if let Some((format, _)) = &paragraph.bullet_auto_num
            && format != "arabicPeriod"
        {
            return Err(OfficeError::unsupported(
                UnsupportedCode::UnknownElement,
                format!("buAutoNum:{format}"),
            ));
        }
        for run in &paragraph.runs {
            if let Some(detail) = run.unsupported.first() {
                return Err(OfficeError::unsupported(
                    UnsupportedCode::UnknownElement,
                    detail.clone(),
                ));
            }
            if let Some(rel_id) = &run.hlink
                && host.link(rels, rel_id).is_none()
            {
                return Err(OfficeError::unsupported(
                    UnsupportedCode::Hyperlink,
                    format!("unsupported hyperlink relationship {rel_id}"),
                ));
            }
        }
    }
    Ok(())
}

/// Lays `body` out inside `area` (frame coordinates) less its insets, with
/// PowerPoint's text engine and its default sizes, in Word and PowerPoint
/// alike.
fn place_text(
    host: &dyn DiagramHost,
    rels: &HashMap<String, String>,
    body: &TextBody,
    area: TextBox,
    warnings: &mut Vec<Warning>,
    out: &mut Vec<Positioned>,
) -> Result<()> {
    let content_w = (area.w_pt - body.inset_lr.0 - body.inset_lr.1).max(1.0);
    let layout = layout_textbody(
        host.fonts(),
        host.theme(),
        &TextDefaults::default(),
        warnings,
        body,
        Category::Other,
        content_w,
        |rel_id| host.link(rels, rel_id),
    )?;
    // Negative when the text is taller than its box: as in a slide shape,
    // centred text then overflows equally above and below, bottom-anchored
    // text upward and top-anchored text downward.
    let free = area.h_pt - body.inset_tb.0 - body.inset_tb.1 - layout.height_pt;
    let dy = match body.anchor.as_deref() {
        Some("ctr") => free / 2.0,
        Some("b") => free,
        _ => 0.0,
    };
    let x = area.x_pt + body.inset_lr.0;
    let y = area.y_pt + body.inset_tb.0 + dy;
    out.extend(layout.items.into_iter().map(|line| Positioned {
        x_pt: x + line.x_pt,
        y_pt: y + line.y_pt,
        item: line.item,
    }));
    Ok(())
}

/// Adds `items` (frame coordinates) to `out`, transformed by `matrix`
/// (frame coordinates). Untransformed items stay as they are, so unturned
/// shapes and text stay on the top level. Turned items go into one
/// [`Item::Styled`] group at the frame's corner; links stay on the top level
/// and cover their transformed rectangles.
fn place(out: &mut Vec<Positioned>, items: Vec<Positioned>, matrix: [f64; 6]) {
    if is_identity(matrix) {
        out.extend(items);
        return;
    }
    let mut drawn = Vec::new();
    let mut links = Vec::new();
    for positioned in items {
        if let Item::Link { w_pt, h_pt, target } = &positioned.item {
            let [a, b, c, d, e, f] = matrix;
            let (x0, y0) = (positioned.x_pt, positioned.y_pt);
            let corners = [
                (x0, y0),
                (x0 + w_pt, y0),
                (x0, y0 + h_pt),
                (x0 + w_pt, y0 + h_pt),
            ]
            .map(|(x, y)| (a * x + c * y + e, b * x + d * y + f));
            let left = corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
            let right = corners
                .iter()
                .map(|p| p.0)
                .fold(f64::NEG_INFINITY, f64::max);
            let top = corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
            let bottom = corners
                .iter()
                .map(|p| p.1)
                .fold(f64::NEG_INFINITY, f64::max);
            links.push(Positioned {
                x_pt: left,
                y_pt: top,
                item: Item::Link {
                    w_pt: right - left,
                    h_pt: bottom - top,
                    target: target.clone(),
                },
            });
        } else {
            drawn.push(positioned);
        }
    }
    if !drawn.is_empty() {
        out.push(Positioned {
            x_pt: 0.0,
            y_pt: 0.0,
            item: Item::Styled {
                style: GraphicsStyle {
                    transform: Some(matrix),
                    ..GraphicsStyle::default()
                },
                items: drawn,
            },
        });
    }
    out.extend(links);
}

fn push_warnings(warnings: &mut Vec<Warning>, new: Vec<Warning>) {
    for warning in new {
        if !warnings.contains(&warning) {
            warnings.push(warning);
        }
    }
}

/// A SmartArt host as the DK-20 shape painter's paint source. Picture fills
/// draw uncropped; a crop refuses (the hosts do not decode cropped copies of
/// saved-drawing pictures).
struct HostPaint<'a>(&'a dyn DiagramHost);

impl PaintSource for HostPaint<'_> {
    fn theme(&self) -> &Theme {
        self.0.theme()
    }

    fn picture(&self, rels: &HashMap<String, String>, picture: &PictureFill) -> Result<ImageId> {
        if picture.crop.is_some_and(|crop| crop != CropRect::default()) {
            return Err(OfficeError::unsupported(
                UnsupportedCode::ImageCrop,
                format!(
                    "SmartArt picture fill {} is cropped (a:srcRect)",
                    picture.rel_id
                ),
            ));
        }
        self.0
            .picture(rels, &picture.rel_id)
            .map_err(|(code, detail)| OfficeError::unsupported(code, detail))
    }
}

/// A SmartArt data part: the saved-drawing relationship it names and its own
/// relationships.
#[derive(Debug)]
struct DataPart {
    /// `dsp:dataModelExt/@relId`.
    drawing_rel: Option<String>,
    /// The data part's relationships.
    rels: HashMap<String, String>,
}

/// A saved drawing, or the typed reason it cannot be drawn.
type LoadedDrawing = std::result::Result<DiagramFallback, (UnsupportedCode, String)>;

/// Every SmartArt data part and saved drawing in a package.
#[derive(Debug, Default)]
pub struct DiagramStore {
    data: HashMap<String, DataPart>,
    drawings: HashMap<String, LoadedDrawing>,
}

impl DiagramStore {
    /// Reads every SmartArt data part (`diagrams/dataN.xml`) and saved
    /// drawing (`diagrams/drawingN.xml`), known by content type or part
    /// name. A drawing that cannot be drawn is kept with its typed reason,
    /// which a frame using it refuses with.
    pub fn load(package: &Package) -> Result<Self> {
        let mut store = DiagramStore::default();
        let parts: Vec<String> = package.part_names().map(str::to_string).collect();
        for part in parts {
            let content_type = package.content_type(&part);
            let named = |stem: &str| part.contains(stem) && part.ends_with(".xml");
            if content_type == Some(DATA_CONTENT_TYPE) || named("/diagrams/data") {
                let data = load_data_part(package, &part)?;
                store.data.insert(part, data);
            } else if content_type == Some(DRAWING_CONTENT_TYPE) || named("/diagrams/drawing") {
                let drawing = load_drawing(package, &part);
                store.drawings.insert(part, drawing);
            }
        }
        Ok(store)
    }

    /// Finds the saved drawing of a SmartArt frame whose data relationship
    /// `data_rel_id` is in the host part's `host_rels` (the slide, or the
    /// Word document, header, footer or notes part).
    ///
    /// Decision 8: the drawing relationship that `dsp:dataModelExt/@relId`
    /// names is looked up in the host part's relationships first, then in
    /// the data part's, so both layouts work; a host relationship with that
    /// id that does not lead to a saved drawing is passed over. Without a
    /// saved drawing the frame refuses with `smart_art`.
    pub fn resolve(
        &self,
        host_rels: &HashMap<String, String>,
        data_rel_id: &str,
    ) -> std::result::Result<&DiagramFallback, (UnsupportedCode, String)> {
        let smart_art = |detail: String| (UnsupportedCode::SmartArt, detail);
        let data_part = host_rels.get(data_rel_id).ok_or_else(|| {
            smart_art(format!(
                "SmartArt data relationship {data_rel_id} is missing"
            ))
        })?;
        let data = self
            .data
            .get(data_part)
            .ok_or_else(|| smart_art(format!("SmartArt data part {data_part} is missing")))?;
        let drawing_rel = data.drawing_rel.as_deref().ok_or_else(|| {
            smart_art(format!(
                "SmartArt has no saved drawing: data part {data_part} names no drawing \
                 fallback (dsp:dataModelExt)"
            ))
        })?;
        let targets: Vec<&String> = [host_rels, &data.rels]
            .into_iter()
            .filter_map(|rels| rels.get(drawing_rel))
            .collect();
        if targets.is_empty() {
            return Err(smart_art(format!(
                "SmartArt drawing fallback relationship {drawing_rel} is missing"
            )));
        }
        targets
            .into_iter()
            .find_map(|target| self.drawings.get(target))
            .ok_or_else(|| {
                smart_art(format!(
                    "SmartArt drawing fallback relationship {drawing_rel} does not lead to \
                     a saved drawing part"
                ))
            })?
            .as_ref()
            .map_err(Clone::clone)
    }

    /// The parts the saved drawings' picture fills draw, sorted: what a
    /// Word document decodes for SmartArt.
    pub fn picture_targets(&self) -> Vec<String> {
        let mut targets: Vec<String> = self
            .drawings
            .values()
            .filter_map(|drawing| drawing.as_ref().ok())
            .flat_map(|drawing| {
                drawing
                    .picture_rel_ids()
                    .into_iter()
                    .filter_map(|rel_id| drawing.rels.get(&rel_id).cloned())
            })
            .collect();
        targets.sort();
        targets.dedup();
        targets
    }
}

fn load_data_part(package: &Package, part: &str) -> Result<DataPart> {
    let bytes = package
        .part(part)
        .ok_or_else(|| OfficeError::Invalid(format!("missing SmartArt data part {part}")))?;
    let xml = std::str::from_utf8(bytes)
        .map_err(|_| OfficeError::Invalid(format!("SmartArt data part {part} is not UTF-8")))?;
    let doc = crate::oxml::parse_xml(xml, "SmartArt data")?;
    let drawing_rel = doc
        .descendants()
        .find(|node| node.is_element() && node.tag_name().name() == "dataModelExt")
        .and_then(|node| node.attribute("relId"))
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let rels = package
        .relationships(part)?
        .into_iter()
        .map(|relationship| (relationship.id, relationship.target))
        .collect();
    Ok(DataPart { drawing_rel, rels })
}

fn load_drawing(package: &Package, part: &str) -> LoadedDrawing {
    let reason = |error: OfficeError| match error {
        OfficeError::Unsupported { code, detail } => (code, detail),
        other => (
            UnsupportedCode::SmartArt,
            format!("SmartArt drawing {part}: {other}"),
        ),
    };
    let xml = package
        .part(part)
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .ok_or_else(|| {
            (
                UnsupportedCode::SmartArt,
                format!("SmartArt drawing {part} is not UTF-8"),
            )
        })?;
    let elems = parse_diagram_drawing(xml).map_err(reason)?;
    let rels = package
        .relationships(part)
        .map_err(reason)?
        .into_iter()
        .map(|relationship| (relationship.id, relationship.target))
        .collect();
    Ok(DiagramFallback {
        part: part.to_string(),
        elems,
        rels,
    })
}
