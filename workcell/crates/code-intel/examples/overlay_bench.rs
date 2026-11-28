//! Editor overlay cost over this repository's tracked files: opening documents, editing them one
//! keystroke at a time, and resident memory with many open. Run it in release:
//! `cargo run --release -p workcell-code-intel --example overlay_bench -- [repository root]`.
//!
//! Files open round-robin across languages, so the `n`th open of each language is timed at the
//! same point of the run. The process's first open, which also starts the parser, is reported
//! apart. Each line of output is `metric value`, so a driver can take the best of several runs.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use workcell_code_intel::{Index, OverlayOwner, language_of};
use workcell_source_code_graph::IngestLimits;

const REPOSITORY_ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
const OWNER: &str = "bench";
const FILES_PER_LANGUAGE: usize = 100;
/// Open documents at which resident memory is read.
const RSS_DOCUMENTS: usize = 500;
/// Positions within each language, counted from one, whose opens are reported.
const RANKS: [usize; 4] = [1, 2, 10, 100];
const PERCENTILES: [usize; 2] = [50, 95];
const PERCENT: usize = 100;
const KEYSTROKE: &str = "x";
const LINE_FEED: char = '\n';
const RSS_FIELD: &str = "VmRSS:";
const PEAK_RSS_FIELD: &str = "VmHWM:";

struct Opened {
    path: String,
    text: String,
}

fn sources(root: &Path) -> BTreeMap<&'static str, Vec<Opened>> {
    let output = Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(root)
        .output()
        .expect("git ls-files runs");
    let limit = IngestLimits::default().extract.max_source_bytes;
    let mut by_language: BTreeMap<&'static str, Vec<Opened>> = BTreeMap::new();
    for path in output
        .stdout
        .split(|&byte| byte == 0)
        .filter_map(|path| std::str::from_utf8(path).ok())
    {
        let Some(language) = language_of(path) else {
            continue;
        };
        let files = by_language.entry(language.name()).or_default();
        if files.len() >= FILES_PER_LANGUAGE {
            continue;
        }
        let Ok(text) = fs::read_to_string(root.join(path)) else {
            continue;
        };
        if text.len() <= limit {
            files.push(Opened {
                path: path.to_owned(),
                text,
            });
        }
    }
    by_language
}

/// Files in round-robin order across languages, each with its position within its language.
fn round_robin(by_language: BTreeMap<&'static str, Vec<Opened>>) -> Vec<(usize, Opened)> {
    let mut queues: Vec<_> = by_language
        .into_values()
        .map(|files| files.into_iter().enumerate())
        .collect();
    let mut order = Vec::new();
    loop {
        let before = order.len();
        for queue in &mut queues {
            if let Some((position, opened)) = queue.next() {
                order.push((position + 1, opened));
            }
        }
        if order.len() == before {
            return order;
        }
    }
}

/// The text with one keystroke typed at the end of the line holding its middle byte.
fn typed(text: &str) -> String {
    let middle = (0..=text.len() / 2)
        .rev()
        .find(|&byte| text.is_char_boundary(byte))
        .unwrap_or_default();
    let at = text[middle..]
        .find(LINE_FEED)
        .map_or(text.len(), |offset| middle + offset);
    let mut edited = String::with_capacity(text.len() + KEYSTROKE.len());
    edited.push_str(&text[..at]);
    edited.push_str(KEYSTROKE);
    edited.push_str(&text[at..]);
    edited
}

fn status_kib(field: &str) -> u64 {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                line.strip_prefix(field)?
                    .trim()
                    .trim_end_matches("kB")
                    .trim()
                    .parse()
                    .ok()
            })
        })
        .unwrap_or_default()
}

fn report(metric: &str, timings: &mut [Duration]) {
    if timings.is_empty() {
        return;
    }
    timings.sort_unstable();
    for percentile in PERCENTILES {
        let index = (timings.len() * percentile)
            .div_ceil(PERCENT)
            .saturating_sub(1)
            .min(timings.len() - 1);
        println!("{metric}_p{percentile}_us {}", timings[index].as_micros());
    }
    println!("{metric}_count {}", timings.len());
}

fn main() {
    let root = env::args_os()
        .nth(1)
        .map_or_else(|| PathBuf::from(REPOSITORY_ROOT), PathBuf::from);
    let order = round_robin(sources(&root));
    let owner = OverlayOwner(OWNER.to_owned());
    let mut index = Index::new(IngestLimits::default());
    let mut opens: Vec<Duration> = Vec::new();
    let mut ranked: BTreeMap<usize, Vec<Duration>> = BTreeMap::new();
    let mut failed = 0;
    let mut open = Vec::new();
    for (position, opened) in order {
        let started = Instant::now();
        let result = index.open(&owner, &opened.path, &opened.text, 1);
        let elapsed = started.elapsed();
        if result.is_err() {
            failed += 1;
            continue;
        }
        if open.is_empty() {
            println!("first_open_us {}", elapsed.as_micros());
        } else {
            opens.push(elapsed);
            if RANKS.contains(&position) {
                ranked.entry(position).or_default().push(elapsed);
            }
        }
        open.push(opened);
        if open.len() == RSS_DOCUMENTS {
            println!("rss_kib_at_{RSS_DOCUMENTS} {}", status_kib(RSS_FIELD));
            println!(
                "peak_rss_kib_at_{RSS_DOCUMENTS} {}",
                status_kib(PEAK_RSS_FIELD)
            );
        }
    }
    println!("open_documents {}", open.len());
    println!("open_failed {failed}");
    report("open", &mut opens);
    for (position, timings) in &mut ranked {
        report(&format!("open_rank{position}"), timings);
    }

    let mut edits = Vec::with_capacity(open.len() * 3);
    let mut edit_failed = 0;
    for opened in &open {
        let typed = typed(&opened.text);
        for (revision, text) in [(2, &typed), (3, &opened.text), (4, &typed)] {
            let started = Instant::now();
            let result = index.change(&owner, &opened.path, text, revision);
            edits.push(started.elapsed());
            edit_failed += usize::from(result.is_err());
        }
    }
    println!("edit_failed {edit_failed}");
    report("edit", &mut edits);
    println!("rss_kib_end {}", status_kib(RSS_FIELD));
    println!("peak_rss_kib {}", status_kib(PEAK_RSS_FIELD));
}
