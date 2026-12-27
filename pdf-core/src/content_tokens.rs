//! Zone 1 — page content operator by operator, with the place of every token, so
//! that single strings and names can be replaced while all other bytes stay.

use crate::inline_image::PictureEnds;
use crate::prune::{is_delimiter, is_space};
use crate::redact_pure::{MAX_TJ_ITEMS, skip_hex_string, skip_literal_string};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OperandKind {
    Name,
    Number,
    Text,
    Other,
}

/// One operand and where it is in the content.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Operand {
    pub(crate) kind: OperandKind,
    pub(crate) start: usize,
    pub(crate) end: usize,
}

/// The content ends inside a string or a picture, or is far too complex.
pub(crate) struct BrokenContent;

/// Reads content operator by operator and knows where every token is, so that
/// single strings can be replaced while all other bytes stay as they are.
pub(crate) struct Operations<'a> {
    bytes: &'a [u8],
    pub(crate) offset: usize,
    /// Where the operator starts that [`Self::next`] returned last.
    pub(crate) word: usize,
    /// The operands of the operator that [`Self::next`] returned last. Array
    /// items are listed one by one.
    pub(crate) operands: Vec<Operand>,
    /// Where the entries of the last inline picture start.
    picture: usize,
    pictures: PictureEnds,
}

impl<'a> Operations<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            offset: 0,
            word: 0,
            operands: Vec::new(),
            picture: 0,
            pictures: PictureEnds::new(bytes.len()),
        }
    }

    pub(crate) fn next(&mut self) -> std::result::Result<Option<&'a [u8]>, BrokenContent> {
        self.operands.clear();
        while let Some(byte) = self.bytes.get(self.offset).copied() {
            let start = self.offset;
            let kind = match byte {
                b'%' => {
                    while !matches!(self.bytes.get(self.offset), None | Some(b'\r' | b'\n')) {
                        self.offset += 1;
                    }
                    continue;
                }
                b'(' => {
                    self.offset =
                        skip_literal_string(self.bytes, start, 0).map_err(|_| BrokenContent)?;
                    OperandKind::Text
                }
                b'<' | b'>' if self.bytes.get(start + 1) == Some(&byte) => {
                    // A dictionary opens or closes.
                    self.offset += 2;
                    continue;
                }
                b'<' => {
                    self.offset =
                        skip_hex_string(self.bytes, start, 0).map_err(|_| BrokenContent)?;
                    OperandKind::Text
                }
                b'/' => {
                    self.offset += 1;
                    self.skip_word();
                    OperandKind::Name
                }
                byte if is_space(byte) || is_delimiter(byte) => {
                    self.offset += 1;
                    continue;
                }
                _ => {
                    self.skip_word();
                    let word = &self.bytes[start..self.offset];
                    match word {
                        b"true" | b"false" | b"null" => OperandKind::Other,
                        [b'0'..=b'9' | b'+' | b'-' | b'.', ..] => OperandKind::Number,
                        _ => {
                            self.word = start;
                            match word {
                                b"BI" => self.picture = self.offset,
                                b"ID" => self.skip_inline_image(start)?,
                                _ => {}
                            }
                            return Ok(Some(word));
                        }
                    }
                }
            };
            if self.operands.len() >= MAX_TJ_ITEMS * 2 {
                return Err(BrokenContent);
            }
            self.operands.push(Operand {
                kind,
                start,
                end: self.offset,
            });
        }
        Ok(None)
    }

    fn skip_word(&mut self) {
        while self
            .bytes
            .get(self.offset)
            .is_some_and(|byte| !is_space(*byte) && !is_delimiter(*byte))
        {
            self.offset += 1;
        }
    }

    /// Goes on at the `EI` of an inline picture whose `ID` is at `end`.
    fn skip_inline_image(&mut self, end: usize) -> std::result::Result<(), BrokenContent> {
        let (entries, data) = (&self.bytes[self.picture..end], &self.bytes[self.offset..]);
        self.offset += self.pictures.find(entries, data).ok_or(BrokenContent)?;
        self.picture = self.offset;
        Ok(())
    }

    pub(crate) fn name(&self, operand: &Operand) -> Vec<u8> {
        let token = &self.bytes[operand.start + 1..operand.end];
        let mut name = Vec::with_capacity(token.len());
        let mut index = 0;
        while index < token.len() {
            if token[index] == b'#'
                && let Some([high, low]) = token.get(index + 1..index + 3)
                && let (Some(high), Some(low)) = (hex_digit(*high), hex_digit(*low))
            {
                name.push(high << 4 | low);
                index += 3;
                continue;
            }
            name.push(token[index]);
            index += 1;
        }
        name
    }

    /// The name operands, in order.
    pub(crate) fn names(&self) -> impl Iterator<Item = Vec<u8>> + '_ {
        self.operands
            .iter()
            .filter(|operand| operand.kind == OperandKind::Name)
            .map(|operand| self.name(operand))
    }

    pub(crate) fn last_name(&self) -> Option<Vec<u8>> {
        let last = self.operands.last()?;
        (last.kind == OperandKind::Name).then(|| self.name(last))
    }

    /// The operands as numbers; `None` when one of them is not a number.
    pub(crate) fn numbers<const N: usize>(&self) -> Option<[f64; N]> {
        let mut values = [0.0; N];
        if self.operands.len() != N {
            return None;
        }
        for (value, operand) in values.iter_mut().zip(&self.operands) {
            *value = std::str::from_utf8(&self.bytes[operand.start..operand.end])
                .ok()?
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite())?;
        }
        Some(values)
    }

    /// The text of a property list between the operands.
    pub(crate) fn actual_text(&self) -> Option<Vec<u8>> {
        self.operands.windows(2).find_map(|pair| {
            let is_text = pair[0].kind == OperandKind::Name
                && pair[1].kind == OperandKind::Text
                && self.name(&pair[0]) == b"ActualText";
            is_text.then(|| string_bytes(&self.bytes[pair[1].start..pair[1].end]))
        })
    }

    pub(crate) fn texts(&self) -> impl Iterator<Item = &Operand> {
        self.operands
            .iter()
            .filter(|operand| operand.kind == OperandKind::Text)
    }
}

fn hex_digit(byte: u8) -> Option<u8> {
    char::from(byte).to_digit(16).map(|digit| digit as u8)
}

pub(crate) fn is_show(operator: &[u8]) -> bool {
    matches!(operator, b"Tj" | b"TJ" | b"'" | b"\"")
}

/// The bytes a string token stands for.
pub(crate) fn string_bytes(token: &[u8]) -> Vec<u8> {
    if token.first() == Some(&b'<') {
        let digits: Vec<u8> = token.iter().filter_map(|byte| hex_digit(*byte)).collect();
        return digits
            .chunks(2)
            .map(|pair| pair[0] << 4 | pair.get(1).unwrap_or(&0))
            .collect();
    }
    let body = token
        .get(1..token.len().saturating_sub(1))
        .unwrap_or_default();
    let mut out = Vec::with_capacity(body.len());
    let mut index = 0;
    while let Some(byte) = body.get(index).copied() {
        index += 1;
        if byte == b'\r' {
            // Every line end inside a string counts as one line feed.
            index += usize::from(body.get(index) == Some(&b'\n'));
            out.push(b'\n');
            continue;
        }
        if byte != b'\\' {
            out.push(byte);
            continue;
        }
        let Some(escaped) = body.get(index).copied() else {
            break;
        };
        index += 1;
        match escaped {
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'b' => out.push(8),
            b'f' => out.push(12),
            b'\n' => {}
            b'\r' => index += usize::from(body.get(index) == Some(&b'\n')),
            b'0'..=b'7' => {
                let mut value = u32::from(escaped - b'0');
                for _ in 0..2 {
                    let Some(digit @ b'0'..=b'7') = body.get(index).copied() else {
                        break;
                    };
                    value = value * 8 + u32::from(digit - b'0');
                    index += 1;
                }
                out.push(value as u8);
            }
            other => out.push(other),
        }
    }
    out
}
