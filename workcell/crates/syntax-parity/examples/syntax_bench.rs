//! Parse latency in the guest against native tree-sitter over this repository's files, the cost of
//! starting the runtime, and the memory each instance adds. Run it in release:
//! `cargo run --release --manifest-path workcell/crates/syntax-parity/Cargo.toml --example syntax_bench`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Barrier;
use std::thread;
use std::time::{Duration, Instant};

use tree_sitter::Parser;
use workcell_syntax_parity::native;
use workcell_syntax_runtime::{Grammar, ParseOptions, RuntimeOptions, SyntaxRuntime};

const REPOSITORY_ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
const FILES_PER_GRAMMAR: usize = 40;
const ROUNDS: usize = 5;
const INSTANCES: usize = 4;
const PERCENTILES: [usize; 2] = [50, 95];
const PERCENT: usize = 100;
const KIB: f64 = 1024.0;
/// Resident memory in total, then anonymous, file-backed and shared (memfd) pages.
const RSS_FIELDS: [&str; 4] = ["VmRSS:", "RssAnon:", "RssFile:", "RssShmem:"];
const GRAMMARS: &[(Grammar, &[&str])] = &[
    (Grammar::Rust, &["rs"]),
    (Grammar::TypeScript, &["ts"]),
    (Grammar::Tsx, &["tsx"]),
    (Grammar::Json, &["json"]),
    (Grammar::Markdown, &["md"]),
    (Grammar::Toml, &["toml"]),
    (Grammar::Python, &["py"]),
    (Grammar::Yaml, &["yaml", "yml"]),
    (Grammar::Css, &["css"]),
    (Grammar::Bash, &["sh"]),
];

fn rss_kib() -> [f64; 4] {
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    RSS_FIELDS.map(|field| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(field))
            .and_then(|value| value.trim().trim_end_matches(" kB").parse().ok())
            .unwrap_or(f64::NAN)
    })
}

fn mib(kib: [f64; 4]) -> String {
    let [total, anonymous, file, shared] = kib.map(|value| value / KIB);
    format!("{total:.1} MiB (anon {anonymous:.1}, file {file:.1}, shmem {shared:.1})")
}

fn delta(after: [f64; 4], before: [f64; 4], per: f64) -> [f64; 4] {
    let mut difference = [0.0; 4];
    for ((slot, after), before) in difference.iter_mut().zip(after).zip(before) {
        *slot = (after - before) / per;
    }
    difference
}

fn files(extensions: &[&str]) -> Vec<Vec<u8>> {
    let output = Command::new("git")
        .args(["ls-files"])
        .current_dir(REPOSITORY_ROOT)
        .output()
        .expect("git ls-files runs");
    let paths: Vec<PathBuf> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(PathBuf::from)
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extensions.iter().any(|wanted| extension == *wanted))
        })
        .collect();
    let stride = paths.len().div_ceil(FILES_PER_GRAMMAR).max(1);
    paths
        .iter()
        .step_by(stride)
        .filter_map(|path| fs::read(Path::new(REPOSITORY_ROOT).join(path)).ok())
        .collect()
}

fn percentile(sorted: &[Duration], percent: usize) -> Duration {
    sorted[(sorted.len() * percent / PERCENT).min(sorted.len() - 1)]
}

fn summary(mut samples: Vec<Duration>) -> [Duration; 2] {
    samples.sort_unstable();
    PERCENTILES.map(|percent| percentile(&samples, percent))
}

fn main() {
    let before = rss_kib();
    let started = Instant::now();
    let runtime = SyntaxRuntime::new(RuntimeOptions::default()).expect("the runtime starts");
    let init = started.elapsed();
    let one_instance = rss_kib();
    println!("first init {init:?}");
    println!("RSS before        {}", mib(before));
    println!("RSS one instance  {}", mib(one_instance));
    println!("grammar      files  native p50/p95       guest p50/p95        ratio p50/p95");
    let mut native_all = Vec::new();
    let mut guest_all = Vec::new();
    let mut largest = Vec::new();
    for &(grammar, extensions) in GRAMMARS {
        let sources = files(extensions);
        if grammar == Grammar::Rust {
            largest = sources
                .iter()
                .max_by_key(|source| source.len())
                .cloned()
                .unwrap_or_default();
        }
        if sources.is_empty() {
            continue;
        }
        let language = native(grammar);
        let mut parser = Parser::new();
        parser.set_language(&language).expect("grammar loads");
        let mut native_times = Vec::new();
        let mut guest_times = Vec::new();
        for _ in 0..ROUNDS {
            for source in &sources {
                let started = Instant::now();
                parser.parse(source, None).expect("native parses");
                native_times.push(started.elapsed());
                let started = Instant::now();
                if runtime
                    .parse(grammar, source, &ParseOptions::default())
                    .is_ok()
                {
                    guest_times.push(started.elapsed());
                }
            }
        }
        native_all.extend_from_slice(&native_times);
        guest_all.extend_from_slice(&guest_times);
        report(grammar.name(), sources.len(), native_times, guest_times);
    }
    report("all", 0, native_all, guest_all);
    let warmed = rss_kib();
    println!("RSS after runs    {}", mib(warmed));
    let live = runtime.live_instances();
    let barrier = Barrier::new(INSTANCES);
    thread::scope(|scope| {
        for _ in 0..INSTANCES {
            scope.spawn(|| {
                barrier.wait();
                runtime
                    .parse(Grammar::Rust, &largest, &ParseOptions::default())
                    .expect("rust parses")
            });
        }
    });
    let added = runtime.live_instances().saturating_sub(live).max(1);
    println!(
        "RSS {} instances {}; per added instance after a {} KiB parse: {}",
        runtime.live_instances(),
        mib(rss_kib()),
        largest.len() / 1024,
        mib(delta(rss_kib(), warmed, added as f64))
    );
}

fn report(name: &str, files: usize, native: Vec<Duration>, guest: Vec<Duration>) {
    let [native_p50, native_p95] = summary(native);
    let [guest_p50, guest_p95] = summary(guest);
    println!(
        "{name:<12} {files:>5}  {native_p50:>9.2?} {native_p95:>9.2?}  {guest_p50:>9.2?} {guest_p95:>9.2?}  {:>6.2} {:>6.2}",
        guest_p50.as_secs_f64() / native_p50.as_secs_f64(),
        guest_p95.as_secs_f64() / native_p95.as_secs_f64()
    );
}
