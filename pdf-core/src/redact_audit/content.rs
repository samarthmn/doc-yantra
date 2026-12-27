//! The grammar of what redaction writes.
//!
//! Every place, setting, clip and group in a written page is there for something
//! that shows. One that stands for nothing is what is left of removed content.

use std::hash::{DefaultHasher, Hash, Hasher};

use crate::content_tokens::{OperandKind, Operations};
use crate::redact_shapes::{Area, around, common_hull, holds};

/// Deepest nesting of groups in written content.
const MAX_DEPTH: usize = 1_000;

const UNKNOWN: &str = "an operator is there that redaction does not write";
const NO_LETTERS: &str = "a place for text has no letters";
const NOTHING_PLACED: &str = "a place is set for something that is not there";
const EMPTY: &str = "a group, clip or layer has nothing in it";
const UNUSED: &str = "a setting is there that nothing uses";
const UNBALANCED: &str = "its groups or paths are not closed";
const BROKEN: &str = "its content is damaged";

/// Settings that wait for something that uses them, one bit for each.
type Settings = u16;
const FILL: Settings = 1;
const STROKE: Settings = 1 << 1;
const WIDTH: Settings = 1 << 2;
const CAP: Settings = 1 << 3;
const JOIN: Settings = 1 << 4;
const MITER: Settings = 1 << 5;
const DASH: Settings = 1 << 6;
const FLATNESS: Settings = 1 << 7;
const INTENT: Settings = 1 << 8;
const LOOK: Settings = 1 << 9;
const FONT: Settings = 1 << 10;
const MODE: Settings = 1 << 11;
const FILLED: Settings = FILL | FLATNESS | INTENT | LOOK;
const STROKED: Settings = STROKE | WIDTH | CAP | JOIN | MITER | DASH | FLATNESS | INTENT | LOOK;

struct Group {
    /// The operator that closes it.
    end: &'static [u8],
    shows: bool,
    /// Settings made in it, and those of them that nothing has used yet.
    made: Settings,
    waiting: Settings,
}

/// Boxes around shapes, in the coordinates of the content.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Shapes {
    /// The black shapes in the group at the end.
    pub(super) black: Vec<Area>,
    /// What clips that are one large box leave out of it.
    pub(super) gaps: Vec<Area>,
}

impl Shapes {
    /// Adds what is inside the largest of the `pieces` of a clip, or else what is
    /// between those that are strips of one line.
    fn add_gaps(&mut self, pieces: &[Area]) {
        let size = |area: &Area| (area[1] - area[0]) * (area[3] - area[2]);
        let largest = pieces.iter().max_by(|a, b| size(a).total_cmp(&size(b)));
        let Some(largest) = largest else {
            return;
        };
        let count = self.gaps.len();
        let gaps = pieces.iter().filter(|piece| *piece != largest);
        self.gaps
            .extend(gaps.filter(|piece| holds(*largest, **piece)));
        if self.gaps.len() > count {
            return;
        }
        let mut strips = pieces.to_vec();
        let height = |strip: &Area| [strip[2], strip[3]].map(|side| (side * 100.0).round() as i64);
        strips.sort_by(|a, b| height(a).cmp(&height(b)).then(a[0].total_cmp(&b[0])));
        self.gaps.extend(strips.windows(2).filter_map(|pair| {
            let ([_, from, bottom, top], to) = (pair[0], pair[1][0]);
            (height(&pair[0]) == height(&pair[1]) && from < to).then_some([from, to, bottom, top])
        }));
    }
}

/// Refuses content that has more than what it shows needs.
pub(super) fn check(bytes: &[u8]) -> Result<Shapes, &'static str> {
    let mut operations = Operations::new(bytes);
    let mut groups = vec![Group {
        end: b"",
        shows: true,
        made: 0,
        waiting: 0,
    }];
    // What has to come next, and what to say when it does not.
    let mut wanted: Option<(&[&[u8]], &'static str)> = None;
    let mut last: &[u8] = b"";
    let mut in_path = false;
    // The black shapes of the group that is open now, if it has nothing else.
    let mut black: Option<Vec<Area>> = None;
    let mut found = Shapes::default();
    // The boxes around the pieces of the path that is open.
    let mut pieces: Vec<Area> = Vec::new();
    while let Some(operator) = operations.next().map_err(|_| BROKEN)? {
        if let Some((operators, missing)) = wanted.take()
            && !operators.contains(&operator)
        {
            return Err(missing);
        }
        if groups.len() == 1 {
            found.black.clear();
            black = (operator == b"q").then(Vec::new);
        } else if !(matches!(operator, b"re" | b"m" | b"l" | b"h" | b"f" | b"Q")
            || operator == b"rg" && operations.numbers() == Some([0.0, 0.0, 0.0]))
        {
            black = None;
        }
        match operator {
            b"re" => {
                let [x, y, width, height] = operations.numbers().ok_or(BROKEN)?;
                pieces.push(around([(x, y), (x + width, y + height)]));
            }
            b"m" => {
                let [x, y] = operations.numbers().ok_or(BROKEN)?;
                pieces.push(around([(x, y)]));
            }
            b"l" => {
                let [x, y] = operations.numbers().ok_or(BROKEN)?;
                if let Some(piece) = pieces.last_mut() {
                    *piece = common_hull(*piece, around([(x, y)]));
                }
            }
            b"W" | b"W*" => found.add_gaps(&pieces),
            b"n" => pieces.clear(),
            _ => {}
        }
        let setting = match operator {
            b"rg" | b"g" | b"k" | b"cs" => FILL,
            b"RG" | b"G" | b"K" | b"CS" => STROKE,
            // The values for the colour space before them.
            b"scn" if last == b"cs" => 0,
            b"SCN" if last == b"CS" => 0,
            b"w" => WIDTH,
            b"J" => CAP,
            b"j" => JOIN,
            b"M" => MITER,
            b"d" => DASH,
            b"i" => FLATNESS,
            b"ri" => INTENT,
            b"gs" => LOOK,
            b"Tf" => FONT,
            b"Tr" => MODE,
            _ => 0,
        };
        // What is shown, by the settings it uses.
        let mut shown: Settings = 0;
        let mut open = None;
        match operator {
            b"q" => open = Some(&b"Q"[..]),
            b"BT" => open = Some(&b"ET"[..]),
            b"BDC" => {
                let kinds: Vec<OperandKind> = operations
                    .operands
                    .iter()
                    .map(|operand| operand.kind)
                    .collect();
                let names: Vec<Vec<u8>> = operations.names().collect();
                let is_layer = names.len() == 2 && names[0] == b"OC" && kinds.len() == 2;
                let is_text = kinds == [OperandKind::Name, OperandKind::Name, OperandKind::Text]
                    && names[0] == b"Span"
                    && names[1] == b"ActualText";
                if !is_layer && !is_text {
                    return Err(UNKNOWN);
                }
                open = Some(&b"EMC"[..]);
            }
            b"Q" | b"ET" | b"EMC" => {
                let group = groups.pop().filter(|group| group.end == operator);
                let (Some(group), false) = (group, in_path) else {
                    return Err(UNBALANCED);
                };
                if !group.shows {
                    return Err(EMPTY);
                }
                let outer = groups.last_mut().ok_or(UNBALANCED)?;
                outer.shows = true;
                if operator != b"Q" {
                    outer.made |= group.made;
                    outer.waiting |= group.waiting;
                } else if group.waiting != 0 {
                    return Err(UNUSED);
                }
                if groups.len() == 1 {
                    found.black = black.take().unwrap_or_default();
                }
            }
            b"cm" => {
                let [.., x, y] = operations.numbers::<6>().ok_or(BROKEN)?;
                if last != b"q" {
                    return Err(NOTHING_PLACED);
                }
                if (x, y) != (0.0, 0.0) {
                    wanted = Some((&[b"Do", b"BI", b"sh"], NOTHING_PLACED));
                }
            }
            b"Tm" => wanted = Some((&[b"TJ", b"Tj"], NO_LETTERS)),
            b"TJ" | b"Tj" => {
                // Letters first and last, and one number between two strings.
                let fits = operations
                    .operands
                    .iter()
                    .enumerate()
                    .all(|(index, operand)| match operand.kind {
                        OperandKind::Text => index % 2 == 0 && operand.end - operand.start > 2,
                        OperandKind::Number => index % 2 == 1,
                        _ => false,
                    });
                if last != b"Tm" || !fits || operations.operands.len() % 2 == 0 {
                    return Err(NO_LETTERS);
                }
                shown = Settings::MAX;
            }
            b"m" | b"re" => in_path = true,
            b"l" | b"c" | b"v" | b"y" | b"h" if in_path => {}
            b"W" | b"W*" if in_path => wanted = Some((&[b"n"], NOTHING_PLACED)),
            b"n" if matches!(last, b"W" | b"W*") => in_path = false,
            b"f" | b"f*" if in_path => {
                shown = FILLED;
                if let Some(black) = &mut black {
                    black.push(pieces.iter().copied().fold(around([]), common_hull));
                }
            }
            b"S" | b"s" if in_path => shown = STROKED,
            b"B" | b"B*" | b"b" | b"b*" if in_path => shown = FILLED | STROKED,
            b"Do" | b"EI" => shown = Settings::MAX,
            b"sh" => shown = FILLED,
            b"BI" => wanted = Some((&[b"ID"], BROKEN)),
            b"ID" => wanted = Some((&[b"EI"], BROKEN)),
            b"scn" | b"SCN" if matches!(last, b"cs" | b"CS") => {}
            _ if setting != 0 => {}
            _ => return Err(UNKNOWN),
        }
        if let Some(end) = open {
            if in_path || groups.len() > MAX_DEPTH {
                return Err(UNBALANCED);
            }
            groups.push(Group {
                end,
                shows: false,
                made: 0,
                waiting: 0,
            });
        }
        if shown != 0 {
            if !matches!(operator, b"TJ" | b"Tj" | b"Do" | b"EI" | b"sh") {
                in_path = false;
            }
            pieces.clear();
            // A setting hides the one that was made around its group. What `gs`
            // sets can be about different things.
            let mut used = shown;
            for group in groups.iter_mut().rev() {
                group.waiting &= !used;
                used &= !group.made | LOOK;
            }
        }
        if let Some(group) = groups.last_mut() {
            group.shows |= shown != 0;
            if group.waiting & setting != 0 {
                return Err(UNUSED);
            }
            group.made |= setting;
            group.waiting |= setting;
        }
        last = operator;
    }
    if groups.len() != 1 || in_path || wanted.is_some() {
        return Err(UNBALANCED);
    }
    if groups[0].waiting != 0 {
        return Err(UNUSED);
    }
    Ok(found)
}

/// Stands for the operators and numbers of some content, whatever its fonts are
/// called and however they number their letters. `None` when it is damaged.
pub(super) fn skeleton(bytes: &[u8]) -> Option<u64> {
    let mut hasher = DefaultHasher::new();
    let mut operations = Operations::new(bytes);
    while let Some(operator) = operations.next().ok()? {
        for operand in &operations.operands {
            if operand.kind == OperandKind::Number {
                bytes[operand.start..operand.end].hash(&mut hasher);
            }
        }
        operator.hash(&mut hasher);
    }
    Some(hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "BT\n/F1 12 Tf\n1 0 0 1 72 700 Tm\n[(ab)-30(c)]TJ\nET\n";

    #[test]
    fn written_content_is_accepted_and_its_black_shapes_counted() {
        let count = |content: &str| check(content.as_bytes()).map(|shapes| shapes.black.len());
        assert_eq!(count(""), Ok(0));
        assert_eq!(count(TEXT), Ok(0));
        let parts = [
            "0.5 g\n10 10 20 20 re\nf\n",
            "/C1 cs\n0.1 0.2 scn\n1 w\n0 0 m\n5 5 l\n9 9 9 1 1 1 c\nh\nB\n",
            "q\n0 0 9 9 re\nW\nn\nq\n2 0 0 2 30 40 cm\n/X1 Do\nQ\nQ\n",
            "q\n/G1 gs\nq\n3 0 0 1 0 0 cm\n0 0 m\n5 5 l\nS\nQ\nQ\n",
            "/OC /P1 BDC\n/Span <</ActualText (x)>> BDC\nBT\n/F1 9 Tf\n1 0 0 1 9 9 Tm\n<61>Tj\nET\nEMC\nEMC\n",
            "q\n5 0 0 5 1 1 cm\nBI\n/W 1 /H 1 /BPC 8 /CS /G\nID x\nEI\nQ\n",
        ];
        let black = "q\n0 0 0 rg\n1 1 5 5 re\nf\n1 1 m\n2 2 l\n3 1 l\n4 4 l\nh\nf\nQ\n";
        for part in parts {
            assert_eq!(count(part), Ok(0), "{part}");
            assert_eq!(count(&format!("{part}{black}")), Ok(2), "{part}");
        }
        assert_eq!(
            check(black.as_bytes()).map(|shapes| shapes.black),
            Ok(vec![[1.0, 6.0, 1.0, 6.0], [1.0, 4.0, 1.0, 4.0]])
        );
        let clip = "q\n0 0 9 9 re\n2 1 m\n2 2 l\n4 2 l\nh\n8 8 5 5 re\nW\nn\n1 1 m\n7 7 l\nS\nQ\n";
        assert_eq!(
            check(clip.as_bytes()).map(|shapes| shapes.gaps),
            Ok(vec![[2.0, 4.0, 1.0, 2.0]])
        );
        let strips = "q\n6 1 3 1 re\n2 1 3 1 re\n2 4 3 1 re\nW\nn\n1 1 m\n7 7 l\nS\nQ\n";
        assert_eq!(
            check(strips.as_bytes()).map(|shapes| shapes.gaps),
            Ok(vec![[5.0, 6.0, 1.0, 2.0]])
        );
        assert_eq!(count(&format!("{black}{TEXT}")), Ok(0), "not at the end");
        assert_eq!(count(&format!("{black}{black}")), Ok(2), "the last ones");
    }

    #[test]
    fn what_stands_for_nothing_is_refused() {
        let text = |old: &str, new: &str| TEXT.replacen(old, new, 1);
        for (content, reason) in [
            (text("1 0 0 1 72 700 Tm", "72 700 Td"), UNKNOWN),
            (text("BT\n", "BT\n0 Tc\n"), UNKNOWN),
            (format!("/P <</MCID 1>> BDC\n{TEXT}EMC\n"), UNKNOWN),
            (format!("/P BMC\n{TEXT}EMC\n"), UNKNOWN),
            ("0 0 m\n5 5 l\nn\n".to_string(), UNKNOWN),
            (text("(ab)", "-5(ab)"), NO_LETTERS),
            (text("(c)", "(c)7"), NO_LETTERS),
            (text("-30", "-30 -7"), NO_LETTERS),
            (text("(c)", "()"), NO_LETTERS),
            (text("[(ab)-30(c)]TJ", ""), NO_LETTERS),
            (text("[", "[(a)]TJ\n["), NO_LETTERS),
            ("q\n1 0 0 1 5 5 cm\nQ\n".to_string(), NOTHING_PLACED),
            (format!("1 0 0 1 0 0 cm\n{TEXT}"), NOTHING_PLACED),
            ("BT\nET\n".to_string(), EMPTY),
            ("q\n0 0 9 9 re\nW\nn\nQ\n".to_string(), EMPTY),
            (format!("{TEXT}0.5 g\n"), UNUSED),
            (format!("0.5 g\n0.7 g\n{TEXT}"), UNUSED),
            ("0.5 g\nq\n0 g\n0 0 9 9 re\nf\nQ\n".to_string(), UNUSED),
            ("3 w\n0 0 9 9 re\nf\n".to_string(), UNUSED),
            ("q\n".to_string(), UNBALANCED),
            ("0 0 9 9 re\n".to_string(), UNBALANCED),
            ("(a".to_string(), BROKEN),
        ] {
            assert_eq!(check(content.as_bytes()), Err(reason), "{content}");
        }
    }

    #[test]
    fn a_form_with_other_codes_and_fonts_has_the_same_skeleton() {
        let of = |content: &str| skeleton(content.as_bytes());
        assert_eq!(of("BT /F1 9 Tf (ab) Tj ET"), of("BT /F7 9 Tf (xyz) Tj ET"));
        assert_ne!(of("BT /F1 9 Tf (ab) Tj ET"), of("BT /F1 8 Tf (ab) Tj ET"));
        assert_ne!(of("BT /F1 9 Tf (ab) Tj ET"), of("BT /F1 9 Tf ET"));
        assert_eq!(of("(a"), None);
    }
}
