//! Starting a holder: the hidden `__terminal-holder` command, the plain
//! [`spawn`] that runs it once per terminal, and the answer line both it and
//! the zygote print.

use std::env;
use std::ffi::OsString;
use std::fmt::Display;
use std::io::{self, BufRead, BufReader, PipeReader, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::process::{Child, ChildStderr, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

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
const MAX_SAID_BYTES: usize = 4 * 1024;
/// How long an answer line may grow before it is read as it is.
const MAX_ANSWER_BYTES: usize = 4 * 1024;
const READ_BYTES: usize = 1024;

/// How long a launcher or a zygote may take to answer: to start, or to
/// start a holder.
pub(crate) const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs [`HOLD_COMMAND`]: `args` are the arguments after it. Call it first
/// in `main`, while the process is single-threaded.
pub fn hold_main(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    sys::close_inherited(None);
    ExitCode::from(hold(
        args.into_iter().collect(),
        env::vars_os().collect(),
        io::stdout().lock(),
    ))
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
    if answer.is_err() {
        child.kill().ok();
    }
    child.wait()?;
    answer
}

/// The pid in the first line `child` printed on `stdout` within
/// [`ANSWER_TIMEOUT`], or why it did not start: what it wrote to stderr
/// when it ended without a line.
pub(crate) fn first_answer<R: Read + AsFd>(
    child: &mut Child,
    stdout: &mut BufReader<R>,
) -> Result<u32, Error> {
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    let line = read_answer(stdout, deadline)?;
    if !line.is_empty() {
        return parse_answer(&line);
    }
    let said = child
        .stderr
        .take()
        .map(|stderr| said(stderr, deadline))
        .unwrap_or_default();
    Err(Error::NoAnswer(
        String::from_utf8_lossy(&said).trim().to_owned(),
    ))
}

/// The next line in `answers` with its end, or what came before the end of
/// the stream, which is empty when nothing did. An error once `deadline`
/// passed first.
pub(crate) fn read_answer<R: Read + AsFd>(
    answers: &mut BufReader<R>,
    deadline: Instant,
) -> Result<String, Error> {
    let mut line = Vec::new();
    loop {
        let buffered = answers.buffer();
        if let Some(end) = buffered.iter().position(|byte| *byte == b'\n') {
            line.extend_from_slice(&buffered[..=end]);
            answers.consume(end + 1);
            break;
        }
        line.extend_from_slice(buffered);
        let taken = buffered.len();
        answers.consume(taken);
        if line.len() > MAX_ANSWER_BYTES {
            break;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || !sys::wait_readable(answers.get_ref(), left)? {
            return Err(Error::NoAnswerInTime);
        }
        if answers.fill_buf()?.is_empty() {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}

/// What a launcher wrote to stderr until it ended, [`MAX_SAID_BYTES`] of
/// it, or `deadline` passed.
fn said(mut stderr: ChildStderr, deadline: Instant) -> Vec<u8> {
    let mut said = Vec::new();
    let mut chunk = [0; READ_BYTES];
    while said.len() < MAX_SAID_BYTES {
        let left = deadline.saturating_duration_since(Instant::now());
        if !sys::wait_readable(&stderr, left).unwrap_or(false) {
            break;
        }
        match stderr.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(read) => said.extend_from_slice(&chunk[..read]),
        }
    }
    said.truncate(MAX_SAID_BYTES);
    said
}

/// Forks a holder off this single-threaded process and writes its answer
/// line to `answers`. Returns the code this process exits with.
pub(crate) fn hold(
    args: Vec<OsString>,
    environment: Vec<(OsString, OsString)>,
    mut answers: impl Write,
) -> u8 {
    let answer = match Launch::parse(args, environment) {
        Ok(launch) => fork_holder(launch),
        Err(error) => error_line(&error),
    };
    if write_answer(&mut answers, &answer).is_ok() && answer.starts_with(READY_PREFIX) {
        STARTED
    } else {
        NOT_STARTED
    }
}

pub(crate) fn write_answer(answers: &mut impl Write, answer: &str) -> io::Result<()> {
    answers.write_all(answer.as_bytes())?;
    answers.flush()
}

/// The line a forked child wrote to `reader`, or an error line once it
/// ended without one.
pub(crate) fn relay(reader: PipeReader) -> String {
    let mut line = String::new();
    match BufReader::new(reader).read_line(&mut line) {
        Ok(_) if line.ends_with('\n') => line,
        _ => error_line(&ENDED_EARLY),
    }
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
            sys::close_inherited(Some(writer.as_raw_fd()));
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
            relay(reader)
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
    use std::io::{self, BufReader, Write};
    use std::time::{Duration, Instant};

    use test_case::test_case;

    use super::{ENDED_EARLY, error_line, parse_answer, read_answer, ready_line};
    use crate::error::Error;

    const REASON: &str = "no such directory";
    const PID: u32 = 4242;
    const SHORT_WAIT: Duration = Duration::from_millis(50);
    const PARTIAL: &[u8] = b"ready";

    #[test]
    fn an_answer_that_never_comes_times_out() {
        let (reader, _writer) = io::pipe().unwrap();
        let answered = read_answer(&mut BufReader::new(reader), Instant::now() + SHORT_WAIT);
        assert!(
            matches!(answered, Err(Error::NoAnswerInTime)),
            "{answered:?}"
        );
    }

    #[test_case(&[], "" ; "nothing")]
    #[test_case(PARTIAL, "ready" ; "cut_short")]
    fn an_answer_ended_early_is_what_came(written: &[u8], expected: &str) {
        let (reader, mut writer) = io::pipe().unwrap();
        writer.write_all(written).unwrap();
        drop(writer);
        let answered = read_answer(&mut BufReader::new(reader), Instant::now() + SHORT_WAIT);
        assert_eq!(answered.unwrap(), expected);
    }

    #[test]
    fn answers_are_read_one_line_at_a_time() {
        let (reader, mut writer) = io::pipe().unwrap();
        writer
            .write_all([ready_line(PID), ready_line(PID + 1)].concat().as_bytes())
            .unwrap();
        let mut answers = BufReader::new(reader);
        for pid in [PID, PID + 1] {
            let line = read_answer(&mut answers, Instant::now() + SHORT_WAIT).unwrap();
            assert_eq!(parse_answer(&line).unwrap(), pid);
        }
    }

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
