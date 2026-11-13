//! A [`Diff`] as it travels to a client that already holds both texts: rows
//! and spans carry coordinates into those texts, never the text itself.
//!
//! Every coordinate, in one place:
//! - A line number is 1-based in the old or the new text, whose lines are what
//!   [`str::lines`] yields: split at `\n`, with a `\r` before it dropped.
//! - A span is `[start, end)` in UTF-16 code units within its line, the unit
//!   JavaScript strings and CodeMirror positions count in. Text no span covers
//!   is plain.
//! - A fold is `[start, end)` in 0-based row indices of its hunk.
//! - A move's `before` and `after` are `[start, end)` line numbers of the old
//!   and the new text.
//! - An [`Excerpt`] entry `[line, file_line]` says the text's lines from
//!   `line` on are the file's from `file_line` on.

use std::fmt::Write;
use std::ops::Range;

use serde::de::{Error, Unexpected};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use crate::{
    ChangeKind, Diff, DiffHunk, DiffLine, DiffSpan, Engine, FallbackReason, Grammar, MovePair,
    SpanKind, line_counts,
};

/// Raised whenever a field or a coordinate changes meaning, so a client and
/// a cache can tell structures of different shapes apart.
pub const VERSION: u32 = 1;

const SYNTAX: &str = "syntax";
const LINE: &str = "line";
const TSX: &str = "tsx";
const ASTRO: &str = "astro";

/// The structure of one file's diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Structure {
    pub version: u32,
    /// `syntax:<grammar>`, or `line:<why the syntax engine was not used>`.
    pub engine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    pub stat: Stat,
    /// [`content_hash`] of the old text, which a request to change that text
    /// sends back to prove it saw this version.
    pub old_hash: String,
    /// [`content_hash`] of the new text.
    pub new_hash: String,
    pub moves: Vec<Move>,
    pub hunks: Vec<Hunk>,
}

/// One file's change as a client draws it: both texts, and the structure of
/// one to the other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct View {
    pub before: String,
    pub after: String,
    pub structure: Structure,
    /// Present when the texts hold only the lines around each change, as a
    /// patch carries them, rather than the whole file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<Excerpt>,
}

/// Where each run of an excerpt's lines sits in its file, per side.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Excerpt {
    pub old: Vec<[usize; 2]>,
    pub new: Vec<[usize; 2]>,
}

/// Added and removed line counts, in the units git reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stat {
    pub added: usize,
    pub removed: usize,
}

/// Both ends of one moved block. Every span of it carries `id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Move {
    pub id: u32,
    pub before: [usize; 2],
    pub after: [usize; 2],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hunk {
    pub before_start: usize,
    pub after_start: usize,
    pub kind: ChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Runs of rows that only changed layout, which a renderer may draw as one
    /// summary row.
    pub folds: Vec<[usize; 2]>,
    pub rows: Vec<Row>,
}

/// One rendered row, as a compact tuple: `["=", old, new]`,
/// `["~", old, new, old_spans, new_spans]`, `["-", old, spans]` or
/// `["+", new, spans]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Row {
    Unchanged(Mark<'='>, usize, usize),
    /// Lines whose margins alone differ.
    Reindented(Mark<'~'>, usize, usize, Vec<Span>, Vec<Span>),
    Removed(Mark<'-'>, usize, Vec<Span>),
    Added(Mark<'+'>, usize, Vec<Span>),
}

/// A painted range of a line: `[start, end, "c"]` changed text,
/// `[start, end, "w"]` a changed margin, `[start, end, "m", move_id]` moved
/// code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Span {
    Changed(usize, usize, Mark<'c'>),
    Whitespace(usize, usize, Mark<'w'>),
    Moved(usize, usize, Mark<'m'>, u32),
}

/// The fixed string that tags a [`Row`] or a [`Span`] tuple.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark<const MARK: char>;

impl<const MARK: char> Serialize for Mark<MARK> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_char(MARK)
    }
}

impl<'de, const MARK: char> Deserialize<'de> for Mark<MARK> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let found = char::deserialize(deserializer)?;
        let mut buffer = [0; 4];
        let expected: &str = MARK.encode_utf8(&mut buffer);
        match found == MARK {
            true => Ok(Self),
            false => Err(D::Error::invalid_value(Unexpected::Char(found), &expected)),
        }
    }
}

impl Structure {
    pub fn new(diff: &Diff, old: &str, new: &str) -> Self {
        let (added, removed) = line_counts(old, new);
        Self {
            version: VERSION,
            engine: engine_name(diff.engine),
            badge: diff.badge().map(str::to_owned),
            stat: Stat { added, removed },
            old_hash: content_hash(old.as_bytes()),
            new_hash: content_hash(new.as_bytes()),
            moves: diff.moves.iter().map(Move::of).collect(),
            hunks: diff
                .hunks
                .iter()
                .zip(diff.folds())
                .map(|(hunk, folds)| Hunk::of(hunk, &folds))
                .collect(),
        }
    }
}

impl View {
    /// The whole of `before` and `after`, as `diff` compared them.
    pub fn new(diff: &Diff, before: String, after: String) -> Self {
        Self {
            structure: Structure::new(diff, &before, &after),
            before,
            after,
            excerpt: None,
        }
    }
}

impl Move {
    fn of(pair: &MovePair) -> Self {
        Self {
            id: pair.id.0,
            before: [pair.before_lines.start, pair.before_lines.end],
            after: [pair.after_lines.start, pair.after_lines.end],
        }
    }
}

impl Hunk {
    fn of(hunk: &DiffHunk, folds: &[Range<usize>]) -> Self {
        let (mut old, mut new) = (hunk.before_start, hunk.after_start);
        let rows = hunk
            .lines
            .iter()
            .map(|line| {
                let row = match line {
                    DiffLine::Unchanged(_) => Row::Unchanged(Mark, old, new),
                    DiffLine::Reindented { before, after } => {
                        Row::Reindented(Mark, old, new, spans(before), spans(after))
                    }
                    DiffLine::Removed(line) => Row::Removed(Mark, old, spans(line)),
                    DiffLine::Added(line) => Row::Added(Mark, new, spans(line)),
                };
                let (before, after) = line.sides();
                old += usize::from(before);
                new += usize::from(after);
                row
            })
            .collect();
        Self {
            before_start: hunk.before_start,
            after_start: hunk.after_start,
            kind: hunk.kind,
            scope: hunk.scope.clone(),
            folds: folds.iter().map(|run| [run.start, run.end]).collect(),
            rows,
        }
    }
}

/// The painted spans of one line in UTF-16 units, adjacent spans of one kind
/// merged.
fn spans(spans: &[DiffSpan]) -> Vec<Span> {
    let mut painted: Vec<(Range<usize>, SpanKind)> = Vec::new();
    let mut start = 0;
    for span in spans {
        let end = start + span.text.encode_utf16().count();
        match painted.last_mut() {
            _ if span.kind == SpanKind::Plain || end == start => {}
            Some((range, kind)) if *kind == span.kind && range.end == start => range.end = end,
            _ => painted.push((start..end, span.kind)),
        }
        start = end;
    }
    painted
        .into_iter()
        .filter_map(|(range, kind)| match kind {
            SpanKind::Plain => None,
            SpanKind::Changed => Some(Span::Changed(range.start, range.end, Mark)),
            SpanKind::Whitespace => Some(Span::Whitespace(range.start, range.end, Mark)),
            SpanKind::Moved(id) => Some(Span::Moved(range.start, range.end, Mark, id.0)),
        })
        .collect()
}

fn engine_name(engine: Engine) -> String {
    match engine {
        Engine::Syntax(Grammar::Tsx) => format!("{SYNTAX}:{TSX}"),
        Engine::Syntax(Grammar::Astro) => format!("{SYNTAX}:{ASTRO}"),
        Engine::Syntax(Grammar::Language(language)) => format!("{SYNTAX}:{}", language.name()),
        Engine::Line(reason) => format!("{LINE}:{}", fallback_name(reason)),
    }
}

fn fallback_name(reason: FallbackReason) -> &'static str {
    match reason {
        FallbackReason::NoGrammar => "no_grammar",
        FallbackReason::FileTooLarge => "file_too_large",
        FallbackReason::LineTooLong => "line_too_long",
        FallbackReason::Minified => "minified",
        FallbackReason::TreeNodes => "tree_nodes",
        FallbackReason::ErrorRatio => "error_ratio",
        FallbackReason::MatchNodes => "match_nodes",
        FallbackReason::WorkLimit => "work_limit",
        FallbackReason::ParseDeadline => "parse_deadline",
        FallbackReason::DiffDeadline => "diff_deadline",
        FallbackReason::Parser => "parser",
    }
}

/// Lowercase hex SHA-256 of `bytes`: the digest the workbench's file reads
/// report and its saves expect, so one client can compare either with the
/// other.
pub fn content_hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::{MoveId, diff_untimed};

    const JSON_ROUND_TRIPS: &str = "a structure must read back exactly as it was written";
    const ROWS_REBUILD: &str = "rows and spans over the two texts must repaint the diff";
    const FEATURE: &str = "the fixture must exercise the feature it is named for";
    const UTF16: &str = "span offsets must count UTF-16 code units";

    /// Each line of a diff as (row tag, old line, new line, painted chars),
    /// one painted entry per char of the line on the side it is drawn from.
    type Painted = Vec<(char, Option<usize>, Option<usize>, Vec<(char, SpanKind)>)>;

    fn painted_from_diff(diff: &Diff) -> Painted {
        let paint = |spans: &[DiffSpan]| {
            spans
                .iter()
                .flat_map(|span| span.text.chars().map(move |c| (c, span.kind)))
                .collect::<Vec<_>>()
        };
        diff.hunks
            .iter()
            .flat_map(|hunk| {
                let (mut old, mut new) = (hunk.before_start, hunk.after_start);
                hunk.lines.iter().map(move |line| {
                    let row = match line {
                        DiffLine::Unchanged(text) => (
                            '=',
                            Some(old),
                            Some(new),
                            text.chars().map(|c| (c, SpanKind::Plain)).collect(),
                        ),
                        DiffLine::Reindented { before, after } => (
                            '~',
                            Some(old),
                            Some(new),
                            [paint(before), paint(after)].concat(),
                        ),
                        DiffLine::Removed(spans) => ('-', Some(old), None, paint(spans)),
                        DiffLine::Added(spans) => ('+', None, Some(new), paint(spans)),
                    };
                    let (before, after) = line.sides();
                    old += usize::from(before);
                    new += usize::from(after);
                    row
                })
            })
            .collect()
    }

    fn painted_from_structure(structure: &Structure, old: &str, new: &str) -> Painted {
        let old: Vec<&str> = old.lines().collect();
        let new: Vec<&str> = new.lines().collect();
        let paint = |text: &str, spans: &[Span]| {
            let mut offset = 0;
            text.chars()
                .map(|c| {
                    let kind = spans
                        .iter()
                        .find_map(|span| {
                            let (start, end, kind) = match *span {
                                Span::Changed(start, end, _) => (start, end, SpanKind::Changed),
                                Span::Whitespace(start, end, _) => {
                                    (start, end, SpanKind::Whitespace)
                                }
                                Span::Moved(start, end, _, id) => {
                                    (start, end, SpanKind::Moved(MoveId(id)))
                                }
                            };
                            (start..end).contains(&offset).then_some(kind)
                        })
                        .unwrap_or(SpanKind::Plain);
                    offset += c.len_utf16();
                    (c, kind)
                })
                .collect::<Vec<_>>()
        };
        structure
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.rows)
            .map(|row| match row {
                Row::Unchanged(_, before, after) => (
                    '=',
                    Some(*before),
                    Some(*after),
                    paint(old[before - 1], &[]),
                ),
                Row::Reindented(_, before, after, before_spans, after_spans) => (
                    '~',
                    Some(*before),
                    Some(*after),
                    [
                        paint(old[before - 1], before_spans),
                        paint(new[after - 1], after_spans),
                    ]
                    .concat(),
                ),
                Row::Removed(_, before, spans) => {
                    ('-', Some(*before), None, paint(old[before - 1], spans))
                }
                Row::Added(_, after, spans) => {
                    ('+', None, Some(*after), paint(new[after - 1], spans))
                }
            })
            .collect()
    }

    fn has_moves(structure: &Structure) -> bool {
        !structure.moves.is_empty()
    }

    fn has_reindent(structure: &Structure) -> bool {
        structure
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.rows)
            .any(|row| matches!(row, Row::Reindented(..)))
    }

    fn has_folds(structure: &Structure) -> bool {
        structure.hunks.iter().any(|hunk| !hunk.folds.is_empty())
    }

    fn has_changed_span(structure: &Structure) -> bool {
        structure
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.rows)
            .filter_map(|row| match row {
                Row::Added(_, _, spans) => Some(spans),
                _ => None,
            })
            .flatten()
            .any(|span| matches!(span, Span::Changed(..)))
    }

    fn rust_block(margin: &str) -> String {
        (0..6)
            .map(|index| format!("{margin}let value_{index} = compute({index});\n"))
            .collect()
    }

    #[test_case(
        "lib.rs",
        "fn main() {\n    let total = 1;\n}\n",
        "fn main() {\n    let total = 2;\n}\n",
        "syntax:rust",
        has_changed_span;
        "syntax engine"
    )]
    #[test_case(
        "notes.txt",
        "alpha\nbeta\ngamma\n",
        "alpha\nbeta café 😀\ngamma\n",
        "line:no_grammar",
        has_changed_span;
        "line fallback"
    )]
    #[test_case(
        "lib.rs",
        "fn first() {\n    one();\n    two();\n    three();\n}\n\nfn middle() {}\n\nfn last() {}\n",
        "fn middle() {}\n\nfn last() {}\n\nfn first() {\n    one();\n    two();\n    three();\n}\n",
        "syntax:rust",
        has_moves;
        "moves"
    )]
    #[test_case(
        "notes.txt",
        "start\nkeep\n    indented\nend\n",
        "start\nkeep\n        indented\nend\n",
        "line:no_grammar",
        has_reindent;
        "reindent"
    )]
    #[test_case(
        "lib.rs",
        &format!("fn main() {{\n{}}}\n", rust_block("    ")),
        &format!("fn main() {{\n    {{\n{}    }}\n}}\n", rust_block("        ")),
        "syntax:rust",
        has_folds;
        "folds"
    )]
    fn round_trips(
        path: &str,
        old: &str,
        new: &str,
        engine: &str,
        exercises: fn(&Structure) -> bool,
    ) {
        let diff = diff_untimed(Some(Path::new(path)), old, new);
        let structure = Structure::new(&diff, old, new);
        assert_eq!(structure.engine, engine);
        assert!(exercises(&structure), "{FEATURE}: {structure:#?}");
        let json = serde_json::to_string(&structure).unwrap();
        assert_eq!(
            serde_json::from_str::<Structure>(&json).unwrap(),
            structure,
            "{JSON_ROUND_TRIPS}"
        );
        assert_eq!(
            painted_from_structure(&structure, old, new),
            painted_from_diff(&diff),
            "{ROWS_REBUILD}"
        );
        let folds: Vec<Vec<[usize; 2]>> = diff
            .folds()
            .iter()
            .map(|runs| runs.iter().map(|run| [run.start, run.end]).collect())
            .collect();
        let sent: Vec<Vec<[usize; 2]>> = structure
            .hunks
            .iter()
            .map(|hunk| hunk.folds.clone())
            .collect();
        assert_eq!(sent, folds);
    }

    #[test_case(&[("é😀", SpanKind::Plain), ("x", SpanKind::Changed)], &[Span::Changed(3, 4, Mark)]; "astral plane counts two units")]
    #[test_case(&[("日本", SpanKind::Changed), ("語", SpanKind::Changed)], &[Span::Changed(0, 3, Mark)]; "adjacent kinds merge")]
    #[test_case(&[("  ", SpanKind::Whitespace), ("ü", SpanKind::Plain), ("", SpanKind::Changed)], &[Span::Whitespace(0, 2, Mark)]; "empty spans dropped")]
    #[test_case(&[("𝔸", SpanKind::Moved(MoveId(3))), ("b", SpanKind::Changed)], &[Span::Moved(0, 2, Mark, 3), Span::Changed(2, 3, Mark)]; "moved keeps its id")]
    fn counts_utf16_units(parts: &[(&str, SpanKind)], expected: &[Span]) {
        let parts: Vec<DiffSpan> = parts
            .iter()
            .map(|&(text, kind)| DiffSpan {
                text: text.to_owned(),
                kind,
            })
            .collect();
        assert_eq!(spans(&parts), expected, "{UTF16}");
    }

    #[test_case((); "compact tuples")]
    fn writes_compact_tuples(_: ()) {
        let (old, new) = ("a\nb\n", "a\nc\n");
        let structure = Structure::new(&diff_untimed(None, old, new), old, new);
        assert_eq!(
            serde_json::to_value(&structure).unwrap(),
            json!({
                "version": VERSION,
                "engine": "line:no_grammar",
                "stat": {"added": 1, "removed": 1},
                "old_hash": content_hash(old.as_bytes()),
                "new_hash": content_hash(new.as_bytes()),
                "moves": [],
                "hunks": [{
                    "before_start": 1,
                    "after_start": 1,
                    "kind": "Edited",
                    "folds": [],
                    "rows": [["=", 1, 1], ["-", 2, [[0, 1, "c"]]], ["+", 2, [[0, 1, "c"]]]],
                }],
            })
        );
    }

    #[test_case(r#"["=", 1, 2]"#, Some(Row::Unchanged(Mark, 1, 2)); "unchanged")]
    #[test_case(r#"["~", 1, 2, [[0, 4, "w"]], []]"#, Some(Row::Reindented(Mark, 1, 2, vec![Span::Whitespace(0, 4, Mark)], Vec::new())); "reindented")]
    #[test_case(r#"["+", 3, [[1, 2, "m", 7]]]"#, Some(Row::Added(Mark, 3, vec![Span::Moved(1, 2, Mark, 7)])); "added")]
    #[test_case(r#"["?", 1, 2]"#, None; "unknown tag")]
    #[test_case(r#"["-", 1, [[0, 1, "m"]]]"#, None; "move without id")]
    fn reads_rows(json: &str, expected: Option<Row>) {
        assert_eq!(serde_json::from_str::<Row>(json).ok(), expected);
    }

    #[test_case(b"", "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"; "empty")]
    #[test_case(b"abc", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"; "abc")]
    fn hashes_as_hex_sha256(bytes: &[u8], expected: &str) {
        assert_eq!(content_hash(bytes), expected);
    }
}
