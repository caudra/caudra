//! A quinn socket that is no UDP socket of its own: its owner feeds it the datagrams that
//! arrive for it, and a [`DatagramSink`] carries what quinn sends. The relay runs its own QUIC
//! endpoint on one behind the UDP demultiplexer it shares with client traffic; serve can run
//! its endpoint on one whose sink is the tunnel's [`PacketSender`].

use std::{
    fmt,
    io::{self, IoSliceMut},
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
};

use bytes::Bytes;
use quinn::{
    AsyncUdpSocket, UdpPoller,
    udp::{RecvMeta, Transmit},
};
use tokio::sync::mpsc;
use tracing::debug;

use crate::{datagram::PacketSender, wire::Packet};

/// Datagrams a [`VirtualSocket`] queues for quinn before it drops the newest.
pub const VIRTUAL_QUEUE: usize = 1024;

type Datagram = (SocketAddr, Bytes);

/// Where a [`VirtualSocket`] sends: one datagram at a time, never fragmented, so quinn may
/// discover the path MTU.
pub trait DatagramSink: Send + Sync + fmt::Debug + 'static {
    /// Sends `datagram` to `destination`, or fails with [`io::ErrorKind::WouldBlock`] until
    /// [`DatagramSink::poll_writable`] is ready.
    fn try_send_to(&self, datagram: &[u8], destination: SocketAddr) -> io::Result<()>;

    fn poll_writable(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>>;
}

/// Sends quinn's datagrams through the tunnel, dropping the newest while it is full.
impl DatagramSink for PacketSender {
    fn try_send_to(&self, datagram: &[u8], destination: SocketAddr) -> io::Result<()> {
        let packet = Packet {
            client: destination,
            payload: Bytes::copy_from_slice(datagram),
        };
        self.send(&packet).map_err(io::Error::other)
    }

    fn poll_writable(&self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Hands a [`VirtualSocket`] the datagrams that arrive for it. Cloning it is cheap.
#[derive(Debug, Clone)]
pub struct VirtualFeed(mpsc::Sender<Datagram>);

impl VirtualFeed {
    /// Queues a datagram from `from` for quinn: false when the queue was full and dropped it,
    /// or the socket is gone.
    pub fn feed(&self, from: SocketAddr, datagram: Bytes) -> bool {
        self.0.try_send((from, datagram)).is_ok()
    }
}

pub struct VirtualSocket<S> {
    local: SocketAddr,
    sink: S,
    inbox: Mutex<mpsc::Receiver<Datagram>>,
    dropped: AtomicU64,
}

/// A socket that claims `local` as its address and sends through `sink`, and the feed for the
/// datagrams it receives. Pass the socket to `quinn::Endpoint::new_with_abstract_socket`.
pub fn virtual_socket<S: DatagramSink>(
    local: SocketAddr,
    sink: S,
) -> (Arc<VirtualSocket<S>>, VirtualFeed) {
    let (feed, inbox) = mpsc::channel(VIRTUAL_QUEUE);
    let socket = VirtualSocket {
        local,
        sink,
        inbox: Mutex::new(inbox),
        dropped: AtomicU64::new(0),
    };
    (Arc::new(socket), VirtualFeed(feed))
}

impl<S> VirtualSocket<S> {
    /// Datagrams the sink failed to send for any reason but a full queue. Only the first is
    /// logged.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl<S> fmt::Debug for VirtualSocket<S> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "VirtualSocket({})", self.local)
    }
}

struct Writable<S>(Arc<VirtualSocket<S>>);

impl<S> fmt::Debug for Writable<S> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Writable({})", self.0.local)
    }
}

impl<S: DatagramSink> UdpPoller for Writable<S> {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.0.sink.poll_writable(cx)
    }
}

impl<S: DatagramSink> AsyncUdpSocket for VirtualSocket<S> {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(Writable(self))
    }

    /// Splits a segmented transmit into its datagrams. Only a first datagram the sink cannot
    /// take yet fails, with [`io::ErrorKind::WouldBlock`], so quinn sends the transmit again
    /// later. Any other failure drops the datagram and counts it, as a UDP socket loses one:
    /// quinn would end the connection on any other error.
    fn try_send(&self, transmit: &Transmit<'_>) -> io::Result<()> {
        let segment = transmit
            .segment_size
            .unwrap_or(transmit.contents.len())
            .max(1);
        for (index, datagram) in transmit.contents.chunks(segment).enumerate() {
            match self.sink.try_send_to(datagram, transmit.destination) {
                Ok(()) => {}
                Err(error) if index == 0 && error.kind() == io::ErrorKind::WouldBlock => {
                    return Err(error);
                }
                Err(error) => {
                    if self.dropped.fetch_add(1, Ordering::Relaxed) == 0 {
                        debug!(%error, local = %self.local, "a virtual socket dropped a datagram");
                    }
                }
            }
        }
        Ok(())
    }

    /// Fills as many buffers as datagrams are queued. A datagram longer than its buffer is cut
    /// short, as a UDP socket cuts it. Pending once the feed is gone, so quinn keeps its
    /// connections until they time out.
    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        buffers: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut inbox = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        let mut received = 0;
        for (buffer, meta) in buffers.iter_mut().zip(meta.iter_mut()) {
            let (from, datagram) = match received {
                0 => match inbox.poll_recv(cx) {
                    Poll::Ready(Some(next)) => next,
                    Poll::Ready(None) | Poll::Pending => return Poll::Pending,
                },
                _ => match inbox.try_recv() {
                    Ok(next) => next,
                    Err(_) => break,
                },
            };
            let length = datagram.len().min(buffer.len());
            buffer[..length].copy_from_slice(&datagram[..length]);
            *meta = RecvMeta {
                addr: from,
                len: length,
                stride: length,
                ..RecvMeta::default()
            };
            received += 1;
        }
        Poll::Ready(Ok(received))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.local)
    }

    fn may_fragment(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{self, ErrorKind},
        net::{Ipv4Addr, SocketAddr},
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        task::{Context, Poll},
    };

    use bytes::Bytes;
    use quinn::{
        ClientConfig, Endpoint, EndpointConfig, ServerConfig, TokioRuntime,
        crypto::rustls::{QuicClientConfig, QuicServerConfig},
    };
    use rustls::{
        RootCertStore,
        crypto::ring::default_provider,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
        version::TLS13,
    };
    use test_case::test_case;
    use tokio::sync::mpsc;

    use super::{DatagramSink, VirtualFeed, virtual_socket};
    use crate::testing::within;

    const HOST: &str = "virtual.test";
    const SERVER_PORT: u16 = 443;
    const CLIENT_PORT: u16 = 50_000;
    const ECHO: &[u8] = b"over a virtual socket";
    const SEGMENT: usize = 3;
    const SEGMENTED: &[u8] = b"abcdefgh";
    const THREE_SEGMENTS: &[u8] = b"abcdefghi";

    /// Hands every datagram to the peer's feed, as a wire between two virtual sockets.
    #[derive(Debug)]
    struct Wire {
        from: SocketAddr,
        peer: Mutex<Option<VirtualFeed>>,
    }

    impl DatagramSink for Arc<Wire> {
        fn try_send_to(&self, datagram: &[u8], _: SocketAddr) -> io::Result<()> {
            if let Some(peer) = self.peer.lock().unwrap().as_ref() {
                peer.feed(self.from, Bytes::copy_from_slice(datagram));
            }
            Ok(())
        }

        fn poll_writable(&self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[derive(Debug)]
    struct Recorder(mpsc::UnboundedSender<Vec<u8>>);

    impl DatagramSink for Recorder {
        fn try_send_to(&self, datagram: &[u8], _: SocketAddr) -> io::Result<()> {
            let _ = self.0.send(datagram.to_vec());
            Ok(())
        }

        fn poll_writable(&self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// Takes the first `takes` datagrams, then fails every later one with `kind`.
    #[derive(Debug)]
    struct Failing {
        takes: usize,
        kind: ErrorKind,
        calls: AtomicUsize,
    }

    impl DatagramSink for Failing {
        fn try_send_to(&self, _: &[u8], _: SocketAddr) -> io::Result<()> {
            match self.calls.fetch_add(1, Ordering::Relaxed) < self.takes {
                true => Ok(()),
                false => Err(self.kind.into()),
            }
        }

        fn poll_writable(&self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    fn wire(from: SocketAddr) -> Arc<Wire> {
        Arc::new(Wire {
            from,
            peer: Mutex::new(None),
        })
    }

    #[test]
    fn a_segmented_transmit_leaves_as_one_datagram_per_segment() {
        let (sent, mut recorded) = mpsc::unbounded_channel();
        let local = SocketAddr::from((Ipv4Addr::LOCALHOST, SERVER_PORT));
        let (socket, _feed) = virtual_socket(local, Recorder(sent));
        let transmit = quinn::udp::Transmit {
            destination: local,
            ecn: None,
            contents: SEGMENTED,
            segment_size: Some(SEGMENT),
            src_ip: None,
        };
        quinn::AsyncUdpSocket::try_send(socket.as_ref(), &transmit).unwrap();
        let mut datagrams = Vec::new();
        while let Ok(datagram) = recorded.try_recv() {
            datagrams.push(datagram);
        }
        let expected: Vec<Vec<u8>> = SEGMENTED.chunks(SEGMENT).map(<[u8]>::to_vec).collect();
        assert_eq!(datagrams, expected);
    }

    #[test_case(0, ErrorKind::WouldBlock, Some(ErrorKind::WouldBlock), 0 ; "full_before_the_first")]
    #[test_case(1, ErrorKind::WouldBlock, None, 2 ; "full_after_the_first")]
    #[test_case(0, ErrorKind::ConnectionRefused, None, 3 ; "failing_from_the_first")]
    #[test_case(2, ErrorKind::BrokenPipe, None, 1 ; "failing_after_two")]
    fn only_a_sink_full_from_the_first_datagram_fails_a_transmit(
        takes: usize,
        kind: ErrorKind,
        failed: Option<ErrorKind>,
        dropped: u64,
    ) {
        let local = SocketAddr::from((Ipv4Addr::LOCALHOST, SERVER_PORT));
        let sink = Failing {
            takes,
            kind,
            calls: AtomicUsize::new(0),
        };
        let (socket, _feed) = virtual_socket(local, sink);
        let transmit = quinn::udp::Transmit {
            destination: local,
            ecn: None,
            contents: THREE_SEGMENTS,
            segment_size: Some(SEGMENT),
            src_ip: None,
        };

        let sent = quinn::AsyncUdpSocket::try_send(socket.as_ref(), &transmit);

        assert_eq!(sent.err().map(|error| error.kind()), failed);
        assert_eq!(socket.dropped(), dropped);
    }

    #[tokio::test]
    async fn quinn_connects_across_two_virtual_sockets() {
        let provider = Arc::new(default_provider());
        let certified = rcgen::generate_simple_self_signed(vec![HOST.into()]).unwrap();
        let certificate = CertificateDer::from(certified.cert);
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certified.signing_key.serialize_der(),
        ));
        let tls = rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
            .with_protocol_versions(&[&TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate.clone()], key)
            .unwrap();
        let server_config =
            ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls).unwrap()));
        let server_address = SocketAddr::from((Ipv4Addr::LOCALHOST, SERVER_PORT));
        let client_address = SocketAddr::from((Ipv4Addr::LOCALHOST, CLIENT_PORT));
        let (server_wire, client_wire) = (wire(server_address), wire(client_address));
        let (server_socket, server_feed) = virtual_socket(server_address, server_wire.clone());
        let (client_socket, client_feed) = virtual_socket(client_address, client_wire.clone());
        *server_wire.peer.lock().unwrap() = Some(client_feed);
        *client_wire.peer.lock().unwrap() = Some(server_feed);
        let server = Endpoint::new_with_abstract_socket(
            EndpointConfig::default(),
            Some(server_config),
            server_socket,
            Arc::new(TokioRuntime),
        )
        .unwrap();
        let client = Endpoint::new_with_abstract_socket(
            EndpointConfig::default(),
            None,
            client_socket,
            Arc::new(TokioRuntime),
        )
        .unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(certificate).unwrap();
        let tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let config = ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls).unwrap()));
        let connecting = client.connect_with(config, server_address, HOST).unwrap();

        let echoed = within(async {
            let (connection, accepted) =
                tokio::join!(connecting, async { server.accept().await.unwrap().await });
            let (connection, accepted) = (connection.unwrap(), accepted.unwrap());
            let echo = async {
                let (mut send, mut recv) = accepted.accept_bi().await.unwrap();
                let received = recv.read_to_end(ECHO.len()).await.unwrap();
                send.write_all(&received).await.unwrap();
                send.finish().unwrap();
            };
            let ask = async {
                let (mut send, mut recv) = connection.open_bi().await.unwrap();
                send.write_all(ECHO).await.unwrap();
                send.finish().unwrap();
                recv.read_to_end(ECHO.len()).await.unwrap()
            };
            tokio::join!(echo, ask).1
        })
        .await;
        assert_eq!(echoed, ECHO);
    }
}
