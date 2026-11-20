//! The channel a tunnel handshake runs on: WebSocket messages, or length-prefixed JSON on the
//! control stream a device opens on a QUIC tunnel.

use std::pin::Pin;

use futures::{Sink, SinkExt, Stream};
use quinn::{Connection, RecvStream, SendStream, VarInt};
use tokio::{io::AsyncWriteExt, time::timeout};
use tokio_tungstenite::tungstenite::{Error as WebSocketError, Message};

use crate::{
    ConnectError, Result,
    wire::{HANDSHAKE_DEADLINE, Handshake, receive, receive_framed, send, send_framed},
};

/// The application error code a QUIC tunnel closes with when one side ends it normally.
pub const CLOSE_DONE: VarInt = VarInt::from_u32(0);
/// The application error code a QUIC tunnel closes with when the peer broke the protocol.
pub const CLOSE_PROTOCOL: VarInt = VarInt::from_u32(1);
/// The application error code a relay closes a refused QUIC tunnel with.
pub const CLOSE_REFUSED: VarInt = VarInt::from_u32(2);
const REFUSED_REASON: &[u8] = b"refused";

pub(crate) trait WebSocket:
    Sink<Message, Error = WebSocketError> + Stream<Item = Result<Message, WebSocketError>> + Send
{
}

impl<T> WebSocket for T where
    T: Sink<Message, Error = WebSocketError>
        + Stream<Item = Result<Message, WebSocketError>>
        + Send
{
}

pub(crate) type BoxedWebSocket = Pin<Box<dyn WebSocket>>;

pub(crate) struct QuicControl {
    pub(crate) connection: Connection,
    pub(crate) send: SendStream,
    pub(crate) recv: RecvStream,
}

pub(crate) enum Control {
    WebSocket(BoxedWebSocket),
    Quic(QuicControl),
}

impl Control {
    pub(crate) async fn send(&mut self, message: &Handshake) -> Result<()> {
        match self {
            Self::WebSocket(socket) => send(socket, message).await,
            Self::Quic(control) => send_framed(&mut control.send, message).await,
        }
    }

    pub(crate) async fn receive(&mut self) -> Result<Handshake> {
        match self {
            Self::WebSocket(socket) => receive(socket).await,
            Self::Quic(control) => receive_framed(&mut control.recv).await,
        }
    }

    /// Sends a last message, then closes once the peer has it or [`HANDSHAKE_DEADLINE`]
    /// passes.
    pub(crate) async fn finish(&mut self, message: &Handshake) -> Result<()> {
        let finished = timeout(HANDSHAKE_DEADLINE, async {
            self.send(message).await?;
            match self {
                Self::WebSocket(socket) => socket.close().await?,
                Self::Quic(control) => {
                    control.send.shutdown().await?;
                    let _ = control.send.stopped().await;
                }
            }
            Ok(())
        })
        .await
        .map_err(|_| ConnectError::Timeout)
        .and_then(|finished| finished);
        if let Self::Quic(control) = self {
            control.connection.close(CLOSE_REFUSED, REFUSED_REASON);
        }
        finished
    }
}
