//! Pictures that were removed in one place and are drawn in others too, such as
//! the background of slides or a logo.
//!
//! Such a picture stays in the file. That is no secret when the areas were for
//! text on it, and a reader sees in another place all that they covered of the
//! picture. Letters may lie over it there, as on slides, but nothing else.
//! Otherwise it would be a copy of what had to go.

use std::collections::BTreeSet;

use lopdf::{Document, Object, ObjectId};

use super::INVISIBLE;
use super::objects::{HIDING, THIN_LINE, is_normal, pen_of};
use crate::redact_ir::{
    ContentList, Context, Glyph, GraphicsScope, Item, MarkedScope, dictionary_of,
};
use crate::redact_pure::{Matrix, deref};
use crate::redact_shapes::{
    Area, area_of, around, common, grown, holds, inverted, is_empty, only_contour, plain_box,
};
use crate::redact_types::BoxPts;

/// All of a picture, in its own coordinates.
const WHOLE: Area = [0.0, 1.0, 0.0, 1.0];
/// Seen in part only is what is hidden by more than this, in points.
const STRIP: f64 = 0.5;
/// A picture shows the same in another place when it is at least this large
/// there.
const SMALLER: f64 = 0.25;
/// The entries with which a picture may not show all of itself.
const PARTLY: [&[u8]; 4] = [b"OC", b"SMask", b"Mask", b"SMaskInData"];
/// Most comparisons for the pictures of one file.
const MAX_STEPS: usize = 20_000_000;

/// A picture that was removed.
#[derive(Debug)]
pub(crate) struct RemovedPicture {
    pub(crate) id: ObjectId,
    /// The picture and its masks.
    pub(crate) objects: BTreeSet<ObjectId>,
    pub(crate) page: u32,
    /// What the areas covered of it, in its own coordinates and on the page.
    covered: Vec<(Area, Area)>,
    /// Text went in each of these places.
    is_behind_text: bool,
}

impl RemovedPicture {
    /// `place` takes the unit square of the picture to the page.
    pub(super) fn new(
        (id, objects): (ObjectId, BTreeSet<ObjectId>),
        page: u32,
        place: Matrix,
        areas: impl Iterator<Item = BoxPts>,
    ) -> Self {
        let whole = placed(WHOLE, place);
        let from_page = inverted(place);
        let covered = areas
            .map(|area| common(area_of(area), whole))
            .filter(|part| !is_empty(*part))
            .map(|part| {
                let own = from_page.map_or(WHOLE, |back| common(placed(part, back), WHOLE));
                (own, part)
            })
            .collect();
        Self {
            id,
            objects,
            page,
            covered,
            is_behind_text: false,
        }
    }

    /// Notes whether text went in every place in which an area covered it.
    /// `letters` are the boxes of the removed letters that a reader saw. The text
    /// recognised in a scan is no text on it, but what the picture itself shows.
    pub(super) fn compare(&mut self, letters: &[BoxPts]) {
        let has_text = |part: Area| {
            let mut letters = letters.iter();
            letters.any(|letter| !is_empty(common(part, area_of(*letter))))
        };
        self.is_behind_text =
            !self.covered.is_empty() && self.covered.iter().all(|(_, part)| has_text(*part));
    }

    /// How many comparisons that takes for each letter.
    pub(super) fn parts(&self) -> usize {
        self.covered.len()
    }
}

fn placed([left, right, bottom, top]: Area, place: Matrix) -> Area {
    around([
        place.point(left, bottom),
        place.point(right, bottom),
        place.point(left, top),
        place.point(right, top),
    ])
}

fn size([left, right, bottom, top]: Area) -> [f64; 2] {
    [right - left, top - bottom]
}

/// What a page draws, in the order of drawing.
#[derive(Default)]
struct Page {
    things: Vec<Drawn>,
}

struct Drawn {
    visible: Area,
    /// It may hide what is under it.
    hides: bool,
    /// A picture that nothing makes faint or cuts to a shape.
    picture: Option<(ObjectId, Matrix)>,
}

/// Looks for removed pictures on the pages of the written file.
pub(crate) struct Search {
    /// How much it may still compare.
    steps: usize,
}

impl Search {
    pub(crate) fn new() -> Self {
        Self { steps: MAX_STEPS }
    }

    /// Whether the page with this content shows all that the areas covered of
    /// `picture`. `comments` are the places of what lies over the page.
    pub(crate) fn shows(
        &mut self,
        document: &Document,
        content: &ContentList,
        comments: &[BoxPts],
        picture: &RemovedPicture,
    ) -> bool {
        if !picture.is_behind_text {
            return false;
        }
        let mut page = Page::default();
        page.add(document, content, true);
        self.spend(page.things.len());
        picture.covered.iter().all(|(own, old)| {
            page.things.iter().enumerate().any(|(index, thing)| {
                let Some((id, place)) = thing.picture else {
                    return false;
                };
                if id != picture.id || !self.spend(page.things.len() - index) {
                    return false;
                }
                let part = placed(*own, place);
                let is_as_large = |(new, old): (f64, f64)| new >= SMALLER * old;
                let mut sizes = size(part).into_iter().zip(size(*old));
                let inner = grown(part, -STRIP);
                let is_over = |other: Area| !is_empty(common(other, inner));
                holds(grown(thing.visible, STRIP), part)
                    && sizes.all(is_as_large)
                    && !comments.iter().any(|comment| is_over(area_of(*comment)))
                    && !page.things[index + 1..]
                        .iter()
                        .any(|later| later.hides && is_over(later.visible))
            })
        })
    }

    /// Whether there is enough left.
    fn spend(&mut self, steps: usize) -> bool {
        let left = self.steps.checked_sub(steps);
        self.steps = left.unwrap_or(0);
        left.is_some()
    }
}

impl Page {
    fn add(&mut self, document: &Document, content: &ContentList, is_clear: bool) {
        for item in &content.items {
            // The bounds of what is drawn are wider than it by a point.
            let narrow = |visible: Option<BoxPts>| visible.map(|seen| grown(area_of(seen), -1.0));
            let is_clear = || is_clear && is_clear_in(document, item.context(), content.base);
            let (visible, hides, picture) = match item {
                Item::Glyph(glyph) => {
                    let mode = glyph.run.context.state.text_mode;
                    let hides = !matches!(mode, INVISIBLE | 7) && !is_writing(document, glyph);
                    (glyph.visible.map(area_of), hides, None)
                }
                Item::TextClip(..) => continue,
                Item::Path(path) => {
                    let hides = path.fills() || pen_of(path, content.base) > THIN_LINE;
                    (narrow(path.visible), hides, None)
                }
                Item::Shading(shading) => (narrow(shading.visible), true, None),
                Item::Image(image) => {
                    let picture = (!image.stencil && is_clear()).then(|| {
                        let id = image.id().filter(|id| !has_entry(document, *id, &PARTLY))?;
                        Some((id, content.base.concat(image.matrix)))
                    });
                    (narrow(image.visible), true, picture.flatten())
                }
                Item::Form(form) => {
                    if let Ok(inner) = &form.content {
                        let is_layer = has_entry(document, form.id, &[b"OC"]);
                        self.add(document, inner, !is_layer && is_clear());
                        continue;
                    }
                    (form.visible.map(area_of), true, None)
                }
            };
            self.things.extend(visible.map(|visible| Drawn {
                visible,
                hides,
                picture,
            }));
        }
    }
}

/// Whether a glyph is a letter or a sign of a text, and no square or other shape,
/// as far as its font says.
fn is_writing(document: &Document, glyph: &Glyph) -> bool {
    glyph.text(document).is_some_and(|text| {
        !text.chars().any(|sign| {
            matches!(sign, '\u{2500}'..='\u{27BF}' | '\u{2B00}'..='\u{2BFF}' | '\u{E000}'..='\u{F8FF}')
        })
    })
}

/// Whether an object has one of these entries, or cannot be read.
fn has_entry(document: &Document, id: ObjectId, keys: &[&[u8]]) -> bool {
    let stream = document.get_object(id).and_then(Object::as_stream);
    stream.map_or(true, |stream| keys.iter().any(|key| stream.dict.has(key)))
}

/// Whether what is drawn there is cut to plain boxes at most, and neither faint
/// nor blended nor in a layer.
fn is_clear_in(document: &Document, context: &Context, base: Matrix) -> bool {
    let is_layer = |scope: &MarkedScope| matches!(scope, MarkedScope::Layer(_));
    !context.marked.iter().any(is_layer)
        && context.scopes.iter().all(|scope| match scope {
            GraphicsScope::TextClip(_) => false,
            GraphicsScope::Clip(clip) => {
                let only = only_contour(&clip.shape);
                only.is_some_and(|contour| plain_box(contour, base).is_some())
            }
            GraphicsScope::Settings(settings) => {
                let dict = dictionary_of(document, settings.resource.object());
                let opacity = dict.and_then(|dict| dict.get(b"ca").ok());
                let opacity = opacity.and_then(|value| deref(document, value).ok());
                let blend = dict.and_then(|dict| dict.get(b"BM").ok());
                settings.mask.is_none()
                    && blend.is_none_or(|mode| is_normal(document, mode))
                    && match opacity {
                        None => true,
                        Some(Object::Integer(value)) => *value >= 1,
                        Some(Object::Real(value)) => f64::from(*value) >= HIDING,
                        Some(_) => false,
                    }
            }
        })
}
