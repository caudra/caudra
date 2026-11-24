//! Starting a holder: the hidden `__terminal-holder` command, the plain
//! [`spawn`] that runs it once per terminal, and the answer line both it and
//! the zygote print.

use std::env;
use std::ffi::OsString;
use std::fmt::Display;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Child, Command, ExitCode, Stdio};

use crate::error::Error;
use crate::holder::{self, Launch, TOKEN_ENV};
use crate::spec::Spec;
use crate::sys;

/// The hidden subcommand that starts one holder: `caudra __terminal-holder`.
pub const HOLD_COMMAND: &str = "__terminal-holder";

const READY_PREFIX: &str = "ready ";
const ERROR_PREFIX: &str = "error: ";
const ENDED_EARLY: &str = "the terminal holder ended before it was ready";
const STARTED: u8 = 0;
const NOT_STARTED: u8 = 1;
/// How much of a launcher's stderr an error quotes.
const MAX_SAID_BYTES: u64 = 4 * 1024;

/// Runs [`HOLD_COMMAND`]: `args` are the arguments after it. Call it first
/// in `main`, while the process is single-threaded.
pub fn hold_main(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    ExitCode::from(hold(args.into_iter().collect(), env::vars_os().collect()))
}

/// Starts a holder through `launcher` (a command that runs
/// [`HOLD_COMMAND`], with the environment the shell gets) and waits until it
/// listens. Returns the shell's pid.
pub fn spawn(mut launcher: Command, spec: &Spec) -> Result<u32, Error> {
    launcher
        .args(spec.to_args())
        .env(TOKEN_ENV, &spec.token)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = launcher.spawn()?;
    let mut stdout = BufReader::new(child.stdout.take().expect("the launcher's stdout is piped"));
    let answer = first_answer(&mut child, &mut stdout);
    child.wait()?;
    answer
}

/// The pid in the first line `child` printed on `stdout`, or why it did not
/// start: what it wrote to stderr when it ended without a line.
pub(crate) fn first_answer(child: &mut Child, stdout: &mut impl BufRead) -> Result<u32, Error> {
    let mut line = String::new();
    stdout.read_line(&mut line)?;
    if !line.is_empty() {
        return parse_answer(&line);
    }
    let mut said = Vec::new();
    if let Some(stderr) = child.stderr.take() {
        stderr.take(MAX_SAID_BYTES).read_to_end(&mut said).ok();
    }
    Err(Error::NoAnswer(
        String::from_utf8_lossy(&said).trim().to_owned(),
    ))
}

/// Forks a holder off this single-threaded process and prints its answer
/// line on stdout. Returns the code this process exits with.
pub(crate) fn hold(args: Vec<OsString>, environment: Vec<(OsString, OsString)>) -> u8 {
    let answer = match Launch::parse(args, environment) {
        Ok(launch) => fork_holder(launch),
        Err(error) => error_line(&error),
    };
    if print_answer(&answer).is_ok() && answer.starts_with(READY_PREFIX) {
        STARTED
    } else {
        NOT_STARTED
    }
}

pub(crate) fn print_answer(answer: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(answer.as_bytes())?;
    stdout.flush()
}

/// Forks the holder into a session of its own and relays the line it
/// reports once it listens. The holder's parent exits right after, so the
/// holder belongs to no process that started it.
fn fork_holder(launch: Launch) -> String {
    let (reader, mut writer) = match io::pipe() {
        Ok(pipe) => pipe,
        Err(error) => return error_line(&error),
    };
    match sys::fork() {
        Err(error) => error_line(&error),
        Ok(None) => {
            drop(reader);
            let code = match sys::detach_session().and_then(|()| sys::redirect_standard_to_null()) {
                Ok(()) => holder::run(launch, writer),
                Err(error) => {
                    writer.write_all(error_line(&error).as_bytes()).ok();
                    libc::EXIT_FAILURE
                }
            };
            sys::exit_now(code)
        }
        Ok(Some(_)) => {
            drop(writer);
            let mut line = String::new();
            match BufReader::new(reader).read_line(&mut line) {
                Ok(_) if line.ends_with('\n') => line,
                _ => error_line(&ENDED_EARLY),
            }
        }
    }
}

pub(crate) fn ready_line(pid: u32) -> String {
    format!("{READY_PREFIX}{pid}\n")
}

pub(crate) fn error_line(error: &dyn Display) -> String {
    format!("{ERROR_PREFIX}{}\n", error.to_string().replace('\n', " "))
}

/// The shell's pid from a holder's answer line, or why it did not start.
pub(crate) fn parse_answer(line: &str) -> Result<u32, Error> {
    let line = line.trim_end();
    if let Some(pid) = line
        .strip_prefix(READY_PREFIX)
        .and_then(|pid| pid.parse().ok())
    {
        return Ok(pid);
    }
    let reason = match line.strip_prefix(ERROR_PREFIX) {
        Some(reason) => reason,
        None if line.is_empty() => ENDED_EARLY,
        None => line,
    };
    Err(Error::NotStarted(reason.to_owned()))
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{ENDED_EARLY, error_line, parse_answer, ready_line};
    use crate::error::Error;

    const REASON: &str = "no such directory";
    const PID: u32 = 4242;

    #[test]
    fn ready_line_parses_to_the_pid() {
        assert_eq!(parse_answer(&ready_line(PID)).unwrap(), PID);
    }

    #[test_case(&error_line(&REASON), REASON ; "error_line")]
    #[test_case(&error_line(&"two\nlines"), "two lines" ; "multi_line_error")]
    #[test_case("", ENDED_EARLY ; "nothing")]
    #[test_case("ready soon\n", "ready soon" ; "garbled_ready")]
    fn other_answers_say_why_the_holder_did_not_start(line: &str, reason: &str) {
        assert!(matches!(parse_answer(line), Err(Error::NotStarted(got)) if got == reason));
    }
}
