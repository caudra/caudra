//! Ends the process without the C runtime's exit handlers. Native libraries
//! tear down shared state in them while other threads still run: aws-lc
//! aborts a thread whose first random bytes come after its exit-time
//! zeroization, as a TLS handshake that starts late in shutdown does.

use std::env;
use std::io::{self, Write};
use std::process::ExitCode;
use std::ptr;

use libc::c_int;

/// Set to any value to run the exit handlers, which coverage and heap
/// profilers need to write their results.
const RUN_EXIT_HANDLERS_ENV: &str = "CAUDRA_RUN_EXIT_HANDLERS";

/// The status for an exit code that no `u8` produces.
const FALLBACK_STATUS: u8 = 1;

/// Exits with `code` once stdout and every C stdio stream are flushed, or
/// returns it when [`RUN_EXIT_HANDLERS_ENV`] asks for the handlers. Call it
/// only after every guard has dropped.
pub(crate) fn skip_handlers(code: ExitCode) -> ExitCode {
    if env::var_os(RUN_EXIT_HANDLERS_ENV).is_some() {
        return code;
    }
    io::stdout().flush().ok();
    let status = exit_status(code);
    // SAFETY: `fflush(NULL)` flushes every C stdio stream, and `_exit` ends
    // the process without running anything else.
    unsafe {
        libc::fflush(ptr::null_mut());
        libc::_exit(c_int::from(status))
    }
}

fn exit_status(code: ExitCode) -> u8 {
    (0..=u8::MAX)
        .find(|&status| ExitCode::from(status) == code)
        .unwrap_or(FALLBACK_STATUS)
}

#[cfg(test)]
mod tests {
    use std::process::ExitCode;

    use test_case::test_case;

    use super::exit_status;

    #[test_case(ExitCode::SUCCESS, 0 ; "success")]
    #[test_case(ExitCode::FAILURE, 1 ; "failure")]
    #[test_case(ExitCode::from(42), 42 ; "any_byte")]
    fn exit_status_reads_the_code_back(code: ExitCode, status: u8) {
        assert_eq!(exit_status(code), status);
    }
}
