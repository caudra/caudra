//! Finds the server a state directory's record names and opens a follow
//! connection to it, sending nothing before it knows the server is this
//! user's: on Unix over its control socket, by the socket's peer uid, and on
//! Windows over the named pipe the record names, by the pipe's owner and the
//! process serving it.

use std::io::{self, ErrorKind, Read, Write};
#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::time::{Duration, Instant};

use caudra_storage::serve_record::{ServeRecordError, read_serve_record};
use serde::Deserialize;
#[cfg(unix)]
use socket2::{Domain, SockAddr, Socket, Type};

#[cfg(windows)]
use super::pipe::{self, PipeStream};
#[cfg(unix)]
use super::{FOLLOW_PATH, FOLLOW_UPGRADE};
use super::{FrameError, ServerFrame, TerminalFrame, read_frame, write_frame};

/// The most one write hands the stream: a socket waits up to its timeout
/// for room for each part of a longer one, which would stretch a deadline.
const MAX_WRITE_BYTES: usize = 16 * 1024;
#[cfg(unix)]
const LOCAL_HOST: &str = "localhost";
#[cfg(unix)]
const MAX_HEAD_BYTES: usize = 4096;
#[cfg(unix)]
const HEAD_END: &[u8] = b"\r\n\r\n";
#[cfg(unix)]
const SWITCHING_PROTOCOLS: &[u8] = b"HTTP/1.1 101 ";

#[cfg(unix)]
pub(crate) type Stream = UnixStream;
#[cfg(windows)]
pub(crate) type Stream = PipeStream;

#[derive(Debug, thiserror::Error)]
pub(crate) enum ConnectError {
    #[error(transparent)]
    Record(#[from] ServeRecordError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("the server is not this user's: {0}")]
    NotYours(String),
    #[error("the server did not take the follow connection: {0}")]
    Refused(String),
}

/// What a terminal reads of `serve.json`.
#[derive(Deserialize)]
pub(crate) struct Target {
    pub pid: u32,
    #[cfg(unix)]
    socket: PathBuf,
    #[cfg(unix)]
    secret: String,
    #[cfg(windows)]
    pipe: String,
}

pub(crate) fn discover(record: &Path) -> Result<Option<Target>, ConnectError> {
    Ok(read_serve_record(record)?)
}

/// `stream` with one deadline on everything read and written through it,
/// however slowly the other end takes or gives each byte.
pub(crate) struct Within<'a> {
    stream: &'a mut Stream,
    deadline: Instant,
}

impl<'a> Within<'a> {
    pub(crate) fn new(stream: &'a mut Stream, within: Duration) -> Self {
        Self::until(stream, Instant::now() + within)
    }

    fn until(stream: &'a mut Stream, deadline: Instant) -> Self {
        Self { stream, deadline }
    }
}

/// What is left until `deadline`, or a timeout once nothing is.
fn remaining(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(|| io::Error::from(ErrorKind::TimedOut))
}

impl Read for Within<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream
            .set_read_timeout(Some(remaining(self.deadline)?))?;
        self.stream.read(buf)
    }
}

impl Write for Within<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream
            .set_write_timeout(Some(remaining(self.deadline)?))?;
        self.stream.write(&buf[..buf.len().min(MAX_WRITE_BYTES)])
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// Opens a follow connection to `target` and says `hello`, all within
/// `handshake`; the server's welcome says which sessions a browser follows.
pub(crate) fn open(
    target: &Target,
    hello: &TerminalFrame,
    handshake: Duration,
) -> Result<(Stream, ServerFrame), ConnectError> {
    let deadline = Instant::now() + handshake;
    let mut stream = connect(target, deadline)?;
    let mut within = Within::until(&mut stream, deadline);
    #[cfg(unix)]
    upgrade(&mut within, &target.secret)?;
    write_frame(&mut within, hello)?;
    let answer = read_frame(&mut within)?;
    stream.set_read_timeout(None)?;
    match answer {
        ServerFrame::Refused { reason } => Err(ConnectError::Refused(reason)),
        welcome => Ok((stream, welcome)),
    }
}

/// Asks the server to take a follow connection on its control socket, with
/// the record's secret.
#[cfg(unix)]
fn upgrade(within: &mut Within<'_>, secret: &str) -> Result<(), ConnectError> {
    let request = format!(
        "POST {FOLLOW_PATH} HTTP/1.1\r\nHost: {LOCAL_HOST}\r\nAuthorization: Bearer {secret}\r\nConnection: Upgrade\r\nUpgrade: {FOLLOW_UPGRADE}\r\nContent-Length: 0\r\n\r\n",
    );
    within.write_all(request.as_bytes())?;
    let head = read_head(within)?;
    if head.starts_with(SWITCHING_PROTOCOLS) {
        return Ok(());
    }
    let status = head.split(|&byte| byte == b'\r').next().unwrap_or_default();
    Err(ConnectError::Refused(
        String::from_utf8_lossy(status).into_owned(),
    ))
}

/// The response's head, read a byte at a time so nothing after it is taken.
#[cfg(unix)]
fn read_head(within: &mut Within<'_>) -> Result<Vec<u8>, ConnectError> {
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(HEAD_END) {
        if head.len() == MAX_HEAD_BYTES {
            return Err(ConnectError::Refused(
                String::from_utf8_lossy(&head).into_owned(),
            ));
        }
        within.read_exact(&mut byte)?;
        head.push(byte[0]);
    }
    Ok(head)
}

/// Sends nothing to a socket another user serves, whatever its path's owner.
/// A server whose backlog is full holds the connect only until `deadline`:
/// the send timeout bounds the wait for room in it.
#[cfg(unix)]
fn connect(target: &Target, deadline: Instant) -> Result<Stream, ConnectError> {
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    socket.set_write_timeout(Some(remaining(deadline)?))?;
    socket.connect(&SockAddr::unix(&target.socket)?)?;
    let stream = UnixStream::from(OwnedFd::from(socket));
    crate::peers::check_peer_uid(&stream).map_err(ConnectError::NotYours)?;
    Ok(stream)
}

/// Sends nothing to a pipe another user created, that the process the
/// record names does not serve, or that runs as another user: a record a
/// crashed server left names a pipe anyone may since have created. Opening
/// a pipe never waits for the server, which refuses at once when it has no
/// instance free.
#[cfg(windows)]
fn connect(target: &Target, _deadline: Instant) -> Result<Stream, ConnectError> {
    let stream = PipeStream::open(&target.pipe)?;
    pipe::check_server(&stream, target.pid).map_err(ConnectError::NotYours)?;
    Ok(stream)
}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::mpsc;
    use std::thread;

    use super::*;

    /// Far less than writing everything to the slow reader takes.
    const WITHIN: Duration = Duration::from_millis(500);
    /// How many deadlines a busy machine may take to give up within one.
    const GRACE_FACTOR: u32 = 10;
    /// Far more connections than a listener with no backlog queues.
    const MAX_WAITING: usize = 1024;
    const SOCKET_NAME: &str = "control.sock";
    const SECRET: &str = "secret";
    const SLOW_READ_BYTES: usize = 4096;
    const SLOW_READ_INTERVAL: Duration = Duration::from_millis(10);
    const WRITTEN_BYTES: usize = 4 * 1024 * 1024;

    /// R2-W6: a reader that takes a little at a time, each part well within
    /// the deadline, cannot stretch one write past it.
    #[test]
    fn writing_to_a_slow_reader_ends_within_its_deadline() {
        let (mut writer, mut reader) = UnixStream::pair().unwrap();
        let reading = thread::spawn(move || {
            let mut part = [0; SLOW_READ_BYTES];
            let mut read = 0;
            while let Ok(taken @ 1..) = reader.read(&mut part) {
                read += taken;
                thread::sleep(SLOW_READ_INTERVAL);
            }
            read
        });

        let written = Within::new(&mut writer, WITHIN).write_all(&vec![0; WRITTEN_BYTES]);
        drop(writer);

        assert!(written.is_err());
        assert!(reading.join().unwrap() < WRITTEN_BYTES);
    }

    /// R3-V4: a server whose accept backlog is full cannot hold the
    /// connection past the handshake's deadline.
    #[test]
    fn a_server_that_never_accepts_is_given_up_within_the_handshake() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join(SOCKET_NAME);
        let address = SockAddr::unix(&socket).unwrap();
        let listener = Socket::new(Domain::UNIX, Type::STREAM, None).unwrap();
        listener.bind(&address).unwrap();
        listener.listen(0).unwrap();
        let mut waiting = Vec::new();
        while waiting.len() < MAX_WAITING {
            let client = Socket::new(Domain::UNIX, Type::STREAM, None).unwrap();
            client.set_nonblocking(true).unwrap();
            if client.connect(&address).is_err() {
                break;
            }
            waiting.push(client);
        }
        let target = Target {
            pid: std::process::id(),
            socket,
            secret: SECRET.to_owned(),
        };
        let hello = TerminalFrame::Hold {
            sessions: Vec::new(),
        };
        let (opened, answer) = mpsc::channel();

        thread::spawn(move || opened.send(open(&target, &hello, WITHIN).is_err()));

        assert_eq!(answer.recv_timeout(WITHIN * GRACE_FACTOR), Ok(true));
        drop(listener);
    }
}
