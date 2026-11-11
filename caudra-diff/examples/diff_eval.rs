//! Measures `caudra_diff::diff` over the golden fixtures and over corpora mined
//! by `scripts/diff-corpus.py`, writes one TSV row per pair, and prints a
//! summary per language.
//!
//! ```text
//! cargo run --release -p caudra-diff --example diff_eval -- \
//!     --corpus DIR... [--goldens DIR] --out FILE.tsv [--label NAME] [--compare OLD.tsv] [--line | --untimed | --unbounded]
//! ```
//!
//! `--untimed` holds the syntax engine to its size and work limits but not the
//! clock, so quality comparisons do not depend on machine load. Judge latency
//! and deadline fallbacks only from a timed release run.
//!
//! `--unbounded` lifts every limit but the size gates and fills the `work`,
//! `tree_nodes` and `unmatched_nodes` columns with what each pair needed, the
//! data to set the budget from.

#[path = "../tests/support/golden.rs"]
mod golden;

use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use caudra_diff::{
    Cost, Diff, DiffLine, DiffSpan, Engine, LineClass, SpanKind, diff, diff_unbounded, diff_untimed,
};
use serde::Deserialize;

use golden::{Side, load_cases};

const MANIFEST: &str = "manifest.jsonl";
const GOLDEN_SOURCE: &str = "golden";
const DEFAULT_LABEL: &str = "run";
const TOTAL: &str = "(all)";
const COLUMNS: [&str; 24] = [
    "label",
    "source",
    "lang",
    "pair",
    "bytes",
    "micros",
    "engine",
    "fallback",
    "changed_lines",
    "moved_lines",
    "blank_lines",
    "format_lines",
    "content_lines",
    "changed_bytes",
    "emphasized_bytes",
    "moved_bytes",
    "content_bytes",
    "moves",
    "mismatched",
    "folded_lines",
    "shown_rows",
    "work",
    "tree_nodes",
    "unmatched_nodes",
];
/// The columns a TSV written before folding was measured has, which still
/// loads for `--compare`.
const UNFOLDED_COLUMNS: usize = 19;
/// The columns a TSV written before costs were measured has.
const UNCOSTED_COLUMNS: usize = 21;
const PERCENTILES: [f64; 3] = [0.50, 0.95, 0.99];
const NEAR_MATCH_RATIO: f64 = 0.01;
const MICROS_PER_MILLI: f64 = 1000.0;
const PERCENT: f64 = 100.0;
const USAGE: &str = "usage: diff_eval --corpus DIR... [--goldens DIR] --out FILE.tsv [--label NAME] [--compare OLD.tsv] [--line | --untimed | --unbounded]";

/// Which engine a run measures.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum Mode {
    #[default]
    Timed,
    Untimed,
    Unbounded,
    Line,
}

#[derive(Default)]
struct Args {
    corpora: Vec<PathBuf>,
    goldens: Option<PathBuf>,
    out: Option<PathBuf>,
    label: Option<String>,
    compare: Option<PathBuf>,
    mode: Mode,
}

impl Args {
    fn parse(raw: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut args = Self::default();
        let mut flag = None;
        for word in raw {
            let mode = match word.as_str() {
                "--line" => Some(Mode::Line),
                "--untimed" => Some(Mode::Untimed),
                "--unbounded" => Some(Mode::Unbounded),
                _ => None,
            };
            if let Some(mode) = mode {
                if args.mode != Mode::Timed {
                    return Err(USAGE.to_owned());
                }
                args.mode = mode;
                flag = None;
                continue;
            }
            if word.starts_with("--") {
                flag = Some(word);
                continue;
            }
            match flag.as_deref() {
                Some("--corpus") => {
                    args.corpora.push(word.into());
                    continue;
                }
                Some("--goldens") => args.goldens = Some(word.into()),
                Some("--out") => args.out = Some(word.into()),
                Some("--label") => args.label = Some(word),
                Some("--compare") => args.compare = Some(word.into()),
                _ => return Err(format!("unexpected argument `{word}`\n{USAGE}")),
            }
            flag = None;
        }
        if args.out.is_none() || (args.corpora.is_empty() && args.goldens.is_none()) {
            return Err(USAGE.to_owned());
        }
        Ok(args)
    }
}

#[derive(Deserialize)]
struct ManifestRow {
    path: String,
    lang: String,
    before: String,
    after: String,
}

/// One measured pair, as written to and read back from the TSV.
struct Row {
    label: String,
    source: String,
    lang: String,
    pair: String,
    bytes: usize,
    micros: u64,
    engine: String,
    fallback: bool,
    changed_lines: usize,
    moved_lines: usize,
    blank_lines: usize,
    format_lines: usize,
    content_lines: usize,
    changed_bytes: usize,
    emphasized_bytes: usize,
    moved_bytes: usize,
    content_bytes: usize,
    moves: usize,
    mismatched: Option<usize>,
    folded_lines: usize,
    shown_rows: usize,
    cost: Option<Cost>,
}

impl Row {
    fn to_tsv(&self) -> String {
        let mismatched = self
            .mismatched
            .map(|count| count.to_string())
            .unwrap_or_default();
        let cost = |field: fn(&Cost) -> usize| {
            self.cost
                .as_ref()
                .map(|cost| field(cost).to_string())
                .unwrap_or_default()
        };
        [
            self.label.clone(),
            self.source.clone(),
            self.lang.clone(),
            self.pair.clone(),
            self.bytes.to_string(),
            self.micros.to_string(),
            self.engine.clone(),
            self.fallback.to_string(),
            self.changed_lines.to_string(),
            self.moved_lines.to_string(),
            self.blank_lines.to_string(),
            self.format_lines.to_string(),
            self.content_lines.to_string(),
            self.changed_bytes.to_string(),
            self.emphasized_bytes.to_string(),
            self.moved_bytes.to_string(),
            self.content_bytes.to_string(),
            self.moves.to_string(),
            mismatched,
            self.folded_lines.to_string(),
            self.shown_rows.to_string(),
            cost(|cost| cost.work),
            cost(|cost| cost.tree_nodes),
            cost(|cost| cost.unmatched_nodes),
        ]
        .join("\t")
    }

    fn from_tsv(line: &str) -> Result<Self, String> {
        let mut fields: Vec<&str> = line.split('\t').collect();
        let folding = fields.split_off(UNFOLDED_COLUMNS.min(fields.len()));
        let [
            label,
            source,
            lang,
            pair,
            bytes,
            micros,
            engine,
            fallback,
            changed_lines,
            moved_lines,
            blank_lines,
            format_lines,
            content_lines,
            changed_bytes,
            emphasized_bytes,
            moved_bytes,
            content_bytes,
            moves,
            mismatched,
        ] = fields[..]
        else {
            return Err(format!("expected {} columns: {line}", COLUMNS.len()));
        };
        let number = |field: &str| {
            field
                .parse::<usize>()
                .map_err(|error| format!("`{field}`: {error}"))
        };
        let optional = |at: usize| folding.get(at).copied().map_or(Ok(0), number);
        let cost = match folding.get(2..) {
            Some([work, tree_nodes, unmatched_nodes]) if !work.is_empty() => Some(Cost {
                work: number(work)?,
                tree_nodes: number(tree_nodes)?,
                unmatched_nodes: number(unmatched_nodes)?,
            }),
            _ => None,
        };
        Ok(Self {
            label: label.to_owned(),
            source: source.to_owned(),
            lang: lang.to_owned(),
            pair: pair.to_owned(),
            bytes: number(bytes)?,
            micros: micros
                .parse()
                .map_err(|error| format!("`{micros}`: {error}"))?,
            engine: engine.to_owned(),
            fallback: fallback
                .parse()
                .map_err(|error| format!("`{fallback}`: {error}"))?,
            changed_lines: number(changed_lines)?,
            moved_lines: number(moved_lines)?,
            blank_lines: number(blank_lines)?,
            format_lines: number(format_lines)?,
            content_lines: number(content_lines)?,
            changed_bytes: number(changed_bytes)?,
            emphasized_bytes: number(emphasized_bytes)?,
            moved_bytes: number(moved_bytes)?,
            content_bytes: number(content_bytes)?,
            moves: number(moves)?,
            mismatched: (!mismatched.is_empty())
                .then(|| number(mismatched))
                .transpose()?,
            folded_lines: optional(0)?,
            shown_rows: optional(1)?,
            cost,
        })
    }

    fn is_golden(&self) -> bool {
        self.source == GOLDEN_SOURCE
    }
}

/// What one diff shows, counted from its spans. Every non-moved changed line
/// is exactly one of blank, format, or content.
#[derive(Default)]
struct Shown {
    changed_lines: usize,
    moved_lines: usize,
    blank_lines: usize,
    format_lines: usize,
    content_lines: usize,
    changed_bytes: usize,
    emphasized_bytes: usize,
    moved_bytes: usize,
    content_bytes: usize,
    /// Hunk rows a renderer folds into a summary row.
    folded_lines: usize,
    /// Hunk rows a renderer draws once every fold has its summary row.
    shown_rows: usize,
}

impl Shown {
    fn of(diff: &Diff) -> Self {
        let folds = diff.folds();
        let folded = folds.iter().flatten();
        let mut shown = Self {
            folded_lines: folded.clone().map(|run| run.len()).sum(),
            shown_rows: diff
                .hunks
                .iter()
                .map(|hunk| hunk.lines.len())
                .sum::<usize>()
                - folded.map(|run| run.len() - 1).sum::<usize>(),
            ..Self::default()
        };
        for line in diff.hunks.iter().flat_map(|hunk| &hunk.lines) {
            let class = LineClass::of(line, diff.engine);
            *match class {
                LineClass::Unchanged => continue,
                LineClass::Moved => &mut shown.moved_lines,
                LineClass::Blank => &mut shown.blank_lines,
                LineClass::Format => &mut shown.format_lines,
                LineClass::Content => &mut shown.content_lines,
            } += 1;
            let moved = class == LineClass::Moved;
            let sides: &[&Vec<DiffSpan>] = match line {
                DiffLine::Unchanged(_) => &[],
                DiffLine::Reindented { before, after } => &[before, after],
                DiffLine::Removed(spans) | DiffLine::Added(spans) => &[spans],
            };
            shown.changed_lines += 1;
            for span in sides.iter().copied().flatten() {
                let bytes = span.text.len();
                shown.changed_bytes += bytes;
                match span.kind {
                    SpanKind::Changed | SpanKind::Whitespace => shown.emphasized_bytes += bytes,
                    SpanKind::Moved(_) => shown.moved_bytes += bytes,
                    SpanKind::Plain => {}
                }
                if !moved && matches!(span.kind, SpanKind::Changed) {
                    shown.content_bytes += non_whitespace_bytes(&span.text);
                }
            }
        }
        shown
    }
}

fn non_whitespace_bytes(text: &str) -> usize {
    text.chars()
        .filter(|character| !character.is_whitespace())
        .map(char::len_utf8)
        .sum()
}

struct Measured {
    diff: Diff,
    micros: u64,
    cost: Option<Cost>,
}

fn measure(path: &Path, before: &str, after: &str, mode: Mode) -> Measured {
    let start = Instant::now();
    let (diff, cost) = match mode {
        Mode::Timed => (diff(Some(path), before, after), None),
        Mode::Untimed => (diff_untimed(Some(path), before, after), None),
        Mode::Unbounded => {
            let (diff, cost) = diff_unbounded(Some(path), before, after);
            (diff, Some(cost))
        }
        Mode::Line => (diff(None, before, after), None),
    };
    let micros = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
    Measured { diff, micros, cost }
}

fn row(
    label: &str,
    source: &str,
    lang: &str,
    pair: String,
    bytes: usize,
    measured: &Measured,
) -> Row {
    let shown = Shown::of(&measured.diff);
    Row {
        label: label.to_owned(),
        source: source.to_owned(),
        lang: lang.to_owned(),
        pair,
        bytes,
        micros: measured.micros,
        engine: format!("{:?}", measured.diff.engine),
        fallback: matches!(measured.diff.engine, Engine::Line(_)),
        changed_lines: shown.changed_lines,
        moved_lines: shown.moved_lines,
        blank_lines: shown.blank_lines,
        format_lines: shown.format_lines,
        content_lines: shown.content_lines,
        changed_bytes: shown.changed_bytes,
        emphasized_bytes: shown.emphasized_bytes,
        moved_bytes: shown.moved_bytes,
        content_bytes: shown.content_bytes,
        moves: measured.diff.moves.len(),
        mismatched: None,
        folded_lines: shown.folded_lines,
        shown_rows: shown.shown_rows,
        cost: measured.cost.clone(),
    }
}

fn golden_rows(dir: &Path, label: &str, mode: Mode) -> Result<Vec<Row>, String> {
    let cases = load_cases(dir).map_err(|error| error.to_string())?;
    Ok(cases
        .iter()
        .map(|case| {
            let measured = measure(
                &case.path,
                case.side(Side::Before),
                case.side(Side::After),
                mode,
            );
            let (_, score) = case.score(&measured.diff);
            Row {
                mismatched: Some(score),
                ..row(
                    label,
                    GOLDEN_SOURCE,
                    &case.lang,
                    case.name.clone(),
                    case.bytes(),
                    &measured,
                )
            }
        })
        .collect())
}

fn corpus_rows(dir: &Path, label: &str, mode: Mode) -> Result<Vec<Row>, String> {
    let read = |path: &Path| {
        fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
    };
    let source = dir.file_name().map_or_else(
        || dir.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    let manifest = dir.join(MANIFEST);
    let mut rows = Vec::new();
    for entry in read(&manifest)?.lines() {
        let entry: ManifestRow = serde_json::from_str(entry)
            .map_err(|error| format!("{}: {error}", manifest.display()))?;
        let before = read(&dir.join(&entry.before))?;
        let after = read(&dir.join(&entry.after))?;
        let measured = measure(Path::new(&entry.path), &before, &after, mode);
        rows.push(row(
            label,
            &source,
            &entry.lang,
            entry.before,
            before.len() + after.len(),
            &measured,
        ));
    }
    Ok(rows)
}

fn percentile(sorted: &[u64], fraction: f64) -> f64 {
    let rank = (fraction * sorted.len() as f64).ceil() as usize;
    sorted
        .get(rank.saturating_sub(1))
        .map_or(0.0, |&micros| micros as f64 / MICROS_PER_MILLI)
}

/// One language's corpus pairs, reduced to what a run is judged on.
struct CorpusSummary {
    pairs: usize,
    latency_ms: [f64; 3],
    fallback_rate: f64,
    reasons: BTreeMap<String, usize>,
    emphasis_ratio: f64,
    moves: usize,
    non_moved_lines: BTreeMap<(String, String), usize>,
    content_lines: BTreeMap<(String, String), usize>,
    folded_lines: usize,
    shown_rows: usize,
}

impl CorpusSummary {
    fn of(rows: &[&Row]) -> Self {
        let mut micros: Vec<u64> = rows.iter().map(|row| row.micros).collect();
        micros.sort_unstable();
        let mut reasons = BTreeMap::new();
        for row in rows.iter().filter(|row| row.fallback) {
            *reasons.entry(row.engine.clone()).or_default() += 1;
        }
        let ratios: Vec<f64> = rows
            .iter()
            .filter(|row| row.changed_bytes > 0)
            .map(|row| row.emphasized_bytes as f64 / row.changed_bytes as f64)
            .collect();
        let per_pair = |count: fn(&Row) -> usize| {
            rows.iter()
                .map(|row| ((row.source.clone(), row.pair.clone()), count(row)))
                .collect()
        };
        Self {
            pairs: rows.len(),
            latency_ms: PERCENTILES.map(|fraction| percentile(&micros, fraction)),
            fallback_rate: reasons.values().sum::<usize>() as f64 / rows.len() as f64,
            reasons,
            emphasis_ratio: ratios.iter().sum::<f64>() / ratios.len().max(1) as f64,
            moves: rows.iter().map(|row| row.moves).sum(),
            non_moved_lines: per_pair(|row| row.changed_lines - row.moved_lines),
            content_lines: per_pair(|row| row.content_lines),
            folded_lines: rows.iter().map(|row| row.folded_lines).sum(),
            shown_rows: rows.iter().map(|row| row.shown_rows).sum(),
        }
    }
}

/// One language's goldens: bytes labelled unlike the fixture, and how many
/// cases match exactly or nearly.
struct GoldenSummary {
    cases: usize,
    bytes: usize,
    mismatched: usize,
    exact: usize,
    near: usize,
}

impl GoldenSummary {
    fn of(rows: &[&Row]) -> Self {
        let mismatched = |row: &Row| row.mismatched.unwrap_or_default();
        Self {
            cases: rows.len(),
            bytes: rows.iter().map(|row| row.bytes).sum(),
            mismatched: rows.iter().map(|row| mismatched(row)).sum(),
            exact: rows.iter().filter(|row| mismatched(row) == 0).count(),
            near: rows
                .iter()
                .filter(|row| mismatched(row) as f64 <= NEAR_MATCH_RATIO * row.bytes as f64)
                .count(),
        }
    }
}

struct Summary {
    corpus: BTreeMap<String, CorpusSummary>,
    goldens: BTreeMap<String, GoldenSummary>,
}

impl Summary {
    fn of(rows: &[Row]) -> Self {
        let mut corpus: BTreeMap<String, Vec<&Row>> = BTreeMap::new();
        let mut goldens: BTreeMap<String, Vec<&Row>> = BTreeMap::new();
        for row in rows {
            let groups = match row.is_golden() {
                true => &mut goldens,
                false => &mut corpus,
            };
            groups.entry(row.lang.clone()).or_default().push(row);
        }
        if let Some(all) =
            (!goldens.is_empty()).then(|| goldens.values().flatten().copied().collect())
        {
            goldens.insert(TOTAL.to_owned(), all);
        }
        Self {
            corpus: corpus
                .into_iter()
                .map(|(lang, rows)| (lang, CorpusSummary::of(&rows)))
                .collect(),
            goldens: goldens
                .into_iter()
                .map(|(lang, rows)| (lang, GoldenSummary::of(&rows)))
                .collect(),
        }
    }

    fn table(&self) -> String {
        let mut out = String::new();
        if !self.goldens.is_empty() {
            let _ = writeln!(
                out,
                "goldens\n{:<12} {:>6} {:>8} {:>10} {:>9} {:>6} {:>6}",
                "lang", "cases", "bytes", "mismatched", "mismatch%", "exact", "<=1%"
            );
            for (lang, golden) in &self.goldens {
                let _ = writeln!(
                    out,
                    "{lang:<12} {:>6} {:>8} {:>10} {:>9.2} {:>6} {:>6}",
                    golden.cases,
                    golden.bytes,
                    golden.mismatched,
                    PERCENT * golden.mismatched as f64 / golden.bytes.max(1) as f64,
                    golden.exact,
                    golden.near,
                );
            }
        }
        if !self.corpus.is_empty() {
            let _ = writeln!(
                out,
                "corpus\n{:<12} {:>6} {:>9} {:>9} {:>9} {:>9} {:>10} {:>6} {:>8} {:>8} {:>8}  fallback reasons",
                "lang",
                "pairs",
                "p50 ms",
                "p95 ms",
                "p99 ms",
                "fallback%",
                "emphasis%",
                "moves",
                "content",
                "folded",
                "shown"
            );
            for (lang, corpus) in &self.corpus {
                let [p50, p95, p99] = corpus.latency_ms;
                let reasons: Vec<String> = corpus
                    .reasons
                    .iter()
                    .map(|(reason, count)| format!("{reason}={count}"))
                    .collect();
                let _ = writeln!(
                    out,
                    "{lang:<12} {:>6} {p50:>9.3} {p95:>9.3} {p99:>9.3} {:>9.1} {:>10.1} {:>6} {:>8} {:>8} {:>8}  {}",
                    corpus.pairs,
                    PERCENT * corpus.fallback_rate,
                    PERCENT * corpus.emphasis_ratio,
                    corpus.moves,
                    corpus.content_lines.values().sum::<usize>(),
                    corpus.folded_lines,
                    corpus.shown_rows,
                    reasons.join(","),
                );
            }
        }
        out
    }

    fn compare(&self, old: &Self) -> String {
        let mut out = String::new();
        let delta = |new: f64, old: f64| format!("{old:.3}->{new:.3} ({:+.3})", new - old);
        let count_delta =
            |new: usize, old: usize| format!("{old}->{new} ({:+})", new as i64 - old as i64);
        for (lang, new) in &self.goldens {
            if let Some(old) = old.goldens.get(lang) {
                let _ = writeln!(
                    out,
                    "golden {lang:<12} mismatched {} exact {}",
                    count_delta(new.mismatched, old.mismatched),
                    count_delta(new.exact, old.exact),
                );
            }
        }
        for (lang, new) in &self.corpus {
            if let Some(old) = old.corpus.get(lang) {
                let non_moved = Joined::of(&new.non_moved_lines, &old.non_moved_lines);
                let _ = writeln!(
                    out,
                    "corpus {lang:<12} non-moved changed lines {} worse {}/{} ({:.2}%)",
                    count_delta(non_moved.new, non_moved.old),
                    non_moved.worse,
                    non_moved.compared,
                    PERCENT * non_moved.worse as f64 / non_moved.compared.max(1) as f64,
                );
                let content = Joined::of(&new.content_lines, &old.content_lines);
                let _ = writeln!(
                    out,
                    "corpus {lang:<12} content lines {}, worse-by-content {}/{}",
                    count_delta(content.new, content.old),
                    content.worse,
                    content.compared,
                );
                let _ = writeln!(
                    out,
                    "corpus {lang:<12} p50 {} p95 {} p99 {} fallback% {} emphasis% {}",
                    delta(new.latency_ms[0], old.latency_ms[0]),
                    delta(new.latency_ms[1], old.latency_ms[1]),
                    delta(new.latency_ms[2], old.latency_ms[2]),
                    delta(PERCENT * new.fallback_rate, PERCENT * old.fallback_rate),
                    delta(PERCENT * new.emphasis_ratio, PERCENT * old.emphasis_ratio),
                );
            }
        }
        out
    }
}

/// One per-pair count summed over the pairs two runs share, and how many of
/// those pairs it rose on.
#[derive(Default)]
struct Joined {
    compared: usize,
    worse: usize,
    old: usize,
    new: usize,
}

impl Joined {
    fn of(
        new: &BTreeMap<(String, String), usize>,
        old: &BTreeMap<(String, String), usize>,
    ) -> Self {
        let mut joined = Self::default();
        for (pair, &new) in new {
            if let Some(&old) = old.get(pair) {
                joined.compared += 1;
                joined.worse += usize::from(new > old);
                joined.old += old;
                joined.new += new;
            }
        }
        joined
    }
}

fn read_rows(path: &Path) -> Result<Vec<Row>, String> {
    let text = fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let header = text.lines().next().unwrap_or_default();
    if ![COLUMNS.len(), UNCOSTED_COLUMNS, UNFOLDED_COLUMNS]
        .iter()
        .any(|&columns| header == COLUMNS[..columns].join("\t"))
    {
        return Err(format!(
            "{}: incompatible columns; TSVs older than the blank/format/content counters do not load, so rerun diff_eval on the old engine (use --line for the line baseline)",
            path.display()
        ));
    }
    text.lines()
        .skip(1)
        .map(|line| Row::from_tsv(line).map_err(|error| format!("{}: {error}", path.display())))
        .collect()
}

fn run() -> Result<(), String> {
    let args = Args::parse(env::args().skip(1))?;
    let label = args.label.as_deref().unwrap_or(DEFAULT_LABEL);
    let mut rows = Vec::new();
    if let Some(dir) = &args.goldens {
        rows.extend(golden_rows(dir, label, args.mode)?);
    }
    for dir in &args.corpora {
        rows.extend(corpus_rows(dir, label, args.mode)?);
    }

    let out = args.out.as_deref().ok_or(USAGE)?;
    let mut tsv = COLUMNS.join("\t");
    for row in &rows {
        tsv.push('\n');
        tsv.push_str(&row.to_tsv());
    }
    tsv.push('\n');
    fs::write(out, tsv).map_err(|error| format!("{}: {error}", out.display()))?;

    let summary = Summary::of(&rows);
    print!("{}", summary.table());
    if let Some(old) = &args.compare {
        println!("compared with {}", old.display());
        print!("{}", summary.compare(&Summary::of(&read_rows(old)?)));
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("diff_eval: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use test_case::test_case;

    use super::{Mode, Row, Shown, Summary, measure, row};

    const COUNTS: &str = "only whole moved lines are excluded from changed lines";
    const COMPARISON: &str = "comparisons join source and pair, regardless of row order";
    const TSV: &str = "TSV preserves the per-pair counts";
    const CLASSES: &str = "non-moved changed lines split into blank, format, and content";
    const FOLDED: &str = "a long format run folds into one shown row";
    const COSTS: &str =
        "an unbounded run records what the syntax engine spent, and no other run does";

    #[test_case("fn a() {\n    first();\n}\nfn b() {\n    second();\n}\n", "fn b() {\n    second();\n}\nfn a() {\n    first();\n}\n", 6, 6; "whole move")]
    #[test_case("fn f() { first(a,b,c,d,e,f); second(g,h,i,j,k,l); }\n", "fn f() { second(g,h,i,j,k,l); first(a,b,c,d,e,f); }\n", 2, 0; "inline move")]
    #[test_case("fn a() {}\n", "fn b() {}\n", 2, 0; "edit")]
    #[test_case("fn a() {}\n", "  fn a() {}\n", 1, 0; "reindent")]
    fn counts_non_moved_changes(before: &str, after: &str, changed: usize, moved: usize) {
        let measured = measure(Path::new("a.rs"), before, after, Mode::Untimed);
        let shown = Shown::of(&measured.diff);
        assert_eq!(
            (shown.changed_lines, shown.moved_lines),
            (changed, moved),
            "{COUNTS}"
        );
        let row = row(
            "test",
            "corpus",
            "rust",
            "pair".to_owned(),
            before.len() + after.len(),
            &measured,
        );
        assert_eq!(
            Row::from_tsv(&row.to_tsv()).expect(TSV).moved_lines,
            moved,
            "{TSV}"
        );
    }

    #[test_case("fn f(a: u8, b: u8) {}\n", "fn f(\n    a: u8,\n    b: u8\n) {}\n", Mode::Untimed, (0, 4, 0), 0; "syntax reflow is format")]
    #[test_case("fn a() {}\n", "  fn a() {}\n", Mode::Untimed, (0, 1, 0), 0; "reindent is format")]
    #[test_case("fn a() {}\nfn b() {}\n", "fn a() {}\n\nfn b() {}\n", Mode::Untimed, (1, 0, 0), 0; "blank insert is blank")]
    #[test_case("fn a() {}\n", "fn b() {}\n", Mode::Untimed, (0, 0, 2), 2; "renamed identifier is content")]
    #[test_case("a\n", "a\nb\n", Mode::Line, (0, 0, 1), 0; "line engine whole line insert is content")]
    #[test_case("let x = 1;\n", "let x = 22;\n", Mode::Line, (0, 0, 2), 3; "line engine word edit is content")]
    fn classifies_non_moved_lines(
        before: &str,
        after: &str,
        mode: Mode,
        (blank, format, content): (usize, usize, usize),
        content_bytes: usize,
    ) {
        let measured = measure(Path::new("a.rs"), before, after, mode);
        let shown = Shown::of(&measured.diff);
        assert_eq!(
            (
                shown.blank_lines,
                shown.format_lines,
                shown.content_lines,
                shown.content_bytes
            ),
            (blank, format, content, content_bytes),
            "{CLASSES}"
        );
        assert_eq!(
            blank + format + content,
            shown.changed_lines - shown.moved_lines,
            "{CLASSES}"
        );
        let row = Row::from_tsv(
            &row(
                "test",
                "corpus",
                "rust",
                "pair".to_owned(),
                before.len() + after.len(),
                &measured,
            )
            .to_tsv(),
        )
        .expect(TSV);
        assert_eq!(
            (
                row.blank_lines,
                row.format_lines,
                row.content_lines,
                row.content_bytes
            ),
            (blank, format, content, content_bytes),
            "{TSV}"
        );
    }

    #[test_case("fn f() {\n    g(1, 2, 3, 4)\n}\n", "fn f() {\n    g(\n        1, 2,\n        3, 4\n    )\n}\n", (4, 3); "reflow folds")]
    #[test_case("fn f() {\n    g(1)\n}\n", "fn f() {\n    g(\n        1\n    )\n}\n", (0, 5); "short reflow does not")]
    fn counts_folded_rows(before: &str, after: &str, (folded, shown): (usize, usize)) {
        let measured = measure(Path::new("a.rs"), before, after, Mode::Untimed);
        let row = Row::from_tsv(
            &row(
                "test",
                "corpus",
                "rust",
                "pair".to_owned(),
                before.len() + after.len(),
                &measured,
            )
            .to_tsv(),
        )
        .expect(TSV);
        assert_eq!(
            (row.folded_lines, row.shown_rows),
            (folded, shown),
            "{FOLDED}"
        );
    }

    #[test_case(Mode::Unbounded, true; "unbounded")]
    #[test_case(Mode::Untimed, false; "untimed")]
    fn only_an_unbounded_run_records_costs(mode: Mode, costed: bool) {
        let (before, after) = ("fn a() {}\n", "fn b() {}\n");
        let measured = measure(Path::new("a.rs"), before, after, mode);
        let measured = row("test", "corpus", "rust", "pair".to_owned(), 0, &measured);
        let read = Row::from_tsv(&measured.to_tsv()).expect(TSV);
        assert_eq!(
            read.cost
                .as_ref()
                .is_some_and(|cost| cost.work > 0 && cost.tree_nodes > 0),
            costed,
            "{COSTS}"
        );
        assert_eq!(read.cost, measured.cost, "{TSV}");
    }

    #[test_case("non-moved changed lines 6->6 (+0) worse 1/2 (50.00%)"; "joined_pairs")]
    #[test_case("content lines 6->4 (-2), worse-by-content 1/2"; "joined_content")]
    fn compares_only_matching_pairs(expected: &str) {
        let measured = measure(Path::new("a.rs"), "", "", Mode::Line);
        let pair = |source: &str, name: &str, changed_lines, moved_lines, content_lines| Row {
            changed_lines,
            moved_lines,
            content_lines,
            ..row("test", source, "rust", name.to_owned(), 0, &measured)
        };
        let old = Summary::of(&[
            pair("one", "a", 8, 6, 2),
            pair("two", "a", 4, 0, 4),
            pair("one", "old-only", 100, 0, 100),
        ]);
        let new = Summary::of(&[
            pair("one", "new-only", 100, 0, 100),
            pair("two", "a", 2, 0, 1),
            pair("one", "a", 4, 0, 3),
        ]);
        let text = new.compare(&old);
        assert!(text.contains(expected), "{COMPARISON}: {text}");
    }
}
