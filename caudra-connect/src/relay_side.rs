//! The relay's half of the tunnel: challenge the device, check its signature, then open one
//! stream per routed client connection.

use std::{
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot},
    time::timeout,
};
use tokio_tungstenite::WebSocketStream;
use tokio_util::compat::FuturesAsyncReadCompatExt;

use crate::{
    ConnectError, Result,
    key::{PublicKey, random_token},
    mux::{self, Driver, StreamRequest, TunnelStream},
    wire::{
        Auth, CHALLENGE_NONCE_BYTES, CONNECT_WIRE_VERSION, Challenge, HANDSHAKE_DEADLINE,
        Handshake, Ready, RefuseCode, Refused, StreamOpen, receive, send, tunnel_message,
    },
};

pub use crate::mux::MAX_RELAY_STREAMS;

const BAD_SIGNATURE: &str = "device signature does not verify";
const UNSUPPORTED_VERSION: &str = "unsupported connect wire version";

/// A device that answered the challenge but is not admitted yet. The relay looks up the
/// public key registered for [`PendingDevice::device`], then admits or refuses it.
pub struct PendingDevice<S> {
    socket: WebSocketStream<S>,
    relay: String,
    nonce: String,
    auth: Auth,
}

/// Sends the challenge and waits for the device's answer, within [`HANDSHAKE_DEADLINE`].
pub async fn accept<S>(mut socket: WebSocketStream<S>, relay_host: &str) -> Result<PendingDevice<S>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let nonce = random_token::<CHALLENGE_NONCE_BYTES>()?;
    let challenge = Challenge {
        v: CONNECT_WIRE_VERSION,
        nonce: nonce.clone(),
        relay: relay_host.to_owned(),
    };
    let answer = timeout(HANDSHAKE_DEADLINE, async {
        send(&mut socket, &Handshake::Challenge(challenge)).await?;
        receive(&mut socket).await
    })
    .await
    .map_err(|_| ConnectError::Timeout)?;
    let auth = match answer {
        Ok(Handshake::Auth(auth)) => auth,
        Ok(_) => return Err(ConnectError::Protocol("expected the device's auth")),
        Err(ConnectError::Version(version)) => {
            let refused = Refused::new(RefuseCode::Version, UNSUPPORTED_VERSION);
            finish_refusal(&mut socket, refused).await?;
            return Err(ConnectError::Version(version));
        }
        Err(error) => return Err(error),
    };
    Ok(PendingDevice {
        socket,
        relay: relay_host.to_owned(),
        nonce,
        auth,
    })
}

impl<S> PendingDevice<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    pub fn device(&self) -> &str {
        &self.auth.device
    }

    /// Admits the device if `public_key` is its key and signed the challenge; refuses it with
    /// [`RefuseCode::Unauthorized`] otherwise.
    pub async fn admit(mut self, public_key: &PublicKey, ready: Ready) -> Result<RelayTunnel> {
        let message = tunnel_message(&self.relay, &self.nonce);
        let verified = public_key.device_id() == self.auth.device
            && public_key
                .verify(message.as_bytes(), &self.auth.signature)
                .is_ok();
        if !verified {
            self.refuse(RefuseCode::Unauthorized, BAD_SIGNATURE).await?;
            return Err(ConnectError::Signature);
        }
        timeout(
            HANDSHAKE_DEADLINE,
            send(&mut self.socket, &Handshake::Ready(ready)),
        )
        .await
        .map_err(|_| ConnectError::Timeout)??;
        let (requests, receiver) = mpsc::channel(MAX_RELAY_STREAMS);
        Ok(RelayTunnel {
            requests,
            permits: Arc::new(Semaphore::new(MAX_RELAY_STREAMS)),
            _driver: mux::open_streams(self.socket, receiver),
        })
    }

    pub async fn refuse(mut self, code: RefuseCode, reason: &str) -> Result<()> {
        finish_refusal(&mut self.socket, Refused::new(code, reason)).await
    }
}

async fn finish_refusal<S>(socket: &mut WebSocketStream<S>, refused: Refused) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    timeout(HANDSHAKE_DEADLINE, async {
        send(socket, &Handshake::Refused(refused)).await?;
        socket.close(None).await?;
        Ok(())
    })
    .await
    .map_err(|_| ConnectError::Timeout)?
}

/// An admitted device's tunnel. Dropping it closes the tunnel.
pub struct RelayTunnel {
    requests: mpsc::Sender<StreamRequest>,
    permits: Arc<Semaphore>,
    _driver: Driver,
}

impl RelayTunnel {
    /// Opens a stream to the device and writes `header`; the caller then replays the peeked
    /// ClientHello and copies bytes both ways.
    pub async fn open(&self, header: &StreamOpen) -> Result<RelayStream> {
        let permit = self
            .permits
            .clone()
            .try_acquire_owned()
            .map_err(|_| ConnectError::Overloaded)?;
        let (request, response) = oneshot::channel();
        self.requests
            .send(request)
            .await
            .map_err(|_| ConnectError::Closed)?;
        let mut stream = response.await.map_err(|_| ConnectError::Closed)??.compat();
        header.write_to(&mut stream).await?;
        Ok(RelayStream {
            stream,
            _permit: permit,
        })
    }

    /// Resolves once the tunnel is gone.
    pub async fn closed(&self) {
        self.requests.closed().await;
    }
}

/// A stream to the device that holds one of its [`MAX_RELAY_STREAMS`] slots until dropped.
pub struct RelayStream {
    stream: TunnelStream,
    _permit: OwnedSemaphorePermit,
}

impl AsyncRead for RelayStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for RelayStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
