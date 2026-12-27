//! One line of made-up text, written with the many operators and page set-ups
//! that PDF producers use.
//!
//! Every layout puts the letters of the line in the same places whichever
//! letters they are, so two lines whose words are equally wide differ only in
//! those words.

use std::fmt::Write as _;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use crate::fonts::StandardFont;
use crate::redact_types::{BoxPts, RedactArea};

/// The size of the text, in points.
pub const TEXT_SIZE: f64 = 12.0;
const PAGE_WIDTH: f64 = 612.0;
const PAGE_HEIGHT: f64 = 792.0;
const START: (f64, f64) = (72.0, 640.0);
/// Where another line of text stands that no layout touches.
const OTHER_LINE: (f64, f64) = (72.0, 560.0);

/// How the letters of the middle word are placed or set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextLayout {
    /// The whole line is one string.
    OneString,
    /// One `TJ` with a number after every letter.
    Array,
    MovePerLetter,
    MatrixPerLetter,
    NextLinePerLetter,
    QuotePerLetter,
    DoubleQuotePerLetter,
    /// `BT`..`ET` for each letter.
    BlockPerLetter,
    /// `q cm BT`..`ET Q` for each letter.
    GroupPerLetter,
    /// A `cm` between two halves of the word.
    ShiftInsideWord,
    CharSpacing,
    WordSpacing,
    HorizontalScale,
    Rise,
    RenderingMode,
    Size,
    Colour,
    /// Transparency set with `gs` for every other letter.
    Transparency,
    MarkedPerLetter,
    ActualText,
    Layer,
    ClipPerLetter,
    Underlined,
    Highlighted,
    Form,
    ClippedForm,
    /// A form that relies on the font and spacing of the page.
    InheritingForm,
    /// Outlined letters in a scaled coordinate system.
    ScaledOutline,
    /// The word is a clip for a coloured box.
    LettersAsClip,
    /// The page is upside down and so is the text matrix, as Chrome does it.
    Mirrored,
    Turned90,
    Turned30,
    /// Written downwards. Needs [`LayoutFont::CidTrueType`].
    Vertical,
}

impl TextLayout {
    pub const ALL: [Self; 33] = [
        Self::OneString,
        Self::Array,
        Self::MovePerLetter,
        Self::MatrixPerLetter,
        Self::NextLinePerLetter,
        Self::QuotePerLetter,
        Self::DoubleQuotePerLetter,
        Self::BlockPerLetter,
        Self::GroupPerLetter,
        Self::ShiftInsideWord,
        Self::CharSpacing,
        Self::WordSpacing,
        Self::HorizontalScale,
        Self::Rise,
        Self::RenderingMode,
        Self::Size,
        Self::Colour,
        Self::Transparency,
        Self::MarkedPerLetter,
        Self::ActualText,
        Self::Layer,
        Self::ClipPerLetter,
        Self::Underlined,
        Self::Highlighted,
        Self::Form,
        Self::ClippedForm,
        Self::InheritingForm,
        Self::ScaledOutline,
        Self::LettersAsClip,
        Self::Mirrored,
        Self::Turned90,
        Self::Turned30,
        Self::Vertical,
    ];
}

/// How the page around the text is set up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageFrame {
    Plain,
    /// `/Rotate` in degrees.
    Rotated(i64),
    /// A `/CropBox` that does not start at the corner of the page.
    Cropped,
}

impl PageFrame {
    pub const ALL: [Self; 5] = [
        Self::Plain,
        Self::Rotated(90),
        Self::Rotated(180),
        Self::Rotated(270),
        Self::Cropped,
    ];

    /// The visible part of the page: left, bottom, width and height.
    fn visible(self) -> [f64; 4] {
        match self {
            Self::Cropped => [31.0, 47.5, 520.0, 700.0],
            _ => [0.0, 0.0, PAGE_WIDTH, PAGE_HEIGHT],
        }
    }
}

/// The font of the line.
#[derive(Debug, Clone, Copy)]
pub enum LayoutFont<'a> {
    /// Not embedded.
    Helvetica,
    /// A TrueType file, embedded with one byte for each letter.
    SimpleTrueType(&'a [u8]),
    /// A TrueType file, embedded with its glyph numbers as codes.
    CidTrueType(&'a [u8]),
    /// Boxes as wide as the letters of Helvetica.
    Type3,
}

/// A page with the line `before`, `word`, `after` in one layout.
#[derive(Debug, Clone, Copy)]
pub struct LayoutPage<'a> {
    pub before: &'a str,
    pub word: &'a str,
    pub after: &'a str,
    pub layout: TextLayout,
    pub frame: PageFrame,
    pub font: LayoutFont<'a>,
}

impl<'a> LayoutPage<'a> {
    pub fn new(layout: TextLayout, word: &'a str) -> Self {
        Self {
            before: "Buyer: ",
            word,
            after: " pays 40.",
            layout,
            frame: PageFrame::Plain,
            font: LayoutFont::Helvetica,
        }
    }

    /// The page as a PDF file.
    pub fn pdf(&self) -> Vec<u8> {
        let mut document = Document::with_version("1.7");
        let letters = Letters::new(self.font);
        let vertical = self.layout == TextLayout::Vertical;
        let font = add_font(&mut document, self.font, vertical);
        let mut resources = dictionary! {
            "Font" => dictionary! { "F1" => font },
            "ExtGState" => dictionary! {
                "Clear" => dictionary! { "Type" => "ExtGState", "ca" => 0.4 },
                "Solid" => dictionary! { "Type" => "ExtGState", "ca" => 1 },
            },
        };
        let layer = document.add_object(dictionary! {
            "Type" => "OCG",
            "Name" => Object::string_literal("Layer"),
        });
        resources.set("Properties", dictionary! { "Layer1" => layer });

        let mut content = String::new();
        let form = self.draw(&letters, &mut content);
        if let Some(form) = form {
            let mut dict = dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 612.into(), 100.into()],
                "Matrix" => vec![1.into(), 0.into(), 0.into(), 1.into(), 0.into(), (-20).into()],
            };
            if self.layout != TextLayout::InheritingForm {
                dict.set(
                    "Resources",
                    dictionary! { "Font" => dictionary! { "F1" => font } },
                );
            }
            let form = document.add_object(Stream::new(dict, form.into_bytes()));
            resources.set("XObject", dictionary! { "Form1" => form });
        }
        if !vertical {
            let _ = writeln!(
                content,
                "BT /F1 {TEXT_SIZE} Tf {} {} Td {} Tj ET",
                OTHER_LINE.0,
                OTHER_LINE.1,
                letters.string("The other line stays."),
            );
        }

        let pages = document.new_object_id();
        let content = document.add_object(Stream::new(Dictionary::new(), content.into_bytes()));
        let mut page = dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), PAGE_WIDTH.into(), PAGE_HEIGHT.into()],
            "Contents" => content,
            "Resources" => resources,
        };
        match self.frame {
            PageFrame::Plain => {}
            PageFrame::Rotated(degrees) => page.set("Rotate", degrees),
            PageFrame::Cropped => {
                let [left, bottom, width, height] = self.frame.visible();
                let corners = [left, bottom, left + width, bottom + height];
                page.set("CropBox", corners.map(Object::from).to_vec());
            }
        }
        let page = document.add_object(page);
        document.objects.insert(
            pages,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page.into()],
                "Count" => 1,
            }),
        );
        let catalog = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages,
            "OCProperties" => dictionary! {
                "OCGs" => vec![layer.into()],
                "D" => dictionary! { "ON" => vec![layer.into()] },
            },
        });
        document.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        document
            .save_to(&mut bytes)
            .expect("serialize the layout page");
        bytes
    }

    /// The word on the page, from its first to its last pen position and from
    /// `low` to `high` font sizes above the baseline.
    pub fn word_box(&self, low: f64, high: f64) -> BoxPts {
        let letters = Letters::new(self.font);
        let (start, end) = if self.layout == TextLayout::Vertical {
            let count = |text: &str| text.chars().count() as f64 * TEXT_SIZE;
            (count(self.before), count(self.before) + count(self.word))
        } else {
            let start = letters.width(self.before);
            (start, start + letters.width(self.word) + self.extra_width())
        };
        let (along, up): ((f64, f64), (f64, f64)) = match self.layout {
            TextLayout::Turned90 => ((0.0, 1.0), (-1.0, 0.0)),
            TextLayout::Turned30 => {
                let (sin, cos) = 30f64.to_radians().sin_cos();
                ((cos, sin), (-sin, cos))
            }
            TextLayout::Vertical => ((0.0, -1.0), (1.0, 0.0)),
            _ => ((1.0, 0.0), (0.0, 1.0)),
        };
        let mut bounds = BoxPts {
            left: f32::INFINITY,
            right: f32::NEG_INFINITY,
            bottom: f32::INFINITY,
            top: f32::NEG_INFINITY,
        };
        for x in [start, end] {
            for y in [low * TEXT_SIZE, high * TEXT_SIZE] {
                let point = (
                    (START.0 + x * along.0 + y * up.0) as f32,
                    (START.1 + x * along.1 + y * up.1) as f32,
                );
                bounds.left = bounds.left.min(point.0);
                bounds.right = bounds.right.max(point.0);
                bounds.bottom = bounds.bottom.min(point.1);
                bounds.top = bounds.top.max(point.1);
            }
        }
        bounds
    }

    /// The redaction area for a box in page coordinates.
    pub fn area(&self, bounds: BoxPts) -> RedactArea {
        let [left, bottom, width, height] = self.frame.visible();
        // Shares of the unrotated page, measured from its top left corner.
        let x = |value: f32| (f64::from(value) - left) / width;
        let y = |value: f32| 1.0 - (f64::from(value) - bottom) / height;
        let (x1, x2) = (x(bounds.left), x(bounds.right));
        let (y1, y2) = (y(bounds.top), y(bounds.bottom));
        let [left, top, right, bottom] = match self.frame {
            PageFrame::Rotated(90) => [1.0 - y2, x1, 1.0 - y1, x2],
            PageFrame::Rotated(180) => [1.0 - x2, 1.0 - y2, 1.0 - x1, 1.0 - y1],
            PageFrame::Rotated(270) => [y1, 1.0 - x2, y2, 1.0 - x1],
            _ => [x1, y1, x2, y2],
        };
        RedactArea {
            page_index: 0,
            left: left * 100.0,
            top: top * 100.0,
            width: (right - left) * 100.0,
            height: (bottom - top) * 100.0,
        }
    }

    /// How much wider the word is than its letters.
    fn extra_width(&self) -> f64 {
        let count = self.word.chars().count();
        let spaces = self.word.chars().filter(|letter| *letter == ' ').count();
        match self.layout {
            // The numbers after the letters, alternately 40 and -25.
            TextLayout::Array => (0..count)
                .map(|index| -array_number(index) / 1000.0 * TEXT_SIZE)
                .sum(),
            TextLayout::CharSpacing => (count / 2) as f64 * 0.6 + (count - count / 2) as f64 * 0.2,
            TextLayout::WordSpacing if !matches!(self.font, LayoutFont::CidTrueType(_)) => {
                spaces as f64 * 3.0
            }
            TextLayout::HorizontalScale => 0.15 * Letters::new(self.font).width(self.word),
            _ => 0.0,
        }
    }

    /// Writes the line; returns the content of a form if it draws one.
    fn draw(&self, letters: &Letters<'_>, out: &mut String) -> Option<String> {
        let (x0, y0) = START;
        let show = |text: &str| format!("{} Tj", letters.string(text));
        let word_start = letters.width(self.before);
        let after_start = word_start + letters.width(self.word) + self.extra_width();
        let line = format!("{}{}{}", self.before, self.word, self.after);
        // Each letter of the word: index, string and distance from the start.
        let mut distance = word_start;
        let word: Vec<(usize, String, f64)> = self
            .word
            .chars()
            .enumerate()
            .map(|(index, letter)| {
                let text = letter.to_string();
                let at = distance;
                distance += letters.width(&text);
                (index, text, at)
            })
            .collect();
        let half = word.len() / 2;
        let (first_half, second_half): (String, String) = (
            self.word.chars().take(half).collect(),
            self.word.chars().skip(half).collect(),
        );
        let font = format!("/F1 {TEXT_SIZE} Tf");
        let simple =
            |text: &str, x: f64| format!("BT {font} {} {y0} Td {} ET\n", x0 + x, show(text));
        // The line with `middle` in one text object; `before` flows into it.
        let flowing = |middle: &str| {
            format!(
                "BT {font} {x0} {y0} Td {}\n{middle}{} ET\n",
                show(self.before),
                show(self.after)
            )
        };
        // The same, but what follows the word has its own matrix.
        let placed = |middle: &str| {
            format!(
                "BT {font} {x0} {y0} Td {}\n{middle}1 0 0 1 {} {y0} Tm {} ET\n",
                show(self.before),
                x0 + after_start,
                show(self.after)
            )
        };
        let each = |write: &dyn Fn(usize, &str, f64) -> String| -> String {
            word.iter()
                .map(|(index, text, at)| write(*index, text, *at))
                .collect()
        };
        let around = |middle: &str| {
            format!(
                "{}{middle}{}",
                simple(self.before, 0.0),
                simple(self.after, after_start)
            )
        };
        // `Td` from one letter to the next.
        let step = |index: usize, at: f64| {
            at - index
                .checked_sub(1)
                .and_then(|previous| word.get(previous))
                .map_or(0.0, |previous| previous.2)
        };
        let turned = |angle: f64| {
            let (sin, cos) = angle.to_radians().sin_cos();
            format!(
                "BT {font} {cos:.6} {sin:.6} {:.6} {cos:.6} {x0} {y0} Tm {} {} {} ET\n",
                -sin,
                show(self.before),
                show(self.word),
                show(self.after)
            )
        };
        let last = word.len().saturating_sub(1);

        let content = match self.layout {
            TextLayout::OneString => simple(&line, 0.0),
            TextLayout::Vertical => simple(&line, 0.0),
            TextLayout::Array => {
                let word = each(&|index, text, _| {
                    format!("{} {} ", letters.string(text), array_number(index))
                });
                format!(
                    "BT {font} {x0} {y0} Td [{} {word}{}] TJ ET\n",
                    letters.string(self.before),
                    letters.string(self.after)
                )
            }
            TextLayout::MovePerLetter => placed(&each(&|index, text, at| {
                format!("{} 0 Td {}\n", step(index, at), show(text))
            })),
            TextLayout::MatrixPerLetter => placed(&each(&|_, text, at| {
                format!("1 0 0 1 {} {y0} Tm {}\n", x0 + at, show(text))
            })),
            TextLayout::NextLinePerLetter => placed(&each(&|index, text, at| {
                format!("5 TL {} 5 Td T* {}\n", step(index, at), show(text))
            })),
            TextLayout::QuotePerLetter => placed(&each(&|index, text, at| {
                format!("5 TL {} 5 Td {} '\n", step(index, at), letters.string(text))
            })),
            TextLayout::DoubleQuotePerLetter => placed(&format!(
                "{}0 Tw 0 Tc\n",
                each(&|index, text, at| {
                    format!(
                        "5 TL {} 5 Td 0.3 0.1 {} \"\n",
                        step(index, at),
                        letters.string(text)
                    )
                })
            )),
            TextLayout::BlockPerLetter => around(&each(&|_, text, at| simple(text, at))),
            TextLayout::GroupPerLetter => around(&each(&|_, text, at| {
                format!(
                    "q 1 0 0 1 {} {y0} cm BT {font} {} ET Q\n",
                    x0 + at,
                    show(text)
                )
            })),
            TextLayout::ShiftInsideWord => format!(
                "q 1 0 0 1 {x0} {y0} cm BT {font} {} {} ET\n\
                 1 0 0 1 {} 0 cm BT {font} {} {} ET Q\n",
                show(self.before),
                show(&first_half),
                word_start + letters.width(&first_half),
                show(&second_half),
                show(self.after)
            ),
            TextLayout::CharSpacing => flowing(&format!(
                "0.6 Tc {} 0.2 Tc {} 0 Tc\n",
                show(&first_half),
                show(&second_half)
            )),
            TextLayout::WordSpacing => flowing(&format!("3 Tw {} 0 Tw\n", show(self.word))),
            TextLayout::HorizontalScale => flowing(&format!("115 Tz {} 100 Tz\n", show(self.word))),
            TextLayout::Rise => flowing(&format!(
                "{}0 Ts\n",
                each(&|index, text, _| format!("{} Ts {}\n", index % 2 * 3, show(text)))
            )),
            TextLayout::RenderingMode => flowing(&format!(
                "0.3 w {}0 Tr\n",
                each(&|index, text, _| format!("{} Tr {}\n", index % 4, show(text)))
            )),
            TextLayout::Size => placed(&format!(
                "{}{font}\n",
                each(&|index, text, at| {
                    // The last letter ends where a full-size letter ends.
                    let size = if index % 2 == 1 && index != last {
                        TEXT_SIZE * 0.75
                    } else {
                        TEXT_SIZE
                    };
                    format!("/F1 {size} Tf {} 0 Td {}\n", step(index, at), show(text))
                })
            )),
            TextLayout::Colour => flowing(&format!(
                "{}0 g\n",
                each(&|index, text, _| {
                    let colour = ["1 0 0 rg", "0 1 1 0 k", "0.5 g", "/DeviceRGB cs 0 0 1 sc"];
                    format!("{} {}\n", colour[index % 4], show(text))
                })
            )),
            TextLayout::Transparency => around(&format!(
                "{}/Solid gs\n",
                each(&|index, text, at| {
                    let name = if index % 2 == 0 { "Clear" } else { "Solid" };
                    format!("/{name} gs {}", simple(text, at))
                })
            )),
            TextLayout::MarkedPerLetter => flowing(&each(&|index, text, _| {
                format!("/Span <</MCID {index}>> BDC {} EMC\n", show(text))
            })),
            TextLayout::ActualText => flowing(&format!(
                "/Span <</MCID 3 /ActualText ({})>> BDC {} EMC\n",
                self.word,
                show(self.word)
            )),
            TextLayout::Layer => around(&format!(
                "/OC /Layer1 BDC {}EMC\n",
                simple(self.word, word_start)
            )),
            TextLayout::ClipPerLetter => around(&each(&|_, text, at| {
                format!(
                    "q {} {} {} {} re W n {}Q\n",
                    x0 + at,
                    y0 - 4.0,
                    letters.width(text),
                    TEXT_SIZE + 4.0,
                    simple(text, at)
                )
            })),
            TextLayout::Underlined => format!(
                "{}{} {} {} 0.6 re f\n",
                flowing(&format!("{}\n", show(self.word))),
                x0 + word_start,
                y0 - 1.6,
                after_start - word_start
            ),
            TextLayout::Highlighted => format!(
                "1 1 0 rg {} {} {} {} re f 0 g\n{}",
                x0 + word_start,
                y0 - 3.0,
                after_start - word_start,
                TEXT_SIZE + 2.0,
                flowing(&format!("{}\n", show(self.word)))
            ),
            TextLayout::Form | TextLayout::ClippedForm | TextLayout::InheritingForm => {
                let inherits = self.layout == TextLayout::InheritingForm;
                let mut form = String::new();
                if self.layout == TextLayout::ClippedForm {
                    form.push_str("10 10 400 60 re W n\n");
                }
                let set_font = if inherits { "" } else { font.as_str() };
                let _ = writeln!(
                    form,
                    "BT {set_font} {} 40 Td {} ET",
                    20.0 + word_start,
                    show(self.word)
                );
                // The form's own matrix moves it down by 20.
                let state = if inherits { "BT 0 Tc ET" } else { "" };
                out.push_str(&around(&format!(
                    "{state} q 1 0 0 1 {} {} cm /Form1 Do Q\n",
                    x0 - 20.0,
                    y0 - 20.0
                )));
                return Some(form);
            }
            TextLayout::ScaledOutline => around(&format!(
                "q 0.5 0 0 0.5 0 0 cm 0.8 w [3 1] 0 d BT 1 Tr /F1 {} Tf {} {} Td {} ET Q\n",
                TEXT_SIZE * 2.0,
                (x0 + word_start) * 2.0,
                y0 * 2.0,
                show(self.word)
            )),
            TextLayout::LettersAsClip => around(&format!(
                "q BT 7 Tr {font} {} {y0} Td {} ET 0 0.4 0.8 rg {} {} 300 20 re f Q\n",
                x0 + word_start,
                show(self.word),
                x0 + word_start - 5.0,
                y0 - 5.0
            )),
            TextLayout::Mirrored => format!(
                "q 0.75 0 0 -0.75 0 {PAGE_HEIGHT} cm BT /F1 {} Tf 1 0 0 -1 {} {} Tm {} {} {} ET Q\n",
                TEXT_SIZE / 0.75,
                x0 / 0.75,
                (PAGE_HEIGHT - y0) / 0.75,
                show(self.before),
                show(self.word),
                show(self.after)
            ),
            TextLayout::Turned90 => turned(90.0),
            TextLayout::Turned30 => turned(30.0),
        };
        out.push_str(&content);
        None
    }
}

/// The `TJ` number after a letter.
fn array_number(index: usize) -> f64 {
    if index.is_multiple_of(2) { 40.0 } else { -25.0 }
}

/// Widths and codes of the letters.
struct Letters<'a> {
    font: LayoutFont<'a>,
    face: Option<ttf_parser::Face<'a>>,
}

impl<'a> Letters<'a> {
    fn new(font: LayoutFont<'a>) -> Self {
        let face = match font {
            LayoutFont::SimpleTrueType(program) | LayoutFont::CidTrueType(program) => {
                Some(ttf_parser::Face::parse(program, 0).expect("parse the layout font"))
            }
            _ => None,
        };
        Self { font, face }
    }

    fn milli(&self, letter: char) -> f64 {
        letter_milli(self.face.as_ref(), letter)
    }

    /// The width of `text` at [`TEXT_SIZE`].
    fn width(&self, text: &str) -> f64 {
        text.chars().map(|letter| self.milli(letter)).sum::<f64>() / 1000.0 * TEXT_SIZE
    }

    /// `text` as a string operand.
    fn string(&self, text: &str) -> String {
        assert!(text.is_ascii(), "layout text is ASCII");
        if let (LayoutFont::CidTrueType(_), Some(face)) = (self.font, &self.face) {
            let codes: String = text
                .chars()
                .map(|letter| format!("{:04X}", glyph(face, letter).0))
                .collect();
            return format!("<{codes}>");
        }
        let mut escaped = String::from("(");
        for letter in text.chars() {
            if matches!(letter, '(' | ')' | '\\') {
                escaped.push('\\');
            }
            escaped.push(letter);
        }
        escaped.push(')');
        escaped
    }
}

fn glyph(face: &ttf_parser::Face<'_>, letter: char) -> ttf_parser::GlyphId {
    face.glyph_index(letter).expect("the font has the letter")
}

fn letter_milli(face: Option<&ttf_parser::Face<'_>>, letter: char) -> f64 {
    match face {
        Some(face) => {
            let advance = face.glyph_hor_advance(glyph(face, letter)).unwrap_or(0);
            (f64::from(advance) * 1000.0 / f64::from(face.units_per_em())).round()
        }
        None => f64::from(StandardFont::Helvetica.width_for_code_milli(letter as u8)),
    }
}

fn add_font(document: &mut Document, font: LayoutFont<'_>, vertical: bool) -> ObjectId {
    let printable = 32u8..=126;
    let program = match font {
        LayoutFont::Helvetica => {
            return document.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
                "Encoding" => "WinAnsiEncoding",
            });
        }
        LayoutFont::Type3 => {
            let mut procedures = Dictionary::new();
            // As in Chrome, an unused code has some letter and no width.
            let mut differences: Vec<Object> = vec![31.into(), "g65".into()];
            let mut widths: Vec<Object> = vec![0.into()];
            for code in printable {
                let width = letter_milli(None, char::from(code));
                // As in Ghostscript, the letter has a more precise width.
                let precise = width + 0.3;
                let name = format!("g{code}");
                // A box with a notch that depends on the letter.
                let content = if code == b' ' {
                    format!("{precise} 0 0 0 0 0 d1")
                } else {
                    format!(
                        "{precise} 0 40 0 {right} 700 d1 40 0 {inner} 700 re 90 {notch} 60 60 re f*",
                        right = width - 40.0,
                        inner = width - 80.0,
                        notch = u32::from(code) * 5,
                    )
                };
                let procedure =
                    document.add_object(Stream::new(Dictionary::new(), content.into_bytes()));
                differences.push(Object::Name(name.clone().into_bytes()));
                widths.push(width.into());
                procedures.set(name, procedure);
            }
            let mut unicode = String::from(
                "begincmap\n1 begincodespacerange <00> <FF> endcodespacerange\n95 beginbfchar\n",
            );
            for code in 32u8..=126 {
                let _ = writeln!(unicode, "<{code:02X}> <{code:04X}>");
            }
            unicode.push_str("endbfchar\nendcmap\n");
            let unicode = document.add_object(Stream::new(Dictionary::new(), unicode.into_bytes()));
            return document.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type3",
                "ToUnicode" => unicode,
                "FontBBox" => vec![0.into(), 0.into(), 1000.into(), 700.into()],
                "FontMatrix" => vec![
                    0.001.into(), 0.into(), 0.into(), 0.001.into(), 0.into(), 0.into(),
                ],
                "CharProcs" => procedures,
                "Encoding" => dictionary! { "Type" => "Encoding", "Differences" => differences },
                "FirstChar" => 31,
                "LastChar" => 126,
                "Widths" => widths,
                "Resources" => dictionary! {},
            });
        }
        LayoutFont::SimpleTrueType(program) | LayoutFont::CidTrueType(program) => program,
    };

    let face = ttf_parser::Face::parse(program, 0).expect("parse the layout font");
    let scaled = |value: i16| f64::from(value) * 1000.0 / f64::from(face.units_per_em());
    let bbox = face.global_bounding_box();
    let file = document.add_object(super::flate_stream(
        dictionary! { "Length1" => program.len() as i64 },
        program,
    ));
    let simple = matches!(font, LayoutFont::SimpleTrueType(_));
    let descriptor = document.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => "LayoutFont",
        "Flags" => if simple { 32 } else { 4 },
        "FontBBox" => [bbox.x_min, bbox.y_min, bbox.x_max, bbox.y_max]
            .map(|value| Object::from(scaled(value)))
            .to_vec(),
        "ItalicAngle" => 0,
        "Ascent" => scaled(face.ascender()),
        "Descent" => scaled(face.descender()),
        "CapHeight" => 700,
        "StemV" => 80,
        "FontFile2" => file,
    });
    if simple {
        let widths: Vec<Object> = printable
            .map(|code| letter_milli(Some(&face), char::from(code)).into())
            .collect();
        return document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "TrueType",
            "BaseFont" => "LayoutFont",
            "Encoding" => "WinAnsiEncoding",
            "FirstChar" => 32,
            "LastChar" => 126,
            "Widths" => widths,
            "FontDescriptor" => descriptor,
        });
    }

    let mut widths: Vec<Object> = Vec::new();
    let mut unicode = String::from(
        "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
         1 begincodespacerange <0000> <FFFF> endcodespacerange\n95 beginbfchar\n",
    );
    for code in printable {
        let letter = char::from(code);
        let id = glyph(&face, letter).0;
        widths.push(i64::from(id).into());
        widths.push(Object::Array(vec![
            letter_milli(Some(&face), letter).into(),
        ]));
        let _ = writeln!(unicode, "<{id:04X}> <{code:04X}>");
    }
    unicode.push_str("endbfchar\nendcmap CMapName currentdict /CMap defineresource pop end end\n");
    let unicode = document.add_object(Stream::new(Dictionary::new(), unicode.into_bytes()));
    let descendant = document.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => "LayoutFont",
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
        "FontDescriptor" => descriptor,
        "DW" => 1000,
        "W" => widths,
        "CIDToGIDMap" => "Identity",
    });
    document.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "LayoutFont",
        "Encoding" => if vertical { "Identity-V" } else { "Identity-H" },
        "DescendantFonts" => vec![descendant.into()],
        "ToUnicode" => unicode,
    })
}
