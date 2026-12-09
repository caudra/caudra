//! A TCP proxy that carries connections over a slow link, for tests that
//! need a network's wall-clock behaviour. It follows herdr's network
//! simulator: each direction sends at a bandwidth cap through a bottleneck
//! buffer of bounded bytes, then delays by a one-way latency. TCP never loses
//! bytes inside a stream, so a full buffer stops the proxy reading from the
//! sender, as a full bottleneck makes a TCP sender wait. A stall holds both
//! directions for a while, and a cut closes every connection.

use std::collections::VecDeque;
#[cfg(unix)]
use std::io;
use std::mem;
#[cfg(unix)]
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, split};
#[cfg(unix)]
use tokio::net::{TcpListener, TcpSocket, TcpStream};
#[cfg(unix)]
use tokio::runtime::{Builder, Runtime};
use tokio::sync::mpsc;
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;

/// What one packet carries, as TCP over Ethernet does.
const PACKET_BYTES: usize = 1448;
/// The most the proxy reads from a sender at once.
const READ_BYTES: usize = 64 * 1024;
/// What a bottleneck buffer holds unless a test says otherwise.
const QUEUE_BYTES: usize = 64 * 1024;
/// Packets past the bottleneck that the receiver has yet to take, so a
/// receiver that stops reading stops the link as its window would.
const WINDOW_PACKETS: usize = 64;
/// Socket buffers this small keep the kernel from hiding the bottleneck
/// behind megabytes of loopback buffer.
#[cfg(unix)]
const SOCKET_BUFFER_BYTES: u32 = 16 * 1024;
#[cfg(unix)]
const LISTEN_BACKLOG: u32 = 64;
const NANOS_PER_SECOND: u128 = 1_000_000_000;
#[cfg(unix)]
const BITS_PER_BYTE: u64 = 8;
#[cfg(unix)]
const BITS_PER_KILOBIT: u64 = 1000;

/// One direction of a link.
#[derive(Clone, Debug)]
pub(crate) struct LinkSpec {
    pub one_way: Duration,
    /// Bytes per second, or no cap.
    pub rate: Option<u64>,
    pub queue_bytes: usize,
}

#[cfg(unix)]
impl LinkSpec {
    /// Half of `rtt` each way at `kbps` kilobits per second.
    pub(crate) fn of(rtt: Duration, kbps: u64) -> Self {
        Self {
            one_way: rtt / 2,
            rate: Some(kbps * BITS_PER_KILOBIT / BITS_PER_BYTE),
            queue_bytes: QUEUE_BYTES,
        }
    }
}

fn serialisation(bytes: usize, rate: u64) -> Duration {
    let nanos = bytes as u128 * NANOS_PER_SECOND / u128::from(rate.max(1));
    Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}

/// The buffer in front of one direction's bandwidth cap, shared by every
/// connection over the link.
struct Bottleneck {
    spec: LinkSpec,
    /// When each packet still in the buffer leaves it, and its size.
    queued: VecDeque<(Instant, usize)>,
    queued_bytes: usize,
    busy_until: Instant,
    stalled_until: Instant,
}

impl Bottleneck {
    fn new(spec: LinkSpec) -> Self {
        let now = Instant::now();
        Self {
            spec,
            queued: VecDeque::new(),
            queued_bytes: 0,
            busy_until: now,
            stalled_until: now,
        }
    }

    /// The bytes the buffer takes at `now`, or when it next has room.
    fn room(&mut self, now: Instant) -> Result<usize, Instant> {
        while let Some(&(left, size)) = self.queued.front()
            && left <= now
        {
            self.queued.pop_front();
            self.queued_bytes -= size;
        }
        match self.spec.queue_bytes.saturating_sub(self.queued_bytes) {
            0 => Err(self.queued.front().map_or(now, |&(left, _)| left)),
            room => Ok(room),
        }
    }

    /// When a packet of `size` bytes that enters the buffer at `now` arrives.
    fn send(&mut self, now: Instant, size: usize) -> Instant {
        let start = now.max(self.busy_until).max(self.stalled_until);
        let left = start
            + self
                .spec
                .rate
                .map_or(Duration::ZERO, |rate| serialisation(size, rate));
        self.busy_until = left;
        self.queued.push_back((left, size));
        self.queued_bytes += size;
        left + self.spec.one_way
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Both directions of a link, and the token that cuts its connections.
struct Link {
    up: Mutex<Bottleneck>,
    down: Mutex<Bottleneck>,
    cut: Mutex<CancellationToken>,
}

impl Link {
    fn new(spec: LinkSpec) -> Self {
        Self {
            up: Mutex::new(Bottleneck::new(spec.clone())),
            down: Mutex::new(Bottleneck::new(spec)),
            cut: Mutex::new(CancellationToken::new()),
        }
    }

    fn stall(&self, duration: Duration) {
        let until = Instant::now() + duration;
        for direction in [&self.up, &self.down] {
            let mut bottleneck = lock(direction);
            bottleneck.stalled_until = bottleneck.stalled_until.max(until);
        }
    }

    fn cut(&self) {
        mem::take(&mut *lock(&self.cut)).cancel();
    }

    /// Carries `client` to `server` and back until both ends closed or the
    /// link is cut.
    async fn carry(
        self: Arc<Self>,
        client: impl AsyncRead + AsyncWrite,
        server: impl AsyncRead + AsyncWrite,
    ) {
        let cut = lock(&self.cut).clone();
        let (client_read, client_write) = split(client);
        let (server_read, server_write) = split(server);
        tokio::select! {
            () = cut.cancelled() => {}
            _ = async {
                tokio::join!(
                    one_way(client_read, server_write, &self.up),
                    one_way(server_read, client_write, &self.down),
                )
            } => {}
        }
    }
}

/// Moves `source`'s bytes to `sink` through `bottleneck`, reading only
/// while the buffer has room, and shuts `sink` once `source` ends.
async fn one_way(
    mut source: impl AsyncRead + Unpin,
    mut sink: impl AsyncWrite + Unpin,
    bottleneck: &Mutex<Bottleneck>,
) {
    let (packets, mut arriving) = mpsc::channel::<(Instant, Vec<u8>)>(WINDOW_PACKETS);
    let send = async move {
        let mut buffer = vec![0; READ_BYTES];
        loop {
            let room = loop {
                let room = lock(bottleneck).room(Instant::now());
                match room {
                    Ok(room) => break room,
                    Err(at) => time::sleep_until(at).await,
                }
            };
            let read = match source.read(&mut buffer[..room.min(READ_BYTES)]).await {
                Ok(0) | Err(_) => return,
                Ok(read) => read,
            };
            for packet in buffer[..read].chunks(PACKET_BYTES) {
                let arrival = lock(bottleneck).send(Instant::now(), packet.len());
                if packets.send((arrival, packet.to_vec())).await.is_err() {
                    return;
                }
            }
        }
    };
    let deliver = async move {
        while let Some((arrival, packet)) = arriving.recv().await {
            loop {
                let due = arrival.max(lock(bottleneck).stalled_until);
                if Instant::now() >= due {
                    break;
                }
                time::sleep_until(due).await;
            }
            if sink.write_all(&packet).await.is_err() {
                return;
            }
        }
        let _ = sink.shutdown().await;
    };
    tokio::join!(send, deliver);
}

#[cfg(unix)]
fn small_buffered() -> io::Result<TcpSocket> {
    let socket = TcpSocket::new_v4()?;
    socket.set_send_buffer_size(SOCKET_BUFFER_BYTES)?;
    socket.set_recv_buffer_size(SOCKET_BUFFER_BYTES)?;
    Ok(socket)
}

#[cfg(unix)]
async fn dial(server: SocketAddr) -> io::Result<TcpStream> {
    let stream = small_buffered()?.connect(server).await?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

/// A loopback port whose connections reach `server` over a slow link, on a
/// runtime of its own, so the link keeps time while the test blocks.
#[cfg(unix)]
pub(crate) struct SlowLink {
    link: Arc<Link>,
    addr: SocketAddr,
    _runtime: Runtime,
}

#[cfg(unix)]
impl SlowLink {
    pub(crate) fn start(server: SocketAddr, spec: LinkSpec) -> io::Result<Self> {
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        let listener = small_buffered()?;
        listener.bind((Ipv4Addr::LOCALHOST, 0).into())?;
        let listener: TcpListener = runtime.block_on(async { listener.listen(LISTEN_BACKLOG) })?;
        let addr = listener.local_addr()?;
        let link = Arc::new(Link::new(spec));
        let accepting = Arc::clone(&link);
        runtime.spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let link = Arc::clone(&accepting);
                tokio::spawn(async move {
                    if client.set_nodelay(true).is_ok()
                        && let Ok(server) = dial(server).await
                    {
                        link.carry(client, server).await;
                    }
                });
            }
        });
        Ok(Self {
            link,
            addr,
            _runtime: runtime,
        })
    }

    pub(crate) fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Holds both directions from now for `duration`, as an outage that
    /// TCP rides out by sending again.
    pub(crate) fn stall(&self, duration: Duration) {
        self.link.stall(duration);
    }

    /// Closes every connection over the link. Later ones go through.
    pub(crate) fn cut(&self) {
        self.link.cut();
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{DuplexStream, duplex};

    use super::*;

    const ONE_WAY: Duration = Duration::from_millis(150);
    /// 256 kbit/s, which sends a packet in a whole number of microseconds.
    const RATE: u64 = 32_000;
    const PACKETS_QUEUED: usize = 4;
    const BURST_PACKETS: usize = 10;
    const SENT_PACKETS: usize = 20;
    const STALL: Duration = Duration::from_secs(2);
    const ROOMY_PIPE: usize = 1024 * 1024;
    const BYTE: &[u8] = b"x";
    /// Tokio's timers fire on whole milliseconds.
    const TIMER_TICK: Duration = Duration::from_millis(1);

    fn spec() -> LinkSpec {
        LinkSpec {
            one_way: ONE_WAY,
            rate: Some(RATE),
            queue_bytes: PACKETS_QUEUED * PACKET_BYTES,
        }
    }

    /// The client's and the server's ends of a connection over `link`, each
    /// end's pipe holding `pipe` bytes.
    fn connected(link: &Arc<Link>, pipe: usize) -> (DuplexStream, DuplexStream) {
        let (client, client_side) = duplex(pipe);
        let (server_side, server) = duplex(pipe);
        tokio::spawn(Arc::clone(link).carry(client_side, server_side));
        (client, server)
    }

    /// When a timer set for `after` fires.
    fn fired(after: Duration) -> Duration {
        TIMER_TICK * after.as_nanos().div_ceil(TIMER_TICK.as_nanos()) as u32
    }

    fn numbered(len: usize) -> Vec<u8> {
        (0..len).map(|index| index as u8).collect()
    }

    async fn arrival(from: &mut DuplexStream, to: &mut DuplexStream, bytes: &[u8]) -> Duration {
        let start = Instant::now();
        from.write_all(bytes).await.unwrap();
        let mut heard = vec![0; bytes.len()];
        to.read_exact(&mut heard).await.unwrap();
        assert_eq!(heard, bytes);
        start.elapsed()
    }

    #[tokio::test(start_paused = true)]
    async fn byte_arrives_after_its_serialisation_and_the_one_way_delay_each_way() {
        let link = Arc::new(Link::new(spec()));
        let (mut client, mut server) = connected(&link, ROOMY_PIPE);

        let up = arrival(&mut client, &mut server, BYTE).await;
        let down = arrival(&mut server, &mut client, BYTE).await;

        let expected = fired(serialisation(BYTE.len(), RATE) + ONE_WAY);
        assert_eq!((up, down), (expected, expected));
    }

    #[tokio::test(start_paused = true)]
    async fn burst_queues_behind_the_bandwidth_cap() {
        let link = Arc::new(Link::new(LinkSpec {
            queue_bytes: QUEUE_BYTES,
            ..spec()
        }));
        let (mut client, mut server) = connected(&link, ROOMY_PIPE);
        let burst = numbered(BURST_PACKETS * PACKET_BYTES);

        let took = arrival(&mut client, &mut server, &burst).await;

        assert_eq!(took, fired(serialisation(burst.len(), RATE) + ONE_WAY));
    }

    /// The pipe from the client holds one packet, so its writes finish only
    /// as the proxy reads, which it does only as packets leave the buffer.
    #[tokio::test(start_paused = true)]
    async fn full_buffer_stops_reading_the_sender_and_loses_nothing() {
        let link = Arc::new(Link::new(spec()));
        let (mut client, mut server) = connected(&link, PACKET_BYTES);
        let sent = numbered(SENT_PACKETS * PACKET_BYTES);
        let start = Instant::now();

        let (written, heard) = tokio::join!(
            async {
                client.write_all(&sent).await.unwrap();
                start.elapsed()
            },
            async {
                let mut heard = vec![0; sent.len()];
                server.read_exact(&mut heard).await.unwrap();
                heard
            }
        );

        let left_first = (SENT_PACKETS - PACKETS_QUEUED - 1) * PACKET_BYTES;
        assert!(written >= serialisation(left_first, RATE), "{written:?}");
        assert_eq!(heard, sent);
    }

    #[tokio::test(start_paused = true)]
    async fn stall_holds_both_directions_until_it_ends() {
        let link = Arc::new(Link::new(spec()));
        let (mut client, mut server) = connected(&link, ROOMY_PIPE);

        let start = Instant::now();
        link.stall(STALL);
        client.write_all(BYTE).await.unwrap();
        server.write_all(BYTE).await.unwrap();
        let mut heard = [0; BYTE.len()];
        server.read_exact(&mut heard).await.unwrap();
        let up = start.elapsed();
        client.read_exact(&mut heard).await.unwrap();
        let down = start.elapsed();

        let expected = fired(STALL + serialisation(BYTE.len(), RATE) + ONE_WAY);
        assert_eq!((up, down), (expected, expected));
    }

    #[tokio::test(start_paused = true)]
    async fn cut_closes_the_connections_over_the_link_and_lets_later_ones_through() {
        let link = Arc::new(Link::new(spec()));
        let (mut client, mut server) = connected(&link, ROOMY_PIPE);
        arrival(&mut client, &mut server, BYTE).await;

        link.cut();
        let mut after_the_cut = Vec::new();
        client.read_to_end(&mut after_the_cut).await.unwrap();
        server.read_to_end(&mut after_the_cut).await.unwrap();
        let (mut later_client, mut later_server) = connected(&link, ROOMY_PIPE);

        assert!(after_the_cut.is_empty());
        assert_eq!(
            arrival(&mut later_client, &mut later_server, BYTE).await,
            fired(serialisation(BYTE.len(), RATE) + ONE_WAY)
        );
    }
}
