//! Cost of [`parse_bash`] and of preparing a shell call through [`ShellToolGroup::prepare`], which
//! parses and applies the permission policy, over a corpus of NUL-separated commands. Run it in
//! release: `cargo run --release -p workcell-mcp-shell --example bash_bench -- <mode> <corpus>`.
//!
//! - `steady <corpus> <rounds>`: per-call percentiles of both, after one unmeasured round.
//! - `cold-parse <corpus>` and `cold-prepare <corpus>`: the first call in this process.
//! - `cold-loaded <corpus>`: loading the syntax runtime, which `warm` does off the caller's
//!   thread, then the first parse.
//! - `outcomes <corpus>`: every program and decision as JSON lines, to compare two builds.

use std::{
    env, fs,
    path::Path,
    time::{Duration, Instant},
};

use tokio::runtime::{Builder, Runtime};
use workcell_mcp_shell::{ShellInput, ShellPermissionPolicy, ShellToolGroup, bash::parse_bash};
use workcell_syntax_runtime::SyntaxRuntime;

const PERCENTILES: [usize; 3] = [50, 95, 99];
const PERCENT: usize = 100;
const POLICY: &str = r#"
version = 1
default = "deny"
allow = ["cargo *", "git *", "make *", "rg *", "grep *", "ls *", "cat *", "head *", "tail *",
  "wc *", "sed *", "find *", "echo *", "python3 *", "jq *", "awk *", "sort *", "uniq *"]
deny = ["rm *", "sudo *", "curl *"]
"#;
const USAGE: &str =
    "usage: bash_bench steady|cold-parse|cold-loaded|cold-prepare|outcomes <corpus> [rounds]";

fn corpus(path: &str) -> Vec<String> {
    fs::read(path)
        .expect("the corpus is readable")
        .split(|&byte| byte == 0)
        .map(|command| String::from_utf8_lossy(command).into_owned())
        .collect()
}

fn group(runtime: &Runtime, root: &Path) -> ShellToolGroup {
    let policy = ShellPermissionPolicy::from_toml(POLICY, false).expect("the policy is valid");
    runtime
        .block_on(ShellToolGroup::with_policy(root, policy))
        .expect("the shell tool group opens")
}

/// The decision, or the preparation error, of one command.
fn prepare(runtime: &Runtime, group: &ShellToolGroup, command: &str) -> String {
    let input = ShellInput {
        command: command.to_owned(),
        timeout_sec: None,
        workdir: None,
    };
    match runtime.block_on(group.prepare(input)) {
        Ok(prepared) => prepared
            .policy_decision()
            .denial_reason()
            .unwrap_or("allow")
            .to_owned(),
        Err(error) => error.to_string(),
    }
}

fn percentiles(label: &str, mut timings: Vec<Duration>) {
    timings.sort_unstable();
    let total: Duration = timings.iter().sum();
    let percentiles = PERCENTILES.map(|percentile| {
        let index = (timings.len() * percentile / PERCENT).min(timings.len().saturating_sub(1));
        format!("p{percentile} {:?}", timings[index])
    });
    println!(
        "{label}: {} calls in {total:?}; {}; max {:?}",
        timings.len(),
        percentiles.join(", "),
        timings.last().copied().unwrap_or_default(),
    );
}

fn main() {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let [mode, path, rest @ ..] = &arguments[..] else {
        panic!("{USAGE}");
    };
    let commands = corpus(path);
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the runtime starts");
    let root = tempfile::tempdir().expect("a temporary root");
    match mode.as_str() {
        "cold-parse" => {
            let started = Instant::now();
            let parsed = parse_bash(&commands[0]).is_ok();
            println!("first parse_bash: {:?} (ok {parsed})", started.elapsed());
        }
        "cold-loaded" => {
            let started = Instant::now();
            SyntaxRuntime::shared().expect("the syntax runtime loads");
            let loaded = started.elapsed();
            let started = Instant::now();
            let parsed = parse_bash(&commands[0]).is_ok();
            println!(
                "runtime load: {loaded:?}; then first parse_bash: {:?} (ok {parsed})",
                started.elapsed()
            );
        }
        "cold-prepare" => {
            let group = group(&runtime, root.path());
            let started = Instant::now();
            let decision = prepare(&runtime, &group, &commands[0]);
            println!("first prepare: {:?} ({decision})", started.elapsed());
        }
        "steady" => {
            let rounds: usize = rest
                .first()
                .and_then(|rounds| rounds.parse().ok())
                .expect(USAGE);
            let group = group(&runtime, root.path());
            let mut parses = Vec::with_capacity(commands.len() * rounds);
            let mut prepares = Vec::with_capacity(commands.len() * rounds);
            for round in 0..=rounds {
                for command in &commands {
                    let started = Instant::now();
                    drop(parse_bash(command));
                    let parsed = started.elapsed();
                    let started = Instant::now();
                    drop(prepare(&runtime, &group, command));
                    let prepared = started.elapsed();
                    if round > 0 {
                        parses.push(parsed);
                        prepares.push(prepared);
                    }
                }
            }
            percentiles("parse_bash", parses);
            percentiles("prepare", prepares);
        }
        "outcomes" => {
            let group = group(&runtime, root.path());
            for command in &commands {
                let program = parse_bash(command)
                    .map_err(|error| error.to_string())
                    .map(|program| serde_json::to_string(&program).expect("programs serialize"));
                let decision = prepare(&runtime, &group, command);
                println!("{program:?}\t{decision}");
            }
        }
        _ => panic!("{USAGE}"),
    }
}
