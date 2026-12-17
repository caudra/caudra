//! Wall-clock harness for graph builds over a real tree, measured through tool calls.
//!
//! The cold runs exist to be compared against the upstream `ripwire <dir>` binary this group was
//! ported from, whose default run builds and ranks the same graph. Each cold run builds a fresh
//! group, so nothing is carried between runs and every file is extracted from source. That is
//! deliberate: ripwire's cache survives a process and ours does not, so crediting our in-process
//! cache there would compare two things that are not the same capability.
//!
//! The warm runs measure what a session pays after its first call, on the last cold run's group:
//! `--warm N` makes N more calls over the same tree, alternating `source_code_context` and
//! `source_code_refs`, and `--scope DIR` then maps one subdirectory, a new crawl that is built
//! from the extraction cache rather than reused.
//!
//! ```text
//! cargo run --release --example graph_build_bench -- <root> [runs] [--warm N] [--scope DIR]
//! ```

use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;
use workcell_source_code_tools::{
    Direction, ModelText, SourceCodeContextInput, SourceCodeGraphToolGroup, SourceCodeRefsInput,
};

const BENCH_TASK: &str = "where is the call graph ranked";
const BENCH_SYMBOL: &str = "new";

fn summarize(label: &str, elapsed: &mut [Duration]) {
    if elapsed.is_empty() {
        return;
    }
    elapsed.sort_unstable();
    println!(
        "{label:<15} min {:.1} / median {:.1} / max {:.1} ms",
        elapsed[0].as_secs_f64() * 1e3,
        elapsed[elapsed.len() / 2].as_secs_f64() * 1e3,
        elapsed[elapsed.len() - 1].as_secs_f64() * 1e3
    );
}

fn context_input(path: Option<String>) -> SourceCodeContextInput {
    SourceCodeContextInput {
        task: BENCH_TASK.to_owned(),
        path,
        ..SourceCodeContextInput::default()
    }
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let mut root = None;
    let mut runs = 1;
    let mut warm = 0;
    let mut scope = None;
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--warm" => {
                warm = arguments
                    .next()
                    .and_then(|v| v.parse().ok())
                    .expect("--warm N")
            }
            "--scope" => scope = Some(arguments.next().expect("--scope DIR")),
            _ if root.is_none() => root = Some(argument),
            _ => runs = argument.parse().expect("run count"),
        }
    }
    let Some(root) = root else {
        eprintln!("usage: graph_build_bench <root> [runs] [--warm N] [--scope DIR]");
        std::process::exit(2);
    };

    let token = CancellationToken::new();
    let mut cold = Vec::with_capacity(runs);
    let mut rendered = 0;
    let mut summary = String::new();
    let mut group = None;
    for _ in 0..runs {
        let started = Instant::now();
        let fresh = SourceCodeGraphToolGroup::new(&root, None)
            .await
            .expect("build source-code graph group");
        let output = fresh
            .source_code_context(context_input(None), None, &token)
            .await
            .expect("source_code_context");
        cold.push(started.elapsed());
        rendered = output.model_text().len();
        summary = format!("{:?}", output.graph);
        group = Some(fresh);
    }
    let group = group.expect("at least one run");

    let mut reused = Vec::with_capacity(warm);
    for call in 0..warm {
        let started = Instant::now();
        if call % 2 == 0 {
            group
                .source_code_refs(
                    SourceCodeRefsInput {
                        symbol: BENCH_SYMBOL.to_owned(),
                        direction: Direction::Callers,
                        depth: None,
                        path: None,
                        limit: None,
                    },
                    None,
                    &token,
                )
                .await
                .expect("source_code_refs")
                .ok();
        } else {
            let output = group
                .source_code_context(context_input(None), None, &token)
                .await
                .expect("source_code_context");
            assert_eq!(output.model_text().len(), rendered, "a warm answer changed");
        }
        reused.push(started.elapsed());
    }

    let mut scoped = Vec::new();
    if let Some(scope) = &scope {
        let started = Instant::now();
        group
            .source_code_context(context_input(Some(scope.clone())), None, &token)
            .await
            .expect("scoped source_code_context");
        scoped.push(started.elapsed());
    }

    println!("root            {root}");
    println!("runs            {runs}");
    summarize("cold", &mut cold);
    summarize("warm (reused)", &mut reused);
    summarize("scoped rebuild", &mut scoped);
    if let Some((stats, entries, bytes)) = group.cache_usage() {
        println!(
            "facts cache     {entries} entries, {:.1} MiB, {} hits, {} misses, {} evictions",
            bytes as f64 / f64::from(1 << 20),
            stats.hits,
            stats.misses,
            stats.evictions
        );
    }
    println!("graph           {summary}");
    println!("rendered bytes  {rendered}");
}
