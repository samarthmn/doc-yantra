//! Zone 1 — where the data of an inline picture in page content ends.
//!
//! `BI`, the entries, `ID`, the data, `EI`. The data can hold the letters `EI`
//! itself, and not every program puts white space before the real ones. So the
//! end comes from the size or the filter of the picture where they tell it.

use std::ops::Range;

use flate2::{Decompress, FlushDecompress, Status};

use crate::prune::{is_delimiter, is_space};

/// Bytes after `EI` that have to look like content when nothing else tells
/// where the data ends.
const CONTENT_AFTER: usize = 16;

/// How many bytes may be read and unpacked to find the ends of all pictures of
/// one stream: this many, and so many times the stream's size.
const LEAST_WORK: usize = 4 * 1024 * 1024;
const WORK_FACTOR: usize = 16;

/// Finds the ends of the pictures of one stream.
pub(crate) struct PictureEnds {
    work_left: usize,
}

impl PictureEnds {
    /// `length`: the size of the stream.
    pub(crate) fn new(length: usize) -> Self {
        Self {
            work_left: LEAST_WORK.saturating_add(length.saturating_mul(WORK_FACTOR)),
        }
    }

    /// Where `EI` is in `data`, which starts right after `ID`. `entries`: the
    /// bytes between `BI` and `ID`. `None` when the end is not clear.
    pub(crate) fn find(&mut self, entries: &[u8], data: &[u8]) -> Option<usize> {
        self.find_data(entries, data).map(|(_, marker)| marker)
    }

    /// The same, with the bytes that are the picture.
    pub(crate) fn find_data(
        &mut self,
        entries: &[u8],
        data: &[u8],
    ) -> Option<(Range<usize>, usize)> {
        let entries = Entries::read(entries);
        // One white space character belongs to `ID`; some programs write two.
        let starts: Vec<usize> = match data {
            [b'\r', b'\n', ..] => vec![1, 2],
            [first, ..] if is_space(*first) => vec![1],
            _ => vec![0],
        };
        let first = starts[0];
        starts
            .into_iter()
            .find_map(|start| {
                let end = start.checked_add(self.length(&entries, &data[start..])?)?;
                Some((start..end, end_marker(data, end)?))
            })
            .or_else(|| {
                let marker = search(data, entries.filter.is_some())?;
                Some((first.min(marker)..marker, marker))
            })
    }

    /// The length of the data, where the entries or the data tell it.
    fn length(&mut self, entries: &Entries<'_>, data: &[u8]) -> Option<usize> {
        match entries.filter {
            None => entries.plain_size().filter(|size| *size <= data.len()),
            Some(b"AHx" | b"ASCIIHexDecode" | b"A85" | b"ASCII85Decode") => {
                let marker: &[u8] = match entries.filter {
                    Some(b"AHx" | b"ASCIIHexDecode") => b">",
                    _ => b"~>",
                };
                let mut windows = data.windows(marker.len()).take(self.work_left);
                let end = windows.position(|window| window == marker);
                self.spend(end.unwrap_or(data.len()))?;
                Some(end? + marker.len())
            }
            Some(b"RL" | b"RunLengthDecode") => {
                let mut offset = 0;
                loop {
                    self.spend(1)?;
                    offset += match *data.get(offset)? {
                        128 => return Some(offset + 1),
                        count @ 0..128 => usize::from(count) + 2,
                        _ => 2,
                    };
                }
            }
            Some(b"Fl" | b"FlateDecode") => self.flate_length(data),
            Some(_) => None,
        }
    }

    fn spend(&mut self, work: usize) -> Option<()> {
        self.work_left = self.work_left.checked_sub(work)?;
        Some(())
    }

    fn flate_length(&mut self, data: &[u8]) -> Option<usize> {
        let mut unpacked = [0; 8192];
        let mut decoder = Decompress::new(true);
        loop {
            let read = usize::try_from(decoder.total_in()).ok()?;
            let written = decoder.total_out();
            let status = decoder
                .decompress(data.get(read..)?, &mut unpacked, FlushDecompress::None)
                .ok()?;
            let written = usize::try_from(decoder.total_out() - written).ok()?;
            self.spend(written)?;
            let end = usize::try_from(decoder.total_in()).ok()?;
            match status {
                Status::StreamEnd => return Some(end),
                _ if end == read && written == 0 => return None,
                _ => {}
            }
        }
    }
}

/// `EI` at `offset` or after white space there.
fn end_marker(data: &[u8], offset: usize) -> Option<usize> {
    let rest = data.get(offset..)?;
    let marker = offset + rest.iter().take_while(|byte| is_space(**byte)).count();
    is_marker(data, marker).then_some(marker)
}

fn is_marker(data: &[u8], offset: usize) -> bool {
    let ends = |byte: &u8| is_space(*byte) || is_delimiter(*byte);
    data.get(offset..offset + 2) == Some(b"EI") && data.get(offset + 2).is_none_or(ends)
}

/// The first `EI` with content behind it. Data without a filter can hold
/// anything, so there it also needs white space before it.
fn search(data: &[u8], has_filter: bool) -> Option<usize> {
    let is_content = |byte: &u8| matches!(byte, b' '..=b'~' | b'\t' | b'\r' | b'\n' | b'\x0C');
    let marker = (0..data.len().saturating_sub(1)).find(|offset| {
        is_marker(data, *offset)
            && data[offset + 2..]
                .iter()
                .take(CONTENT_AFTER)
                .all(is_content)
    })?;
    let is_clear = has_filter || marker == 0 || is_space(data[marker - 1]);
    is_clear.then_some(marker)
}

/// The entries that tell how long the data is.
#[derive(Default)]
struct Entries<'a> {
    /// The filter that was applied last.
    filter: Option<&'a [u8]>,
    width: Option<usize>,
    height: Option<usize>,
    bits: Option<usize>,
    colors: Option<&'a [u8]>,
    is_mask: bool,
}

impl<'a> Entries<'a> {
    fn read(entries: &'a [u8]) -> Self {
        let mut found = Self::default();
        let number = |word: &[u8]| std::str::from_utf8(word).ok()?.parse().ok();
        let mut key: &[u8] = b"";
        let mut depth = 0usize;
        let mut offset = 0;
        while let Some(byte) = entries.get(offset) {
            if is_space(*byte) || is_delimiter(*byte) && *byte != b'/' {
                match byte {
                    b'<' => depth += 1,
                    b'>' => depth = depth.saturating_sub(1),
                    _ => {}
                }
                offset += 1;
                continue;
            }
            let start = offset;
            offset += 1;
            while entries
                .get(offset)
                .is_some_and(|byte| !is_space(*byte) && !is_delimiter(*byte))
            {
                offset += 1;
            }
            // Dictionaries and strings are values of other entries.
            if depth > 0 {
                continue;
            }
            let word = &entries[start..offset];
            let name = word.strip_prefix(b"/");
            match key {
                b"F" | b"Filter" => found.filter = found.filter.or(name),
                b"CS" | b"ColorSpace" => found.colors = found.colors.or(name),
                b"W" | b"Width" => found.width = found.width.or(number(word)),
                b"H" | b"Height" => found.height = found.height.or(number(word)),
                b"BPC" | b"BitsPerComponent" => found.bits = found.bits.or(number(word)),
                b"IM" | b"ImageMask" => found.is_mask = word == b"true",
                _ => {
                    key = name.unwrap_or_default();
                    continue;
                }
            }
            key = b"";
        }
        found
    }

    /// The size of data without a filter.
    fn plain_size(&self) -> Option<usize> {
        let bits = match self.is_mask {
            true => 1,
            false => {
                let colors = match self.colors? {
                    b"G" | b"DeviceGray" | b"I" | b"Indexed" => 1,
                    b"RGB" | b"DeviceRGB" => 3,
                    b"CMYK" | b"DeviceCMYK" => 4,
                    _ => return None,
                };
                self.bits?.checked_mul(colors)?
            }
        };
        let row = self.width?.checked_mul(bits)?.div_ceil(8);
        row.checked_mul(self.height?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn end(entries: &str, data: &[u8]) -> Option<usize> {
        PictureEnds::new(data.len()).find(entries.as_bytes(), data)
    }

    #[test]
    fn the_size_or_the_filter_tells_the_end() {
        for entries in [
            "/W 4 /H 2 /BPC 8 /CS /G",
            "/W 32/H 2/IM true/D[1 0]",
            "/Width 8 /Height 8 /BitsPerComponent 1 /ColorSpace [/Indexed /DeviceRGB 1 <000000FFFFFF>]",
        ] {
            assert_eq!(end(entries, b" ab EI cdEI Q"), Some(9), "{entries}");
            assert_eq!(end(entries, b"\r\nab EI cd\nEI Q"), Some(11), "{entries}");
        }
        assert_eq!(end("/F /AHx /W 1 /H 1", b" 00>EI Q"), Some(4));
        assert_eq!(end("/F [/A85 /Fl]", b"\nzEI z~>\nEI Q"), Some(9));
        assert_eq!(
            end("/DP <</F /AHx /W 9>> /F /RL", b" \x01>>\x80EI"),
            Some(5)
        );
    }

    #[test]
    fn an_end_that_nothing_tells_needs_content_after_it() {
        let data = b" \x01 EI \x02\x03 EI Q";
        assert_eq!(end("/F /DCT", data), Some(9));
        assert_eq!(end("/F /DCT", b" \x01\xD9EI\nQ"), Some(3));
        assert_eq!(end("/CS /Cs1 /W 1 /H 1 /BPC 8", b" abcEI Q"), None);
        assert_eq!(end("/W 9 /H 9 /BPC 8 /CS /G", b" abc BT (x) Tj ET"), None);
    }

    #[test]
    fn unpacking_is_limited() {
        use std::io::Write;
        let mut packed =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        packed.write_all(&vec![0; 100_000]).expect("pack");
        let mut data = packed.finish().expect("pack");
        let length = data.len();
        data.extend_from_slice(b"EI Q");
        let mut ends = PictureEnds::new(0);
        for _ in 0..LEAST_WORK / 100_000 {
            assert_eq!(ends.length(&Entries::read(b"/F /Fl"), &data), Some(length));
        }
        assert_eq!(ends.length(&Entries::read(b"/F /Fl"), &data), None);
    }
}
