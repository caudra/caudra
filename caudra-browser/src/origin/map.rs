//! Source maps (revision 3), read lazily: every [`CHECKPOINT_LINES`] generated lines keep where
//! their mappings start and the running state before them, so a lookup decodes a few lines and a
//! map costs about its own size.

use std::fmt;
use std::marker::PhantomData;
use std::mem;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::de::{Error as _, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use url::Url;

use super::path::{has_scheme, percent_decode};

/// The largest map read, inline or fetched.
pub(crate) const MAX_MAP_BYTES: usize = 32 * 1024 * 1024;
/// Lines of source shown on each side of the focus line.
pub(crate) const SNIPPET_RADIUS: u32 = 3;
pub(crate) const MAX_SNIPPET_LINE_CHARS: usize = 200;
/// The most sources, contents or sections one map lists.
const MAX_MAP_ENTRIES: usize = 1 << 17;
/// Generated lines between two saved decoding states.
const CHECKPOINT_LINES: usize = 64;
const ELLIPSIS: char = '…';
const BASE64_DIGITS: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const NOT_A_DIGIT: i8 = -1;
const DIGIT_VALUES: [i8; 256] = digit_values();
const VLQ_CONTINUATION: i64 = 32;
const VLQ_MASK: i64 = 31;
const VLQ_SHIFT: u32 = 5;
/// A larger shift no longer fits the 32-bit values maps hold.
const MAX_VLQ_SHIFT: u32 = 30;
/// A segment's generated column, source, line, column and name.
const MAX_FIELDS: usize = 5;
const MAPPED_FIELDS: usize = 4;
const DATA_SCHEME: &str = "data:";
const BASE64_MARKER: &str = ";base64";
const MAPPING_URL: &str = "sourceMappingURL=";
const MAPPING_PREFIXES: &[&str] = &["//# ", "//@ ", "/*# ", "/*@ "];
const COMMENT_END: &str = "*/";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Raw {
    #[serde(default, deserialize_with = "bounded")]
    sources: Vec<Option<String>>,
    #[serde(default)]
    source_root: Option<String>,
    #[serde(default, deserialize_with = "bounded")]
    sources_content: Vec<Option<String>>,
    #[serde(default)]
    mappings: String,
    #[serde(default, deserialize_with = "bounded")]
    sections: Vec<RawSection>,
}

#[derive(Deserialize)]
struct RawSection {
    offset: Offset,
    map: Option<Raw>,
}

#[derive(Deserialize)]
struct Offset {
    line: u32,
    column: u32,
}

#[derive(Debug, Clone, Copy, Default)]
struct State {
    source: i64,
    line: i64,
    column: i64,
}

impl State {
    fn apply(&mut self, fields: &[i64]) {
        if fields.len() >= MAPPED_FIELDS {
            self.source += fields[1];
            self.line += fields[2];
            self.column += fields[3];
        }
    }
}

struct Checkpoint {
    offset: usize,
    state: State,
}

struct Flat {
    root: String,
    sources: Vec<Option<String>>,
    contents: Vec<Option<String>>,
    mappings: String,
    checkpoints: Vec<Checkpoint>,
}

struct Section {
    line: u32,
    column: u32,
    map: Flat,
}

/// One map, or the flat maps of an index map's sections in order.
pub(crate) struct SourceMap {
    base: Option<Url>,
    sections: Vec<Section>,
}

/// Where a generated position came from. Lines and columns count from 1.
#[derive(Debug, PartialEq)]
pub(crate) struct Original<'a> {
    pub source: String,
    pub line: u32,
    pub column: u32,
    pub content: Option<&'a str>,
}

/// A generated position, counted from 0, and where it came from: the index of its source, as
/// [`SourceMap::source`] reads it, and its line there, counted from 1. `None` for a segment that
/// maps nowhere.
#[derive(Debug, PartialEq)]
pub(crate) struct Mapping {
    pub line: u32,
    pub column: u32,
    pub original: Option<(usize, u32)>,
}

/// Lines of a file around a focus line, which counts from 1.
#[derive(Debug, PartialEq)]
pub(crate) struct Snippet {
    pub start: u32,
    pub lines: Vec<String>,
}

impl SourceMap {
    /// Relative sources resolve against `base`, the map's own URL.
    pub(crate) fn parse(bytes: &[u8], base: Option<&Url>) -> Option<Self> {
        let raw: Raw = serde_json::from_slice(bytes).ok()?;
        let sections = match raw.sections.is_empty() {
            true => vec![Section {
                line: 0,
                column: 0,
                map: Flat::new(raw)?,
            }],
            false => {
                let mut sections = raw
                    .sections
                    .into_iter()
                    .filter_map(|section| {
                        Some(Section {
                            line: section.offset.line,
                            column: section.offset.column,
                            map: Flat::new(section.map?)?,
                        })
                    })
                    .collect::<Vec<_>>();
                sections.sort_by_key(|section| (section.line, section.column));
                sections
            }
        };
        Some(Self {
            base: base.cloned(),
            sections,
        })
    }

    /// About how many bytes the map holds in memory.
    pub(crate) fn cost(&self) -> usize {
        self.sections.iter().map(|section| section.map.cost()).sum()
    }

    /// The original of generated `line` and `column`, both counted from 0: the closest mapping at
    /// or before the column on that line.
    pub(crate) fn lookup(&self, line: u32, column: u32) -> Option<Original<'_>> {
        let section = self
            .sections
            .iter()
            .rev()
            .find(|section| (section.line, section.column) <= (line, column))?;
        let column = match line == section.line {
            true => column - section.column,
            false => column,
        };
        section
            .map
            .lookup(line - section.line, column, self.base.as_ref())
    }

    /// Calls `visit` with every mapping in generated order. A section's mappings end where the
    /// next section starts.
    pub(crate) fn each_mapping(&self, mut visit: impl FnMut(Mapping)) {
        let mut first_source = 0;
        for (at, section) in self.sections.iter().enumerate() {
            let next = self
                .sections
                .get(at + 1)
                .map(|next| (next.line, next.column));
            section.map.each_mapping(|line, column, original| {
                let column = match line {
                    0 => column.saturating_add(section.column),
                    _ => column,
                };
                let line = line.saturating_add(section.line);
                if next.is_none_or(|next| (line, column) < next) {
                    let original = original.map(|(source, line)| (first_source + source, line));
                    visit(Mapping {
                        line,
                        column,
                        original,
                    });
                }
            });
            first_source += section.map.sources.len();
        }
    }

    /// Source `index` of [`Mapping::original`], resolved as [`Self::lookup`] resolves it.
    pub(crate) fn source(&self, mut index: usize) -> Option<String> {
        for section in &self.sections {
            match section.map.sources.get(index) {
                Some(source) => {
                    let source = source.as_deref().unwrap_or_default();
                    return Some(resolve(&section.map.root, source, self.base.as_ref()));
                }
                None => index -= section.map.sources.len(),
            }
        }
        None
    }
}

impl Flat {
    fn new(raw: Raw) -> Option<Self> {
        let mut checkpoints = Vec::new();
        let mut state = State::default();
        let mut offset = 0;
        for (index, line) in raw.mappings.split(';').enumerate() {
            if index % CHECKPOINT_LINES == 0 {
                checkpoints.push(Checkpoint { offset, state });
            }
            each_segment(line.as_bytes(), |fields| state.apply(fields))?;
            offset += line.len() + 1;
        }
        Some(Self {
            root: raw.source_root.unwrap_or_default(),
            sources: raw.sources,
            contents: raw.sources_content,
            mappings: raw.mappings,
            checkpoints,
        })
    }

    fn cost(&self) -> usize {
        let texts = self.sources.iter().chain(&self.contents).flatten();
        self.root.len()
            + self.mappings.len()
            + self.checkpoints.len() * mem::size_of::<Checkpoint>()
            + (self.sources.len() + self.contents.len()) * mem::size_of::<Option<String>>()
            + texts.map(String::len).sum::<usize>()
    }

    fn lookup(&self, line: u32, column: u32, base: Option<&Url>) -> Option<Original<'_>> {
        let line = usize::try_from(line).ok()?;
        let checkpoint = self.checkpoints.get(line / CHECKPOINT_LINES)?;
        let mut lines = self.mappings[checkpoint.offset..].split(';');
        let mut state = checkpoint.state;
        for skipped in lines.by_ref().take(line % CHECKPOINT_LINES) {
            each_segment(skipped.as_bytes(), |fields| state.apply(fields))?;
        }
        let mut generated = 0;
        let mut found = None;
        each_segment(lines.next()?.as_bytes(), |fields| {
            generated += fields[0];
            state.apply(fields);
            if generated <= i64::from(column) {
                found = (fields.len() >= MAPPED_FIELDS).then_some(state);
            }
        })?;
        let state = found?;
        let index = usize::try_from(state.source).ok()?;
        let source = self.sources.get(index)?.as_deref().unwrap_or_default();
        Some(Original {
            source: resolve(&self.root, source, base),
            line: from_zero(state.line)?,
            column: from_zero(state.column)?,
            content: self.contents.get(index).and_then(Option::as_deref),
        })
    }

    /// Calls `visit` with each segment's generated line and column, and its source and original
    /// line when it maps somewhere the map names.
    fn each_mapping(&self, mut visit: impl FnMut(u32, u32, Option<(usize, u32)>)) {
        let mut state = State::default();
        for (line, segments) in self.mappings.split(';').enumerate() {
            let Ok(line) = u32::try_from(line) else {
                return;
            };
            let mut generated = 0;
            let decoded = each_segment(segments.as_bytes(), |fields| {
                generated += fields[0];
                state.apply(fields);
                let Ok(column) = u32::try_from(generated) else {
                    return;
                };
                let original = match fields.len() >= MAPPED_FIELDS {
                    true => usize::try_from(state.source)
                        .ok()
                        .filter(|source| *source < self.sources.len())
                        .zip(from_zero(state.line)),
                    false => None,
                };
                visit(line, column, original);
            });
            if decoded.is_none() {
                return;
            }
        }
    }
}

/// A line or column counted from 0, counted from 1. `None` for one a map must not hold.
fn from_zero(value: i64) -> Option<u32> {
    u32::try_from(value).ok()?.checked_add(1)
}

/// A JSON array of at most [`MAX_MAP_ENTRIES`] items.
fn bounded<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Bounded<T>(PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for Bounded<T> {
        type Value = Vec<T>;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            write!(formatter, "an array of at most {MAX_MAP_ENTRIES} items")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Self::Value, A::Error> {
            let mut found = Vec::new();
            while let Some(item) = items.next_element()? {
                if found.len() == MAX_MAP_ENTRIES {
                    return Err(A::Error::invalid_length(found.len() + 1, &self));
                }
                found.push(item);
            }
            Ok(found)
        }
    }

    deserializer.deserialize_seq(Bounded(PhantomData))
}

fn resolve(root: &str, source: &str, base: Option<&Url>) -> String {
    let joined = match root.is_empty() || has_scheme(source) || source.starts_with('/') {
        true => source.to_owned(),
        false if root.ends_with('/') => format!("{root}{source}"),
        false => format!("{root}/{source}"),
    };
    if has_scheme(&joined) || joined.starts_with('/') {
        return joined;
    }
    base.filter(|base| matches!(base.scheme(), "http" | "https" | "file"))
        .and_then(|base| base.join(&joined).ok())
        .map_or(joined, String::from)
}

const fn digit_values() -> [i8; 256] {
    let mut values = [NOT_A_DIGIT; 256];
    let mut value = 0;
    while value < BASE64_DIGITS.len() {
        values[BASE64_DIGITS[value] as usize] = value as i8;
        value += 1;
    }
    values
}

fn base64_digit(byte: u8) -> Option<i64> {
    let value = DIGIT_VALUES[usize::from(byte)];
    (value != NOT_A_DIGIT).then_some(i64::from(value))
}

/// Calls `visit` with the fields of each segment of one generated line, as deltas. `None` when
/// the line is malformed.
fn each_segment(line: &[u8], mut visit: impl FnMut(&[i64])) -> Option<()> {
    let mut fields = [0; MAX_FIELDS];
    let mut count = 0;
    let mut value = 0;
    let mut shift = 0;
    for &byte in line {
        if byte == b',' {
            if shift != 0 {
                return None;
            }
            if count > 0 {
                visit(&fields[..count]);
            }
            count = 0;
            continue;
        }
        if shift > MAX_VLQ_SHIFT {
            return None;
        }
        let digit = base64_digit(byte)?;
        value += (digit & VLQ_MASK) << shift;
        if digit & VLQ_CONTINUATION != 0 {
            shift += VLQ_SHIFT;
            continue;
        }
        if count == MAX_FIELDS {
            return None;
        }
        fields[count] = match value & 1 {
            1 => -(value >> 1),
            _ => value >> 1,
        };
        count += 1;
        value = 0;
        shift = 0;
    }
    if shift != 0 {
        return None;
    }
    if count > 0 {
        visit(&fields[..count]);
    }
    Some(())
}

/// The URL in the last `sourceMappingURL` comment of a script or stylesheet.
pub(crate) fn mapping_url(text: &str) -> Option<&str> {
    text.rmatch_indices(MAPPING_URL).find_map(|(at, _)| {
        let prefix = text.get(at.checked_sub(MAPPING_PREFIXES[0].len())?..at)?;
        if !MAPPING_PREFIXES.contains(&prefix) {
            return None;
        }
        let rest = &text[at + MAPPING_URL.len()..];
        let end = rest
            .find(|c: char| c.is_whitespace())
            .unwrap_or(rest.len())
            .min(rest.find(COMMENT_END).unwrap_or(rest.len()));
        Some(&rest[..end]).filter(|url| !url.is_empty())
    })
}

/// The body of a `data:` URL.
pub(crate) fn data_url(url: &str) -> Option<Vec<u8>> {
    let (meta, body) = url.strip_prefix(DATA_SCHEME)?.split_once(',')?;
    match meta.ends_with(BASE64_MARKER) {
        true => STANDARD
            .decode(
                body.bytes()
                    .filter(|byte| !byte.is_ascii_whitespace())
                    .collect::<Vec<_>>(),
            )
            .ok(),
        false => Some(percent_decode(body)),
    }
}

/// The lines of `text` within [`SNIPPET_RADIUS`] of `line`. The focus line shows the part around
/// `column`, so a minified line still shows the code it points at.
pub(crate) fn snippet(text: &str, line: u32, column: u32) -> Option<Snippet> {
    let start = line.saturating_sub(SNIPPET_RADIUS).max(1);
    let before = usize::try_from(line.checked_sub(start)?).ok()?;
    let lines: Vec<String> = text
        .lines()
        .skip(usize::try_from(start - 1).ok()?)
        .take(before + 1 + usize::try_from(SNIPPET_RADIUS).ok()?)
        .zip(start..)
        .map(|(text, number)| match number == line {
            true => around(
                text,
                usize::try_from(column.saturating_sub(1)).unwrap_or_default(),
            ),
            false => around(text, 0),
        })
        .collect();
    (lines.len() > before).then_some(Snippet { start, lines })
}

/// At most [`MAX_SNIPPET_LINE_CHARS`] of `line`, from a little before character `at`.
fn around(line: &str, at: usize) -> String {
    let count = line.chars().count();
    if count <= MAX_SNIPPET_LINE_CHARS {
        return line.to_owned();
    }
    let from = at
        .saturating_sub(MAX_SNIPPET_LINE_CHARS / 4)
        .min(count - MAX_SNIPPET_LINE_CHARS);
    let mut clipped = String::new();
    if from > 0 {
        clipped.push(ELLIPSIS);
    }
    clipped.extend(line.chars().skip(from).take(MAX_SNIPPET_LINE_CHARS));
    if from + MAX_SNIPPET_LINE_CHARS < count {
        clipped.push(ELLIPSIS);
    }
    clipped
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    fn vlq(value: i64) -> String {
        let mut rest = match value < 0 {
            true => (-value << 1) | 1,
            false => value << 1,
        };
        let mut encoded = String::new();
        loop {
            let mut digit = rest & VLQ_MASK;
            rest >>= VLQ_SHIFT;
            if rest > 0 {
                digit |= VLQ_CONTINUATION;
            }
            encoded.push(BASE64_DIGITS[digit as usize] as char);
            if rest == 0 {
                return encoded;
            }
        }
    }

    /// Mappings from absolute segments `[generated column, source, line, column, name?]` per
    /// generated line.
    fn mappings(lines: &[&[&[i64]]]) -> String {
        let mut previous = [0; MAX_FIELDS];
        lines
            .iter()
            .map(|segments| {
                previous[0] = 0;
                segments
                    .iter()
                    .map(|segment| {
                        segment
                            .iter()
                            .enumerate()
                            .map(|(field, value)| {
                                let delta = value - previous[field];
                                previous[field] = *value;
                                vlq(delta)
                            })
                            .collect::<String>()
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .collect::<Vec<_>>()
            .join(";")
    }

    fn map(value: serde_json::Value) -> SourceMap {
        SourceMap::parse(value.to_string().as_bytes(), None).unwrap()
    }

    fn found(map: &SourceMap, line: u32, column: u32) -> Option<(String, u32, u32)> {
        map.lookup(line, column)
            .map(|original| (original.source, original.line, original.column))
    }

    fn sample() -> SourceMap {
        map(json!({
            "version": 3,
            "sources": ["a.ts", "b.ts"],
            "names": ["render"],
            "mappings": mappings(&[
                &[&[0, 0, 10, 4], &[8, 1, 2, 0, 0], &[20]],
                &[],
                &[&[2, 0, 3, 1]],
            ]),
        }))
    }

    #[test_case(0, 0, Some(("a.ts", 11, 5)) ; "first_segment")]
    #[test_case(0, 7, Some(("a.ts", 11, 5)) ; "inside_first_segment")]
    #[test_case(0, 8, Some(("b.ts", 3, 1)) ; "named_segment")]
    #[test_case(0, 25, None ; "unmapped_segment")]
    #[test_case(1, 0, None ; "empty_line")]
    #[test_case(2, 1, None ; "before_the_first_segment")]
    #[test_case(2, 5, Some(("a.ts", 4, 2)) ; "state_carries_across_lines")]
    #[test_case(3, 0, None ; "past_the_last_line")]
    fn a_lookup_finds_the_closest_mapping_before_the_column(
        line: u32,
        column: u32,
        expected: Option<(&str, u32, u32)>,
    ) {
        let expected = expected.map(|(source, line, column)| (source.to_owned(), line, column));
        assert_eq!(found(&sample(), line, column), expected);
    }

    #[test]
    fn negative_deltas_decode() {
        let map = map(json!({
            "sources": ["a.ts"],
            "mappings": mappings(&[&[&[0, 0, 500, 40], &[3, 0, 2, 1]]]),
        }));
        assert_eq!(found(&map, 0, 3), Some(("a.ts".to_owned(), 3, 2)));
    }

    #[test_case(CHECKPOINT_LINES - 1 ; "before_a_checkpoint")]
    #[test_case(CHECKPOINT_LINES ; "at_a_checkpoint")]
    #[test_case(CHECKPOINT_LINES * 2 + 5 ; "past_two_checkpoints")]
    fn state_carries_across_checkpoints(line: usize) {
        let segments: Vec<[i64; 4]> = (0..=line)
            .map(|index| [0, 0, i64::try_from(index * 2).unwrap(), 0])
            .collect();
        let lines: Vec<Vec<&[i64]>> = segments
            .iter()
            .map(|segment| vec![segment.as_slice()])
            .collect();
        let lines: Vec<&[&[i64]]> = lines.iter().map(Vec::as_slice).collect();
        let map = map(json!({ "sources": ["a.ts"], "mappings": mappings(&lines) }));
        let line = u32::try_from(line).unwrap();
        assert_eq!(
            found(&map, line, 0),
            Some(("a.ts".to_owned(), line * 2 + 1, 1))
        );
    }

    #[test_case("AADA" ; "line_before_the_first")]
    #[test_case("AAAD" ; "column_before_the_first")]
    #[test_case("AA+/////QA" ; "line_past_u32")]
    fn a_mapping_outside_the_file_finds_nothing(mappings: &str) {
        let map =
            map(json!({ "sources": ["a.ts"], "sourcesContent": ["x"], "mappings": mappings }));
        assert_eq!(found(&map, 0, 0), None);
    }

    #[test]
    fn a_map_with_too_many_sources_is_refused() {
        let raw = json!({ "sources": vec![""; MAX_MAP_ENTRIES + 1], "mappings": "" }).to_string();
        assert!(SourceMap::parse(raw.as_bytes(), None).is_none());
    }

    #[test]
    fn an_index_map_offsets_each_section() {
        let section = |source: &str| json!({ "sources": [source], "mappings": mappings(&[&[&[0, 0, 0, 0]], &[&[0, 0, 7, 0]]]) });
        let map = map(json!({
            "sections": [
                { "offset": { "line": 0, "column": 0 }, "map": section("first.ts") },
                { "offset": { "line": 5, "column": 10 }, "map": section("second.ts") },
            ],
        }));
        assert_eq!(found(&map, 1, 0), Some(("first.ts".to_owned(), 8, 1)));
        assert_eq!(found(&map, 5, 9), None);
        assert_eq!(found(&map, 5, 10), Some(("second.ts".to_owned(), 1, 1)));
        assert_eq!(found(&map, 6, 0), Some(("second.ts".to_owned(), 8, 1)));
    }

    #[test]
    fn every_mapping_comes_in_order_each_section_ending_where_the_next_starts() {
        let map = map(json!({
            "sections": [
                { "offset": { "line": 0, "column": 0 }, "map": { "sources": ["first.ts"], "mappings": mappings(&[&[&[0, 0, 0, 0]], &[&[0, 0, 7, 0], &[4]], &[], &[], &[], &[&[12, 0, 9, 0]]]) } },
                { "offset": { "line": 5, "column": 10 }, "map": { "sources": ["second.ts"], "mappings": mappings(&[&[&[0, 0, 0, 0]], &[&[3, 0, 7, 0]]]) } },
            ],
        }));
        let mut found = Vec::new();

        map.each_mapping(|mapping| {
            let original = mapping
                .original
                .map(|(source, line)| (map.source(source).unwrap(), line));
            found.push((mapping.line, mapping.column, original));
        });

        let at = |source: &str, line: u32| Some((source.to_owned(), line));
        assert_eq!(
            found,
            [
                (0, 0, at("first.ts", 1)),
                (1, 0, at("first.ts", 8)),
                (1, 4, None),
                (5, 10, at("second.ts", 1)),
                (6, 3, at("second.ts", 8)),
            ]
        );
    }

    #[test_case("AAAA;AA!A" ; "foreign_digit")]
    #[test_case("AAAg" ; "unfinished_value")]
    #[test_case("AAAAAA" ; "too_many_fields")]
    #[test_case("AAgggggggA" ; "overlong_value")]
    fn malformed_mappings_refuse_the_map(mappings: &str) {
        let raw = json!({ "sources": ["a.ts"], "mappings": mappings }).to_string();
        assert!(SourceMap::parse(raw.as_bytes(), None).is_none());
    }

    #[test_case("", "src/a.ts", Some("http://h/assets/app.js.map"), "http://h/assets/src/a.ts" ; "relative_to_the_map")]
    #[test_case("../", "src/a.ts", Some("http://h/assets/app.js.map"), "http://h/src/a.ts" ; "under_the_root")]
    #[test_case("", "webpack://app/./src/a.ts", Some("http://h/app.js.map"), "webpack://app/./src/a.ts" ; "own_scheme")]
    #[test_case("", "/home/me/src/a.ts", Some("http://h/app.js.map"), "/home/me/src/a.ts" ; "absolute_path")]
    #[test_case("webpack:///", "src/a.ts", None, "webpack:///src/a.ts" ; "root_with_scheme")]
    #[test_case("", "src/a.ts", None, "src/a.ts" ; "no_base")]
    fn sources_resolve(root: &str, source: &str, base: Option<&str>, expected: &str) {
        let base = base.map(|base| Url::parse(base).unwrap());
        let raw =
            json!({ "sources": [source], "sourceRoot": root, "mappings": "AAAA" }).to_string();
        let map = SourceMap::parse(raw.as_bytes(), base.as_ref()).unwrap();
        assert_eq!(map.lookup(0, 0).unwrap().source, expected);
    }

    #[test]
    fn content_comes_with_its_source() {
        let map = map(
            json!({ "sources": ["a.ts"], "sourcesContent": ["let a = 1;"], "mappings": "AAAA" }),
        );
        assert_eq!(map.lookup(0, 0).unwrap().content, Some("let a = 1;"));
    }

    #[test_case("x();\n//# sourceMappingURL=app.js.map\n", Some("app.js.map") ; "line_comment")]
    #[test_case("a{}\n/*# sourceMappingURL=a.css.map */", Some("a.css.map") ; "block_comment")]
    #[test_case("//# sourceMappingURL=old.map\n//# sourceMappingURL=new.map", Some("new.map") ; "last_wins")]
    #[test_case("const s = 'sourceMappingURL=x';", None ; "not_a_comment")]
    #[test_case("x();", None ; "none")]
    fn the_mapping_url_comes_from_the_last_comment(text: &str, expected: Option<&str>) {
        assert_eq!(mapping_url(text), expected);
    }

    #[test_case("data:application/json;base64,eyJhIjoxfQ==", Some(b"{\"a\":1}".to_vec()) ; "base64")]
    #[test_case("data:application/json;charset=utf-8,%7B%22a%22%3A1%7D", Some(b"{\"a\":1}".to_vec()) ; "percent_encoded")]
    #[test_case("http://h/a.map", None ; "not_data")]
    fn data_urls_decode(url: &str, expected: Option<Vec<u8>>) {
        assert_eq!(data_url(url), expected);
    }

    #[test_case(1, 1, &["l1", "l2", "l3", "l4"] ; "at_the_top")]
    #[test_case(5, 2, &["l2", "l3", "l4", "l5", "l6", "l7", "l8"] ; "in_the_middle")]
    #[test_case(9, 6, &["l6", "l7", "l8", "l9"] ; "at_the_bottom")]
    fn a_snippet_surrounds_its_line(line: u32, start: u32, expected: &[&str]) {
        let text = (1..=9)
            .map(|n| format!("l{n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let snippet = snippet(&text, line, 1).unwrap();
        assert_eq!(snippet.start, start);
        assert_eq!(snippet.lines, expected);
    }

    #[test]
    fn a_snippet_past_the_end_is_none() {
        assert_eq!(snippet("a\nb", 3, 1), None);
    }

    #[test_case(0 ; "line_zero")]
    #[test_case(u32::MAX ; "last_line")]
    fn a_snippet_of_a_line_outside_the_text_is_none(line: u32) {
        assert_eq!(snippet("a\nb", line, 1), None);
    }

    #[test]
    fn a_long_focus_line_shows_its_column() {
        let line = format!("{}target{}", "x".repeat(1000), "y".repeat(1000));
        let shown = &snippet(&line, 1, 1001).unwrap().lines[0];
        assert!(shown.contains("target"));
        assert!(shown.starts_with(ELLIPSIS) && shown.ends_with(ELLIPSIS));
        assert_eq!(shown.chars().count(), MAX_SNIPPET_LINE_CHARS + 2);
    }
}
