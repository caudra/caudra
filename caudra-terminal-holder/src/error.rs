use std::io;
use std::path::PathBuf;

use thiserror::Error;

use crate::protocol::MAX_FRAME_BYTES;

#[derive(Debug, Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("malformed terminal holder frame: {0}")]
    Protocol(#[from] ProtocolError),
    #[error(
        "the terminal holder speaks protocol version {holder}, this Caudra speaks version {client}"
    )]
    Version { holder: u32, client: u32 },
    #[error("the terminal holder refused the connection: {0}")]
    Refused(String),
    /// Another client attached since this one did, which a client resuming
    /// takes no place from.
    #[error("{0} attached to the terminal holder since")]
    Replaced(String),
    #[error("the terminal holder's socket belongs to uid {0}")]
    ForeignHolder(u32),
    #[error("the terminal holder hung up before it said what it holds")]
    HungUp,
    #[error("the terminal holder answered with another frame before its info")]
    NoInfo,
    #[error("the terminal holder did not start: {0}")]
    NotStarted(String),
    #[error("the terminal zygote ended")]
    ZygoteEnded,
    /// The launcher ended before it answered, with what it wrote to stderr.
    #[error("the terminal launcher ended without an answer{}", said(.0))]
    NoAnswer(String),
    #[error("the terminal launcher did not answer in time")]
    NoAnswerInTime,
    #[error("{} is unsafe for terminal sockets: {reason}", path.display())]
    UnsafeDirectory { path: PathBuf, reason: &'static str },
    #[error("another terminal holder listens on {}", .0.display())]
    SocketInUse(PathBuf),
    #[error("{} exists and is no socket", .0.display())]
    NotASocket(PathBuf),
    #[error("invalid terminal holder arguments: {0}")]
    Spec(#[from] SpecError),
}

fn said(stderr: &str) -> String {
    if stderr.is_empty() {
        String::new()
    } else {
        format!(": {stderr}")
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProtocolError {
    #[error("the frame ended early")]
    Truncated,
    #[error("the frame has {0} bytes left over")]
    Trailing(usize),
    #[error("a frame of {0} bytes is larger than {MAX_FRAME_BYTES}")]
    TooLarge(usize),
    #[error("an empty frame")]
    Empty,
    #[error("unknown frame tag {0}")]
    UnknownTag(u8),
    #[error("unknown presence flag {0}")]
    UnknownFlag(u8),
    #[error("a text field is not UTF-8")]
    NotUtf8,
    #[error("a client speaking protocol version {0}")]
    OtherVersion(u32),
    #[error("a frame this side never receives")]
    Unexpected,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SpecError {
    #[error("{0} needs a value")]
    MissingValue(String),
    #[error("{flag} is not a number: {value}")]
    NotANumber { flag: &'static str, value: String },
    #[error("{0} is not valid UTF-8")]
    NotUtf8(&'static str),
    #[error("unknown flag {0}")]
    UnknownFlag(String),
    #[error("{0} is required")]
    Missing(&'static str),
}
