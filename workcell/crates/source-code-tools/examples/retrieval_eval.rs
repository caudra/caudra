//! Offline localization eval for `source_code_context`: task text in, ranked symbols out, scored
//! against the files and definitions a real change touched.
//!
//! Each instance names a parent revision. The runner checks it out in the instance's root (its
//! `root` field, else `--root`) and asks one long-lived group, so consecutive revisions of one tree
//! reuse the extraction cache. Gold definitions come from the instance when it lists them, else from
//! the innermost production definitions at the parent whose lines overlap a changed hunk. Every root
//! is put back on the revision it started at.
//!
//! ```text
//! cargo run --release --example retrieval_eval -p workcell-source-code-tools -- \
//!     --root <worktree> --instances <file.jsonl> --out <results.jsonl> [--limit 50]
//! ```
//!
//! `scripts/source-code-eval/` builds the datasets and drives this runner.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use workcell_source_code_graph::extract::RawDefinition;
use workcell_source_code_graph::{ExtractLimits, Language, extract};
use workcell_source_code_tools::{ModelText, SourceCodeContextInput, SourceCodeGraphToolGroup};

const USAGE: &str = "usage: retrieval_eval --root <worktree> --instances <file.jsonl> --out <results.jsonl> [--limit N]";
const DEFAULT_LIMIT: usize = 50;
const FILE_KS: [usize; 4] = [1, 3, 5, 10];
const FUNCTION_KS: [usize; 2] = [5, 10];
const ALL_FILES_K: usize = 10;
const FILE_MRR: &str = "file_mrr";
const GOLD_FROM_DATASET: &str = "dataset";
const GOLD_FROM_HUNKS: &str = "hunks";

#[derive(Deserialize)]
struct Instance {
    id: String,
    repo: String,
    parent: String,
    task: String,
    gold_files: Vec<String>,
    #[serde(default)]
    hunks: BTreeMap<String, Vec<[usize; 2]>>,
    gold_functions: Option<Vec<GoldFunction>>,
    root: Option<PathBuf>,
    split: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
struct GoldFunction {
    path: String,
    name: String,
}

#[derive(Serialize)]
struct Row {
    path: String,
    name: String,
    line_start: usize,
    line_end: usize,
}

#[derive(Default, Serialize)]
struct Outcome {
    id: String,
    repo: String,
    split: Option<String>,
    gold_files: Vec<String>,
    gold_functions: Vec<GoldFunction>,
    gold_functions_source: &'static str,
    rows: Vec<Row>,
    shown: usize,
    bytes: usize,
    ms: f64,
    files_indexed: usize,
    symbols: usize,
    shape: String,
    confidence: String,
    metrics: BTreeMap<String, f64>,
    error: Option<String>,
}

struct Arguments {
    root: PathBuf,
    instances: PathBuf,
    out: PathBuf,
    limit: usize,
}

fn parse_arguments() -> Result<Arguments, String> {
    let mut root = None;
    let mut instances = None;
    let mut out = None;
    let mut limit = DEFAULT_LIMIT;
    let mut arguments = std::env::args().skip(1);
    while let Some(flag) = arguments.next() {
        let value = arguments
            .next()
            .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))?;
        match flag.as_str() {
            "--root" => root = Some(PathBuf::from(value)),
            "--instances" => instances = Some(PathBuf::from(value)),
            "--out" => out = Some(PathBuf::from(value)),
            "--limit" => limit = value.parse().map_err(|_| format!("bad --limit {value}"))?,
            _ => return Err(format!("unknown flag {flag}\n{USAGE}")),
        }
    }
    match (root, instances, out) {
        (Some(root), Some(instances), Some(out)) => Ok(Arguments {
            root,
            instances,
            out,
            limit,
        }),
        _ => Err(USAGE.to_owned()),
    }
}

fn git(root: &Path, arguments: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(arguments)
        .output()
        .map_err(|error| format!("git {}: {error}", arguments.join(" ")))?;
    if !output.status.success() {
        return Err(format!(
            "git {} in {}: {}",
            arguments.join(" "),
            root.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The branch a root is on, or its commit when detached, so the run can put it back.
fn current_revision(root: &Path) -> Result<String, String> {
    git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .or_else(|_| git(root, &["rev-parse", "HEAD"]))
}

fn checkout(root: &Path, revision: &str) -> Result<(), String> {
    git(root, &["checkout", "--quiet", revision]).map(drop)
}

fn overlaps(definition: &RawDefinition, [start, end]: [usize; 2]) -> bool {
    definition.lines.start <= end && start <= definition.lines.end
}

/// The production definitions overlapping a hunk that hold no other overlapping one.
fn innermost(definitions: &[RawDefinition], hunk: [usize; 2]) -> Vec<&RawDefinition> {
    let overlapping: Vec<&RawDefinition> = definitions
        .iter()
        .filter(|definition| !definition.test_scope && overlaps(definition, hunk))
        .collect();
    overlapping
        .iter()
        .filter(|outer| {
            !overlapping
                .iter()
                .any(|inner| outer.span != inner.span && outer.span.contains(inner.span))
        })
        .copied()
        .collect()
}

fn gold_from_hunks(root: &Path, hunks: &BTreeMap<String, Vec<[usize; 2]>>) -> Vec<GoldFunction> {
    let mut gold = BTreeSet::new();
    for (path, ranges) in hunks {
        let Some(language) = Language::from_path(Path::new(path)) else {
            continue;
        };
        let Ok(source) = fs::read_to_string(root.join(path)) else {
            continue;
        };
        let Ok(facts) = extract(&source, language, ExtractLimits::default()) else {
            continue;
        };
        for range in ranges {
            for definition in innermost(&facts.definitions, *range) {
                gold.insert(GoldFunction {
                    path: path.clone(),
                    name: definition.name.clone(),
                });
            }
        }
    }
    gold.into_iter().collect()
}

fn metrics(
    rows: &[Row],
    gold_files: &[String],
    gold_functions: &[GoldFunction],
) -> BTreeMap<String, f64> {
    let mut files: Vec<&str> = Vec::new();
    for row in rows {
        if !files.contains(&row.path.as_str()) {
            files.push(&row.path);
        }
    }
    let is_gold_file = |path: &&str| gold_files.iter().any(|gold| gold == path);
    let first_file = files.iter().position(is_gold_file);
    let hit = |found: bool| if found { 1.0 } else { 0.0 };

    let mut scores = BTreeMap::new();
    for k in FILE_KS {
        scores.insert(
            format!("file@{k}"),
            hit(first_file.is_some_and(|rank| rank < k)),
        );
    }
    let top_files = &files[..files.len().min(ALL_FILES_K)];
    scores.insert(
        format!("file_all@{ALL_FILES_K}"),
        hit(gold_files
            .iter()
            .all(|gold| top_files.contains(&gold.as_str()))),
    );
    scores.insert(
        FILE_MRR.to_owned(),
        first_file.map_or(0.0, |rank| 1.0 / (rank + 1) as f64),
    );
    if !gold_functions.is_empty() {
        let first_function = rows.iter().position(|row| {
            gold_functions
                .iter()
                .any(|gold| gold.path == row.path && gold.name == row.name)
        });
        for k in FUNCTION_KS {
            scores.insert(
                format!("fn@{k}"),
                hit(first_function.is_some_and(|rank| rank < k)),
            );
        }
    }
    scores
}

struct Runner {
    default_root: PathBuf,
    limit: usize,
    token: CancellationToken,
    group: Option<(PathBuf, SourceCodeGraphToolGroup)>,
    started_at: Vec<(PathBuf, String)>,
}

impl Runner {
    async fn group_for(&mut self, root: &Path) -> Result<&SourceCodeGraphToolGroup, String> {
        if self.group.as_ref().is_none_or(|(kept, _)| kept != root) {
            let group = SourceCodeGraphToolGroup::new(root, None)
                .await
                .map_err(|error| format!("group for {}: {error}", root.display()))?;
            self.group = Some((root.to_owned(), group));
        }
        Ok(&self.group.as_ref().expect("group was just set").1)
    }

    async fn run(&mut self, instance: Instance) -> Outcome {
        let mut outcome = Outcome {
            id: instance.id.clone(),
            repo: instance.repo.clone(),
            split: instance.split.clone(),
            gold_files: instance.gold_files.clone(),
            ..Outcome::default()
        };
        if let Err(error) = self.score(instance, &mut outcome).await {
            outcome.error = Some(error);
        }
        outcome
    }

    async fn score(&mut self, instance: Instance, outcome: &mut Outcome) -> Result<(), String> {
        let root = instance.root.unwrap_or_else(|| self.default_root.clone());
        if !self.started_at.iter().any(|(kept, _)| *kept == root) {
            self.started_at
                .push((root.clone(), current_revision(&root)?));
        }
        checkout(&root, &instance.parent)?;

        (outcome.gold_functions, outcome.gold_functions_source) = match instance.gold_functions {
            Some(gold) => (gold, GOLD_FROM_DATASET),
            None => (gold_from_hunks(&root, &instance.hunks), GOLD_FROM_HUNKS),
        };

        let limit = self.limit;
        let token = self.token.clone();
        let input = SourceCodeContextInput {
            task: instance.task,
            path: None,
            limit: Some(limit),
        };
        let started = Instant::now();
        let output = self
            .group_for(&root)
            .await?
            .source_code_context(input, None, &token)
            .await
            .map_err(|error| format!("source_code_context: {error}"))?;
        outcome.ms = started.elapsed().as_secs_f64() * 1e3;

        outcome.bytes = output.model_text().len();
        outcome.shown = output.shown;
        outcome.files_indexed = output.graph.files_indexed;
        outcome.symbols = output.graph.symbols;
        outcome.rows = output
            .results
            .iter()
            .take(limit)
            .map(|symbol| Row {
                path: symbol.path.clone(),
                name: symbol.name.clone(),
                line_start: symbol.line_start,
                line_end: symbol.line_end,
            })
            .collect();
        outcome.metrics = metrics(&outcome.rows, &outcome.gold_files, &outcome.gold_functions);
        outcome.shape = output.shape;
        outcome.confidence = output.confidence;
        Ok(())
    }

    fn restore(&self) -> Vec<String> {
        self.started_at
            .iter()
            .filter_map(|(root, revision)| checkout(root, revision).err())
            .collect()
    }
}

fn summary(outcomes: &[Outcome]) -> String {
    let mut sums: BTreeMap<&str, (f64, usize)> = BTreeMap::new();
    for outcome in outcomes.iter().filter(|outcome| outcome.error.is_none()) {
        for (metric, value) in &outcome.metrics {
            let entry = sums.entry(metric).or_default();
            entry.0 += value;
            entry.1 += 1;
        }
    }
    let errors = outcomes
        .iter()
        .filter(|outcome| outcome.error.is_some())
        .count();
    let means: Vec<String> = sums
        .iter()
        .map(|(metric, (sum, count))| format!("{metric}={:.3}", sum / *count as f64))
        .collect();
    format!("n={} errors={errors} {}", outcomes.len(), means.join(" "))
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let arguments = parse_arguments()?;
    let instances: Vec<Instance> = BufReader::new(File::open(&arguments.instances)?)
        .lines()
        .filter(|line| line.as_ref().map_or(true, |line| !line.trim().is_empty()))
        .map(|line| Ok(serde_json::from_str(&line?)?))
        .collect::<Result<_, Box<dyn Error>>>()?;

    let mut out = BufWriter::new(File::create(&arguments.out)?);
    let mut runner = Runner {
        default_root: arguments.root,
        limit: arguments.limit,
        token: CancellationToken::new(),
        group: None,
        started_at: Vec::new(),
    };
    let total = instances.len();
    let mut outcomes = Vec::with_capacity(total);
    for (index, instance) in instances.into_iter().enumerate() {
        let outcome = runner.run(instance).await;
        serde_json::to_writer(&mut out, &outcome)?;
        out.write_all(b"\n")?;
        out.flush()?;
        eprintln!(
            "[{}/{total}] {} {}",
            index + 1,
            outcome.id,
            outcome.error.as_deref().unwrap_or("ok")
        );
        outcomes.push(outcome);
    }

    let restore_errors = runner.restore();
    println!("{}", summary(&outcomes));
    if restore_errors.is_empty() {
        Ok(())
    } else {
        Err(restore_errors.join("\n").into())
    }
}
