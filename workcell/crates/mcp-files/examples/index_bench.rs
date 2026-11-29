//! `file_index` cost over this repository's tracked source files, each indexed alone through
//! [`FileToolGroup::index`], and the process's peak RSS. Run it in release:
//! `cargo run --release -p workcell-mcp-files --example index_bench`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;
use workcell_mcp_files::{FileToolGroup, IndexInput, IndexOutput};
use workcell_source_languages::Language;

const REPOSITORY_ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
const PERCENTILES: [usize; 3] = [50, 95, 99];
const PERCENT: usize = 100;
const PEAK_RSS_FIELD: &str = "VmHWM:";
const PARSE_ERROR: &str = "parse error";

fn tracked_sources() -> Vec<String> {
    let output = Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(REPOSITORY_ROOT)
        .output()
        .expect("git ls-files runs");
    output
        .stdout
        .split(|&byte| byte == 0)
        .filter_map(|path| std::str::from_utf8(path).ok())
        .filter(|path| Language::from_path(Path::new(path)).is_some())
        .map(str::to_owned)
        .collect()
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

#[tokio::main]
async fn main() {
    let paths = tracked_sources();
    let group = FileToolGroup::new(REPOSITORY_ROOT, false, None)
        .await
        .expect("the file tool group opens the repository");
    let token = CancellationToken::new();
    let mut timings = Vec::with_capacity(paths.len());
    let mut outcomes: BTreeMap<String, usize> = BTreeMap::new();
    let started = Instant::now();
    for path in paths {
        let call = Instant::now();
        let outcome = match group.index(IndexInput { path }, &token).await {
            Ok(IndexOutput::File { parse_error, .. }) if parse_error => PARSE_ERROR.to_owned(),
            Ok(_) => "indexed".to_owned(),
            Err(error) => error.to_string(),
        };
        timings.push(call.elapsed());
        *outcomes.entry(outcome).or_default() += 1;
    }
    let total = started.elapsed();
    timings.sort_unstable();
    let percentiles = PERCENTILES.map(|percentile| {
        let index = (timings.len() * percentile / PERCENT).min(timings.len().saturating_sub(1));
        format!("p{percentile} {:?}", timings[index])
    });
    println!(
        "files: {} in {total:?}; {}; max {:?}",
        timings.len(),
        percentiles.join(", "),
        timings.last().copied().unwrap_or(Duration::ZERO),
    );
    for (outcome, count) in outcomes {
        println!("  {count:>6} {outcome}");
    }
    println!("peak RSS: {}", peak_rss());
}
