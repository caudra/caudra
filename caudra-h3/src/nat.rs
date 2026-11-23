//! A NAT in front of a QUIC endpoint, on loopback in this process, for
//! tests in other crates to put an end of a connection behind. Each mapping
//! is a loopback socket of its own, so what a peer sees an end send from is
//! the mapping's address, never the end's.

use std::collections::HashSet;
use std::fmt::{self, Debug, Formatter};
use std::io::{self, IoSliceMut};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use futures_util::task::AtomicWaker;
use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use tokio::io::ReadBuf;
use tokio::net::UdpSocket;

/// How a NAT maps and filters (RFC 4787).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nat {
    /// One mapping for every destination, which takes datagrams from any
    /// address: a peer that knows the mapping reaches the end unasked.
    Open,
    /// One mapping for every destination, which takes datagrams only from
    /// addresses the end sent to: a peer reaches the end once it punched.
    Filtering,
    /// A mapping of its own for each destination, which takes datagrams
    /// only from that destination: no punch gets through.
    Symmetric,
}

/// One address the NAT sends from, and in [`Nat::Symmetric`] the only
/// address it takes datagrams from.
#[derive(Clone)]
struct Mapping {
    socket: Arc<UdpSocket>,
    /// The same socket, which sends at once rather than once the runtime
    /// saw it writable.
    sender: Arc<StdUdpSocket>,
    peer: Option<SocketAddr>,
}

impl Mapping {
    fn new(peer: Option<SocketAddr>) -> io::Result<Self> {
        let socket = StdUdpSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            sender: Arc::new(socket.try_clone()?),
            socket: Arc::new(UdpSocket::from_std(socket)?),
            peer,
        })
    }
}

/// A UDP socket behind a [`Nat`].
pub struct NatSocket {
    nat: Nat,
    mappings: Mutex<Vec<Mapping>>,
    sent_to: Mutex<HashSet<SocketAddr>>,
    /// Woken once a new mapping takes datagrams, so the reader polls it.
    reader: AtomicWaker,
}

impl NatSocket {
    /// A socket behind `nat`, with its first mapping on loopback. Must be
    /// called within a Tokio runtime.
    pub fn bind(nat: Nat) -> io::Result<Arc<Self>> {
        Ok(Arc::new(Self {
            nat,
            mappings: Mutex::new(vec![Mapping::new(None)?]),
            sent_to: Mutex::default(),
            reader: AtomicWaker::new(),
        }))
    }

    fn mappings(&self) -> Vec<Mapping> {
        self.mappings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The mapping a datagram to `destination` leaves from. A symmetric
    /// NAT gives its first destination the first mapping, and each later
    /// one a new mapping.
    fn mapping_to(&self, destination: SocketAddr) -> io::Result<Mapping> {
        let mut mappings = self.mappings.lock().unwrap_or_else(PoisonError::into_inner);
        if self.nat != Nat::Symmetric {
            return Ok(mappings[0].clone());
        }
        if mappings[0].peer.is_none() {
            mappings[0].peer = Some(destination);
        }
        if let Some(mapping) = mappings
            .iter()
            .find(|mapping| mapping.peer == Some(destination))
        {
            return Ok(mapping.clone());
        }
        let mapping = Mapping::new(Some(destination))?;
        mappings.push(mapping.clone());
        drop(mappings);
        self.reader.wake();
        Ok(mapping)
    }

    fn admits(&self, mapping: &Mapping, from: SocketAddr) -> bool {
        match self.nat {
            Nat::Open => true,
            Nat::Filtering => self
                .sent_to
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(&from),
            Nat::Symmetric => mapping.peer == Some(from),
        }
    }
}

impl Debug for NatSocket {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NatSocket")
            .field("nat", &self.nat)
            .finish_non_exhaustive()
    }
}

impl AsyncUdpSocket for NatSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(Writable(self))
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        let destination = transmit.destination;
        let mapping = self.mapping_to(destination)?;
        if self.nat == Nat::Filtering {
            self.sent_to
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(destination);
        }
        mapping
            .sender
            .send_to(transmit.contents, destination)
            .map(drop)
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        self.reader.register(cx.waker());
        for mapping in self.mappings() {
            loop {
                let mut buffer = ReadBuf::new(&mut bufs[0]);
                let Poll::Ready(received) = mapping.socket.poll_recv_from(cx, &mut buffer) else {
                    break;
                };
                let Ok(from) = received else {
                    break;
                };
                if !self.admits(&mapping, from) {
                    continue;
                }
                let len = buffer.filled().len();
                meta[0] = RecvMeta {
                    addr: from,
                    len,
                    stride: len,
                    ecn: None,
                    dst_ip: None,
                };
                return Poll::Ready(Ok(1));
            }
        }
        Poll::Pending
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.mappings()[0].socket.local_addr()
    }
}

/// Ready once the first mapping takes a datagram.
#[derive(Debug)]
struct Writable(Arc<NatSocket>);

impl UdpPoller for Writable {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context) -> Poll<io::Result<()>> {
        self.0.mappings()[0].socket.poll_send_ready(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::io::IoSliceMut;
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::Arc;

    use quinn::AsyncUdpSocket;
    use quinn::udp::{RecvMeta, Transmit};
    use test_case::test_case;
    use tokio::net::UdpSocket;

    use super::{Nat, NatSocket};

    const DATAGRAM: &[u8] = b"datagram";
    const RECEIVE_BUFFER: usize = 2048;

    async fn peer() -> UdpSocket {
        UdpSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap()
    }

    fn send(socket: &NatSocket, to: &UdpSocket) {
        socket
            .try_send(&Transmit {
                destination: to.local_addr().unwrap(),
                ecn: None,
                contents: DATAGRAM,
                segment_size: None,
                src_ip: None,
            })
            .unwrap();
    }

    /// Where the next datagram that reaches `socket` came from.
    async fn received(socket: &Arc<NatSocket>) -> SocketAddr {
        let mut buffer = [0; RECEIVE_BUFFER];
        let mut slices = [IoSliceMut::new(&mut buffer)];
        let mut meta = [RecvMeta::default()];
        poll_fn(|cx| socket.poll_recv(cx, &mut slices, &mut meta))
            .await
            .unwrap();
        meta[0].addr
    }

    /// Where `peer`, which the end sent to, saw it send from.
    async fn mapped(peer: &UdpSocket) -> SocketAddr {
        let mut buffer = [0; RECEIVE_BUFFER];
        peer.recv_from(&mut buffer).await.unwrap().1
    }

    /// A stranger that sends to the end's mapping before a peer it sent to
    /// does is heard first only through an open NAT: the others drop it.
    #[test_case(Nat::Open, true ; "open_takes_anyone")]
    #[test_case(Nat::Filtering, false ; "filtering_takes_only_addresses_sent_to")]
    #[test_case(Nat::Symmetric, false ; "symmetric_takes_only_the_mappings_destination")]
    #[tokio::test]
    async fn a_stranger_gets_through_only_an_open_nat(nat: Nat, gets_through: bool) {
        let socket = NatSocket::bind(nat).unwrap();
        let (known, stranger) = (peer().await, peer().await);
        send(&socket, &known);
        let mapping = mapped(&known).await;

        stranger.send_to(DATAGRAM, mapping).await.unwrap();
        known.send_to(DATAGRAM, mapping).await.unwrap();

        let first = received(&socket).await;
        assert_eq!(first == stranger.local_addr().unwrap(), gets_through);
    }

    #[test_case(Nat::Open, true ; "open")]
    #[test_case(Nat::Filtering, true ; "filtering")]
    #[test_case(Nat::Symmetric, false ; "symmetric")]
    #[tokio::test]
    async fn only_a_symmetric_nat_maps_each_destination_apart(nat: Nat, one_mapping: bool) {
        let socket = NatSocket::bind(nat).unwrap();
        let (first, second) = (peer().await, peer().await);

        send(&socket, &first);
        send(&socket, &second);

        let first_mapping = mapped(&first).await;
        assert_eq!(first_mapping == mapped(&second).await, one_mapping);
        assert_eq!(socket.local_addr().unwrap(), first_mapping);
    }

    #[test_case(Nat::Open ; "open")]
    #[test_case(Nat::Filtering ; "filtering")]
    #[test_case(Nat::Symmetric ; "symmetric")]
    #[tokio::test]
    async fn a_peer_the_end_sent_to_gets_an_answer_through(nat: Nat) {
        let socket = NatSocket::bind(nat).unwrap();
        let (first, known) = (peer().await, peer().await);
        send(&socket, &first);
        send(&socket, &known);

        known.send_to(DATAGRAM, mapped(&known).await).await.unwrap();

        assert_eq!(received(&socket).await, known.local_addr().unwrap());
    }
}
