//! Runs the holder and zygote commands for this crate's integration tests,
//! as `caudra` does.

#[cfg(unix)]
use std::env;
#[cfg(unix)]
use std::process::ExitCode;

#[cfg(unix)]
use caudra_terminal_holder::{HOLD_COMMAND, ZYGOTE_COMMAND, hold_main, zygote_main};

#[cfg(unix)]
fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    match args.next() {
        Some(command) if command == HOLD_COMMAND => hold_main(args),
        Some(command) if command == ZYGOTE_COMMAND => zygote_main(),
        _ => ExitCode::FAILURE,
    }
}

#[cfg(not(unix))]
fn main() {}
