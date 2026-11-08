//! Golden fixtures for the diff engines: the parser for the marked-up format in
//! `tests/golden/<lang>/<case>.<ext>.golden`, and the labeller that turns a
//! [`Diff`] into the same per-byte labels so the two can be compared.
//!
//! Shared by `tests/golden.rs`, `examples/diff_eval.rs` and `benches/syntax.rs`
//! through `#[path]`, because a test-support module cannot be a dependency.
//!
//! A newline takes a label only on a removed or added line every byte of which
//! is labelled, and then takes the last byte's label. An empty removed or added
//! line takes its last span's kind, or counts as changed when it has no spans.
//! A `\r` before the newline is labelled with it.

#![allow(
    dead_code,
    reason = "each includer uses a different part of the module"
)]

use std::fmt::{self, Display, Formatter};
use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use caudra_diff::{Diff, DiffLine, DiffSpan, SpanKind, span_text};

pub const GOLDEN_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden");
pub const GOLDEN_SUFFIX: &str = ".golden";
pub const BEFORE_SEPARATOR: &str = "=== before\n";
pub const AFTER_SEPARATOR: &str = "=== after\n";
const DELIMITER_BYTES: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Label {
    Unchanged,
    Changed,
    Whitespace,
    Moved,
}

impl Label {
    fn of(kind: SpanKind) -> Self {
        match kind {
            SpanKind::Plain => Self::Unchanged,
            SpanKind::Changed => Self::Changed,
            SpanKind::Whitespace => Self::Whitespace,
            SpanKind::Moved(_) => Self::Moved,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Before,
    After,
}

impl Side {
    pub const BOTH: [Self; 2] = [Self::Before, Self::After];

    pub fn index(self) -> usize {
        self as usize
    }
}

impl Display for Side {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Before => "before",
            Self::After => "after",
        })
    }
}

struct Marker {
    open: &'static str,
    close: &'static str,
    label: Label,
    side: Option<Side>,
}

const MARKERS: [Marker; 4] = [
    Marker {
        open: "[-",
        close: "-]",
        label: Label::Changed,
        side: Some(Side::Before),
    },
    Marker {
        open: "{+",
        close: "+}",
        label: Label::Changed,
        side: Some(Side::After),
    },
    Marker {
        open: "<~",
        close: "~>",
        label: Label::Moved,
        side: None,
    },
    Marker {
        open: "[_",
        close: "_]",
        label: Label::Whitespace,
        side: None,
    },
];

/// One side's source with every byte labelled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Labelled {
    pub text: String,
    pub labels: Vec<Label>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Golden {
    pub sides: [Labelled; 2],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invalid {
    MissingBefore,
    MissingAfter,
    ExtraSeparator,
    WrongSide(&'static str, Side),
    Nested(&'static str),
    Unclosed(&'static str),
    StrayClose(&'static str),
    Empty(&'static str),
    DelimiterInSource(&'static str),
    NewlineLabel,
}

impl Display for Invalid {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingBefore => write!(f, "the file must start with `{}`", BEFORE_SEPARATOR.trim_end()),
            Self::MissingAfter => write!(f, "no `{}` line", AFTER_SEPARATOR.trim_end()),
            Self::ExtraSeparator => f.write_str("a separator line appears more than once"),
            Self::WrongSide(open, side) => write!(f, "`{open}` cannot mark the {side} side"),
            Self::Nested(open) => write!(f, "`{open}` cannot nest here; only changes and whitespace sit inside a move"),
            Self::Unclosed(open) => write!(f, "`{open}` is never closed"),
            Self::StrayClose(close) => write!(f, "`{close}` closes no open marker"),
            Self::Empty(open) => write!(f, "`{open}` marks nothing"),
            Self::DelimiterInSource(delimiter) => write!(f, "the source contains the delimiter `{delimiter}`"),
            Self::NewlineLabel => f.write_str(
                "a line ending is labelled only when every byte of its line is, and then like the last one",
            ),
        }
    }
}

/// Why a golden file is rejected, at a byte offset of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoldenError {
    pub offset: usize,
    pub invalid: Invalid,
}

impl Display for GoldenError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "byte {}: {}", self.offset, self.invalid)
    }
}

pub fn parse(file: &str) -> Result<Golden, GoldenError> {
    let error = |offset, invalid| GoldenError { offset, invalid };
    let Some(rest) = file.strip_prefix(BEFORE_SEPARATOR) else {
        return Err(error(0, Invalid::MissingBefore));
    };
    let before_start = BEFORE_SEPARATOR.len();
    let Some(&split) = line_offsets(rest, AFTER_SEPARATOR).first() else {
        return Err(error(before_start, Invalid::MissingAfter));
    };
    let before_text = &rest[..split];
    let after_start = before_start + split + AFTER_SEPARATOR.len();
    let after_text = &file[after_start..];
    let extra = [
        (before_text, before_start, BEFORE_SEPARATOR),
        (after_text, after_start, BEFORE_SEPARATOR),
        (after_text, after_start, AFTER_SEPARATOR),
    ]
    .into_iter()
    .flat_map(|(text, base, line)| {
        line_offsets(text, line)
            .into_iter()
            .map(move |offset| base + offset)
    })
    .min();
    if let Some(offset) = extra {
        return Err(error(offset, Invalid::ExtraSeparator));
    }
    Ok(Golden {
        sides: [
            parse_side(before_text, before_start, Side::Before)?,
            parse_side(after_text, after_start, Side::After)?,
        ],
    })
}

/// Offsets of every line of `text` that is exactly `line`.
fn line_offsets(text: &str, line: &str) -> Vec<usize> {
    let mut offsets = Vec::new();
    let mut start = 0;
    while start < text.len() {
        if text[start..].starts_with(line) {
            offsets.push(start);
        }
        start += text[start..]
            .find('\n')
            .map_or(text.len(), |newline| newline + 1);
    }
    offsets
}

fn delimiter_at(bytes: &[u8], at: usize) -> Option<&'static str> {
    let window = bytes.get(at..at + DELIMITER_BYTES)?;
    MARKERS
        .iter()
        .flat_map(|marker| [marker.open, marker.close])
        .find(|delimiter| delimiter.as_bytes() == window)
}

/// A marker still open while a side is read: where it opened in the file, and
/// the first source byte it labels.
struct Open {
    marker: &'static Marker,
    opened_at: usize,
    first_byte: usize,
}

fn parse_side(text: &str, base: usize, side: Side) -> Result<Labelled, GoldenError> {
    let error = |offset, invalid| GoldenError { offset, invalid };
    let bytes = text.as_bytes();
    let mut source = Vec::with_capacity(bytes.len());
    let mut labels = Vec::with_capacity(bytes.len());
    let mut origins = Vec::with_capacity(bytes.len());
    let mut open: Vec<Open> = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let file_offset = base + at;
        if let Some(innermost) = open.last()
            && bytes[at..].starts_with(innermost.marker.close.as_bytes())
        {
            if source.len() == innermost.first_byte {
                return Err(error(
                    innermost.opened_at,
                    Invalid::Empty(innermost.marker.open),
                ));
            }
            open.pop();
            at += DELIMITER_BYTES;
            continue;
        }
        if let Some(marker) = MARKERS
            .iter()
            .find(|marker| bytes[at..].starts_with(marker.open.as_bytes()))
        {
            if marker.side.is_some_and(|only| only != side) {
                return Err(error(file_offset, Invalid::WrongSide(marker.open, side)));
            }
            let nests = match open.as_slice() {
                [] => true,
                [outer] => outer.marker.label == Label::Moved && marker.label != Label::Moved,
                _ => false,
            };
            if !nests {
                return Err(error(file_offset, Invalid::Nested(marker.open)));
            }
            open.push(Open {
                marker,
                opened_at: file_offset,
                first_byte: source.len(),
            });
            at += DELIMITER_BYTES;
            continue;
        }
        if let Some(marker) = MARKERS
            .iter()
            .find(|marker| bytes[at..].starts_with(marker.close.as_bytes()))
        {
            return Err(error(file_offset, Invalid::StrayClose(marker.close)));
        }
        source.push(bytes[at]);
        labels.push(
            open.last()
                .map_or(Label::Unchanged, |innermost| innermost.marker.label),
        );
        origins.push(file_offset);
        at += 1;
    }
    if let Some(outermost) = open.first() {
        return Err(error(
            outermost.opened_at,
            Invalid::Unclosed(outermost.marker.open),
        ));
    }
    if let Some((at, delimiter)) =
        (0..source.len()).find_map(|at| Some((at, delimiter_at(&source, at)?)))
    {
        return Err(error(origins[at], Invalid::DelimiterInSource(delimiter)));
    }
    let text =
        String::from_utf8(source).expect("markers are ASCII, so stripping them keeps UTF-8 valid");
    if let Some(at) = misplaced_newline_label(&text, &labels) {
        return Err(error(origins[at], Invalid::NewlineLabel));
    }
    Ok(Labelled { text, labels })
}

/// The first terminator byte labelled where no engine could label it: on a
/// line with an unlabelled byte, or unlike the line's last byte.
fn misplaced_newline_label(text: &str, labels: &[Label]) -> Option<usize> {
    lines(text).into_iter().find_map(|line| {
        let content = &labels[line.content.clone()];
        let allowed = match content.last() {
            Some(&last) if content.iter().all(|&label| label != Label::Unchanged) => Some(last),
            Some(_) => None,
            None => labels.get(line.content.end).copied(),
        };
        (line.content.end..line.end)
            .find(|&at| labels[at] != Label::Unchanged && Some(labels[at]) != allowed)
            .or_else(|| {
                let terminator = &labels[line.content.end..line.end];
                terminator
                    .windows(2)
                    .any(|pair| pair[0] != pair[1])
                    .then_some(line.content.end)
            })
    })
}

/// The marked-up form of `labels` over `text`, one marker per run, which
/// [`parse`] reads back to the same labels.
pub fn render(text: &str, labels: &[Label], side: Side) -> String {
    let mut out = String::with_capacity(text.len());
    let mut start = 0;
    while start < text.len() {
        let label = labels[start];
        let end = (start..text.len())
            .find(|&at| labels[at] != label)
            .unwrap_or(text.len());
        let marker = MARKERS
            .iter()
            .find(|marker| marker.label == label && marker.side.is_none_or(|only| only == side));
        match marker {
            Some(marker) => {
                out.push_str(marker.open);
                out.push_str(&text[start..end]);
                out.push_str(marker.close);
            }
            None => out.push_str(&text[start..end]),
        }
        start = end;
    }
    out
}

/// One line of a side: its text, and its terminator (`\n` or `\r\n`, or
/// nothing on an unterminated last line), split the way `str::lines` splits.
pub struct Line {
    pub content: Range<usize>,
    pub end: usize,
}

pub fn lines(text: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let (content_end, end) = match text[start..].find('\n') {
            Some(newline) => {
                let newline = start + newline;
                let content_end = match text[..newline].ends_with('\r') {
                    true => newline - 1,
                    false => newline,
                };
                (content_end, newline + 1)
            }
            None => (text.len(), text.len()),
        };
        lines.push(Line {
            content: start..content_end,
            end,
        });
        start = end;
    }
    lines
}

/// The per-byte labels `diff` gives each side of the text it was computed from.
pub fn diff_labels(diff: &Diff, before: &str, after: &str) -> [Vec<Label>; 2] {
    let texts = [before, after];
    let line_tables = texts.map(lines);
    let mut labels = texts.map(|text| vec![Label::Unchanged; text.len()]);
    for hunk in &diff.hunks {
        let mut next = [hunk.before_start - 1, hunk.after_start - 1];
        for line in &hunk.lines {
            let painted: [Option<(&[DiffSpan], bool)>; 2] = match line {
                DiffLine::Unchanged(_) => [None, None],
                DiffLine::Reindented { before, after } => {
                    [Some((before, false)), Some((after, false))]
                }
                DiffLine::Removed(spans) => [Some((spans, true)), None],
                DiffLine::Added(spans) => [None, Some((spans, true))],
            };
            let (on_before, on_after) = line.sides();
            for (side, present) in Side::BOTH.into_iter().zip([on_before, on_after]) {
                let index = side.index();
                if let Some((spans, one_sided)) = painted[index] {
                    let row = &line_tables[index][next[index]];
                    paint(
                        &mut labels[index],
                        texts[index],
                        row,
                        spans,
                        one_sided,
                        side,
                    );
                }
                next[index] += usize::from(present);
            }
        }
    }
    labels
}

fn paint(
    labels: &mut [Label],
    text: &str,
    line: &Line,
    spans: &[DiffSpan],
    one_sided: bool,
    side: Side,
) {
    let content = &text[line.content.clone()];
    assert_eq!(
        span_text(spans),
        content,
        "the {side} line at byte {} must be rebuilt by its spans",
        line.content.start
    );
    let mut at = line.content.start;
    for span in spans {
        labels[at..at + span.text.len()].fill(Label::of(span.kind));
        at += span.text.len();
    }
    if !one_sided {
        return;
    }
    let line_labels = &labels[line.content.clone()];
    let terminator = match line_labels.last() {
        Some(&last) if line_labels.iter().all(|&label| label != Label::Unchanged) => last,
        Some(_) => Label::Unchanged,
        None => spans
            .last()
            .map_or(Label::Changed, |span| Label::of(span.kind)),
    };
    labels[line.content.end..line.end].fill(terminator);
}

pub fn mismatches(expected: &[Label], actual: &[Label]) -> usize {
    expected
        .iter()
        .zip(actual)
        .filter(|(expected, actual)| expected != actual)
        .count()
}

/// A golden file: `name` is `<lang>/<case>.<ext>` and `path` the file name the
/// engine is handed, so the extension picks the grammar.
pub struct Case {
    pub name: String,
    pub lang: String,
    pub path: PathBuf,
    pub golden: Golden,
}

impl Case {
    pub fn side(&self, side: Side) -> &str {
        &self.golden.sides[side.index()].text
    }

    pub fn bytes(&self) -> usize {
        Side::BOTH.iter().map(|&side| self.side(side).len()).sum()
    }

    /// The labels `diff` gives this case, and how many bytes differ from the golden.
    pub fn score(&self, diff: &Diff) -> ([Vec<Label>; 2], usize) {
        let actual = diff_labels(diff, self.side(Side::Before), self.side(Side::After));
        let score = Side::BOTH
            .iter()
            .map(|&side| {
                mismatches(
                    &self.golden.sides[side.index()].labels,
                    &actual[side.index()],
                )
            })
            .sum();
        (actual, score)
    }
}

#[derive(Debug)]
pub enum LoadError {
    Io(PathBuf, io::Error),
    Invalid(PathBuf, GoldenError),
}

impl Display for LoadError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(path, error) => write!(f, "{}: {error}", path.display()),
            Self::Invalid(path, error) => write!(f, "{}: {error}", path.display()),
        }
    }
}

/// Every golden under `dir`, sorted by name.
pub fn load_cases(dir: &Path) -> Result<Vec<Case>, LoadError> {
    let io_error = |path: &Path| {
        let path = path.to_owned();
        move |error| LoadError::Io(path, error)
    };
    let mut files = Vec::new();
    for lang in sorted_entries(dir).map_err(io_error(dir))? {
        if lang.is_dir() {
            files.extend(sorted_entries(&lang).map_err(io_error(&lang))?);
        }
    }
    let mut cases = Vec::new();
    for file in files {
        let Some(stem) = file
            .file_name()
            .and_then(|name| name.to_str()?.strip_suffix(GOLDEN_SUFFIX))
        else {
            continue;
        };
        let lang = file
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        let text = fs::read_to_string(&file).map_err(io_error(&file))?;
        let golden = parse(&text).map_err(|error| LoadError::Invalid(file.clone(), error))?;
        cases.push(Case {
            name: format!("{lang}/{stem}"),
            lang,
            path: PathBuf::from(stem),
            golden,
        });
    }
    Ok(cases)
}

fn sorted_entries(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut entries = fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort();
    Ok(entries)
}
