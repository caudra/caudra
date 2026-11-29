//! Single source of truth for turning `(before, after)` file snapshots into
//! structured hunks and unified text. `ToolOutput::Diff` only stores the two
//! snapshots; display text, hunks, and syntax-aware rendering are all derived
//! from them, so they cannot drift out of sync with what was written to disk.
//!
//! Lines are aligned on their *trimmed* content, the way VS Code's
//! `DefaultLinesDiffComputer` hashes them. Re-indenting a block therefore keeps
//! its lines matched instead of re-emitting every one of them as a deletion and
//! an insertion, which is the difference between a five-line insertion and a
//! thirty-line wall for the commonest edit a coding agent makes.

use std::fmt::{self, Display, Formatter, Write};
use std::ops::Range;
use std::path::Path;

use serde::{Deserialize, Serialize};
use similar::{ChangeTag, TextDiff};
use workcell_syntax_runtime::{SyntaxError, SyntaxRuntime};

use syntax::Budget;

mod line;
mod line_moves;
mod merge;
pub mod patch;
mod syntax;
pub mod wire;

pub use line::compute_hunks;
pub use merge::{Merge, MergeRegion, RegionKind, Take, merge3};
pub use syntax::language::Grammar;

const MOVED_FROM: &str = "moved from L";
const MOVED_TO: &str = "moved to L";
const WHITESPACE_ONLY: &str = "whitespace only";
const FORMATTING_ONLY: &str = "formatting only";
const MOVED_ONLY: &str = "moved";
const REWRITTEN: &str = "rewritten";
const REFORMATTED: &str = "lines reformatted";
const FILE_TOO_LARGE: &str = "the file is too large";
const LINE_TOO_LONG: &str = "a line is too long";
const MINIFIED: &str = "the file looks minified";
const CHANGE_TOO_LARGE: &str = "the change is too large";
const PARSE_TOO_SLOW: &str = "parsing took too long";
const DIFF_TOO_SLOW: &str = "the comparison took too long";
const PARSE_ERRORS: &str = "the file did not parse cleanly";
const UNPARSED: &str = "the file did not parse";
const PARSER_FAULT: &str = "the parser failed on this file";

/// The fewest rows a renderer folds into one summary row. A shorter run would
/// save one or two rows at the price of a click to read them, and a run as
/// short as the three context lines around it is quicker read than opened.
pub const MIN_FOLDED_LINES: usize = 4;

/// Raised whenever the engine or its budget can draw another diff of the same
/// texts, so a cache that outlives the process, such as a browser's, drops
/// what an older engine drew.
pub const ENGINE_REVISION: u32 = 1;

/// Links the two ends of one moved block: every span of it carries the same id
/// on both sides, and its [`MovePair`] says where each end sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MoveId(u32);

/// What a renderer paints a span as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpanKind {
    Plain,
    /// Text that differs from the counterpart line.
    Changed,
    /// A margin that differs from the counterpart line's.
    Whitespace,
    Moved(MoveId),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffSpan {
    pub text: String,
    pub kind: SpanKind,
}

impl DiffSpan {
    pub(crate) fn plain(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            kind: SpanKind::Plain,
        }
    }

    pub(crate) fn one(text: &str) -> Vec<Self> {
        vec![Self::plain(text)]
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DiffLine {
    Unchanged(String),
    /// Two lines the alignment matched whose bytes still differ, which after a
    /// trimmed-key alignment can only be indentation or trailing whitespace.
    /// One rendered row; [`unified_text`] still writes the `-`/`+` pair so the
    /// patch it produces stays a faithful record of the bytes.
    Reindented {
        before: Vec<DiffSpan>,
        after: Vec<DiffSpan>,
    },
    Added(Vec<DiffSpan>),
    Removed(Vec<DiffSpan>),
}

impl DiffLine {
    /// Whether the line occupies a row on the before side, the after side, or
    /// both, which is what a renderer numbers its gutter from.
    pub fn sides(&self) -> (bool, bool) {
        match self {
            Self::Unchanged(_) | Self::Reindented { .. } => (true, true),
            Self::Added(_) => (false, true),
            Self::Removed(_) => (true, false),
        }
    }

    fn is_moved(&self) -> bool {
        match self {
            Self::Added(spans) | Self::Removed(spans) => is_moved_line(spans),
            Self::Unchanged(_) | Self::Reindented { .. } => false,
        }
    }
}

/// What one line of a diff amounts to. Every changed line that did not move
/// is exactly one of blank, format, or content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineClass {
    Unchanged,
    Moved,
    Blank,
    /// Only its layout changed: a reindent, or a line whose every token the
    /// syntax engine matched, so only its line breaks or spacing moved.
    Format,
    Content,
}

impl LineClass {
    pub fn of(line: &DiffLine, engine: Engine) -> Self {
        let spans = match line {
            DiffLine::Unchanged(_) => return Self::Unchanged,
            DiffLine::Reindented { .. } => return Self::Format,
            DiffLine::Removed(spans) | DiffLine::Added(spans) => spans,
        };
        if is_moved_line(spans) {
            Self::Moved
        } else if spans.iter().all(|span| span.text.trim().is_empty()) {
            Self::Blank
        } else if changes_content(spans, engine) {
            Self::Content
        } else {
            Self::Format
        }
    }
}

/// Whether a removed or added line changes content rather than layout: it
/// emphasizes non-whitespace text, or it is a line-engine whole-line insertion
/// or deletion, which the line engine leaves entirely plain.
fn changes_content(spans: &[DiffSpan], engine: Engine) -> bool {
    spans
        .iter()
        .any(|span| matches!(span.kind, SpanKind::Changed) && !span.text.trim().is_empty())
        || (matches!(engine, Engine::Line(_))
            && spans
                .iter()
                .all(|span| matches!(span.kind, SpanKind::Plain)))
}

/// The maximal runs of `lines` that only changed layout. A blank line, changed
/// or not, may sit inside a run but never opens or closes one.
pub fn format_runs(lines: &[DiffLine], engine: Engine) -> Vec<Range<usize>> {
    let mut runs = Vec::new();
    let mut open: Option<Range<usize>> = None;
    for (index, line) in lines.iter().enumerate() {
        let class = LineClass::of(line, engine);
        let blank = class == LineClass::Blank
            || matches!(line, DiffLine::Unchanged(text) if text.trim().is_empty());
        match (class, open.as_mut()) {
            (LineClass::Format, Some(run)) => run.end = index + 1,
            (LineClass::Format, None) => open = Some(index..index + 1),
            _ if blank => {}
            _ => runs.extend(open.take()),
        }
    }
    runs.extend(open);
    runs
}

/// The summary row a folded run is drawn as.
pub fn reformatted(rows: usize) -> String {
    format!("{rows} {REFORMATTED}")
}

/// What a hunk's changed lines amount to, for a reader deciding how closely to
/// look at it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChangeKind {
    Whitespace,
    Formatting,
    Moved,
    Rewritten,
    Edited,
}

impl ChangeKind {
    pub(crate) fn of(lines: &[DiffLine]) -> Self {
        let mut changed = lines
            .iter()
            .filter(|line| !matches!(line, DiffLine::Unchanged(_)));
        if changed
            .clone()
            .all(|line| matches!(line, DiffLine::Reindented { .. }))
        {
            Self::Whitespace
        } else if changed.all(DiffLine::is_moved) {
            Self::Moved
        } else {
            Self::Edited
        }
    }
}

/// A contiguous group of changes plus surrounding context. `before_start` and
/// `after_start` are 1-indexed and let the renderer position two highlighters
/// (one walking `before`, one walking `after`) so removed lines are highlighted
/// in the old file's parser state and added lines in the new file's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffHunk {
    pub before_start: usize,
    pub after_start: usize,
    pub lines: Vec<DiffLine>,
    pub kind: ChangeKind,
    /// The first line of the innermost definition around the hunk's first
    /// change whose header the hunk's context does not already show.
    pub scope: Option<String>,
}

/// The two ends of one moved block, as 1-indexed line ranges of each file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovePair {
    pub id: MoveId,
    pub before_lines: Range<usize>,
    pub after_lines: Range<usize>,
}

/// Why the line engine drew a diff rather than a syntax-aware one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackReason {
    NoGrammar,
    FileTooLarge,
    LineTooLong,
    Minified,
    TreeNodes,
    ErrorRatio,
    MatchNodes,
    WorkLimit,
    ParseDeadline,
    DiffDeadline,
    Parser,
    /// The syntax guest trapped, returned output the host refused, or
    /// refused the file.
    ParserFault,
}

impl FallbackReason {
    /// Why a reader sees a line diff of a file the syntax engine reads, or
    /// `None` when no grammar reads it and a line diff is all there could be.
    pub fn explanation(self) -> Option<&'static str> {
        match self {
            Self::NoGrammar => None,
            Self::FileTooLarge => Some(FILE_TOO_LARGE),
            Self::LineTooLong => Some(LINE_TOO_LONG),
            Self::Minified => Some(MINIFIED),
            Self::TreeNodes | Self::MatchNodes | Self::WorkLimit => Some(CHANGE_TOO_LARGE),
            Self::ParseDeadline => Some(PARSE_TOO_SLOW),
            Self::DiffDeadline => Some(DIFF_TOO_SLOW),
            Self::ErrorRatio => Some(PARSE_ERRORS),
            Self::Parser => Some(UNPARSED),
            Self::ParserFault => Some(PARSER_FAULT),
        }
    }
}

/// How long a caller can wait for the syntax engine before the line engine
/// draws the diff instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Effort {
    /// A diff a reader opened, worked out once per pair of texts.
    Full,
    /// A diff redrawn whenever a draft rests, which has to keep up with
    /// typing.
    Live,
}

/// What one syntax diff spent: budget steps, the larger side's tree nodes, and
/// the nodes top-down matching left unmatched on both sides.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cost {
    pub work: usize,
    pub tree_nodes: usize,
    pub unmatched_nodes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Syntax(Grammar),
    Line(FallbackReason),
}

/// What a reader is shown: the hunks, and the blocks that moved between them.
#[derive(Debug, Clone, PartialEq)]
pub struct Diff {
    pub hunks: Vec<DiffHunk>,
    pub moves: Vec<MovePair>,
    pub engine: Engine,
}

impl Diff {
    /// What a renderer labels the whole change with, when every hunk is the
    /// same kind of change and that kind is not an ordinary edit.
    pub fn badge(&self) -> Option<&'static str> {
        let (first, rest) = self.hunks.split_first()?;
        if rest.iter().any(|hunk| hunk.kind != first.kind) {
            return None;
        }
        match first.kind {
            ChangeKind::Whitespace => Some(WHITESPACE_ONLY),
            ChangeKind::Formatting => Some(FORMATTING_ONLY),
            ChangeKind::Moved => Some(MOVED_ONLY),
            ChangeKind::Rewritten => Some(REWRITTEN),
            ChangeKind::Edited => None,
        }
    }

    /// The runs of each hunk's lines a renderer may draw as one summary row:
    /// [`format_runs`] of at least [`MIN_FOLDED_LINES`] rows. Only the syntax
    /// engine's rows fold, and never in a language whose margins carry
    /// meaning, where a reindent can change what the code does.
    pub fn folds(&self) -> Vec<Vec<Range<usize>>> {
        let foldable = matches!(self.engine, Engine::Syntax(grammar) if !grammar.margin_matters());
        self.hunks
            .iter()
            .map(|hunk| match foldable {
                true => format_runs(&hunk.lines, self.engine)
                    .into_iter()
                    .filter(|run| run.len() >= MIN_FOLDED_LINES)
                    .collect(),
                false => Vec::new(),
            })
            .collect()
    }
}

/// The diff a renderer draws. Supported paths use syntax matching within a
/// bounded budget; unsupported or unaffordable inputs use the line engine.
pub fn diff(path: Option<&Path>, before: &str, after: &str) -> Diff {
    diff_with(path, before, after, Effort::Full)
}

/// [`diff`] within the budget `effort` names.
pub fn diff_with(path: Option<&Path>, before: &str, after: &str, effort: Effort) -> Diff {
    diff_within(
        path,
        before,
        after,
        &mut Budget::new(effort),
        SyntaxRuntime::shared,
    )
}

/// `diff` held to its size and work limits but not to the clock, so a test
/// or the `diff_eval` example gets the same answer on any machine or build.
pub fn diff_untimed(path: Option<&Path>, before: &str, after: &str) -> Diff {
    diff_within(
        path,
        before,
        after,
        &mut Budget::deterministic(),
        SyntaxRuntime::shared,
    )
}

/// `diff` with only the size gates in force, and what the syntax engine
/// spent, so `diff_eval` can show how far a pair is from each limit.
pub fn diff_unbounded(path: Option<&Path>, before: &str, after: &str) -> (Diff, Cost) {
    let mut budget = Budget::unbounded();
    let diff = diff_within(path, before, after, &mut budget, SyntaxRuntime::shared);
    (diff, budget.cost)
}

fn diff_within(
    path: Option<&Path>,
    before: &str,
    after: &str,
    budget: &mut Budget,
    runtime: impl FnOnce() -> Result<SyntaxRuntime, SyntaxError>,
) -> Diff {
    let (result, parsed) = syntax::diff(path, before, after, budget, runtime);
    let mut diff = result.unwrap_or_else(|reason| {
        let mut hunks = compute_hunks(before, after);
        let moves = line_moves::line_moves(&mut hunks);
        Diff {
            hunks,
            moves,
            engine: Engine::Line(reason),
        }
    });
    if let (Some(parsed), Some(path)) = (parsed, path) {
        parsed.annotate(path, before, after, &mut diff.hunks);
    }
    diff
}

/// Where the other end of a moved block sits, which the first line of each end
/// names so the move reads without its colour.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Counterpart {
    /// Drawn on the after side: the line the block started on before.
    From(usize),
    /// Drawn on the before side: the line the block starts on now.
    To(usize),
}

impl Display for Counterpart {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::From(line) => write!(f, "{MOVED_FROM}{line}"),
            Self::To(line) => write!(f, "{MOVED_TO}{line}"),
        }
    }
}

/// The counterpart a removed line (`before` only) or an added line (`after`
/// only) names when it opens one end of a move. Numbers are 1-indexed.
pub fn counterpart(
    moves: &[MovePair],
    before: Option<usize>,
    after: Option<usize>,
) -> Option<Counterpart> {
    match (before, after) {
        (Some(line), None) => moves
            .iter()
            .find(|pair| pair.before_lines.start == line)
            .map(|pair| Counterpart::To(pair.after_lines.start)),
        (None, Some(line)) => moves
            .iter()
            .find(|pair| pair.after_lines.start == line)
            .map(|pair| Counterpart::From(pair.before_lines.start)),
        _ => None,
    }
}

/// Added and removed line counts, in the units git reports. Walks the raw
/// changes rather than `compute_hunks`, whose trimmed alignment deliberately
/// answers a different question: what a reader should look at, not how many
/// bytes moved.
pub fn stat(before: &str, after: &str) -> String {
    let (added, removed) = line_counts(before, after);
    format_stat(added, removed)
}

fn line_counts(before: &str, after: &str) -> (usize, usize) {
    TextDiff::from_lines(before, after).iter_all_changes().fold(
        (0, 0),
        |(added, removed), change| match change.tag() {
            ChangeTag::Insert => (added + 1, removed),
            ChangeTag::Delete => (added, removed + 1),
            ChangeTag::Equal => (added, removed),
        },
    )
}

/// The same summary for an edit that only ever produced a patch, so both
/// shapes of edit report their size identically.
pub fn stat_of_patch(patch: &str) -> String {
    let (added, removed) = patch
        .lines()
        .filter(|line| !line.starts_with("+++") && !line.starts_with("---"))
        .fold((0, 0), |(added, removed), line| {
            match line.as_bytes().first() {
                Some(b'+') => (added + 1, removed),
                Some(b'-') => (added, removed + 1),
                _ => (added, removed),
            }
        });
    format_stat(added, removed)
}

pub fn format_stat(added: usize, removed: usize) -> String {
    format!("+{added} -{removed}")
}

/// The patch a reader and a model both see. A re-indented line is written as
/// the `-`/`+` pair it really is, so the text stays a faithful record of the
/// bytes even where the renderer draws it as one row.
pub fn unified_text(before: &str, after: &str, summary: &str, display_path: &str) -> String {
    let mut out = format!("{summary}\n--- {display_path}\n+++ {display_path}");
    let write_change = |out: &mut String, prefix: &str, spans: &[DiffSpan]| {
        let _ = write!(out, "\n{prefix}");
        for span in spans {
            out.push_str(&span.text);
        }
    };
    for hunk in compute_hunks(before, after) {
        out.push('\n');
        for line in &hunk.lines {
            match line {
                DiffLine::Unchanged(text) => {
                    let _ = write!(out, "\n  {text}");
                }
                DiffLine::Reindented { before, after } => {
                    write_change(&mut out, "- ", before);
                    write_change(&mut out, "+ ", after);
                }
                DiffLine::Removed(spans) => write_change(&mut out, "- ", spans),
                DiffLine::Added(spans) => write_change(&mut out, "+ ", spans),
            }
        }
    }
    out
}

/// The character ranges a renderer paints in the emphasis colour, for the side
/// of the line it is drawing.
pub fn emphasis_ranges(spans: &[DiffSpan]) -> Vec<Range<usize>> {
    char_ranges(spans, |kind| {
        matches!(kind, SpanKind::Changed | SpanKind::Whitespace)
    })
}

/// The character ranges a renderer paints as moved code.
pub fn moved_ranges(spans: &[DiffSpan]) -> Vec<Range<usize>> {
    char_ranges(spans, |kind| matches!(kind, SpanKind::Moved(_)))
}

/// Whether a renderer may mark and band the whole line as moved.
pub fn is_moved_line(spans: &[DiffSpan]) -> bool {
    spans
        .iter()
        .any(|span| matches!(span.kind, SpanKind::Moved(_)))
        && spans
            .iter()
            .all(|span| span.text.trim().is_empty() || matches!(span.kind, SpanKind::Moved(_)))
}

fn char_ranges(spans: &[DiffSpan], wanted: impl Fn(SpanKind) -> bool) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for span in spans {
        let end = start + span.text.chars().count();
        if wanted(span.kind) && end > start {
            ranges.push(start..end);
        }
        start = end;
    }
    ranges
}

pub fn span_text(spans: &[DiffSpan]) -> String {
    spans.iter().map(|span| span.text.as_str()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_case::test_case;
    use workcell_source_languages::Language;
    use workcell_syntax_runtime::RuntimeOptions;

    const REPLACED_LINE_STAT: &str = "+2 -1";
    const REINDENT_ALIGNS: &str = "a re-indented line must stay aligned, not be re-emitted";
    const PATCH_ROUND_TRIPS: &str = "a patch must rebuild both sides byte for byte";
    const MOVE_BAND: &str = "a move band requires every non-trivia span to be moved";
    const BADGE: &str = "a diff is badged only when every hunk is the same unusual kind";
    const RUNS: &str = "a run is maximal, may hold blank lines, and never starts or ends on one";
    const FOLDS: &str = "only long syntax-engine runs fold, and never where margins carry meaning";
    const TRAP: &str = "a diff whose parse traps the guest is drawn by the line engine, and alone";
    const DISCARDED: &str = "the instance that trapped is discarded";
    const RUST: Engine = Engine::Syntax(Grammar::Language(Language::Rust));
    const LINE: Engine = Engine::Line(FallbackReason::NoGrammar);
    /// Room for a fresh guest instance and a small parse, not for parsing
    /// [`HUGE_FUNCTION`] [`HUGE_FUNCTIONS`] times, which runs the guest out of
    /// memory while the tree stays under the guest's node cap.
    const TRAPPING_MEMORY_LIMIT_BYTES: usize = 80 << 20;
    const HUGE_FUNCTION: &str = "fn a() {}\n";
    const HUGE_FUNCTIONS: usize = 100_000;
    const ADDED_FUNCTION: &str = "fn b() {}\n";

    fn spans(parts: &[(&str, SpanKind)]) -> Vec<DiffSpan> {
        parts
            .iter()
            .map(|&(text, kind)| DiffSpan {
                text: text.to_owned(),
                kind,
            })
            .collect()
    }

    /// One line per character: `F` reindented, `b` a blank insertion, `u` an
    /// unchanged blank, `k` unchanged code, `c` a content insertion.
    fn lines(shape: &str) -> Vec<DiffLine> {
        shape
            .chars()
            .map(|class| match class {
                'F' => DiffLine::Reindented {
                    before: DiffSpan::one("x"),
                    after: spans(&[("  ", SpanKind::Whitespace), ("x", SpanKind::Plain)]),
                },
                'b' => DiffLine::Added(DiffSpan::one("")),
                'u' => DiffLine::Unchanged(String::new()),
                'k' => DiffLine::Unchanged("x".to_owned()),
                _ => DiffLine::Added(spans(&[("x", SpanKind::Changed)])),
            })
            .collect()
    }

    fn diff_of(shape: &str, engine: Engine) -> Diff {
        Diff {
            hunks: vec![DiffHunk {
                before_start: 1,
                after_start: 1,
                lines: lines(shape),
                kind: ChangeKind::Edited,
                scope: None,
            }],
            moves: Vec::new(),
            engine,
        }
    }

    #[test_case(DiffLine::Unchanged("x".to_owned()), RUST => LineClass::Unchanged; "unchanged")]
    #[test_case(lines("F").remove(0), RUST => LineClass::Format; "reindented")]
    #[test_case(lines("F").remove(0), LINE => LineClass::Format; "line engine reindented")]
    #[test_case(DiffLine::Added(spans(&[("x", SpanKind::Moved(MoveId(0)))])), RUST => LineClass::Moved; "moved")]
    #[test_case(DiffLine::Removed(spans(&[("  ", SpanKind::Changed)])), RUST => LineClass::Blank; "blank")]
    #[test_case(DiffLine::Added(spans(&[("x", SpanKind::Changed)])), RUST => LineClass::Content; "changed token")]
    #[test_case(DiffLine::Added(spans(&[("x", SpanKind::Plain), (" ", SpanKind::Changed)])), RUST => LineClass::Format; "matched tokens")]
    #[test_case(DiffLine::Added(DiffSpan::one("x")), LINE => LineClass::Content; "line engine whole line")]
    fn classifies_a_line(line: DiffLine, engine: Engine) -> LineClass {
        LineClass::of(&line, engine)
    }

    #[test_case("", &[]; "empty")]
    #[test_case("FFFF", &[(0, 4)]; "whole hunk")]
    #[test_case("bFFb", &[(1, 3)]; "blank edges trimmed")]
    #[test_case("uFbuFu", &[(1, 5)]; "blanks inside kept")]
    #[test_case("FFcFF", &[(0, 2), (3, 5)]; "content splits")]
    #[test_case("FkF", &[(0, 1), (2, 3)]; "unchanged code splits")]
    #[test_case("cbuc", &[]; "blanks alone")]
    fn finds_format_runs(shape: &str, expected: &[(usize, usize)]) {
        let expected: Vec<Range<usize>> = expected.iter().map(|&(start, end)| start..end).collect();
        assert_eq!(format_runs(&lines(shape), RUST), expected, "{RUNS}");
    }

    #[test_case(RUST, "FFFF", 1; "rust")]
    #[test_case(Engine::Syntax(Grammar::Language(Language::Tsx)), "FFbFF", 1; "tsx with a blank")]
    #[test_case(RUST, "FFF", 0; "short run")]
    #[test_case(LINE, "FFFF", 0; "line engine")]
    #[test_case(Engine::Syntax(Grammar::Language(Language::Python)), "FFFF", 0; "python")]
    #[test_case(Engine::Syntax(Grammar::Language(Language::BazelBuild)), "FFFF", 0; "bazel build")]
    #[test_case(Engine::Syntax(Grammar::Language(Language::BazelModule)), "FFFF", 0; "bazel module")]
    #[test_case(Engine::Syntax(Grammar::Language(Language::BazelBzl)), "FFFF", 0; "starlark")]
    #[test_case(Engine::Syntax(Grammar::Language(Language::Scala)), "FFFF", 0; "scala")]
    #[test_case(Engine::Syntax(Grammar::Language(Language::Yaml)), "FFFF", 0; "yaml")]
    #[test_case(Engine::Syntax(Grammar::Language(Language::Markdown)), "FFFF", 0; "markdown")]
    #[test_case(Engine::Syntax(Grammar::Language(Language::Make)), "FFFF", 0; "makefile")]
    #[test_case(Engine::Syntax(Grammar::Language(Language::TlaPlus)), "FFFF", 0; "tla plus")]
    #[test_case(Engine::Syntax(Grammar::Language(Language::Typst)), "FFFF", 0; "typst")]
    fn folds_only_long_runs_where_margins_are_layout(engine: Engine, shape: &str, folds: usize) {
        assert_eq!(diff_of(shape, engine).folds()[0].len(), folds, "{FOLDS}");
    }

    #[test_case("a.rs", "fn f() {\n    let a = 1;\n    let b = 2;\n    let c = 3;\n}\n", "fn f() {\n    if c {\n        let a = 1;\n        let b = 2;\n        let c = 3;\n    }\n}\n", 0; "rust wrap adds content")]
    #[test_case("a.rs", "fn f() {\n    g(1, 2, 3, 4);\n}\n", "fn f() {\n    g(\n        1,\n        2,\n        3,\n        4,\n    );\n}\n", 1; "a trailing comma ends the run")]
    #[test_case("a.rs", "fn f() {\n    g(1, 2, 3, 4)\n}\n", "fn f() {\n    g(\n        1, 2,\n        3, 4\n    )\n}\n", 1; "rust reflow")]
    #[test_case("a.py", "def f():\n    a = 1\n    b = 2\n    c = 3\n    d = 4\n", "def f():\n    if x:\n        a = 1\n        b = 2\n        c = 3\n        d = 4\n", 0; "python reindent")]
    fn folds_a_real_diff(path: &str, before: &str, after: &str, folds: usize) {
        let diff = diff_untimed(Some(Path::new(path)), before, after);
        assert_eq!(diff.folds().concat().len(), folds, "{FOLDS}: {diff:?}");
    }

    #[test_case(&[ChangeKind::Whitespace, ChangeKind::Whitespace], Some(WHITESPACE_ONLY); "every hunk agrees")]
    #[test_case(&[ChangeKind::Moved, ChangeKind::Edited], None; "hunks disagree")]
    #[test_case(&[ChangeKind::Edited], None; "ordinary edit")]
    #[test_case(&[], None; "no change")]
    fn a_badge_needs_every_hunk_to_agree(kinds: &[ChangeKind], expected: Option<&str>) {
        let diff = Diff {
            hunks: kinds
                .iter()
                .map(|&kind| DiffHunk {
                    before_start: 1,
                    after_start: 1,
                    lines: Vec::new(),
                    kind,
                    scope: None,
                })
                .collect(),
            moves: Vec::new(),
            engine: Engine::Line(FallbackReason::NoGrammar),
        };
        assert_eq!(diff.badge(), expected, "{BADGE}");
    }

    #[test_case(SpanKind::Plain, "x", false; "kept code")]
    #[test_case(SpanKind::Changed, "x", false; "edited code")]
    #[test_case(SpanKind::Whitespace, "  ", true; "changed indentation")]
    #[test_case(SpanKind::Plain, "\t", true; "kept indentation")]
    #[test_case(SpanKind::Moved(MoveId(0)), "x", true; "whole move")]
    fn whole_line_move_rule(kind: SpanKind, text: &str, expected: bool) {
        let spans = [
            DiffSpan {
                text: "moved".to_owned(),
                kind: SpanKind::Moved(MoveId(0)),
            },
            DiffSpan {
                text: text.to_owned(),
                kind,
            },
        ];
        assert_eq!(is_moved_line(&spans), expected, "{MOVE_BAND}");
    }

    #[test]
    fn a_parse_that_traps_the_guest_falls_back_to_lines_for_that_diff_alone() {
        let runtime = SyntaxRuntime::new(RuntimeOptions {
            memory_limit_bytes: TRAPPING_MEMORY_LIMIT_BYTES,
            ..RuntimeOptions::default()
        })
        .expect("the runtime starts");
        let diff = |before: &str, after: &str| {
            diff_within(
                Some(Path::new("a.rs")),
                before,
                after,
                &mut Budget::unbounded(),
                || Ok(runtime.clone()),
            )
        };
        let huge = HUGE_FUNCTION.repeat(HUGE_FUNCTIONS);
        let edited = format!("{huge}{ADDED_FUNCTION}");
        let trapped = diff(&huge, &edited);
        let mut hunks = compute_hunks(&huge, &edited);
        let moves = line_moves::line_moves(&mut hunks);
        assert_eq!(
            trapped,
            Diff {
                hunks,
                moves,
                engine: Engine::Line(FallbackReason::ParserFault),
            },
            "{TRAP}"
        );
        assert_eq!(runtime.live_instances(), 0, "{DISCARDED}");
        assert_eq!(diff(HUGE_FUNCTION, ADDED_FUNCTION).engine, RUST, "{TRAP}");
    }

    /// The two edit shapes reach the stat by different routes, so they are
    /// pinned to the same answer for the same change.
    #[test]
    fn both_edit_shapes_report_the_same_size() {
        let patch = unified_text("a\nb\n", "a\nc\nd\n", "edited", "a.rs");

        assert_eq!(stat("a\nb\n", "a\nc\nd\n"), REPLACED_LINE_STAT);
        assert_eq!(stat_of_patch(&patch), REPLACED_LINE_STAT);
    }

    #[test]
    fn a_patch_header_is_not_counted_as_a_change() {
        let patch = unified_text("a\n", "b\n", "edited", "some/file.rs");

        assert!(
            patch.contains("--- some/file.rs") && patch.contains("+++ some/file.rs"),
            "the header this guards against must be present: {patch}"
        );
        assert_eq!(stat_of_patch(&patch), "+1 -1");
    }

    fn line_text(line: &DiffLine) -> String {
        match line {
            DiffLine::Unchanged(text) => text.clone(),
            DiffLine::Reindented { after, .. } => span_text(after),
            DiffLine::Added(spans) | DiffLine::Removed(spans) => span_text(spans),
        }
    }

    #[test]
    fn hunk_starts_are_one_indexed_and_lines_have_no_trailing_newline() {
        let before = "a\nb\nc\nd\nOLD\nf\ng\nh\ni\n";
        let after = "a\nb\nc\nd\nNEW\nf\ng\nh\ni\n";
        let hunks = compute_hunks(before, after);
        assert_eq!(hunks.len(), 1);
        assert_eq!((hunks[0].before_start, hunks[0].after_start), (2, 2));
        assert!(hunks[0].lines.iter().all(|l| !line_text(l).contains('\n')));
    }

    #[test]
    fn no_change_returns_empty() {
        let s = "a\nb\nc\n";
        assert!(compute_hunks(s, s).is_empty());
    }

    /// When an earlier insertion shifts subsequent line numbers, a later
    /// hunk's `after_start` must reflect the post-insertion line, not the
    /// original. The renderer relies on this to keep its AFTER walker aligned
    /// with the actual file coordinates. The two changes are placed far apart
    /// so they always land in distinct grouped hunks.
    #[test]
    fn after_start_tracks_post_insertion_line_numbers() {
        let mut before: Vec<String> = (1..=40).map(|i| i.to_string()).collect();
        let mut after = before.clone();
        after.insert(1, "INS".into());
        before[35] = "OLD".into();
        after[36] = "NEW".into();
        let hunks = compute_hunks(&before.join("\n"), &after.join("\n"));
        let last = hunks.last().expect("at least one hunk");
        assert_eq!(last.after_start, last.before_start + 1);
    }

    #[test]
    fn unified_text_renders_summary_header_and_all_line_kinds() {
        let before = "keep\nold\n";
        let after = "keep\nnew\n";
        let text = unified_text(before, after, "Edited foo", "src/main.rs");
        assert!(text.starts_with("Edited foo"));
        assert!(text.contains("--- src/main.rs"));
        assert!(text.contains("+++ src/main.rs"));
        assert!(text.contains("  keep"));
        assert!(text.contains("- old"));
        assert!(text.contains("+ new"));
    }

    /// The edit this whole module is shaped around: a block wrapped in a
    /// conditional, which shifts every line inside it by one level.
    #[test]
    fn wrapping_a_block_reindents_rather_than_rewrites() {
        let before = "fn f() {\n    let a = 1;\n    let b = 2;\n    let c = 3;\n}\n";
        let after = "fn f() {\n    if cond {\n        let a = 1;\n        let b = 2;\n        let c = 3;\n    }\n}\n";

        let lines = &compute_hunks(before, after)[0].lines;
        let bodies: Vec<String> = lines
            .iter()
            .filter(|line| matches!(line, DiffLine::Reindented { .. }))
            .map(line_text)
            .collect();

        assert!(
            !lines
                .iter()
                .any(|line| matches!(line, DiffLine::Removed(_))),
            "{REINDENT_ALIGNS}: {lines:?}"
        );
        assert_eq!(
            bodies,
            vec![
                "        let a = 1;",
                "        let b = 2;",
                "        let c = 3;",
                "    }"
            ],
            "{REINDENT_ALIGNS}"
        );
    }

    /// Every hunk must rebuild both snapshots over the range it covers, or the
    /// patch a model reads would not describe the bytes on disk.
    #[test_case("fn f() {\n    let a = 1;\n}\n", "fn f() {\n    if c {\n        let a = 1;\n    }\n}\n" ; "wrapped block")]
    #[test_case("a\nb\nc\n", "a\nB\nc\n" ; "replaced line")]
    #[test_case("", "hello\nworld\n" ; "new file")]
    #[test_case("hello\nworld\n", "" ; "deleted file")]
    #[test_case("a\n  b\n", "a\n\tb\n" ; "retabbed")]
    #[test_case("keep \n", "keep\n" ; "trailing space dropped")]
    fn a_patch_rebuilds_both_sides(before: &str, after: &str) {
        let patch = unified_text(before, after, "s", "p");
        let side = |prefixes: [&str; 2]| {
            patch
                .lines()
                .skip(3)
                .filter_map(|line| {
                    prefixes
                        .iter()
                        .find_map(|prefix| line.strip_prefix(prefix))
                        .map(|text| format!("{text}\n"))
                })
                .collect::<String>()
        };

        assert_eq!(side(["- ", "  "]), before, "{PATCH_ROUND_TRIPS}");
        assert_eq!(side(["+ ", "  "]), after, "{PATCH_ROUND_TRIPS}");
    }

    /// A rewritten line keeps the words it shares, which is what tells a reader
    /// the line was edited rather than replaced.
    #[test]
    fn a_rewritten_line_marks_the_words_that_moved() {
        let lines = &compute_hunks("let total = a + b;\n", "let total = a + c;\n")[0].lines;
        let DiffLine::Added(spans) = &lines[1] else {
            panic!("second line of a one-line replacement is the addition: {lines:?}")
        };

        assert!(
            spans
                .iter()
                .any(|span| span.kind == SpanKind::Changed && span.text == "c"),
            "only the word that changed carries emphasis: {spans:?}"
        );
        assert_eq!(span_text(spans), "let total = a + c;");
    }
}
