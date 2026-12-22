// Guards in this crate own real state: the ephemeral root erases the volatile
// data directory on drop. A `process::exit` anywhere below `main` skips it.
#![deny(clippy::exit)]

#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

#[cfg(unix)]
mod broken_pipe;
mod cli;
mod cmd;
mod docs;
#[cfg(unix)]
mod exit;
mod print;
mod progress;
mod release_notes;
mod sdk_mode;
mod setup;
mod startup;
mod update;

use std::env;
use std::io::{self, IsTerminal};
#[cfg(unix)]
use std::panic;
use std::process::ExitCode;
#[cfg(windows)]
use std::process::exit;
use std::time::Duration;

use caudra_agent::code::graph::engine as graph_engine;
use caudra_agent::code::office::engine as office_engine;
use caudra_agent::code::pdf::engine as pdf_engine;
use caudra_agent::code::sheet::engine as sheet_engine;
use caudra_agent::code::typst::engine as typst_engine;
#[cfg(debug_assertions)]
use caudra_agent::engine::session::testing as session_test_engine;
use caudra_config::settings::CommandLine;
use caudra_files::scm::engine as git_engine;
#[cfg(unix)]
use caudra_terminal_holder::{HOLD_COMMAND, ZYGOTE_COMMAND, hold_main, zygote_main};
use clap::error::ErrorKind;
#[cfg(not(all(test, caudra_dev_dylib)))]
use mimalloc::MiMalloc;

use cli::Cli;
use cmd::{Finish, HeldToExit};
use startup::Startup;

/// How long a final telemetry export may take before caudra stops waiting.
const TELEMETRY_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// How long the rows held for a deferred write may take to reach the
/// database before caudra stops waiting.
const DEFERRED_FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

/// How long the queued log records may take to reach the file before caudra
/// stops waiting.
const LOG_FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

/// A bare word is a mistyped subcommand far more often than a message, so point
/// at the flag that does send one.
const PROMPT_HINT: &str = "tip: to open a session with a message, use `caudra --prompt \"<text>\"`";

/// Not in tests that link dev-dylib: an executable's allocator never reaches code in a Rust dylib,
/// so memory would be freed by an allocator other than the one that allocated it.
#[cfg(not(all(test, caudra_dev_dylib)))]
#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

fn main() -> ExitCode {
    #[cfg(caudra_computers)]
    if let Some(code) = caudra_computer::runtime::dispatch_runtime() {
        return code;
    }
    #[cfg(target_os = "linux")]
    if let Some(code) = caudra_serve::managed_computer_node(cmd::computer_tools) {
        return code;
    }
    if let Some(code) = cmd::migration_probe() {
        return code;
    }
    #[cfg(debug_assertions)]
    if let Some(code) = session_test_engine::run_if_asked() {
        return code;
    }
    if let Some(code) = sheet_engine::run_if_asked()
        .or_else(typst_engine::run_if_asked)
        .or_else(pdf_engine::run_if_asked)
        .or_else(office_engine::run_if_asked)
        .or_else(git_engine::run_if_asked)
        .or_else(graph_engine::run_if_asked)
    {
        return code;
    }
    #[cfg(unix)]
    if let Some(code) = terminal_holder_command() {
        return code;
    }
    #[cfg(unix)]
    let code = exit::skip_handlers(run_until_stdout_closes());
    #[cfg(not(unix))]
    let code = match run() {
        Finish::Exit(code) => code,
        #[cfg(windows)]
        Finish::Restart(restart) => exit(cmd::restart(restart)),
        #[cfg(not(windows))]
        Finish::Restart(restart) => cmd::restart(restart),
    };
    code
}

/// Every guard in `run` has dropped by the time a panic unwinds out of it, so
/// a closed stdout ends the process like any other exit.
#[cfg(unix)]
fn run_until_stdout_closes() -> ExitCode {
    panic::catch_unwind(|| match run() {
        Finish::Exit(code) => code,
        Finish::Restart(restart) => cmd::restart(restart),
    })
    .unwrap_or_else(|payload| {
        broken_pipe::exit_code(&*payload).unwrap_or_else(|| panic::resume_unwind(payload))
    })
}

/// Runs a terminal holder or zygote before anything else starts a thread:
/// both fork, and every holder is a fork of the zygote.
#[cfg(unix)]
fn terminal_holder_command() -> Option<ExitCode> {
    let mut args = env::args_os().skip(1);
    let command = args.next()?;
    if command == HOLD_COMMAND {
        Some(hold_main(args))
    } else if command == ZYGOTE_COMMAND {
        Some(zygote_main())
    } else {
        None
    }
}

/// Every exit runs through this return so command guards drop normally; a
/// `process::exit` deeper in the tree would skip them.
fn run() -> Finish {
    #[cfg(windows)]
    update::cleanup_previous();
    color_eyre::install().ok();
    #[cfg(unix)]
    broken_pipe::install_quiet_hook();
    let startup = Startup::load();
    let session_holder = cmd::session_holder_args(env::args_os());
    let runs_session_holder = session_holder.is_some();
    let args = session_holder.unwrap_or_else(|| env::args_os().collect());
    let cli = match Cli::parse_validated(args) {
        Ok(cli) => cli,
        Err(err) => return report_parse_error(&err).into(),
    };
    CommandLine {
        no_rtk: cli.no_rtk,
        no_snapshots: cli.no_snapshots,
    }
    .record();
    progress::install();
    caudra_serve::follow_provider_account_renames();
    let mut held = HeldToExit::default();
    let result = if runs_session_holder {
        cmd::dispatch_session_holder(cli, startup)
    } else {
        cmd::dispatch(cli, startup, &mut held)
    };
    caudra_storage::deferred::flush_all(DEFERRED_FLUSH_TIMEOUT);
    // Detached export tasks die with the process, so drain them once every
    // command has released its resources.
    caudra_otel::shutdown(TELEMETRY_SHUTDOWN_TIMEOUT);
    caudra_storage::log::flush_blocking(LOG_FLUSH_TIMEOUT);
    let finish = result.unwrap_or_else(|e| {
        print_error(&e);
        Finish::Exit(ExitCode::FAILURE)
    });
    // Last, so what a command left running keeps its state until the
    // process has nothing else to do.
    drop(held);
    finish
}

fn report_parse_error(err: &clap::Error) -> ExitCode {
    err.print().ok();
    if err.kind() == ErrorKind::InvalidSubcommand {
        eprintln!("{PROMPT_HINT}");
    }
    ExitCode::from(err.exit_code() as u8)
}

/// Plain when stderr is a pipe, such as the TUI's login child, whose parent
/// reads the report back.
fn print_error(e: &color_eyre::Report) {
    const RED: &str = "\x1b[31m";
    const BOLD_RED: &str = "\x1b[1;31m";
    const DIM: &str = "\x1b[2m";
    const RESET: &str = "\x1b[0m";

    let [red, bold_red, dim, reset] = if io::stderr().is_terminal() {
        [RED, BOLD_RED, DIM, RESET]
    } else {
        [""; 4]
    };
    let chain: Vec<String> = e.chain().map(ToString::to_string).collect();
    let causes = visible_causes(&chain);

    eprintln!();
    eprintln!("{bold_red}✖ {e}{reset}");
    let last = causes.len().saturating_sub(1);
    for (i, cause) in causes.iter().enumerate() {
        let branch = if i == last { "└─" } else { "├─" };
        eprintln!("{dim}{branch}{reset} {red}{cause}{reset}");
    }
    eprintln!();
}

/// Drops causes whose parent already ends with their message, which is what a
/// `#[error("context: {0}")]` variant over a `#[source]` field produces.
fn visible_causes(chain: &[String]) -> Vec<&str> {
    chain
        .windows(2)
        .filter(|pair| !pair[0].ends_with(&pair[1]))
        .map(|pair| pair[1].as_str())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::visible_causes;
    use test_case::test_case;

    const ROOT: &str = "session database is at schema 8";
    const STATE: &str = "state database: session database is at schema 8";
    const PURPOSE: &str = "model purpose storage: state database: session database is at schema 8";
    const CONTEXT: &str = "load model purpose bindings";

    #[test_case(&[CONTEXT, PURPOSE, STATE], &[PURPOSE]; "embedded causes collapse to one line")]
    #[test_case(&[CONTEXT, PURPOSE, STATE, ROOT], &[PURPOSE]; "a whole embedded chain collapses")]
    #[test_case(&[CONTEXT, ROOT], &[ROOT]; "a cause that adds text is kept")]
    #[test_case(&[CONTEXT, CONTEXT], &[]; "a transparent wrapper is dropped")]
    #[test_case(&[CONTEXT], &[]; "a lone error has no causes")]
    fn visible_causes_drops_repeated_text(chain: &[&str], expected: &[&str]) {
        let chain: Vec<String> = chain.iter().map(ToString::to_string).collect();
        assert_eq!(visible_causes(&chain), expected);
    }
}
