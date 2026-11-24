//! The frames a holder and its client exchange over the holder's socket.
//!
//! A frame is a little-endian `u32` length, then a tag byte and its payload;
//! the length counts the tag and the payload. `Hello` starts with the
//! client's version and `Refused` with the holder's in every version, so
//! either side can name the other's version when they differ.

use std::ffi::OsStr;
use std::io::{ErrorKind, Read};
use std::mem;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use crate::error::{Error, ProtocolError};

/// The protocol version this build speaks.
pub const VERSION: u32 = 1;

/// The largest frame either side accepts: an output chunk with room to spare.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

const LENGTH_BYTES: usize = size_of::<u32>();
const TAG_BYTES: usize = size_of::<u8>();

const HELLO: u8 = 1;
const INFO: u8 = 2;
const OUTPUT: u8 = 3;
const INPUT: u8 = 4;
const RESIZE: u8 = 5;
const EXITED: u8 = 6;
const CLOSE: u8 = 7;
const REFUSED: u8 = 8;
const REPLACED: u8 = 9;
const WRITTEN: u8 = 10;
const QUERY: u8 = 11;

const ABSENT: u8 = 0;
const PRESENT: u8 = 1;

/// The newest input of one source a holder took, and the newest it wrote to
/// the terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputMark {
    pub source: String,
    pub accepted: u64,
    pub written: u64,
}

/// What a holder says about its terminal when a client attaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    pub version: u32,
    pub id: u64,
    pub cwd: PathBuf,
    pub command: Option<String>,
    pub token: String,
    pub cols: u16,
    pub rows: u16,
    /// The shell's pid.
    pub pid: u32,
    /// The offset of the oldest output the holder kept.
    pub start: u64,
    /// The offset after the newest output.
    pub end: u64,
    /// What gives a reset terminal the modes in force where the kept output
    /// starts, and starts the escape sequence it starts inside, if any.
    pub restore: Vec<u8>,
    /// The shell's exit code, once it exited and its output ended.
    pub exit: Option<i32>,
    pub started_unix_ms: u64,
    /// The input of each source the holder heard from lately.
    pub inputs: Vec<InputMark>,
}

/// A terminal size in cells and pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    pub pixel_width: u16,
    pub pixel_height: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// Client: attach, replaying output from `cursor` (or the oldest kept).
    /// A client that `resumes` attaches only while no other instance
    /// attached since it did, and is answered `Replaced` otherwise.
    Hello {
        version: u32,
        instance: String,
        cursor: u64,
        resumes: bool,
    },
    /// Holder: the terminal, sent first to an attached client.
    Info(Info),
    /// Holder: terminal output starting at `offset`.
    Output { offset: u64, bytes: Vec<u8> },
    /// Client: input number `seq` of `source` for the terminal. One the
    /// holder took before is not written again.
    Input {
        source: String,
        seq: u64,
        bytes: Vec<u8>,
    },
    /// Holder: it wrote input `seq` of `source` to the terminal, or found
    /// it written already. Each `Input` gets one, in the order sent.
    Written { source: String, seq: u64 },
    /// Client: a new terminal size.
    Resize(Size),
    /// Holder: the shell exited with this code and its output ended.
    Exited(i32),
    /// Client: end the terminal's processes and the holder.
    Close,
    /// Client, as its first frame: say what the terminal is, in an `Info`,
    /// without attaching.
    Query,
    /// Holder: this client cannot attach.
    Refused { version: u32, reason: String },
    /// Holder: the client named `instance` took this client's place.
    Replaced { instance: String },
}

impl Frame {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_into(&mut out);
        out
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        match self {
            Self::Hello {
                version,
                instance,
                cursor,
                resumes,
            } => Encoder::start(out, HELLO)
                .u32(*version)
                .text(instance)
                .u64(*cursor)
                .flag(*resumes)
                .finish(),
            Self::Info(info) => {
                let mut encoder = Encoder::start(out, INFO)
                    .u32(info.version)
                    .u64(info.id)
                    .bytes(info.cwd.as_os_str().as_bytes())
                    .optional_text(info.command.as_deref())
                    .text(&info.token)
                    .u16(info.cols)
                    .u16(info.rows)
                    .u32(info.pid)
                    .u64(info.start)
                    .u64(info.end)
                    .bytes(&info.restore)
                    .optional_i32(info.exit)
                    .u64(info.started_unix_ms)
                    .u32(info.inputs.len() as u32);
                for mark in &info.inputs {
                    encoder = encoder
                        .text(&mark.source)
                        .u64(mark.accepted)
                        .u64(mark.written);
                }
                encoder.finish();
            }
            Self::Output { offset, bytes } => encode_output(out, *offset, bytes),
            Self::Input { source, seq, bytes } => Encoder::start(out, INPUT)
                .text(source)
                .u64(*seq)
                .raw(bytes)
                .finish(),
            Self::Written { source, seq } => {
                Encoder::start(out, WRITTEN).text(source).u64(*seq).finish()
            }
            Self::Resize(size) => Encoder::start(out, RESIZE)
                .u16(size.cols)
                .u16(size.rows)
                .u16(size.pixel_width)
                .u16(size.pixel_height)
                .finish(),
            Self::Exited(code) => Encoder::start(out, EXITED).i32(*code).finish(),
            Self::Close => Encoder::start(out, CLOSE).finish(),
            Self::Query => Encoder::start(out, QUERY).finish(),
            Self::Refused { version, reason } => Encoder::start(out, REFUSED)
                .u32(*version)
                .text(reason)
                .finish(),
            Self::Replaced { instance } => Encoder::start(out, REPLACED).text(instance).finish(),
        }
    }

    /// Decodes one frame's tag and payload. A `Hello` of another version is
    /// [`ProtocolError::OtherVersion`], since the rest of it may differ.
    pub fn decode(tag: u8, payload: &[u8]) -> Result<Self, ProtocolError> {
        let mut decoder = Decoder(payload);
        let frame = match tag {
            HELLO => {
                let version = decoder.u32()?;
                if version != VERSION {
                    return Err(ProtocolError::OtherVersion(version));
                }
                Self::Hello {
                    version,
                    instance: decoder.text()?,
                    cursor: decoder.u64()?,
                    resumes: decoder.present()?,
                }
            }
            INFO => Self::Info(Info {
                version: decoder.u32()?,
                id: decoder.u64()?,
                cwd: PathBuf::from(OsStr::from_bytes(decoder.bytes()?)),
                command: decoder.optional_text()?,
                token: decoder.text()?,
                cols: decoder.u16()?,
                rows: decoder.u16()?,
                pid: decoder.u32()?,
                start: decoder.u64()?,
                end: decoder.u64()?,
                restore: decoder.bytes()?.to_vec(),
                exit: decoder.optional_i32()?,
                started_unix_ms: decoder.u64()?,
                inputs: (0..decoder.u32()?)
                    .map(|_| {
                        Ok(InputMark {
                            source: decoder.text()?,
                            accepted: decoder.u64()?,
                            written: decoder.u64()?,
                        })
                    })
                    .collect::<Result<_, ProtocolError>>()?,
            }),
            OUTPUT => Self::Output {
                offset: decoder.u64()?,
                bytes: decoder.rest().to_vec(),
            },
            INPUT => Self::Input {
                source: decoder.text()?,
                seq: decoder.u64()?,
                bytes: decoder.rest().to_vec(),
            },
            WRITTEN => Self::Written {
                source: decoder.text()?,
                seq: decoder.u64()?,
            },
            RESIZE => Self::Resize(Size {
                cols: decoder.u16()?,
                rows: decoder.u16()?,
                pixel_width: decoder.u16()?,
                pixel_height: decoder.u16()?,
            }),
            EXITED => Self::Exited(decoder.i32()?),
            CLOSE => Self::Close,
            QUERY => Self::Query,
            REFUSED => Self::Refused {
                version: decoder.u32()?,
                reason: decoder.text()?,
            },
            REPLACED => Self::Replaced {
                instance: decoder.text()?,
            },
            other => return Err(ProtocolError::UnknownTag(other)),
        };
        decoder.finish()?;
        Ok(frame)
    }
}

/// Appends an `Output` frame without building a [`Frame`], for the holder's
/// hot path.
pub fn encode_output(out: &mut Vec<u8>, offset: u64, bytes: &[u8]) {
    Encoder::start(out, OUTPUT).u64(offset).raw(bytes).finish();
}

/// Splits the first whole frame off the front of `buffer`, if it holds one.
pub fn split_frame(buffer: &mut Vec<u8>) -> Result<Option<Frame>, ProtocolError> {
    let Some(length) = buffer.get(..LENGTH_BYTES) else {
        return Ok(None);
    };
    let length = frame_length(length.try_into().map_err(|_| ProtocolError::Truncated)?)?;
    if buffer.len() < LENGTH_BYTES + length {
        return Ok(None);
    }
    let frame = Frame::decode(
        buffer[LENGTH_BYTES],
        &buffer[LENGTH_BYTES + TAG_BYTES..LENGTH_BYTES + length],
    );
    buffer.drain(..LENGTH_BYTES + length);
    frame.map(Some)
}

/// Reads one frame, or `None` at the end of the stream between frames.
pub fn read_frame(stream: &mut impl Read) -> Result<Option<Frame>, Error> {
    let mut length = [0; LENGTH_BYTES];
    match stream.read_exact(&mut length) {
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => return Ok(None),
        result => result?,
    }
    let mut frame = vec![0; frame_length(length)?];
    stream.read_exact(&mut frame)?;
    Ok(Some(Frame::decode(frame[0], &frame[TAG_BYTES..])?))
}

fn frame_length(bytes: [u8; LENGTH_BYTES]) -> Result<usize, ProtocolError> {
    match u32::from_le_bytes(bytes) as usize {
        0 => Err(ProtocolError::Empty),
        length if length > MAX_FRAME_BYTES => Err(ProtocolError::TooLarge(length)),
        length => Ok(length),
    }
}

/// Appends one frame to a buffer, filling in its length once it is whole.
pub(crate) struct Encoder<'a> {
    out: &'a mut Vec<u8>,
    length_at: usize,
}

impl<'a> Encoder<'a> {
    pub(crate) fn start(out: &'a mut Vec<u8>, tag: u8) -> Self {
        let length_at = out.len();
        out.extend_from_slice(&[0; LENGTH_BYTES]);
        out.push(tag);
        Self { out, length_at }
    }

    /// Starts a length-prefixed record without a tag.
    pub(crate) fn untagged(out: &'a mut Vec<u8>) -> Self {
        let length_at = out.len();
        out.extend_from_slice(&[0; LENGTH_BYTES]);
        Self { out, length_at }
    }

    pub(crate) fn u16(self, value: u16) -> Self {
        self.raw(&value.to_le_bytes())
    }

    pub(crate) fn u32(self, value: u32) -> Self {
        self.raw(&value.to_le_bytes())
    }

    pub(crate) fn i32(self, value: i32) -> Self {
        self.raw(&value.to_le_bytes())
    }

    pub(crate) fn u64(self, value: u64) -> Self {
        self.raw(&value.to_le_bytes())
    }

    pub(crate) fn bytes(self, value: &[u8]) -> Self {
        self.u32(value.len() as u32).raw(value)
    }

    fn text(self, value: &str) -> Self {
        self.bytes(value.as_bytes())
    }

    fn flag(self, value: bool) -> Self {
        self.raw(&[if value { PRESENT } else { ABSENT }])
    }

    fn optional_text(self, value: Option<&str>) -> Self {
        match value {
            Some(value) => self.raw(&[PRESENT]).text(value),
            None => self.raw(&[ABSENT]),
        }
    }

    fn optional_i32(self, value: Option<i32>) -> Self {
        match value {
            Some(value) => self.raw(&[PRESENT]).i32(value),
            None => self.raw(&[ABSENT]),
        }
    }

    pub(crate) fn raw(self, value: &[u8]) -> Self {
        self.out.extend_from_slice(value);
        self
    }

    pub(crate) fn finish(self) {
        let length = (self.out.len() - self.length_at - LENGTH_BYTES) as u32;
        self.out[self.length_at..self.length_at + LENGTH_BYTES]
            .copy_from_slice(&length.to_le_bytes());
    }
}

pub(crate) struct Decoder<'a>(pub(crate) &'a [u8]);

impl Decoder<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], ProtocolError> {
        let (head, rest) = self.0.split_first_chunk().ok_or(ProtocolError::Truncated)?;
        self.0 = rest;
        Ok(*head)
    }

    fn u8(&mut self) -> Result<u8, ProtocolError> {
        self.take().map(u8::from_le_bytes)
    }

    fn u16(&mut self) -> Result<u16, ProtocolError> {
        self.take().map(u16::from_le_bytes)
    }

    pub(crate) fn u32(&mut self) -> Result<u32, ProtocolError> {
        self.take().map(u32::from_le_bytes)
    }

    fn i32(&mut self) -> Result<i32, ProtocolError> {
        self.take().map(i32::from_le_bytes)
    }

    fn u64(&mut self) -> Result<u64, ProtocolError> {
        self.take().map(u64::from_le_bytes)
    }

    pub(crate) fn bytes(&mut self) -> Result<&[u8], ProtocolError> {
        let length = self.u32()? as usize;
        let (head, rest) = self
            .0
            .split_at_checked(length)
            .ok_or(ProtocolError::Truncated)?;
        self.0 = rest;
        Ok(head)
    }

    fn text(&mut self) -> Result<String, ProtocolError> {
        String::from_utf8(self.bytes()?.to_vec()).map_err(|_| ProtocolError::NotUtf8)
    }

    fn present(&mut self) -> Result<bool, ProtocolError> {
        match self.u8()? {
            ABSENT => Ok(false),
            PRESENT => Ok(true),
            other => Err(ProtocolError::UnknownFlag(other)),
        }
    }

    fn optional_text(&mut self) -> Result<Option<String>, ProtocolError> {
        self.present()?.then(|| self.text()).transpose()
    }

    fn optional_i32(&mut self) -> Result<Option<i32>, ProtocolError> {
        self.present()?.then(|| self.i32()).transpose()
    }

    fn rest(&mut self) -> &[u8] {
        mem::take(&mut self.0)
    }

    pub(crate) fn finish(&self) -> Result<(), ProtocolError> {
        match self.0.len() {
            0 => Ok(()),
            left => Err(ProtocolError::Trailing(left)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::path::PathBuf;

    use test_case::test_case;

    use super::{
        EXITED, Frame, HELLO, Info, InputMark, MAX_FRAME_BYTES, ProtocolError, REPLACED, Size,
        VERSION, encode_output, read_frame, split_frame,
    };

    const UNKNOWN_TAG: u8 = 42;

    fn info(command: Option<&str>, exit: Option<i32>) -> Info {
        Info {
            version: VERSION,
            id: 7,
            cwd: PathBuf::from("/home/someone/project"),
            command: command.map(str::to_owned),
            token: "token-7".into(),
            cols: 120,
            rows: 40,
            pid: 4242,
            start: 10,
            end: 2_000_000,
            restore: b"\x1b[?1049h\x1b[?2004h".to_vec(),
            exit,
            started_unix_ms: 1_700_000_000_000,
            inputs: vec![InputMark {
                source: "page-1".into(),
                accepted: 9,
                written: 8,
            }],
        }
    }

    #[test_case(Frame::Hello { version: VERSION, instance: "serve-1".into(), cursor: 99, resumes: false } ; "hello")]
    #[test_case(Frame::Hello { version: VERSION, instance: "serve-1".into(), cursor: 99, resumes: true } ; "hello_resuming")]
    #[test_case(Frame::Info(info(Some("cargo test"), Some(3))) ; "info_with_command_and_exit")]
    #[test_case(Frame::Info(info(None, None)) ; "info_without_command_or_exit")]
    #[test_case(Frame::Output { offset: 5, bytes: b"\x1b[31mred\r\n".to_vec() } ; "output")]
    #[test_case(Frame::Output { offset: 0, bytes: Vec::new() } ; "empty_output")]
    #[test_case(Frame::Input { source: "page-1".into(), seq: 3, bytes: b"ls\n".to_vec() } ; "input")]
    #[test_case(Frame::Written { source: "page-1".into(), seq: 3 } ; "written")]
    #[test_case(Frame::Resize(Size { cols: 100, rows: 30, pixel_width: 800, pixel_height: 600 }) ; "resize")]
    #[test_case(Frame::Exited(-1) ; "exited")]
    #[test_case(Frame::Close ; "close")]
    #[test_case(Frame::Refused { version: VERSION, reason: "no".into() } ; "refused")]
    #[test_case(Frame::Replaced { instance: "serve-2".into() } ; "replaced")]
    #[test_case(Frame::Query ; "query")]
    fn frame_round_trips(frame: Frame) {
        let mut buffer = frame.encode();
        buffer.extend(Frame::Close.encode());
        assert_eq!(split_frame(&mut buffer), Ok(Some(frame.clone())));
        assert_eq!(split_frame(&mut buffer), Ok(Some(Frame::Close)));
        assert!(buffer.is_empty());
        let mut stream = Cursor::new(frame.encode());
        assert_eq!(read_frame(&mut stream).unwrap(), Some(frame));
        assert_eq!(read_frame(&mut stream).unwrap(), None);
    }

    #[test]
    fn encode_output_matches_the_frame() {
        let mut out = Vec::new();
        encode_output(&mut out, 3, b"abc");
        assert_eq!(
            out,
            Frame::Output {
                offset: 3,
                bytes: b"abc".to_vec()
            }
            .encode()
        );
    }

    #[test]
    fn partial_frame_waits_for_the_rest() {
        let whole = Frame::Exited(1).encode();
        let mut buffer = whole[..whole.len() - 1].to_vec();
        assert_eq!(split_frame(&mut buffer), Ok(None));
        assert_eq!(buffer.len(), whole.len() - 1);
    }

    #[test]
    fn hello_of_another_version_names_it() {
        let mut buffer = Frame::Hello {
            version: VERSION,
            instance: String::new(),
            cursor: 0,
            resumes: false,
        }
        .encode();
        let other = VERSION + 1;
        buffer[size_of::<u32>() + 1..size_of::<u32>() * 2 + 1]
            .copy_from_slice(&other.to_le_bytes());
        assert_eq!(buffer[size_of::<u32>()], HELLO);
        assert_eq!(
            split_frame(&mut buffer),
            Err(ProtocolError::OtherVersion(other))
        );
    }

    #[test_case(0, ProtocolError::Empty ; "empty")]
    #[test_case(MAX_FRAME_BYTES as u32 + 1, ProtocolError::TooLarge(MAX_FRAME_BYTES + 1) ; "too_large")]
    fn bad_length_is_refused(length: u32, expected: ProtocolError) {
        let mut buffer = length.to_le_bytes().to_vec();
        assert_eq!(split_frame(&mut buffer), Err(expected));
    }

    #[test_case(UNKNOWN_TAG, &[1, 9], ProtocolError::UnknownTag(UNKNOWN_TAG) ; "unknown_tag")]
    #[test_case(EXITED, &[2, 0], ProtocolError::Truncated ; "truncated")]
    #[test_case(EXITED, &[0, 0, 1, 0, 0], ProtocolError::Trailing(1) ; "trailing")]
    #[test_case(REPLACED, &[1, 0, 0, 0, 0xff], ProtocolError::NotUtf8 ; "not_utf8")]
    fn malformed_payload_is_refused(tag: u8, payload: &[u8], expected: ProtocolError) {
        assert_eq!(Frame::decode(tag, payload), Err(expected));
    }
}
