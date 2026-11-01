//! Measures `caudra_diff::diff` over the golden fixtures and over corpora mined
//! by `scripts/diff-corpus.py`, writes one TSV row per pair, and prints a
//! summary per language.
//!
//! ```text
//! cargo run --release -p caudra-diff --example diff_eval -- \
//!     --corpus DIR... [--goldens DIR] --out FILE.tsv [--label NAME] [--compare OLD.tsv]
//! ```

#[path = "../tests/support/golden.rs"]
mod golden;

use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use caudra_diff::{Diff, DiffLine, DiffSpan, Engine, SpanKind, diff};
use serde::Deserialize;

use golden::{Side, load_cases};

const MANIFEST: &str = "manifest.jsonl";
const GOLDEN_SOURCE: &str = "golden";
const DEFAULT_LABEL: &str = "run";
const TOTAL: &str = "(all)";
const COLUMNS: [&str; 14] = [
    "label",
    "source",
    "lang",
    "pair",
    "bytes",
    "micros",
    "engine",
    "fallback",
    "changed_lines",
    "changed_bytes",
    "emphasized_bytes",
    "moved_bytes",
    "moves",
    "mismatched",
];
const PERCENTILES: [f64; 3] = [0.50, 0.95, 0.99];
const NEAR_MATCH_RATIO: f64 = 0.01;
const MICROS_PER_MILLI: f64 = 1000.0;
const PERCENT: f64 = 100.0;
const USAGE: &str = "usage: diff_eval --corpus DIR... [--goldens DIR] --out FILE.tsv [--label NAME] [--compare OLD.tsv]";

#[derive(Default)]
struct Args {
    corpora: Vec<PathBuf>,
    goldens: Option<PathBuf>,
    out: Option<PathBuf>,
    label: Option<String>,
    compare: Option<PathBuf>,
}

impl Args {
    fn parse(raw: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut args = Self::default();
        let mut flag = None;
        for word in raw {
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
    changed_bytes: usize,
    emphasized_bytes: usize,
    moved_bytes: usize,
    moves: usize,
    mismatched: Option<usize>,
}

impl Row {
    fn to_tsv(&self) -> String {
        let mismatched = self
            .mismatched
            .map(|count| count.to_string())
            .unwrap_or_default();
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
            self.changed_bytes.to_string(),
            self.emphasized_bytes.to_string(),
            self.moved_bytes.to_string(),
            self.moves.to_string(),
            mismatched,
        ]
        .join("\t")
    }

    fn from_tsv(line: &str) -> Result<Self, String> {
        let fields: Vec<&str> = line.split('\t').collect();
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
            changed_bytes,
            emphasized_bytes,
            moved_bytes,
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
            changed_bytes: number(changed_bytes)?,
            emphasized_bytes: number(emphasized_bytes)?,
            moved_bytes: number(moved_bytes)?,
            moves: number(moves)?,
            mismatched: (!mismatched.is_empty())
                .then(|| number(mismatched))
                .transpose()?,
        })
    }

    fn is_golden(&self) -> bool {
        self.source == GOLDEN_SOURCE
    }
}

/// What one diff shows, counted from its spans.
#[derive(Default)]
struct Shown {
    changed_lines: usize,
    changed_bytes: usize,
    emphasized_bytes: usize,
    moved_bytes: usize,
}

impl Shown {
    fn of(diff: &Diff) -> Self {
        let mut shown = Self::default();
        for line in diff.hunks.iter().flat_map(|hunk| &hunk.lines) {
            let sides: &[&Vec<DiffSpan>] = match line {
                DiffLine::Unchanged(_) => continue,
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
            }
        }
        shown
    }
}

struct Measured {
    diff: Diff,
    micros: u64,
}

fn measure(path: &Path, before: &str, after: &str) -> Measured {
    let start = Instant::now();
    let diff = diff(Some(path), before, after);
    let micros = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
    Measured { diff, micros }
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
        changed_bytes: shown.changed_bytes,
        emphasized_bytes: shown.emphasized_bytes,
        moved_bytes: shown.moved_bytes,
        moves: measured.diff.moves.len(),
        mismatched: None,
    }
}

fn golden_rows(dir: &Path, label: &str) -> Result<Vec<Row>, String> {
    let cases = load_cases(dir).map_err(|error| error.to_string())?;
    Ok(cases
        .iter()
        .map(|case| {
            let measured = measure(&case.path, case.side(Side::Before), case.side(Side::After));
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

fn corpus_rows(dir: &Path, label: &str) -> Result<Vec<Row>, String> {
    let read = |path: &Path| {
        fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
    };
    let source = dir.file_name().map_or_else(
        || dir.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    let manifest = dir.join(MANIFEST);
    let mut rows = Vec::new();
    for line in read(&manifest)?.lines() {
        let entry: ManifestRow = serde_json::from_str(line)
            .map_err(|error| format!("{}: {error}", manifest.display()))?;
        let before = read(&dir.join(&entry.before))?;
        let after = read(&dir.join(&entry.after))?;
        let measured = measure(Path::new(&entry.path), &before, &after);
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
        Self {
            pairs: rows.len(),
            latency_ms: PERCENTILES.map(|fraction| percentile(&micros, fraction)),
            fallback_rate: reasons.values().sum::<usize>() as f64 / rows.len() as f64,
            reasons,
            emphasis_ratio: ratios.iter().sum::<f64>() / ratios.len().max(1) as f64,
            moves: rows.iter().map(|row| row.moves).sum(),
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
                "corpus\n{:<12} {:>6} {:>9} {:>9} {:>9} {:>9} {:>10} {:>6}  fallback reasons",
                "lang", "pairs", "p50 ms", "p95 ms", "p99 ms", "fallback%", "emphasis%", "moves"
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
                    "{lang:<12} {:>6} {p50:>9.3} {p95:>9.3} {p99:>9.3} {:>9.1} {:>10.1} {:>6}  {}",
                    corpus.pairs,
                    PERCENT * corpus.fallback_rate,
                    PERCENT * corpus.emphasis_ratio,
                    corpus.moves,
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

fn read_rows(path: &Path) -> Result<Vec<Row>, String> {
    let text = fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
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
        rows.extend(golden_rows(dir, label)?);
    }
    for dir in &args.corpora {
        rows.extend(corpus_rows(dir, label)?);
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
