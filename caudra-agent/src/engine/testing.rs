//! What tests need to run an engine as a child of their own test binary. Debug builds only.

use std::env;
use std::process::{Command, ExitCode, exit};

use super::EngineProcess;
use super::process;

/// The command that runs the test `test`, named by its path below the crate root, in this test
/// binary with `marker` set to `value`, which has the test run as an engine.
pub fn entry_command(test: &str, marker: &str, value: &str) -> Command {
    let mut command = process::command(env::current_exe().expect("the test binary's path"));
    command
        .args(["--exact", test, "--nocapture"])
        .env(marker, value);
    command
}

/// The engine `E`'s process when this test binary runs as one, as `marker` tells, and otherwise
/// nothing. It ends the process right after its answer, so libtest's own report never follows the
/// frame.
pub fn run_entry<E: EngineProcess>(marker: &str) {
    if env::var_os(marker).is_some() {
        exit(i32::from(process::main::<E>() != ExitCode::SUCCESS));
    }
}
