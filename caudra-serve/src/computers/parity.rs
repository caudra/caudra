//! A command run in a computer answers the model and the card byte for byte as the shell tool
//! answers for the same output on this machine: the real shell tool group runs a fake `cargo`
//! that prints canned output, and the fake backend replays the same output in a computer.

use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use caudra_agent::AgentMode;
use caudra_agent::shell_environment::LocalShell;
use caudra_agent::tools::ToolContext;
use caudra_agent::tools::native::computer::ComputerTool;
use caudra_agent::tools::registry::{Tool, ToolExecResult};
use caudra_agent::tools::shell_result::shell_result;
use caudra_agent::tools::test_support::stub_ctx;
use caudra_agent::types::ToolOutput;
use caudra_computer::backend::Command;
use caudra_computer::fake::CannedExec;
use futures_lite::future::block_on;
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use tokio_util::sync::CancellationToken;
use workcell_shell::{OUTPUT_LIMIT_BYTES, ShellInput, ShellToolGroup};

use crate::test_server::TestServer;

const NAME: &str = "box";
const IMAGE: &str = "docker.io/library/debian:stable";
const CARGO_BUILD: &str = "cargo build";
const PIPED_BUILD: &str = "cargo build | cat";
const STDOUT_FILE: &str = "stdout";
const STDERR_FILE: &str = "stderr";
const SYSTEM_PATH: &str = "/usr/bin:/bin";
const PATH_VARIABLE: &str = "PATH";
const EXECUTABLE: u32 = 0o755;
const BUILD_FAILED: i32 = 101;
const CRATES: usize = 40;
const PROGRESS_STEPS: usize = 20_000;
/// Fields that say how a run went rather than what it printed: the pipe reads a process makes,
/// its directory, and its time.
const RUN_FIELDS: &[&str] = &["final_sequence", "relative_workdir", "duration_ms"];
const TOOK: &str = "; took ";
/// Small enough to split characters, escapes and redraws across chunks, and odd so the splits
/// fall in different places on every line.
const SMALL_CHUNK: usize = 5;
const WIDE_STEPS: usize = 2_000;
/// A line of the output that runs past the limit, newline included.
const LIMIT_LINE_BYTES: usize = 64;
/// How far past the limit that output runs: more than a pipe holds, so the command is still
/// writing when it is stopped.
const PAST_THE_LIMIT_BYTES: usize = 1024 * 1024;
/// The fields that say how a stopped command ended.
const ENDING_FIELDS: &[&str] = &["exit_code", "timed_out", "output_limit_exceeded"];

/// Output a command prints, and how it exits.
struct Canned {
    stdout: String,
    stderr: String,
    exit_code: i32,
}

fn clean_build() -> Canned {
    let mut stderr: String = (0..CRATES)
        .map(|index| format!("   Compiling dependency-{index} v1.0.{index}\n"))
        .collect();
    stderr.push_str("    Finished `dev` profile [unoptimized + debuginfo] target(s) in 4.20s\n");
    Canned {
        stdout: String::new(),
        stderr,
        exit_code: 0,
    }
}

fn failed_build() -> Canned {
    Canned {
        stdout: String::new(),
        stderr: "   Compiling app v0.1.0\nerror[E0308]: mismatched types\n --> src/main.rs:2:18\nerror: could not compile `app`\n".to_owned(),
        exit_code: BUILD_FAILED,
    }
}

/// More than the 1 MiB a stream keeps, with a progress bar redrawn before every line.
fn redrawn_build() -> Canned {
    let mut stdout = String::new();
    for step in 0..PROGRESS_STEPS {
        for percent in [25, 50, 75] {
            let _ = write!(stdout, "[{percent:>3}%] step {step}\r");
        }
        let _ = writeln!(
            stdout,
            "built item {step} of {PROGRESS_STEPS} with some padding"
        );
    }
    Canned {
        stdout,
        stderr: clean_build().stderr,
        exit_code: 0,
    }
}

/// Redraws of characters up to four bytes long, with a colour escape on every line.
fn wide_redrawn_build() -> Canned {
    let mut stdout = String::new();
    for step in 0..WIDE_STEPS {
        for frame in ["é", "€", "😀"] {
            let _ = write!(stdout, "{frame} étape {step}\r");
        }
        let _ = writeln!(stdout, "\x1b[32m✓\x1b[0m construit {step} — café");
    }
    Canned {
        stdout,
        stderr: "avertissement : variable « x » inutilisée\n".repeat(WIDE_STEPS),
        exit_code: 0,
    }
}

/// Lines that run past the output limit the shell tool stops a command at.
fn past_the_limit() -> Canned {
    let line = format!("{}\n", "x".repeat(LIMIT_LINE_BYTES - 1));
    let lines = (OUTPUT_LIMIT_BYTES as usize + PAST_THE_LIMIT_BYTES) / LIMIT_LINE_BYTES;
    Canned {
        stdout: line.repeat(lines),
        stderr: String::new(),
        exit_code: 0,
    }
}

/// A `cargo` on `PATH` that prints `canned` and exits with its code.
fn fake_cargo(dir: &Path, canned: &Canned) -> PathBuf {
    let bin = dir.join("bin");
    fs::create_dir(&bin).unwrap();
    fs::write(dir.join(STDOUT_FILE), &canned.stdout).unwrap();
    fs::write(dir.join(STDERR_FILE), &canned.stderr).unwrap();
    let script = bin.join("cargo");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\ncat '{}'\ncat '{}' >&2\nexit {}\n",
            dir.join(STDOUT_FILE).display(),
            dir.join(STDERR_FILE).display(),
            canned.exit_code
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(EXECUTABLE)).unwrap();
    bin
}

fn ctx(filter: bool) -> ToolContext {
    let mut ctx = stub_ctx(&AgentMode::Build);
    ctx.config.shell_output_filter = filter;
    ctx
}

/// What the shell tool answers for `command` on this machine.
fn on_this_machine(
    server: &TestServer,
    command: &str,
    canned: &Canned,
    filter: bool,
) -> ToolExecResult {
    let dir = TempDir::new().unwrap();
    let bin = fake_cargo(dir.path(), canned);
    let ctx = ctx(filter);
    let path = format!("{}:{SYSTEM_PATH}", bin.display());
    let execution = server.block_on(async {
        let group = ShellToolGroup::new(dir.path())
            .await
            .unwrap()
            .with_output_filter(filter)
            .with_environment(vec![(PATH_VARIABLE.to_owned(), path.into())].into());
        let prepared = group
            .prepare(ShellInput {
                command: command.to_owned(),
                timeout_sec: None,
                workdir: None,
            })
            .await
            .unwrap();
        group
            .execute_prepared(prepared, CancellationToken::new(), None)
            .await
            .unwrap()
            .unwrap()
    });
    shell_result(
        execution,
        &LocalShell::capture(&ctx.config.shell_env, None).redactor,
    )
}

/// What `computer.exec` answers for `command` in a computer whose backend replays `canned`.
fn in_a_computer(
    server: &TestServer,
    command: &str,
    canned: &Canned,
    filter: bool,
    chunk: Option<usize>,
) -> ToolExecResult {
    server.server.computers().fake_backend().unwrap().on_exec(
        Command::Shell(command.to_owned()),
        CannedExec {
            stdout: canned.stdout.as_bytes().to_vec(),
            stderr: canned.stderr.as_bytes().to_vec(),
            code: canned.exit_code,
            hangs: false,
            chunk,
        },
    );
    let ctx = ctx(filter);
    let run = |input: Value| block_on(ComputerTool.parse(&input).unwrap().execute(&ctx));
    let created = run(json!({"action": "create", "name": NAME, "image": IMAGE}));
    assert!(!created.is_error, "{:?}", created.output);
    run(json!({"action": "exec", "name": NAME, "command": command}))
}

fn without_time(text: &str) -> String {
    text.lines()
        .map(|line| match line.find(TOOK) {
            Some(took) => format!("{}]", &line[..took]),
            None => line.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The card, without how the run went.
fn card(result: &ToolExecResult) -> Value {
    let Ok(ToolOutput::Shell(output)) = &result.output else {
        panic!("a shell card, not {:?}", result.output);
    };
    let mut card = json!(output);
    for field in RUN_FIELDS {
        card.as_object_mut().unwrap().remove(*field);
    }
    card["model_text"] = without_time(card["model_text"].as_str().unwrap()).into();
    card
}

#[test_case(CARGO_BUILD, clean_build(), true, None ; "cargo_build")]
#[test_case(PIPED_BUILD, clean_build(), true, None ; "a_pipeline_with_no_rule")]
#[test_case(CARGO_BUILD, clean_build(), false, None ; "the_filter_off")]
#[test_case(CARGO_BUILD, redrawn_build(), true, None ; "past_a_stream_window_with_redraws")]
#[test_case(CARGO_BUILD, failed_build(), true, None ; "a_non_zero_exit")]
#[test_case(CARGO_BUILD, wide_redrawn_build(), true, Some(SMALL_CHUNK) ; "small_interleaved_chunks")]
#[test_case(CARGO_BUILD, wide_redrawn_build(), false, Some(SMALL_CHUNK) ; "small_interleaved_chunks_unfiltered")]
fn a_command_in_a_computer_answers_as_the_shell_tool_does(
    command: &str,
    canned: Canned,
    filter: bool,
    chunk: Option<usize>,
) {
    let server = TestServer::start();

    let shell = on_this_machine(&server, command, &canned, filter);
    let computer = in_a_computer(&server, command, &canned, filter, chunk);

    assert_eq!(
        computer.model_output.as_deref().map(without_time),
        shell.model_output.as_deref().map(without_time)
    );
    assert_eq!(card(&computer), card(&shell));
    assert_eq!(computer.is_error, shell.is_error);
    assert_eq!(computer.failure, shell.failure);
}

/// How much a stopped command printed before it was stopped depends on pipe timing, so only how
/// it ended is compared.
#[test]
fn a_command_past_the_output_limit_ends_as_the_shell_tool_ends_it() {
    let server = TestServer::start();
    let canned = past_the_limit();

    let shell = on_this_machine(&server, CARGO_BUILD, &canned, true);
    let computer = in_a_computer(&server, CARGO_BUILD, &canned, true, None);

    let (shell_card, computer_card) = (card(&shell), card(&computer));
    assert_eq!(shell_card["output_limit_exceeded"], true);
    for field in ENDING_FIELDS {
        assert_eq!(computer_card[*field], shell_card[*field], "{field}");
    }
    assert_eq!(computer.is_error, shell.is_error);
    assert_eq!(computer.failure, shell.failure);
}
