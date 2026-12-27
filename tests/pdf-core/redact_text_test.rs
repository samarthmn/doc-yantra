//! What a redacted page still says about its text: which letters are gone,
//! which stay, and what the black bars look like.

use std::fmt::Write as _;
use std::path::Path;

use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use pdf_core::redact_pure::redact_pure;
use pdf_core::redact_types::{BoxPts, RedactArea};
use pdf_core::testkit::layouts::{LayoutFont, LayoutPage, PageFrame, TextLayout};

#[path = "support/redacted_pages.rs"]
mod redacted_pages;
use redacted_pages::*;

// ---------------------------------------------------------------------------
// Equally wide words leave the same page
// ---------------------------------------------------------------------------

/// Words of the same width: other orders of the same letters, narrow and high
/// letters at the ends, and fewer letters.
const TWINS: [(&str, &str); 5] = [
    ("Priya Sharma", "Sharma Priya"),
    ("4471 0923", "3290 1744"),
    ("'Qjg-lW'", "'Wl-gjQ'"),
    ("Xaneb", "Xffneb"),
    ("Ann, Barma", "ann, Barma."),
];

fn same_box(first: &LayoutPage<'_>, second: &LayoutPage<'_>) -> bool {
    let (first, second) = (first.word_box(0.0, 1.0), second.word_box(0.0, 1.0));
    first.overlap_area(&second) > 0.999 * first.area().max(second.area())
}

/// Redacts the word of both pages in the same place and compares the files.
fn compare_twins(first: LayoutPage<'_>, second: LayoutPage<'_>, problems: &mut Vec<String>) {
    let font = format!("{:?}", first.font);
    let font = font.split('(').next().unwrap_or_default().to_string();
    let name = format!(
        "{:?} {:?} {:?} {font}",
        first.word, first.layout, first.frame
    );
    // Along the letters, as page text gives it, and as drawn by hand.
    for (low, high, inset) in [(0.1, 0.45, 1.1), (-0.35, 1.05, -2.0), (0.3, 1.6, 0.4)] {
        // Such a box cuts through a column, where it meets the wide letters only.
        if first.layout == TextLayout::Vertical && low > 0.2 {
            continue;
        }
        let mut bounds: BoxPts = first.word_box(low, high);
        match first.layout {
            TextLayout::Turned90 | TextLayout::Vertical => {
                bounds.bottom += inset;
                bounds.top -= inset;
            }
            _ => {
                bounds.left += inset;
                bounds.right -= inset;
            }
        }
        let area = first.area(bounds);
        let results =
            [first, second].map(|page| redact_pure(&page.pdf(), std::slice::from_ref(&area)));
        match results {
            [Ok(first), Ok(second)] => {
                if first.pdf != second.pdf {
                    problems.push(format!("{name} {low}: the files differ"));
                }
                if first.warnings != second.warnings {
                    problems.push(format!("{name} {low}: the warnings differ"));
                }
            }
            [Err(first), Err(second)] if first.to_string() == second.to_string() => {
                if name.contains("LettersAsClip") {
                    continue;
                }
                problems.push(format!("{name} {low}: refused: {first}"));
            }
            [first, second] => problems.push(format!(
                "{name} {low}: {:?} and {:?}",
                first.map(|_| ()),
                second.map(|_| ())
            )),
        }
    }
}

fn twin_problems(font: LayoutFont<'_>, frames: &[PageFrame]) -> Vec<String> {
    let mut problems = Vec::new();
    let mut compared = 0;
    for layout in TextLayout::ALL {
        let vertical = layout == TextLayout::Vertical;
        if vertical && !matches!(font, LayoutFont::CidTrueType(_)) {
            continue;
        }
        for frame in frames {
            for (first, second) in TWINS {
                let [first, second] = [first, second].map(|word| LayoutPage {
                    frame: *frame,
                    font,
                    ..LayoutPage::new(layout, word)
                });
                if same_box(&first, &second) {
                    compared += 1;
                    compare_twins(first, second, &mut problems);
                }
            }
        }
    }
    assert!(compared >= 60 * frames.len(), "only {compared} pairs");
    problems
}

#[track_caller]
fn assert_no_problems(problems: Vec<String>) {
    assert!(
        problems.is_empty(),
        "{} problems:\n{}",
        problems.len(),
        problems[..problems.len().min(40)].join("\n")
    );
}

#[test]
fn equally_wide_words_leave_the_same_file() {
    assert_no_problems(twin_problems(LayoutFont::Helvetica, &PageFrame::ALL));
}

fn liberation_sans() -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../packages/doc-yantra-fonts/fonts/LiberationSans-Regular.ttf");
    std::fs::read(path).expect("read the test font")
}

#[test]
fn equally_wide_words_leave_the_same_file_in_other_fonts() {
    let program = liberation_sans();
    let mut problems = Vec::new();
    for font in [
        LayoutFont::SimpleTrueType(&program),
        LayoutFont::CidTrueType(&program),
        LayoutFont::Type3,
    ] {
        problems.extend(twin_problems(font, &[PageFrame::Plain]));
    }
    assert_no_problems(problems);
}

/// How the word was written shows nowhere: the page is the one that a single
/// string leaves.
#[test]
fn the_way_a_word_was_written_does_not_show() {
    let content = |layout| {
        let page = LayoutPage::new(layout, "Priya Sharma");
        let area = page.area(page.word_box(-0.1, 0.8));
        let output = redact_pure(&page.pdf(), &[area]).expect("redact the layout");
        let document = Document::load_mem(&output.pdf).expect("load");
        let page = document.get_pages()[&1];
        String::from_utf8_lossy(&document.get_page_content(page).expect("content")).into_owned()
    };
    let expected = content(TextLayout::OneString);
    for layout in [
        TextLayout::MovePerLetter,
        TextLayout::MatrixPerLetter,
        TextLayout::NextLinePerLetter,
        TextLayout::QuotePerLetter,
        TextLayout::DoubleQuotePerLetter,
        TextLayout::BlockPerLetter,
        TextLayout::GroupPerLetter,
        TextLayout::ShiftInsideWord,
        TextLayout::Rise,
        TextLayout::RenderingMode,
        TextLayout::Size,
        TextLayout::Colour,
        TextLayout::MarkedPerLetter,
        TextLayout::ActualText,
        TextLayout::Layer,
        TextLayout::ClipPerLetter,
        TextLayout::Form,
        TextLayout::ClippedForm,
        TextLayout::InheritingForm,
    ] {
        assert_eq!(content(layout), expected, "{layout:?}");
    }
}

#[test]
fn equally_wide_phrases_get_the_same_strip() {
    let program = liberation_sans();
    let mut problems = Vec::new();
    for font in [
        LayoutFont::Helvetica,
        LayoutFont::SimpleTrueType(&program),
        LayoutFont::CidTrueType(&program),
    ] {
        for layout in [
            TextLayout::OneString,
            TextLayout::MatrixPerLetter,
            TextLayout::Mirrored,
            TextLayout::Turned90,
            TextLayout::Turned30,
        ] {
            for (first, second) in [
                ("Barma", "Sarma"),
                ("Priya Sharma", "Sharma Priya"),
                ("jag WAl", "lWA gaj"),
                ("4471 0923", "3290 1744"),
            ] {
                let [first, second] = [first, second].map(|word| {
                    let page = LayoutPage {
                        font,
                        ..LayoutPage::new(layout, word)
                    };
                    strips(&page.pdf(), word)
                });
                if first != second {
                    problems.push(format!("{layout:?}: {first:?} and {second:?}"));
                }
            }
        }
    }
    assert_no_problems(problems);
}

#[test]
fn a_strip_removes_the_phrase_and_nothing_else() {
    let program = liberation_sans();
    let mut problems = Vec::new();
    for font in [
        LayoutFont::Helvetica,
        LayoutFont::SimpleTrueType(&program),
        LayoutFont::CidTrueType(&program),
    ] {
        for layout in TextLayout::ALL {
            let vertical = layout == TextLayout::Vertical;
            // Some letters of these are invisible or may not go alone.
            if matches!(
                layout,
                TextLayout::LettersAsClip | TextLayout::RenderingMode
            ) || vertical && !matches!(font, LayoutFont::CidTrueType(_))
            {
                continue;
            }
            for word in ["Priya Sharma", "'I'll", "\"Jill\"", "1", "l", "-", "'"] {
                let page = LayoutPage {
                    font,
                    ..LayoutPage::new(layout, word)
                };
                let pdf = page.pdf();
                let output = redact(&pdf, &strips(&pdf, word)).pdf;
                let other = if vertical {
                    ""
                } else {
                    "The other line stays."
                };
                let left = letters(&output);
                let exact = left == format!("Buyer:  pays 40.{other}");
                let phrase_is_gone = match layout {
                    // An upright strip meets the letters next to the phrase.
                    TextLayout::Turned30 => ["Buyer:pays", "Buyer:ays", "Buyerays"]
                        .iter()
                        .any(|line| left == format!("{line} 40.{other}")),
                    // The full stop is beyond the edge of the page.
                    TextLayout::Turned90 => left == format!("Buyer:  pays 40{other}"),
                    _ => false,
                };
                if !exact && !phrase_is_gone {
                    problems.push(format!("{layout:?} {word:?}: {left:?}"));
                }
            }
        }
    }
    assert_no_problems(problems);
}

// ---------------------------------------------------------------------------
// Bars
// ---------------------------------------------------------------------------

#[test]
fn a_bar_runs_between_the_kept_neighbours() {
    // Helvetica at 10 points: "To " is 11.1 + 2.78 wide, "Ann Lee" 32.8.
    let pdf = page("BT /F1 10 Tf 100 700 Td (To Ann Lee now) Tj ET");
    let start = 100.0 + 14.45;
    let end = start + 6.67 + 5.56 + 5.56 + 2.78 + 5.56 + 5.56 + 5.56;
    let output = redact(&pdf, &strips(&pdf, "Ann Lee"));
    assert_near(single_bar(&output.pdf), [start, 698.0, end, 707.5]);
    assert_eq!(letters(&output.pdf), "To  now");
    assert_eq!(codes(&output), Vec::<&str>::new());
}

#[test]
fn the_end_of_a_line_is_rounded() {
    for name in ["Ann Lee", "Ann Leew", "Ann Lee ", "Ann Lee  "] {
        // The bar ends on the next half font size; a blank that nothing
        // follows does not say where the name ended.
        let pdf = page(&format!("BT /F1 10 Tf 100 700 Td (To {name}) Tj ET"));
        let output = redact(&pdf, &strips(&pdf, name.trim()));
        let end = if name.contains('w') { 160.0 } else { 155.0 };
        assert_near(single_bar(&output.pdf), [114.45, 698.0, end, 707.5]);
        assert_eq!(letters(&output.pdf), "To ", "{name:?}");
    }
}

#[test]
fn a_separate_column_does_not_say_where_a_name_ended() {
    let pdf = page("BT /F1 10 Tf 100 700 Td (To Ann Lee ) Tj 80 0 Td (Paid) Tj ET");
    let output = redact(&pdf, &strips(&pdf, "Ann Lee"));
    assert_near(single_bar(&output.pdf), [114.45, 698.0, 155.0, 707.5]);
    assert_eq!(letters(&output.pdf), "To Paid");
}

#[test]
fn a_wide_gap_splits_a_bar() {
    let pdf = page("BT /F1 10 Tf 100 700 Td (Ann) Tj 60 0 Td (Lee) Tj ET");
    let output = redact(&pdf, &[area(90.0, 690.0, 200.0, 715.0)]);
    // The box covers both, so it is drawn and the bars are not.
    assert_near(single_bar(&output.pdf), [90.0, 690.0, 200.0, 715.0]);
    let both = [
        area(101.0, 701.0, 115.0, 704.0),
        area(161.0, 701.0, 174.0, 704.0),
    ];
    assert_eq!(bars(&redact(&pdf, &both).pdf).len(), 2);
}

#[test]
fn boxes_that_are_not_along_one_line_are_drawn_as_given() {
    let pdf = page("BT /F1 10 Tf 20 TL 100 700 Td (One line here) Tj T* (and one more) Tj ET");
    // Over two lines, far beyond the text, far above it, and over nothing.
    for given in [
        [95.0, 676.0, 170.0, 712.0],
        [95.0, 698.0, 260.0, 708.0],
        [95.0, 698.0, 170.0, 730.0],
        [300.0, 300.0, 340.0, 340.0],
    ] {
        let [left, bottom, right, top] = given;
        let output = redact(&pdf, &[area(left, bottom, right, top)]);
        let drawn = bars(&output.pdf);
        assert!(
            drawn.iter().any(|bar| {
                let near = |a: (f64, f64), b: (f64, f64)| {
                    (a.0 - b.0).abs() < 0.02 && (a.1 - b.1).abs() < 0.02
                };
                near(bar[0], (left, bottom)) && near(bar[2], (right, top))
            }),
            "{given:?}: {drawn:?}"
        );
    }
    // Closely around one line: only the bar is drawn.
    let output = redact(&pdf, &[area(98.0, 696.0, 166.0, 709.0)]);
    let [left, bottom, _, top] = single_bar(&output.pdf);
    assert_near([left, bottom, 0.0, top], [100.0, 698.0, 0.0, 707.5]);
}

#[test]
fn angled_text_gets_a_bar_along_its_line() {
    for layout in [TextLayout::Turned30, TextLayout::Turned90] {
        let page = LayoutPage::new(layout, "Priya Sharma");
        let pdf = page.pdf();
        let output = redact(&pdf, &strips(&pdf, "Priya Sharma"));
        let angle: f64 = if layout == TextLayout::Turned30 {
            30.0
        } else {
            90.0
        };
        let (sin, cos) = angle.to_radians().sin_cos();
        let along: Vec<Vec<(f64, f64)>> = bars(&output.pdf)
            .into_iter()
            .map(|bar| {
                bar.into_iter()
                    .map(|(x, y)| (x - 72.0, y - 640.0))
                    .map(|(x, y)| (x * cos + y * sin, y * cos - x * sin))
                    .collect()
            })
            .collect();
        let bar = along
            .iter()
            .find(|bar| {
                let reach = |value: fn(&(f64, f64)) -> f64| {
                    let values = || bar.iter().map(value);
                    (
                        values().fold(f64::INFINITY, f64::min),
                        values().fold(f64::NEG_INFINITY, f64::max),
                    )
                };
                let (low, high) = reach(|point| point.1);
                (low + 2.4).abs() < 0.1 && (high - 9.0).abs() < 0.1
            })
            .unwrap_or_else(|| panic!("{layout:?}: no bar along the line in {along:?}"));
        let start = bar
            .iter()
            .map(|point| point.0)
            .fold(f64::INFINITY, f64::min);
        // The end of "Buyer: ", or of "Buyer" for the upright strip over text at
        // an angle, which meets the letters next to the phrase too.
        let near = |end: f64| (start - end).abs() < 0.1;
        assert!(
            near(38.02) || near(31.34) || near(34.68),
            "{layout:?}: {start}"
        );
    }
}

/// One area for each word, on a line with something besides the text.
#[test]
fn areas_of_single_words_do_not_show_beside_the_bar() {
    let name = |first: &str, second: &str| {
        (
            format!("{first} {second}"),
            [first, second].map(str::to_string),
        )
    };
    // Equally wide.
    let names = [name("Priya", "Sharma"), name("Sharma", "Priya")];
    let marks = [
        "",
        "0 0 1 rg 0 -1.6 200 0.6 re f 0 g",
        "0.8 0.9 1 rg -4 -3 220 14 re f 0 g",
        "0.8 0.9 1 rg 38 -3 76 14 re f 0 g",
    ];
    for turn in [
        "1 0 0 1",
        "0.978 -0.208 0.208 0.978",
        "0.866 0.5 -0.5 0.866",
        "0 1 -1 0",
    ] {
        for mark in marks {
            let [first, second] = names.clone().map(|(name, words)| {
                let pdf = page(&format!(
                    "q {turn} 200 400 cm {mark} BT /F1 12 Tf (Buyer: {name} pays) Tj ET Q"
                ));
                let areas: Vec<RedactArea> =
                    words.iter().flat_map(|word| strips(&pdf, word)).collect();
                redact(&pdf, &areas).pdf
            });
            assert!(
                first == second,
                "{turn} {mark}: {:?} {:?}",
                bars(&first),
                bars(&second)
            );
            assert_eq!(bars(&first).len(), 1, "{turn} {mark}");
        }
    }
}

#[test]
fn vertical_text_gets_one_column() {
    let program = liberation_sans();
    let page = LayoutPage {
        font: LayoutFont::CidTrueType(&program),
        ..LayoutPage::new(TextLayout::Vertical, "Priya Sharma")
    };
    let pdf = page.pdf();
    let output = redact(&pdf, &strips(&pdf, "Priya Sharma"));
    let start = 640.0 - 7.0 * 12.0;
    assert_near(single_bar(&output.pdf), [66.0, start - 144.0, 78.0, start]);
}

#[test]
fn removed_boxes_over_text_of_two_sizes_have_one_height() {
    let pdf =
        page("BT /F1 10 Tf 100 700 Td (To A) Tj /F1 7 Tf (NN) Tj /F1 10 Tf ( L) Tj ( now) Tj ET");
    let output = redact(&pdf, &[area(116.0, 701.0, 139.0, 704.0)]);
    let [_, bottom, _, top] = single_bar(&output.pdf);
    assert_near([0.0, bottom, 0.0, top], [0.0, 698.0, 0.0, 707.5]);
}

/// Widths in Helvetica, in font sizes.
fn helvetica_width(letter: char) -> f64 {
    match letter {
        'i' | 'l' => 0.222,
        't' | ' ' => 0.278,
        'r' => 0.333,
        's' | 'k' | 'v' | 'y' => 0.5,
        'w' => 0.722,
        'm' => 0.833,
        _ => 0.556,
    }
}

/// How wide "keep " is at 20 points, and both "listen" and "silent".
const KEEP: f64 = 20.0 * 2.446;
const WORD: f64 = 20.0 * 2.334;

/// `text` letter by letter, `size` points large. `place` gives the angle in
/// degrees, x and y for the distance along the line at which a letter starts and
/// for its width.
fn letter_by_letter(
    text: &str,
    size: f64,
    place: impl Fn(usize, f64, f64) -> (f64, f64, f64),
) -> Vec<u8> {
    let mut content = format!("BT /F1 {size} Tf\n");
    let mut along = 0.0;
    for (index, letter) in text.chars().enumerate() {
        let width = helvetica_width(letter) * size;
        let (angle, x, y) = place(index, along, width);
        let (sin, cos) = angle.to_radians().sin_cos();
        content += &format!(
            "{cos:.5} {sin:.5} {:.5} {cos:.5} {x:.3} {y:.3} Tm ({letter}) Tj\n",
            -sin
        );
        along += width;
    }
    page(&(content + "ET"))
}

/// Text on a circle around (300, 400), as in a seal.
fn on_circle(text: &str, radius: f64) -> Vec<u8> {
    letter_by_letter(text, 20.0, |_, along, width| {
        let at = 130f64.to_radians() - along / radius;
        let angle = (at - width / radius / 2.0).to_degrees() - 90.0;
        (angle, 300.0 + radius * at.cos(), 400.0 + radius * at.sin())
    })
}

#[test]
fn text_on_a_curve_does_not_show_its_letters() {
    for radius in [120.0, 400.0, 2500.0] {
        let place = |along: f64| {
            let at = 130f64.to_radians() - along / radius;
            (300.0 + radius * at.cos(), 400.0 + radius * at.sin())
        };
        let start = KEEP;
        let (from, to) = (place(start), place(start + WORD));
        if from.1.max(to.1) + 16.0 > HEIGHT || from.0 < 0.0 {
            continue;
        }
        let areas = [area(
            from.0 + 2.0,
            from.1.min(to.1) + 4.0,
            to.0 - 2.0,
            from.1.max(to.1) + 12.0,
        )];
        let [first, second] = ["keep listen more", "keep silent more"]
            .map(|text| redact(&on_circle(text, radius), &areas));
        assert!(!letters(&first.pdf).contains("ste"), "{radius}");
        assert_eq!(codes(&first), codes(&second), "{radius}");
        assert!(first.pdf == second.pdf, "{radius}: the files differ");
        // Only the box that was asked for.
        assert_eq!(bars(&first.pdf).len(), 1, "{radius}");
    }
}

#[test]
fn a_line_whose_letters_are_turned_a_little_gets_one_bar() {
    let turned = |text: &str| {
        letter_by_letter(text, 20.0, |index, along, _| {
            ([0.0, 0.2, -0.2, 0.1][index % 4], 100.0 + along, 500.0)
        })
    };
    let start = 100.0 + KEEP;
    let areas = [area(start + 1.0, 502.0, start + WORD - 1.0, 509.0)];
    let [first, second] =
        ["keep listen more", "keep silent more"].map(|text| redact(&turned(text), &areas));
    assert_eq!(letters(&first.pdf), "keep  more");
    assert_eq!(codes(&first), Vec::<&str>::new());
    assert!(first.pdf == second.pdf, "the files differ");
    let [left, _, right, _] = single_bar(&first.pdf);
    assert!((left - start).abs() < 0.1 && (right - start - WORD).abs() < 0.1);
}

#[test]
fn letters_on_a_wave_do_not_get_a_bar_each() {
    let wave = |text: &str| {
        letter_by_letter(text, 20.0, |index, along, _| {
            (0.0, 100.0 + along, 500.0 + 11.0 * (index % 2) as f64)
        })
    };
    let start = 100.0 + KEEP;
    let areas = [area(start + 1.0, 506.0, start + WORD - 1.0, 517.0)];
    let [first, second] =
        ["keep listen more", "keep silent more"].map(|text| redact(&wave(text), &areas));
    assert_eq!(letters(&first.pdf).replace(' ', ""), "keepmore");
    assert!(first.pdf == second.pdf, "the files differ");
    assert_eq!(bars(&first.pdf).len(), 1);
}

#[test]
fn a_large_letter_behind_the_text_gets_no_bar_over_it() {
    // A line of text across a mark as wide as the page.
    let lines: String = (0..30)
        .map(|line| {
            format!(
                "BT /F1 11 Tf 72 {} Td (Line of the agreement between the parties named above) Tj ET\n",
                700 - 14 * line
            )
        })
        .collect();
    for (angle, x, y) in [(45.0f64, 150.0, 330.0), (0.0, 80.0, 500.0)] {
        let (sin, cos) = angle.to_radians().sin_cos();
        let mark = format!(
            "q 0.88 g {cos:.5} {sin:.5} {:.5} {cos:.5} {x} {y} cm BT /F1 90 Tf (NOTICE) Tj ET Q\n",
            -sin
        );
        let pdf = page(&(mark + &lines));
        // "parties" in the thirteenth line.
        let word = [area(246.1, 533.1, 277.0, 537.0)];
        let output = redact(&pdf, &word);
        let left = letters(&output.pdf);
        assert_eq!(left.matches("the parties named").count(), 29, "{angle}");
        assert!(!left.contains("NOTICE"), "{angle}: {left}");
        assert!(!codes(&output).contains(&"covered_text_kept"), "{angle}");
        let [_, bottom, _, top] = single_bar(&output.pdf);
        assert!(top - bottom < 12.0, "{angle}: {bottom} to {top}");
    }
}

/// The first letter of a paragraph can be as high as two or three lines.
#[test]
fn a_large_first_letter_does_not_join_the_lines_beside_it() {
    for (size, lines) in [(28.0, 2), (42.0, 3)] {
        let text = |name: &str| {
            let left = 72.0 + size * 0.667;
            let mut content = format!(
                "BT /F1 {size} Tf 72 {} Td (A) Tj ET\nBT /F1 11 Tf 13 TL {left:.2} 600 Td\n",
                613 - 13 * lines
            );
            for line in ["greement with ", name, "of Pune and others", "and more"] {
                content += &format!("({line}) Tj T*\n");
            }
            page(&(content + "ET"))
        };
        let areas = |pdf: &[u8]| strips(pdf, "mill");
        let [first, second] = ["ill mill is", "is mill ill"].map(|name| {
            let pdf = text(name);
            // The whole second line.
            redact(
                &pdf,
                &[area(
                    72.0 + size * 0.667 + 1.0,
                    588.0,
                    72.0 + size * 0.667 + 37.0,
                    592.0,
                )],
            )
        });
        assert!(first.pdf == second.pdf, "{size}: the files differ");
        assert_eq!(bars(&first.pdf).len(), 1, "{size}");
        let one_word = text("ill mill is");
        let output = redact(&one_word, &areas(&one_word));
        assert_eq!(bars(&output.pdf).len(), 1, "{size}");
        assert_eq!(letters(&output.pdf), letters(&one_word).replace("mill", ""));
    }
}

/// Text beside two lines can stand halfway between them and be near to both.
#[test]
fn text_in_another_column_does_not_join_two_lines() {
    // The areas reach the left, middle and right of the name, and other places.
    let spots = [
        [138.5, 144.0],
        [146.0, 150.0],
        [152.0, 156.0],
        [101.0, 104.0],
    ];
    for (size, gap) in [(13.0, 30.0), (15.0, 9.0), (15.0, 80.0), (20.0, 14.0)] {
        for step in [11.5, 13.0] {
            let text = |name: &str| {
                page(&format!(
                    "BT /F1 11 Tf 100 700 Td (To pay {name} for all) Tj 0 {} Td \
                     (to William in full, all) Tj 0 {} Td (William, illium, till) Tj ET\n\
                     BT /F1 {size} Tf {} {} Td (Large) Tj ET",
                    -step,
                    2.0 * step,
                    215.0 + gap,
                    700.0 - step / 2.0,
                ))
            };
            let mut areas: Vec<RedactArea> = spots
                .iter()
                .map(|[left, right]| area(*left, 701.5, *right, 703.5))
                .collect();
            areas.push(area(137.0, 701.5, 162.0, 703.5));
            for areas in [&areas[4..], &areas[..]] {
                let [first, second] = ["Willi", "illiW"].map(|name| redact(&text(name), areas));
                assert!(first.pdf == second.pdf, "{size} {gap} {step}: they differ");
                let count = if areas.len() == 1 { 1 } else { 2 };
                assert_eq!(bars(&first.pdf).len(), count, "{size} {gap} {step}");
                assert!(letters(&first.pdf).ends_with("illium, tillLarge"));
            }
        }
    }
}

/// The upright box around a turned letter is much larger than the letter.
#[test]
fn turned_letters_go_only_when_the_area_reaches_them() {
    let pdf = page(
        "q .70711 .70711 -.70711 .70711 100 500 cm BT /F1 90 Tf (N) Tj ET Q \
         BT /F1 11 Tf 40 497 Td (Priya) Tj 101 95 Td (Omar) Tj ET",
    );
    // Both words are in the upright box around the large letter and beside it.
    for (left, bottom, gone) in [(41.0, 498.1, "Priya"), (142.0, 593.1, "Omar")] {
        let output = redact(&pdf, &[area(left, bottom, left + 26.0, bottom + 4.0)]);
        assert_eq!(letters(&output.pdf), "NPriyaOmar".replace(gone, ""));
        assert_eq!(codes(&output), Vec::<&str>::new());
    }
}

// ---------------------------------------------------------------------------
// Hidden and partly hidden letters
// ---------------------------------------------------------------------------

#[test]
fn letters_cut_off_by_a_clip_go_with_the_text_they_continue() {
    let cell = "q 60 690 60 20 re W n BT /F1 12 Tf 62 696 Td (4471 0923 5518) Tj ET Q \
                BT /F1 12 Tf 62 660 Td (The next row) Tj ET";
    let pdf = page(cell);
    for areas in [
        vec![area(58.0, 689.0, 198.0, 711.0)],
        vec![area(58.0, 689.0, 119.0, 711.0)],
        strips(&pdf, "4471 0923"),
    ] {
        let output = redact(&pdf, &areas);
        assert_eq!(letters(&output.pdf), "The next row");
        assert!(codes(&output).contains(&"hidden_text_removed"));
        assert_eq!(bars(&output.pdf).len(), 1, "hidden letters get no bar");
    }
}

#[test]
fn hidden_text_does_not_stay_on_a_redacted_page() {
    let hidden = [
        // Under the area, but shown only elsewhere.
        "q 300 100 50 50 re W n BT /F1 12 Tf 100 700 Td (Priya Sharma) Tj ET Q",
        // Beyond the edge of the page.
        "BT /F1 12 Tf 700 700 Td (Priya Sharma) Tj ET",
        // Far from the area, outside its clip.
        "q 300 100 50 50 re W n BT /F1 12 Tf 100 400 Td (Priya Sharma) Tj ET Q",
    ];
    for hidden in hidden {
        let pdf = page(&format!(
            "BT /F1 12 Tf 100 700 Td (Buyer 1) Tj 0 -300 Td (stays) Tj ET {hidden}"
        ));
        let output = redact(&pdf, &[area(95.0, 695.0, 160.0, 712.0)]);
        assert_eq!(letters(&output.pdf), "stays", "{hidden}");
        assert!(codes(&output).contains(&"hidden_text_removed"), "{hidden}");
    }
}

#[test]
fn hidden_text_in_a_form_goes_when_the_form_is_written_again() {
    let form = |document: &mut Document, page: &mut Dictionary| {
        let content = "BT /F1 12 Tf 10 10 Td (4471 0923 5518) Tj 0 40 Td (Priya) Tj ET";
        let form = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 60.into(), 30.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => helvetica() } },
            },
            content.as_bytes().to_vec(),
        ));
        page.set(
            "Resources",
            dictionary! { "XObject" => dictionary! { "X1" => form } },
        );
    };
    let pdf = page_with("q 1 0 0 1 100 600 cm /X1 Do Q", form);
    let output = redact(&pdf, &[area(100.0, 605.0, 165.0, 625.0)]);
    assert_eq!(letters(&output.pdf), "");
    assert!(codes(&output).contains(&"hidden_text_removed"));
    // Clear of the area, the form stays as it is.
    let output = redact(&pdf, &[area(300.0, 100.0, 365.0, 125.0)]);
    assert_eq!(letters(&output.pdf), "4471 0923 5518Priya");
}

#[test]
fn a_mostly_hidden_neighbour_goes_with_the_removed_text() {
    // The clip ends 1 point into the last digit, which is 6.67 wide.
    let line = |after: &str| {
        page(&format!(
            "q 90 690 {} 20 re W n BT /F1 12 Tf 100 696 Td (7401 66) Tj ET Q {after}",
            10.0 + 5.0 * 6.672 + 3.336 + 1.0,
        ))
    };
    let pdf = line("");
    let output = redact(&pdf, &strips(&pdf, "7401 6"));
    assert_eq!(letters(&output.pdf), "");
    // The same on the other side, from another text object.
    let pdf = page(
        "q 104 690 200 20 re W n BT /F1 12 Tf 100 696 Td (7) Tj ET \
         BT /F1 12 Tf 106.672 696 Td (401 66) Tj ET Q",
    );
    let output = redact(&pdf, &[area(108.0, 697.0, 145.0, 701.0)]);
    assert_eq!(letters(&output.pdf), "");
    // Without a redaction beside it such a letter stays.
    let output = redact(&pdf, &[area(300.0, 100.0, 365.0, 125.0)]);
    assert_eq!(letters(&output.pdf), "7401 66");
}

#[test]
fn a_box_reaches_letters_of_a_font_with_a_wrong_height() {
    for (ascent, descent) in [(1, 0), (900, -200), (0, 0), (300, 100)] {
        let pdf = page_with(
            "BT /F1 12 Tf 100 700 Td (Priya) Tj 0 -100 Td (stays) Tj ET",
            |_, page| {
                let font = dictionary! {
                    "Type" => "Font",
                    "Subtype" => "TrueType",
                    "BaseFont" => "Made",
                    "Encoding" => "WinAnsiEncoding",
                    "FirstChar" => 32,
                    "LastChar" => 126,
                    "Widths" => vec![Object::from(500); 95],
                    "FontDescriptor" => dictionary! {
                        "Type" => "FontDescriptor",
                        "FontName" => "Made",
                        "Flags" => 32,
                        "Ascent" => ascent,
                        "Descent" => descent,
                        "FontBBox" => vec![0.into(), (-250).into(), 1000.into(), 950.into()],
                    },
                };
                page.set(
                    "Resources",
                    dictionary! { "Font" => dictionary! { "F1" => font } },
                );
            },
        );
        for bottom in [701.0, 706.0] {
            let output = redact(&pdf, &[area(95.0, bottom, 135.0, 712.0)]);
            assert_eq!(letters(&output.pdf), "stays", "{ascent} {descent} {bottom}");
        }
    }
}

#[test]
fn invisible_text_goes_with_a_removed_picture() {
    let scan = |document: &mut Document, page: &mut Dictionary| {
        let image = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 2,
                "Height" => 1,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![200, 90],
        ));
        page.set(
            "Resources",
            dictionary! {
                "Font" => dictionary! { "F1" => helvetica() },
                "XObject" => dictionary! { "Im1" => image },
            },
        );
    };
    let pdf = page_with(
        "q 300 0 0 300 100 400 cm /Im1 Do Q \
         BT 3 Tr /F1 12 Tf 110 600 Td (Seen in the scan) Tj 0 -400 Td (Below the scan) Tj ET",
        scan,
    );
    let output = redact(&pdf, &[area(110.0, 660.0, 180.0, 680.0)]);
    assert_eq!(letters(&output.pdf), "Below the scan");
    assert!(codes(&output).contains(&"hidden_text_removed"));
    let output = redact(&pdf, &[area(110.0, 100.0, 180.0, 120.0)]);
    assert_eq!(letters(&output.pdf), "Seen in the scanBelow the scan");
}

#[test]
fn kept_letters_under_black_are_reported() {
    // The second line stands little more than half a font size below: the
    // area misses it and the bar does not.
    let close = page("BT /F1 12 Tf 100 700 Td (Priya) Tj 0 -7 Td (stays) Tj ET");
    let output = redact(&close, &[area(100.0, 707.5, 130.0, 709.0)]);
    assert_eq!(letters(&output.pdf), "stays");
    assert!(codes(&output).contains(&"covered_text_kept"));
    let apart = page("BT /F1 12 Tf 100 700 Td (Priya) Tj 0 -12 Td (stays) Tj ET");
    let output = redact(&apart, &strips(&apart, "Priya"));
    assert_eq!(letters(&output.pdf), "stays");
    assert_eq!(codes(&output), Vec::<&str>::new());
}

#[test]
fn text_drawn_from_right_to_left_is_removed_like_other_text() {
    // Helvetica digits are 6.672 wide at 12 points.
    let line = |order: &mut dyn Iterator<Item = usize>| {
        let letters: String = order
            .map(|index| {
                let x = 100.0 + 6.672 * index as f64;
                format!("1 0 0 1 {x} 700 Tm ({}) Tj\n", 9 - index)
            })
            .collect();
        page(&format!("BT /F1 12 Tf {letters} ET"))
    };
    let wanted = [area(122.0, 701.0, 138.0, 705.0)];
    let forwards = redact(&line(&mut (0..10)), &wanted);
    let backwards = redact(&line(&mut (0..10).rev()), &wanted);
    assert_eq!(letters(&forwards.pdf), "9873210");
    assert_eq!(letters(&backwards.pdf), "0123789");
    assert_eq!(bars(&forwards.pdf), bars(&backwards.pdf));
    assert_near(single_bar(&backwards.pdf), [120.02, 697.6, 140.03, 709.0]);
}

#[test]
fn a_page_can_be_redacted_again() {
    let pdf = page("BT /F1 12 Tf 100 700 Td (Pay Priya Sharma today) Tj ET");
    let once = redact(&pdf, &strips(&pdf, "Priya")).pdf;
    let first = single_bar(&once);
    // Beside the first bar, and over a part of it.
    let beside = redact(&once, &strips(&once, "Sharma")).pdf;
    let over = redact(
        &once,
        &[area(first[2] - 5.0, 701.0, first[2] + 40.0, 705.0)],
    )
    .pdf;
    for twice in [beside, over] {
        assert_eq!(letters(&twice).replace(' ', ""), "Paytoday");
        let black = operations(&twice)
            .iter()
            .filter(|operation| operation.operator == "re")
            .any(|operation| {
                let at = |index: usize| {
                    f64::from(operation.operands[index].as_float().expect("a number"))
                };
                at(0) <= first[0] + 0.01
                    && at(1) <= first[1] + 0.01
                    && at(0) + at(2) >= first[2] - 0.01
                    && at(1) + at(3) >= first[3] - 0.01
            });
        assert!(black, "the first bar is gone");
    }
}

// ---------------------------------------------------------------------------
// Forms
// ---------------------------------------------------------------------------

/// A page with a line of text and a form of 200 by 30 points at 100, `bottom`.
fn page_with_form(form: &str, bottom: i64, extra: Dictionary) -> Vec<u8> {
    let content =
        format!("BT /F1 12 Tf 100 700 Td (Buyer Priya) Tj ET q 1 0 0 1 100 {bottom} cm /X1 Do Q");
    page_with(&content, |document, page| {
        let mut resources = dictionary! { "Font" => dictionary! { "F1" => helvetica() } };
        resources.extend(&extra);
        let form = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 200.into(), 30.into()],
                "Resources" => resources,
            },
            form.as_bytes().to_vec(),
        ));
        page.set(
            "Resources",
            dictionary! {
                "Font" => dictionary! { "F1" => helvetica() },
                "XObject" => dictionary! { "X1" => form },
            },
        );
    })
}

fn draws_form(pdf: &[u8]) -> bool {
    operations(pdf)
        .iter()
        .any(|operation| operation.operator == "Do")
}

#[test]
fn a_form_that_cannot_be_read_goes_only_if_it_is_in_an_area() {
    let mask = dictionary! {
        "ExtGState" => dictionary! {
            "G1" => dictionary! {
                "SMask" => dictionary! { "S" => "Luminosity" },
            },
        },
    };
    let form = "/G1 gs BT /F1 12 Tf 10 10 Td (Priya in a mask) Tj ET";
    let far = page_with_form(form, 100, mask.clone());
    let output = redact(&far, &[area(136.0, 701.0, 160.0, 705.0)]);
    assert!(draws_form(&output.pdf));
    let near = page_with_form(form, 690, mask);
    let output = redact(&near, &[area(135.0, 701.0, 160.0, 705.0)]);
    assert!(!draws_form(&output.pdf));
    let document = Document::load_mem(&output.pdf).expect("load");
    let holds_text = document.objects.values().any(|object| {
        object.as_stream().is_ok_and(|stream| {
            let content = stream
                .decompressed_content()
                .unwrap_or_else(|_| stream.content.clone());
            String::from_utf8_lossy(&content).contains("mask")
        })
    });
    assert!(!holds_text, "the form is still in the file");
}

#[test]
fn the_rest_of_a_form_stays() {
    let form = "BT /F1 12 Tf 10 10 Td (Of Priya Sharma) Tj ET 150 5 20 20 re f";
    let pdf = page_with_form(form, 600, Dictionary::new());
    let output = redact(&pdf, &strips(&pdf, "Priya Sharma"));
    assert!(draws_form(&output.pdf));
    assert_eq!(letters(&output.pdf), "Buyer PriyaOf ");
    // Its other copy on the page still says what was removed.
    let twice = page_with_form(form, 600, Dictionary::new());
    let mut document = Document::load_mem(&twice).expect("load");
    let page = document.get_pages()[&1];
    let mut content = document.get_page_content(page).expect("content");
    content.extend_from_slice(b" q 1 0 0 1 100 300 cm /X1 Do Q");
    document
        .change_page_content(page, content)
        .expect("draw the form again");
    let mut twice = Vec::new();
    document.save_to(&mut twice).expect("save");
    let error = redact_pure(&twice, &[area(125.0, 611.0, 180.0, 614.0)])
        .expect_err("the form stays in the file");
    assert_eq!(error.stable_code(), "unsupported_feature");
}

// ---------------------------------------------------------------------------
// Letters with separate marks
// ---------------------------------------------------------------------------

/// A font whose codes 1 to 6 are three letters, a blank and two marks. The
/// marks have no width of their own, as Chrome writes them.
fn font_with_marks(document: &mut Document, page: &mut Dictionary, texts: [&str; 6]) {
    let mut unicode =
        String::from("1 begincodespacerange <0000> <FFFF> endcodespacerange\n6 beginbfchar\n");
    for (index, text) in texts.iter().enumerate() {
        let units: String = text
            .encode_utf16()
            .map(|unit| format!("{unit:04X}"))
            .collect();
        unicode.push_str(&format!("<{:04X}> <{units}>\n", index + 1));
    }
    unicode.push_str("endbfchar\n");
    let unicode = document.add_object(Stream::new(Dictionary::new(), unicode.into_bytes()));
    let font = dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "Marked",
        "Encoding" => "Identity-H",
        "ToUnicode" => unicode,
        "DescendantFonts" => vec![dictionary! {
            "Type" => "Font",
            "Subtype" => "CIDFontType2",
            "BaseFont" => "Marked",
            "CIDSystemInfo" => dictionary! {
                "Registry" => Object::string_literal("Adobe"),
                "Ordering" => Object::string_literal("Identity"),
                "Supplement" => 0,
            },
            "DW" => 0,
            "W" => vec![1.into(), vec![600.into(), 700.into(), 500.into(), 300.into()].into()],
        }.into()],
    };
    page.set(
        "Resources",
        dictionary! { "Font" => dictionary! { "F1" => font } },
    );
}

#[test]
fn kept_words_keep_their_marks_beside_a_redaction() {
    for texts in [
        ["क", "म", "र", " ", "\u{947}", "\u{941}"],
        ["ก", "น", "ม", " ", "\u{E35}", "\u{E48}"],
        ["e", "n", "o", " ", "\u{301}", "\u{327}"],
    ] {
        let [a, b, c, blank, first, second] = texts;
        // Two words with marks at their ends around the word to remove, whose
        // own marks go with it.
        for content in [
            "BT /F1 12 Tf 100 700 Td <000100050006> Tj <0004> Tj <00020006000300050004> Tj \
             <0003000600050006> Tj ET",
            // The marks have places of their own.
            "BT /F1 12 Tf 100 700 Td [<0001> 40 <0005> -40 <0006> <0004>] TJ \
             1 0 0 1 110.8 700 Tm <0002> Tj 1 0 0 1 118.7 701 Tm <0006> Tj \
             1 0 0 1 119.2 700 Tm <0003> Tj 1 0 0 1 125.0 698 Tm <0005> Tj \
             1 0 0 1 125.2 700 Tm <0004> Tj 1 0 0 1 128.8 700 Tm <0003000600050006> Tj ET",
        ] {
            let pdf = page_with(content, |document, page| {
                font_with_marks(document, page, texts);
            });
            // The word to remove runs from 110.8 to 125.2.
            let output = redact(&pdf, &[area(112.0, 701.2, 124.0, 705.4)]);
            assert_eq!(
                letters(&output.pdf),
                format!("{a}{first}{second}{blank}{blank}{c}{second}{first}{second}"),
                "{b}: {content}"
            );
            assert_near(single_bar(&output.pdf), [110.8, 697.6, 125.2, 709.0]);
        }
    }
}

#[test]
fn letters_without_any_width_are_still_removed() {
    // Every letter has its own place and none has a width.
    let pdf = page_with(
        "BT /F1 12 Tf 100 700 Td <0001> Tj 1 0 0 1 130 700 Tm <0005> Tj \
         1 0 0 1 137 700 Tm <0006> Tj ET",
        |document, page| font_with_marks(document, page, ["a", "b", "c", " ", "d", "e"]),
    );
    let output = redact(&pdf, &[area(128.0, 699.0, 140.0, 708.0)]);
    assert_eq!(letters(&output.pdf), "a");
}

/// A font that says nothing about its outlines and gives some letters no width.
#[test]
fn a_letter_without_width_does_not_stay_with_a_kept_neighbour() {
    let widths = |without: &str| -> Vec<Object> {
        let width = |code: u8| i64::from(!without.contains(char::from(code))) * 500;
        (32..127).map(|code| width(code).into()).collect()
    };
    for without in ["b", "a", "bd", "bad"] {
        let pdf = page_with(
            "BT /F1 20 Tf 100 700 Td (keep) Tj 43 0 Td (b) Tj 10 0 Td (a) Tj 10 0 Td (d) Tj \
             13 0 Td (more) Tj ET",
            |_, page| {
                let mut font = helvetica();
                font.set("Subtype", "TrueType");
                font.set("BaseFont", "Unknown");
                font.set("FirstChar", 32);
                font.set("Widths", widths(without));
                page.set(
                    "Resources",
                    dictionary! { "Font" => dictionary! { "F1" => font } },
                );
            },
        );
        let output = redact(&pdf, &[area(142.0, 697.0, 174.5, 715.0)]);
        assert_eq!(letters(&output.pdf), "keepmore", "{without}");
    }
}

#[test]
fn a_mark_that_was_drawn_into_an_area_does_not_stay() {
    // The mark stands apart from the end of its letter, at 107.2.
    let pdf = page_with(
        "BT /F1 12 Tf 100 700 Td <0001> Tj 9 0 Td <0005> Tj 40 0 Td <0002> Tj ET",
        |document, page| {
            font_with_marks(document, page, ["e", "n", "o", " ", "\u{301}", "\u{327}"])
        },
    );
    let output = redact(&pdf, &[area(107.5, 697.0, 130.0, 712.0)]);
    assert_eq!(letters(&output.pdf), "n");
    // One that begins where the letter ends goes only with it.
    let pdf = page_with(
        "BT /F1 12 Tf 100 700 Td <00010005> Tj ET",
        |document, page| {
            font_with_marks(document, page, ["e", "n", "o", " ", "\u{301}", "\u{327}"]);
        },
    );
    let output = redact(&pdf, &[area(107.25, 697.0, 130.0, 712.0)]);
    assert_eq!(letters(&output.pdf), "e\u{301}");
}

// ---------------------------------------------------------------------------
// Drawn pages
// ---------------------------------------------------------------------------

#[cfg(feature = "pdfium")]
#[test]
fn a_drawn_page_shows_one_plain_rectangle_for_each_line() {
    use pdf_core::raster::{RenderOptions, render_page};

    let program = liberation_sans();
    let mut document_content = String::from("BT /F1 12 Tf 12 TL 100 700 Td\n");
    for name in ["Priya Sharma", "Jo \\(QA\\)", "'gly'"] {
        document_content.push_str(&format!("(Paid to {name} on Monday) Tj T*\n"));
    }
    document_content.push_str("ET");
    let pdf = page_with(&document_content, |document, page| {
        let file = document.add_object(Stream::new(Dictionary::new(), program.clone()));
        let face = ttf_widths(&program);
        let font = embedded_sans(file, face);
        page.set(
            "Resources",
            dictionary! { "Font" => dictionary! { "F1" => font } },
        );
    });
    let areas: Vec<RedactArea> = ["Priya Sharma", "Jo (QA)", "'gly'"]
        .iter()
        .flat_map(|name| strips(&pdf, name))
        .collect();
    let output = redact(&pdf, &areas);
    let expected = bars(&output.pdf);
    assert_eq!(expected.len(), 3, "{expected:?}");

    let scale = 200.0 / 72.0;
    let options = RenderOptions {
        scale,
        ..RenderOptions::default()
    };
    let png = render_page(&output.pdf, 0, &options).expect("draw the page");
    let image = image::load_from_memory(&png)
        .expect("read the picture")
        .to_luma8();
    // Between the first and the last letter that is kept: black exactly where
    // the bars are, but for a pixel at their edges.
    for bar in &expected {
        let to_pixel = |(x, y): (f64, f64)| (x * scale, (HEIGHT - y) * scale);
        let (left, bottom) = to_pixel(bar[0]);
        let (right, top) = to_pixel(bar[2]);
        for y in (top as u32 + 1)..(bottom as u32 - 1) {
            for x in (left as u32 + 1)..(right as u32 - 1) {
                assert!(image.get_pixel(x, y).0[0] < 10, "a hole at {x},{y}");
            }
        }
        // The space before and after the name is white over its whole height,
        // so nothing sticks out of the bar.
        for x in [left as u32 - 2, right as u32 + 3] {
            for y in (top as u32 + 1)..(bottom as u32 - 1) {
                assert!(image.get_pixel(x, y).0[0] > 200, "ink at {x},{y}");
            }
        }
    }
    let heights: Vec<f64> = expected.iter().map(|bar| bar[2].1 - bar[0].1).collect();
    assert!(
        heights.iter().all(|height| (height - 11.4).abs() < 0.02),
        "{heights:?}"
    );
}

fn embedded_sans(program: lopdf::ObjectId, widths: Vec<Object>) -> Dictionary {
    dictionary! {
        "Type" => "Font",
        "Subtype" => "TrueType",
        "BaseFont" => "Sans",
        "Encoding" => "WinAnsiEncoding",
        "FirstChar" => 32,
        "LastChar" => 126,
        "Widths" => widths,
        "FontDescriptor" => dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "Sans",
            "Flags" => 32,
            "Ascent" => 905,
            "Descent" => -212,
            "FontBBox" => vec![(-544).into(), (-303).into(), 1302.into(), 980.into()],
            "ItalicAngle" => 0,
            "CapHeight" => 700,
            "StemV" => 80,
            "FontFile2" => program,
        },
    }
}

fn ttf_widths(program: &[u8]) -> Vec<Object> {
    let face = ttf_parser::Face::parse(program, 0).expect("parse the font");
    (32u8..=126)
        .map(|code| {
            let glyph = face.glyph_index(char::from(code)).expect("a glyph");
            let advance = face.glyph_hor_advance(glyph).unwrap_or(0);
            Object::from(f64::from(advance) * 1000.0 / f64::from(face.units_per_em()))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Content that is written as text
// ---------------------------------------------------------------------------

fn as_ascii85(data: &[u8]) -> Vec<u8> {
    let mut text = Vec::new();
    for chunk in data.chunks(4) {
        let mut bytes = [0; 4];
        bytes[..chunk.len()].copy_from_slice(chunk);
        let mut value = u32::from_be_bytes(bytes);
        let mut digits = [0; 5];
        for digit in digits.iter_mut().rev() {
            *digit = b'!' + (value % 85) as u8;
            value /= 85;
        }
        if digits == *b"!!!!!" && chunk.len() == 4 {
            text.push(b'z');
        } else {
            text.extend(&digits[..chunk.len() + 1]);
        }
    }
    text.extend(b"~>");
    text
}

#[test]
fn content_that_is_packed_as_text_is_redacted_like_any_other() {
    let content = "BT /F1 12 Tf 100 700 Td (Buyer Priya Sharma pays) Tj ET";
    let plain = page(content);
    let areas = strips(&plain, "Priya Sharma");
    let expected = redact(&plain, &areas).pdf;
    let hexadecimal = |data: &[u8]| -> Vec<u8> {
        let digits = data.iter().map(|byte| format!("{byte:02x} "));
        (digits.collect::<String>() + ">").into_bytes()
    };
    let mut flate = Stream::new(Dictionary::new(), content.repeat(4).into_bytes());
    flate.set_plain_content(format!("{content}{}", " ".repeat(400)).into_bytes());
    flate.compress().expect("pack the content");
    let packed = flate.content;
    let broken = as_ascii85(&packed[..packed.len() - 5]);
    let cases: Vec<(Vec<&str>, Vec<u8>, bool)> = vec![
        (
            vec!["ASCII85Decode", "FlateDecode"],
            as_ascii85(&packed),
            true,
        ),
        (vec!["ASCII85Decode"], as_ascii85(content.as_bytes()), true),
        (
            vec!["ASCIIHexDecode", "FlateDecode"],
            hexadecimal(&packed),
            true,
        ),
        (vec!["ASCII85Decode", "FlateDecode"], broken, false),
        (vec!["ASCII85Decode", "FlateDecode"], b"~>".to_vec(), false),
        (vec!["ASCII85Decode"], b"BT \xff ET~>".to_vec(), false),
        (
            vec!["FlateDecode", "ASCII85Decode"],
            as_ascii85(&packed),
            false,
        ),
    ];
    for (filters, data, works) in cases {
        let pdf = page_with("", |document, page| {
            let names: Vec<Object> = filters.iter().map(|name| (*name).into()).collect();
            let stream = Stream::new(dictionary! { "Filter" => names }, data);
            let id = document.add_object(stream);
            page.set("Contents", id);
        });
        match redact_pure(&pdf, &areas) {
            Ok(output) => assert!(works && output.pdf == expected, "{filters:?}"),
            Err(error) => {
                assert!(!works, "{filters:?}: {error}");
                assert_eq!(error.stable_code(), "unsupported_feature", "{error}");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Marks that end on another level
// ---------------------------------------------------------------------------

/// LibreOffice begins the mark of a shadow in its form and ends it on the page.
#[test]
fn a_mark_can_begin_in_a_form_and_end_behind_it() {
    let pdf = |form: &str, page: &str| {
        let resources = dictionary! { "Font" => dictionary! { "F1" => helvetica() } };
        page_with(page, |document, page| {
            let form = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
                    "Resources" => resources.clone(),
                },
                form.as_bytes().to_vec(),
            ));
            let mut own = resources.clone();
            own.set("XObject", dictionary! { "X1" => form });
            page.set("Resources", own);
        })
    };
    let shadow = "/Div <</MCID 0>> BDC 0.5 g 98 688 90 20 re f";
    let content = "/X1 Do 0.8 g 100 690 90 20 re f EMC \
                   0 g BT /F1 12 Tf 104 696 Td (Box Priya) Tj ET";
    let source = pdf(shadow, content);
    for areas in [
        strips(&source, "Priya"),
        vec![area(500.0, 20.0, 520.0, 30.0)],
    ] {
        let output = redact(&source, &areas).pdf;
        assert!(letters(&output).starts_with("Box "));
        assert!(draws_form(&output));
        let document = Document::load_mem(&output).expect("load");
        let marks = document.objects.values().any(|object| {
            object.as_stream().is_ok_and(|stream| {
                let content = stream
                    .decompressed_content()
                    .unwrap_or_else(|_| stream.content.clone());
                String::from_utf8_lossy(&content).contains("BDC")
            })
        });
        assert!(!marks, "a mark is still open in the form");
    }
    // One that never ends, one that never began, and a text that would go on.
    let replaced = "/Span <</ActualText (abc)>> BDC 0.5 g 98 688 90 20 re f";
    for (form, page) in [(shadow, "/X1 Do"), ("0 g", content), (replaced, content)] {
        let error = redact_pure(&pdf(form, page), &[area(95.0, 690.0, 120.0, 710.0)])
            .expect_err("the marks do not fit");
        assert!(error.to_string().contains("marked-content"), "{error}");
    }
}

// ---------------------------------------------------------------------------
// Text from right to left
// ---------------------------------------------------------------------------

/// A page with a font whose capitals stand for Hebrew letters.
fn hebrew_page(content: &str) -> Vec<u8> {
    let texts = "1 begincodespacerange <00> <FF> endcodespacerange\n\
                 2 beginbfrange <20> <40> <0020> <41> <5A> <05D0> endbfrange\n\
                 1 beginbfrange <61> <7A> <0061> endbfrange\n";
    page_with(content, |document, page| {
        let texts = document.add_object(Stream::new(Dictionary::new(), texts.into()));
        let program = liberation_sans();
        let widths = ttf_widths(&program);
        let program = document.add_object(Stream::new(Dictionary::new(), program));
        let mut font = embedded_sans(program, widths);
        font.set("ToUnicode", texts);
        let font = document.add_object(font);
        let fonts = dictionary! { "Font" => dictionary! { "F1" => font } };
        page.set("Resources", fonts);
    })
}

/// Programs draw such a line from left to right as a whole, and viewers turn it
/// round. When a word goes out of its middle, the right part is read first.
#[test]
fn text_from_right_to_left_keeps_its_order_around_a_removed_word() {
    let first_places = |content: &str, areas: &[RedactArea]| -> Vec<f64> {
        let output = redact(&hebrew_page(content), areas).pdf;
        let operations = operations(&output);
        let places = operations.iter().filter(|op| op.operator == "Tm");
        places
            .map(|op| f64::from(op.operands[4].as_float().expect("a number")))
            .collect()
    };
    // About 8 points for each letter.
    let area = [area(135.0, 700.0, 150.0, 706.0)];
    let line = "BT /F1 12 Tf 100 700 Td (ABC DEF GHK) Tj ET";
    let places = first_places(line, &area);
    assert!(places.len() == 2 && places[0] > places[1], "{places:?}");
    // Two words that go leave three parts.
    let line = "BT /F1 12 Tf 100 700 Td (ABC DEF GHK LMN OPQ) Tj ET";
    let both = [
        area[0].clone(),
        redacted_pages::area(210.0, 700.0, 225.0, 706.0),
    ];
    let places = first_places(line, &both);
    assert!(
        places.len() == 3 && places.is_sorted_by(|a, b| a > b),
        "{places:?}"
    );
    // Other text, and a line drawn in the order of reading, stay as they are.
    for line in [
        "BT /F1 12 Tf 100 700 Td (abc def ghk AB) Tj ET",
        "BT /F1 12 Tf 100 700 Td (ABC) Tj 32 0 Td (DEF) Tj 32 0 Td (abcdefghk) Tj ET",
    ] {
        let places = first_places(line, &area);
        assert!(places.is_sorted(), "{places:?}");
    }
}

/// Viewers turn a piece of such text round as a whole, and marked content ends a
/// piece. Joined with a number, letters would change places when they are copied.
#[test]
fn marks_beside_text_from_right_to_left_still_part_it() {
    let pdf = hebrew_page;
    // Every other font name starts a new piece.
    let pieces = |pdf: &[u8]| -> usize {
        let operations = operations(pdf);
        operations.iter().filter(|op| op.operator == "Tf").count()
    };
    let corner = [area(500.0, 20.0, 520.0, 30.0)];
    for (content, count) in [
        ("/P BMC (ABC) Tj EMC ( ) Tj (45,000) Tj", 2),
        (
            "/P BMC (abc) Tj EMC (ABC) Tj /P BMC (DEF) Tj EMC ( now) Tj",
            4,
        ),
        ("/P BMC (ABC) Tj ( ) Tj EMC (45,000) Tj", 2),
        ("(ABC) Tj (45,000) Tj", 1),
        ("/P BMC (abc) Tj EMC ( ) Tj (45,000) Tj", 1),
    ] {
        let source = pdf(&format!("BT /F1 12 Tf 100 700 Td {content} ET"));
        let output = redact(&source, &corner).pdf;
        assert_eq!(pieces(&output), count, "{content}");
        assert_eq!(letters(&output), letters(&source), "{content}");
        let again = redact(&output, &[area(500.0, 40.0, 520.0, 50.0)]).pdf;
        assert_eq!(pieces(&again), count, "{content}");
        // The font is written again when a word goes.
        let word = "BT /F1 12 Tf 100 600 Td (exquisite) Tj ET";
        let source = pdf(&format!("{word} BT /F1 12 Tf 100 700 Td {content} ET"));
        let output = redact(&source, &[area(105.0, 600.0, 140.0, 606.0)]).pdf;
        assert_eq!(pieces(&output), count, "{content}");
    }
}

/// An entry of a font can lead to objects that all lead to each other.
#[test]
fn a_font_that_leads_to_many_objects_takes_little_time() {
    let content = "BT /F1 12 Tf 100 600 Td (Pay Priya now) Tj /F2 12 Tf 0 -40 Td (Kept) Tj ET";
    let pdf = page_with(content, |document, page| {
        let mut next = document.add_object(Object::Integer(500));
        for _ in 0..15 {
            next = document.add_object(vec![Object::Reference(next); 10]);
        }
        let mut font = helvetica();
        font.set("ToUnicode", next);
        let resources = page.get_mut(b"Resources").and_then(Object::as_dict_mut);
        let fonts = resources.expect("resources").get_mut(b"Font");
        let fonts = fonts.and_then(Object::as_dict_mut).expect("fonts");
        fonts.set("F2", font);
    });
    let areas = strips(&pdf, "Priya");
    let start = std::time::Instant::now();
    let _ = redact_pure(&pdf, &areas);
    assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
}

/// The time grows with the size of a page, not with its square.
#[test]
fn pages_with_very_many_parts_take_little_time() {
    let words = "BT /F1 12 Tf 60 700 Td (Pay Priya now) Tj ET ";
    let word = vec![area(80.0, 695.0, 112.0, 712.0)];

    let mut clip = format!("{words}q ");
    for index in 0..120_000 {
        let (x, y) = (index % 600, index / 600 * 2);
        write!(clip, "{x} {y} 1.{} 1 re ", index % 9).unwrap();
    }
    clip.push_str("W n 0 0 600 600 re f Q");

    // Two rows of letters that all stand at one place.
    let row = |letter: &str| format!("({}) Tj ", letter.repeat(10_000)).repeat(8);
    let rows = format!(
        "BT /F1 10 Tf -9.44 Tc 1 0 0 1 100 700 Tm {}-2.22 Tc 1 0 0 1 100 704 Tm {}ET",
        row("W"),
        row("i")
    );

    let line = format!("({}) ' ", "ab cde fghi".repeat(45));
    let small = format!("BT /F1 1 Tf 1 TL 0 790 Td {}ET", line.repeat(780));
    let narrow = |index| {
        let left = 360.0 + f64::from(index) * 1.17;
        area(left, 0.0, left + 0.12, 800.0)
    };

    let repeated = "1 beginbfrange <0000> <FFFF> <0041> endbfrange\n".repeat(2_000);
    let listed = page_with(words, |document, page| {
        let table = document.add_object(Stream::new(dictionary! {}, repeated.into_bytes()));
        let mut font = helvetica();
        font.set("ToUnicode", table);
        page.set(
            "Resources",
            dictionary! { "Font" => dictionary! { "F1" => font } },
        );
    });

    for (name, pdf, areas) in [
        ("clip", page(&clip), word.clone()),
        ("rows", page(&rows), vec![area(66.0, 710.0, 96.0, 718.0)]),
        ("areas", page(&small), (0..200).map(narrow).collect()),
        ("texts", listed, word),
    ] {
        let start = std::time::Instant::now();
        let result = redact_pure(&pdf, &areas);
        println!("{name}: {:?} {:?}", start.elapsed(), result.as_ref().err());
        assert!(result.is_ok(), "{name}: {:?}", result.err());
        assert!(
            start.elapsed().as_secs() < 10,
            "{name}: {:?}",
            start.elapsed()
        );
    }
}
