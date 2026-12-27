//! Zone 1 — writes the lines of fonts again whose letters have texts around them.
//!
//! Some programs number the letters of a font as they come, give each code the
//! text of its first use, and put `/ActualText` around a single letter where
//! that is wrong. A line is cut at every such text. Once a font is written
//! again, its table may be right for these letters. [`write_lines`] then leaves
//! the text out and joins the line, so that what is left does not depend on
//! which use came first. It writes all lines with such a font in the same way:
//! one place, and the letters behind it with their own widths. Gaps too small
//! to see, which come from rounding the places of pieces, are left out.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use lopdf::ObjectId;

use crate::content_tokens::{
    BrokenContent, Operand, OperandKind, Operations, is_show, string_bytes,
};
use crate::redact_pure::{CodeKey, Matrix};
use crate::redact_spans::text_of;

/// Why lines cannot be written again.
pub(crate) type Refusal = &'static str;

const UNUSUAL: Refusal = "its lines are written in an unusual way";
const TOO_LONG: Refusal = "content that uses it is too long";

/// Most operators and operands of one stream.
const MAX_OPERATORS: usize = 2_000_000;
const MAX_OPERANDS: usize = 6_000_000;
/// Most letters between two operators that stay where they are.
const MAX_LETTERS: usize = 500_000;
/// The grid for the places of pieces and for gaps, in points. The programs that
/// write such lines round the place of a piece to the same steps.
const GRID: f64 = 0.05;
/// How far a letter may be from its old place before a gap is written, in
/// points.
pub(crate) const LEAST_GAP: f64 = 0.12;
/// A gap wider than this many times the text size starts a new piece.
const WIDEST_GAP: f64 = 1.0;

/// The texts of a font's codes in the old table and in the new one.
pub(crate) struct ToldTexts {
    pub(crate) old: BTreeMap<CodeKey, String>,
    pub(crate) new: BTreeMap<CodeKey, String>,
}

/// One letter of a string.
pub(crate) struct Letter {
    pub(crate) code: CodeKey,
    /// The new code.
    pub(crate) bytes: Vec<u8>,
    /// In thousandths of the text size.
    pub(crate) width: f64,
    /// Word spacing applies.
    pub(crate) is_space: bool,
}

/// What the document knows about the fonts and names of a stream.
pub(crate) trait Fonts {
    /// The font of the string at a place.
    fn font_at(&self, place: usize) -> Option<ObjectId>;
    /// The new name for a name of a font.
    fn new_name(&self, name: &[u8]) -> Option<String>;
    /// The letters of a string, with their new codes.
    fn letters(&self, font: ObjectId, text: &[u8]) -> Result<Vec<Letter>, Refusal>;
    /// The texts of a font whose lines are to be written again.
    fn told(&self, font: ObjectId) -> Option<&ToldTexts>;
    /// `/ActualText` of a property list of the resources.
    fn marked_text(&self, name: &[u8]) -> Option<&[u8]>;
}

/// What becomes of an operator.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    /// It stays.
    Stays,
    /// It is part of a line that is written again.
    InLine,
    /// It goes.
    Goes,
    /// Marked content whose text belongs to letters of such lines.
    Text,
}

struct Operator {
    /// With the operands.
    start: usize,
    end: usize,
    word: (usize, usize),
    operands: (usize, usize),
}

/// The operators of a stream and what becomes of them.
struct Content<'a> {
    bytes: &'a [u8],
    operators: Vec<Operator>,
    operands: Vec<Operand>,
    roles: Vec<Role>,
}

impl<'a> Content<'a> {
    fn read(bytes: &'a [u8]) -> Result<Self, Refusal> {
        let mut content = Self {
            bytes,
            operators: Vec::new(),
            operands: Vec::new(),
            roles: Vec::new(),
        };
        let mut operations = Operations::new(bytes);
        let mut start = 0;
        loop {
            let word = match operations.next() {
                Ok(Some(word)) => word,
                Ok(None) => break,
                Err(BrokenContent) => return Err(UNUSUAL),
            };
            // The data of an inline picture belongs to its `EI`.
            let end = operations.offset;
            let first = content.operands.len();
            content.operands.append(&mut operations.operands);
            content.operators.push(Operator {
                start,
                end,
                word: (operations.word, operations.word + word.len()),
                operands: (first, content.operands.len()),
            });
            if content.operators.len() > MAX_OPERATORS || content.operands.len() > MAX_OPERANDS {
                return Err(TOO_LONG);
            }
            start = end;
        }
        content.roles = vec![Role::Stays; content.operators.len()];
        Ok(content)
    }

    fn word(&self, index: usize) -> &'a [u8] {
        let (start, end) = self.operators[index].word;
        &self.bytes[start..end]
    }

    fn operands(&self, index: usize) -> &[Operand] {
        let (start, end) = self.operators[index].operands;
        &self.operands[start..end]
    }

    fn token(&self, operand: &Operand) -> &'a [u8] {
        &self.bytes[operand.start..operand.end]
    }

    fn numbers<const N: usize>(&self, index: usize) -> Option<[f64; N]> {
        let operands = self.operands(index);
        let mut values = [0.0; N];
        if operands.len() != N {
            return None;
        }
        for (value, operand) in values.iter_mut().zip(operands) {
            *value = number(self.token(operand))?;
        }
        Some(values)
    }

    /// The text of marked content that starts here.
    fn marked_text(&self, index: usize, fonts: &impl Fonts) -> Option<Vec<u8>> {
        let operands = self.operands(index);
        let own = operands.windows(2).find_map(|pair| {
            let is_text =
                self.token(&pair[0]) == b"/ActualText" && pair[1].kind == OperandKind::Text;
            is_text.then(|| string_bytes(self.token(&pair[1])))
        });
        own.or_else(|| {
            let list = operands.get(1).filter(|_| operands.len() == 2)?;
            let name = Operations::new(self.bytes).name(list);
            Some(fonts.marked_text(&name)?.to_vec())
        })
    }
}

fn number(token: &[u8]) -> Option<f64> {
    let value: f64 = std::str::from_utf8(token).ok()?.parse().ok()?;
    value.is_finite().then_some(value)
}

/// Operators that place or show text, in a line that is written again.
fn is_text_operator(word: &[u8]) -> bool {
    is_show(word) || matches!(word, b"Tf" | b"Td" | b"TD" | b"Tm" | b"T*")
}

/// Operators that may stand between letters and stay where they are.
fn is_setting(word: &[u8]) -> bool {
    matches!(
        word,
        b"Tc"
            | b"Tw"
            | b"Tz"
            | b"TL"
            | b"Ts"
            | b"Tr"
            | b"g"
            | b"G"
            | b"rg"
            | b"RG"
            | b"k"
            | b"K"
            | b"cs"
            | b"CS"
            | b"sc"
            | b"SC"
            | b"scn"
            | b"SCN"
            | b"w"
            | b"J"
            | b"j"
            | b"M"
            | b"d"
            | b"ri"
            | b"i"
            | b"gs"
    )
}

impl Content<'_> {
    /// Finds the text objects with a font that has such texts, and what is
    /// around them.
    fn choose_roles(&mut self, fonts: &impl Fonts) -> Result<(), Refusal> {
        let mut text_start = None;
        let mut is_told = false;
        for index in 0..self.operators.len() {
            match self.word(index) {
                b"BT" if text_start.is_some() => return Err(UNUSUAL),
                b"BT" => (text_start, is_told) = (Some(index), false),
                b"ET" => {
                    let start = text_start.take().ok_or(UNUSUAL)?;
                    if is_told {
                        self.choose_line_roles(start, index)?;
                    }
                }
                word if is_show(word) => {
                    let has_told_font = self
                        .operands(index)
                        .iter()
                        .filter(|operand| operand.kind == OperandKind::Text)
                        .filter_map(|operand| fonts.font_at(operand.start))
                        .any(|font| fonts.told(font).is_some());
                    if has_told_font && text_start.is_none() {
                        return Err(UNUSUAL);
                    }
                    is_told |= has_told_font;
                }
                _ => {}
            }
        }
        if text_start.is_some() {
            return Err(UNUSUAL);
        }
        self.choose_group_roles();
        self.choose_mark_roles(fonts)
    }

    fn choose_line_roles(&mut self, start: usize, end: usize) -> Result<(), Refusal> {
        for index in start..=end {
            let word = self.word(index);
            self.roles[index] = match word {
                b"BT" | b"ET" => Role::InLine,
                _ if is_text_operator(word) => Role::InLine,
                b"BDC" | b"BMC" | b"EMC" => Role::Stays,
                _ if is_setting(word) => Role::Stays,
                _ => return Err(UNUSUAL),
            };
        }
        Ok(())
    }

    /// `q`, a change of the coordinates and `Q` around one such text object
    /// only place it.
    fn choose_group_roles(&mut self) {
        let mut open: Option<usize> = None;
        for index in 0..self.operators.len() {
            match self.word(index) {
                b"q" => open = Some(index),
                b"Q" => {
                    if let Some(start) = open.take()
                        && self.roles[start..index].contains(&Role::InLine)
                    {
                        self.roles[start] = Role::InLine;
                        self.roles[index] = Role::InLine;
                        for inner in start..index {
                            if self.word(inner) == b"cm" {
                                self.roles[inner] = Role::InLine;
                            }
                        }
                    }
                }
                b"cm" | b"BDC" | b"BMC" | b"EMC" => {}
                _ if self.roles[index] == Role::InLine => {}
                _ => open = None,
            }
        }
    }

    /// The document has no structure any more, so only layers and texts count.
    fn choose_mark_roles(&mut self, fonts: &impl Fonts) -> Result<(), Refusal> {
        /// Marked content that is open.
        struct Open {
            index: usize,
            has_text: bool,
            has_told: bool,
            has_other: bool,
        }
        let mut open: Vec<Open> = Vec::new();
        for index in 0..self.operators.len() {
            match self.word(index) {
                b"BMC" | b"BDC" => open.push(Open {
                    index,
                    has_text: self.word(index) == b"BDC"
                        && self.marked_text(index, fonts).is_some(),
                    has_told: false,
                    has_other: false,
                }),
                b"EMC" => {
                    let mark = open.pop().ok_or(UNUSUAL)?;
                    let tag = self.operands(mark.index).first();
                    let is_layer = tag.is_some_and(|tag| self.token(tag) == b"/OC");
                    let role = match mark.has_text {
                        true if mark.has_told && !mark.has_other => Role::Text,
                        true => Role::Stays,
                        false if is_layer => Role::Stays,
                        false => Role::Goes,
                    };
                    self.roles[mark.index] = role;
                    self.roles[index] = role;
                    if let Some(outer) = open.last_mut() {
                        outer.has_told |= mark.has_told;
                        // The outer text counts, and it is not one letter's.
                        outer.has_other |= mark.has_other || role == Role::Text;
                    }
                }
                word => {
                    if let Some(mark) = open.last_mut() {
                        if self.roles[index] == Role::InLine {
                            mark.has_told |= is_show(word);
                        } else {
                            mark.has_other |= !is_setting(word);
                        }
                    }
                }
            }
        }
        match open.is_empty() {
            true => Ok(()),
            false => Err(UNUSUAL),
        }
    }
}

/// The font that content selected.
#[derive(Clone, PartialEq)]
struct SelectedFont {
    /// Its new name if it has one.
    name: Vec<u8>,
    size: f64,
    size_token: Vec<u8>,
}

/// What decides where text goes.
#[derive(Clone)]
struct TextState {
    /// `None`: the font that was selected before this stream.
    font: Option<Rc<SelectedFont>>,
    letter_spacing: f64,
    word_spacing: f64,
    /// Horizontal scale, 1 for 100 %.
    scale: f64,
    leading: f64,
}

impl Default for TextState {
    fn default() -> Self {
        Self {
            font: None,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            scale: 1.0,
            leading: 0.0,
        }
    }
}

/// A letter with its place.
struct Placed {
    font: Rc<SelectedFont>,
    letter: Letter,
    /// From text space to the coordinates of the lines around it.
    matrix: Matrix,
    /// In text space.
    advance: f64,
    /// Text space units per thousandth in `TJ`.
    step: f64,
    /// Its text, as an index into [`Lines::texts`].
    text: Option<usize>,
    told: Option<ObjectId>,
}

struct Lines<'a, F> {
    content: &'a Content<'a>,
    fonts: &'a F,
    out: Vec<u8>,
    /// Letters that wait to be written.
    line: Vec<Placed>,
    /// Texts around letters, as in the file.
    texts: Vec<Vec<u8>>,
    open_text: Option<usize>,
    state: TextState,
    saved: Vec<(TextState, Matrix, f64, Option<Rc<SelectedFont>>)>,
    /// The coordinates of the text object, seen from those of the output.
    group: Matrix,
    /// The size of a unit of the output on the page.
    unit: f64,
    /// The font that the output has selected.
    written_font: Option<Rc<SelectedFont>>,
    text_matrix: Matrix,
    line_matrix: Matrix,
}

/// Writes the lines of `content` again that use a font with such texts. Returns
/// the new content and the places of all strings, in order.
pub(crate) fn write_lines(
    content: &[u8],
    fonts: &impl Fonts,
) -> Result<(Vec<u8>, Vec<usize>), Refusal> {
    let mut content = Content::read(content)?;
    content.choose_roles(fonts)?;
    let mut lines = Lines {
        content: &content,
        fonts,
        out: Vec::with_capacity(content.bytes.len()),
        line: Vec::new(),
        texts: Vec::new(),
        open_text: None,
        state: TextState::default(),
        saved: Vec::new(),
        group: Matrix::IDENTITY,
        unit: 1.0,
        written_font: None,
        text_matrix: Matrix::IDENTITY,
        line_matrix: Matrix::IDENTITY,
    };
    let mut places = Vec::new();
    for index in 0..content.operators.len() {
        if is_show(content.word(index)) {
            let texts = content.operands(index).iter();
            let texts = texts.filter(|operand| operand.kind == OperandKind::Text);
            places.extend(texts.map(|operand| operand.start));
        }
        lines.operator(index)?;
    }
    lines.write_line()?;
    let rest = content.operators.last().map_or(0, |last| last.end);
    lines.out.extend_from_slice(&content.bytes[rest..]);
    Ok((lines.out, places))
}

impl<F: Fonts> Lines<'_, F> {
    fn operator(&mut self, index: usize) -> Result<(), Refusal> {
        let word = self.content.word(index);
        match (self.content.roles[index], word) {
            (Role::Goes, _) => Ok(()),
            (Role::Text, b"EMC") => {
                self.open_text = None;
                Ok(())
            }
            (Role::Text, _) => {
                let text = self.content.marked_text(index, self.fonts);
                self.open_text = Some(self.texts.len());
                self.texts.push(text.unwrap_or_default());
                Ok(())
            }
            (Role::InLine, _) => self.in_line(index),
            (Role::Stays, _) => {
                self.write_line()?;
                self.follow(index)?;
                self.copy(index)
            }
        }
    }

    /// Keeps the state in step with an operator that stays.
    fn follow(&mut self, index: usize) -> Result<(), Refusal> {
        let one = || self.content.numbers::<1>(index).map(|[value]| value);
        match self.content.word(index) {
            b"q" => self.save(),
            b"Q" => self.restore(true),
            b"cm" => {
                let [a, b, c, d, ..] = self.content.numbers::<6>(index).ok_or(UNUSUAL)?;
                self.unit *= (a * d - b * c).abs().sqrt();
            }
            b"Tf" => {
                self.state.font = Some(Rc::new(self.selected_font(index)?));
                self.written_font.clone_from(&self.state.font);
            }
            b"Tc" => self.state.letter_spacing = one().ok_or(UNUSUAL)?,
            b"Tw" => self.state.word_spacing = one().ok_or(UNUSUAL)?,
            b"Tz" => self.state.scale = one().ok_or(UNUSUAL)? / 100.0,
            b"TL" => self.state.leading = one().ok_or(UNUSUAL)?,
            // Letters that clip belong to one text object.
            b"Tr" if one().is_none_or(|mode| mode >= 4.0) => return Err(UNUSUAL),
            b"TD" => {
                let [_, y] = self.content.numbers(index).ok_or(UNUSUAL)?;
                self.state.leading = -y;
            }
            b"\"" => {
                let spacing = self.content.operands(index).get(..2).ok_or(UNUSUAL)?;
                let mut spacing = spacing
                    .iter()
                    .map(|operand| number(self.content.token(operand)));
                self.state.word_spacing = spacing.next().flatten().ok_or(UNUSUAL)?;
                self.state.letter_spacing = spacing.next().flatten().ok_or(UNUSUAL)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn save(&mut self) {
        self.saved.push((
            self.state.clone(),
            self.group,
            self.unit,
            self.written_font.clone(),
        ));
    }

    /// `is_written`: the output has the `Q` too.
    fn restore(&mut self, is_written: bool) {
        // A `Q` without a `q` does nothing.
        if let Some((state, group, unit, font)) = self.saved.pop() {
            (self.state, self.group, self.unit) = (state, group, unit);
            if is_written {
                self.written_font = font;
            }
        }
    }

    fn selected_font(&self, index: usize) -> Result<SelectedFont, Refusal> {
        let [name, size] = self.content.operands(index) else {
            return Err(UNUSUAL);
        };
        let new_name = (name.kind == OperandKind::Name)
            .then(|| Operations::new(self.content.bytes).name(name))
            .and_then(|name| self.fonts.new_name(&name));
        let size_token = self.content.token(size);
        Ok(SelectedFont {
            name: match new_name {
                Some(name) => [b"/", name.as_bytes()].concat(),
                None => self.content.token(name).to_vec(),
            },
            size: number(size_token).ok_or(UNUSUAL)?,
            size_token: size_token.to_vec(),
        })
    }

    /// Copies an operator with new names and codes in it.
    fn copy(&mut self, index: usize) -> Result<(), Refusal> {
        let word = self.content.word(index);
        if is_show(word) || word == b"Do" {
            self.write_font(self.state.font.clone());
        }
        let operator = &self.content.operators[index];
        let mut copied = operator.start;
        let bytes = self.content.bytes;
        for operand in self.content.operands(index) {
            let new = match operand.kind {
                OperandKind::Name if word == b"Tf" => {
                    Some(self.selected_font(index)?.name).filter(|_| copied <= operand.start)
                }
                OperandKind::Text if is_show(word) => match self.fonts.font_at(operand.start) {
                    Some(font) => {
                        let letters = self
                            .fonts
                            .letters(font, &string_bytes(self.content.token(operand)))?;
                        Some(hex_string(
                            letters.iter().map(|letter| letter.bytes.as_slice()),
                        ))
                    }
                    None => None,
                },
                _ => None,
            };
            if let Some(new) = new {
                self.out.extend_from_slice(&bytes[copied..operand.start]);
                self.out.extend_from_slice(&new);
                copied = operand.end;
            }
        }
        self.out.extend_from_slice(&bytes[copied..operator.end]);
        Ok(())
    }

    /// Text and its place in a line that is written again.
    fn in_line(&mut self, index: usize) -> Result<(), Refusal> {
        let word = self.content.word(index);
        match word {
            b"q" => self.save(),
            b"Q" => self.restore(false),
            b"cm" => {
                let [a, b, c, d, e, f] = self.content.numbers(index).ok_or(UNUSUAL)?;
                self.group = self.group.concat(Matrix { a, b, c, d, e, f });
            }
            b"BT" => {
                self.text_matrix = Matrix::IDENTITY;
                self.line_matrix = Matrix::IDENTITY;
            }
            b"ET" => {}
            b"Tf" => self.state.font = Some(Rc::new(self.selected_font(index)?)),
            b"Td" | b"TD" => {
                let [x, y] = self.content.numbers(index).ok_or(UNUSUAL)?;
                if word == b"TD" {
                    self.state.leading = -y;
                }
                self.next_line(x, y);
            }
            b"Tm" => {
                let [a, b, c, d, e, f] = self.content.numbers(index).ok_or(UNUSUAL)?;
                self.line_matrix = Matrix { a, b, c, d, e, f };
                self.text_matrix = self.line_matrix;
            }
            b"T*" => self.next_line(0.0, -self.state.leading),
            b"\"" => return Err(UNUSUAL),
            _ => {
                if word == b"'" {
                    self.next_line(0.0, -self.state.leading);
                }
                self.show(index)?;
            }
        }
        Ok(())
    }

    fn next_line(&mut self, x: f64, y: f64) {
        self.line_matrix = self.line_matrix.concat(Matrix::translation(x, y));
        self.text_matrix = self.line_matrix;
    }

    fn show(&mut self, index: usize) -> Result<(), Refusal> {
        let content = self.content;
        for operand in content.operands(index) {
            let selected = self.state.font.clone().ok_or(UNUSUAL)?;
            let step = selected.size * self.state.scale / 1000.0;
            if operand.kind == OperandKind::Number {
                let gap = number(content.token(operand)).ok_or(UNUSUAL)?;
                self.move_on(-gap * step);
                continue;
            }
            let text = string_bytes(content.token(operand));
            if text.is_empty() {
                continue;
            }
            if self.line.len() + text.len() > MAX_LETTERS {
                return Err(TOO_LONG);
            }
            let font = self.fonts.font_at(operand.start).ok_or(UNUSUAL)?;
            if step == 0.0 || !step.is_finite() {
                return Err(UNUSUAL);
            }
            let told = self.fonts.told(font).map(|_| font);
            for letter in self.fonts.letters(font, &text)? {
                let mut spacing = self.state.letter_spacing;
                if letter.is_space {
                    spacing += self.state.word_spacing;
                }
                let advance = letter.width * step + spacing * self.state.scale;
                self.line.push(Placed {
                    font: selected.clone(),
                    letter,
                    matrix: self.group.concat(self.text_matrix),
                    advance,
                    step,
                    text: self.open_text,
                    told,
                });
                self.move_on(advance);
            }
        }
        Ok(())
    }

    fn move_on(&mut self, distance: f64) {
        self.text_matrix = self.text_matrix.concat(Matrix::translation(distance, 0.0));
    }

    fn write_font(&mut self, font: Option<Rc<SelectedFont>>) {
        if let Some(font) = font
            && self.written_font.as_ref() != Some(&font)
        {
            self.out.push(b'\n');
            self.out.extend_from_slice(&font.name);
            self.out.push(b' ');
            self.out.extend_from_slice(&font.size_token);
            self.out.extend_from_slice(b" Tf\n");
            self.written_font = Some(font);
        }
    }

    /// Writes the letters that wait.
    fn write_line(&mut self) -> Result<(), Refusal> {
        if self.line.is_empty() {
            return Ok(());
        }
        // A text around letters cannot be written in two parts.
        let open = self.open_text;
        if open.is_some() && self.line.last().is_some_and(|last| last.text == open) {
            return Err(UNUSUAL);
        }
        let mut line = std::mem::take(&mut self.line);
        let texts = self.needed_texts(&mut line);
        self.out.extend_from_slice(b"\nBT\n");
        let mut rest = line.as_slice();
        while let [first, ..] = rest {
            let text = first.text;
            let count = rest.iter().take_while(|letter| letter.text == text).count();
            let (mut letters, after) = rest.split_at(count);
            if let Some(text) = text {
                let hex: String = texts[text]
                    .iter()
                    .map(|byte| format!("{byte:02X}"))
                    .collect();
                let start = format!("/Span <</ActualText <{hex}>>> BDC\n");
                self.out.extend_from_slice(start.as_bytes());
            }
            while !letters.is_empty() {
                let count = self.write_piece(letters)?;
                letters = &letters[count..];
            }
            if text.is_some() {
                self.out.extend_from_slice(b"EMC\n");
            }
            rest = after;
        }
        self.out.extend_from_slice(b"ET\n");
        if let Some(open) = open {
            self.texts.push(texts[open].clone());
            self.open_text = Some(0);
        }
        Ok(())
    }

    /// Takes the text off every single letter that has the same one in the new
    /// table, and gives one to letters that lost theirs with the old table.
    fn needed_texts(&mut self, line: &mut [Placed]) -> Vec<Vec<u8>> {
        let mut texts = std::mem::take(&mut self.texts);
        let mut counts: BTreeMap<usize, usize> = BTreeMap::new();
        for text in line.iter().filter_map(|letter| letter.text) {
            *counts.entry(text).or_default() += 1;
        }
        let single: BTreeSet<usize> = counts
            .into_iter()
            .filter_map(|(text, count)| (count == 1).then_some(text))
            .collect();
        for placed in line {
            let Some(told) = placed.told.and_then(|font| self.fonts.told(font)) else {
                continue;
            };
            let new = told.new.get(&placed.letter.code);
            match placed.text {
                Some(text) if single.contains(&text) => {
                    if text_of(&texts[text]).as_ref() == new {
                        placed.text = None;
                    }
                }
                Some(_) => {}
                None => {
                    let old = told.old.get(&placed.letter.code);
                    if let Some(old) = old.filter(|old| Some(*old) != new) {
                        let units = old.encode_utf16().flat_map(u16::to_be_bytes);
                        placed.text = Some(texts.len());
                        texts.push([0xFE, 0xFF].into_iter().chain(units).collect());
                    }
                }
            }
        }
        texts
    }

    /// Writes the letters from the first one on that follow each other, and
    /// returns how many these are.
    fn write_piece(&mut self, letters: &[Placed]) -> Result<usize, Refusal> {
        let first = &letters[0];
        let Matrix { a, b, c, d, e, f } = first.matrix;
        // Along the line, one unit of text space.
        let length = a.hypot(b);
        let grid = GRID / self.unit;
        if !(length > 0.0 && grid.is_finite() && first.matrix.is_finite()) {
            return Err(UNUSUAL);
        }
        let on_grid = |value: f64| (value / grid).round() * grid;
        let widest = WIDEST_GAP * first.font.size.abs();
        self.write_font(Some(first.font.clone()));
        for value in [a, b, c, d] {
            push_number(&mut self.out, value, 6);
        }
        push_number(&mut self.out, on_grid(e), 4);
        push_number(&mut self.out, on_grid(f), 4);
        self.out.extend_from_slice(b"Tm\n");

        // Strings, and the numbers between them.
        let mut items: Vec<u8> = Vec::new();
        let mut string: Vec<&[u8]> = Vec::new();
        let mut has_gaps = false;
        let mut pen = 0.0;
        let mut count = 0;
        for placed in letters {
            let matrix = placed.matrix;
            let (x, y) = (matrix.e - e, matrix.f - f);
            let along = (x * a + y * b) / length;
            let across = (y * a - x * b) / length;
            let turned = [matrix.a - a, matrix.b - b, matrix.c - c, matrix.d - d];
            let gap = match (along - pen * length).abs() * self.unit {
                small if small <= LEAST_GAP => 0.0,
                _ => on_grid(along) / length - pen,
            };
            let goes_on = placed.font == first.font
                && placed.step == first.step
                && turned.iter().all(|change| change.abs() <= length * 1e-6)
                && across.abs() <= grid
                && gap.abs() <= widest;
            if !goes_on {
                break;
            }
            let step = (-gap / placed.step).round();
            if step != 0.0 {
                items.extend(hex_string(string.drain(..)));
                push_number(&mut items, step, 0);
                has_gaps = true;
                pen -= step * placed.step;
            }
            string.push(&placed.letter.bytes);
            pen += placed.advance;
            count += 1;
        }
        // The first letter is always at the place itself.
        if count == 0 {
            return Err(UNUSUAL);
        }
        items.extend(hex_string(string.drain(..)));
        if has_gaps {
            self.out.push(b'[');
            self.out.extend(items);
            self.out.extend_from_slice(b"] TJ\n");
        } else {
            self.out.extend(items);
            self.out.extend_from_slice(b" Tj\n");
        }
        Ok(count)
    }
}

fn hex_string<'a>(codes: impl Iterator<Item = &'a [u8]>) -> Vec<u8> {
    let digit = |value: u8| b"0123456789ABCDEF"[usize::from(value)];
    let mut out = vec![b'<'];
    for byte in codes.flatten() {
        out.extend([digit(byte >> 4), digit(byte & 15)]);
    }
    out.push(b'>');
    out
}

/// A number and a space.
fn push_number(out: &mut Vec<u8>, value: f64, decimals: usize) {
    let text = format!("{value:.decimals$}");
    let text = match text.contains('.') {
        true => text.trim_end_matches('0').trim_end_matches('.'),
        false => &text,
    };
    out.extend_from_slice(if text == "-0" { b"0" } else { text.as_bytes() });
    out.push(b' ');
}
