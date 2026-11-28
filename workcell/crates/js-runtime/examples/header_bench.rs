//! Cost of [`parse_header`] over script files, each read whole as one input. Run it in release:
//! `cargo run --release -p workcell-js-runtime --example header_bench -- <mode> <variable> <file>...`.
//!
//! - `steady <rounds> <variable> <file>...`: per-call percentiles, after one unmeasured round.
//! - `outcomes <variable> <file>...`: every header or error, to compare two builds.

use std::{
    env, fs,
    time::{Duration, Instant},
};

use workcell_js_runtime::{ScalarKind, parse_header};

const PERCENTILES: [usize; 3] = [50, 95, 99];
const PERCENT: usize = 100;
const SCALARS: [ScalarKind; 5] = [
    ScalarKind::String,
    ScalarKind::Integer,
    ScalarKind::Float,
    ScalarKind::Bool,
    ScalarKind::Null,
];
const USAGE: &str =
    "usage: header_bench steady <rounds> <variable> <file>... | outcomes <variable> <file>...";

fn sources(paths: &[String]) -> Vec<String> {
    paths
        .iter()
        .map(|path| fs::read_to_string(path).expect("the script is readable UTF-8"))
        .collect()
}

fn percentiles(mut timings: Vec<Duration>) {
    timings.sort_unstable();
    let total: Duration = timings.iter().sum();
    let percentiles = PERCENTILES.map(|percentile| {
        let index = (timings.len() * percentile / PERCENT).min(timings.len().saturating_sub(1));
        format!("p{percentile} {:?}", timings[index])
    });
    println!(
        "parse_header: {} calls in {total:?}; {}; max {:?}",
        timings.len(),
        percentiles.join(", "),
        timings.last().copied().unwrap_or_default(),
    );
}

fn main() {
    let arguments: Vec<String> = env::args().skip(1).collect();
    match &arguments[..] {
        [mode, rounds, variable, paths @ ..] if mode == "steady" => {
            let rounds: usize = rounds.parse().expect(USAGE);
            let scripts = sources(paths);
            let mut timings = Vec::with_capacity(scripts.len() * rounds);
            for round in 0..=rounds {
                for script in &scripts {
                    let started = Instant::now();
                    drop(parse_header(script, variable, &SCALARS));
                    if round > 0 {
                        timings.push(started.elapsed());
                    }
                }
            }
            percentiles(timings);
        }
        [mode, variable, paths @ ..] if mode == "outcomes" => {
            for (path, script) in paths.iter().zip(sources(paths)) {
                println!("{path}\t{:?}", parse_header(&script, variable, &SCALARS));
            }
        }
        _ => panic!("{USAGE}"),
    }
}
