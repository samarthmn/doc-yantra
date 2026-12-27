//! Mistakes that a redaction could make. [`redact_pure_with_mistake`] makes one
//! of them in a finished file; the check that follows has to refuse it.

use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use super::{PageLetter, flate_stream, page_letters};
use crate::redact_pure::{TestHooks, redact_pure_inner};
use crate::redact_types::{RedactArea, RedactOutput};

/// Something in a redacted file that must not be there. The first page of the
/// source is one of [`super::layouts`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mistake {
    /// The letter with this number is put back, counted in the source. The text
    /// has to be in Helvetica; this holds for the next two as well.
    LetterLeft(usize),
    /// One that should stay is taken out.
    LetterLost(usize),
    /// One that should stay stands somewhere else.
    LetterMoved(usize),

    /// The width of removed letters stands behind kept ones.
    Gap,
    /// A place for text without letters.
    PlaceLeft,
    /// A coordinate system that nothing is drawn in.
    ShiftLeft,
    /// A clip with nothing under it.
    ClipLeft,
    /// A colour that nothing has.
    ColourLeft,
    /// Text is placed from the end of other text.
    RelativePlace,
    /// A number that ties text to the structure tree.
    MarkLeft,

    /// The first black shape is cut into this many.
    BoxPerLetter(usize),

    /// The clip of an underline has a gap where a removed letter crossed it.
    UnderlineGap,

    /// An embedded font has the outlines of the source again.
    OldOutlines,
    /// It has them in a file that differs from that of the source.
    MoreOutlines,
    MoreWidths,
    /// `/CharSet` with the names of letters.
    MoreNames,
    /// The table of texts has one more letter.
    MoreTexts,
    /// A Type 3 font has glyphs that nothing draws.
    MoreGlyphs,

    FileIdentifier,
    /// A font in the resources that no text has.
    UnusedResource,
    HiddenPage,
    Template,
    Script,
    FormData,
    Tags,
}

impl Mistake {
    /// `output` with the mistake in it.
    fn made_in(self, source: &[u8], output: &[u8]) -> Vec<u8> {
        let mut document = Document::load_mem(output).expect("load the output");
        let page = *document.get_pages().values().next().expect("a page");
        match self {
            Self::LetterLeft(_) | Self::LetterLost(_) | Self::LetterMoved(_) => {
                let letters = self.letters(source, output);
                edit_content(&mut document, page, |text| {
                    format!("{letters}{}", &text[black_group(&text)..])
                });
            }
            Self::Gap => edit_content(&mut document, page, |text| {
                text.replacen(")]TJ", ")-2500]TJ", 1)
            }),
            Self::PlaceLeft => insert(&mut document, page, "BT\n1 0 0 1 110 640 Tm\nET\n"),
            Self::ShiftLeft => insert(&mut document, page, "q\n1 0 0 1 38 0 cm\nQ\n"),
            Self::ClipLeft => insert(&mut document, page, "q\n110 637 31 12 re\nW\nn\nQ\n"),
            Self::ColourLeft => insert(&mut document, page, "0.5 g\n"),
            Self::RelativePlace => edit_content(&mut document, page, |text| {
                text.replacen("1 0 0 1 72 640 Tm", "72 640 Td", 1)
            }),
            Self::MarkLeft => edit_content(&mut document, page, |text| {
                format!(
                    "/P <</MCID 3>> BDC\n{}",
                    text.replacen("ET\n", "ET\nEMC\n", 1)
                )
            }),
            Self::BoxPerLetter(count) => edit_content(&mut document, page, |text| {
                let start = black_group(&text) + "q\n0 0 0 rg\n".len();
                let (before, shapes) = text.split_at(start);
                let (first, rest) = shapes.split_once(" re\nf\n").expect("a black box");
                let numbers: Vec<f64> = first
                    .split(' ')
                    .map(|number| number.parse().expect("a number"))
                    .collect();
                let step = numbers[2] / count as f64;
                let boxes: String = (0..count)
                    .map(|index| {
                        let left = numbers[0] + step * index as f64;
                        format!("{left:.2} {} {step:.2} {} re\nf\n", numbers[1], numbers[3])
                    })
                    .collect();
                format!("{before}{boxes}{rest}")
            }),
            Self::UnderlineGap => insert(
                &mut document,
                page,
                "q\n0 0 600 800 re\n115 637.5 5 1.5 re\nW*\nn\n72 638 200 0.6 re\nf\nQ\n",
            ),
            Self::OldOutlines | Self::MoreOutlines => {
                for (key, name, mut program) in outlines_of(source) {
                    if self == Self::MoreOutlines {
                        let content = program.decompressed_content();
                        let mut content = content.unwrap_or(program.content);
                        content.extend([0; 4]);
                        program = flate_stream(Dictionary::new(), &content);
                    }
                    let id = document.add_object(program);
                    edit_dicts(&mut document, "FontDescriptor", |dict| {
                        if dict.has(key) && plain_name(dict) == name {
                            dict.set(key, id);
                        }
                    });
                }
            }
            Self::MoreWidths => edit_dicts(&mut document, "Font", |font| {
                if let Ok(widths) = font.get_mut(b"Widths").and_then(Object::as_array_mut) {
                    widths.push(611.into());
                }
                if let Ok(widths) = font.get_mut(b"W").and_then(Object::as_array_mut) {
                    widths.extend([999.into(), vec![611.into()].into()]);
                }
            }),
            Self::MoreNames => edit_dicts(&mut document, "FontDescriptor", |descriptor| {
                descriptor.set("CharSet", Object::string_literal("/B/P/S"));
            }),
            Self::MoreTexts => {
                let table = "1 begincodespacerange <00> <FF> endcodespacerange\n\
                             1 beginbfchar <C8> <0050> endbfchar\n";
                let id = document.add_object(Stream::new(Dictionary::new(), table.into()));
                edit_dicts(&mut document, "Font", |font| font.set("ToUnicode", id));
            }
            Self::MoreGlyphs => {
                let glyph = b"600 0 0 0 600 700 d1 0 0 600 700 re f".to_vec();
                let id = document.add_object(Stream::new(Dictionary::new(), glyph));
                edit_dicts(&mut document, "Font", |font| {
                    if let Ok(glyphs) = font.get_mut(b"CharProcs").and_then(Object::as_dict_mut) {
                        glyphs.set("more", id);
                        glyphs.set("evenmore", id);
                    }
                });
            }
            Self::FileIdentifier => {
                let id = Object::string_literal("0123456789abcdef");
                document.trailer.set("ID", vec![id.clone(), id]);
            }
            Self::UnusedResource => {
                let font = document.add_object(dictionary! {
                    "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier",
                });
                let page = document.get_dictionary_mut(page).expect("the page");
                let resources = page.get_mut(b"Resources").and_then(Object::as_dict_mut);
                resources
                    .and_then(|resources| resources.get_mut(b"Font"))
                    .and_then(Object::as_dict_mut)
                    .expect("the fonts of the page")
                    .set("F9", font);
            }
            Self::HiddenPage => {
                let hidden = document.get_dictionary(page).expect("the page").clone();
                document.add_object(hidden);
            }
            Self::Template => {
                let hidden = document.get_dictionary(page).expect("the page").clone();
                let hidden = document.add_object(hidden);
                let names = vec![Object::string_literal("a"), hidden.into()];
                let names = dictionary! { "Templates" => dictionary! { "Names" => names } };
                catalog(&mut document).set("Names", names);
            }
            Self::Script => catalog(&mut document).set(
                "OpenAction",
                dictionary! { "S" => "JavaScript", "JS" => Object::string_literal("beep()") },
            ),
            Self::FormData => catalog(&mut document).set(
                "AcroForm",
                dictionary! {
                    "Fields" => Object::Array(Vec::new()),
                    "XFA" => Object::string_literal("<xfa/>"),
                },
            ),
            Self::Tags => catalog(&mut document)
                .set("StructTreeRoot", dictionary! { "Type" => "StructTreeRoot" }),
        }
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).expect("save the output");
        bytes
    }

    /// The letters of the first page, each at its place.
    fn letters(self, source: &[u8], output: &[u8]) -> String {
        let read = |pdf| page_letters(pdf, 0).expect("read the letters");
        let same = |a: &PageLetter, b: &PageLetter| {
            a.text == b.text && (a.origin.0 - b.origin.0).hypot(a.origin.1 - b.origin.1) < 0.1
        };
        let mut kept = read(output).into_iter().peekable();
        let mut content = String::from("BT\n/F1 12 Tf\n");
        for (index, letter) in read(source).into_iter().enumerate() {
            let is_kept = kept.next_if(|kept| same(kept, &letter)).is_some();
            let is_there = is_kept && self != Self::LetterLost(index);
            if !is_there && self != Self::LetterLeft(index) {
                continue;
            }
            let shift = if self == Self::LetterMoved(index) {
                3.0
            } else {
                0.0
            };
            let (x, y) = (letter.origin.0 + shift, letter.origin.1);
            let text = letter.text.expect("a letter with a text");
            content.push_str(&format!("1 0 0 1 {x:.3} {y:.3} Tm\n[({text})]TJ\n"));
        }
        content + "ET\n"
    }
}

/// Runs pure redaction and makes a mistake in the finished file. The checks come
/// after it and must refuse the file.
pub fn redact_pure_with_mistake(
    pdf: &[u8],
    areas: &[RedactArea],
    mistake: Mistake,
) -> crate::Result<RedactOutput> {
    redact_pure_with_change(pdf, areas, |output| mistake.made_in(pdf, &output))
}

/// The same with any change of the finished file.
pub fn redact_pure_with_change(
    pdf: &[u8],
    areas: &[RedactArea],
    change: impl Fn(Vec<u8>) -> Vec<u8>,
) -> crate::Result<RedactOutput> {
    let hooks = TestHooks {
        skip: None,
        change: Some(&change),
    };
    redact_pure_inner(pdf, areas, &hooks)
}

fn catalog(document: &mut Document) -> &mut Dictionary {
    document.catalog_mut().expect("a catalog")
}

/// Where the group with the black shapes starts.
fn black_group(content: &str) -> usize {
    content.rfind("q\n0 0 0 rg\n").expect("the black shapes")
}

fn edit_content(document: &mut Document, page: ObjectId, edit: impl FnOnce(String) -> String) {
    let content = document.get_page_content(page).expect("page content");
    let content = String::from_utf8(content).expect("plain content");
    let edited = edit(content.clone());
    assert_ne!(content, edited, "the mistake changes nothing");
    let id = document.add_object(Stream::new(Dictionary::new(), edited.into_bytes()));
    let page = document.get_dictionary_mut(page).expect("the page");
    page.set("Contents", id);
    document.prune_objects();
}

fn insert(document: &mut Document, page: ObjectId, content: &str) {
    edit_content(document, page, |mut text| {
        text.insert_str(black_group(&text), content);
        text
    });
}

/// Changes all objects of this type.
fn edit_dicts(document: &mut Document, kind: &str, edit: impl Fn(&mut Dictionary)) {
    for object in document.objects.values_mut() {
        if let Object::Dictionary(dict) = object
            && dict.has_type(kind.as_bytes())
        {
            edit(dict);
        }
    }
}

/// The name of a font without its tag.
fn plain_name(descriptor: &Dictionary) -> Vec<u8> {
    let name = descriptor.get(b"FontName").and_then(Object::as_name);
    let name = name.expect("a font name");
    let start = name.iter().position(|byte| *byte == b'+');
    name[start.map_or(0, |start| start + 1)..].to_vec()
}

/// The font programs of a file, their keys in the font descriptors and names.
fn outlines_of(pdf: &[u8]) -> Vec<(&'static [u8], Vec<u8>, Stream)> {
    let document = Document::load_mem(pdf).expect("load the source");
    let keys: [&[u8]; 3] = [b"FontFile", b"FontFile2", b"FontFile3"];
    let programs = document.objects.values().filter_map(|object| {
        let descriptor = object.as_dict().ok()?;
        let key = keys.into_iter().find(|key| descriptor.has(key))?;
        let id = descriptor.get(key).ok()?.as_reference().ok()?;
        let program = document.get_object(id).ok()?.as_stream().ok()?;
        Some((key, plain_name(descriptor), program.clone()))
    });
    programs.collect()
}
