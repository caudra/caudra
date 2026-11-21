//! The relay's half of the tunnel: challenge the device, check its signature, then open one
//! stream per routed client connection.

use std::{
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use quinn::Connection;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot},
    time::timeout,
};
use tokio_tungstenite::WebSocketStream;
use tokio_util::compat::FuturesAsyncReadCompatExt;

use crate::{
    ConnectError, Result,
    control::{CLOSE_DONE, Control, QuicControl},
    datagram::{DatagramStats, Datagrams, PacketReceiver, PacketSender},
    key::{PublicKey, random_token},
    mux::{self, Driver, StreamRequest},
    quic_tunnel,
    stream::TunnelStream,
    wire::{
        Auth, CHALLENGE_NONCE_BYTES, CONNECT_WIRE_VERSION, Challenge, HANDSHAKE_DEADLINE,
        Handshake, Ready, RefuseCode, Refused, StreamOpen, read_preamble, tunnel_message,
    },
};

pub use crate::mux::MAX_RELAY_STREAMS;

const BAD_SIGNATURE: &str = "device signature does not verify";
const UNSUPPORTED_VERSION: &str = "unsupported connect wire version";

/// A device that answered the challenge but is not admitted yet. The relay looks up the
/// public key registered for [`PendingDevice::device`], then admits or refuses it.
pub struct PendingDevice {
    control: Control,
    relay: String,
    nonce: String,
    auth: Auth,
}

/// Sends the challenge on an upgraded WebSocket and waits for the device's answer, within
/// [`HANDSHAKE_DEADLINE`].
pub async fn accept<S>(socket: WebSocketStream<S>, relay_host: &str) -> Result<PendingDevice>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    challenge(Control::WebSocket(Box::pin(socket)), relay_host).await
}

/// Accepts the control stream a device opens on a QUIC connection to the relay, configured
/// with [`crate::wire::QUIC_ALPN`] and the transport of [`quic_tunnel::transport_config`] for
/// [`quic_tunnel::TunnelSide::Relay`], then challenges it like [`accept`].
pub async fn accept_quic(connection: Connection, relay_host: &str) -> Result<PendingDevice> {
    let opened = timeout(HANDSHAKE_DEADLINE, async {
        let (send, mut recv) = connection.accept_bi().await?;
        let preamble = read_preamble(&mut recv).await;
        Ok::<_, ConnectError>((send, recv, preamble))
    })
    .await
    .map_err(|_| ConnectError::Timeout)
    .and_then(|opened| opened);
    let (send, recv, preamble) = match opened {
        Ok(opened) => opened,
        Err(error) => {
            connection.close(CLOSE_DONE, &[]);
            return Err(error);
        }
    };
    let mut control = Control::Quic(QuicControl {
        connection,
        send,
        recv,
    });
    if let Err(error) = preamble {
        return Err(refuse_version(&mut control, error).await);
    }
    challenge(control, relay_host).await
}

async fn challenge(mut control: Control, relay_host: &str) -> Result<PendingDevice> {
    let nonce = random_token::<CHALLENGE_NONCE_BYTES>()?;
    let challenge = Challenge {
        v: CONNECT_WIRE_VERSION,
        nonce: nonce.clone(),
        relay: relay_host.to_owned(),
    };
    let answer = timeout(HANDSHAKE_DEADLINE, async {
        control.send(&Handshake::Challenge(challenge)).await?;
        control.receive().await
    })
    .await
    .map_err(|_| ConnectError::Timeout)?;
    let auth = match answer {
        Ok(Handshake::Auth(auth)) => auth,
        Ok(_) => return Err(ConnectError::Protocol("expected the device's auth")),
        Err(error) => return Err(refuse_version(&mut control, error).await),
    };
    Ok(PendingDevice {
        control,
        relay: relay_host.to_owned(),
        nonce,
        auth,
    })
}

/// Tells a device of another wire version so before failing with `error`.
async fn refuse_version(control: &mut Control, error: ConnectError) -> ConnectError {
    if let ConnectError::Version(_) = error {
        let refused = Refused::new(RefuseCode::Version, UNSUPPORTED_VERSION);
        if let Err(failed) = control.finish(&Handshake::Refused(refused)).await {
            return failed;
        }
    }
    error
}

impl PendingDevice {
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
            self.control.send(&Handshake::Ready(ready)),
        )
        .await
        .map_err(|_| ConnectError::Timeout)??;
        let datagrams = Datagrams::new();
        let (opener, driver) = match self.control {
            Control::WebSocket(socket) => {
                let (requests, receiver) = mpsc::channel(MAX_RELAY_STREAMS);
                let driver =
                    mux::open_streams(socket, receiver, datagrams.inbound, datagrams.outbound);
                (Opener::Yamux(requests), driver)
            }
            Control::Quic(control) => {
                let connection = control.connection.clone();
                let driver =
                    quic_tunnel::relay_driver(control, datagrams.inbound, datagrams.outbound);
                (Opener::Quic(connection), driver)
            }
        };
        Ok(RelayTunnel {
            opener,
            permits: Arc::new(Semaphore::new(MAX_RELAY_STREAMS)),
            packets: datagrams.sender,
            received: Some(datagrams.receiver),
            stats: datagrams.stats,
            _driver: driver,
        })
    }

    pub async fn refuse(mut self, code: RefuseCode, reason: &str) -> Result<()> {
        self.control
            .finish(&Handshake::Refused(Refused::new(code, reason)))
            .await
    }
}

enum Opener {
    Yamux(mpsc::Sender<StreamRequest>),
    Quic(Connection),
}

/// An admitted device's tunnel. Dropping it closes the tunnel.
pub struct RelayTunnel {
    opener: Opener,
    permits: Arc<Semaphore>,
    packets: PacketSender,
    received: Option<PacketReceiver>,
    stats: Arc<DatagramStats>,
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
        let mut stream = match &self.opener {
            Opener::Yamux(requests) => {
                let (request, response) = oneshot::channel();
                requests
                    .send(request)
                    .await
                    .map_err(|_| ConnectError::Closed)?;
                TunnelStream::yamux(response.await.map_err(|_| ConnectError::Closed)??.compat())
            }
            Opener::Quic(connection) => {
                let (send, recv) = connection.open_bi().await?;
                TunnelStream::quic(send, recv)
            }
        };
        header.write_to(&mut stream).await?;
        Ok(RelayStream {
            stream,
            _permit: permit,
        })
    }

    /// Resolves once the tunnel is gone, the device finishing its frame stream among the
    /// reasons.
    pub async fn closed(&self) {
        match &self.opener {
            Opener::Yamux(requests) => requests.closed().await,
            Opener::Quic(connection) => {
                connection.closed().await;
            }
        }
    }

    /// Sends client packets to the device.
    pub fn packet_sender(&self) -> PacketSender {
        self.packets.clone()
    }

    /// The client packets the device sends; the first call takes them. Dropping the receiver
    /// ends the tunnel, which would otherwise lose every packet.
    pub fn take_packets(&mut self) -> Option<PacketReceiver> {
        self.received.take()
    }

    pub fn datagram_stats(&self) -> &DatagramStats {
        &self.stats
    }
}

impl Drop for RelayTunnel {
    fn drop(&mut self) {
        if let Opener::Quic(connection) = &self.opener {
            connection.close(CLOSE_DONE, &[]);
        }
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
