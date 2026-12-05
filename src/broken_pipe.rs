//! `caudra auth status | head` closes stdout before caudra is done printing.
//! Rust ignores SIGPIPE, so the next `println!` panics. This turns that panic
//! on the main thread into the quiet exit a shell expects from a command whose
//! reader went away.

use std::any::Any;
use std::io;
use std::panic::{self, PanicHookInfo};
use std::process::ExitCode;
use std::thread;

/// What `println!` panics with when stdout cannot be written.
const STDOUT_PRINT_FAILURE: &str = "failed printing to stdout: ";
const MAIN_THREAD: &str = "main";
/// A shell reports a command killed by signal N as 128 + N.
const SIGNAL_STATUS_BASE: i32 = 128;

/// Keeps the panic message of a closed stdout off stderr. Install it after
/// every other panic hook that applies to the whole run.
pub(crate) fn install_quiet_hook() {
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info: &PanicHookInfo<'_>| {
        if !(on_main_thread() && is_closed_stdout(info.payload())) {
            previous(info);
        }
    }));
}

/// The status for a panic that unwound out of `run`, when it was a closed
/// stdout.
pub(crate) fn exit_code(payload: &(dyn Any + Send)) -> Option<ExitCode> {
    is_closed_stdout(payload).then(|| {
        let status = SIGNAL_STATUS_BASE + libc::SIGPIPE;
        ExitCode::from(u8::try_from(status).unwrap_or(u8::MAX))
    })
}

fn on_main_thread() -> bool {
    thread::current().name() == Some(MAIN_THREAD)
}

fn is_closed_stdout(payload: &(dyn Any + Send)) -> bool {
    let message = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied());
    message
        .and_then(|message| message.strip_prefix(STDOUT_PRINT_FAILURE))
        .is_some_and(|cause| cause == io::Error::from_raw_os_error(libc::EPIPE).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_case::test_case;

    const EXPECTED_STATUS: u8 = 141;

    fn closed_stdout() -> String {
        format!(
            "{STDOUT_PRINT_FAILURE}{}",
            io::Error::from_raw_os_error(libc::EPIPE)
        )
    }

    #[test]
    fn a_closed_stdout_exits_like_sigpipe() {
        let payload: Box<dyn Any + Send> = Box::new(closed_stdout());
        assert_eq!(exit_code(&*payload), Some(ExitCode::from(EXPECTED_STATUS)));
    }

    #[test_case("failed printing to stdout: Permission denied (os error 13)" ; "another stdout error")]
    #[test_case("failed printing to stderr: Broken pipe (os error 32)" ; "a closed stderr")]
    #[test_case("index out of bounds" ; "an unrelated panic")]
    fn other_panics_keep_unwinding(message: &'static str) {
        let payload: Box<dyn Any + Send> = Box::new(message);
        assert_eq!(exit_code(&*payload), None);
    }
}
