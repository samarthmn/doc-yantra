//! The check of a redacted file against its source refuses every kind of
//! mistake, and nothing that redaction writes.

use std::path::{Path, PathBuf};

use pdf_core::redact_pure::redact_pure;
use pdf_core::redact_types::{BoxPts, RedactArea};
use pdf_core::testkit::layouts::{LayoutFont, LayoutPage, TextLayout};
use pdf_core::testkit::mistakes::{Mistake, redact_pure_with_change, redact_pure_with_mistake};
use pdf_core::testkit::{audit_redaction, page_letters};

const LETTERS: &str = "audit_letters";
const CONTENT: &str = "audit_content";
const BARS: &str = "audit_bars";
const FONTS: &str = "audit_fonts";

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// A line with a word in this font, and the thin area along its letters.
fn line(font: LayoutFont<'_>) -> (Vec<u8>, RedactArea) {
    let mut page = LayoutPage::new(TextLayout::OneString, "Priya Sharma");
    page.font = font;
    (page.pdf(), page.area(page.word_box(0.1, 0.45)))
}

#[test]
fn every_mistake_is_refused() {
    let program = std::fs::read(
        repository().join("packages/doc-yantra-fonts/fonts/LiberationSans-Regular.ttf"),
    );
    let program = program.expect("read the font");
    let plain = LayoutFont::Helvetica;
    let true_type = LayoutFont::SimpleTrueType(&program);
    // "Buyer: " has seven letters, "Priya Sharma" twelve.
    let cases = [
        (Mistake::LetterLeft(7), plain, LETTERS),
        (Mistake::LetterLeft(12), plain, LETTERS),
        (Mistake::LetterLeft(18), plain, LETTERS),
        (Mistake::LetterLost(2), plain, LETTERS),
        (Mistake::LetterMoved(2), plain, LETTERS),
        (Mistake::Gap, plain, CONTENT),
        (Mistake::PlaceLeft, plain, CONTENT),
        (Mistake::ShiftLeft, plain, CONTENT),
        (Mistake::ClipLeft, plain, CONTENT),
        (Mistake::ColourLeft, plain, CONTENT),
        (Mistake::RelativePlace, plain, CONTENT),
        (Mistake::MarkLeft, plain, CONTENT),
        (Mistake::BoxPerLetter(12), plain, BARS),
        (Mistake::BoxPerLetter(3), plain, BARS),
        (Mistake::UnderlineGap, plain, BARS),
        (Mistake::OldOutlines, true_type, FONTS),
        (Mistake::MoreOutlines, true_type, FONTS),
        (Mistake::MoreWidths, true_type, FONTS),
        (Mistake::MoreNames, true_type, FONTS),
        (Mistake::MoreTexts, true_type, FONTS),
        (Mistake::MoreWidths, LayoutFont::Type3, FONTS),
        (Mistake::MoreTexts, LayoutFont::Type3, FONTS),
        (Mistake::MoreGlyphs, LayoutFont::Type3, FONTS),
        (Mistake::FileIdentifier, plain, "/ID"),
        (
            Mistake::UnusedResource,
            plain,
            "resources that no page content uses",
        ),
        (Mistake::HiddenPage, plain, "a page outside the page tree"),
        (Mistake::Template, plain, "/Templates"),
        (Mistake::Script, plain, "a script"),
        (Mistake::FormData, plain, "/XFA"),
        (Mistake::Tags, plain, "/StructTreeRoot"),
    ];
    for (mistake, font, reason) in cases {
        let (pdf, area) = line(font);
        redact_pure(&pdf, &[area]).expect("redact without a mistake");
        match redact_pure_with_mistake(&pdf, &[area], mistake) {
            Ok(_) => panic!("{mistake:?} is not refused"),
            Err(error) => {
                let error = error.to_string();
                assert!(error.contains(reason), "{mistake:?}: {error}");
            }
        }
    }
}

/// Areas that a bar stands for do not make room for more black shapes.
#[test]
fn a_bar_cut_into_as_many_as_there_are_areas_is_refused() {
    let page = LayoutPage::new(TextLayout::OneString, "Priya Sharma");
    let word = page.word_box(0.1, 0.45);
    let width = (word.right - word.left) / 4.0;
    let areas: Vec<RedactArea> = (0..4)
        .map(|part| {
            let left = word.left + width * part as f32;
            let right = left + width;
            page.area(BoxPts {
                left,
                right,
                ..word
            })
        })
        .collect();
    redact_pure(&page.pdf(), &areas).expect("redact without a mistake");
    for count in 2..=4 {
        let error = redact_pure_with_mistake(&page.pdf(), &areas, Mistake::BoxPerLetter(count))
            .expect_err("more bars than runs");
        assert!(error.to_string().contains(BARS), "{count}: {error}");
    }
}

/// Every kind of font program.
#[test]
fn fonts_with_more_than_their_letters_are_refused() {
    for kind in [
        "chrome",
        "libreoffice",
        "libreoffice-type1",
        "ghostscript-cff",
        "ghostscript-cid",
        "office-cff",
    ] {
        let file = format!("tests/fixtures/pdf-core/kept-fonts/{kind}-a.pdf");
        let pdf = std::fs::read(repository().join(file)).expect("read a fixture");
        // All lines of the first page but the first one, so that the fonts lose
        // letters.
        let letters = page_letters(&pdf, 0).expect("read the letters");
        let first = letters[0].origin.1;
        let (_, height) = pdf_core::meta::page_sizes(&pdf).expect("page sizes")[0];
        let area = RedactArea {
            page_index: 0,
            left: 0.0,
            top: (height - first + 5.0) / height * 100.0,
            width: 100.0,
            height: 60.0,
        };
        redact_pure(&pdf, &[area]).expect("redact without a mistake");
        for mistake in [
            Mistake::OldOutlines,
            Mistake::MoreOutlines,
            Mistake::MoreWidths,
            Mistake::MoreNames,
            Mistake::MoreTexts,
        ] {
            match redact_pure_with_mistake(&pdf, &[area], mistake) {
                Ok(_) => panic!("{kind}: {mistake:?} is not refused"),
                Err(error) => {
                    let error = error.to_string();
                    assert!(error.contains(FONTS), "{kind}, {mistake:?}: {error}");
                }
            }
        }
    }
}

/// The same letters written one by one are no mistake.
#[test]
fn putting_nothing_back_is_accepted() {
    let (pdf, area) = line(LayoutFont::Helvetica);
    let count = page_letters(&pdf, 0).expect("read the letters").len();
    redact_pure_with_mistake(&pdf, &[area], Mistake::LetterLeft(count))
        .expect("the letters are those that stay");
}

#[test]
fn a_file_is_checked_against_its_own_source_and_areas() {
    let (pdf, area) = line(LayoutFont::Helvetica);
    let new = redact_pure(&pdf, &[area]).expect("redact the word");
    let check =
        |source: &[u8], area: RedactArea| audit_redaction(source, &new.pdf, &[area], &new.warnings);
    check(&pdf, area).expect("the file fits");

    let further = RedactArea {
        left: area.left - 5.0,
        ..area
    };
    assert!(
        check(&pdf, further).is_err(),
        "letters in the area are there"
    );
    let elsewhere = RedactArea {
        top: area.top + 30.0,
        ..area
    };
    assert!(check(&pdf, elsewhere).is_err(), "letters are gone");
    let mut other = LayoutPage::new(TextLayout::OneString, "Priya Sharma");
    other.before = "Bayer: ";
    assert!(check(&other.pdf(), area).is_err(), "it is another text");
}

/// What redaction does to a file is checked before anything is returned.
#[test]
fn the_source_itself_is_refused() {
    let (pdf, area) = line(LayoutFont::Helvetica);
    assert!(redact_pure_with_change(&pdf, &[area], |_| pdf.clone()).is_err());
}

fn pdf_files(folder: &Path, found: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(folder).expect("read a folder of fixtures");
    for path in entries.map(|entry| entry.expect("a fixture").path()) {
        if path.is_dir() {
            pdf_files(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "pdf") {
            found.push(path);
        }
    }
}

/// Boxes anywhere on the pages of all fixtures. A file can be refused for what
/// it is, but not because of what redaction made of it.
#[test]
fn what_redaction_writes_is_accepted() {
    let mut files = Vec::new();
    pdf_files(&repository().join("tests/fixtures"), &mut files);
    files.sort();
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut random = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as f64 / (1u64 << 53) as f64
    };
    let mut checked = 0;
    for file in files {
        let pdf = std::fs::read(&file).expect("read a fixture");
        let Ok(sizes) = pdf_core::meta::page_sizes(&pdf) else {
            continue;
        };
        for _ in 0..3 {
            let area = RedactArea {
                page_index: ((random() * sizes.len() as f64) as u32).min(20),
                left: random() * 60.0,
                top: random() * 60.0,
                width: 3.0 + random() * 30.0,
                height: 0.5 + random() * 6.0,
            };
            match redact_pure(&pdf, &[area]) {
                Ok(_) => checked += 1,
                Err(error) => assert!(
                    !error.to_string().contains("audit_"),
                    "{}: {area:?}: {error}",
                    file.display()
                ),
            }
        }
    }
    assert!(checked > 300, "only {checked} were redacted");
}
