//! The datagram half of a tunnel: client QUIC packets. They ride QUIC DATAGRAM frames on a QUIC
//! tunnel when they fit, and a frame stream otherwise: a WebSocket tunnel's datagram stream, or
//! a QUIC tunnel's control stream. Every queue is bounded and drops the newest packet when
//! full, quinn's DATAGRAM buffer the oldest, which QUIC treats as loss, so a slow consumer
//! never stalls the tunnel. The frame stream ending ends the tunnel: cleanly at a record
//! boundary, with an error inside a record. So does the consumer dropping its
//! [`PacketReceiver`], a bug in the owner that would otherwise lose every client packet.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
};

use bytes::Bytes;
use quinn::{Connection, SendDatagramError};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    sync::mpsc::{self, error::TrySendError},
};

use crate::{
    ConnectError, Result,
    wire::{MAX_FRAME, Packet, read_record, write_record},
};

/// Packets each direction of a tunnel queues before it drops the newest.
pub const PACKET_QUEUE: usize = 128;
/// Packets a QUIC tunnel queues for its control stream when no DATAGRAM frame fits them.
pub const SPILL_QUEUE: usize = 64;
/// The bytes of DATAGRAM frames quinn buffers each way on a QUIC tunnel.
pub(crate) const DATAGRAM_BUFFER: usize = PACKET_QUEUE * MAX_FRAME;

/// Counts what a tunnel's datagram path dropped or moved to its frame stream.
#[derive(Debug, Default)]
pub struct DatagramStats {
    inbound_dropped: AtomicU64,
    outbound_dropped: AtomicU64,
    spilled: AtomicU64,
}

impl DatagramStats {
    /// Packets from the peer dropped because the local consumer fell behind.
    pub fn inbound_dropped(&self) -> u64 {
        self.inbound_dropped.load(Ordering::Relaxed)
    }

    /// Packets for the peer dropped because the tunnel fell behind.
    pub fn outbound_dropped(&self) -> u64 {
        self.outbound_dropped.load(Ordering::Relaxed)
    }

    /// Packets sent on the frame stream because no DATAGRAM frame fit them.
    pub fn spilled(&self) -> u64 {
        self.spilled.load(Ordering::Relaxed)
    }

    fn count(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

/// Sends client packets to the tunnel's peer without waiting. Cloning it is cheap.
#[derive(Debug, Clone)]
pub struct PacketSender {
    packets: mpsc::Sender<Bytes>,
    stats: Arc<DatagramStats>,
}

impl PacketSender {
    /// Queues `packet`, or drops it and counts the drop when the queue is full. Fails once the
    /// tunnel is gone.
    pub fn send(&self, packet: &Packet) -> Result<()> {
        match self.packets.try_send(packet.encode()?) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                DatagramStats::count(&self.stats.outbound_dropped);
                Ok(())
            }
            Err(TrySendError::Closed(_)) => Err(ConnectError::Closed),
        }
    }

    /// Whether the tunnel is gone, so every later send fails.
    pub fn is_closed(&self) -> bool {
        self.packets.is_closed()
    }
}

/// Receives the client packets the tunnel's peer sent.
pub struct PacketReceiver(mpsc::Receiver<Packet>);

impl PacketReceiver {
    /// The next packet, or `None` once the tunnel is gone.
    pub async fn recv(&mut self) -> Option<Packet> {
        self.0.recv().await
    }

    pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<Packet>> {
        self.0.poll_recv(cx)
    }
}

pub(crate) struct Inbound {
    sender: mpsc::Sender<Packet>,
    stats: Arc<DatagramStats>,
}

impl Inbound {
    /// Hands a packet from the peer to the consumer if it has room. A consumer that is gone
    /// ends the path.
    fn deliver(&self, packet: Packet) -> Result<()> {
        match self.sender.try_send(packet) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                DatagramStats::count(&self.stats.inbound_dropped);
                Ok(())
            }
            Err(TrySendError::Closed(_)) => Err(ConnectError::Closed),
        }
    }

    /// Resolves once the consumer dropped its [`PacketReceiver`].
    async fn consumer_gone(&self) {
        self.sender.closed().await;
    }
}

pub(crate) struct Outbound {
    packets: mpsc::Receiver<Bytes>,
    stats: Arc<DatagramStats>,
}

/// Both ends of one side's datagram path, and what its owner keeps.
pub(crate) struct Datagrams {
    pub(crate) inbound: Inbound,
    pub(crate) outbound: Outbound,
    pub(crate) sender: PacketSender,
    pub(crate) receiver: PacketReceiver,
    pub(crate) stats: Arc<DatagramStats>,
}

impl Datagrams {
    pub(crate) fn new() -> Self {
        let stats = Arc::new(DatagramStats::default());
        let (packets_in, packets_out) = mpsc::channel(PACKET_QUEUE);
        let (inbound, receiver) = mpsc::channel(PACKET_QUEUE);
        Self {
            inbound: Inbound {
                sender: inbound,
                stats: Arc::clone(&stats),
            },
            outbound: Outbound {
                packets: packets_out,
                stats: Arc::clone(&stats),
            },
            sender: PacketSender {
                packets: packets_in,
                stats: Arc::clone(&stats),
            },
            receiver: PacketReceiver(receiver),
            stats,
        }
    }
}

/// Runs a frame stream that carries every packet both ways, a WebSocket tunnel's datagram
/// stream, until either half ends or the consumer is gone.
pub(crate) async fn run_stream(
    reader: impl AsyncRead + Unpin,
    writer: impl AsyncWrite + Unpin,
    inbound: Inbound,
    outbound: Outbound,
) -> Result<()> {
    tokio::select! {
        ended = read_records(reader, &inbound) => ended,
        ended = write_records(writer, outbound.packets) => ended,
        () = inbound.consumer_gone() => Err(ConnectError::Closed),
    }
}

/// Runs a QUIC tunnel's datagram path, packets as DATAGRAM frames when they fit and on the
/// control stream otherwise, until any part of it ends or the consumer is gone.
pub(crate) async fn run_quic(
    connection: &Connection,
    reader: impl AsyncRead + Unpin,
    writer: impl AsyncWrite + Unpin,
    inbound: Inbound,
    outbound: Outbound,
) -> Result<()> {
    let Outbound { packets, stats } = outbound;
    let (spill, spilled) = mpsc::channel(SPILL_QUEUE);
    tokio::select! {
        ended = read_records(reader, &inbound) => ended,
        ended = write_records(writer, spilled) => ended,
        ended = send_datagrams(connection, packets, spill, &stats) => ended,
        ended = receive_datagrams(connection, &inbound) => ended,
        () = inbound.consumer_gone() => Err(ConnectError::Closed),
    }
}

async fn read_records(mut reader: impl AsyncRead + Unpin, inbound: &Inbound) -> Result<()> {
    while let Some(packet) = read_record(&mut reader).await? {
        inbound.deliver(packet)?;
    }
    Ok(())
}

async fn write_records(
    mut writer: impl AsyncWrite + Unpin,
    mut queue: mpsc::Receiver<Bytes>,
) -> Result<()> {
    while let Some(encoded) = queue.recv().await {
        write_record(&mut writer, &encoded).await?;
        if queue.is_empty() {
            writer.flush().await?;
        }
    }
    Ok(())
}

async fn send_datagrams(
    connection: &Connection,
    mut packets: mpsc::Receiver<Bytes>,
    spill: mpsc::Sender<Bytes>,
    stats: &DatagramStats,
) -> Result<()> {
    while let Some(encoded) = packets.recv().await {
        if connection
            .max_datagram_size()
            .is_some_and(|max| encoded.len() <= max)
        {
            match connection.send_datagram(encoded.clone()) {
                Ok(()) => continue,
                Err(SendDatagramError::ConnectionLost(error)) => return Err(error.into()),
                Err(
                    SendDatagramError::TooLarge
                    | SendDatagramError::UnsupportedByPeer
                    | SendDatagramError::Disabled,
                ) => {}
            }
        }
        match spill.try_send(encoded) {
            Ok(()) => DatagramStats::count(&stats.spilled),
            Err(_) => DatagramStats::count(&stats.outbound_dropped),
        }
    }
    Ok(())
}

async fn receive_datagrams(connection: &Connection, inbound: &Inbound) -> Result<()> {
    loop {
        let datagram = connection.read_datagram().await?;
        inbound.deliver(Packet::decode(datagram)?)?;
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};

    use bytes::Bytes;

    use super::{Datagrams, PACKET_QUEUE};
    use crate::{ConnectError, wire::Packet};

    const OVERFLOW: usize = 3;
    const CLIENT_PORT: u16 = 40_000;

    fn packet() -> Packet {
        Packet {
            client: SocketAddr::from((Ipv4Addr::LOCALHOST, CLIENT_PORT)),
            payload: Bytes::from_static(b"quic"),
        }
    }

    #[test]
    fn a_full_outbound_queue_drops_the_newest_packets_and_counts_them() {
        let datagrams = Datagrams::new();
        for _ in 0..PACKET_QUEUE + OVERFLOW {
            datagrams.sender.send(&packet()).unwrap();
        }
        assert_eq!(datagrams.stats.outbound_dropped(), OVERFLOW as u64);
    }

    #[tokio::test]
    async fn a_slow_consumer_loses_the_newest_inbound_packets() {
        let mut datagrams = Datagrams::new();
        for _ in 0..PACKET_QUEUE + OVERFLOW {
            datagrams.inbound.deliver(packet()).unwrap();
        }
        assert_eq!(datagrams.stats.inbound_dropped(), OVERFLOW as u64);
        for _ in 0..PACKET_QUEUE {
            assert_eq!(datagrams.receiver.recv().await, Some(packet()));
        }
    }

    #[test]
    fn a_consumer_that_is_gone_ends_the_path() {
        let Datagrams {
            inbound, receiver, ..
        } = Datagrams::new();
        drop(receiver);
        assert!(matches!(
            inbound.deliver(packet()),
            Err(ConnectError::Closed)
        ));
    }
}
