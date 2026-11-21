//! h3_quinn's streams, read frame by frame as they pass to h3. h3 holds
//! every frame but DATA whole before it looks at it, and QUIC flow control
//! cannot bound that, since h3 reads the frame off the stream as it
//! arrives, which gives the peer its window back. So these streams end a
//! stream at a frame that is not DATA and longer than the limit, and close
//! the connection at a control frame whose integers do not fill it
//! exactly, which h3 would wait on past the frame's end, or at a stream that
//! ends inside a frame, which h3 reads as a clean end. They also drop empty
//! DATA frames from a request's body, which h3 reads as the body's end.
//! A client's connection reads the server's control stream and the
//! responses on its request streams the same way, past any informational
//! response to the final one's body, and tells what the server's SETTINGS
//! say of extended CONNECT once they arrive whole, and when its GOAWAY
//! came.

use std::mem;
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};

use bytes::{Buf, Bytes};
use futures_util::future::BoxFuture;
use h3::error::Code;
use h3::quic::{self, ConnectionErrorIncoming, StreamErrorIncoming, StreamId, WriteBuf};
use thiserror::Error;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::acked::AckedBidi;

/// The frame type whose payload h3 streams rather than buffers.
const DATA_FRAME: u64 = 0x0;
const HEADERS_FRAME: u64 = 0x1;
const CANCEL_PUSH_FRAME: u64 = 0x3;
const SETTINGS_FRAME: u64 = 0x4;
/// A frame only a server sends (RFC 9114 section 7.2.5).
const PUSH_PROMISE_FRAME: u64 = 0x5;
const GOAWAY_FRAME: u64 = 0x7;
const MAX_PUSH_ID_FRAME: u64 = 0xd;
/// A WebTransport stream's opening frame, which has no length and after
/// which the stream carries no more frames.
const WEBTRANSPORT_STREAM_FRAME: u64 = 0x41;
/// The one unidirectional stream that carries frames.
const CONTROL_STREAM: u64 = 0x0;
const LONGEST_VARINT: usize = 8;
/// SETTINGS_ENABLE_CONNECT_PROTOCOL, and the value that enables extended
/// CONNECT (RFC 8441 section 3, RFC 9220 section 3).
const ENABLE_CONNECT_PROTOCOL: u64 = 0x8;
const ENABLED: u64 = 1;
/// The most of a response's field section read to find its `:status`.
const STATUS_PEEK: usize = 16;
/// The QPACK static table's entries for `:status` (RFC 9204 appendix A),
/// and of those, the informational ones: 103 and 100.
const STATUS_ENTRIES: [RangeInclusive<u64>; 2] = [24..=28, 63..=71];
const INFORMATIONAL_ENTRIES: [u64; 2] = [24, 63];
/// The patterns that start a QPACK field line (RFC 9204 section 4.5):
/// an indexed one, and its static-table bit; one with a name reference,
/// and its static-table bit; one with a literal name, and its Huffman bit.
const INDEXED_LINE: u8 = 0x80;
const INDEXED_STATIC: u8 = 0x40;
const NAME_REFERENCE_MASK: u8 = 0xc0;
const NAME_REFERENCE_LINE: u8 = 0x40;
const NAME_REFERENCE_STATIC: u8 = 0x10;
const LITERAL_NAME_MASK: u8 = 0xe0;
const LITERAL_NAME_LINE: u8 = 0x20;
const LITERAL_NAME_HUFFMAN: u8 = 0x08;
const HUFFMAN_CODED: u8 = 0x80;
const STATUS: &[u8] = b":status";
/// [`STATUS`] Huffman-coded (RFC 7541 appendix B).
const HUFFMAN_STATUS: &[u8] = &[0xb8, 0x84, 0x8d, 0x36, 0xa3];
/// The 5-bit Huffman code of `1` (RFC 7541 appendix B), which starts every
/// informational status.
const HUFFMAN_ONE: u8 = 0b00001;
const INFORMATIONAL_DIGIT: u8 = b'1';
const CONTINUED: u8 = 0x80;
const CONTINUATION_BITS: u8 = 0x7f;
/// The most bytes past its prefix a QPACK integer of 64 bits takes.
const MAX_CONTINUATIONS: usize = 9;

tokio::task_local! {
    /// Set once the request stream of the opening a task sends opened,
    /// from which its headers may have gone out.
    pub(crate) static STREAM_OPENED: Arc<AtomicBool>;
}

/// Where a client's connection tells whether the server's SETTINGS enable
/// extended CONNECT, taken by the stream that reads them.
type Heard = Arc<Mutex<Option<oneshot::Sender<bool>>>>;
type Bidi =
    BoxFuture<'static, Result<(quinn::SendStream, quinn::RecvStream), quinn::ConnectionError>>;

/// Why a stream's frames stop reaching h3.
#[derive(Debug, Error, PartialEq, Eq)]
pub(crate) enum FrameRefused {
    #[error(
        "an HTTP/3 frame of {length} bytes is longer than the {limit} bytes this server buffers"
    )]
    TooLong { length: u64, limit: u64 },
    #[error(
        "an HTTP/3 frame of type {frame_type:#x} does not hold exactly the integers it carries"
    )]
    Malformed { frame_type: u64 },
    #[error("an HTTP/3 PUSH_PROMISE frame arrived unasked")]
    PushPromise,
    #[error("an HTTP/3 stream ended inside a frame")]
    Truncated,
}

impl FrameRefused {
    /// The error the stream ends with, or for a frame that breaks the
    /// protocol, the connection (RFC 9114 section 8.1).
    fn code(&self) -> Code {
        match self {
            Self::TooLong { .. } => Code::H3_EXCESSIVE_LOAD,
            Self::Malformed { .. } | Self::Truncated => Code::H3_FRAME_ERROR,
            Self::PushPromise => Code::H3_FRAME_UNEXPECTED,
        }
    }
}

/// A QUIC variable-length integer read a byte at a time (RFC 9000 section 16).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Varint {
    bytes: [u8; LONGEST_VARINT],
    read: usize,
}

impl Varint {
    fn started(&self) -> bool {
        self.read > 0
    }

    fn push(&mut self, byte: u8) -> Option<u64> {
        self.bytes[self.read] = byte;
        self.read += 1;
        let length = 1 << (self.bytes[0] >> 6);
        if self.read < length {
            return None;
        }
        let first = u64::from(self.bytes[0] & 0x3f);
        Some(
            self.bytes[1..length]
                .iter()
                .fold(first, |value, &byte| (value << 8) | u64::from(byte)),
        )
    }
}

/// The integers a control frame's payload holds and nothing besides
/// (RFC 9114 section 7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Integers {
    /// CANCEL_PUSH, GOAWAY, and MAX_PUSH_ID: one ID.
    One,
    /// SETTINGS: identifier and value pairs.
    Pairs,
}

impl Integers {
    fn of(frame_type: u64) -> Option<Self> {
        match frame_type {
            CANCEL_PUSH_FRAME | GOAWAY_FRAME | MAX_PUSH_ID_FRAME => Some(Self::One),
            SETTINGS_FRAME => Some(Self::Pairs),
            _ => None,
        }
    }

    fn fill(self, count: u64) -> bool {
        match self {
            Self::One => count == 1,
            Self::Pairs => count.is_multiple_of(2),
        }
    }
}

/// Where a stream's reader is among the frames it carries.
#[derive(Debug, PartialEq, Eq)]
enum State {
    StreamType(Varint),
    FrameType(Varint),
    FrameLength {
        frame_type: u64,
        length: Varint,
    },
    Integers {
        frame_type: u64,
        integers: Integers,
        left: u64,
        integer: Varint,
        read: u64,
        /// Whether these are the control stream's SETTINGS, kept as read.
        settings: bool,
    },
    Payload(u64),
    /// A response's HEADERS payload, whose start is read for its status.
    Status {
        left: u64,
        section: Vec<u8>,
    },
    /// Past anything that needs checking.
    Through,
}

impl State {
    fn frame() -> Self {
        Self::FrameType(Varint::default())
    }
}

/// What one byte did to the frame header a request stream holds back
/// until it knows the frame is not an empty DATA frame.
#[derive(Debug, PartialEq, Eq)]
enum Header {
    Unchanged,
    Started,
    Kept,
    Dropped,
}

/// The bytes of a chunk that reach h3.
enum Forwarded {
    Nothing,
    One(Bytes),
    Joined(Vec<u8>),
}

impl Forwarded {
    fn push(&mut self, piece: Bytes) {
        if piece.is_empty() {
            return;
        }
        *self = match mem::replace(self, Self::Nothing) {
            Self::Nothing => Self::One(piece),
            Self::One(first) => Self::Joined([first, piece].concat()),
            Self::Joined(mut joined) => {
                joined.extend_from_slice(&piece);
                Self::Joined(joined)
            }
        };
    }

    fn into_bytes(self) -> Option<Bytes> {
        match self {
            Self::Nothing => None,
            Self::One(bytes) => Some(bytes),
            Self::Joined(joined) => Some(Bytes::from(joined)),
        }
    }
}

/// Where a request stream is among its messages: before its HEADERS, in
/// its body, or past its trailers (RFC 9114 section 4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Message {
    Head,
    Body,
    Trailers,
}

/// Reads a stream's frames as they pass.
#[derive(Debug, PartialEq, Eq)]
struct Scan {
    state: State,
    /// Where a request stream is, whose body drops its empty DATA frames.
    request: Option<Message>,
    /// Whether the stream carries responses, whose informational HEADERS
    /// leave it before the final ones.
    responses: bool,
    /// The frame header read so far, while it may be an empty DATA frame.
    held: Vec<u8>,
    /// The identifiers and values of a control stream's first SETTINGS
    /// frame read so far, and whether all of it was.
    settings: Vec<u64>,
    settings_whole: bool,
    /// Whether a control stream carried a GOAWAY.
    goaway: bool,
}

impl Scan {
    fn new(state: State, request: Option<Message>) -> Self {
        Self {
            state,
            request,
            responses: false,
            held: Vec::new(),
            settings: Vec::new(),
            settings_whole: false,
            goaway: false,
        }
    }

    fn request() -> Self {
        Self::new(State::frame(), Some(Message::Head))
    }

    fn response() -> Self {
        Self {
            responses: true,
            ..Self::request()
        }
    }

    /// Whether the next HEADERS is read for its status: a response's,
    /// before its final one.
    fn peeks_status(&self) -> bool {
        self.responses && self.request == Some(Message::Head)
    }

    fn unidirectional() -> Self {
        Self::new(State::StreamType(Varint::default()), None)
    }

    fn through() -> Self {
        Self::new(State::Through, None)
    }

    fn in_body(&self) -> bool {
        self.request == Some(Message::Body)
    }

    /// Whether this is a control stream, the one unidirectional stream it
    /// reads frames of, whose end ends the connection (RFC 9114 section
    /// 6.2.1). h3 reads an error before it knows a stream's type as the
    /// stream's end, so ending only the stream would leave the connection
    /// without its control stream.
    fn critical(&self) -> bool {
        self.request.is_none() && self.state != State::Through
    }

    /// Whether a SETTINGS frame of this control stream is read now.
    fn reads_settings(&self, frame_type: u64) -> bool {
        frame_type == SETTINGS_FRAME && self.request.is_none() && !self.settings_whole
    }

    /// Whether the control stream's SETTINGS enable extended CONNECT, once
    /// all of them were read.
    fn extended_connect(&self) -> Option<bool> {
        self.settings_whole.then(|| {
            self.settings
                .as_chunks::<2>()
                .0
                .contains(&[ENABLE_CONNECT_PROTOCOL, ENABLED])
        })
    }

    /// What of `chunk` h3 may read now: all of it but a frame header still
    /// held back and the empty DATA frames.
    fn filter(&mut self, chunk: Bytes, limit: u64) -> Result<Option<Bytes>, FrameRefused> {
        let mut forwarded = Forwarded::Nothing;
        let mut run = 0;
        let mut header = (!self.held.is_empty()).then_some(0);
        let mut at = 0;
        while at < chunk.len() {
            let (used, event) = self.step(&chunk[at..], limit)?;
            match event {
                Header::Unchanged => {}
                Header::Started => header = Some(at),
                Header::Kept => {
                    forwarded.push(Bytes::from(mem::take(&mut self.held)));
                    header = None;
                }
                Header::Dropped => {
                    forwarded.push(chunk.slice(run..header.take().unwrap_or(run)));
                    self.held.clear();
                    run = at + used;
                }
            }
            at += used;
        }
        match header {
            Some(start) => {
                forwarded.push(chunk.slice(run..start));
                self.held.extend_from_slice(&chunk[start..]);
            }
            None => forwarded.push(chunk.slice(run..)),
        }
        Ok(forwarded.into_bytes())
    }

    /// Ends the stream, which must end between frames unless it is past
    /// what needs checking (RFC 9114 section 7.1), or a unidirectional
    /// stream that ends before its type, which h3 ignores (section 6.2).
    fn end(&self) -> Result<(), FrameRefused> {
        let between = match &self.state {
            State::Through | State::StreamType(_) => true,
            State::FrameType(frame_type) => !frame_type.started(),
            State::FrameLength { .. }
            | State::Integers { .. }
            | State::Payload(_)
            | State::Status { .. } => false,
        };
        if between {
            Ok(())
        } else {
            Err(FrameRefused::Truncated)
        }
    }

    /// Reads a run of payload or one byte of anything else from `bytes`,
    /// which is not empty: how many bytes it read and what that did.
    fn step(&mut self, bytes: &[u8], limit: u64) -> Result<(usize, Header), FrameRefused> {
        let Some(&byte) = bytes.first() else {
            return Ok((0, Header::Unchanged));
        };
        match &mut self.state {
            State::Through => Ok((bytes.len(), Header::Unchanged)),
            State::Payload(left) => {
                let skipped =
                    usize::try_from(*left).map_or(bytes.len(), |left| left.min(bytes.len()));
                *left -= skipped as u64;
                if *left == 0 {
                    self.state = State::frame();
                }
                Ok((skipped, Header::Unchanged))
            }
            State::StreamType(stream_type) => {
                if let Some(stream_type) = stream_type.push(byte) {
                    self.state = match stream_type {
                        CONTROL_STREAM => State::frame(),
                        _ => State::Through,
                    };
                }
                Ok((1, Header::Unchanged))
            }
            State::FrameType(frame_type) => {
                let starts = !frame_type.started();
                let Some(frame_type) = frame_type.push(byte) else {
                    return Ok((
                        1,
                        if starts {
                            Header::Started
                        } else {
                            Header::Unchanged
                        },
                    ));
                };
                if frame_type == HEADERS_FRAME && !self.peeks_status() {
                    self.request = self.request.map(|message| match message {
                        Message::Head => Message::Body,
                        Message::Body | Message::Trailers => Message::Trailers,
                    });
                }
                self.state = match frame_type {
                    PUSH_PROMISE_FRAME => return Err(FrameRefused::PushPromise),
                    WEBTRANSPORT_STREAM_FRAME => State::Through,
                    _ => State::FrameLength {
                        frame_type,
                        length: Varint::default(),
                    },
                };
                let holds = frame_type == DATA_FRAME && self.in_body();
                let header = match (starts, holds) {
                    (true, true) => Header::Started,
                    (false, false) => Header::Kept,
                    _ => Header::Unchanged,
                };
                Ok((1, header))
            }
            State::FrameLength { frame_type, length } => {
                let frame_type = *frame_type;
                let Some(length) = length.push(byte) else {
                    return Ok((1, Header::Unchanged));
                };
                if frame_type == DATA_FRAME {
                    self.state = match length {
                        0 => State::frame(),
                        _ => State::Payload(length),
                    };
                    let header = match (self.in_body(), length) {
                        (false, _) => Header::Unchanged,
                        (true, 0) => Header::Dropped,
                        (true, _) => Header::Kept,
                    };
                    return Ok((1, header));
                }
                if length > limit {
                    return Err(FrameRefused::TooLong { length, limit });
                }
                let settings = self.reads_settings(frame_type);
                let status = frame_type == HEADERS_FRAME && self.peeks_status();
                self.state = match (Integers::of(frame_type), length) {
                    (Some(integers), 0) if !integers.fill(0) => {
                        return Err(FrameRefused::Malformed { frame_type });
                    }
                    (_, 0) => {
                        self.settings_whole |= settings;
                        if status {
                            self.request = Some(Message::Body);
                        }
                        State::frame()
                    }
                    (None, _) if status => State::Status {
                        left: length,
                        section: Vec::new(),
                    },
                    (Some(integers), _) => State::Integers {
                        frame_type,
                        integers,
                        left: length,
                        integer: Varint::default(),
                        read: 0,
                        settings,
                    },
                    (None, _) => State::Payload(length),
                };
                Ok((1, Header::Unchanged))
            }
            State::Integers {
                frame_type,
                integers,
                left,
                integer,
                read,
                settings,
            } => {
                *left -= 1;
                if let Some(value) = integer.push(byte) {
                    *read += 1;
                    *integer = Varint::default();
                    if *settings {
                        self.settings.push(value);
                    }
                }
                if *left == 0 {
                    if integer.started() || !integers.fill(*read) {
                        return Err(FrameRefused::Malformed {
                            frame_type: *frame_type,
                        });
                    }
                    self.settings_whole |= *settings;
                    self.goaway |= *frame_type == GOAWAY_FRAME && self.request.is_none();
                    self.state = State::frame();
                }
                Ok((1, Header::Unchanged))
            }
            State::Status { left, section } => {
                *left -= 1;
                section.push(byte);
                let informational = informational(section);
                if informational.is_some() || *left == 0 || section.len() == STATUS_PEEK {
                    if informational != Some(true) {
                        self.request = Some(Message::Body);
                    }
                    self.state = match *left {
                        0 => State::frame(),
                        left => State::Payload(left),
                    };
                }
                Ok((1, Header::Unchanged))
            }
        }
    }
}

/// Whether a response's field section, from its start, gives an
/// informational status, or `None` while it needs more. A response's first
/// field line is its `:status` (RFC 9114 section 4.3), and, as the client
/// allows no dynamic table, it is indexed, names a static entry, or names
/// `:status` literally (RFC 9204 section 4.5).
fn informational(section: &[u8]) -> Option<bool> {
    let (insert_count, prefix) = prefixed(section, 8)?;
    if insert_count != 0 {
        return Some(false);
    }
    let (_, base) = prefixed(&section[prefix..], 7)?;
    let line = &section[prefix + base..];
    let &first = line.first()?;
    if first & INDEXED_LINE != 0 {
        let (index, _) = prefixed(line, 6)?;
        return Some(first & INDEXED_STATIC != 0 && INFORMATIONAL_ENTRIES.contains(&index));
    }
    let value = if first & NAME_REFERENCE_MASK == NAME_REFERENCE_LINE {
        let (index, name) = prefixed(line, 4)?;
        if first & NAME_REFERENCE_STATIC == 0
            || !STATUS_ENTRIES
                .iter()
                .any(|entries| entries.contains(&index))
        {
            return Some(false);
        }
        &line[name..]
    } else if first & LITERAL_NAME_MASK == LITERAL_NAME_LINE {
        let (length, at) = prefixed(line, 3)?;
        let status = if first & LITERAL_NAME_HUFFMAN != 0 {
            HUFFMAN_STATUS
        } else {
            STATUS
        };
        let name = &line[at..];
        let read = name.len().min(status.len());
        if length != status.len() as u64 || name[..read] != status[..read] {
            return Some(false);
        }
        name.get(status.len()..)?
    } else {
        return Some(false);
    };
    let &coding = value.first()?;
    let (length, at) = prefixed(value, 7)?;
    if length == 0 {
        return Some(false);
    }
    let &digit = value.get(at)?;
    Some(if coding & HUFFMAN_CODED != 0 {
        digit >> 3 == HUFFMAN_ONE
    } else {
        digit == INFORMATIONAL_DIGIT
    })
}

/// A QPACK integer with a `bits`-bit prefix at the start of `bytes`, and
/// the bytes it took, or `None` while it needs more (RFC 7541 section 5.1).
fn prefixed(bytes: &[u8], bits: u32) -> Option<(u64, usize)> {
    let most = u64::from(u8::MAX >> (u8::BITS - bits));
    let first = u64::from(*bytes.first()?) & most;
    if first < most {
        return Some((first, 1));
    }
    let mut value = most;
    for (at, &byte) in bytes.iter().enumerate().skip(1).take(MAX_CONTINUATIONS) {
        value = value.saturating_add(u64::from(byte & CONTINUATION_BITS) << (7 * (at - 1)));
        if byte & CONTINUED == 0 {
            return Some((value, at + 1));
        }
    }
    None
}

/// A stream whose frames reach h3 only once checked.
pub struct Bounded<S> {
    inner: S,
    scan: Scan,
    limit: u64,
    /// Closes the connection at a frame that breaks the protocol.
    closer: h3_quinn::OpenStreams,
    finished: bool,
    /// Where a client's server-opened stream tells what SETTINGS it read.
    heard: Option<Heard>,
    /// Cancelled once a client's server-opened stream read a GOAWAY.
    draining: Option<CancellationToken>,
}

impl<S> Bounded<S> {
    fn new(inner: S, scan: Scan, limit: u64, closer: h3_quinn::OpenStreams) -> Self {
        Self {
            inner,
            scan,
            limit,
            closer,
            finished: false,
            heard: None,
            draining: None,
        }
    }

    /// Tells what the SETTINGS read say of extended CONNECT, once whole,
    /// and that a GOAWAY came.
    fn tell(&mut self) {
        if self.scan.goaway
            && let Some(draining) = &self.draining
        {
            draining.cancel();
        }
        if self.heard.is_none() {
            return;
        }
        if let Some(enabled) = self.scan.extended_connect()
            && let Some(heard) = self.heard.take()
            && let Some(tell) = heard.lock().unwrap_or_else(PoisonError::into_inner).take()
        {
            let _ = tell.send(enabled);
        }
    }
}

impl<S: quic::RecvStream<Buf = Bytes>> Bounded<S> {
    fn refuse(&mut self, refused: FrameRefused) -> StreamErrorIncoming {
        match refused {
            FrameRefused::TooLong { .. } if !self.scan.critical() => {
                self.inner.stop_sending(u64::from(refused.code()));
            }
            FrameRefused::TooLong { .. }
            | FrameRefused::Malformed { .. }
            | FrameRefused::PushPromise
            | FrameRefused::Truncated => {
                quic::OpenStreams::<Bytes>::close(
                    &mut self.closer,
                    refused.code(),
                    refused.to_string().as_bytes(),
                );
            }
        }
        StreamErrorIncoming::Unknown(Box::new(refused))
    }
}

impl<S: quic::RecvStream<Buf = Bytes>> quic::RecvStream for Bounded<S> {
    type Buf = Bytes;

    fn poll_data(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Option<Bytes>, StreamErrorIncoming>> {
        loop {
            if self.finished {
                return Poll::Ready(Ok(None));
            }
            let chunk = match ready!(self.inner.poll_data(cx)) {
                Ok(Some(chunk)) => chunk,
                Ok(None) => {
                    self.finished = true;
                    return Poll::Ready(match self.scan.end() {
                        Ok(()) => Ok(None),
                        Err(refused) => Err(self.refuse(refused)),
                    });
                }
                Err(error) => return Poll::Ready(Err(error)),
            };
            let filtered = self.scan.filter(chunk, self.limit);
            self.tell();
            match filtered {
                Ok(Some(forwarded)) => return Poll::Ready(Ok(Some(forwarded))),
                Ok(None) => {}
                Err(refused) => return Poll::Ready(Err(self.refuse(refused))),
            }
        }
    }

    fn stop_sending(&mut self, error_code: u64) {
        self.inner.stop_sending(error_code);
    }

    fn recv_id(&self) -> StreamId {
        self.inner.recv_id()
    }
}

impl<S: quic::SendStream<B>, B: Buf> quic::SendStream<B> for Bounded<S> {
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        self.inner.poll_ready(cx)
    }

    fn send_data<T: Into<WriteBuf<B>>>(&mut self, data: T) -> Result<(), StreamErrorIncoming> {
        self.inner.send_data(data)
    }

    fn poll_finish(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        self.inner.poll_finish(cx)
    }

    fn reset(&mut self, reset_code: u64) {
        self.inner.reset(reset_code);
    }

    fn send_id(&self) -> StreamId {
        self.inner.send_id()
    }
}

impl<S: quic::SendStreamUnframed<B>, B: Buf> quic::SendStreamUnframed<B> for Bounded<S> {
    fn poll_send<D: Buf>(
        &mut self,
        cx: &mut Context<'_>,
        buf: &mut D,
    ) -> Poll<Result<usize, StreamErrorIncoming>> {
        self.inner.poll_send(cx, buf)
    }
}

impl<S, B> quic::BidiStream<B> for Bounded<S>
where
    S: quic::BidiStream<B> + quic::RecvStream<Buf = Bytes>,
    S::RecvStream: quic::RecvStream<Buf = Bytes>,
    B: Buf,
{
    type SendStream = S::SendStream;
    type RecvStream = Bounded<S::RecvStream>;

    fn split(self) -> (Self::SendStream, Self::RecvStream) {
        let (send, receive) = self.inner.split();
        (
            send,
            Bounded {
                inner: receive,
                scan: self.scan,
                limit: self.limit,
                closer: self.closer,
                finished: self.finished,
                heard: self.heard,
                draining: self.draining,
            },
        )
    }
}

/// An HTTP/3 server's QUIC connection, whose request and control streams
/// are checked against `limit`.
pub struct BoundedConnection {
    inner: h3_quinn::Connection,
    limit: u64,
}

impl BoundedConnection {
    pub fn new(connection: quinn::Connection, limit: u64) -> Self {
        Self {
            inner: h3_quinn::Connection::new(connection),
            limit,
        }
    }

    fn bounded<S>(&self, inner: S, scan: Scan) -> Bounded<S> {
        Bounded::new(
            inner,
            scan,
            self.limit,
            quic::Connection::<Bytes>::opener(&self.inner),
        )
    }
}

impl<B: Buf> quic::Connection<B> for BoundedConnection {
    type RecvStream = Bounded<h3_quinn::RecvStream>;
    type OpenStreams = BoundedOpener;

    fn poll_accept_recv(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::RecvStream, ConnectionErrorIncoming>> {
        quic::Connection::<B>::poll_accept_recv(&mut self.inner, cx)
            .map_ok(|stream| self.bounded(stream, Scan::unidirectional()))
    }

    fn poll_accept_bidi(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::BidiStream, ConnectionErrorIncoming>> {
        quic::Connection::<B>::poll_accept_bidi(&mut self.inner, cx)
            .map_ok(|stream| self.bounded(stream, Scan::request()))
    }

    fn opener(&self) -> Self::OpenStreams {
        BoundedOpener {
            inner: quic::Connection::<B>::opener(&self.inner),
            limit: self.limit,
        }
    }
}

impl<B: Buf> quic::OpenStreams<B> for BoundedConnection {
    type BidiStream = Bounded<h3_quinn::BidiStream<B>>;
    type SendStream = h3_quinn::SendStream<B>;

    fn poll_open_bidi(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::BidiStream, StreamErrorIncoming>> {
        quic::OpenStreams::<B>::poll_open_bidi(&mut self.inner, cx)
            .map_ok(|stream| self.bounded(stream, Scan::through()))
    }

    fn poll_open_send(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::SendStream, StreamErrorIncoming>> {
        quic::OpenStreams::<B>::poll_open_send(&mut self.inner, cx)
    }

    fn close(&mut self, code: Code, reason: &[u8]) {
        quic::OpenStreams::<B>::close(&mut self.inner, code, reason);
    }
}

/// Opens streams on a [`BoundedConnection`]. A bidirectional stream the
/// server opens carries no requests, so its frames pass unread.
#[derive(Clone)]
pub struct BoundedOpener {
    inner: h3_quinn::OpenStreams,
    limit: u64,
}

impl<B: Buf> quic::OpenStreams<B> for BoundedOpener {
    type BidiStream = Bounded<h3_quinn::BidiStream<B>>;
    type SendStream = h3_quinn::SendStream<B>;

    fn poll_open_bidi(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::BidiStream, StreamErrorIncoming>> {
        let limit = self.limit;
        let closer = self.inner.clone();
        quic::OpenStreams::<B>::poll_open_bidi(&mut self.inner, cx)
            .map_ok(|inner| Bounded::new(inner, Scan::through(), limit, closer))
    }

    fn poll_open_send(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::SendStream, StreamErrorIncoming>> {
        quic::OpenStreams::<B>::poll_open_send(&mut self.inner, cx)
    }

    fn close(&mut self, code: Code, reason: &[u8]) {
        quic::OpenStreams::<B>::close(&mut self.inner, code, reason);
    }
}

/// An HTTP/3 client's QUIC connection, whose server's control stream and
/// responses are checked against `limit`. Its request streams finish only
/// once the server acknowledged all they carried.
pub struct ClientConnection {
    inner: h3_quinn::Connection,
    opener: ClientOpener,
    accepting: Option<Bidi>,
    heard: Heard,
    draining: CancellationToken,
}

impl ClientConnection {
    /// Cancelled once the server's GOAWAY came.
    pub fn draining(&self) -> CancellationToken {
        self.draining.clone()
    }

    /// The connection over `connection`, and what tells whether the
    /// server's SETTINGS enable extended CONNECT once they arrive whole.
    pub fn new(connection: quinn::Connection, limit: u64) -> (Self, oneshot::Receiver<bool>) {
        let (tell, heard) = oneshot::channel();
        let inner = h3_quinn::Connection::new(connection.clone());
        let opener = ClientOpener {
            connection,
            inner: quic::Connection::<Bytes>::opener(&inner),
            opening: None,
            limit,
        };
        let client = Self {
            inner,
            opener,
            accepting: None,
            heard: Arc::new(Mutex::new(Some(tell))),
            draining: CancellationToken::new(),
        };
        (client, heard)
    }
}

impl<B: Buf> quic::Connection<B> for ClientConnection {
    type RecvStream = Bounded<h3_quinn::RecvStream>;
    type OpenStreams = ClientOpener;

    fn poll_accept_recv(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::RecvStream, ConnectionErrorIncoming>> {
        quic::Connection::<B>::poll_accept_recv(&mut self.inner, cx).map_ok(|stream| Bounded {
            heard: Some(Arc::clone(&self.heard)),
            draining: Some(self.draining.clone()),
            ..Bounded::new(
                stream,
                Scan::unidirectional(),
                self.opener.limit,
                self.opener.inner.clone(),
            )
        })
    }

    /// A server opens no bidirectional streams (RFC 9114 section 6.1), and
    /// the client's transport lets it open none, so this ends only with the
    /// connection.
    fn poll_accept_bidi(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::BidiStream, ConnectionErrorIncoming>> {
        let connection = &self.opener.connection;
        let accepting = self.accepting.get_or_insert_with(|| {
            let connection = connection.clone();
            Box::pin(async move { connection.accept_bi().await })
        });
        let accepted = ready!(accepting.as_mut().poll(cx));
        self.accepting = None;
        let (send, receive) =
            accepted.map_err(|error| ConnectionErrorIncoming::Undefined(Arc::new(error)))?;
        let stream = AckedBidi::new(send, receive)
            .map_err(|error| ConnectionErrorIncoming::InternalError(error.to_string()))?;
        Poll::Ready(Ok(Bounded::new(
            stream,
            Scan::through(),
            self.opener.limit,
            self.opener.inner.clone(),
        )))
    }

    fn opener(&self) -> Self::OpenStreams {
        self.opener.clone()
    }
}

impl<B: Buf> quic::OpenStreams<B> for ClientConnection {
    type BidiStream = Bounded<AckedBidi<B>>;
    type SendStream = h3_quinn::SendStream<B>;

    fn poll_open_bidi(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::BidiStream, StreamErrorIncoming>> {
        quic::OpenStreams::<B>::poll_open_bidi(&mut self.opener, cx)
    }

    fn poll_open_send(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::SendStream, StreamErrorIncoming>> {
        quic::OpenStreams::<B>::poll_open_send(&mut self.opener, cx)
    }

    fn close(&mut self, code: Code, reason: &[u8]) {
        quic::OpenStreams::<B>::close(&mut self.opener, code, reason);
    }
}

/// Opens streams on a [`ClientConnection`]: request streams whose responses
/// are read as a request's frames are, each told to the task that opened
/// it through [`STREAM_OPENED`].
pub struct ClientOpener {
    connection: quinn::Connection,
    inner: h3_quinn::OpenStreams,
    opening: Option<Bidi>,
    limit: u64,
}

impl Clone for ClientOpener {
    fn clone(&self) -> Self {
        Self {
            connection: self.connection.clone(),
            inner: self.inner.clone(),
            opening: None,
            limit: self.limit,
        }
    }
}

impl<B: Buf> quic::OpenStreams<B> for ClientOpener {
    type BidiStream = Bounded<AckedBidi<B>>;
    type SendStream = h3_quinn::SendStream<B>;

    fn poll_open_bidi(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::BidiStream, StreamErrorIncoming>> {
        let connection = &self.connection;
        let opening = self.opening.get_or_insert_with(|| {
            let connection = connection.clone();
            Box::pin(async move { connection.open_bi().await })
        });
        let opened = ready!(opening.as_mut().poll(cx));
        self.opening = None;
        let (send, receive) =
            opened.map_err(|error| StreamErrorIncoming::ConnectionErrorIncoming {
                connection_error: ConnectionErrorIncoming::Undefined(Arc::new(error)),
            })?;
        let _ = STREAM_OPENED.try_with(|opened| opened.store(true, Ordering::Release));
        Poll::Ready(Ok(Bounded::new(
            AckedBidi::new(send, receive)?,
            Scan::response(),
            self.limit,
            self.inner.clone(),
        )))
    }

    fn poll_open_send(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::SendStream, StreamErrorIncoming>> {
        quic::OpenStreams::<B>::poll_open_send(&mut self.inner, cx)
    }

    fn close(&mut self, code: Code, reason: &[u8]) {
        quic::OpenStreams::<B>::close(&mut self.inner, code, reason);
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use test_case::test_case;

    use super::{FrameRefused, GOAWAY_FRAME, Scan, State, informational};

    const LIMIT: u64 = 64;
    const HEADERS: u8 = 0x1;
    const DATA: u8 = 0x0;
    const SETTINGS: u8 = 0x4;
    const CANCEL_PUSH: u8 = 0x3;
    const PUSH_PROMISE: u8 = 0x5;
    const GOAWAY: u8 = 0x7;
    const MAX_PUSH_ID: u8 = 0xd;
    const UNKNOWN: u8 = 0x21;
    /// The second byte of a WebTransport stream's opening frame type.
    const WEBTRANSPORT_STREAM: u8 = 0x41;
    const PUSH_STREAM: u8 = 0x1;
    const CONTROL_STREAM: u8 = 0x0;
    /// A length of `LIMIT + 1` as a two-byte varint.
    const PAST_LIMIT: [u8; 2] = [0x40, LIMIT as u8 + 1];
    /// The first byte of a two-byte varint.
    const TWO_BYTE_START: u8 = 0x40;
    /// The first byte of an eight-byte varint.
    const EIGHT_BYTE_START: u8 = 0xc0;
    const CHUNKS: [usize; 3] = [1, 3, 1024];
    /// A field section's prefix without the dynamic table.
    const SECTION_PREFIX: [u8; 2] = [0x00, 0x00];
    /// `:status` 103 and 200 as indexed static field lines.
    const EARLY_HINTS: [u8; 3] = [0x00, 0x00, 0xc0 | 24];
    const OK: [u8; 3] = [0x00, 0x00, 0xc0 | 25];
    /// A literal field line naming static entry 24, `:status`.
    const STATUS_NAME: [u8; 2] = [0x5f, 24 - 15];
    /// The values `101` and `200` Huffman-coded, with their length.
    const HUFFMAN_101: [u8; 3] = [0x82, 0x08, 0x03];
    const HUFFMAN_200: [u8; 3] = [0x82, 0x10, 0x01];
    /// Literal field lines naming `:status`, and another name, as they are.
    /// Their name's length, 7, fills its 3-bit prefix, so a zero follows.
    const LITERAL_STATUS: [u8; 9] = [0x20 | 7, 0, b':', b's', b't', b'a', b't', b'u', b's'];
    const LITERAL_OTHER: [u8; 9] = [0x20 | 7, 0, b'x', b'-', b'o', b't', b'h', b'e', b'r'];
    /// A literal field line naming `:status` Huffman-coded.
    const HUFFMAN_STATUS: [u8; 6] = [0x28 | 5, 0xb8, 0x84, 0x8d, 0x36, 0xa3];

    /// What h3 reads of `stream` passed in `chunk`-byte pieces.
    fn passed(mut scan: Scan, stream: &[u8], chunk: usize) -> Result<Vec<u8>, FrameRefused> {
        let mut read = Vec::new();
        for piece in stream.chunks(chunk) {
            if let Some(forwarded) = scan.filter(Bytes::copy_from_slice(piece), LIMIT)? {
                read.extend_from_slice(&forwarded);
            }
        }
        scan.end()?;
        Ok(read)
    }

    /// Where in `stream`, read a byte at a time, the scan refuses it.
    fn refused_at(mut scan: Scan, stream: &[u8]) -> Option<(usize, FrameRefused)> {
        stream.iter().enumerate().find_map(|(at, &byte)| {
            scan.filter(Bytes::copy_from_slice(&[byte]), LIMIT)
                .err()
                .map(|refused| (at, refused))
        })
    }

    fn frame(frame_type: u8, payload: &[u8]) -> Vec<u8> {
        [&[frame_type, payload.len() as u8], payload].concat()
    }

    #[test_case(1 ; "byte_at_a_time")]
    #[test_case(3 ; "split_varints")]
    #[test_case(1024 ; "one_chunk")]
    fn frames_within_the_limit_pass_whole(chunk: usize) {
        let mut stream = frame(HEADERS, &[0; LIMIT as usize - 1]);
        stream.extend([DATA, 0x40, 0xff]);
        stream.extend([0; 0xff]);
        let mut scan = Scan::request();

        for piece in stream.chunks(chunk) {
            scan.filter(Bytes::copy_from_slice(piece), LIMIT).unwrap();
        }

        assert_eq!(passed(Scan::request(), &stream, chunk).unwrap(), stream);
        assert_eq!(scan.end(), Ok(()));
        assert!(scan.held.is_empty());
    }

    #[test_case(HEADERS ; "headers")]
    #[test_case(UNKNOWN ; "unknown_frame")]
    fn a_long_buffered_frame_ends_the_stream(frame_type: u8) {
        let mut stream = vec![frame_type];
        stream.extend(PAST_LIMIT);
        for chunk in CHUNKS {
            assert_eq!(
                passed(Scan::request(), &stream, chunk),
                Err(FrameRefused::TooLong {
                    length: LIMIT + 1,
                    limit: LIMIT
                })
            );
        }
    }

    #[test]
    fn a_long_data_frame_passes() {
        let mut stream = frame(HEADERS, &[0; 4]);
        stream.push(DATA);
        stream.extend(PAST_LIMIT);
        stream.extend([0; LIMIT as usize + 1]);
        assert_eq!(passed(Scan::request(), &stream, 1).unwrap(), stream);
    }

    #[test_case(CONTROL_STREAM, true ; "control_stream")]
    #[test_case(PUSH_STREAM, false ; "other_stream")]
    fn only_the_control_stream_of_the_unidirectional_ones_is_framed(stream_type: u8, framed: bool) {
        let mut stream = vec![stream_type, HEADERS];
        stream.extend(PAST_LIMIT);
        assert_eq!(passed(Scan::unidirectional(), &stream, 1).is_err(), framed);
    }

    #[test]
    fn a_stream_the_server_opens_passes_unread() {
        let mut stream = vec![HEADERS];
        stream.extend(PAST_LIMIT);
        assert_eq!(passed(Scan::through(), &stream, 1).unwrap(), stream);
    }

    #[test_case(&frame(GOAWAY, &[TWO_BYTE_START]) ; "goaway_cut_short")]
    #[test_case(&frame(GOAWAY, &[0x01, 0x00]) ; "goaway_with_more")]
    #[test_case(&frame(GOAWAY, &[]) ; "empty_goaway")]
    #[test_case(&frame(MAX_PUSH_ID, &[TWO_BYTE_START]) ; "max_push_id_cut_short")]
    #[test_case(&frame(CANCEL_PUSH, &[TWO_BYTE_START]) ; "cancel_push_cut_short")]
    #[test_case(&frame(SETTINGS, &[0x01, TWO_BYTE_START]) ; "settings_value_cut_short")]
    #[test_case(&frame(SETTINGS, &[0x01, 0x02, 0x06]) ; "settings_without_a_value")]
    fn a_control_frame_that_does_not_fill_its_length_is_refused_where_it_ends(stream: &[u8]) {
        let mut control = vec![CONTROL_STREAM];
        control.extend_from_slice(stream);
        control.extend(frame(HEADERS, &[0; 4]));

        assert_eq!(
            refused_at(Scan::unidirectional(), &control),
            Some((
                stream.len(),
                FrameRefused::Malformed {
                    frame_type: u64::from(stream[0])
                }
            ))
        );
    }

    #[test_case(&frame(GOAWAY, &[0x01]) ; "goaway")]
    #[test_case(&frame(GOAWAY, &[TWO_BYTE_START, 0x01]) ; "two_byte_goaway")]
    #[test_case(&frame(SETTINGS, &[]) ; "empty_settings")]
    #[test_case(&frame(SETTINGS, &[0x01, 0x02, 0x06, TWO_BYTE_START, 0x01]) ; "settings")]
    fn a_control_frame_that_fills_its_length_passes(stream: &[u8]) {
        let mut control = vec![CONTROL_STREAM];
        control.extend_from_slice(stream);
        for chunk in CHUNKS {
            assert_eq!(
                passed(Scan::unidirectional(), &control, chunk).unwrap(),
                control
            );
        }
    }

    #[test_case(Scan::request(), &frame(PUSH_PROMISE, &[0x00]) ; "request_stream")]
    #[test_case(Scan::unidirectional(), &[[CONTROL_STREAM].as_slice(), &frame(PUSH_PROMISE, &[0x00])].concat() ; "control_stream")]
    fn a_push_promise_from_a_client_is_refused(scan: Scan, stream: &[u8]) {
        assert_eq!(passed(scan, stream, 1), Err(FrameRefused::PushPromise));
    }

    #[test_case(1 ; "byte_at_a_time")]
    #[test_case(3 ; "split_headers")]
    #[test_case(1024 ; "one_chunk")]
    fn empty_data_frames_in_a_body_never_reach_h3(chunk: usize) {
        let headers = frame(HEADERS, &[0; 4]);
        let first = frame(DATA, b"first");
        let last = frame(DATA, b"last");
        let trailers = frame(HEADERS, &[0; 4]);
        let stream = [
            headers.clone(),
            frame(DATA, &[]),
            first.clone(),
            frame(DATA, &[]),
            vec![TWO_BYTE_START, DATA, 0x00],
            last.clone(),
            frame(DATA, &[]),
            trailers.clone(),
        ]
        .concat();

        assert_eq!(
            passed(Scan::request(), &stream, chunk).unwrap(),
            [headers, first, last, trailers].concat()
        );
    }

    /// A response's informational HEADERS leave it before its final ones,
    /// so the empty DATA frames of the body after them never reach h3.
    #[test_case(&EARLY_HINTS ; "indexed")]
    #[test_case(&[SECTION_PREFIX.as_slice(), &STATUS_NAME, &[0x03], b"101"].concat() ; "literal")]
    #[test_case(&[SECTION_PREFIX.as_slice(), &STATUS_NAME, &HUFFMAN_101].concat() ; "huffman")]
    #[test_case(&[SECTION_PREFIX.as_slice(), &LITERAL_STATUS, &[0x03], b"103"].concat() ; "literal_name")]
    #[test_case(&[SECTION_PREFIX.as_slice(), &HUFFMAN_STATUS, &HUFFMAN_101].concat() ; "huffman_name")]
    fn a_response_body_starts_after_its_final_headers(informational: &[u8]) {
        let early = frame(HEADERS, informational);
        let last = frame(HEADERS, &OK);
        let message = frame(DATA, b"message");
        let stream = [
            early.clone(),
            last.clone(),
            frame(DATA, &[]),
            message.clone(),
        ]
        .concat();

        for chunk in CHUNKS {
            assert_eq!(
                passed(Scan::response(), &stream, chunk).unwrap(),
                [early.clone(), last.clone(), message.clone()].concat()
            );
        }
    }

    #[test_case(&OK, Some(false) ; "indexed_ok")]
    #[test_case(&EARLY_HINTS, Some(true) ; "indexed_early_hints")]
    #[test_case(&[SECTION_PREFIX.as_slice(), &[0xc0 | 0x3f, 0x00]].concat(), Some(true) ; "indexed_continue")]
    #[test_case(&[SECTION_PREFIX.as_slice(), &STATUS_NAME, &[0x03], b"200"].concat(), Some(false) ; "literal_ok")]
    #[test_case(&[SECTION_PREFIX.as_slice(), &STATUS_NAME, &HUFFMAN_200].concat(), Some(false) ; "huffman_ok")]
    #[test_case(&[SECTION_PREFIX.as_slice(), &LITERAL_STATUS, &[0x03], b"200"].concat(), Some(false) ; "literal_name_ok")]
    #[test_case(&[SECTION_PREFIX.as_slice(), &HUFFMAN_STATUS, &HUFFMAN_200].concat(), Some(false) ; "huffman_name_ok")]
    #[test_case(&[SECTION_PREFIX.as_slice(), &LITERAL_OTHER, &[0x03], b"103"].concat(), Some(false) ; "another_literal_name")]
    #[test_case(&[SECTION_PREFIX.as_slice(), &LITERAL_STATUS[..4]].concat(), None ; "literal_name_to_come")]
    #[test_case(&[SECTION_PREFIX.as_slice(), &[0xd1]].concat(), Some(false) ; "another_field")]
    #[test_case(&[0x01, 0x00, 0xd8], Some(false) ; "dynamic_table")]
    #[test_case(&[SECTION_PREFIX.as_slice(), &STATUS_NAME].concat(), None ; "value_to_come")]
    #[test_case(&SECTION_PREFIX, None ; "line_to_come")]
    fn the_status_is_read_from_the_first_field_line(section: &[u8], expected: Option<bool>) {
        assert_eq!(informational(section), expected);
    }

    #[test_case(Scan::request, &[frame(DATA, &[]), frame(HEADERS, &[0; 4])].concat() ; "before_headers")]
    #[test_case(Scan::request, &[frame(HEADERS, &[0; 4]), frame(HEADERS, &[0; 4]), frame(DATA, &[])].concat() ; "after_trailers")]
    #[test_case(Scan::unidirectional, &[CONTROL_STREAM, DATA, 0x00] ; "control_stream")]
    #[test_case(Scan::request, &[TWO_BYTE_START, WEBTRANSPORT_STREAM, 0x00, DATA, 0x00] ; "webtransport_stream")]
    fn an_empty_data_frame_outside_a_body_reaches_h3(scan: fn() -> Scan, stream: &[u8]) {
        for chunk in CHUNKS {
            assert_eq!(passed(scan(), stream, chunk).unwrap(), stream);
        }
    }

    #[test_case(Scan::request(), &[HEADERS] ; "frame_type_only")]
    #[test_case(Scan::request(), &[frame(HEADERS, &[0; 4]).as_slice(), &[DATA]].concat() ; "data_header_held_back")]
    #[test_case(Scan::request(), &[frame(HEADERS, &[0; 4]).as_slice(), &[DATA, 0x05, 0x01]].concat() ; "data_payload_cut_short")]
    #[test_case(Scan::unidirectional(), &[CONTROL_STREAM, GOAWAY, 0x02, 0x01] ; "control_frame_cut_short")]
    #[test_case(Scan::unidirectional(), &[CONTROL_STREAM, TWO_BYTE_START] ; "control_frame_type_cut_short")]
    fn a_stream_that_ends_inside_a_frame_is_refused(scan: Scan, stream: &[u8]) {
        assert_eq!(passed(scan, stream, 1), Err(FrameRefused::Truncated));
    }

    #[test_case(&[] ; "no_type")]
    #[test_case(&[TWO_BYTE_START] ; "two_byte_type_cut_short")]
    #[test_case(&[EIGHT_BYTE_START, 0x00, 0x00] ; "eight_byte_type_cut_short")]
    fn a_unidirectional_stream_that_ends_before_its_type_passes(stream: &[u8]) {
        assert_eq!(passed(Scan::unidirectional(), stream, 1).unwrap(), stream);
    }

    #[test_case(Scan::through(), &[DATA, 0x05, 0x01] ; "server_opened_stream")]
    #[test_case(Scan::request(), &[TWO_BYTE_START, WEBTRANSPORT_STREAM, 0x00, DATA, 0x05, 0x01] ; "webtransport_stream")]
    fn a_stream_past_what_needs_checking_ends_anywhere(scan: Scan, stream: &[u8]) {
        assert_eq!(passed(scan, stream, 1).unwrap(), stream);
    }

    #[test_case(&[CONTROL_STREAM, GOAWAY, 0x01, 0x04], true ; "goaway")]
    #[test_case(&[CONTROL_STREAM, GOAWAY, 0x01], false ; "goaway_to_come")]
    #[test_case(&[CONTROL_STREAM, MAX_PUSH_ID, 0x01, 0x04], false ; "another_frame")]
    fn a_control_stream_tells_its_goaway(stream: &[u8], goaway: bool) {
        let mut scan = Scan::unidirectional();
        scan.filter(Bytes::copy_from_slice(stream), LIMIT).unwrap();
        assert_eq!(scan.goaway, goaway);
    }

    #[test]
    fn a_goaway_is_read_as_one_integer() {
        let mut scan = Scan::unidirectional();
        scan.filter(Bytes::from_static(&[CONTROL_STREAM, GOAWAY, 0x02]), LIMIT)
            .unwrap();
        assert!(matches!(
            scan.state,
            State::Integers {
                frame_type: GOAWAY_FRAME,
                left: 2,
                ..
            }
        ));
    }
}
