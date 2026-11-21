use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};

use quinn::{RecvStream, SendStream};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    time::timeout,
};
use tokio_util::compat::Compat;

use crate::{
    ConnectError, Result,
    wire::{HANDSHAKE_DEADLINE, StreamOpen},
};

pub(crate) type Opened = (StreamOpen, TunnelStream);

/// One client connection's bytes through a tunnel, a yamux stream on a WebSocket tunnel and a
/// bidirectional stream on a QUIC tunnel.
pub struct TunnelStream(Inner);

enum Inner {
    Yamux(Compat<yamux::Stream>),
    Quic { send: SendStream, recv: RecvStream },
}

impl TunnelStream {
    pub(crate) fn yamux(stream: Compat<yamux::Stream>) -> Self {
        Self(Inner::Yamux(stream))
    }

    pub(crate) fn quic(send: SendStream, recv: RecvStream) -> Self {
        Self(Inner::Quic { send, recv })
    }
}

/// Reads the [`StreamOpen`] header the relay starts every stream with.
pub(crate) async fn read_header(mut stream: TunnelStream) -> Result<Opened> {
    let open = timeout(HANDSHAKE_DEADLINE, StreamOpen::read_from(&mut stream))
        .await
        .map_err(|_| ConnectError::Timeout)??;
    Ok((open, stream))
}

impl AsyncRead for TunnelStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match &mut self.0 {
            Inner::Yamux(stream) => Pin::new(stream).poll_read(cx, buf),
            Inner::Quic { recv, .. } => Pin::new(recv).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for TunnelStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        match &mut self.0 {
            Inner::Yamux(stream) => Pin::new(stream).poll_write(cx, data),
            Inner::Quic { send, .. } => AsyncWrite::poll_write(Pin::new(send), cx, data),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.0 {
            Inner::Yamux(stream) => Pin::new(stream).poll_flush(cx),
            Inner::Quic { send, .. } => Pin::new(send).poll_flush(cx),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.0 {
            Inner::Yamux(stream) => Pin::new(stream).poll_shutdown(cx),
            Inner::Quic { send, .. } => Pin::new(send).poll_shutdown(cx),
        }
    }
}
