//! Byte offsets to editor positions and back.
//!
//! The graph speaks bytes. An editor speaks lines and columns, and a web editor counts its columns
//! in UTF-16 code units. [`LineIndex`] converts between them without keeping the text: it records
//! where each line starts and ends and where every non-ASCII character sits, which is all a column
//! conversion needs.

use serde::{Deserialize, Serialize};
use workcell_source_code_graph::ByteSpan;

const LINE_FEED: u8 = b'\n';
const CARRIAGE_RETURN: u8 = b'\r';
const SURROGATE_PAIR_UTF8_LEN: usize = 4;

/// The unit a [`Position::character`] counts.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PositionEncoding {
    /// Bytes, for agents and anything that indexes the UTF-8 text directly.
    Utf8,
    /// UTF-16 code units: CodeMirror offsets and the LSP default.
    #[default]
    Utf16,
}

/// A 0-based line and a 0-based column in some [`PositionEncoding`].
#[derive(
    Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd, Deserialize, Serialize,
)]
#[serde(rename_all = "camelCase")]
pub struct Position {
    pub line: u32,
    pub character: u32,
}

impl Position {
    #[must_use]
    pub const fn new(line: u32, character: u32) -> Self {
        Self { line, character }
    }

    /// From the 1-based line and column agents read and write. A zero clamps to the first.
    #[must_use]
    pub const fn from_one_based(line: u32, column: u32) -> Self {
        Self::new(line.saturating_sub(1), column.saturating_sub(1))
    }

    /// The 1-based `(line, column)` agents read and write.
    #[must_use]
    pub const fn one_based(self) -> (u32, u32) {
        (
            self.line.saturating_add(1),
            self.character.saturating_add(1),
        )
    }
}

/// A half-open range between two positions.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Range {
    pub start: Position,
    pub end: Position,
}

/// A character that takes more than one UTF-8 byte.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WideChar {
    offset: usize,
    utf8_len: usize,
}

impl WideChar {
    const fn end(self) -> usize {
        self.offset + self.utf8_len
    }

    const fn utf16_len(self) -> usize {
        if self.utf8_len == SURROGATE_PAIR_UTF8_LEN {
            2
        } else {
            1
        }
    }
}

/// Line starts, line ends and wide characters of one text.
///
/// Lines end at `\n` or `\r\n`, as tree-sitter counts rows. Every conversion clamps: an offset past
/// the end is the end, an offset inside a character is that character's start, and a column past a
/// line's end is that line's end.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LineIndex {
    line_starts: Vec<usize>,
    /// Where each line's content ends, before its terminator.
    line_ends: Vec<usize>,
    wide: Vec<WideChar>,
    len: usize,
}

impl LineIndex {
    #[must_use]
    pub fn new(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut line_starts = vec![0];
        let mut line_ends = Vec::new();
        for (offset, byte) in bytes.iter().enumerate() {
            if *byte == LINE_FEED {
                let content_end = if offset > 0 && bytes[offset - 1] == CARRIAGE_RETURN {
                    offset - 1
                } else {
                    offset
                };
                line_ends.push(content_end);
                line_starts.push(offset + 1);
            }
        }
        line_ends.push(text.len());
        let wide = text
            .char_indices()
            .filter(|(_, character)| !character.is_ascii())
            .map(|(offset, character)| WideChar {
                offset,
                utf8_len: character.len_utf8(),
            })
            .collect();
        Self {
            line_starts,
            line_ends,
            wide,
            len: text.len(),
        }
    }

    /// The text's length in bytes.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[must_use]
    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    /// The byte range of a 0-based line's content, without its terminator.
    #[must_use]
    pub fn line_span(&self, line: usize) -> Option<ByteSpan> {
        Some(ByteSpan {
            start: *self.line_starts.get(line)?,
            end: *self.line_ends.get(line)?,
        })
    }

    #[must_use]
    pub fn position(&self, offset: usize, encoding: PositionEncoding) -> Position {
        let line = self.line_of(offset);
        let offset = self.snap(offset).min(self.line_ends[line]);
        let start = self.line_starts[line];
        let bytes = offset - start;
        let character = match encoding {
            PositionEncoding::Utf8 => bytes,
            PositionEncoding::Utf16 => {
                bytes
                    - self
                        .wide_between(start, offset)
                        .iter()
                        .map(|wide| wide.utf8_len - wide.utf16_len())
                        .sum::<usize>()
            }
        };
        Position::new(to_u32(line), to_u32(character))
    }

    #[must_use]
    pub fn offset(&self, position: Position, encoding: PositionEncoding) -> usize {
        let line = position.line as usize;
        let (Some(&start), Some(&end)) = (self.line_starts.get(line), self.line_ends.get(line))
        else {
            return self.len;
        };
        let character = position.character as usize;
        match encoding {
            PositionEncoding::Utf8 => self.snap(start.saturating_add(character).min(end)),
            PositionEncoding::Utf16 => {
                let mut remaining = character;
                let mut cursor = start;
                for wide in self.wide_between(start, end) {
                    let gap = wide.offset - cursor;
                    if remaining <= gap {
                        return cursor + remaining;
                    }
                    remaining -= gap;
                    cursor = wide.offset;
                    if remaining < wide.utf16_len() {
                        return cursor;
                    }
                    remaining -= wide.utf16_len();
                    cursor = wide.end();
                }
                cursor.saturating_add(remaining).min(end)
            }
        }
    }

    #[must_use]
    pub fn range(&self, span: ByteSpan, encoding: PositionEncoding) -> Range {
        Range {
            start: self.position(span.start, encoding),
            end: self.position(span.end.max(span.start), encoding),
        }
    }

    /// The 0-based line holding `offset`.
    #[must_use]
    pub fn line_of(&self, offset: usize) -> usize {
        self.line_starts
            .partition_point(|&start| start <= offset.min(self.len))
            .saturating_sub(1)
    }

    /// Clamps to the text and moves an offset inside a character back to its start.
    fn snap(&self, offset: usize) -> usize {
        let offset = offset.min(self.len);
        let index = self.wide.partition_point(|wide| wide.offset <= offset);
        match index.checked_sub(1).map(|index| self.wide[index]) {
            Some(wide) if offset < wide.end() => wide.offset,
            _ => offset,
        }
    }

    fn wide_between(&self, start: usize, end: usize) -> &[WideChar] {
        let first = self.wide.partition_point(|wide| wide.offset < start);
        let last = self.wide.partition_point(|wide| wide.offset < end);
        &self.wide[first..last]
    }
}

fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case("abc", 2, PositionEncoding::Utf16, Position::new(0, 2) ; "ascii")]
    #[test_case("a😀b", 5, PositionEncoding::Utf16, Position::new(0, 3) ; "emoji_counts_two_units")]
    #[test_case("a😀b", 5, PositionEncoding::Utf8, Position::new(0, 5) ; "emoji_counts_four_bytes")]
    #[test_case("漢字x", 6, PositionEncoding::Utf16, Position::new(0, 2) ; "cjk_counts_one_unit")]
    #[test_case("a\r\nb", 3, PositionEncoding::Utf16, Position::new(1, 0) ; "crlf_starts_next_line")]
    #[test_case("a\r\nb", 1, PositionEncoding::Utf16, Position::new(0, 1) ; "carriage_return_ends_content")]
    #[test_case("a\r\nb", 2, PositionEncoding::Utf16, Position::new(0, 1) ; "inside_crlf_clamps_to_content")]
    #[test_case("a😀b", 2, PositionEncoding::Utf16, Position::new(0, 1) ; "inside_char_snaps_to_start")]
    #[test_case("ab\n", 99, PositionEncoding::Utf16, Position::new(1, 0) ; "past_end_clamps")]
    fn position_of_offset(
        text: &str,
        offset: usize,
        encoding: PositionEncoding,
        expected: Position,
    ) {
        assert_eq!(LineIndex::new(text).position(offset, encoding), expected);
    }

    #[test_case("a😀b", Position::new(0, 2), PositionEncoding::Utf16, 1 ; "inside_surrogate_pair_snaps_back")]
    #[test_case("a\r\nb", Position::new(0, 9), PositionEncoding::Utf16, 1 ; "past_line_end_stops_before_crlf")]
    #[test_case("a\nb", Position::new(7, 0), PositionEncoding::Utf16, 3 ; "past_last_line_is_end")]
    #[test_case("漢x", Position::new(0, 2), PositionEncoding::Utf8, 0 ; "utf8_inside_char_snaps_back")]
    fn offset_of_position(
        text: &str,
        position: Position,
        encoding: PositionEncoding,
        expected: usize,
    ) {
        assert_eq!(LineIndex::new(text).offset(position, encoding), expected);
    }

    #[test_case("fn main() {}\n" ; "ascii")]
    #[test_case("let s = \"😀👍🏽\";\r\nlet t = 1;\r\n" ; "emoji_crlf")]
    #[test_case("// 漢字かな\nconst 名前 = '値';\n" ; "cjk")]
    #[test_case("" ; "empty")]
    fn every_char_boundary_round_trips(text: &str) {
        let index = LineIndex::new(text);
        for encoding in [PositionEncoding::Utf8, PositionEncoding::Utf16] {
            let inside_crlf = |offset: usize| text[..offset].ends_with('\r');
            for offset in (0..=text.len())
                .filter(|&offset| text.is_char_boundary(offset) && !inside_crlf(offset))
            {
                let position = index.position(offset, encoding);
                assert_eq!(
                    index.offset(position, encoding),
                    offset,
                    "{encoding:?} {offset}"
                );
            }
        }
    }

    #[test]
    fn utf16_columns_match_encode_utf16() {
        let text = "x😀漢é\n";
        let index = LineIndex::new(text);
        for (offset, _) in text.char_indices() {
            let expected = text[..offset].encode_utf16().count();
            assert_eq!(
                index.position(offset, PositionEncoding::Utf16).character as usize,
                expected
            );
        }
    }

    #[test]
    fn one_based_round_trips() {
        let position = Position::new(4, 0);
        let (line, column) = position.one_based();
        assert_eq!((line, column), (5, 1));
        assert_eq!(Position::from_one_based(line, column), position);
        assert_eq!(Position::from_one_based(0, 0), Position::default());
    }
}
