//! What of a page's JavaScript and CSS ran while a coverage capture recorded: V8's block coverage
//! of each script and Blink's rule usage of each stylesheet, read as used and unused bytes per
//! file, in the original files where source maps cover the scripts. Bytes are UTF-16 code units,
//! as V8, Blink and DevTools count them.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader};
use std::iter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::task;
use tokio::time::Instant;

use super::cpu::TOP;
use super::{MAX_INSPECT_BYTES, STOP_DEADLINE, TOO_LARGE_TO_INSPECT, bad_query};
use crate::capture::{CaptureError, CaptureSession, Spool};
use crate::origin::{Location, Mapping, Origins, SourceMap, is_library};
use crate::tabs::Browser;
use crate::{BrowserError, CdpError};

/// How long reading the scripts' text and maps may take once the capture stopped.
const SOURCES_DEADLINE: Duration = Duration::from_secs(20);
/// The longest script or stylesheet whose text is read for its lines.
const MAX_TEXT_UNITS: u32 = 4 * 1024 * 1024;
/// The most text read for one capture, its scripts and stylesheets together.
const MAX_TOTAL_TEXT_UNITS: u64 = 32 * 1024 * 1024;
/// Stylesheets a capture keeps track of as Chromium reports them.
const MAX_SHEETS: usize = 5_000;
/// Unused line ranges, and unused functions, the capture file keeps of each file.
const MAX_KEPT: usize = 1_000;
const DEFAULT_INSPECT_LIMIT: usize = 20;
const MAX_INSPECT_LIMIT: usize = 200;
const MAX_INSPECT_FILES: usize = 5;
const INLINE: &str = "#inline";
const AUTHOR_ORIGIN: &str = "regular";
const STYLE_SHEET_ADDED: &str = "CSS.styleSheetAdded";
const STYLE_SHEET_REMOVED: &str = "CSS.styleSheetRemoved";
/// Scripts of the browser, its extensions and DevTools rather than the page's.
const FOREIGN_SCHEMES: &[&str] = &[
    "chrome:",
    "chrome-extension:",
    "chrome-untrusted:",
    "devtools:",
    "extensions::",
];
const PERCENT: f64 = 100.0;
const TENTHS: f64 = 10.0;
pub const NO_COVERAGE_QUERY: &str = "inspect of a coverage capture needs `file`";
const COVERAGE_UNREADABLE: &str = "the coverage is not what Chromium reports";

/// A start and end offset, the end excluded.
type Span = (u32, u32);

/// A range of the page's text and whether it ran or applied.
type Marked = (u32, u32, bool);

/// A place a mapping maps to: the index of its source in the map, and its line, from 1.
type Original = (usize, u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Language {
    Js,
    Css,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScriptCoverage {
    script_id: String,
    #[serde(default)]
    url: String,
    functions: Vec<FunctionCoverage>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FunctionCoverage {
    function_name: String,
    ranges: Vec<CoverageRange>,
    #[serde(default)]
    is_block_coverage: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CoverageRange {
    start_offset: u32,
    end_offset: u32,
    count: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuleUsage {
    style_sheet_id: String,
    start_offset: f64,
    end_offset: f64,
    used: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct SheetHeader {
    style_sheet_id: String,
    #[serde(rename = "sourceURL")]
    source_url: String,
    origin: String,
    is_inline: bool,
    is_constructed: bool,
    start_line: f64,
    start_column: f64,
    length: f64,
}

/// What a coverage capture's file holds: what Chromium reported of the scripts and stylesheets
/// the summary reads, and each file's coverage as `inspect` reads it.
#[derive(Serialize)]
struct Recorded<'a> {
    scripts: &'a [ScriptCoverage],
    stylesheets: &'a [SheetHeader],
    rule_usage: &'a [RuleUsage],
    files: &'a [FileReport],
}

#[derive(Deserialize)]
struct Kept {
    files: Vec<FileReport>,
}

/// One file's coverage, in its original source when a map covers it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct FileReport {
    file: String,
    #[serde(rename = "type")]
    language: Language,
    used_bytes: u64,
    unused_bytes: u64,
    mapped: bool,
    /// Whether its lines are known, which they are not when its text was not read.
    lines: bool,
    /// Its unused lines, from 1, the first [`MAX_KEPT`].
    unused: Vec<LineRange>,
    unused_dropped: usize,
    /// The named functions that never ran, the first [`MAX_KEPT`].
    functions: Vec<DeadFunction>,
    functions_dropped: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct LineRange {
    start_line: u32,
    end_line: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct DeadFunction {
    function: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<u32>,
}

/// What `inspect` asks of a coverage capture: the files whose name holds `file`, with at most
/// `limit` of their unused ranges and functions each.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct CoverageQuery {
    file: Option<String>,
    limit: Option<usize>,
}

/// Which bytes of a script or stylesheet ran or applied, and which did not, each sorted and
/// apart.
#[derive(Debug, Clone, Default, PartialEq)]
struct Usage {
    used: Vec<Span>,
    unused: Vec<Span>,
}

impl Usage {
    /// Each byte counts as its innermost range of `ranges` does.
    fn of(ranges: Vec<Marked>) -> Self {
        let mut usage = Self::default();
        for (start, end, used) in innermost(ranges) {
            let spans = match used {
                true => &mut usage.used,
                false => &mut usage.unused,
            };
            match spans.last_mut() {
                Some(last) if last.1 == start => last.1 = end,
                _ => spans.push((start, end)),
            }
        }
        usage
    }

    /// The usage of a script or stylesheet `length` long whose functions or rules have `ranges`:
    /// bytes no range covers count as unused, as DevTools counts them. Chromium reports only the
    /// rules that applied, and V8 leaves out a function that never ran inside one that did not
    /// run either.
    fn of_text(length: u32, ranges: impl IntoIterator<Item = Marked>) -> Self {
        Self::of(iter::once((0, length, false)).chain(ranges).collect())
    }

    /// Takes in another copy of the same file: a byte is used when either used it.
    fn merge(&mut self, other: Self) {
        self.used = union(&self.used, &other.used);
        self.unused = subtract(&union(&self.unused, &other.unused), &self.used);
    }

    fn unused_bytes(&self) -> u64 {
        bytes(&self.unused)
    }
}

/// The parts of `ranges` their innermost range covers, as `(start, end, used)` in order. A range
/// inside another, or the same as one listed before it, is the inner one; a range that crosses
/// the end of the one it starts in is cut there.
fn innermost(mut ranges: Vec<Marked>) -> Vec<Marked> {
    ranges.retain(|(start, end, _)| start < end);
    ranges.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    let mut parts = Vec::new();
    let mut open: Vec<(u32, bool)> = Vec::new();
    let mut at = 0;
    let emit = |parts: &mut Vec<Marked>, at: &mut u32, to: u32, used: bool| {
        if to > *at {
            parts.push((*at, to, used));
            *at = to;
        }
    };
    for (start, end, used) in ranges {
        while let Some(&(top_end, top_used)) = open.last()
            && top_end <= start
        {
            emit(&mut parts, &mut at, top_end, top_used);
            open.pop();
        }
        match open.last() {
            Some(&(top_end, top_used)) => {
                emit(&mut parts, &mut at, start, top_used);
                open.push((end.min(top_end), used));
            }
            None => {
                at = start;
                open.push((end, used));
            }
        }
    }
    while let Some((end, used)) = open.pop() {
        emit(&mut parts, &mut at, end, used);
    }
    parts
}

/// The bytes in either `a` or `b`, both sorted and apart.
fn union(a: &[Span], b: &[Span]) -> Vec<Span> {
    let mut all: Vec<Span> = a.iter().chain(b).copied().collect();
    all.sort_unstable();
    let mut merged: Vec<Span> = Vec::with_capacity(all.len());
    for (start, end) in all {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

/// The bytes of `a` outside `b`, both sorted and apart.
fn subtract(a: &[Span], b: &[Span]) -> Vec<Span> {
    let mut left = Vec::with_capacity(a.len());
    for &(start, end) in a {
        let mut from = start;
        for (cut_start, cut_end) in overlapping(b, start, end).map(|(_, span)| span) {
            if cut_start > from {
                left.push((from, cut_start));
            }
            from = cut_end;
        }
        if from < end {
            left.push((from, end));
        }
    }
    left
}

/// The parts of `spans`, sorted and apart, between `start` and `end`, each with its index.
fn overlapping(spans: &[Span], start: u32, end: u32) -> impl Iterator<Item = (usize, Span)> + '_ {
    let first = spans.partition_point(|span| span.1 <= start);
    spans[first..]
        .iter()
        .enumerate()
        .take_while(move |(_, span)| span.0 < end)
        .map(move |(at, span)| (first + at, (span.0.max(start), span.1.min(end))))
}

fn bytes(spans: &[Span]) -> u64 {
    spans
        .iter()
        .map(|(start, end)| u64::from(end - start))
        .sum()
}

/// Where each line of `text` starts, and its length, in UTF-16 code units.
fn line_starts(text: &str) -> (Vec<u32>, u32) {
    let mut starts = vec![0];
    let mut at: u32 = 0;
    for character in text.chars() {
        at = at.saturating_add(character.len_utf16() as u32);
        if character == '\n' {
            starts.push(at);
        }
    }
    (starts, at)
}

/// Where each line of `text` runs without the whitespace around it, in UTF-16 units; a blank
/// line is empty.
fn line_content(text: &str) -> Vec<Span> {
    let mut at: u32 = 0;
    text.split('\n')
        .map(|line| {
            let leading: u32 = line
                .chars()
                .take_while(|character| character.is_whitespace())
                .map(|character| character.len_utf16() as u32)
                .sum();
            let trimmed: u32 = line
                .trim()
                .chars()
                .map(|character| character.len_utf16() as u32)
                .sum();
            let whole: u32 = line
                .chars()
                .map(|character| character.len_utf16() as u32)
                .sum();
            let from = at.saturating_add(leading);
            at = at.saturating_add(whole).saturating_add(1);
            (from, from.saturating_add(trimmed))
        })
        .collect()
}

/// The line, from 0, that `offset` falls on.
fn line_of(starts: &[u32], offset: u32) -> u32 {
    starts
        .partition_point(|start| *start <= offset)
        .saturating_sub(1) as u32
}

/// `raw` as a file name, as the cpu summary names files.
fn file_name(raw: &str) -> String {
    Location::new(raw, 0, 0, None).file
}

/// One script or stylesheet, or several copies of it, as the summary reads it.
struct Unit {
    language: Language,
    url: String,
    /// Its file name when no map covers it.
    name: String,
    length: u32,
    usage: Usage,
    /// The ids of its copies, the one to read its text from first.
    ids: Vec<String>,
    /// Where each line of its text starts, once read.
    lines: Option<Vec<u32>>,
    /// Where each line's text runs without the whitespace around it, once read.
    content: Vec<Span>,
    /// The line of its resource it starts on, from 0: an inline script's or style's place in its
    /// document.
    first_line: u32,
    map: Option<Arc<SourceMap>>,
    /// The named functions that never ran in one of its copies, as `(name, start, end)`.
    dead: Vec<(String, u32, u32)>,
}

impl Unit {
    /// Line `line` of the text, from 0, as a line of its resource, from 1.
    fn resource_line(&self, line: u32) -> u32 {
        self.first_line.saturating_add(line).saturating_add(1)
    }

    /// The lines of its resource, from 1, whose text `start` to `end` covers, when its lines
    /// are known: whitespace between rules or statements leaves a line out.
    fn generated_lines(&self, start: u32, end: u32) -> Option<(u32, u32)> {
        let starts = self.lines.as_deref()?;
        let covers = |line: &u32| {
            self.content
                .get(*line as usize)
                .is_none_or(|(from, to)| from < to && start < *to && *from < end)
        };
        let lines = line_of(starts, start)..=line_of(starts, end.saturating_sub(1).max(start));
        let first = lines.clone().find(covers)?;
        let last = lines.rev().find(covers)?;
        Some((self.resource_line(first), self.resource_line(last)))
    }

    /// Takes in its text's lines. Text past the ranges Chromium reported did not run.
    fn adopt_text(&mut self, text: &str) {
        let (starts, length) = line_starts(text);
        if length > self.length {
            self.usage.unused = union(&self.usage.unused, &[(self.length, length)]);
            self.length = length;
        }
        self.lines = Some(starts);
        self.content = line_content(text);
    }
}

/// What the summary counts of one file before it is written.
#[derive(Debug, Default)]
struct Tally {
    used: u64,
    unused: u64,
    mapped: bool,
    lines: bool,
    ranges: Vec<Span>,
    functions: Vec<DeadFunction>,
}

impl Tally {
    fn report(mut self, file: String, language: Language) -> FileReport {
        self.ranges.sort_unstable();
        let mut merged: Vec<Span> = Vec::new();
        for (start, end) in self.ranges {
            match merged.last_mut() {
                Some(last) if start <= last.1.saturating_add(1) => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        self.functions.sort_by(|a, b| {
            a.line
                .cmp(&b.line)
                .then_with(|| a.function.cmp(&b.function))
        });
        self.functions.dedup();
        let unused_dropped = merged.len().saturating_sub(MAX_KEPT);
        let functions_dropped = self.functions.len().saturating_sub(MAX_KEPT);
        merged.truncate(MAX_KEPT);
        self.functions.truncate(MAX_KEPT);
        FileReport {
            file,
            language,
            used_bytes: self.used,
            unused_bytes: self.unused,
            mapped: self.mapped,
            lines: self.lines,
            unused: merged
                .into_iter()
                .map(|(start_line, end_line)| LineRange {
                    start_line,
                    end_line,
                })
                .collect(),
            unused_dropped,
            functions: self.functions,
            functions_dropped,
        }
    }
}

type Tallies = HashMap<(String, Language), Tally>;

fn tally<'a>(
    tallies: &'a mut Tallies,
    file: &str,
    language: Language,
    mapped: bool,
    lines: bool,
) -> &'a mut Tally {
    tallies
        .entry((file.to_owned(), language))
        .or_insert_with(|| Tally {
            mapped,
            lines,
            ..Tally::default()
        })
}

/// The parts of a text with `starts` as its lines and `length` long, each with where `map` says
/// it came from: a part runs from one mapping to the next on its line, or to the line's end. A
/// part no mapping covers comes from nowhere.
fn pieces(map: &SourceMap, starts: &[u32], length: u32) -> Vec<(u32, u32, Option<Original>)> {
    let line_end = |line: usize| starts.get(line + 1).copied().unwrap_or(length);
    let mut marks: Vec<(u32, Option<Original>)> = vec![(0, None)];
    let mut last_line: Option<usize> = None;
    map.each_mapping(
        |Mapping {
             line,
             column,
             original,
         }| {
            let line = line as usize;
            let Some(&start) = starts.get(line) else {
                return;
            };
            if let Some(previous) = last_line
                && previous != line
            {
                marks.push((line_end(previous), None));
            }
            last_line = Some(line);
            marks.push((start.saturating_add(column).min(line_end(line)), original));
        },
    );
    if let Some(previous) = last_line {
        marks.push((line_end(previous), None));
    }
    marks.push((length, None));
    let mut pieces = Vec::with_capacity(marks.len());
    let mut floor = 0;
    for pair in marks.windows(2) {
        let (start, original) = pair[0];
        let start = start.max(floor);
        let end = pair[1].0.max(start);
        floor = end;
        if end > start {
            pieces.push((start, end, original));
        }
    }
    pieces
}

/// Counts `unit` into the files it covers.
fn tally_unit(unit: &Unit, tallies: &mut Tallies) {
    let language = unit.language;
    match (&unit.map, &unit.lines) {
        (Some(map), Some(starts)) => tally_mapped(unit, map, starts, tallies),
        _ => {
            let lines = unit.lines.is_some();
            let entry = tally(tallies, &unit.name, language, false, lines);
            entry.used += bytes(&unit.usage.used);
            entry.unused += unit.usage.unused_bytes();
            entry.ranges.extend(
                unit.usage
                    .unused
                    .iter()
                    .filter_map(|(start, end)| unit.generated_lines(*start, *end)),
            );
        }
    }
    let mut seen = HashSet::new();
    for (name, start, end) in &unit.dead {
        if overlapping(&unit.usage.used, *start, *end).next().is_some()
            || !seen.insert((name, start, end))
        {
            continue;
        }
        let (file, line) = dead_place(unit, *start);
        let lines = unit.lines.is_some();
        let mapped = file != unit.name;
        tally(tallies, &file, language, mapped, lines)
            .functions
            .push(DeadFunction {
                function: name.clone(),
                line,
            });
    }
}

/// Where a function starting at `offset` of `unit` is: its original file and line where the map
/// covers it, else its line in the unit's resource when its lines are known.
fn dead_place(unit: &Unit, offset: u32) -> (String, Option<u32>) {
    let Some(starts) = unit.lines.as_deref() else {
        return (unit.name.clone(), None);
    };
    let line = line_of(starts, offset);
    let column = offset - starts[line as usize];
    if let Some(map) = &unit.map
        && let Some(original) = map.lookup(line, column)
    {
        return (file_name(&original.source), Some(original.line));
    }
    (unit.name.clone(), Some(unit.resource_line(line)))
}

/// Counts `unit`, which `map` covers, into its original files, and what no mapping covers into
/// its own. An unused stretch's lines in an original file run from the first mapping in it to the
/// last.
fn tally_mapped(unit: &Unit, map: &SourceMap, starts: &[u32], tallies: &mut Tallies) {
    let language = unit.language;
    let mut names: HashMap<usize, Option<String>> = HashMap::new();
    let mut runs: Vec<(String, u32, u32)> = Vec::new();
    let mut run: Option<(usize, String, u32, u32)> = None;
    for (start, end, original) in pieces(map, starts, unit.length) {
        let file = original.and_then(|(source, line)| {
            let name = names
                .entry(source)
                .or_insert_with(|| map.source(source).map(|source| file_name(&source)))
                .clone();
            name.map(|name| (name, line))
        });
        let entry = match &file {
            Some((name, _)) => tally(tallies, name, language, true, true),
            None => tally(tallies, &unit.name, language, false, true),
        };
        entry.used += overlapping(&unit.usage.used, start, end)
            .map(|(_, (from, to))| u64::from(to - from))
            .sum::<u64>();
        for (index, (from, to)) in overlapping(&unit.usage.unused, start, end) {
            entry.unused += u64::from(to - from);
            let Some((name, line)) = &file else {
                entry.ranges.extend(unit.generated_lines(from, to));
                continue;
            };
            match &mut run {
                Some((at, running, first, last)) if *at == index && running == name => {
                    *first = (*first).min(*line);
                    *last = (*last).max(*line);
                }
                _ => {
                    if let Some((_, name, first, last)) = run.take() {
                        runs.push((name, first, last));
                    }
                    run = Some((index, name.clone(), *line, *line));
                }
            }
        }
    }
    if let Some((_, name, first, last)) = run {
        runs.push((name, first, last));
    }
    for (name, first, last) in runs {
        tally(tallies, &name, language, true, true)
            .ranges
            .push((first, last));
    }
}

/// Each file's coverage, the most unused bytes first.
fn report(units: &[Unit]) -> Vec<FileReport> {
    let mut tallies = Tallies::new();
    for unit in units {
        tally_unit(unit, &mut tallies);
    }
    let mut files: Vec<FileReport> = tallies
        .into_iter()
        .map(|((file, language), tally)| tally.report(file, language))
        .collect();
    files.sort_by(|a, b| {
        b.unused_bytes
            .cmp(&a.unused_bytes)
            .then_with(|| a.file.cmp(&b.file))
    });
    files
}

/// `part` of `whole` in percent, to a tenth; none of nothing.
fn percent(part: u64, whole: u64) -> f64 {
    match whole {
        0 => 0.0,
        whole => (part as f64 / whole as f64 * PERCENT * TENTHS).round() / TENTHS,
    }
}

fn totals<'a>(files: impl Iterator<Item = &'a FileReport>) -> (usize, u64, u64) {
    files.fold((0, 0, 0), |(count, used, unused), file| {
        (
            count + 1,
            used + file.used_bytes,
            unused + file.unused_bytes,
        )
    })
}

fn total_entry((files, used, unused): (usize, u64, u64)) -> Value {
    json!({
        "files": files,
        "bytes": used + unused,
        "used_bytes": used,
        "unused_bytes": unused,
        "used_pct": percent(used, used + unused),
    })
}

/// How `file` reads in a summary or inspect: its bytes, and whether it is a library's or its
/// lines are unknown only when so.
fn entry(file: &FileReport) -> Value {
    let bytes = file.used_bytes + file.unused_bytes;
    let mut entry = json!({
        "file": file.file,
        "type": file.language,
        "bytes": bytes,
        "used_bytes": file.used_bytes,
        "unused_bytes": file.unused_bytes,
        "used_pct": percent(file.used_bytes, bytes),
        "mapped": file.mapped,
    });
    if is_library(&file.file) {
        entry["library"] = json!(true);
    }
    if !file.lines {
        entry["lines"] = json!(false);
    }
    entry
}

/// What the scripts and stylesheets the summary leaves out, and those whose text it could not
/// read, count.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Counts {
    excluded_scripts: usize,
    excluded_sheets: usize,
    unread: usize,
}

fn summary(files: &[FileReport], counts: Counts) -> Value {
    let of = |language: Language| files.iter().filter(move |file| file.language == language);
    let mut js = total_entry(totals(of(Language::Js)));
    let mapped = totals(of(Language::Js).filter(|file| file.mapped));
    js["mapped_pct"] = json!(percent(
        mapped.1 + mapped.2,
        js["bytes"].as_u64().unwrap_or_default()
    ));
    let side = |library: bool| {
        let mut side = total_entry(totals(
            files
                .iter()
                .filter(move |file| is_library(&file.file) == library),
        ));
        if let Some(side) = side.as_object_mut() {
            side.remove("files");
        }
        side
    };
    json!({
        "js": js,
        "css": total_entry(totals(of(Language::Css))),
        "project": side(false),
        "library": side(true),
        "top_unused": files.iter().filter(|file| file.unused_bytes > 0).take(TOP).map(entry).collect::<Vec<_>>(),
        "excluded": { "scripts": counts.excluded_scripts, "stylesheets": counts.excluded_sheets },
        "unread": counts.unread,
        "untrusted": true,
    })
}

/// Whether a script loaded from `url` is the page's own.
fn page_script(url: &str) -> bool {
    !url.is_empty() && !FOREIGN_SCHEMES.iter().any(|scheme| url.starts_with(scheme))
}

fn ran(script: &ScriptCoverage) -> bool {
    script
        .functions
        .iter()
        .flat_map(|function| &function.ranges)
        .any(|range| range.count > 0)
}

/// Starts recording which of the page's code runs and which of its CSS rules apply.
pub(super) async fn start(session: &CaptureSession) -> Result<(), CdpError> {
    session.call("Profiler.enable", json!({})).await?;
    session
        .call(
            "Profiler.startPreciseCoverage",
            json!({ "callCount": false, "detailed": true }),
        )
        .await?;
    session.call("DOM.enable", json!({})).await?;
    session.call("CSS.enable", json!({})).await?;
    session
        .call("CSS.startRuleUsageTracking", json!({}))
        .await?;
    Ok(())
}

/// The stylesheets a coverage capture heard of while it records, at most [`MAX_SHEETS`], and
/// which of them went.
#[derive(Debug, Default)]
pub(super) struct Sheets {
    headers: HashMap<String, SheetHeader>,
    removed: HashSet<String>,
}

impl Sheets {
    /// Takes in `event` of the capture's session.
    pub(super) fn heard(&mut self, event: &Value) {
        let params = &event["params"];
        match event["method"].as_str() {
            Some(STYLE_SHEET_ADDED) if self.headers.len() < MAX_SHEETS => {
                if let Ok(header) = SheetHeader::deserialize(&params["header"]) {
                    self.headers.insert(header.style_sheet_id.clone(), header);
                }
            }
            Some(STYLE_SHEET_REMOVED) => {
                let sheet = params["styleSheetId"].as_str().unwrap_or_default();
                if self.headers.contains_key(sheet) {
                    self.removed.insert(sheet.to_owned());
                }
            }
            _ => {}
        }
    }
}

/// Stops recording on `session`, writes the coverage of tab `tab`, with `sheets` it heard of,
/// into `spool` and answers its summary.
pub(super) async fn finish(
    browser: &Browser,
    tab: &str,
    mut session: CaptureSession,
    mut sheets: Sheets,
    spool: &mut Spool,
) -> Result<Value, CaptureError> {
    let mut taken = session
        .call_within("Profiler.takePreciseCoverage", json!({}), STOP_DEADLINE)
        .await?;
    if let Err(error) = session
        .call("Profiler.stopPreciseCoverage", json!({}))
        .await
    {
        tracing::debug!(%error, tab, "could not stop precise coverage");
    }
    let mut tracked = session
        .call_within("CSS.stopRuleUsageTracking", json!({}), STOP_DEADLINE)
        .await?;
    while let Ok(event) = session.events.try_recv() {
        sheets.heard(&event);
    }
    let Sheets { headers, removed } = sheets;
    let (scripts, rules) = task::spawn_blocking(move || {
        let scripts: Vec<ScriptCoverage> = serde_json::from_value(taken["result"].take())?;
        let rules: Vec<RuleUsage> = serde_json::from_value(tracked["ruleUsage"].take())?;
        Ok::<_, serde_json::Error>((scripts, rules))
    })
    .await
    .map_err(|error| CaptureError::Io(error.to_string()))?
    .map_err(|error| CaptureError::Io(format!("{COVERAGE_UNREADABLE}: {error}")))?;
    let mut budget = MAX_TOTAL_TEXT_UNITS;
    let mut counts = Counts::default();
    let (scripts, mut units) = script_units(browser, tab, scripts, &mut budget, &mut counts).await;
    let (sheets, rules, sheet_units) =
        sheet_units(&session, headers, &removed, rules, &mut budget, &mut counts).await;
    drop(session);
    units.extend(sheet_units);
    let (bytes, summary) = task::spawn_blocking(move || {
        let files = report(&units);
        let recorded = Recorded {
            scripts: &scripts,
            stylesheets: &sheets,
            rule_usage: &rules,
            files: &files,
        };
        Ok::<_, serde_json::Error>((serde_json::to_vec(&recorded)?, summary(&files, counts)))
    })
    .await
    .map_err(|error| CaptureError::Io(error.to_string()))?
    .map_err(|error| CaptureError::Io(error.to_string()))?;
    spool.write(&bytes)?;
    Ok(summary)
}

/// The page's scripts among `scripts`, and their copies grouped into units with their text and
/// maps read through tab `tab` while `budget` lasts, the most unused first.
async fn script_units(
    browser: &Browser,
    tab: &str,
    scripts: Vec<ScriptCoverage>,
    budget: &mut u64,
    counts: &mut Counts,
) -> (Vec<ScriptCoverage>, Vec<Unit>) {
    let total = scripts.len();
    let mut scripts: Vec<ScriptCoverage> = scripts
        .into_iter()
        .filter(|script| page_script(&script.url))
        .collect();
    let ran_urls: HashSet<String> = scripts
        .iter()
        .filter(|script| ran(script))
        .map(|script| script.url.clone())
        .collect();
    scripts.retain(|script| ran(script) || !ran_urls.contains(&script.url));
    counts.excluded_scripts = total - scripts.len();
    scripts.sort_by_key(|script| Reverse(script.script_id.parse::<u64>().unwrap_or_default()));
    let origins = Origins::open(browser, tab, Instant::now() + SOURCES_DEADLINE).await;
    let mut units: Vec<Unit> = Vec::new();
    let mut grouped: HashMap<(String, Option<(u32, u32)>), usize> = HashMap::new();
    for script in &scripts {
        let inline_at = origins
            .as_ref()
            .and_then(|origins| origins.inline_at(&script.script_id, &script.url));
        let length = script
            .functions
            .iter()
            .flat_map(|function| &function.ranges)
            .map(|range| range.end_offset)
            .max()
            .unwrap_or_default();
        let ranges = script.functions.iter().flat_map(|function| {
            function
                .ranges
                .iter()
                .map(|range| (range.start_offset, range.end_offset, range.count > 0))
        });
        let usage = Usage::of_text(length, ranges);
        let dead = script.functions.iter().filter_map(|function| {
            let whole = function.ranges.first()?;
            (whole.count == 0 && !function.function_name.is_empty()).then(|| {
                (
                    function.function_name.clone(),
                    whole.start_offset,
                    whole.end_offset,
                )
            })
        });
        match grouped.get(&(script.url.clone(), inline_at)) {
            Some(&at) => {
                let unit = &mut units[at];
                unit.length = unit.length.max(length);
                unit.usage.merge(usage);
                unit.ids.push(script.script_id.clone());
                unit.dead.extend(dead);
            }
            None => {
                grouped.insert((script.url.clone(), inline_at), units.len());
                let name = match inline_at {
                    Some(_) => format!("{}{INLINE}", file_name(&script.url)),
                    None => file_name(&script.url),
                };
                units.push(Unit {
                    language: Language::Js,
                    url: script.url.clone(),
                    name,
                    length,
                    usage,
                    ids: vec![script.script_id.clone()],
                    lines: None,
                    content: Vec::new(),
                    first_line: inline_at.map_or(0, |(line, _)| line),
                    map: None,
                    dead: dead.collect(),
                });
            }
        }
    }
    units.sort_by_key(|unit| Reverse(unit.usage.unused_bytes()));
    for unit in &mut units {
        let read = match &origins {
            Some(origins) if afford(budget, unit.length) => read_script(origins, unit).await,
            _ => false,
        };
        if !read {
            counts.unread += 1;
        }
    }
    (scripts, units)
}

/// Reads the text and map of `unit` from the first of its copies the tab still has.
async fn read_script(origins: &Origins<'_>, unit: &mut Unit) -> bool {
    for id in unit.ids.clone() {
        if let Some((text, map)) = origins.script_text(&id, &unit.url).await {
            unit.adopt_text(&text);
            unit.map = map;
            return true;
        }
    }
    false
}

/// Takes `length` from `budget` when the text is short enough and the budget holds it.
fn afford(budget: &mut u64, length: u32) -> bool {
    let wanted = u64::from(length);
    if length > MAX_TEXT_UNITS || wanted > *budget {
        return false;
    }
    *budget -= wanted;
    true
}

/// The page's stylesheets among `headers`, and their copies grouped into units with the rules of
/// `rules` that applied and their text read through `session` while `budget` lasts.
async fn sheet_units(
    session: &CaptureSession,
    headers: HashMap<String, SheetHeader>,
    removed: &HashSet<String>,
    rules: Vec<RuleUsage>,
    budget: &mut u64,
    counts: &mut Counts,
) -> (Vec<SheetHeader>, Vec<RuleUsage>, Vec<Unit>) {
    let mut by_sheet: HashMap<&str, Vec<Marked>> = HashMap::new();
    for rule in &rules {
        by_sheet
            .entry(rule.style_sheet_id.as_str())
            .or_default()
            .push((
                offset(rule.start_offset),
                offset(rule.end_offset),
                rule.used,
            ));
    }
    let mut sheets: Vec<SheetHeader> = Vec::new();
    for header in headers.into_values() {
        match header.origin == AUTHOR_ORIGIN
            && !header.is_constructed
            && !header.source_url.is_empty()
        {
            true if header.length > 0.0 => sheets.push(header),
            true => {}
            false => counts.excluded_sheets += 1,
        }
    }
    sheets.sort_by(|a, b| {
        let gone = |header: &SheetHeader| removed.contains(&header.style_sheet_id);
        (&a.source_url, gone(a)).cmp(&(&b.source_url, gone(b)))
    });
    let mut units: Vec<Unit> = Vec::new();
    let mut grouped: HashMap<(String, bool, u32, u32), usize> = HashMap::new();
    for sheet in &sheets {
        let ranges = by_sheet
            .remove(sheet.style_sheet_id.as_str())
            .unwrap_or_default();
        let usage = Usage::of_text(offset(sheet.length), ranges);
        let (line, column) = (offset(sheet.start_line), offset(sheet.start_column));
        let key = (sheet.source_url.clone(), sheet.is_inline, line, column);
        match grouped.get(&key) {
            Some(&at) => {
                units[at].usage.merge(usage);
                units[at].ids.push(sheet.style_sheet_id.clone());
            }
            None => {
                grouped.insert(key, units.len());
                let name = match sheet.is_inline {
                    true => format!("{}{INLINE}", file_name(&sheet.source_url)),
                    false => file_name(&sheet.source_url),
                };
                units.push(Unit {
                    language: Language::Css,
                    url: sheet.source_url.clone(),
                    name,
                    length: offset(sheet.length),
                    usage,
                    ids: vec![sheet.style_sheet_id.clone()],
                    lines: None,
                    content: Vec::new(),
                    first_line: if sheet.is_inline { line } else { 0 },
                    map: None,
                    dead: Vec::new(),
                });
            }
        }
    }
    let kept: HashSet<&str> = sheets
        .iter()
        .map(|sheet| sheet.style_sheet_id.as_str())
        .collect();
    let rules: Vec<RuleUsage> = rules
        .into_iter()
        .filter(|rule| kept.contains(rule.style_sheet_id.as_str()))
        .collect();
    units.sort_by_key(|unit| Reverse(unit.usage.unused_bytes()));
    for unit in &mut units {
        let mut read = false;
        if afford(budget, unit.length) {
            for id in unit.ids.clone() {
                let text = session
                    .call("CSS.getStyleSheetText", json!({ "styleSheetId": id }))
                    .await;
                if let Ok(reply) = text
                    && let Some(text) = reply["text"].as_str()
                {
                    unit.adopt_text(text);
                    read = true;
                    break;
                }
            }
        }
        if !read {
            counts.unread += 1;
        }
    }
    (sheets, rules, units)
}

/// An offset or line Blink reports as a number.
fn offset(value: f64) -> u32 {
    value.clamp(0.0, f64::from(u32::MAX)) as u32
}

/// What `inspect` answers of the coverage capture at `path` for `query`.
pub(super) async fn inspect(path: PathBuf, query: Value) -> Result<Value, BrowserError> {
    let query: CoverageQuery = serde_json::from_value(query).map_err(bad_query)?;
    let Some(wanted) = query.file else {
        return Err(BrowserError::Refused(NO_COVERAGE_QUERY.to_owned()));
    };
    let limit = query
        .limit
        .unwrap_or(DEFAULT_INSPECT_LIMIT)
        .min(MAX_INSPECT_LIMIT);
    let files = task::spawn_blocking(move || read_files(&path))
        .await
        .map_err(|error| BrowserError::Refused(error.to_string()))??;
    Ok(inspected(&files, &wanted, limit))
}

fn read_files(path: &Path) -> Result<Vec<FileReport>, BrowserError> {
    let refused = |error: io::Error| BrowserError::Refused(error.to_string());
    let file = File::open(path).map_err(refused)?;
    if file.metadata().map_err(refused)?.len() > MAX_INSPECT_BYTES {
        return Err(BrowserError::Refused(TOO_LARGE_TO_INSPECT.to_owned()));
    }
    let kept: Kept = serde_json::from_reader(BufReader::new(file))
        .map_err(|error| BrowserError::Refused(format!("{COVERAGE_UNREADABLE}: {error}")))?;
    Ok(kept.files)
}

/// The files among `files` whose name holds `wanted`, the most unused first, each with at most
/// `limit` of its unused ranges and functions.
fn inspected(files: &[FileReport], wanted: &str, limit: usize) -> Value {
    let matched: Vec<&FileReport> = files
        .iter()
        .filter(|file| file.file.contains(wanted))
        .collect();
    let listed: Vec<Value> = matched
        .iter()
        .take(MAX_INSPECT_FILES)
        .map(|file| {
            let mut listed = entry(file);
            listed["unused"] = json!(file.unused.iter().take(limit).collect::<Vec<_>>());
            listed["unused_more"] =
                json!(file.unused.len().saturating_sub(limit) + file.unused_dropped);
            listed["unused_functions"] =
                json!(file.functions.iter().take(limit).collect::<Vec<_>>());
            listed["functions_more"] =
                json!(file.functions.len().saturating_sub(limit) + file.functions_dropped);
            listed
        })
        .collect();
    json!({
        "files": listed,
        "more": matched.len().saturating_sub(MAX_INSPECT_FILES),
        "untrusted": true,
    })
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const APP: &str = "http://localhost:5173/assets/app.js";
    const APP_FILE: &str = "assets/app.js";
    const ORIGINAL: &str = "src/app.ts";
    const LIBRARY: &str = "node_modules/lib/index.js";
    const STYLES: &str = "styles.css";
    const DEAD: &str = "neverCalled";
    /// Four lines of ten units each.
    const LINE_STARTS: [u32; 4] = [0, 10, 20, 30];
    /// Lines 0, 1 and 3 map to lines 11, 12 and 14 of [`ORIGINAL`]; line 2 maps nowhere.
    const MAPPINGS: &str = "AAUA;AACA;;AAEA";

    #[test_case(vec![(0, 100, true), (20, 40, false), (25, 30, true)], &[(0, 20), (25, 30), (40, 100)], &[(20, 25), (30, 40)] ; "an_unused_block_carves_out_of_a_used_function_and_a_used_one_out_of_it")]
    #[test_case(vec![(0, 10, true), (20, 30, false)], &[(0, 10)], &[(20, 30)] ; "text_outside_every_range_is_neither")]
    #[test_case(vec![(0, 50, false), (10, 20, true)], &[(10, 20)], &[(0, 10), (20, 50)] ; "a_used_rule_nested_in_an_unused_one")]
    #[test_case(vec![(0, 10, true), (0, 10, false)], &[], &[(0, 10)] ; "of_two_equal_ranges_the_later_is_inner")]
    #[test_case(vec![(0, 30, true), (20, 50, false)], &[(0, 20)], &[(20, 30)] ; "a_crossing_range_is_cut_at_its_parents_end")]
    #[test_case(vec![(30, 40, false), (0, 10, true), (10, 30, true), (35, 35, true)], &[(0, 30)], &[(30, 40)] ; "unsorted_adjacent_and_empty_ranges")]
    fn each_byte_counts_as_its_innermost_range(
        ranges: Vec<Marked>,
        used: &[Span],
        unused: &[Span],
    ) {
        let usage = Usage::of(ranges);

        assert_eq!(
            usage,
            Usage {
                used: used.to_vec(),
                unused: unused.to_vec()
            }
        );
    }

    #[test]
    fn a_script_counts_what_no_range_covers_as_unused() {
        let usage = Usage::of_text(100, [(0, 80, true), (10, 30, false)]);

        assert_eq!(usage.used, [(0, 10), (30, 80)]);
        assert_eq!(usage.unused, [(10, 30), (80, 100)]);
    }

    #[test]
    fn a_byte_either_copy_used_is_used() {
        let mut first = Usage::of_text(100, [(0, 100, true), (10, 50, false)]);

        first.merge(Usage::of_text(
            100,
            [(0, 100, true), (10, 50, false), (20, 30, true)],
        ));

        assert_eq!(first.used, [(0, 10), (20, 30), (50, 100)]);
        assert_eq!(first.unused, [(10, 20), (30, 50)]);
    }

    #[test]
    fn text_past_what_chromium_reported_did_not_run() {
        let mut unit = Unit {
            length: 30,
            usage: Usage::of_text(30, [(0, 30, true)]),
            ..mapped_unit()
        };

        unit.adopt_text(&"x".repeat(40));

        assert_eq!(unit.length, 40);
        assert_eq!(unit.usage.used, [(0, 30)]);
        assert_eq!(unit.usage.unused, [(30, 40)]);
    }

    #[test]
    fn whitespace_between_rules_leaves_their_lines_out() {
        const SHEET: &str = ".gone { }\n.used { }\n  .kept { }\n.gone2 { }\n";
        let used = [(10, 19), (22, 31)];
        let mut unit = Unit {
            map: None,
            length: SHEET.len() as u32,
            usage: Usage::of_text(
                SHEET.len() as u32,
                used.map(|(start, end)| (start, end, true)),
            ),
            ..mapped_unit()
        };

        unit.adopt_text(SHEET);

        let lines: Vec<_> = unit
            .usage
            .unused
            .iter()
            .filter_map(|(start, end)| unit.generated_lines(*start, *end))
            .collect();
        assert_eq!(lines, [(1, 1), (4, 4)]);
    }

    #[test]
    fn lines_count_utf16_units() {
        assert_eq!(line_starts("é\n😀x\nend"), (vec![0, 2, 6], 9));
    }

    fn mapped_unit() -> Unit {
        let map = json!({ "version": 3, "sources": [ORIGINAL], "mappings": MAPPINGS });
        Unit {
            language: Language::Js,
            url: APP.to_owned(),
            name: file_name(APP),
            length: 40,
            usage: Usage::of_text(40, [(0, 40, true), (10, 30, false)]),
            ids: Vec::new(),
            lines: Some(LINE_STARTS.to_vec()),
            content: Vec::new(),
            first_line: 0,
            map: SourceMap::parse(map.to_string().as_bytes(), None).map(Arc::new),
            dead: vec![(DEAD.to_owned(), 10, 20), ("ran".to_owned(), 0, 10)],
        }
    }

    #[test]
    fn a_mapped_script_splits_its_bytes_and_unused_lines_between_its_sources() {
        let files = report(&[mapped_unit()]);

        assert_eq!(
            files,
            [
                FileReport {
                    file: APP_FILE.to_owned(),
                    language: Language::Js,
                    used_bytes: 0,
                    unused_bytes: 10,
                    mapped: false,
                    lines: true,
                    unused: vec![LineRange {
                        start_line: 3,
                        end_line: 3
                    }],
                    unused_dropped: 0,
                    functions: Vec::new(),
                    functions_dropped: 0,
                },
                FileReport {
                    file: ORIGINAL.to_owned(),
                    language: Language::Js,
                    used_bytes: 20,
                    unused_bytes: 10,
                    mapped: true,
                    lines: true,
                    unused: vec![LineRange {
                        start_line: 12,
                        end_line: 12
                    }],
                    unused_dropped: 0,
                    functions: vec![DeadFunction {
                        function: DEAD.to_owned(),
                        line: Some(12)
                    }],
                    functions_dropped: 0,
                },
            ]
        );
    }

    #[test]
    fn an_unread_script_keeps_its_bytes_without_lines() {
        let unit = Unit {
            lines: None,
            map: None,
            ..mapped_unit()
        };

        let files = report(&[unit]);

        assert_eq!(files.len(), 1);
        assert_eq!(
            (files[0].used_bytes, files[0].unused_bytes, files[0].lines),
            (20, 20, false)
        );
        assert!(files[0].unused.is_empty());
        assert_eq!(
            files[0].functions,
            [DeadFunction {
                function: DEAD.to_owned(),
                line: None
            }]
        );
    }

    #[test]
    fn an_inline_script_counts_lines_of_its_document() {
        let unit = Unit {
            map: None,
            first_line: 7,
            ..mapped_unit()
        };

        let files = report(&[unit]);

        assert_eq!(
            files[0].unused,
            [LineRange {
                start_line: 9,
                end_line: 10
            }]
        );
        assert_eq!(files[0].functions[0].line, Some(9));
    }

    fn file(name: &str, language: Language, used: u64, unused: u64, mapped: bool) -> FileReport {
        FileReport {
            file: name.to_owned(),
            language,
            used_bytes: used,
            unused_bytes: unused,
            mapped,
            lines: true,
            unused: vec![
                LineRange {
                    start_line: 1,
                    end_line: 2,
                },
                LineRange {
                    start_line: 5,
                    end_line: 5,
                },
            ],
            unused_dropped: 0,
            functions: vec![
                DeadFunction {
                    function: DEAD.to_owned(),
                    line: Some(1),
                },
                DeadFunction {
                    function: "alsoDead".to_owned(),
                    line: Some(5),
                },
            ],
            functions_dropped: 0,
        }
    }

    fn files() -> Vec<FileReport> {
        vec![
            file(LIBRARY, Language::Js, 0, 30, false),
            file(ORIGINAL, Language::Js, 20, 10, true),
            file(STYLES, Language::Css, 5, 5, false),
            file(APP_FILE, Language::Js, 4, 0, false),
        ]
    }

    #[test]
    fn the_summary_totals_each_language_and_side() {
        let summary = summary(&files(), Counts::default());

        assert_eq!(
            summary["js"],
            json!({ "files": 3, "bytes": 64, "used_bytes": 24, "unused_bytes": 40, "used_pct": 37.5, "mapped_pct": 46.9 })
        );
        assert_eq!(
            summary["css"],
            json!({ "files": 1, "bytes": 10, "used_bytes": 5, "unused_bytes": 5, "used_pct": 50.0 })
        );
        assert_eq!(
            summary["library"],
            json!({ "bytes": 30, "used_bytes": 0, "unused_bytes": 30, "used_pct": 0.0 })
        );
        assert_eq!(summary["project"]["bytes"], json!(44));
        let top: Vec<&Value> = summary["top_unused"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| &entry["file"])
            .collect();
        assert_eq!(top, [&json!(LIBRARY), &json!(ORIGINAL), &json!(STYLES)]);
        assert_eq!(summary["top_unused"][0]["library"], json!(true));
    }

    #[test]
    fn inspect_lists_a_files_unused_lines_and_functions_up_to_the_limit() {
        let inspected = inspected(&files(), ORIGINAL, 1);

        let listed = &inspected["files"][0];
        assert_eq!(listed["file"], json!(ORIGINAL));
        assert_eq!(
            listed["unused"],
            json!([{ "start_line": 1, "end_line": 2 }])
        );
        assert_eq!(listed["unused_more"], json!(1));
        assert_eq!(
            listed["unused_functions"],
            json!([{ "function": DEAD, "line": 1 }])
        );
        assert_eq!(listed["functions_more"], json!(1));
        assert_eq!(inspected["more"], json!(0));
    }

    #[tokio::test]
    async fn inspect_without_a_file_is_refused() {
        let refused = inspect(PathBuf::new(), json!({ "limit": 3 })).await;

        assert_eq!(
            refused,
            Err(BrowserError::Refused(NO_COVERAGE_QUERY.to_owned()))
        );
    }
}
