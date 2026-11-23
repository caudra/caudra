//! WebSockets over HTTP/3 for the mobile app: a socket to a connect host
//! opens as an extended `CONNECT` (RFC 9220) on the QUIC connection the
//! app's sockets to that host share, and speaks WebSocket frames on that
//! stream, masked as a client's are. Kotlin and Swift reach it through
//! UniFFI.
//!
//! An opening ends one of three ways, told by the first event:
//! - `Opened`: the socket carries messages until `Closed`.
//! - `Unanswered`: the opening never went out, so the app opens a platform
//!   WebSocket instead. Nothing follows.
//! - `Closed` without `Opened`: the server answered and refused the
//!   opening, or the app closed the socket while it opened. The opening may
//!   have spent its ticket, so the app must not open it again elsewhere.

mod dialer;
mod pool;
mod punch;
mod socket;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use thiserror::Error;
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio_tungstenite::tungstenite::Message;

pub use self::dialer::{Dialer, Timing, public_roots};
pub use self::punch::PunchError;
use self::socket::{Backlog, Command, Opening, closing_frame, run};

uniffi::setup_scaffolding!();

/// The most payload bytes a socket holds of what the app sent and the
/// server has not yet taken: messages sent before it opened, and those
/// still on their way out.
pub const MAX_BUFFERED: u64 = 4 * 1024 * 1024;
/// The most messages a socket holds of those, however small.
pub const MAX_QUEUED_MESSAGES: u64 = 4096;
/// What [`SocketError::Url`] names for a candidate that is no socket
/// address.
const CANDIDATE_PART: &str = "candidate";

/// What a socket tells its listener, in order: `Opened`, `Unanswered`, or
/// `Closed` first, as the crate's documentation says, then messages, then
/// `Closed` once, unless it was `Unanswered`.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum SocketEvent {
    /// The server took the opening, with the subprotocol it chose, if any,
    /// over a connection `direct` past the relay or through it.
    Opened {
        protocol: String,
        direct: bool,
    },
    /// The opening never went out, as `unreached` says, so a platform
    /// WebSocket may carry the socket instead.
    Unanswered {
        unreached: Unreached,
        reason: String,
    },
    Text {
        text: String,
    },
    Binary {
        data: Vec<u8>,
    },
    /// The socket ended. `clean` once both sides sent their close frames;
    /// otherwise `code` is 1006, as a WebSocket's is.
    Closed {
        code: u16,
        reason: String,
        clean: bool,
    },
}

/// Why an opening never went out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Unreached {
    /// The host's name resolves to no address.
    Name,
    /// The server's certificate failed verification.
    Certificate,
    /// The QUIC connection or its HTTP/3 session failed to start.
    Connection,
    /// The server's HTTP/3 SETTINGS do not enable WebSockets over HTTP/3.
    NoExtendedConnect,
    /// The opening did not go out in time.
    TimedOut,
}

/// Hears what a socket tells. Every call comes on one of the library's
/// runtime threads, which carry every socket's traffic, so the platform
/// must hand each event off to its own thread and return at once.
#[uniffi::export(callback_interface)]
pub trait SocketListener: Send + Sync {
    fn on_event(&self, event: SocketEvent);
}

#[derive(Debug, Clone, PartialEq, Eq, Error, uniffi::Error)]
pub enum SocketError {
    /// The URL is not a `wss:` URL with a host and without a fragment.
    #[error("the url {part} cannot open a socket")]
    Url { part: String },
    #[error("the field {name} cannot go in an opening")]
    Field { name: String },
    /// The subprotocol at `index` is not a token, or is offered twice.
    #[error("protocol {index} cannot be offered")]
    Protocol { index: u32 },
    #[error("the close code {code} is neither 1000 nor in 3000 to 4999")]
    CloseCode { code: u16 },
    #[error("the close reason is longer than 123 bytes")]
    CloseReason,
    /// The message would take the socket past [`MAX_BUFFERED`] bytes or
    /// [`MAX_QUEUED_MESSAGES`] messages. The socket carries on, and takes
    /// it once it holds less.
    #[error("the socket already holds {messages} messages of {buffered} bytes it has not sent")]
    Backlogged { buffered: u64, messages: u64 },
    /// Sockets over HTTP/3 cannot start in this process, so the app opens
    /// a platform WebSocket instead.
    #[error("sockets over HTTP/3 cannot start: {reason}")]
    Unavailable { reason: String },
}

impl SocketError {
    fn unavailable(error: impl ToString) -> Self {
        Self::Unavailable {
            reason: error.to_string(),
        }
    }
}

/// How a punch round ended.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum Punched {
    /// A punch of the server's came from `address`, and a connection opened
    /// there, which later sockets to the host share.
    Through { address: String },
    /// The round ended without one.
    Missed,
    /// The round never ran, as `reason` says.
    Failed { reason: String },
}

/// Hears how a punch round ended, once, on one of the library's runtime
/// threads, so the platform must hand it off and return at once.
#[uniffi::export(callback_interface)]
pub trait PunchListener: Send + Sync {
    fn on_punched(&self, punched: Punched);
}

/// Tells the app's sockets that the device's network changed, so their
/// connections move to a new UDP socket on the network now in use, and
/// later sockets dial through the relay again.
#[uniffi::export]
pub fn network_changed() -> Result<(), SocketError> {
    Dialer::public()?.network_changed()
}

/// Asks the server at `url`, an `https:` URL on a connect host, for a punch
/// round over the QUIC connection the app's sockets to that host share,
/// with `headers`, and punches toward the candidates it offers. Once a
/// punch got through, it opens a connection through the hole, which later
/// sockets to the host share, and the round got through only once that
/// connection opened. `listener` hears how the round ended.
#[uniffi::export]
pub fn punch(
    url: String,
    headers: HashMap<String, String>,
    listener: Box<dyn PunchListener>,
) -> Result<(), SocketError> {
    let dialer = Dialer::public()?;
    dialer.runtime().clone().spawn(async move {
        let punched = match dialer.punch(&url, &headers).await {
            Ok(Some(address)) => Punched::Through {
                address: address.to_string(),
            },
            Ok(None) => Punched::Missed,
            Err(error) => Punched::Failed {
                reason: error.to_string(),
            },
        };
        listener.on_punched(punched);
    });
    Ok(())
}

/// Opens later sockets to `host` at `port` at `candidates`, addresses a
/// punch got through to, before the addresses the name resolves to, until
/// the network changes. No candidates opens them through the relay again.
#[uniffi::export]
pub fn prefer(host: String, port: u16, candidates: Vec<String>) -> Result<(), SocketError> {
    Dialer::public()?.prefer(&host, port, parsed_candidates(&candidates)?);
    Ok(())
}

/// Opens later sockets to `host` at `port` only at `candidates`, addresses
/// on the device's tailnet or local network, until the network changes. An
/// opening that fails there is unanswered, never sent through the relay. No
/// candidates unpins them, and leaves a hole a punch opened.
#[uniffi::export]
pub fn pin(host: String, port: u16, candidates: Vec<String>) -> Result<(), SocketError> {
    Dialer::public()?.pin(&host, port, parsed_candidates(&candidates)?);
    Ok(())
}

fn parsed_candidates(candidates: &[String]) -> Result<Vec<SocketAddr>, SocketError> {
    candidates
        .iter()
        .map(|candidate| candidate.parse::<SocketAddr>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| SocketError::Url {
            part: CANDIDATE_PART.to_owned(),
        })
}

/// [`MAX_BUFFERED`], for the platform.
#[uniffi::export]
pub fn max_buffered() -> u64 {
    MAX_BUFFERED
}

/// [`MAX_QUEUED_MESSAGES`], for the platform.
#[uniffi::export]
pub fn max_queued_messages() -> u64 {
    MAX_QUEUED_MESSAGES
}

/// A WebSocket over HTTP/3. Sending before it opened holds the messages
/// until it does; closing before it opened ends it unclean.
#[derive(uniffi::Object)]
pub struct QuicSocket {
    commands: UnboundedSender<Command>,
    backlog: Arc<Backlog>,
}

#[uniffi::export]
impl QuicSocket {
    /// Opens a socket to `url`, a `wss:` URL, offering `protocols` and
    /// sending `headers` with the opening, which carries the URL's origin
    /// as `Origin` unless `headers` name one.
    #[uniffi::constructor]
    pub fn open(
        url: String,
        protocols: Vec<String>,
        headers: HashMap<String, String>,
        listener: Box<dyn SocketListener>,
    ) -> Result<Arc<Self>, SocketError> {
        Self::open_with(&Dialer::public()?, &url, protocols, &headers, listener)
    }

    pub fn send_text(&self, text: String) -> Result<(), SocketError> {
        self.send(Message::text(text))
    }

    pub fn send_binary(&self, data: Vec<u8>) -> Result<(), SocketError> {
        self.send(Message::binary(data))
    }

    /// The payload bytes of the messages sent that this side still holds,
    /// queued or on their way into the connection, as a WebSocket's
    /// `bufferedAmount`. What the connection took counts no more.
    pub fn buffered_amount(&self) -> u64 {
        self.backlog.bytes()
    }

    /// Closes the socket with `code` and `reason`, as a WebSocket's `close`
    /// does, and refuses what it refuses. Named apart from the `close` the
    /// bindings give every object, which frees it.
    pub fn close_with(&self, code: Option<u16>, reason: String) -> Result<(), SocketError> {
        let frame = closing_frame(code, reason)?;
        let _ = self.commands.send(Command::Close(frame));
        Ok(())
    }
}

impl QuicSocket {
    /// [`QuicSocket::open`] through `dialer`.
    pub fn open_with(
        dialer: &Dialer,
        url: &str,
        protocols: Vec<String>,
        headers: &HashMap<String, String>,
        listener: Box<dyn SocketListener>,
    ) -> Result<Arc<Self>, SocketError> {
        let opening = Opening::new(url, protocols, headers)?;
        let (commands, received) = mpsc::unbounded_channel();
        let backlog = Arc::new(Backlog::default());
        dialer.runtime().spawn(run(
            dialer.clone(),
            opening,
            received,
            Arc::clone(&backlog),
            listener,
        ));
        Ok(Arc::new(Self { commands, backlog }))
    }

    fn send(&self, message: Message) -> Result<(), SocketError> {
        let length = message.len() as u64;
        self.backlog.queue(length)?;
        if self.commands.send(Command::Send(message)).is_err() {
            self.backlog.written(length);
        }
        Ok(())
    }
}
