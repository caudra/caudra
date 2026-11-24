use std::io::Write;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use crate::error::{Error, ProtocolError};
use crate::protocol::{Frame, Info, Size, VERSION, read_frame};
use crate::sys::{effective_uid, peer_uid};

/// How long a holder may take to answer `Hello`.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a write to a holder may wait: a holder always reads, so one
/// that takes longer hangs, and the connection is lost.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Terminal output starting at `offset`.
    Output { offset: u64, bytes: Vec<u8> },
    /// The shell exited with this code and its output ended.
    Exited(i32),
    /// The client named `instance` attached in this one's place, which the
    /// holder then dropped.
    Replaced { instance: String },
    /// The holder wrote input `seq` of `source` to the terminal.
    Written { source: String, seq: u64 },
}

/// Reads a holder's events.
pub struct Reader(UnixStream);

/// Writes to a holder, and can end the reader.
pub struct Writer(UnixStream);

/// What [`connect`] hands back: the events, the way to the holder, and the
/// terminal it holds.
pub type Attached = (Reader, Writer, Info);

/// Attaches to the holder at `socket` as `instance`, replaying its output
/// from `cursor` (or from the oldest it kept). A client attached before is
/// told it was replaced and dropped.
pub fn connect(socket: &Path, instance: &str, cursor: u64) -> Result<Attached, Error> {
    hello(socket, instance, cursor, false)
}

/// Attaches again as [`connect`] does, unless another instance attached
/// since `instance` did, which is [`Error::Replaced`].
pub fn reconnect(socket: &Path, instance: &str, cursor: u64) -> Result<Attached, Error> {
    hello(socket, instance, cursor, true)
}

/// A connection to the holder at `socket`, refused unless this user runs it.
fn open(socket: &Path) -> Result<UnixStream, Error> {
    let stream = UnixStream::connect(socket)?;
    match peer_uid(&stream)? {
        uid if uid == effective_uid() => Ok(stream),
        uid => Err(Error::ForeignHolder(uid)),
    }
}

fn hello(socket: &Path, instance: &str, cursor: u64, resumes: bool) -> Result<Attached, Error> {
    let mut stream = open(socket)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let hello = Frame::Hello {
        version: VERSION,
        instance: instance.to_owned(),
        cursor,
        resumes,
    };
    stream.write_all(&hello.encode())?;
    let info = read_info(&mut stream)?;
    stream.set_read_timeout(None)?;
    Ok((Reader(stream.try_clone()?), Writer(stream), info))
}

/// What the holder at `socket` holds, without attaching to it, so a client
/// attached stays and an exit no client collected stays to collect.
pub fn query(socket: &Path) -> Result<Info, Error> {
    let mut stream = open(socket)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    stream.write_all(&Frame::Query.encode())?;
    read_info(&mut stream)
}

fn read_info(stream: &mut UnixStream) -> Result<Info, Error> {
    let info = match read_frame(stream)? {
        Some(Frame::Info(info)) => info,
        Some(Frame::Replaced { instance }) => return Err(Error::Replaced(instance)),
        Some(Frame::Refused { version, .. }) if version != VERSION => {
            return Err(Error::Version {
                holder: version,
                client: VERSION,
            });
        }
        Some(Frame::Refused { reason, .. }) => return Err(Error::Refused(reason)),
        Some(_) => return Err(Error::NoInfo),
        None => return Err(Error::HungUp),
    };
    if info.version != VERSION {
        return Err(Error::Version {
            holder: info.version,
            client: VERSION,
        });
    }
    Ok(info)
}

/// Asks the holder at `socket` to end its terminal's processes and then
/// itself, without attaching, so no input waiting on an attached
/// connection holds the request up. The attached client hears the exit.
pub fn close(socket: &Path) -> Result<(), Error> {
    let mut stream = open(socket)?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    Ok(stream.write_all(&Frame::Close.encode())?)
}

impl Reader {
    /// The next event. `None` means the holder hung up without an
    /// [`Event::Exited`]: the connection ended, not the shell, which may
    /// still run.
    pub fn next_event(&mut self) -> Result<Option<Event>, Error> {
        match read_frame(&mut self.0)? {
            None => Ok(None),
            Some(Frame::Output { offset, bytes }) => Ok(Some(Event::Output { offset, bytes })),
            Some(Frame::Exited(code)) => Ok(Some(Event::Exited(code))),
            Some(Frame::Replaced { instance }) => Ok(Some(Event::Replaced { instance })),
            Some(Frame::Written { source, seq }) => Ok(Some(Event::Written { source, seq })),
            Some(_) => Err(ProtocolError::Unexpected.into()),
        }
    }

    /// Bounds how long [`Reader::next_event`] waits; `None` waits for ever.
    pub fn set_timeout(&self, timeout: Option<Duration>) -> Result<(), Error> {
        Ok(self.0.set_read_timeout(timeout)?)
    }
}

impl Writer {
    /// Sends input number `seq` of `source`, which the holder answers with
    /// [`Event::Written`] once the terminal has it. A write that fails or
    /// times out may have sent part of a frame, so the connection is of no
    /// more use.
    pub fn input(&mut self, source: &str, seq: u64, bytes: &[u8]) -> Result<(), Error> {
        let frame = Frame::Input {
            source: source.to_owned(),
            seq,
            bytes: bytes.to_vec(),
        };
        Ok(self.0.write_all(&frame.encode())?)
    }

    pub fn resize(&mut self, size: Size) -> Result<(), Error> {
        Ok(self.0.write_all(&Frame::Resize(size).encode())?)
    }

    /// Ends the terminal's processes and then the holder, which answers
    /// with [`Event::Exited`]. Waits behind input written before; [`close`]
    /// does not.
    pub fn close(&mut self) -> Result<(), Error> {
        Ok(self.0.write_all(&Frame::Close.encode())?)
    }

    /// Leaves the terminal running; the reader sees the end of the stream.
    pub fn detach(&self) {
        self.0.shutdown(Shutdown::Both).ok();
    }

    pub fn try_clone(&self) -> Result<Self, Error> {
        Ok(Self(self.0.try_clone()?))
    }
}
