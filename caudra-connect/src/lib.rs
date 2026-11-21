pub mod api;
pub mod client;
pub mod client_hello;
mod control;
pub mod datagram;
pub mod key;
pub mod label;
pub mod location;
mod mux;
pub mod quic;
pub mod quic_tunnel;
pub mod relay_side;
pub mod signing;
mod stream;
#[cfg(debug_assertions)]
pub mod testing;
pub mod virtual_socket;
pub mod wire;
pub mod work;

use std::io;

use thiserror::Error;
use tokio_tungstenite::tungstenite::Error as WebSocketError;

use crate::{
    api::{ErrorBody, ErrorCode, SuspensionReason},
    quic::QuicError,
    wire::{CONNECT_WIRE_VERSION, FrameError, RefuseCode},
};

pub use client::{RelayClient, Tunnel, TunnelStream};
pub use control::{CLOSE_DONE, CLOSE_PROTOCOL, CLOSE_REFUSED};
pub use datagram::{DatagramStats, PacketReceiver, PacketSender};
pub use key::{DeviceKey, PublicKey};
pub use relay_side::{PendingDevice, RelayStream, RelayTunnel};
pub use signing::{RequestParts, SignedHeaders, Verifier, VerifyError};

pub type Result<T, E = ConnectError> = std::result::Result<T, E>;

#[derive(Debug, Error)]
pub enum ConnectError {
    #[error("connect I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("connect WebSocket failed: {0}")]
    WebSocket(#[from] Box<WebSocketError>),
    #[error("tunnel multiplexer failed: {0}")]
    Mux(#[from] yamux::ConnectionError),
    #[error("QUIC tunnel failed: {0}")]
    Quic(#[from] quinn::ConnectionError),
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error(transparent)]
    QuicPacket(#[from] QuicError),
    #[error("relay request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("relay answered {status} ({code:?}): {message}")]
    Api {
        status: u16,
        code: ErrorCode,
        message: String,
    },
    /// The relay answered [`ErrorCode::Suspended`]: the device must stop and not register again.
    #[error("relay suspended the device ({reason:?}), contact {contact}: {message}")]
    Suspended {
        reason: SuspensionReason,
        contact: String,
        message: String,
    },
    #[error("relay asked for {0} bits of work, more than this build solves")]
    TooMuchWork(u8),
    #[error("invalid connect JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("relay URL {0}")]
    RelayUrl(&'static str),
    #[error("connect protocol violation: {0}")]
    Protocol(&'static str),
    #[error("peer speaks connect wire version {0}, this build speaks {CONNECT_WIRE_VERSION}")]
    Version(u16),
    #[error("connect message exceeds its {limit} byte limit")]
    Oversized { limit: usize },
    #[error("relay refused the tunnel ({code:?}): {reason}")]
    Refused { code: RefuseCode, reason: String },
    #[error("device key is invalid")]
    Key,
    #[error("device signature does not verify")]
    Signature,
    #[error("tunnel has too many open streams")]
    Overloaded,
    #[error("connect handshake timed out")]
    Timeout,
    #[error("tunnel closed")]
    Closed,
    #[error("the relay predates secret-label addresses, and its operator must upgrade it")]
    RelayTooOld,
}

impl ConnectError {
    /// The error the relay answered with `status` and `body`, which is an [`ErrorBody`], or
    /// plain text from something in front of the relay. A suspension becomes
    /// [`ConnectError::Suspended`].
    pub fn api(status: u16, body: &[u8]) -> Self {
        let (code, message) = match serde_json::from_slice::<ErrorBody>(body) {
            Ok(ErrorBody {
                code: ErrorCode::Suspended,
                message,
                reason,
                contact,
            }) => {
                return Self::Suspended {
                    reason: reason.unwrap_or(SuspensionReason::Other),
                    contact: contact.unwrap_or_default(),
                    message,
                };
            }
            Ok(body) => (body.code, body.message),
            Err(_) => (
                ErrorCode::Other,
                String::from_utf8_lossy(body).trim().to_owned(),
            ),
        };
        Self::Api {
            status,
            code,
            message,
        }
    }
}

/// A refused WebSocket upgrade becomes [`ConnectError::Api`], so callers read its code.
impl From<WebSocketError> for ConnectError {
    fn from(error: WebSocketError) -> Self {
        match error {
            WebSocketError::Http(response) => Self::api(
                response.status().as_u16(),
                response.body().as_deref().unwrap_or_default(),
            ),
            error => Self::WebSocket(Box::new(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use crate::{
        ConnectError,
        api::{ErrorCode, SuspensionReason},
    };

    const STATUS: u16 = 409;
    const GONE: u16 = 410;
    const CONTACT: &str = "abuse@caudra.ai";
    const MESSAGE: &str = "a certificate order is already pending";

    #[test_case(br#"{"code":"order_pending","message":"a certificate order is already pending"}"#, ErrorCode::OrderPending ; "error_body")]
    #[test_case(b" a certificate order is already pending\n", ErrorCode::Other ; "plain_text")]
    fn api_error_reads_the_code_and_message(body: &[u8], code: ErrorCode) {
        let ConnectError::Api {
            status,
            code: read,
            message,
        } = ConnectError::api(STATUS, body)
        else {
            panic!("expected an API error");
        };
        assert_eq!((status, read, message.as_str()), (STATUS, code, MESSAGE));
    }

    #[test]
    fn suspension_becomes_its_own_error() {
        let error = ConnectError::api(
            GONE,
            br#"{"code":"suspended","message":"phishing","reason":"phishing","contact":"abuse@caudra.ai"}"#,
        );
        let ConnectError::Suspended {
            reason, contact, ..
        } = error
        else {
            panic!("expected a suspension");
        };
        assert_eq!(
            (reason, contact.as_str()),
            (SuspensionReason::Phishing, CONTACT)
        );
    }
}
