//! Zone 1 — Type 1 font programs cut down to the glyphs a document draws.
//!
//! [`Type1Font::reduce`] writes a new program with the asked glyphs in the
//! asked order. Every glyph is run once and written again operator by operator.
//! Shared parts are put in place of their calls, except the two uses that
//! viewers know by their form: flat curves (flex) and changes of hints within a
//! glyph. For those the program keeps the four usual parts and the changed
//! hints, numbered by first use. Names, keys and order are made new, so the
//! same glyphs always give the same bytes.
//!
//! Font programs are untrusted: nothing in them is run except the glyphs,
//! every read is bounded, and [`Work`] counts all steps.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use crate::prune::{is_delimiter, is_space};
use crate::redact_cff::glyph_name;
use crate::redact_glyph_names::{encoding_glyph_name, standard_code_string, standard_string};
use crate::redact_outline::{FontMatrix, Outline, Pen, USUAL_MATRIX, Work, join};
use crate::redact_truetype::{Reduced, Refusal};

const MALFORMED: Refusal = "its Type 1 program is damaged";
const TOO_COMPLEX: Refusal = "its Type 1 program is too complex";
const UNUSUAL: Refusal = "its Type 1 program has unusual parts";

/// Keys and factors of the encryption that every Type 1 font uses.
const PROGRAM_KEY: u16 = 55_665;
const GLYPH_KEY: u16 = 4_330;
/// Bytes in front of encrypted data that mean nothing.
const LEAD: usize = 4;

/// Longest glyph written.
const MAX_GLYPH_BYTES: usize = 65_535;
const MAX_OPERANDS: usize = 48;
const MAX_CALL_DEPTH: usize = 10;
/// Most glyphs or shared parts of a program.
const MAX_ENTRIES: usize = 65_535;
/// Most numbers of one hint list.
const MAX_HINT_VALUES: usize = 48;

/// Zones and stem widths for hinting. They belong to the whole font.
const HINT_KEYS: [&[u8]; 14] = [
    b"BlueValues",
    b"OtherBlues",
    b"FamilyBlues",
    b"FamilyOtherBlues",
    b"BlueScale",
    b"BlueShift",
    b"BlueFuzz",
    b"StdHW",
    b"StdVW",
    b"StemSnapH",
    b"StemSnapV",
    b"ForceBold",
    b"LanguageGroup",
    b"ExpansionFactor",
];

fn decrypt(data: &[u8], key: u16) -> Vec<u8> {
    let mut key = key;
    data.iter()
        .map(|byte| {
            let plain = byte ^ (key >> 8) as u8;
            key = next_key(key, *byte);
            plain
        })
        .collect()
}

/// The encrypted part can be written in hexadecimal digits. Then, and only
/// then, it starts with four of them.
fn without_hex(data: &[u8]) -> Cow<'_, [u8]> {
    let digit = |byte: &u8| char::from(*byte).to_digit(16).map(|digit| digit as u8);
    let is_hex = data.len() >= LEAD && data[..LEAD].iter().all(|byte| digit(byte).is_some());
    if !is_hex {
        return Cow::Borrowed(data);
    }
    let digits: Vec<u8> = data
        .iter()
        .filter(|byte| !is_space(**byte))
        .map_while(digit)
        .collect();
    let bytes = digits.chunks_exact(2).map(|pair| pair[0] << 4 | pair[1]);
    Cow::Owned(bytes.collect())
}

fn encrypt(data: &[u8], key: u16) -> Vec<u8> {
    let mut key = key;
    data.iter()
        .map(|byte| {
            let secret = byte ^ (key >> 8) as u8;
            key = next_key(key, secret);
            secret
        })
        .collect()
}

/// Encrypts data behind the usual bytes that mean nothing.
fn encrypt_with_lead(data: &[u8], key: u16) -> Vec<u8> {
    encrypt(&[&[0; LEAD], data].concat(), key)
}

fn next_key(key: u16, secret: u8) -> u16 {
    u16::from(secret)
        .wrapping_add(key)
        .wrapping_mul(52_845)
        .wrapping_add(22_719)
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Token<'a> {
    Name(&'a [u8]),
    /// A number, a word, a bracket or a brace.
    Word(&'a [u8]),
}

impl Token<'_> {
    fn number(self) -> Option<f64> {
        let Self::Word(word) = self else {
            return None;
        };
        let value: f64 = std::str::from_utf8(word).ok()?.parse().ok()?;
        value.is_finite().then_some(value)
    }

    fn whole(self) -> Option<usize> {
        let value = self.number()?;
        ((0.0..=1e9).contains(&value) && value.fract() == 0.0).then_some(value as usize)
    }
}

/// Reads the words of a PostScript file without running it.
struct Tokens<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> Tokens<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }

    fn next(&mut self) -> Option<Token<'a>> {
        loop {
            let start = self.offset;
            let byte = *self.data.get(start)?;
            self.offset += 1;
            match byte {
                b'%' => {
                    while !matches!(self.data.get(self.offset), None | Some(b'\r' | b'\n')) {
                        self.offset += 1;
                    }
                }
                b'(' => {
                    let mut depth = 1;
                    while depth > 0 {
                        match self.data.get(self.offset)? {
                            b'\\' => self.offset += 1,
                            b'(' => depth += 1,
                            b')' => depth -= 1,
                            _ => {}
                        }
                        self.offset += 1;
                    }
                }
                b'/' => {
                    self.skip_word();
                    return Some(Token::Name(&self.data[start + 1..self.offset]));
                }
                byte if is_space(byte) => {}
                byte if is_delimiter(byte) => {
                    return Some(Token::Word(&self.data[start..self.offset]));
                }
                _ => {
                    self.skip_word();
                    return Some(Token::Word(&self.data[start..self.offset]));
                }
            }
        }
    }

    fn skip_word(&mut self) {
        while self
            .data
            .get(self.offset)
            .is_some_and(|byte| !is_space(*byte) && !is_delimiter(*byte))
        {
            self.offset += 1;
        }
    }

    /// The next word without taking it.
    fn peek(&self) -> Option<Token<'a>> {
        Tokens {
            data: self.data,
            offset: self.offset,
        }
        .next()
    }

    /// `length`, the word that reads the data, one space, the data, and the
    /// words that store it.
    fn binary(&mut self) -> Option<&'a [u8]> {
        let length = self.next()?.whole()?;
        self.next()?;
        let start = self.offset + 1;
        let data = self.data.get(start..start.checked_add(length)?)?;
        self.offset = start + length;
        if self.next()? == Token::Word(b"noaccess") {
            self.next()?;
        }
        Some(data)
    }

    /// The numbers of a list in brackets or braces, a number, or a truth value
    /// as 0 or 1.
    fn values(&mut self) -> Option<Vec<f64>> {
        match self.next()? {
            Token::Word(b"[" | b"{") => {
                let mut values = Vec::new();
                loop {
                    match self.next()? {
                        Token::Word(b"]" | b"}") => return Some(values),
                        _ if values.len() >= MAX_HINT_VALUES => return None,
                        value => values.push(value.number()?),
                    }
                }
            }
            Token::Word(b"true") => Some(vec![1.0]),
            Token::Word(b"false") => Some(vec![0.0]),
            value => Some(vec![value.number()?]),
        }
    }
}

/// A Type 1 font program. Its glyphs have numbers in the order of the file.
pub(crate) struct Type1Font {
    matrix: FontMatrix,
    names: Vec<Vec<u8>>,
    glyphs: Vec<Vec<u8>>,
    subrs: BTreeMap<usize, Vec<u8>>,
    /// The glyph names that the program gives to one-byte codes itself.
    encoding: BTreeMap<u8, Vec<u8>>,
    /// By the place of their key in [`HINT_KEYS`].
    hints: BTreeMap<usize, Vec<f64>>,
}

/// The open part of a program and the encrypted one.
fn parts(program: &[u8]) -> Option<(&[u8], &[u8])> {
    const START: &[u8] = b"eexec";
    let mut words = program.windows(START.len());
    let end = words.position(|word| word == START)? + START.len();
    let lead = program[end..].iter().take_while(|byte| is_space(**byte));
    let start = end + lead.count();
    Some((&program[..end], &program[start..]))
}

/// The glyph names that a program itself gives to one-byte codes.
pub(crate) fn built_in_encoding(program: &[u8]) -> Option<BTreeMap<u8, Vec<u8>>> {
    let mut font = Type1Font::empty();
    font.read_open_part(parts(program)?.0)?;
    Some(font.encoding)
}

impl Type1Font {
    fn empty() -> Self {
        Self {
            matrix: USUAL_MATRIX,
            names: Vec::new(),
            glyphs: Vec::new(),
            subrs: BTreeMap::new(),
            encoding: BTreeMap::new(),
            hints: BTreeMap::new(),
        }
    }

    pub(crate) fn read(program: &[u8]) -> Result<Self, Refusal> {
        if !program.starts_with(b"%!") {
            return Err("its program is not a Type 1 font");
        }
        let (open, secret) = parts(program).ok_or(MALFORMED)?;
        let secret = decrypt(&without_hex(secret), PROGRAM_KEY);
        let mut font = Self::empty();
        font.read_open_part(open).ok_or(MALFORMED)?;
        font.read_secret_part(secret.get(LEAD..).ok_or(MALFORMED)?)?;
        if font.names.iter().collect::<BTreeSet<_>>().len() != font.names.len() {
            return Err(MALFORMED);
        }
        Ok(font)
    }

    fn read_open_part(&mut self, data: &[u8]) -> Option<()> {
        let mut tokens = Tokens::new(data);
        while let Some(token) = tokens.next() {
            match token {
                Token::Name(b"FontMatrix") => {
                    self.matrix = tokens.values()?.try_into().ok()?;
                }
                // Drawn as lines instead of areas.
                Token::Name(b"PaintType") if tokens.next()?.whole()? != 0 => return None,
                Token::Name(b"Encoding") => self.read_encoding(&mut tokens)?,
                _ => {}
            }
        }
        Some(())
    }

    fn read_encoding(&mut self, tokens: &mut Tokens<'_>) -> Option<()> {
        if tokens.peek()? == Token::Word(b"StandardEncoding") {
            let named = |code| {
                let name = encoding_glyph_name(b"StandardEncoding", code)?;
                Some((code, name.as_bytes().to_vec()))
            };
            self.encoding = (0..=255).filter_map(named).collect();
            return Some(());
        }
        // `256 array`, a loop that fills it, and `dup 65 /A put` for each code.
        tokens.next()?.whole()?;
        loop {
            match tokens.next()? {
                Token::Word(b"def") => return Some(()),
                Token::Word(b"dup") => {
                    let code = tokens.next()?.whole()?;
                    let Token::Name(name) = tokens.next()? else {
                        return None;
                    };
                    self.encoding
                        .insert(u8::try_from(code).ok()?, name.to_vec());
                }
                _ => {}
            }
        }
    }

    fn read_secret_part(&mut self, data: &[u8]) -> Result<(), Refusal> {
        let mut tokens = Tokens::new(data);
        // Bytes in front of every glyph; `None` when glyphs are not encrypted.
        let mut lead = Some(LEAD);
        let open = |data: &[u8], lead: Option<usize>| match lead {
            Some(lead) => decrypt(data, GLYPH_KEY).get(lead..).map(<[u8]>::to_vec),
            None => Some(data.to_vec()),
        };
        while let Some(token) = tokens.next() {
            let Token::Name(name) = token else {
                continue;
            };
            match name {
                b"lenIV" => {
                    let value = tokens.next().and_then(Token::number).ok_or(MALFORMED)?;
                    lead = match value {
                        -1.0 => None,
                        value if (0.0..=16.0).contains(&value) => Some(value as usize),
                        _ => return Err(UNUSUAL),
                    };
                }
                b"Subrs" => {
                    // The second one would be for other resolutions.
                    if !self.subrs.is_empty() {
                        return Err(UNUSUAL);
                    }
                    let mut read = || {
                        tokens.next()?.whole()?;
                        tokens.next()?;
                        while tokens.peek()? == Token::Word(b"dup") {
                            tokens.next()?;
                            let number = tokens.next()?.whole()?;
                            let data = open(tokens.binary()?, lead)?;
                            if number > MAX_ENTRIES || self.subrs.insert(number, data).is_some() {
                                return None;
                            }
                        }
                        Some(())
                    };
                    read().ok_or(MALFORMED)?;
                }
                b"CharStrings" => {
                    if !self.glyphs.is_empty() {
                        return Err(UNUSUAL);
                    }
                    let mut read = || {
                        while !matches!(tokens.peek()?, Token::Name(_)) {
                            if tokens.next()? == Token::Word(b"end") {
                                return None;
                            }
                        }
                        while let Token::Name(name) = tokens.next()? {
                            self.names.push(name.to_vec());
                            self.glyphs.push(open(tokens.binary()?, lead)?);
                            if self.glyphs.len() > MAX_ENTRIES {
                                return None;
                            }
                        }
                        Some(())
                    };
                    read().ok_or(MALFORMED)?;
                }
                _ => {
                    if let Some(key) = HINT_KEYS.iter().position(|key| *key == name) {
                        self.hints.insert(key, tokens.values().ok_or(MALFORMED)?);
                    }
                }
            }
        }
        if self.glyphs.is_empty() {
            return Err(MALFORMED);
        }
        Ok(())
    }

    /// Glyphs by name.
    pub(crate) fn names(&self) -> BTreeMap<&[u8], u16> {
        self.names.iter().map(Vec::as_slice).zip(0..).collect()
    }

    /// The glyph names that the program itself gives to one-byte codes.
    pub(crate) fn encoding(&self) -> BTreeMap<u8, &[u8]> {
        self.encoding
            .iter()
            .map(|(code, name)| (*code, name.as_slice()))
            .collect()
    }

    fn single_glyph(
        &self,
        glyph: u16,
        hints: &mut HintParts,
        work: &mut Work,
    ) -> Result<Glyph, Refusal> {
        let code = self.glyphs.get(usize::from(glyph)).ok_or(MALFORMED)?;
        let mut run = Run {
            font: self,
            hints,
            work,
            operands: Vec::with_capacity(MAX_OPERANDS),
            results: Vec::new(),
            start: None,
            pen: Pen::default(),
            flex: None,
            code: Vec::new(),
            use_hints: HintChange::None,
            accent: None,
            is_done: false,
        };
        run.run(code, 0)?;
        let (Some([left, width]), true) = (run.start, run.is_done) else {
            return Err(MALFORMED);
        };
        Ok(Glyph {
            code: run.code,
            left,
            width,
            outline: run.pen.outline,
            accent: run.accent,
        })
    }

    /// Runs a glyph. The outline of an accented one has the letters that it is
    /// made of.
    fn glyph(&self, glyph: u16, hints: &mut HintParts, work: &mut Work) -> Result<Glyph, Refusal> {
        let mut glyph = self.single_glyph(glyph, hints, work)?;
        let Some(accent) = &glyph.accent else {
            return Ok(glyph);
        };
        let (base, mark) = (
            self.accent_part(accent.base)?,
            self.accent_part(accent.mark)?,
        );
        let mut unused = HintParts::default();
        let base = self.single_glyph(base, &mut unused, work)?;
        let mark = self.single_glyph(mark, &mut unused, work)?;
        if base.accent.is_some() || mark.accent.is_some() {
            return Err(MALFORMED);
        }
        let [dx, dy] = accent.place;
        glyph.outline.add(&base.outline, 0.0, 0.0);
        let dx = glyph.left - accent.left + dx;
        glyph.outline.add(&mark.outline, dx, dy);
        Ok(glyph)
    }

    /// The glyph that `StandardEncoding` gives to a code.
    fn accent_part(&self, code: u8) -> Result<u16, Refusal> {
        let name = encoding_glyph_name(b"StandardEncoding", code).ok_or(MALFORMED)?;
        let glyph = self.names.iter().position(|own| own == name.as_bytes());
        let glyph = glyph.and_then(|glyph| u16::try_from(glyph).ok());
        glyph.ok_or(MALFORMED)
    }

    /// The box of a glyph that draws something, in thousandths of the text size.
    pub(crate) fn bounds(&self, glyph: u16, work: &mut Work) -> Option<[f64; 4]> {
        let glyph = self.glyph(glyph, &mut HintParts::default(), work).ok()?;
        glyph.outline.bounds(&self.matrix)
    }

    pub(crate) fn is_blank(&self, glyph: u16, work: &mut Work) -> Result<bool, Refusal> {
        let glyph = self.glyph(glyph, &mut HintParts::default(), work)?;
        Ok(glyph.outline.is_blank())
    }
}

// ---------------------------------------------------------------------------
// Running a glyph
// ---------------------------------------------------------------------------

/// A whole number, or one divided by another.
#[derive(Clone, Copy)]
struct Number {
    over: i32,
    under: Option<i32>,
}

impl Number {
    fn whole(value: i32) -> Self {
        Self {
            over: value,
            under: None,
        }
    }

    fn value(self) -> f64 {
        f64::from(self.over) / self.under.map_or(1.0, f64::from)
    }

    fn index(self) -> Option<usize> {
        match self.under {
            None => usize::try_from(self.over).ok(),
            Some(_) => None,
        }
    }
}

/// Letters that an accented glyph is made of, by their codes in
/// `StandardEncoding`.
struct Accent {
    left: f64,
    place: [f64; 2],
    base: u8,
    mark: u8,
}

struct Glyph {
    /// The glyph without calls.
    code: Vec<u8>,
    /// Where the outline starts.
    left: f64,
    width: f64,
    outline: Outline,
    accent: Option<Accent>,
}

/// The hints that glyphs change to, in the order of their first use.
#[derive(Default)]
struct HintParts {
    numbers: BTreeMap<Vec<u8>, usize>,
}

/// The first parts of a program: end, start and points of a flat curve, an
/// empty one, and the change of hints.
const USUAL_PARTS: [&[u8]; 5] = [
    // 3 0 callothersubr pop pop setcurrentpoint return
    &[142, 139, 12, 16, 12, 17, 12, 17, 12, 33, 11],
    // 0 1 callothersubr return
    &[139, 140, 12, 16, 11],
    // 0 2 callothersubr return
    &[139, 141, 12, 16, 11],
    // return
    &[11],
    // 1 3 callothersubr pop callsubr return
    &[140, 142, 12, 16, 12, 17, 10, 11],
];

impl HintParts {
    /// The number of the shared part with these hints.
    fn number(&mut self, hints: Vec<u8>) -> usize {
        let next = USUAL_PARTS.len() + self.numbers.len();
        *self.numbers.entry(hints).or_insert(next)
    }

    /// All shared parts of the new program.
    fn parts(&self) -> Vec<Vec<u8>> {
        let mut hints: Vec<(&usize, &Vec<u8>)> = self
            .numbers
            .iter()
            .map(|(hints, number)| (number, hints))
            .collect();
        hints.sort_unstable();
        let usual = USUAL_PARTS.iter().map(|part| part.to_vec());
        usual
            .chain(hints.into_iter().map(|(_, hints)| hints.clone()))
            .collect()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum HintChange {
    None,
    /// The next call is for a part with the new hints.
    Asked,
    /// The part is running.
    Running,
}

struct Run<'r> {
    font: &'r Type1Font,
    hints: &'r mut HintParts,
    work: &'r mut Work,
    operands: Vec<Number>,
    /// What `pop` gets back, last first.
    results: Vec<Number>,
    /// Left side and width.
    start: Option<[f64; 2]>,
    pen: Pen,
    /// The points of a flat curve that has started.
    flex: Option<Vec<[f64; 2]>>,
    code: Vec<u8>,
    use_hints: HintChange,
    accent: Option<Accent>,
    is_done: bool,
}

impl Run<'_> {
    fn run(&mut self, code: &[u8], depth: usize) -> Result<(), Refusal> {
        let mut offset = 0;
        while let Some(byte) = code.get(offset).copied() {
            self.work.step()?;
            offset += 1;
            let mut next = || {
                let byte = code.get(offset).copied().ok_or(MALFORMED);
                offset += 1;
                byte
            };
            let value = match byte {
                32..=246 => i32::from(byte) - 139,
                247..=250 => (i32::from(byte) - 247) * 256 + i32::from(next()?) + 108,
                251..=254 => -(i32::from(byte) - 251) * 256 - i32::from(next()?) - 108,
                255 => i32::from_be_bytes([next()?, next()?, next()?, next()?]),
                10 => {
                    self.call(depth)?;
                    if self.is_done {
                        return Ok(());
                    }
                    continue;
                }
                11 if depth > 0 => return Ok(()),
                12 => {
                    let second = next()?;
                    self.escape(second)?;
                    if self.is_done {
                        return Ok(());
                    }
                    continue;
                }
                _ => {
                    self.operator(byte)?;
                    if self.is_done {
                        return Ok(());
                    }
                    continue;
                }
            };
            self.push(Number::whole(value))?;
        }
        Ok(())
    }

    fn push(&mut self, number: Number) -> Result<(), Refusal> {
        if self.operands.len() >= MAX_OPERANDS {
            return Err(MALFORMED);
        }
        self.operands.push(number);
        Ok(())
    }

    fn pop_index(&mut self) -> Result<usize, Refusal> {
        let number = self.operands.pop().and_then(Number::index);
        number.ok_or(MALFORMED)
    }

    /// All operands, as numbers. They stay for [`Self::write`].
    fn values<const N: usize>(&self) -> Result<[f64; N], Refusal> {
        let mut values = [0.0; N];
        if self.operands.len() != N {
            return Err(MALFORMED);
        }
        for (value, number) in values.iter_mut().zip(&self.operands) {
            *value = number.value();
        }
        Ok(values)
    }

    /// Writes the operands and the operator, and forgets the operands.
    fn write(&mut self, operator: &[u8]) -> Result<(), Refusal> {
        for number in self.operands.drain(..) {
            put_number(&mut self.code, number.over);
            if let Some(under) = number.under {
                put_number(&mut self.code, under);
                self.code.extend([12, 12]);
            }
        }
        self.code.extend_from_slice(operator);
        if self.code.len() > MAX_GLYPH_BYTES {
            return Err(TOO_COMPLEX);
        }
        Ok(())
    }

    fn call(&mut self, depth: usize) -> Result<(), Refusal> {
        let number = self.pop_index()?;
        let part = self.font.subrs.get(&number).ok_or(MALFORMED)?;
        if depth >= MAX_CALL_DEPTH {
            return Err(TOO_COMPLEX);
        }
        if self.use_hints != HintChange::Asked {
            return self.run(part, depth + 1);
        }
        self.use_hints = HintChange::Running;
        let before = std::mem::take(&mut self.code);
        self.run(part, depth + 1)?;
        if self.is_done || !self.operands.is_empty() {
            return Err(MALFORMED);
        }
        self.use_hints = HintChange::None;
        let mut hints = std::mem::replace(&mut self.code, before);
        hints.push(11);
        let number = self.hints.number(hints);
        self.push(Number::whole(number as i32))?;
        self.push(Number::whole(4))?;
        self.write(&[10])
    }

    fn escape(&mut self, operator: u8) -> Result<(), Refusal> {
        match operator {
            // Three stems at once, and an old hint without operands.
            0..=2 => {
                if self.operands.len() != if operator == 0 { 0 } else { 6 } {
                    return Err(MALFORMED);
                }
                self.write(&[12, operator])
            }
            6 => {
                let [left, dx, dy, base, mark] = self.values()?;
                let code = |value: f64| {
                    let is_code = (0.0..=255.0).contains(&value) && value.fract() == 0.0;
                    is_code.then_some(value as u8).ok_or(MALFORMED)
                };
                self.accent = Some(Accent {
                    left,
                    place: [dx, dy],
                    base: code(base)?,
                    mark: code(mark)?,
                });
                self.end(&[12, 6])
            }
            7 => {
                let [left, bottom, width, _] = self.values()?;
                self.begin(left, bottom, width)?;
                self.write(&[12, 7])
            }
            12 => {
                let (Some(under), Some(over)) = (self.operands.pop(), self.operands.pop()) else {
                    return Err(MALFORMED);
                };
                if over.under.is_some() || under.under.is_some() || under.over == 0 {
                    return Err(UNUSUAL);
                }
                self.push(Number {
                    over: over.over,
                    under: Some(under.over),
                })
            }
            16 => self.call_other(),
            17 => {
                let result = self.results.pop().ok_or(MALFORMED)?;
                self.push(result)
            }
            // Only the end of a flat curve sets the point, to where it is.
            33 => {
                let to: [f64; 2] = self.values()?;
                if to != self.pen.at {
                    return Err(MALFORMED);
                }
                self.operands.clear();
                Ok(())
            }
            _ => Err(UNUSUAL),
        }
    }

    /// Calls one of the parts that a viewer has itself.
    fn call_other(&mut self) -> Result<(), Refusal> {
        let number = self.pop_index()?;
        let count = self.pop_index()?;
        let first = self.operands.len().checked_sub(count).ok_or(MALFORMED)?;
        match (number, count) {
            // The start of a flat curve.
            (1, 0) if self.flex.is_none() && first == 0 => {
                self.start_drawing()?;
                self.flex = Some(Vec::with_capacity(7));
                self.push(Number::whole(1))?;
                self.write(&[10])
            }
            // A point of it is reached.
            (2, 0) if first == 0 => {
                let points = self.flex.as_mut().ok_or(MALFORMED)?;
                if points.len() >= 7 {
                    return Err(MALFORMED);
                }
                points.push(self.pen.at);
                self.push(Number::whole(2))?;
                self.write(&[10])
            }
            // The end: the first point only says how flat it is.
            (0, 3) if first == 0 => {
                let points = self.flex.take().unwrap_or_default();
                let [_, a, b, c, d, e, f] = points[..] else {
                    return Err(MALFORMED);
                };
                self.pen.outline.curve_to([a, b, c]);
                self.pen.outline.curve_to([d, e, f]);
                self.results = vec![self.operands[2], self.operands[1]];
                self.push(Number::whole(0))?;
                self.write(&[10])
            }
            (3, 1) if self.use_hints == HintChange::None && self.flex.is_none() && first == 0 => {
                self.use_hints = HintChange::Asked;
                self.results = self.operands.drain(..).collect();
                Ok(())
            }
            // Hints that viewers do not use.
            (12 | 13, _) if first == 0 => {
                self.operands.clear();
                Ok(())
            }
            _ => Err(UNUSUAL),
        }
    }

    fn begin(&mut self, left: f64, bottom: f64, width: f64) -> Result<(), Refusal> {
        if self.start.is_some() {
            return Err(MALFORMED);
        }
        self.start = Some([left, width]);
        self.pen.at = [left, bottom];
        Ok(())
    }

    fn end(&mut self, operator: &[u8]) -> Result<(), Refusal> {
        self.start_drawing()?;
        if self.flex.is_some() {
            return Err(MALFORMED);
        }
        self.is_done = true;
        self.write(operator)
    }

    /// Drawing needs a start, and has no place in a change of hints.
    fn start_drawing(&self) -> Result<(), Refusal> {
        if self.start.is_none() || self.use_hints != HintChange::None {
            return Err(MALFORMED);
        }
        Ok(())
    }

    fn operator(&mut self, operator: u8) -> Result<(), Refusal> {
        match operator {
            1 | 3 => {
                self.values::<2>()?;
                return self.write(&[operator]);
            }
            13 => {
                let [left, width] = self.values()?;
                self.begin(left, 0.0, width)?;
                return self.write(&[13]);
            }
            14 => {
                self.values::<0>()?;
                return self.end(&[14]);
            }
            _ => self.start_drawing()?,
        }
        if let 4 | 21 | 22 = operator {
            let [dx, dy] = match operator {
                4 => [0.0, self.values::<1>()?[0]],
                22 => [self.values::<1>()?[0], 0.0],
                _ => self.values()?,
            };
            if self.flex.is_some() {
                self.pen.skip(dx, dy);
            } else {
                self.pen.move_by(dx, dy);
            }
            return self.write(&[operator]);
        }
        if self.flex.is_some() || !self.pen.has_started() {
            return Err(MALFORMED);
        }
        match operator {
            5 => {
                let [dx, dy] = self.values()?;
                self.pen.line_by(dx, dy);
            }
            6 => self.pen.line_by(self.values::<1>()?[0], 0.0),
            7 => self.pen.line_by(0.0, self.values::<1>()?[0]),
            8 => self.pen.curve_by(self.values()?),
            9 => {
                self.values::<0>()?;
            }
            30 => {
                let [y1, x2, y2, x3] = self.values()?;
                self.pen.curve_by([0.0, y1, x2, y2, x3, 0.0]);
            }
            31 => {
                let [x1, x2, y2, y3] = self.values()?;
                self.pen.curve_by([x1, 0.0, x2, y2, 0.0, y3]);
            }
            _ => return Err(UNUSUAL),
        }
        self.write(&[operator])
    }
}

fn put_number(out: &mut Vec<u8>, value: i32) {
    match value {
        -107..=107 => out.push((value + 139) as u8),
        108..=1131 => {
            let rest = value - 108;
            out.extend([(rest / 256 + 247) as u8, (rest % 256) as u8]);
        }
        -1131..=-108 => {
            let rest = -value - 108;
            out.extend([(rest / 256 + 251) as u8, (rest % 256) as u8]);
        }
        _ => {
            out.push(255);
            out.extend(value.to_be_bytes());
        }
    }
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// A name that needs no quoting in PostScript.
fn plain_font_name(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '_' | '.'))
        .take(100)
        .collect()
}

fn list(values: &[f64]) -> String {
    let values: Vec<String> = values.iter().map(f64::to_string).collect();
    values.join(" ")
}

/// `length`, the data and the word that stores it.
fn put_binary(out: &mut Vec<u8>, code: &[u8], store: &str) {
    let code = encrypt_with_lead(code, GLYPH_KEY);
    out.extend(format!(" {} RD ", code.len()).bytes());
    out.extend_from_slice(&code);
    out.extend(format!(" {store}\n").bytes());
}

impl Type1Font {
    /// A new program that holds the glyphs under the names that [`glyph_name`]
    /// makes of `codes`, in this order; `codes` also lead to them. The letters
    /// that accented glyphs are made of follow under their usual names.
    pub(crate) fn reduce(
        &self,
        name: &str,
        glyphs: &[u16],
        codes: &[u8],
    ) -> Result<Type1Program, Refusal> {
        let mut work = Work::default();
        let mut hints = HintParts::default();
        let mut accent_parts = BTreeSet::new();
        let mut bounds: Option<[f64; 4]> = None;
        // Width zero, and nothing to draw.
        let mut new = vec![(".notdef".to_string(), vec![139, 139, 13, 14])];
        for (glyph, code) in glyphs.iter().zip(codes) {
            let run = self.glyph(*glyph, &mut hints, &mut work)?;
            if let Some(own) = run.outline.bounds(&self.matrix) {
                bounds = Some(bounds.map_or(own, |all| join(all, own)));
            }
            if let Some(accent) = run.accent {
                accent_parts.extend([accent.base, accent.mark]);
            }
            new.push((glyph_name(*code), run.code));
        }
        for code in accent_parts {
            let name = standard_code_string(code).and_then(standard_string);
            let glyph = self.accent_part(code)?;
            let glyph = self.single_glyph(glyph, &mut hints, &mut work)?;
            new.push((name.ok_or(MALFORMED)?.to_string(), glyph.code));
        }
        let bounds = bounds.unwrap_or_default();
        let (data, lengths) = self.write(name, codes, &new, &hints.parts(), bounds);

        // Read the new program back and compare every drawn glyph.
        let written = Self::read(&data)?;
        for (number, glyph) in (1..).zip(glyphs) {
            let mut unused = HintParts::default();
            let old = self.glyph(*glyph, &mut unused, &mut work)?;
            let new = written.glyph(number, &mut unused, &mut work)?;
            if old.outline != new.outline || old.width != new.width {
                return Err("a glyph changed when its program was reduced");
            }
        }
        Ok(Type1Program {
            lengths,
            reduced: Reduced {
                program: data,
                bbox: bounds,
                declared: None,
                points: work.done(),
            },
        })
    }

    /// The program, and the lengths of its open and its encrypted part.
    fn write(
        &self,
        name: &str,
        codes: &[u8],
        glyphs: &[(String, Vec<u8>)],
        parts: &[Vec<u8>],
        bounds: [f64; 4],
    ) -> (Vec<u8>, [usize; 2]) {
        let name = plain_font_name(name);
        let unit = self.matrix[3].abs().max(1e-9) * 1000.0;
        let [left, bottom, right, top] = bounds.map(|value| value / unit);
        let bounds = [left.floor(), bottom.floor(), right.ceil(), top.ceil()];
        let mut out = format!(
            "%!PS-AdobeFont-1.0: {name}\n11 dict begin\n/FontName /{name} def\n\
             /FontType 1 def\n/PaintType 0 def\n/FontMatrix [{}] readonly def\n\
             /FontBBox {{{}}} readonly def\n/Encoding 256 array\n\
             0 1 255 {{1 index exch /.notdef put}} for\n",
            list(&self.matrix),
            list(&bounds),
        );
        for code in codes {
            out.push_str(&format!("dup {code} /{} put\n", glyph_name(*code)));
        }
        out.push_str("readonly def\ncurrentdict end\ncurrentfile eexec\n");
        let mut out = out.into_bytes();
        let open = out.len();

        let mut secret = String::from(
            "dup /Private 24 dict dup begin\n\
             /RD {string currentfile exch readstring pop} executeonly def\n\
             /ND {noaccess def} executeonly def\n/NP {noaccess put} executeonly def\n",
        );
        for (key, values) in &self.hints {
            let key = String::from_utf8_lossy(HINT_KEYS[*key]);
            let values = match key.as_ref() {
                "ForceBold" => (values.first() == Some(&1.0)).to_string(),
                "BlueScale" | "BlueShift" | "BlueFuzz" | "LanguageGroup" | "ExpansionFactor" => {
                    list(values)
                }
                _ => format!("[{}]", list(values)),
            };
            secret.push_str(&format!("/{key} {values} def\n"));
        }
        secret.push_str(&format!(
            "/MinFeature {{16 16}} def\n/password 5839 def\n/OtherSubrs [{{}}{{}}{{}}{{}}] def\n\
             /Subrs {} array\n",
            parts.len()
        ));
        let mut secret = secret.into_bytes();
        for (number, part) in parts.iter().enumerate() {
            secret.extend(format!("dup {number}").bytes());
            put_binary(&mut secret, part, "NP");
        }
        secret
            .extend(format!("ND\n2 index /CharStrings {} dict dup begin\n", glyphs.len()).bytes());
        for (name, code) in glyphs {
            secret.extend(format!("/{name}").bytes());
            put_binary(&mut secret, code, "ND");
        }
        secret.extend_from_slice(
            b"end\nend\nreadonly put\nnoaccess put\ndup /FontName get exch definefont pop\n\
              mark currentfile closefile\n",
        );
        out.extend(encrypt_with_lead(&secret, PROGRAM_KEY));
        let lengths = [open, out.len() - open];
        (out, lengths)
    }
}

/// A reduced program, and the lengths of its open and its encrypted part.
pub(crate) struct Type1Program {
    pub(crate) reduced: Reduced,
    pub(crate) lengths: [usize; 2],
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::redact_outline::Segment;

    /// Operands and operators as text; `x` starts bytes in hexadecimal form.
    fn code(text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for word in text.split_ascii_whitespace() {
            if let Some(byte) = word.strip_prefix('x') {
                out.push(u8::from_str_radix(byte, 16).expect("a byte"));
            } else {
                put_number(&mut out, word.parse().expect("a number"));
            }
        }
        out
    }

    /// Shared parts: the usual four, a change of hints, two sets of hints, and
    /// a part of a letter.
    const SUBRS: [&str; 8] = [
        "3 0 x0C x10 x0C x11 x0C x11 x0C x21 x0B",
        "0 1 x0C x10 x0B",
        "0 2 x0C x10 x0B",
        "x0B",
        "1 3 x0C x10 x0C x11 x0A x0B",
        "0 20 x01 300 20 x01 x0B",
        "5 30 x03 x0B",
        "100 x06 200 x07 -100 x06 x0B",
    ];

    const GLYPHS: [(&str, &str); 7] = [
        (".notdef", "0 250 x0D x0E"),
        // Part of a letter that others do not use.
        (
            "Z",
            "10 700 x0D 0 0 x15 7 x0A x09 6 4 x0A 30 x16 40 x07 9 x06 x09 x0E",
        ),
        // Stems, a shared part, changes of hints, a division.
        (
            "A",
            "50 600 x0D 0 20 x01 10 20 x15 7 x0A x09 6 4 x0A 30 x16 7 x0A x09 5 4 x0A \
             1 3 x0C x0C 5 x15 7 x0A x09 x0E",
        ),
        // A flat curve, and curves in their short forms.
        (
            "B",
            "0 500 x0D 100 100 x15 1 x0A 50 10 x15 2 x0A -40 -10 x15 2 x0A 20 5 x15 2 x0A \
             20 5 x15 2 x0A 20 0 x15 2 x0A 20 -5 x15 2 x0A 10 -5 x15 2 x0A 50 200 100 0 x0A \
             1 2 3 4 x1E 1 2 3 4 x1F 1 2 3 4 5 6 x08 x09 x0E",
        ),
        ("e", "20 400 x0D 6 4 x0A 5 x04 100 x06 200 x07 x09 x0E"),
        ("acute", "30 300 x0D 400 x04 50 x06 60 x07 x09 x0E"),
        // `e` is 101 and `acute` is 194 in the standard encoding.
        ("eacute", "20 400 x0D 30 70 15 101 194 x0C x06"),
    ];

    /// A program as other tools write it. `lead`: bytes in front of every
    /// glyph, or -1 when glyphs are not encrypted.
    fn made(subrs: &[&str], glyphs: &[(&str, &str)], lead: i32, hex: bool) -> Vec<u8> {
        let mut out = b"%!PS-AdobeFont-1.0: MadeUp\n%%Creator: (nobody\n10 dict begin\n\
            /FontInfo 2 dict dup begin /Notice (Drawn \\) by (nobody)) def end def\n\
            /FontName /MadeUp def /PaintType 0 def /FontType 1 def\n\
            /FontMatrix[0.001 0 0 0.001 0 0]readonly def /UniqueID 5012345 def\n\
            /Encoding 256 array 0 1 255 {1 index exch /.notdef put} for\n\
            dup 65/A put dup 66 /B put dup 90 /Z put dup 8 /eacute put\nreadonly def\n\
            currentdict end\ncurrentfile eexec\n"
            .to_vec();
        let mut secret = b"dup/Private 9 dict dup begin /RD{string currentfile exch readstring \
            pop}executeonly def /ND{noaccess def}executeonly def /BlueValues[-10 0 500 510]def \
            /StdVW [ 80 ] def /ForceBold false def /BlueScale .0454 def /UniqueID 5012345 def "
            .to_vec();
        if lead != 4 {
            secret.extend(format!("/lenIV {lead} def ").bytes());
        }
        let put = |out: &mut Vec<u8>, text: &str| {
            let data = match usize::try_from(lead) {
                Ok(lead) => encrypt(&[vec![7; lead], code(text)].concat(), GLYPH_KEY),
                Err(_) => code(text),
            };
            out.extend(format!(" {} RD ", data.len()).bytes());
            out.extend(data);
        };
        secret.extend(format!("/Subrs {} array\n", subrs.len()).bytes());
        for (number, part) in subrs.iter().enumerate() {
            secret.extend(format!("dup {number}").bytes());
            put(&mut secret, part);
            secret.extend_from_slice(b" noaccess put\n");
        }
        secret.extend(format!("ND 2 index /CharStrings {} dict dup begin\n", glyphs.len()).bytes());
        for (name, glyph) in glyphs {
            secret.extend(format!("/{name}").bytes());
            put(&mut secret, glyph);
            secret.extend_from_slice(b" ND\n");
        }
        secret.extend_from_slice(b"end end readonly put noaccess put mark currentfile closefile\n");
        let secret = encrypt_with_lead(&secret, PROGRAM_KEY);
        if hex {
            for line in secret.chunks(32) {
                let line: String = line.iter().map(|byte| format!("{byte:02x}")).collect();
                out.extend(line.bytes().chain([b'\n']));
            }
        } else {
            out.extend(secret);
        }
        for _ in 0..8 {
            out.extend_from_slice(&[b'0'; 64]);
            out.push(b'\n');
        }
        out.extend_from_slice(b"cleartomark\n");
        out
    }

    fn outline(font: &Type1Font, name: &str) -> Outline {
        let glyph = font.names()[name.as_bytes()];
        let run = font.glyph(glyph, &mut HintParts::default(), &mut Work::default());
        run.expect("run a glyph").outline
    }

    #[test]
    fn all_ways_to_store_a_program_are_read() {
        for (lead, hex) in [(4, false), (4, true), (0, false), (-1, false), (1, true)] {
            let font = Type1Font::read(&made(&SUBRS, &GLYPHS, lead, hex)).expect("read the font");
            assert_eq!(font.names().len(), GLYPHS.len());
            assert_eq!(font.subrs.len(), SUBRS.len());
            assert_eq!(font.encoding()[&8], b"eacute");
            assert_eq!(font.hints.len(), 4);
            assert_eq!(outline(&font, "A").0.len(), 12);
        }
    }

    #[test]
    fn glyphs_are_run_as_the_format_says() {
        let font = Type1Font::read(&made(&SUBRS, &GLYPHS, 4, false)).expect("read the font");
        // The move of a third, after two boxes.
        let Segment::Move([x, y]) = outline(&font, "A").0[8] else {
            panic!("no move");
        };
        assert!((x - (50.0 + 10.0 + 30.0 + 1.0 / 3.0)).abs() < 1e-9 && y == 425.0);
        let flat = outline(&font, "B");
        assert_eq!(
            flat.0[1..3],
            [
                Segment::Curve([[110.0, 100.0], [130.0, 105.0], [150.0, 110.0]]),
                Segment::Curve([[170.0, 110.0], [190.0, 105.0], [200.0, 100.0]]),
            ]
        );
        assert_eq!(flat.0.len(), 6);
        // The accent stands 70 to the right of where the letter starts, less
        // its own side of 30.
        let accented = outline(&font, "eacute");
        assert_eq!(accented.0[0], Segment::Move([20.0, 5.0]));
        assert_eq!(
            accented.0[3],
            Segment::Move([20.0 - 30.0 + 70.0 + 30.0, 415.0])
        );
    }

    #[test]
    fn a_reduced_program_holds_what_its_glyphs_need_only() {
        let font = Type1Font::read(&made(&SUBRS, &GLYPHS, 4, false)).expect("read the font");
        let names = font.names();
        let numbers = ["eacute", "B", "A"].map(|name| names[name.as_bytes()]);
        let new = font
            .reduce("AAAAAA+Made Up)", &numbers, &[1, 2, 33])
            .expect("reduce");
        let program = &new.reduced.program;
        assert_eq!(new.lengths[0] + new.lengths[1], program.len());
        assert!(program[..new.lengths[0]].ends_with(b"currentfile eexec\n"));
        let open = String::from_utf8_lossy(&program[..new.lengths[0]]);
        assert!(open.contains("/FontName /AAAAAA+MadeUp def"), "{open}");
        assert!(!open.contains("nobody") && !open.contains("5012345"));

        let read = Type1Font::read(program).expect("read the new font");
        let found: Vec<&[u8]> = read.names.iter().map(Vec::as_slice).collect();
        let expected: [&[u8]; 6] = [b".notdef", b"g1", b"g2", b"g33", b"acute", b"e"];
        let mut sorted = found.clone();
        sorted[4..].sort_unstable();
        assert_eq!(sorted, expected);
        assert_eq!(read.encoding()[&33], b"g33");
        assert_eq!(read.hints, font.hints);
        for (old, new) in [("eacute", "g1"), ("B", "g2"), ("A", "g33"), ("e", "e")] {
            assert_eq!(outline(&font, old), outline(&read, new), "{old}");
        }
        // The usual parts and two sets of hints, in the order of their use.
        let parts: Vec<Vec<u8>> = read.subrs.values().cloned().collect();
        let mut expected: Vec<Vec<u8>> = USUAL_PARTS.iter().map(|part| part.to_vec()).collect();
        expected.extend([code(SUBRS[6]), code(SUBRS[5])]);
        assert_eq!(parts, expected);
        assert_eq!(USUAL_PARTS[4], code(SUBRS[4]));

        // The order in the file and the letters that are left out do not count.
        let mut other = GLYPHS;
        other[1] = ("X", "0 300 x0D 5 4 x0A x0E");
        other.swap(2, 5);
        let other = Type1Font::read(&made(&SUBRS, &other, 0, true)).expect("read the font");
        let names = other.names();
        let numbers = ["eacute", "B", "A"].map(|name| names[name.as_bytes()]);
        let other = other.reduce("AAAAAA+Made Up)", &numbers, &[1, 2, 33]);
        assert!(other.expect("reduce").reduced.program == *program);
    }

    #[test]
    fn unusual_and_damaged_programs_are_refused() {
        let refusal = |subrs: &[&str], glyph: &str| {
            let glyphs = [(".notdef", "0 0 x0D x0E"), ("A", glyph)];
            let font = Type1Font::read(&made(subrs, &glyphs, 4, false)).expect("read the font");
            font.reduce("New", &[1], &[1]).err()
        };
        assert_eq!(refusal(&SUBRS, "0 500 x0D 10 x16 5 x06 x09 x0E"), None);
        for (glyph, why) in [
            // No start, no end, no such part, too few operands, a letter that
            // is not there.
            ("10 x16 5 x06 x09 x0E", MALFORMED),
            ("0 500 x0D 10 x16 5 x06 x09", MALFORMED),
            ("0 500 x0D 99 x0A x0E", MALFORMED),
            ("0 500 x0D 5 x15 x0E", MALFORMED),
            ("0 500 x0D 0 70 15 101 194 x0C x06", MALFORMED),
            // Hints that draw, an unfinished flat curve, a wrong end of one.
            ("0 500 x0D 7 4 x0A x0E", MALFORMED),
            ("0 500 x0D 1 x0A 5 5 x15 2 x0A x0E", MALFORMED),
            ("0 500 x0D 5 5 x0C x21 x0E", MALFORMED),
            ("0 500 x0D x0C x11 x0E", MALFORMED),
            // Parts for fonts with several masters.
            ("0 500 x0D 1 2 2 14 x0C x10 x0E", UNUSUAL),
            ("0 500 x0D 1 0 x0C x0C x06 x0E", UNUSUAL),
        ] {
            assert_eq!(refusal(&SUBRS, glyph), Some(why), "{glyph}");
        }
        // Every part calls the next one 50 times.
        let calls: Vec<String> = (1..10)
            .map(|next| format!("{next} x0A ").repeat(50) + "x0B")
            .collect();
        let mut calls: Vec<&str> = calls.iter().map(String::as_str).collect();
        calls.push("x0B");
        let why = refusal(&calls, "0 500 x0D 0 x0A x0E");
        assert_eq!(why, Some("its program is too complex"));
        let itself = refusal(&["0 x0A x0B"], "0 500 x0D 0 x0A x0E");
        assert_eq!(itself, Some(TOO_COMPLEX));
    }

    #[test]
    fn damage_never_panics() {
        let mut random = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = |below: usize| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            (random % below as u64) as usize
        };
        let whole = made(&SUBRS, &GLYPHS, -1, false);
        let open = parts(&whole).expect("the parts").0.len() + 1;
        let secret = decrypt(&whole[open..], PROGRAM_KEY);
        let (mut read, mut reduced) = (0, 0);
        for round in 0..20_000 {
            // Damage in the open text, and in the encrypted part before it is
            // encrypted, so that it reaches the glyphs.
            let mut text = whole[..open].to_vec();
            let mut inner = secret[LEAD..].to_vec();
            for _ in 0..1 + round % 3 {
                let place = next(inner.len());
                inner[place] = next(256) as u8;
                if round % 4 == 0 {
                    let place = next(text.len());
                    text[place] = next(256) as u8;
                }
            }
            if round % 50 == 0 {
                inner.truncate(next(inner.len()));
            }
            text.extend(encrypt_with_lead(&inner, PROGRAM_KEY));
            let Ok(font) = Type1Font::read(&text) else {
                continue;
            };
            read += 1;
            let glyphs: Vec<u16> = font.names().into_values().collect();
            let codes: Vec<u8> = (0..glyphs.len()).map(|code| code as u8).collect();
            reduced += usize::from(font.reduce("New", &glyphs, &codes).is_ok());
        }
        assert!(read > 5_000 && reduced > 1_000, "{read} {reduced}");
        assert!(reduced < read);
    }
}
