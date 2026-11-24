//! The zygote: one small process that forks a holder per request, so each
//! holder shares the zygote's pages instead of loading the whole binary.

use std::ffi::{OsStr, OsString};
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::process::{self, Child, ChildStdin, ChildStdout, Command, ExitCode, Stdio};
use std::time::Instant;

use libc::c_int;

use crate::error::{Error, ProtocolError};
use crate::holder::TOKEN_ENV;
use crate::launch::{
    ANSWER_TIMEOUT, error_line, first_answer, hold, parse_answer, read_answer, ready_line, relay,
    write_answer,
};
use crate::protocol::{Decoder, Encoder};
use crate::spec::Spec;
use crate::sys;

/// The hidden subcommand that runs a zygote: `caudra __terminal-zygote`.
pub const ZYGOTE_COMMAND: &str = "__terminal-zygote";

const LENGTH_BYTES: usize = size_of::<u32>();
const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;

/// Set in a request's environment, makes the zygote's child end without an
/// answer, for tests.
#[cfg(debug_assertions)]
pub const UNANSWERED_ENV: &str = "CAUDRA_TERMINAL_HOLDER_UNANSWERED";

/// One holder to fork: its arguments and its shell's environment.
#[derive(Debug, PartialEq, Eq)]
struct Request {
    args: Vec<OsString>,
    environment: Vec<(OsString, OsString)>,
}

/// Runs [`ZYGOTE_COMMAND`]: says `ready <its pid>` on stdout, then reads one
/// request per holder on stdin, forks a holder for each, and answers each
/// with a `ready <pid>` or `error: ...` line. Ends with stdin. Call it first
/// in `main`: it must stay single-threaded, since every holder is a fork of
/// it.
pub fn zygote_main() -> ExitCode {
    sys::close_inherited(None);
    let mut answers = io::stdout().lock();
    if write_answer(&mut answers, &ready_line(process::id())).is_err() {
        return ExitCode::FAILURE;
    }
    let mut requests = io::stdin().lock();
    loop {
        let answer = match read_request(&mut requests) {
            Ok(Some(request)) => fork_hold(request),
            Ok(None) => return ExitCode::SUCCESS,
            Err(error) => {
                write_answer(&mut answers, &error_line(&error)).ok();
                return ExitCode::FAILURE;
            }
        };
        if write_answer(&mut answers, &answer).is_err() {
            return ExitCode::FAILURE;
        }
    }
}

/// Forks a child that starts a holder for `request`, and says what it
/// answered, or why it did not.
fn fork_hold(request: Request) -> String {
    let (reader, writer) = match io::pipe() {
        Ok(pipe) => pipe,
        Err(error) => return error_line(&error),
    };
    match sys::fork() {
        Err(error) => error_line(&error),
        Ok(None) => {
            drop(reader);
            #[cfg(debug_assertions)]
            if request
                .environment
                .iter()
                .any(|(name, _)| name == UNANSWERED_ENV)
            {
                sys::exit_now(libc::EXIT_FAILURE);
            }
            sys::exit_now(c_int::from(hold(request.args, request.environment, writer)))
        }
        Ok(Some(child)) => {
            drop(writer);
            let answer = relay(reader);
            sys::reap(child);
            answer
        }
    }
}

fn encode_request(request: &Request) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = Encoder::untagged(&mut out).u32(request.args.len() as u32);
    for arg in &request.args {
        encoder = encoder.bytes(arg.as_bytes());
    }
    encoder = encoder.u32(request.environment.len() as u32);
    for (name, value) in &request.environment {
        encoder = encoder.bytes(name.as_bytes()).bytes(value.as_bytes());
    }
    encoder.finish();
    out
}

fn read_request(input: &mut impl Read) -> Result<Option<Request>, Error> {
    let mut length = [0; LENGTH_BYTES];
    match input.read_exact(&mut length) {
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => return Ok(None),
        result => result?,
    }
    let length = u32::from_le_bytes(length) as usize;
    if length > MAX_REQUEST_BYTES {
        return Err(ProtocolError::TooLarge(length).into());
    }
    let mut payload = vec![0; length];
    input.read_exact(&mut payload)?;
    let mut decoder = Decoder(&payload);
    let args = (0..decoder.u32()?)
        .map(|_| os_string(&mut decoder))
        .collect::<Result<_, _>>()?;
    let environment = (0..decoder.u32()?)
        .map(|_| Ok((os_string(&mut decoder)?, os_string(&mut decoder)?)))
        .collect::<Result<_, ProtocolError>>()?;
    decoder.finish()?;
    Ok(Some(Request { args, environment }))
}

fn os_string(decoder: &mut Decoder) -> Result<OsString, ProtocolError> {
    Ok(OsString::from_vec(decoder.bytes()?.to_vec()))
}

/// A zygote this process started, which forks holders on request.
pub struct Zygote {
    child: Child,
    requests: ChildStdin,
    answers: BufReader<ChildStdout>,
}

impl Zygote {
    /// Starts `launcher`, a command that runs [`ZYGOTE_COMMAND`], and waits
    /// until the zygote says it runs. [`Error::NoAnswer`] holds what the
    /// launcher wrote to stderr when it ended first.
    pub fn start(mut launcher: Command) -> Result<Self, Error> {
        launcher
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = launcher.spawn()?;
        let requests = child.stdin.take().expect("the zygote's stdin is piped");
        let answers = BufReader::new(child.stdout.take().expect("the zygote's stdout is piped"));
        let mut zygote = Self {
            child,
            requests,
            answers,
        };
        first_answer(&mut zygote.child, &mut zygote.answers)?;
        drop(zygote.child.stderr.take());
        Ok(zygote)
    }

    /// Forks a holder for `spec` whose shell gets `environment`, and waits
    /// until it listens. Returns the shell's pid. [`Error::ZygoteEnded`]
    /// means this zygote is gone and a new one must be started, and
    /// [`Error::NoAnswerInTime`] that this one was killed, while the holder
    /// it forked may still come up.
    pub fn spawn<K: AsRef<OsStr>, V: AsRef<OsStr>>(
        &mut self,
        spec: &Spec,
        environment: impl IntoIterator<Item = (K, V)>,
    ) -> Result<u32, Error> {
        let mut environment: Vec<(OsString, OsString)> = environment
            .into_iter()
            .map(|(name, value)| (name.as_ref().to_owned(), value.as_ref().to_owned()))
            .filter(|(name, _)| name != TOKEN_ENV)
            .collect();
        environment.push((TOKEN_ENV.into(), spec.token.clone().into()));
        let request = encode_request(&Request {
            args: spec.to_args(),
            environment,
        });
        if let Err(error) = self
            .requests
            .write_all(&request)
            .and_then(|()| self.requests.flush())
        {
            return Err(match error.kind() {
                ErrorKind::BrokenPipe => Error::ZygoteEnded,
                _ => error.into(),
            });
        }
        let line = read_answer(&mut self.answers, Instant::now() + ANSWER_TIMEOUT)
            .inspect_err(|_| drop(self.child.kill()))?;
        if line.is_empty() {
            return Err(Error::ZygoteEnded);
        }
        parse_answer(&line)
    }

    /// Whether the zygote still runs.
    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }
}

impl Drop for Zygote {
    /// Ends the zygote; the holders it forked run on.
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::io::Cursor;
    use std::os::unix::ffi::OsStringExt;

    use test_case::test_case;

    use super::{LENGTH_BYTES, MAX_REQUEST_BYTES, Request, encode_request, read_request};
    use crate::error::{Error, ProtocolError};

    fn request(args: &[&str], environment: &[(&str, &str)]) -> Request {
        Request {
            args: args.iter().map(OsString::from).collect(),
            environment: environment
                .iter()
                .map(|(name, value)| (OsString::from(name), OsString::from(value)))
                .collect(),
        }
    }

    #[test_case(request(&[], &[]) ; "empty")]
    #[test_case(request(&["--id", "3", "--", "sh"], &[("TERM", "xterm"), ("EMPTY", "")]) ; "args_and_environment")]
    #[test_case(Request { args: vec![OsString::from_vec(b"\xff".to_vec())], environment: Vec::new() } ; "not_utf8")]
    fn request_round_trips(request: Request) {
        let mut stream = Cursor::new([encode_request(&request), encode_request(&request)].concat());
        assert_eq!(read_request(&mut stream).unwrap(), Some(request));
        assert!(read_request(&mut stream).unwrap().is_some());
        assert_eq!(read_request(&mut stream).unwrap(), None);
    }

    #[test]
    fn oversized_request_is_refused() {
        let length = MAX_REQUEST_BYTES as u32 + 1;
        let mut stream = Cursor::new(length.to_le_bytes());
        let error = read_request(&mut stream).unwrap_err();
        assert!(
            matches!(error, Error::Protocol(ProtocolError::TooLarge(got)) if got == length as usize)
        );
    }

    #[test]
    fn truncated_request_is_refused() {
        let encoded = encode_request(&request(&["--id"], &[]));
        let mut length = encoded[..LENGTH_BYTES].to_vec();
        length[0] -= 1;
        let mut stream =
            Cursor::new([length.as_slice(), &encoded[LENGTH_BYTES..encoded.len() - 1]].concat());
        assert!(matches!(
            read_request(&mut stream),
            Err(Error::Protocol(ProtocolError::Truncated))
        ));
    }
}
