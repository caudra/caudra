//! Client QUIC on the relay's UDP port, beside TLS on its TCP port. One socket per port takes
//! every datagram: Initials naming the relay host, and the continuations of handshakes the
//! relay's own endpoint answered, go to that endpoint for device tunnels; every other Initial
//! runs the admission TCP connections run and opens a flow; packets bearing a device's route
//! ride its flows.
//!
//! A flow is one device and one client address. The relay forwards a device's packets only to
//! an address with a live flow for that device, and until the address proves that it receives
//! there, never more than QUIC's own amplification limit. Flows end only when the client falls
//! silent.

use std::{
    collections::{HashMap, VecDeque},
    fmt, io,
    net::{IpAddr, SocketAddr},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use caudra_connect::{
    CLOSE_DONE, PacketReceiver, PacketSender, PendingDevice,
    client_hello::ClientHello,
    quic::{
        CONNECTION_ID_LEN, Classified, InitialAssembler, MAX_CID_LEN, QUIC_IDLE_TIMEOUT, ROUTE_LEN,
        Route as QuicRoute, RoutedCidGenerator, classify, long_header, version_negotiation,
    },
    relay_side::accept_quic,
    virtual_socket::{DatagramSink, VirtualFeed, virtual_socket},
    wire::{HANDSHAKE_DEADLINE, Packet},
};
use quinn::{Endpoint, EndpointConfig, Incoming, ServerConfig, TokioRuntime};
use tokio::{
    net::UdpSocket,
    sync::{OwnedSemaphorePermit, Semaphore},
    time::{Instant, interval, sleep},
};
use tokio_util::task::task_tracker::TaskTrackerToken;
use tracing::{debug, info, warn};

use crate::{
    api::{Handshake, TunnelEnd, TunnelKind, handshake_end, serve_tunnel},
    config::Limits,
    metrics::{DatagramDrop, Metrics, Outcome, Transport},
    network_cap::NetworkReservation,
    relay::{Admission, ConnectionLog, Destination, Shared, destination},
    secret::Secret,
    splice::TokenBucket,
    throttle::{ClientKey, RateLimit, Slot, Slots},
    tunnels::{QuicRouteClaim, Route},
    unix_now,
};

/// A flow outlives the device's QUIC idle timeout, so it never ends under a live connection.
const FLOW_IDLE_TIMEOUT: Duration = Duration::from_secs(2 * QUIC_IDLE_TIMEOUT.as_secs());
const SWEEP_INTERVAL: Duration = Duration::from_secs(1);
/// Handshakes reading their ClientHello or waiting for their admission, and migrations waiting
/// for theirs, at once.
const MAX_PENDING: usize = 4096;
/// Of [`MAX_PENDING`], what one IPv4 address or IPv6 /64 may hold.
const PENDING_PER_CLIENT: usize = 16;
/// How long a handshake has to send its whole ClientHello, which a browser sends at once.
pub(crate) const READING_DEADLINE: Duration = Duration::from_secs(2);
/// Admissions asking the client network cap, which may query the database, at once.
const MAX_ADMISSIONS: usize = 256;
/// Of [`MAX_ADMISSIONS`], what one device's may hold, so migrations spoofed to one device's
/// route never keep the others' handshakes from admission.
pub(crate) const MAX_ADMISSIONS_PER_DEVICE: usize = 16;
/// How long a settled handshake routes its client's later Initials as it was settled.
const SETTLED_LIFETIME: Duration = Duration::from_secs(3);
/// Settled handshakes kept at once, the oldest making room for a new one.
const MAX_SETTLED: usize = 65_536;
/// Initials a client network may have the relay decrypt per handshake it may start, so
/// Initials that never authenticate cost a bounded share of the relay's CPU.
const DECRYPTIONS_PER_OPENING: u32 = 4;
const NEGOTIATIONS_PER_IP_PER_MINUTE: u32 = 60;
const MINUTE: Duration = Duration::from_secs(60);
/// The handshakes of one flow whose connection IDs it remembers.
const MAX_FLOW_HANDSHAKES: usize = 8;
/// Datagrams a migration holds while the relay admits its network.
const MAX_HELD: usize = 4;
/// Longer than any datagram the relay forwards, so an oversized one shows as such.
const RECEIVE_BUFFER: usize = 2048;
/// What an address that has not proven it receives may get per byte it sent (RFC 9000 §8.1).
const AMPLIFICATION_FACTOR: u64 = 3;
/// Device datagrams a flow carries after the client's last datagram before it drops the rest.
/// Browsers acknowledge about every tenth packet, well within it.
const MAX_DEVICE_DATAGRAMS_PER_CLIENT_DATAGRAM: u32 = 32;
const RECEIVE_BACKOFF: Duration = Duration::from_millis(100);
const ROUTE_KEY_PURPOSE: &[u8] = b"caudra-relay quic routes";
const DEVICE_ROUTE: &[u8] = b"device\0";
const RELAY_ROUTE: &[u8] = b"relay\0";
const CLIENT_CONNECTION: &str = "client connection";
const CONNECTION_CLOSED: &str = "connection closed";

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A connection ID as a map key, without an allocation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Cid {
    bytes: [u8; MAX_CID_LEN],
    length: u8,
}

impl Cid {
    fn new(cid: &[u8]) -> Option<Self> {
        let mut bytes = [0; MAX_CID_LEN];
        bytes.get_mut(..cid.len())?.copy_from_slice(cid);
        Some(Self {
            bytes,
            length: u8::try_from(cid.len()).ok()?,
        })
    }

    fn as_slice(&self) -> &[u8] {
        &self.bytes[..usize::from(self.length)]
    }

    fn is(&self, cid: &[u8]) -> bool {
        self.as_slice() == cid
    }
}

/// One handshake of a client address: the destination connection ID of its Initials, and the
/// client's own.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PendingKey {
    client: SocketAddr,
    dcid: Cid,
    scid: Cid,
}

impl PendingKey {
    fn new(client: SocketAddr, dcid: &[u8], scid: &[u8]) -> Option<Self> {
        Some(Self {
            client,
            dcid: Cid::new(dcid)?,
            scid: Cid::new(scid)?,
        })
    }
}

/// The handshakes the relay's own endpoint answered, keyed as the client's next Initials
/// address them, each until [`HANDSHAKE_DEADLINE`] after the last answer. Only these, and the
/// Initials of a handshake admitted for the relay host, reach the endpoint without admission.
#[derive(Default)]
struct RelayReplies(Mutex<HashMap<PendingKey, Instant>>);

impl RelayReplies {
    fn answered(&self, client: SocketAddr, datagram: &[u8]) {
        let Some(key) = long_header(datagram)
            .and_then(|header| PendingKey::new(client, header.scid, header.dcid))
        else {
            return;
        };
        let now = Instant::now();
        let mut replies = locked(&self.0);
        if replies.len() >= MAX_PENDING && !replies.contains_key(&key) {
            replies.retain(|_, expires| *expires > now);
            if replies.len() >= MAX_PENDING {
                return;
            }
        }
        replies.insert(key, now + HANDSHAKE_DEADLINE);
    }

    fn continues(&self, key: &PendingKey) -> bool {
        locked(&self.0)
            .get(key)
            .is_some_and(|expires| *expires > Instant::now())
    }
}

/// One UDP socket of the relay, and the feed of the relay's own QUIC endpoint behind it.
pub(crate) struct Port {
    socket: Arc<UdpSocket>,
    relay: VirtualFeed,
    replies: Arc<RelayReplies>,
}

/// Sends the relay endpoint's datagrams from the port's socket. Always writable: a datagram the
/// socket cannot take now is dropped and counted, as a full queue on the path drops one, so no
/// connection of the endpoint waits on a wakeup another one took.
struct UdpSink {
    socket: Arc<UdpSocket>,
    replies: Arc<RelayReplies>,
    shared: Arc<Shared>,
}

impl fmt::Debug for UdpSink {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "UdpSink({:?})", self.socket.local_addr())
    }
}

impl DatagramSink for UdpSink {
    fn try_send_to(&self, datagram: &[u8], destination: SocketAddr) -> io::Result<()> {
        match self.socket.try_send_to(datagram, destination) {
            Ok(_) => {
                self.replies.answered(destination, datagram);
                Ok(())
            }
            Err(error) => {
                self.shared.metrics.datagram_dropped(DatagramDrop::Unsent);
                full_is_dropped(error)
            }
        }
    }

    fn poll_writable(&self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// A datagram a full socket would not take is lost, never retried.
fn full_is_dropped(error: io::Error) -> io::Result<()> {
    match error.kind() {
        io::ErrorKind::WouldBlock => Ok(()),
        _ => Err(error),
    }
}

#[derive(Default, Clone)]
struct Usage {
    bytes: u64,
    datagrams: u64,
}

impl Usage {
    fn add(&mut self, bytes: usize) {
        self.bytes += bytes as u64;
        self.datagrams += 1;
    }
}

/// How a flow opened, which decides how its address proves that it receives there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opening {
    /// A client Initial whose server name the relay admitted.
    Handshake,
    /// A short-header packet from a new address for a device's route.
    Migration,
}

/// What a flow carried each way, and whether its client address proved that it receives there.
struct Exchange {
    opening: Opening,
    /// The address proved that it receives, which lifts the byte budget.
    validated: bool,
    /// The address proved it with a connection ID of a handshake's, which records its network.
    recorded: bool,
    received: Usage,
    sent: Usage,
    /// Device datagrams sent since the client's last datagram.
    unanswered: u32,
    /// The connection IDs of the handshakes on this flow, the device's then the client's, as
    /// the device's long-header packets carried them.
    handshakes: VecDeque<(Cid, Cid)>,
}

impl Exchange {
    fn new(opening: Opening) -> Self {
        Self {
            opening,
            validated: false,
            recorded: false,
            received: Usage::default(),
            sent: Usage::default(),
            unanswered: 0,
            handshakes: VecDeque::new(),
        }
    }

    /// Counts a datagram from the client to `dcid`, and notes whether the address proved that
    /// it receives: by sending to a connection ID the device chose in a handshake's reply, which
    /// only a client that got the reply knows, or, after a migration, by sending again once the
    /// device sent it a datagram. Answers whether the address proved it just now the first way,
    /// on a flow opened either way, the only proof that records the client's network: a spoofed
    /// migration may send again blind.
    fn client_sent(&mut self, dcid: &[u8], length: usize) -> bool {
        let records = !self.recorded && self.handshakes.iter().any(|(server, _)| server.is(dcid));
        self.recorded |= records;
        self.validated |=
            records || (self.opening == Opening::Migration && self.sent.datagrams > 0);
        self.received.add(length);
        self.unanswered = 0;
        records
    }

    /// Counts what the client sent while its handshake waited for admission.
    fn joined(&mut self, received: &Usage) {
        self.received.bytes += received.bytes;
        self.received.datagrams += received.datagrams;
        self.unanswered = 0;
    }

    /// Whether the device may send the address `length` more bytes: never more than
    /// [`MAX_DEVICE_DATAGRAMS_PER_CLIENT_DATAGRAM`] since the client's last datagram, and until
    /// the address proves that it receives, at most [`AMPLIFICATION_FACTOR`] times the bytes
    /// the client sent.
    fn allows(&self, length: usize) -> Result<(), DatagramDrop> {
        if self.unanswered >= MAX_DEVICE_DATAGRAMS_PER_CLIENT_DATAGRAM {
            return Err(DatagramDrop::Unanswered);
        }
        let within = self.validated
            || self.sent.bytes + length as u64 <= AMPLIFICATION_FACTOR * self.received.bytes;
        within.then_some(()).ok_or(DatagramDrop::Amplification)
    }

    /// Counts a device datagram that the socket took, and notes the connection IDs it carries
    /// as a long-header packet, so a client that got it finds its handshake.
    fn device_sent(&mut self, packet: &[u8]) {
        self.sent.add(packet.len());
        self.unanswered += 1;
        if let Some(header) = long_header(packet)
            && let (Some(server), Some(client)) = (Cid::new(header.scid), Cid::new(header.dcid))
            && !self
                .handshakes
                .iter()
                .any(|(known, _)| known.is(header.scid))
        {
            if self.handshakes.len() == MAX_FLOW_HANDSHAKES {
                self.handshakes.pop_front();
            }
            self.handshakes.push_back((server, client));
        }
    }

    /// Whether a client Initial to `dcid` from `scid` continues a handshake on this flow: the
    /// exact connection IDs the device's reply carried, never a route alone.
    fn continues(&self, dcid: &[u8], scid: &[u8]) -> bool {
        self.handshakes
            .iter()
            .any(|(server, client)| server.is(dcid) && client.is(scid))
    }
}

/// One device and one client address.
///
/// The relay sends one datagram per datagram the device sends through its tunnel, so a
/// malicious device can at most proxy its own bytes, attributed to it and within its bandwidth,
/// to an address that ever sent it something. The limits here keep anyone else from using an
/// honest device to amplify.
struct Flow {
    port: Arc<Port>,
    exchange: Exchange,
    /// The client network's place in the device's cap, held while the flow lasts. A handshake
    /// records the network once its address proves that it receives; a migration alone never
    /// does, so a spoofed one never fills the cap for the day.
    _reservation: NetworkReservation,
    started: Instant,
    started_at: u64,
    /// When the client last sent: only its silence ends the flow.
    active: Instant,
    _client: Slot,
    _drain: TaskTrackerToken,
}

/// How a device's packets reach it.
struct Link {
    device: String,
    name: String,
    /// Keeps the route the device's while any of its flows lasts.
    claim: Arc<QuicRouteClaim>,
    bucket: Arc<TokenBucket>,
    /// The tunnel's sender as last seen, looked up again once it is gone.
    packets: Option<PacketSender>,
}

impl Link {
    /// Sends a client's datagram to the device, on whichever tunnel it has now.
    fn forward(&mut self, shared: &Shared, packet: &Packet) -> Result<(), DatagramDrop> {
        if self.packets.as_ref().is_none_or(PacketSender::is_closed) {
            self.packets = shared
                .tunnels
                .route(&self.name)
                .filter(|route| route.device == self.device)
                .map(|route| route.packets);
        }
        let packets = self.packets.as_ref().ok_or(DatagramDrop::Offline)?;
        if !self.bucket.try_take(packet.payload.len()) {
            return Err(DatagramDrop::Bandwidth);
        }
        packets.send(packet).map_err(|_| DatagramDrop::Offline)
    }
}

/// The flows of one device.
struct DeviceFlows {
    link: Link,
    flows: HashMap<SocketAddr, Flow>,
}

impl DeviceFlows {
    fn flow(&mut self, client: SocketAddr) -> Option<(&mut Link, &mut Flow)> {
        let flow = self.flows.get_mut(&client)?;
        Some((&mut self.link, flow))
    }
}

/// Carries a client's datagram on its flow, and records the client network once a handshake's
/// address proved that it receives there.
fn ride(
    shared: &Arc<Shared>,
    link: &mut Link,
    flow: &mut Flow,
    client: SocketAddr,
    datagram: &Bytes,
    now: Instant,
) -> Result<(), DatagramDrop> {
    flow.active = now;
    if flow
        .exchange
        .client_sent(destination_cid(datagram), datagram.len())
    {
        tokio::spawn(record(Arc::clone(shared), link.device.clone(), client.ip()));
    }
    link.forward(shared, &packet(client, datagram))
}

type SharedAssembler = Arc<Mutex<InitialAssembler>>;

enum Stage {
    /// Collecting the ClientHello.
    Reading(SharedAssembler),
    /// Waiting for the client network cap, still collecting Initials to replay.
    Admitting(SharedAssembler),
    /// Refused: each later Initial hears the refusal again, once it is sealed.
    Refused(Option<Bytes>),
    /// For the relay's own endpoint.
    Relay,
    /// On the flow of this device and the client address.
    Joined(String),
}

/// A handshake by its client's first Initials: reading until [`READING_DEADLINE`] after it
/// started, admitting until [`HANDSHAKE_DEADLINE`] after, and settled for [`SETTLED_LIFETIME`].
struct Pending {
    /// Tells this handshake from an earlier one under the same key.
    generation: u64,
    port: Arc<Port>,
    started: Instant,
    expires: Instant,
    received: Usage,
    stage: Stage,
    /// The client's place among the pending, held only while reading or admitting.
    slot: Option<Slot>,
}

impl Pending {
    /// Leaves reading or admitting for `stage`, giving the places in the caps back, and stays
    /// for [`SETTLED_LIFETIME`] at the back of `settled`.
    fn settle(&mut self, key: &PendingKey, waiting: &mut usize, settled: &mut Order, stage: Stage) {
        if self.slot.take().is_some() {
            *waiting -= 1;
        }
        self.stage = stage;
        self.expires = Instant::now() + SETTLED_LIFETIME;
        settled.0.push_back((key.clone(), self.generation));
    }

    fn is_reading(&self, generation: u64) -> bool {
        self.generation == generation && matches!(self.stage, Stage::Reading(_))
    }

    fn is_admitting(&self, generation: u64) -> bool {
        self.generation == generation && matches!(self.stage, Stage::Admitting(_))
    }

    fn is_settled(&self, generation: u64) -> bool {
        self.generation == generation
            && matches!(
                self.stage,
                Stage::Refused(_) | Stage::Relay | Stage::Joined(_)
            )
    }
}

/// Handshakes in the order they entered a stage, by key and generation. One that left the stage
/// stays queued until it reaches the front or the queue is compacted.
#[derive(Default)]
struct Order(VecDeque<(PendingKey, u64)>);

impl Order {
    /// Queues a handshake of a stage that holds at most `most` at once, first dropping those
    /// that left it once twice that are queued, which costs little per handshake.
    fn push<V>(
        &mut self,
        key: PendingKey,
        generation: u64,
        most: usize,
        entries: &HashMap<PendingKey, V>,
        is: impl Fn(&V, u64) -> bool,
    ) {
        if self.0.len() >= 2 * most {
            self.0.retain(|(key, generation)| {
                entries.get(key).is_some_and(|entry| is(entry, *generation))
            });
        }
        self.0.push_back((key, generation));
    }

    /// Takes the handshake longest in the stage out of `entries`.
    fn pop_oldest<V>(
        &mut self,
        entries: &mut HashMap<PendingKey, V>,
        is: impl Fn(&V, u64) -> bool,
    ) -> Option<V> {
        while let Some((key, generation)) = self.0.pop_front() {
            if entries.get(&key).is_some_and(|entry| is(entry, generation)) {
                return entries.remove(&key);
            }
        }
        None
    }

    /// Takes the handshakes in the stage that `expired` picks out of `entries` from the front,
    /// up to the first that has not expired, for a queue in the order of expiry.
    fn pop_expired<V>(
        &mut self,
        entries: &mut HashMap<PendingKey, V>,
        is: impl Fn(&V, u64) -> bool,
        expired: impl Fn(&V) -> bool,
        mut each: impl FnMut(V),
    ) {
        while let Some((key, generation)) = self.0.front() {
            let alive = entries
                .get(key)
                .filter(|entry| is(entry, *generation))
                .map(|entry| !expired(entry));
            match alive {
                Some(true) => return,
                Some(false) => entries.remove(key).into_iter().for_each(&mut each),
                None => {}
            }
            self.0.pop_front();
        }
    }

    /// Takes the handshakes in the stage that `expired` picks out of `entries`, wherever they
    /// are queued, for a short queue in no order of expiry.
    fn remove_expired<V>(
        &mut self,
        entries: &mut HashMap<PendingKey, V>,
        is: impl Fn(&V, u64) -> bool,
        expired: impl Fn(&V) -> bool,
        mut each: impl FnMut(V),
    ) {
        self.0.retain(|(key, generation)| {
            let alive = entries
                .get(key)
                .filter(|entry| is(entry, *generation))
                .map(|entry| !expired(entry));
            if alive == Some(false) {
                entries.remove(key).into_iter().for_each(&mut each);
            }
            alive == Some(true)
        });
    }
}

struct Migration {
    generation: u64,
    port: Arc<Port>,
    expires: Instant,
    held: Vec<Bytes>,
    _client: Slot,
}

#[derive(Default)]
struct Table {
    pending: HashMap<PendingKey, Pending>,
    /// Handshakes in the order they started reading, which is the order of their deadlines,
    /// for the oldest to make room.
    reading: Order,
    /// Handshakes waiting for the client network cap, at most [`MAX_ADMISSIONS`] at once.
    admitting: Order,
    /// Handshakes in the order they settled, which is the order they expire in.
    settled: Order,
    migrations: HashMap<(SocketAddr, QuicRoute), Migration>,
    /// Handshakes reading or admitting, and migrations, which [`MAX_PENDING`] caps.
    waiting: usize,
    devices: HashMap<String, DeviceFlows>,
    /// The device each route of a device in `devices` leads to.
    routes: HashMap<QuicRoute, String>,
    flows: usize,
    generations: u64,
}

impl Table {
    fn flow(&mut self, route: &QuicRoute, client: SocketAddr) -> Option<(&mut Link, &mut Flow)> {
        let device = self.routes.get(route)?;
        self.devices.get_mut(device)?.flow(client)
    }

    fn generation(&mut self) -> u64 {
        self.generations += 1;
        self.generations
    }

    /// Makes room for one more waiting handshake or migration by dropping the handshake that
    /// has been reading the longest. False when none is reading.
    fn evict_reading(&mut self, metrics: &Metrics) -> bool {
        let Some(evicted) = self
            .reading
            .pop_oldest(&mut self.pending, Pending::is_reading)
        else {
            return false;
        };
        self.waiting -= 1;
        metrics.connection(
            Transport::Quic,
            Outcome::Overloaded,
            evicted.received.bytes,
            0,
        );
        true
    }

    /// Forgets the oldest settled handshakes while [`MAX_SETTLED`] or more are kept.
    fn evict_settled(&mut self) {
        while self.settled.0.len() >= MAX_SETTLED {
            self.settled
                .pop_oldest(&mut self.pending, Pending::is_settled);
        }
    }

    /// Forgets the handshakes past their deadline, counting those that never got an answer,
    /// without scanning more than the admitting ones besides those it forgets.
    fn sweep_pending(&mut self, metrics: &Metrics, now: Instant) {
        let Self {
            pending,
            reading,
            admitting,
            settled,
            waiting,
            ..
        } = self;
        let expired = |entry: &Pending| entry.expires <= now;
        let mut timed_out = |entry: Pending| {
            *waiting -= 1;
            metrics.connection(Transport::Quic, Outcome::Timeout, entry.received.bytes, 0);
        };
        reading.pop_expired(pending, Pending::is_reading, expired, &mut timed_out);
        admitting.remove_expired(pending, Pending::is_admitting, expired, &mut timed_out);
        settled.pop_expired(pending, Pending::is_settled, expired, drop);
    }
}

/// A flow that ended, for its log line.
struct Ended {
    device: String,
    name: String,
    client: SocketAddr,
    flow: Flow,
}

/// Where a new flow comes from.
struct Opener<'a> {
    route: &'a Route,
    claim: Arc<QuicRouteClaim>,
    client: SocketAddr,
    port: &'a Arc<Port>,
    opening: Opening,
    reservation: NetworkReservation,
}

/// A handshake to refuse once the table is unlocked.
struct Refusal {
    key: PendingKey,
    generation: u64,
    port: Arc<Port>,
    assembler: SharedAssembler,
    outcome: Outcome,
    received: u64,
    log: ConnectionLog,
}

/// What a decision leaves to do once the table is unlocked.
enum Effect {
    Done,
    /// Replays a handshake's Initials to the relay's own endpoint.
    Feed(Arc<Port>, SocketAddr, Vec<Bytes>),
    Refuse(Refusal),
}

/// What a client Initial needs once the table is unlocked.
enum Next {
    Read(SharedAssembler, u64),
    Hold(SharedAssembler),
    Repeat(Option<Bytes>, Arc<Port>),
    Feed(Arc<Port>),
    Start,
}

type DeviceAdmissions = Arc<Mutex<HashMap<String, usize>>>;

/// The admissions asking the client network cap, at most [`MAX_ADMISSIONS`] in all and
/// [`MAX_ADMISSIONS_PER_DEVICE`] per device.
struct Admissions {
    permits: Arc<Semaphore>,
    by_device: DeviceAdmissions,
}

impl Admissions {
    fn new() -> Self {
        Self {
            permits: Arc::new(Semaphore::new(MAX_ADMISSIONS)),
            by_device: DeviceAdmissions::default(),
        }
    }

    /// A place for an admission of `device`'s, unless every place or every one of the device's
    /// is taken.
    fn try_start(&self, device: &str) -> Option<AdmissionPlace> {
        let mut by_device = locked(&self.by_device);
        if by_device.get(device).copied().unwrap_or_default() >= MAX_ADMISSIONS_PER_DEVICE {
            return None;
        }
        let permit = Arc::clone(&self.permits).try_acquire_owned().ok()?;
        *by_device.entry(device.to_owned()).or_default() += 1;
        Some(AdmissionPlace {
            _permit: permit,
            device: device.to_owned(),
            by_device: Arc::clone(&self.by_device),
        })
    }
}

/// One admission's place, given back when dropped.
struct AdmissionPlace {
    _permit: OwnedSemaphorePermit,
    device: String,
    by_device: DeviceAdmissions,
}

impl Drop for AdmissionPlace {
    fn drop(&mut self) {
        let mut by_device = locked(&self.by_device);
        if let Some(running) = by_device.get_mut(&self.device) {
            *running -= 1;
            if *running == 0 {
                by_device.remove(&self.device);
            }
        }
    }
}

pub(crate) struct Udp {
    route_key: Secret,
    relay_route: QuicRoute,
    /// True once a UDP port serves, so devices hear of their routes only then.
    serving: AtomicBool,
    table: Mutex<Table>,
    /// Initials decrypted per client network.
    decryptions: RateLimit,
    /// New handshakes, once their Initial authenticates, and migrations per client network.
    openings: RateLimit,
    negotiations: RateLimit,
    pending_clients: Arc<Slots>,
    flow_clients: Arc<Slots>,
    admissions: Admissions,
    max_flows: usize,
    flows_per_device: usize,
    /// Admissions pass one permit each, so a test can hold them.
    #[cfg(test)]
    pub admission_turns: Semaphore,
}

fn derive_route(key: &Secret, kind: &[u8], id: &str) -> QuicRoute {
    let tag = key.sign(&[kind, id.as_bytes()].concat());
    let mut route = [0; ROUTE_LEN];
    for (byte, tag) in route.iter_mut().zip(tag.as_ref()) {
        *byte = *tag;
    }
    QuicRoute(route)
}

/// The destination connection ID of a client datagram's first packet.
fn destination_cid(datagram: &[u8]) -> &[u8] {
    match long_header(datagram) {
        Some(header) => header.dcid,
        None => datagram.get(1..=CONNECTION_ID_LEN).unwrap_or_default(),
    }
}

impl Udp {
    /// Routes derive from a key of their own under `key`, so they stay as long as `key` does.
    pub fn new(key: &Secret, relay_host: &str, limits: &Limits) -> Self {
        let route_key = key.derive(ROUTE_KEY_PURPOSE);
        let openings = limits.initials_per_ip_per_minute;
        Self {
            relay_route: derive_route(&route_key, RELAY_ROUTE, relay_host),
            route_key,
            serving: AtomicBool::new(false),
            table: Mutex::default(),
            decryptions: RateLimit::new(openings.saturating_mul(DECRYPTIONS_PER_OPENING), MINUTE),
            openings: RateLimit::new(openings, MINUTE),
            negotiations: RateLimit::new(NEGOTIATIONS_PER_IP_PER_MINUTE, MINUTE),
            pending_clients: Slots::new(PENDING_PER_CLIENT),
            flow_clients: Slots::new(limits.flows_per_client),
            admissions: Admissions::new(),
            max_flows: limits.max_flows,
            flows_per_device: limits.flows_per_device,
            #[cfg(test)]
            admission_turns: Semaphore::new(Semaphore::MAX_PERMITS),
        }
    }

    fn table(&self) -> MutexGuard<'_, Table> {
        locked(&self.table)
    }

    /// The route of the relay's own endpoint, whose connection IDs carry it.
    #[cfg(test)]
    pub fn relay_route(&self) -> &QuicRoute {
        &self.relay_route
    }

    /// The route of `device`'s connection IDs: the same on every tunnel, and across restarts
    /// while the relay keeps its key. None until a UDP port serves, and in the unlikely case
    /// that it is the relay's own.
    pub fn device_route(&self, device: &str) -> Option<QuicRoute> {
        let route = derive_route(&self.route_key, DEVICE_ROUTE, device);
        (self.serving.load(Ordering::Relaxed) && route != self.relay_route).then_some(route)
    }

    /// Takes one datagram a client sent to `port`.
    pub fn client_datagram(
        &self,
        shared: &Arc<Shared>,
        port: &Arc<Port>,
        client: SocketAddr,
        datagram: Bytes,
    ) {
        let routed = match classify(&datagram) {
            Classified::Initial { dcid, scid, routed } => match PendingKey::new(client, dcid, scid)
            {
                Some(key) => self.initial(shared, port, key, routed, &datagram),
                None => Err(DatagramDrop::Invalid),
            },
            Classified::Handshake(route) => {
                self.routed(shared, port, client, route, &datagram, false)
            }
            Classified::Short(route) => self.routed(shared, port, client, route, &datagram, true),
            Classified::VersionNegotiate => self.negotiate(port, client, &datagram),
            Classified::Drop => Err(DatagramDrop::Invalid),
        };
        if let Err(reason) = routed {
            shared.metrics.datagram_dropped(reason);
        }
    }

    /// A client Initial: one of a handshake under way, the exact continuation of a handshake
    /// the device or the relay's endpoint answered, or the first of a new one. Decryption,
    /// sealing and sending happen with the table unlocked.
    fn initial(
        &self,
        shared: &Arc<Shared>,
        port: &Arc<Port>,
        key: PendingKey,
        routed: Option<QuicRoute>,
        datagram: &Bytes,
    ) -> Result<(), DatagramDrop> {
        let now = Instant::now();
        let next = {
            let mut table = self.table();
            let Table {
                pending,
                devices,
                routes,
                ..
            } = &mut *table;
            match pending.get_mut(&key) {
                Some(entry) => {
                    entry.received.add(datagram.len());
                    match &entry.stage {
                        Stage::Reading(assembler) => {
                            Next::Read(Arc::clone(assembler), entry.generation)
                        }
                        Stage::Admitting(assembler) => Next::Hold(Arc::clone(assembler)),
                        Stage::Refused(refusal) => {
                            Next::Repeat(refusal.clone(), Arc::clone(&entry.port))
                        }
                        Stage::Relay => Next::Feed(Arc::clone(&entry.port)),
                        Stage::Joined(device) => {
                            let (link, flow) = devices
                                .get_mut(device)
                                .and_then(|device| device.flow(key.client))
                                .ok_or(DatagramDrop::Unroutable)?;
                            return ride(shared, link, flow, key.client, datagram, now);
                        }
                    }
                }
                None if routed.as_ref() == Some(&self.relay_route) => {
                    match port.replies.continues(&key) {
                        true => Next::Feed(Arc::clone(port)),
                        false => Next::Start,
                    }
                }
                None => {
                    let continued = routed
                        .as_ref()
                        .and_then(|route| routes.get(route))
                        .and_then(|device| devices.get_mut(device))
                        .and_then(|device| device.flow(key.client))
                        .filter(|(_, flow)| {
                            flow.exchange
                                .continues(key.dcid.as_slice(), key.scid.as_slice())
                        });
                    if let Some((link, flow)) = continued {
                        return ride(shared, link, flow, key.client, datagram, now);
                    }
                    Next::Start
                }
            }
        };
        match next {
            Next::Read(assembler, generation) => {
                let hello = locked(&assembler).push(datagram);
                if hello != ClientHello::Incomplete {
                    let effect = self.decide(shared, &mut self.table(), &key, generation, hello);
                    self.apply(shared, effect);
                }
                Ok(())
            }
            Next::Hold(assembler) => {
                locked(&assembler).push(datagram);
                Ok(())
            }
            Next::Repeat(refusal, port) => match refusal {
                Some(refusal) => send(&port, &refusal, key.client).map(drop),
                None => Ok(()),
            },
            Next::Feed(port) => feed(&port, key.client, datagram),
            Next::Start => self.start(shared, port, key, datagram),
        }
    }

    /// A client's first Initial of a handshake: decrypted only within its network's decryption
    /// budget, and counted against its network's handshakes and the pending caps only once it
    /// authenticates.
    fn start(
        &self,
        shared: &Arc<Shared>,
        port: &Arc<Port>,
        key: PendingKey,
        datagram: &Bytes,
    ) -> Result<(), DatagramDrop> {
        if shared.draining.is_cancelled() {
            return Err(DatagramDrop::Draining);
        }
        let client_key = ClientKey::new(key.client.ip());
        if !self.decryptions.allow(&client_key) {
            return Err(DatagramDrop::RateLimited);
        }
        let (assembler, hello) = InitialAssembler::start(datagram).ok_or(DatagramDrop::Invalid)?;
        if !self.openings.allow(&client_key) {
            return Err(DatagramDrop::RateLimited);
        }
        let slot = self
            .pending_clients
            .try_acquire(&client_key)
            .ok_or(DatagramDrop::Overloaded)?;
        let effect = {
            let mut table = self.table();
            if table.pending.contains_key(&key) {
                return Ok(());
            }
            if table.waiting >= MAX_PENDING && !table.evict_reading(&shared.metrics) {
                return Err(DatagramDrop::Overloaded);
            }
            table.evict_settled();
            let generation = table.generation();
            let now = Instant::now();
            let mut received = Usage::default();
            received.add(datagram.len());
            table.pending.insert(
                key.clone(),
                Pending {
                    generation,
                    port: Arc::clone(port),
                    started: now,
                    expires: now + READING_DEADLINE,
                    received,
                    stage: Stage::Reading(Arc::new(Mutex::new(assembler))),
                    slot: Some(slot),
                },
            );
            table.waiting += 1;
            let Table {
                pending, reading, ..
            } = &mut *table;
            reading.push(
                key.clone(),
                generation,
                MAX_PENDING,
                pending,
                Pending::is_reading,
            );
            match hello {
                ClientHello::Incomplete => Effect::Done,
                hello => self.decide(shared, &mut table, &key, generation, hello),
            }
        };
        self.apply(shared, effect);
        Ok(())
    }

    /// Acts on a whole ClientHello as the TCP router does, up to the client network cap, which
    /// runs in a task of its own once the flow caps leave room.
    fn decide(
        &self,
        shared: &Arc<Shared>,
        table: &mut Table,
        key: &PendingKey,
        generation: u64,
        hello: ClientHello,
    ) -> Effect {
        let Table {
            pending,
            admitting,
            settled,
            waiting,
            devices,
            flows,
            ..
        } = table;
        let Some(entry) = pending
            .get_mut(key)
            .filter(|entry| entry.is_reading(generation))
        else {
            return Effect::Done;
        };
        let Stage::Reading(assembler) = &entry.stage else {
            return Effect::Done;
        };
        let assembler = Arc::clone(assembler);
        let mut log = ConnectionLog::default();
        let destination = match hello {
            ClientHello::ServerName(sni) => destination(shared, &sni, &mut log),
            ClientHello::NoServerName => Err(Outcome::NoServerName),
            ClientHello::Incomplete | ClientHello::Invalid => Err(Outcome::Invalid),
        };
        let device = match destination {
            Ok(Destination::Relay) => {
                entry.settle(key, waiting, settled, Stage::Relay);
                shared
                    .metrics
                    .connection(Transport::Quic, Outcome::Api, 0, 0);
                let datagrams = locked(&assembler).take_datagrams();
                return Effect::Feed(Arc::clone(&entry.port), key.client, datagrams);
            }
            Ok(Destination::Apex(_)) => Err(Outcome::Apex),
            Ok(Destination::Device(route)) => route
                .quic_route
                .clone()
                .map(|claim| (route, claim))
                .ok_or(Outcome::Offline),
            Err(outcome) => Err(outcome),
        };
        let admission = device.and_then(|(route, claim)| {
            self.has_room(devices, *flows, &route.device, key.client)
                .then_some((route, claim))
                .ok_or(Outcome::Overloaded)
        });
        let (route, claim) = match admission {
            Ok(admission) => admission,
            Err(outcome) => {
                entry.settle(key, waiting, settled, Stage::Refused(None));
                return refusal(key, entry, assembler, outcome, log);
            }
        };
        let Some(permit) = self.admissions.try_start(&route.device) else {
            if pending.remove(key).is_some() {
                *waiting -= 1;
            }
            shared
                .metrics
                .datagram_dropped(DatagramDrop::AdmissionsBusy);
            return Effect::Done;
        };
        entry.stage = Stage::Admitting(assembler);
        entry.expires = entry.started + HANDSHAKE_DEADLINE;
        admitting.push(
            key.clone(),
            generation,
            MAX_ADMISSIONS,
            pending,
            Pending::is_admitting,
        );
        tokio::spawn(admit(
            Arc::clone(shared),
            key.clone(),
            generation,
            route,
            claim,
            permit,
        ));
        Effect::Done
    }

    /// Whether a flow of `device` and `client` is open or fits under the relay's and the
    /// device's caps. The cap per client address is taken when the flow opens.
    fn has_room(
        &self,
        devices: &HashMap<String, DeviceFlows>,
        flows: usize,
        device: &str,
        client: SocketAddr,
    ) -> bool {
        match devices.get(device) {
            Some(device) if device.flows.contains_key(&client) => true,
            Some(device) => flows < self.max_flows && device.flows.len() < self.flows_per_device,
            None => flows < self.max_flows,
        }
    }

    /// Opens or joins the flow of a handshake the client network cap answered, unless the
    /// handshake expired or started again meanwhile.
    fn admitted(
        &self,
        shared: &Arc<Shared>,
        key: &PendingKey,
        generation: u64,
        route: &Route,
        claim: Arc<QuicRouteClaim>,
        reservation: Option<NetworkReservation>,
    ) {
        let effect = self.join(
            shared,
            &mut self.table(),
            key,
            generation,
            route,
            claim,
            reservation,
        );
        self.apply(shared, effect);
    }

    #[expect(clippy::too_many_arguments)]
    fn join(
        &self,
        shared: &Arc<Shared>,
        table: &mut Table,
        key: &PendingKey,
        generation: u64,
        route: &Route,
        claim: Arc<QuicRouteClaim>,
        reservation: Option<NetworkReservation>,
    ) -> Effect {
        let Table {
            pending,
            settled,
            waiting,
            ..
        } = table;
        let Some(entry) = pending
            .get_mut(key)
            .filter(|entry| entry.generation == generation)
        else {
            return Effect::Done;
        };
        let Stage::Admitting(assembler) = &entry.stage else {
            return Effect::Done;
        };
        let assembler = Arc::clone(assembler);
        let port = Arc::clone(&entry.port);
        let log = ConnectionLog {
            name: Some(route.name.clone()),
            device: Some(route.device.clone()),
        };
        let Some(reservation) = reservation else {
            entry.settle(key, waiting, settled, Stage::Refused(None));
            return refusal(key, entry, assembler, Outcome::Capped, log);
        };
        if shared.draining.is_cancelled() {
            if pending
                .remove(key)
                .is_some_and(|entry| entry.slot.is_some())
            {
                *waiting -= 1;
            }
            shared.metrics.datagram_dropped(DatagramDrop::Draining);
            return Effect::Done;
        }
        let opener = Opener {
            route,
            claim,
            client: key.client,
            port: &port,
            opening: Opening::Handshake,
            reservation,
        };
        let opened = self.open(shared, table, opener);
        let Table {
            pending,
            settled,
            waiting,
            devices,
            ..
        } = table;
        let Some(entry) = pending.get_mut(key) else {
            return Effect::Done;
        };
        if !opened {
            entry.settle(key, waiting, settled, Stage::Refused(None));
            return refusal(key, entry, assembler, Outcome::Overloaded, log);
        }
        entry.settle(key, waiting, settled, Stage::Joined(route.device.clone()));
        let Some((link, flow)) = devices
            .get_mut(&route.device)
            .and_then(|device| device.flow(key.client))
        else {
            return Effect::Done;
        };
        flow.exchange.joined(&entry.received);
        flow.active = Instant::now();
        for datagram in locked(&assembler).take_datagrams() {
            if let Err(reason) = link.forward(shared, &packet(key.client, &datagram)) {
                shared.metrics.datagram_dropped(reason);
            }
        }
        Effect::Done
    }

    /// Opens the flow of `opener`'s device and client, or finds it open. False when a cap
    /// refuses it.
    fn open(&self, shared: &Shared, table: &mut Table, opener: Opener<'_>) -> bool {
        let Opener {
            route,
            claim,
            client,
            port,
            opening,
            reservation,
        } = opener;
        if !self.has_room(&table.devices, table.flows, &route.device, client) {
            return false;
        }
        if table
            .devices
            .get(&route.device)
            .is_some_and(|device| device.flows.contains_key(&client))
        {
            return true;
        }
        let Some(slot) = self.flow_clients.try_acquire(&ClientKey::new(client.ip())) else {
            return false;
        };
        table
            .routes
            .insert(claim.route().clone(), route.device.clone());
        let device = table
            .devices
            .entry(route.device.clone())
            .or_insert_with(|| DeviceFlows {
                link: Link {
                    device: route.device.clone(),
                    name: route.name.clone(),
                    claim,
                    bucket: Arc::clone(&route.bucket),
                    packets: Some(route.packets.clone()),
                },
                flows: HashMap::new(),
            });
        let now = Instant::now();
        device.flows.insert(
            client,
            Flow {
                port: Arc::clone(port),
                exchange: Exchange::new(opening),
                _reservation: reservation,
                started: now,
                started_at: unix_now(),
                active: now,
                _client: slot,
                _drain: shared.tasks.token(),
            },
        );
        table.flows += 1;
        shared.metrics.flow_opened();
        true
    }

    /// A Handshake or short-header packet, which rides the flow of its route's device and its
    /// address. A short header from an address without one may open a migration.
    fn routed(
        &self,
        shared: &Arc<Shared>,
        port: &Arc<Port>,
        client: SocketAddr,
        route: QuicRoute,
        datagram: &Bytes,
        short: bool,
    ) -> Result<(), DatagramDrop> {
        if route == self.relay_route {
            return feed(port, client, datagram);
        }
        let mut table = self.table();
        if let Some((link, flow)) = table.flow(&route, client) {
            return ride(shared, link, flow, client, datagram, Instant::now());
        }
        if !short {
            return Err(DatagramDrop::Unroutable);
        }
        self.migrate(shared, port, &mut table, client, route, datagram)
    }

    /// Holds a short header from a new address while the client network cap decides on the
    /// address's network, as on a new handshake.
    fn migrate(
        &self,
        shared: &Arc<Shared>,
        port: &Arc<Port>,
        table: &mut Table,
        client: SocketAddr,
        quic_route: QuicRoute,
        datagram: &Bytes,
    ) -> Result<(), DatagramDrop> {
        let key = (client, quic_route);
        if let Some(migration) = table.migrations.get_mut(&key) {
            if migration.held.len() < MAX_HELD {
                migration.held.push(datagram.clone());
            }
            return Ok(());
        }
        if shared.draining.is_cancelled() {
            return Err(DatagramDrop::Draining);
        }
        let route = shared
            .tunnels
            .by_quic_route(&key.1)
            .ok_or(DatagramDrop::Unroutable)?;
        let claim = route.quic_route.clone().ok_or(DatagramDrop::Unroutable)?;
        let client_key = ClientKey::new(client.ip());
        if !self.openings.allow(&client_key) {
            return Err(DatagramDrop::RateLimited);
        }
        if !self.has_room(&table.devices, table.flows, &route.device, client) {
            return Err(DatagramDrop::Overloaded);
        }
        let slot = self
            .pending_clients
            .try_acquire(&client_key)
            .ok_or(DatagramDrop::Overloaded)?;
        let permit = self
            .admissions
            .try_start(&route.device)
            .ok_or(DatagramDrop::AdmissionsBusy)?;
        if table.waiting >= MAX_PENDING && !table.evict_reading(&shared.metrics) {
            return Err(DatagramDrop::Overloaded);
        }
        let generation = table.generation();
        table.migrations.insert(
            key,
            Migration {
                generation,
                port: Arc::clone(port),
                expires: Instant::now() + HANDSHAKE_DEADLINE,
                held: vec![datagram.clone()],
                _client: slot,
            },
        );
        table.waiting += 1;
        tokio::spawn(migrate(
            Arc::clone(shared),
            client,
            generation,
            route,
            claim,
            permit,
        ));
        Ok(())
    }

    fn migrated(
        &self,
        shared: &Arc<Shared>,
        client: SocketAddr,
        generation: u64,
        route: &Route,
        claim: Arc<QuicRouteClaim>,
        reservation: Option<NetworkReservation>,
    ) {
        let mut table = self.table();
        let key = (client, claim.route().clone());
        if table
            .migrations
            .get(&key)
            .is_none_or(|migration| migration.generation != generation)
        {
            return;
        }
        let Some(migration) = table.migrations.remove(&key) else {
            return;
        };
        table.waiting -= 1;
        let refused = match reservation {
            None => Some(Outcome::Capped),
            Some(_) if shared.draining.is_cancelled() => {
                return shared.metrics.datagram_dropped(DatagramDrop::Draining);
            }
            Some(reservation) => {
                let opener = Opener {
                    route,
                    claim,
                    client,
                    port: &migration.port,
                    opening: Opening::Migration,
                    reservation,
                };
                (!self.open(shared, &mut table, opener)).then_some(Outcome::Overloaded)
            }
        };
        if let Some(outcome) = refused {
            let held: usize = migration.held.iter().map(Bytes::len).sum();
            shared
                .metrics
                .connection(Transport::Quic, outcome, held as u64, 0);
            debug!(
                client = %client.ip(),
                name = route.name,
                transport = Transport::Quic.label(),
                end = outcome.label(),
                CONNECTION_CLOSED
            );
            return;
        }
        let now = Instant::now();
        let Some((link, flow)) = table.flow(&key.1, client) else {
            return;
        };
        for datagram in &migration.held {
            if let Err(reason) = ride(shared, link, flow, client, datagram, now) {
                shared.metrics.datagram_dropped(reason);
            }
        }
    }

    fn negotiate(
        &self,
        port: &Port,
        client: SocketAddr,
        datagram: &[u8],
    ) -> Result<(), DatagramDrop> {
        if !self.negotiations.allow(&ClientKey::new(client.ip())) {
            return Err(DatagramDrop::RateLimited);
        }
        let answer = version_negotiation(datagram).ok_or(DatagramDrop::Invalid)?;
        send(port, &answer, client).map(drop)
    }

    /// Sends a packet the device sent through its tunnel, only to an address with a live flow
    /// for it, and only within the flow's budget.
    pub fn device_packet(&self, shared: &Shared, device: &str, packet: Packet) {
        if let Err(reason) = self.send_to_client(device, &packet) {
            shared.metrics.datagram_dropped(reason);
        }
    }

    /// Checks the flow's budget and sends with the table locked, which a send that never waits
    /// allows, so the packet counts against the very flow that allowed it, once the socket took
    /// it.
    fn send_to_client(&self, device: &str, packet: &Packet) -> Result<(), DatagramDrop> {
        let mut table = self.table();
        let (link, flow) = table
            .devices
            .get_mut(device)
            .and_then(|device| device.flow(packet.client))
            .ok_or(DatagramDrop::Unroutable)?;
        flow.exchange.allows(packet.payload.len())?;
        if !link.bucket.try_take(packet.payload.len()) {
            return Err(DatagramDrop::Bandwidth);
        }
        send(&flow.port, &packet.payload, packet.client)?;
        flow.exchange.device_sent(&packet.payload);
        Ok(())
    }

    /// Carries the packets `device` sends through its tunnel until the tunnel ends.
    pub async fn carry(&self, shared: &Shared, device: &str, mut packets: PacketReceiver) {
        while let Some(packet) = packets.recv().await {
            self.device_packet(shared, device, packet);
        }
    }

    fn apply(&self, shared: &Shared, effect: Effect) {
        match effect {
            Effect::Done => {}
            Effect::Feed(port, client, datagrams) => {
                for datagram in datagrams {
                    if let Err(reason) = feed(&port, client, &datagram) {
                        shared.metrics.datagram_dropped(reason);
                    }
                }
            }
            Effect::Refuse(refusal) => self.refuse(shared, refusal),
        }
    }

    /// Answers a handshake with the relay-built Initial that closes it with `access_denied`, as
    /// the TCP router answers with the TLS alert, and keeps the answer for the handshake's
    /// later Initials until it expires.
    fn refuse(&self, shared: &Shared, refusal: Refusal) {
        let Refusal {
            key,
            generation,
            port,
            assembler,
            outcome,
            received,
            log,
        } = refusal;
        let sealed = match locked(&assembler).refusal() {
            Ok(sealed) => Some(Bytes::copy_from_slice(sealed)),
            Err(error) => {
                warn!(%error, "sealing a QUIC refusal failed");
                None
            }
        };
        let sent = sealed
            .as_ref()
            .and_then(|sealed| send(&port, sealed, key.client).ok())
            .unwrap_or_default();
        if let Some(entry) = self.table().pending.get_mut(&key)
            && entry.generation == generation
            && matches!(entry.stage, Stage::Refused(None))
        {
            entry.stage = Stage::Refused(sealed);
        }
        shared
            .metrics
            .connection(Transport::Quic, outcome, received, sent as u64);
        debug!(
            client = %key.client.ip(),
            name = log.name,
            transport = Transport::Quic.label(),
            end = outcome.label(),
            CONNECTION_CLOSED
        );
    }

    /// Forgets handshakes and migrations past their deadline, counting those that never got an
    /// answer, and ends the flows whose client has been silent since `now` minus
    /// [`FLOW_IDLE_TIMEOUT`].
    fn sweep(&self, shared: &Shared, now: Instant) {
        let ended = {
            let mut table = self.table();
            table.sweep_pending(&shared.metrics, now);
            let Table {
                migrations,
                waiting,
                ..
            } = &mut *table;
            migrations.retain(|_, migration| {
                let alive = migration.expires > now;
                if !alive {
                    *waiting -= 1;
                }
                alive
            });
            take_flows(&mut table, |flow| {
                now.saturating_duration_since(flow.active) >= FLOW_IDLE_TIMEOUT
            })
        };
        for ended in ended {
            end(shared, ended, Outcome::Spliced);
        }
    }

    /// Ends every flow, as the relay closes.
    pub fn close(&self, shared: &Shared) {
        let ended = take_flows(&mut self.table(), |_| true);
        for ended in ended {
            end(shared, ended, Outcome::Failed);
        }
    }

    /// Ends every flow as though it idled out.
    #[cfg(test)]
    pub fn expire(&self, shared: &Shared) {
        self.sweep(shared, Instant::now() + FLOW_IDLE_TIMEOUT);
    }

    /// Sweeps as though `after` had passed since the oldest handshake started.
    #[cfg(test)]
    pub fn sweep_after_start(&self, shared: &Shared, after: Duration) {
        let started = self
            .table()
            .pending
            .values()
            .map(|entry| entry.started)
            .min();
        self.sweep(shared, started.unwrap_or_else(Instant::now) + after);
    }

    /// Handshakes reading or admitting, and migrations admitting.
    #[cfg(test)]
    pub fn waiting(&self) -> usize {
        self.table().waiting
    }

    /// Waits for a test to let an admission through.
    async fn admission_turn(&self) {
        #[cfg(test)]
        if let Ok(turn) = self.admission_turns.acquire().await {
            turn.forget();
        }
    }

    /// Admissions asking the client network cap now.
    #[cfg(test)]
    pub fn admitting(&self) -> usize {
        MAX_ADMISSIONS - self.admissions.permits.available_permits()
    }

    /// Takes every admission permit left, as though that many admissions ran.
    #[cfg(test)]
    pub fn occupy_admissions(&self) -> Option<OwnedSemaphorePermit> {
        let left = u32::try_from(self.admissions.permits.available_permits()).ok()?;
        Arc::clone(&self.admissions.permits)
            .try_acquire_many_owned(left)
            .ok()
    }
}

fn packet(client: SocketAddr, datagram: &Bytes) -> Packet {
    Packet {
        client,
        payload: datagram.clone(),
    }
}

fn feed(port: &Port, client: SocketAddr, datagram: &Bytes) -> Result<(), DatagramDrop> {
    match port.relay.feed(client, datagram.clone()) {
        true => Ok(()),
        false => Err(DatagramDrop::Overloaded),
    }
}

fn send(port: &Port, datagram: &[u8], client: SocketAddr) -> Result<usize, DatagramDrop> {
    port.socket
        .try_send_to(datagram, client)
        .map_err(|_| DatagramDrop::Unsent)
}

/// Leaves a refused handshake to answer once the table is unlocked.
fn refusal(
    key: &PendingKey,
    entry: &Pending,
    assembler: SharedAssembler,
    outcome: Outcome,
    log: ConnectionLog,
) -> Effect {
    Effect::Refuse(Refusal {
        key: key.clone(),
        generation: entry.generation,
        port: Arc::clone(&entry.port),
        assembler,
        outcome,
        received: entry.received.bytes,
        log,
    })
}

/// Takes the flows `ended` picks out of `table`, and forgets the devices left without one.
fn take_flows(table: &mut Table, mut ended: impl FnMut(&Flow) -> bool) -> Vec<Ended> {
    let mut taken = Vec::new();
    let Table {
        devices,
        routes,
        flows,
        ..
    } = table;
    devices.retain(|_, device| {
        for (client, flow) in device.flows.extract_if(|_, flow| ended(flow)) {
            taken.push(Ended {
                device: device.link.device.clone(),
                name: device.link.name.clone(),
                client,
                flow,
            });
        }
        let keep = !device.flows.is_empty();
        if !keep {
            routes.remove(device.link.claim.route());
        }
        keep
    });
    *flows -= taken.len();
    taken
}

/// Counts a flow that ended and logs it as the TCP router logs a client connection.
fn end(shared: &Shared, ended: Ended, outcome: Outcome) {
    let Ended {
        device,
        name,
        client,
        flow,
    } = ended;
    let (bytes_in, bytes_out) = (flow.exchange.received.bytes, flow.exchange.sent.bytes);
    shared
        .metrics
        .connection(Transport::Quic, outcome, bytes_in, bytes_out);
    shared.metrics.flow_closed();
    let duration_ms =
        u64::try_from(flow.active.duration_since(flow.started).as_millis()).unwrap_or(u64::MAX);
    info!(
        device,
        name,
        client = %client.ip(),
        transport = Transport::Quic.label(),
        location = %*shared.location.borrow(),
        started_at = flow.started_at,
        duration_ms,
        bytes_in,
        bytes_out,
        end = outcome.label(),
        CLIENT_CONNECTION
    );
}

/// Asks the client network cap about a handshake's network, holding one of the admission
/// permits until the answer took effect.
async fn admit(
    shared: Arc<Shared>,
    key: PendingKey,
    generation: u64,
    route: Route,
    claim: Arc<QuicRouteClaim>,
    permit: AdmissionPlace,
) {
    shared.udp.admission_turn().await;
    let reservation = shared
        .network_cap
        .reserve(&shared.registry, &route.device, key.client.ip(), unix_now())
        .await;
    shared
        .udp
        .admitted(&shared, &key, generation, &route, claim, reservation);
    drop(permit);
}

async fn migrate(
    shared: Arc<Shared>,
    client: SocketAddr,
    generation: u64,
    route: Route,
    claim: Arc<QuicRouteClaim>,
    permit: AdmissionPlace,
) {
    shared.udp.admission_turn().await;
    let reservation = shared
        .network_cap
        .reserve(&shared.registry, &route.device, client.ip(), unix_now())
        .await;
    shared
        .udp
        .migrated(&shared, client, generation, &route, claim, reservation);
    drop(permit);
}

/// Records a client network once its flow's address proved that it receives there. Unrecorded,
/// the network keeps the place the flow's reservation holds until the flow ends.
async fn record(shared: Arc<Shared>, device: String, ip: IpAddr) {
    if !shared
        .network_cap
        .admit(&shared.registry, &device, ip, unix_now())
        .await
    {
        debug!(
            device,
            client = %ip,
            "client network not recorded; its flow keeps its place in the cap"
        );
    }
}

/// Puts the relay's own QUIC endpoint behind `socket`, issuing connection IDs that bear its
/// route, and lets devices hear of their routes from then on.
pub(crate) fn port(
    shared: &Arc<Shared>,
    socket: UdpSocket,
    server: ServerConfig,
) -> io::Result<(Arc<Port>, Endpoint)> {
    let socket = Arc::new(socket);
    let generator =
        RoutedCidGenerator::new(shared.udp.relay_route.clone()).map_err(io::Error::other)?;
    let mut config = EndpointConfig::default();
    config.cid_generator(move || Box::new(generator.clone()));
    let replies = Arc::<RelayReplies>::default();
    let sink = UdpSink {
        socket: Arc::clone(&socket),
        replies: Arc::clone(&replies),
        shared: Arc::clone(shared),
    };
    let (relay, feed) = virtual_socket(socket.local_addr()?, sink);
    let endpoint =
        Endpoint::new_with_abstract_socket(config, Some(server), relay, Arc::new(TokioRuntime))?;
    let port = Port {
        socket,
        relay: feed,
        replies,
    };
    shared.udp.serving.store(true, Ordering::Relaxed);
    Ok((Arc::new(port), endpoint))
}

/// Takes the datagrams of one port until the relay closes.
pub(crate) async fn receive(shared: Arc<Shared>, port: Arc<Port>) {
    let mut buffer = vec![0; RECEIVE_BUFFER];
    loop {
        let received = tokio::select! {
            () = shared.closing.cancelled() => return,
            received = port.socket.recv_from(&mut buffer) => received,
        };
        match received {
            Ok((length, client)) => {
                let datagram = Bytes::copy_from_slice(&buffer[..length]);
                shared.udp.client_datagram(&shared, &port, client, datagram);
            }
            Err(error) => {
                warn!(%error, "receiving a datagram failed");
                sleep(RECEIVE_BACKOFF).await;
            }
        }
    }
}

/// Expires handshakes and idle flows until the relay closes.
pub(crate) async fn sweep(shared: Arc<Shared>) {
    let mut ticks = interval(SWEEP_INTERVAL);
    loop {
        tokio::select! {
            () = shared.closing.cancelled() => return,
            _ = ticks.tick() => shared.udp.sweep(&shared, Instant::now()),
        }
    }
}

/// Accepts device tunnels on the relay's own endpoint behind one port, each under the caps a
/// tunnel over TCP counts against, until the relay closes.
pub(crate) async fn accept_tunnels(shared: Arc<Shared>, endpoint: Endpoint) {
    loop {
        let incoming = tokio::select! {
            () = shared.closing.cancelled() => break,
            incoming = endpoint.accept() => incoming,
        };
        let Some(incoming) = incoming else {
            break;
        };
        let peer = incoming.remote_address();
        let admitted = Admission::try_new(&shared, peer.ip())
            .zip(Handshake::acquire(&shared, Some(peer)))
            .filter(|_| !shared.draining.is_cancelled());
        let Some((admission, handshake)) = admitted else {
            incoming.refuse();
            shared
                .metrics
                .connection(Transport::Quic, Outcome::Overloaded, 0, 0);
            continue;
        };
        let device = quic_device(incoming, shared.config.relay_host.clone());
        tokio::spawn(serve_tunnel(
            Arc::clone(&shared),
            device,
            handshake,
            Some(admission),
            Some(peer),
            TunnelKind::Quic,
        ));
    }
    endpoint.close(CLOSE_DONE, &[]);
}

async fn quic_device(incoming: Incoming, relay_host: String) -> Result<PendingDevice, TunnelEnd> {
    let connection = incoming.await.map_err(|_| TunnelEnd::HandshakeFailed)?;
    accept_quic(connection, &relay_host)
        .await
        .map_err(handshake_end)
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        io::{self, ErrorKind},
        net::{Ipv4Addr, SocketAddr},
        sync::atomic::Ordering,
    };

    use test_case::test_case;

    use super::{
        AMPLIFICATION_FACTOR, Exchange, MAX_DEVICE_DATAGRAMS_PER_CLIENT_DATAGRAM, Opening, Order,
        PendingKey, Udp, full_is_dropped,
    };
    use crate::{config::Limits, metrics::DatagramDrop, secret::Secret};

    const RELAY_HOST: &str = "relay.test";
    const DEVICE: &str = "Vkdap1RjR0wChd9dvyvKtz";
    const OTHER_DEVICE: &str = "Wkdap1RjR0wChd9dvyvKtz";
    const LONG_INITIAL: u8 = 0xc0;
    const SHORT_HEADER: u8 = 0x40;
    const SMALL: usize = 50;
    const FULL: usize = 1200;
    const SERVER_CID: [u8; 16] = [7; 16];
    const CLIENT_CID: [u8; 8] = [9; 8];
    const OTHER_CID: [u8; 16] = [8; 16];
    const MOST: u16 = 4;
    const FIRST: u16 = 1;
    const SECOND: u16 = 2;
    const THIRD: u16 = 3;
    const RESTARTED: u64 = 9;

    fn serving(key: &Secret) -> Udp {
        let udp = Udp::new(key, RELAY_HOST, &Limits::default());
        udp.serving.store(true, Ordering::Relaxed);
        udp
    }

    #[test]
    fn routes_follow_the_key_and_stay_apart() {
        let key = Secret::random().unwrap();
        let udp = serving(&key);
        let restarted = serving(&key);
        let rekeyed = serving(&Secret::random().unwrap());

        let route = udp.device_route(DEVICE).unwrap();

        assert_eq!(restarted.device_route(DEVICE), Some(route.clone()));
        assert_eq!(restarted.relay_route(), udp.relay_route());
        assert_ne!(udp.device_route(OTHER_DEVICE), Some(route.clone()));
        assert_ne!(rekeyed.device_route(DEVICE), Some(route.clone()));
        assert_ne!(udp.relay_route(), &route);
    }

    #[test]
    fn no_device_hears_of_a_route_before_a_port_serves() {
        let udp = Udp::new(&Secret::random().unwrap(), RELAY_HOST, &Limits::default());
        assert_eq!(udp.device_route(DEVICE), None);
    }

    /// A long-header packet of the device's, with its connection ID and the client's.
    fn device_long_header(length: usize) -> Vec<u8> {
        let mut packet = vec![LONG_INITIAL, 0, 0, 0, 1, CLIENT_CID.len() as u8];
        packet.extend_from_slice(&CLIENT_CID);
        packet.push(SERVER_CID.len() as u8);
        packet.extend_from_slice(&SERVER_CID);
        packet.resize(length, 0);
        packet
    }

    fn sent(exchange: &mut Exchange, length: usize) {
        exchange.device_sent(&device_long_header(length));
    }

    #[test_case(Opening::Handshake ; "handshake")]
    #[test_case(Opening::Migration ; "migration")]
    fn an_unproven_address_gets_three_bytes_per_byte_it_sent(opening: Opening) {
        let mut exchange = Exchange::new(opening);
        exchange.client_sent(&OTHER_CID, SMALL);
        let budget = AMPLIFICATION_FACTOR as usize * SMALL;

        assert_eq!(exchange.allows(budget), Ok(()));
        sent(&mut exchange, budget);
        assert_eq!(exchange.allows(1), Err(DatagramDrop::Amplification));
    }

    #[test_case(Opening::Handshake, &SERVER_CID, true ; "handshake_to_the_device_s_connection_id")]
    #[test_case(Opening::Migration, &OTHER_CID, false ; "migration_after_a_reply")]
    fn a_proven_address_is_past_the_byte_budget(opening: Opening, dcid: &[u8], records: bool) {
        let mut exchange = Exchange::new(opening);
        exchange.client_sent(&OTHER_CID, FULL);
        sent(&mut exchange, FULL);

        assert_eq!(exchange.client_sent(dcid, SMALL), records);
        assert_eq!(
            exchange.allows(AMPLIFICATION_FACTOR as usize * FULL),
            Ok(())
        );
        assert!(!exchange.client_sent(dcid, SMALL));
    }

    #[test]
    fn a_migrated_flow_records_its_network_only_once_a_handshake_on_it_proves_the_address() {
        let mut exchange = Exchange::new(Opening::Migration);
        exchange.client_sent(&OTHER_CID, FULL);
        exchange.device_sent(&[SHORT_HEADER; SMALL]);

        assert!(!exchange.client_sent(&OTHER_CID, SMALL));
        assert_eq!(
            exchange.allows(AMPLIFICATION_FACTOR as usize * FULL),
            Ok(())
        );
        sent(&mut exchange, FULL);
        assert!(exchange.client_sent(&SERVER_CID, SMALL));
        assert!(!exchange.client_sent(&SERVER_CID, SMALL));
    }

    #[test]
    fn a_handshake_proves_nothing_with_a_connection_id_the_device_never_sent() {
        let mut exchange = Exchange::new(Opening::Handshake);
        exchange.client_sent(&OTHER_CID, FULL);
        sent(&mut exchange, FULL);

        assert!(!exchange.client_sent(&OTHER_CID, SMALL));
        assert!(exchange.continues(&SERVER_CID, &CLIENT_CID));
        assert!(!exchange.continues(&SERVER_CID, &OTHER_CID));
    }

    #[test]
    fn a_proven_address_gets_a_bounded_run_of_datagrams_per_client_datagram() {
        let mut exchange = Exchange::new(Opening::Handshake);
        exchange.client_sent(&OTHER_CID, FULL);
        sent(&mut exchange, FULL);
        exchange.client_sent(&SERVER_CID, SMALL);

        for _ in 0..MAX_DEVICE_DATAGRAMS_PER_CLIENT_DATAGRAM {
            assert_eq!(exchange.allows(FULL), Ok(()));
            sent(&mut exchange, FULL);
        }
        assert_eq!(exchange.allows(FULL), Err(DatagramDrop::Unanswered));
        exchange.client_sent(&SERVER_CID, SMALL);
        assert_eq!(exchange.allows(FULL), Ok(()));
    }

    /// Queues the handshake of a client on `port` as of the generation `port`.
    fn queued(entries: &mut HashMap<PendingKey, u64>, order: &mut Order, port: u16) -> PendingKey {
        let client = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let key = PendingKey::new(client, &OTHER_CID, &CLIENT_CID).unwrap();
        entries.insert(key.clone(), u64::from(port));
        order.push(
            key.clone(),
            u64::from(port),
            usize::from(MOST),
            entries,
            in_stage,
        );
        key
    }

    fn in_stage(generation: &u64, queued: u64) -> bool {
        *generation == queued
    }

    #[test]
    fn the_oldest_handshake_still_in_its_stage_is_evicted_first() {
        let (mut entries, mut order) = (HashMap::new(), Order::default());
        let moved_on = queued(&mut entries, &mut order, FIRST);
        queued(&mut entries, &mut order, SECOND);
        let newest = queued(&mut entries, &mut order, THIRD);
        entries.insert(moved_on.clone(), RESTARTED);

        assert_eq!(
            order.pop_oldest(&mut entries, in_stage),
            Some(u64::from(SECOND))
        );
        assert_eq!(entries.get(&moved_on), Some(&RESTARTED));
        assert_eq!(entries.get(&newest), Some(&u64::from(THIRD)));
        assert_eq!(entries.len(), 2);
    }

    #[test]
    fn a_queue_forgets_the_handshakes_that_left_its_stage_once_twice_full() {
        let (mut entries, mut order) = (HashMap::new(), Order::default());
        for port in 0..2 * MOST {
            let key = queued(&mut entries, &mut order, port);
            entries.remove(&key);
        }

        queued(&mut entries, &mut order, 2 * MOST);

        assert_eq!(order.0.len(), 1);
    }

    #[test]
    fn expired_handshakes_leave_from_the_front_up_to_the_first_alive() {
        let (mut entries, mut order) = (HashMap::new(), Order::default());
        let expired = queued(&mut entries, &mut order, FIRST);
        queued(&mut entries, &mut order, SECOND);
        queued(&mut entries, &mut order, THIRD);
        let mut taken = Vec::new();

        order.pop_expired(
            &mut entries,
            in_stage,
            |generation| *generation != u64::from(SECOND),
            |generation| taken.push(generation),
        );

        assert_eq!(taken, [u64::from(FIRST)]);
        assert!(!entries.contains_key(&expired));
        assert_eq!(entries.len(), 2);
    }

    #[test_case(ErrorKind::WouldBlock, None ; "full")]
    #[test_case(ErrorKind::ConnectionRefused, Some(ErrorKind::ConnectionRefused) ; "failed")]
    fn a_full_socket_drops_a_datagram_instead_of_waiting(
        kind: ErrorKind,
        failed: Option<ErrorKind>,
    ) {
        let result = full_is_dropped(io::Error::from(kind));
        assert_eq!(result.err().map(|error| error.kind()), failed);
    }
}
