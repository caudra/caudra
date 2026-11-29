//! Extraction cost over this repository's tracked files: the whole `ingest` crawl, then each file
//! extracted alone, and the process's peak RSS. Run it in release:
//! `cargo run --release -p workcell-source-code-graph --example extract_bench -- [crawl|files]`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use workcell_source_code_graph::{
    ExtractLimits, IngestLimits, Language, SourceInput, extract, ingest,
};

const REPOSITORY_ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
const ROUNDS: usize = 3;
const PERCENTILES: [usize; 3] = [50, 95, 99];
const PERCENT: usize = 100;
const CRAWL: &str = "crawl";
const FILES: &str = "files";
const PEAK_RSS_FIELD: &str = "VmHWM:";

fn sources() -> Vec<SourceInput> {
    let output = Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(REPOSITORY_ROOT)
        .output()
        .expect("git ls-files runs");
    let limit = ExtractLimits::default().max_source_bytes;
    output
        .stdout
        .split(|&byte| byte == 0)
        .filter_map(|path| std::str::from_utf8(path).ok())
        .filter(|path| Language::from_path(Path::new(path)).is_some())
        .filter_map(|path| {
            let source = fs::read_to_string(PathBuf::from(REPOSITORY_ROOT).join(path)).ok()?;
            (source.len() <= limit).then(|| SourceInput {
                path: path.to_owned(),
                source,
            })
        })
        .collect()
}

fn crawl(inputs: &[SourceInput]) {
    let mut best = Duration::MAX;
    for _ in 0..ROUNDS {
        let started = Instant::now();
        let ingested = ingest(inputs.to_vec(), IngestLimits::default());
        let elapsed = started.elapsed();
        best = best.min(elapsed);
        println!(
            "crawl: {elapsed:?} for {} files, {} definitions, {} references, {} skipped",
            ingested.facts.files.len(),
            ingested.facts.definitions.len(),
            ingested.facts.references.len(),
            ingested.facts.skipped.len(),
        );
    }
    println!("crawl best of {ROUNDS}: {best:?}");
}

fn files(inputs: &[SourceInput]) {
    let limits = ExtractLimits::default();
    let mut timings = Vec::with_capacity(inputs.len());
    let started = Instant::now();
    let mut failed = 0;
    for input in inputs {
        let Some(language) = Language::from_path(Path::new(&input.path)) else {
            continue;
        };
        let call = Instant::now();
        failed += usize::from(extract(&input.source, language, limits).is_err());
        timings.push(call.elapsed());
    }
    let total = started.elapsed();
    timings.sort_unstable();
    let percentiles = PERCENTILES.map(|percentile| {
        let index = (timings.len() * percentile / PERCENT).min(timings.len().saturating_sub(1));
        format!("p{percentile} {:?}", timings[index])
    });
    println!(
        "files: {} in {total:?} on one thread, {failed} failed; {}; max {:?}",
        timings.len(),
        percentiles.join(", "),
        timings.last().copied().unwrap_or_default(),
    );
}

fn peak_rss() -> String {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix(PEAK_RSS_FIELD))
                .map(|value| value.trim().to_owned())
        })
        .unwrap_or_else(|| "unknown".to_owned())
}

fn main() {
    let mode = env::args().nth(1);
    let inputs = sources();
    let bytes: usize = inputs.iter().map(|input| input.source.len()).sum();
    println!("{} files, {bytes} bytes", inputs.len());
    match mode.as_deref() {
        Some(CRAWL) => crawl(&inputs),
        Some(FILES) => files(&inputs),
        _ => {
            crawl(&inputs);
            files(&inputs);
        }
    }
    println!("peak RSS: {}", peak_rss());
}
