//! A UDP forwarder between QUIC endpoints that a test opens, closes, and
//! holds, as a network that blocks UDP or delays what comes back.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use tokio::net::UdpSocket;
use tokio::sync::watch;

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
/// Room for any UDP datagram.
const DATAGRAM_ROOM: usize = 65_536;

/// What the gate does with what passes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Gate {
    /// Drops every datagram, as a network that blocks UDP.
    Closed,
    /// Forwards to the server and holds what it sends back.
    Holding,
    /// Forwards to the server and drops what it sends back, as a path that
    /// loses the answers.
    OneWay,
    /// Forwards both ways, and what it held first.
    Open,
}

/// A UDP forwarder clients reach a server through.
pub(crate) struct UdpGate {
    pub(crate) address: SocketAddr,
    gate: watch::Sender<Gate>,
    forwarded: watch::Receiver<usize>,
    returned: watch::Receiver<usize>,
}

impl UdpGate {
    pub(crate) async fn start(server: SocketAddr, gate: Gate) -> Self {
        let socket = Arc::new(UdpSocket::bind(SocketAddr::new(LOOPBACK, 0)).await.unwrap());
        let address = socket.local_addr().unwrap();
        let (gate, gated) = watch::channel(gate);
        let (counted, forwarded) = watch::channel(0);
        let (counted_back, returned) = watch::channel(0);
        tokio::spawn(forward(
            socket,
            server,
            gated,
            counted,
            Arc::new(counted_back),
        ));
        Self {
            address,
            gate,
            forwarded,
            returned,
        }
    }

    pub(crate) fn set(&self, gate: Gate) {
        self.gate.send_replace(gate);
    }

    /// Resolves once `count` datagrams reached the server from clients the
    /// gate first heard from while it was not closed: from QUIC
    /// connections that started then, as a client dials each from a port
    /// of its own.
    pub(crate) async fn forwarded(&self, count: usize) {
        self.forwarded
            .clone()
            .wait_for(|forwarded| *forwarded >= count)
            .await
            .unwrap();
    }

    /// How many datagrams the server sent back so far, whatever the gate
    /// did with them.
    pub(crate) fn returned_so_far(&self) -> usize {
        *self.returned.borrow()
    }

    /// Resolves once the server sent `count` datagrams back.
    pub(crate) async fn returned(&self, count: usize) {
        self.returned
            .clone()
            .wait_for(|returned| *returned >= count)
            .await
            .unwrap();
    }
}

async fn forward(
    socket: Arc<UdpSocket>,
    server: SocketAddr,
    gated: watch::Receiver<Gate>,
    counted: watch::Sender<usize>,
    counted_back: Arc<watch::Sender<usize>>,
) {
    let mut upstreams = HashMap::new();
    let mut blocked = HashSet::new();
    let mut datagram = vec![0; DATAGRAM_ROOM];
    while let Ok((length, client)) = socket.recv_from(&mut datagram).await {
        if *gated.borrow() == Gate::Closed {
            blocked.insert(client);
            continue;
        }
        let upstream = match upstreams.entry(client) {
            Entry::Occupied(entry) => Arc::clone(entry.get()),
            Entry::Vacant(entry) => {
                let upstream =
                    Arc::new(UdpSocket::bind(SocketAddr::new(LOOPBACK, 0)).await.unwrap());
                upstream.connect(server).await.unwrap();
                tokio::spawn(back(
                    Arc::clone(&upstream),
                    Arc::clone(&socket),
                    client,
                    gated.clone(),
                    Arc::clone(&counted_back),
                ));
                Arc::clone(entry.insert(upstream))
            }
        };
        if upstream.send(&datagram[..length]).await.is_ok() && !blocked.contains(&client) {
            counted.send_modify(|forwarded| *forwarded += 1);
        }
    }
}

async fn back(
    upstream: Arc<UdpSocket>,
    socket: Arc<UdpSocket>,
    client: SocketAddr,
    mut gated: watch::Receiver<Gate>,
    counted: Arc<watch::Sender<usize>>,
) {
    let mut held = Vec::new();
    let mut datagram = vec![0; DATAGRAM_ROOM];
    loop {
        tokio::select! {
            received = upstream.recv(&mut datagram) => {
                let Ok(length) = received else {
                    return;
                };
                counted.send_modify(|returned| *returned += 1);
                let gate = *gated.borrow();
                match gate {
                    Gate::Closed | Gate::OneWay => {}
                    Gate::Holding => held.push(datagram[..length].to_vec()),
                    Gate::Open => {
                        let _ = socket.send_to(&datagram[..length], client).await;
                    }
                }
            }
            changed = gated.changed() => {
                if changed.is_err() {
                    return;
                }
                let gate = *gated.borrow_and_update();
                if gate == Gate::Open {
                    for packet in held.drain(..) {
                        let _ = socket.send_to(&packet, client).await;
                    }
                }
            }
        }
    }
}
