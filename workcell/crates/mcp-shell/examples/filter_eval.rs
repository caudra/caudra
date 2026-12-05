//! Runs real commands through the shell tool with and without output filtering and reports what
//! each reduction saved. Rules must be judged on real tool output, so this runs the sample projects
//! of the `workcell-eval` image (`crates/output-filter/evals/`) rather than replaying fixtures.
//!
//! Build it on the host, whose distribution the image matches, and run it inside the image as
//! `crates/output-filter/README.md` shows. It exits nonzero when a case that must keep its output
//! was shortened.

use std::process::ExitCode;

use tokio_util::sync::CancellationToken;
use workcell_mcp_shell::{ShellExecution, ShellInput, ShellPermissionPolicy, ShellToolGroup};

const TIMEOUT_SECS: u64 = 300;
const FILTERED_MARKER: &str = "[filtered:";
const RULE_WIDTH: usize = 118;

/// Each case is a root, the measured command, and an optional setup that runs unfiltered and
/// unmeasured first, so a measured command stays a single scope: a chain such as
/// `clean && build` is several scopes and is deliberately never filtered.
///
/// `cargo clippy` is absent from the image and shares the `cargo check` output format, so rule tests
/// cover it instead of a case here. The docker cases rely on a context configured by the image
/// rather than an inline `DOCKER_HOST=` assignment, because an assignment makes a command opaque and
/// an opaque command is never filtered.
const CASES: &[(&str, &str, Option<&str>)] = &[
    ("/work/rustdemo", "cargo build", Some("cargo clean")),
    ("/work/rustdemo", "cargo build", None),
    ("/work/rustdemo", "cargo test", Some("cargo clean")),
    ("/work/rustdemo", "cargo nextest run", Some("cargo clean")),
    ("/work/godemo", "go build ./...", None),
    ("/work/godemo", "go vet ./...", None),
    ("/work/pydemo", "pytest", None),
    ("/work/pydemo", "pytest -q", None),
    (
        "/work/nodedemo",
        "npm install --no-fund express",
        Some("rm -rf node_modules package-lock.json"),
    ),
    ("/work/nodedemo", "eslint src/app.js", None),
    ("/work/nodedemo", "tsc --noEmit -p tsconfig.json", None),
    ("/work/gitdemo", "git status", None),
    ("/work/gitdemo", "git log --oneline", None),
    (
        "/work",
        "git clone /work/gitdemo /tmp/clone1",
        Some("rm -rf /tmp/clone1"),
    ),
    (
        "/work/dockerdemo",
        "docker build --no-cache -t wc-eval-demo:t1 .",
        None,
    ),
    (
        "/work/dockerdemo",
        "docker build -t wc-eval-demo:t1 .",
        None,
    ),
    (
        "/work/gomulti",
        "go test ./...",
        Some("go clean -testcache"),
    ),
    ("/work/mvndemo", "mvn package", Some("mvn clean")),
    ("/work/jestdemo", "jest", None),
    ("/work/vitestdemo", "vitest run", None),
    (
        "/work",
        "tar -cvf /tmp/eval.tar tardemo",
        Some("rm -f /tmp/eval.tar"),
    ),
    (
        "/work",
        "pip3 install --no-cache-dir --target /tmp/pt requests",
        Some("rm -rf /tmp/pt"),
    ),
    ("/work", "apt-get update", None),
    (
        "/work",
        "apt-get install -y --reinstall --no-install-recommends xz-utils",
        None,
    ),
    (
        "/work",
        "docker pull busybox:1.36",
        Some("docker rmi busybox:1.36"),
    ),
    (
        "/work/composedemo",
        "docker compose up --abort-on-container-exit",
        Some("docker compose down -v"),
    ),
    (
        "/work/composedemo",
        "docker compose down",
        Some("docker compose up -d"),
    ),
    (
        "/work",
        "wget https://registry.npmjs.org/express -O /tmp/wget-eval.json",
        Some("rm -f /tmp/wget-eval.json"),
    ),
    // Progress reduction is command-independent, so these cases run commands no rule names.
    // `python3 script.py` is the shape that matters: the programs that emit bars are
    // overwhelmingly ones a corpus cannot anticipate.
    ("/work/progressdemo", "python3 tqdm_stderr.py 600", None),
    ("/work/progressdemo", "python3 tqdm_stdout.py 400", None),
    ("/work/progressdemo", "python3 tqdm_nested.py", None),
    ("/work/progressdemo", "python3 bare_cr.py", None),
    ("/work/progressdemo", "python3 bare_cr_erase.py", None),
    ("/work/progressdemo", "python3 cr_only_records.py", None),
    ("/work/progressdemo", "python3 newline_frames.py", None),
    // `schollz/progressbar` redraws into a pipe, blanks each frame with spaces, and emits no
    // newline at all.
    ("/work/progressdemo", "./go_progressbar/generator", None),
    // Negative cases: a reduction that shrinks these is destroying output.
    ("/work/progressdemo", "python3 numeric_table.py", None),
    ("/work/progressdemo", "python3 repeated_diagnostic.py", None),
    // Libraries that consult isatty. `rich` and `ora` print a final line and never redraw;
    // indicatif, mpb, and cli-progress print nothing. Running them keeps that a measurement.
    ("/work/progressdemo", "python3 rich_progress.py", None),
    ("/work/progressdemo", "node node_ora.mjs", None),
    ("/work/progressdemo", "node node_cli_progress.js", None),
    (
        "/work/progressdemo",
        "./rust_indicatif/target/release/indicatif-generator",
        None,
    ),
    ("/work/progressdemo", "./go_mpb/generator", None),
    (
        "/work",
        "curl -o /dev/null https://registry.npmjs.org/express",
        None,
    ),
];

/// Cases whose output must not shrink. Filtering them would mean the gates that separate a
/// progress readout from data have stopped working.
const MUST_NOT_SHRINK: &[&str] = &[
    "python3 numeric_table.py",
    "python3 repeated_diagnostic.py",
    "python3 rich_progress.py",
    "node node_ora.mjs",
];

async fn run(root: &str, command: &str, filter: bool) -> ShellExecution {
    ShellToolGroup::with_policy(root, ShellPermissionPolicy::yolo())
        .await
        .unwrap_or_else(|error| panic!("open {root}: {error}"))
        .with_output_filter(filter)
        .execute(
            ShellInput {
                command: command.to_owned(),
                timeout_sec: Some(TIMEOUT_SECS),
                workdir: None,
            },
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap_or_else(|error| panic!("run {command}: {error}"))
        .unwrap_or_else(|| panic!("{command} was cancelled"))
}

fn percent_saved(after: usize, before: usize) -> f64 {
    if before == 0 {
        0.0
    } else {
        (1.0 - after as f64 / before as f64) * 100.0
    }
}

/// `wrote` is what the process emitted, from the structured counters rather than from the
/// unfiltered run, because terminal rendering applies to both runs. `wrote -> raw` is rendering;
/// `raw -> filt` is the rule corpus and the line collapse.
#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    println!(
        "{:<54}{:>8}{:>7}{:>7}{:>8}{:>8}  exit  stages",
        "command", "wrote", "raw", "filt", "redraw", "saved"
    );
    println!("{}", "-".repeat(RULE_WIDTH));
    let (mut total_wrote, mut total_raw, mut total_filtered) = (0, 0, 0);
    let mut enlarged = 0;
    let mut shrank = Vec::new();
    for &(root, command, setup) in CASES {
        if let Some(setup) = setup {
            run(root, setup, false).await;
        }
        let raw = run(root, command, false).await.model_text.len();
        if let Some(setup) = setup {
            run(root, setup, false).await;
        }
        let filtered = run(root, command, true).await;
        let output = &filtered.output;
        let text = &filtered.model_text;
        let wrote = (output.stdout_utf8_bytes + output.stderr_utf8_bytes) as usize;
        let redraws = output.stdout_redraws_collapsed + output.stderr_redraws_collapsed;
        total_wrote += wrote;
        total_raw += raw;
        total_filtered += text.len();
        enlarged += usize::from(text.len() > raw);
        if MUST_NOT_SHRINK.contains(&command) && (text.len() < raw || redraws > 0) {
            shrank.push(command);
        }
        let stages = text
            .rsplit_once(FILTERED_MARKER)
            .map_or("-", |(_, stages)| {
                stages.trim_end().trim_end_matches(']').trim()
            });
        let exit = output
            .exit_code
            .map_or_else(|| "-".to_owned(), |code| code.to_string());
        println!(
            "{command:<54}{wrote:>8}{raw:>7}{:>7}{:>7.1}%{:>7.1}%  {exit:>4}  {stages}",
            text.len(),
            percent_saved(raw, wrote),
            percent_saved(text.len(), raw),
        );
    }
    println!("{}", "-".repeat(RULE_WIDTH));
    println!(
        "{:<54}{total_wrote:>8}{total_raw:>7}{total_filtered:>7}{:>7.1}%{:>7.1}%",
        "TOTAL",
        percent_saved(total_raw, total_wrote),
        percent_saved(total_filtered, total_raw),
    );
    println!("\ncommands where filtering enlarged output: {enlarged}");
    if shrank.is_empty() {
        println!("commands that must not shrink but did: none");
        ExitCode::SUCCESS
    } else {
        println!(
            "commands that must not shrink but did: {}",
            shrank.join(", ")
        );
        ExitCode::FAILURE
    }
}
