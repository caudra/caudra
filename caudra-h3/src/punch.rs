//! Hole punching from the UDP socket a QUIC endpoint runs on, so the NAT
//! mappings a punch opens are the ones its connections then use. An
//! endpoint that takes no greased QUIC bit (RFC 9287) only ever receives
//! QUIC packets with that bit set, so a datagram with it clear is a punch:
//! [`PunchSocket`] takes those out of what the endpoint reads and hands
//! each to the [`PunchRound`] its round number names.
//!
//! A punch is 49 bytes: a zero byte, the magic `CDRPNCH`, a version, the
//! round as a big-endian `u64`, a random 16-byte nonce, and the first 16
//! bytes of an HMAC-SHA256 over the sender's role, the round, and the
//! nonce, keyed by the round's key.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt::{self, Debug, Formatter};
use std::future::poll_fn;
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, SocketAddr};
use std::ops::ControlFlow;
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, Endpoint, EndpointConfig, ServerConfig, TokioRuntime, UdpPoller};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use thiserror::Error;
use tokio::sync::mpsc;
use tokio::time::{self, Instant, MissedTickBehavior};

/// The bytes of a punch.
pub const PUNCH_LEN: usize = 49;
/// The bytes of a round's key.
pub const PUNCH_KEY_LEN: usize = 32;
/// How often a round punches each of its targets.
pub const PUNCH_EVERY: Duration = Duration::from_millis(50);
/// The longest a round punches.
pub const PUNCH_WITHIN: Duration = Duration::from_secs(3);
/// The field of a device's punch request that tells how its gather went,
/// for the server's log alone.
pub const PUNCH_GATHER_HEADER: &str = "caudra-punch-gather";
/// The most bytes of a [`PUNCH_GATHER_HEADER`] value.
pub const MAX_PUNCH_GATHER: usize = 64;
const MAGIC: &[u8; 7] = b"CDRPNCH";
const VERSION: u8 = 1;
/// The QUIC fixed bit, which every QUIC packet an endpoint without the
/// greased bit receives sets, and no punch does.
const FIXED_BIT: u8 = 0x40;
const ROUND_AT: usize = 1 + MAGIC.len() + 1;
const NONCE_AT: usize = ROUND_AT + size_of::<u64>();
const NONCE_LEN: usize = 16;
const TAG_AT: usize = NONCE_AT + NONCE_LEN;
const TAG_LEN: usize = PUNCH_LEN - TAG_AT;
/// The punches one round holds that its owner has not read yet.
const PUNCHES_HELD: usize = 64;

/// Which end of a round sent a punch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PunchRole {
    /// The end that dials the punched address once a punch got through.
    Dialer,
    /// The end whose endpoint takes that connection.
    Listener,
}

impl PunchRole {
    fn byte(self) -> u8 {
        match self {
            Self::Dialer => 1,
            Self::Listener => 2,
        }
    }

    /// The role of the other end.
    pub fn peer(self) -> Self {
        match self {
            Self::Dialer => Self::Listener,
            Self::Listener => Self::Dialer,
        }
    }
}

/// Why a datagram is no punch of a round.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PunchRefusal {
    #[error("the datagram is not a punch")]
    NotAPunch,
    #[error("the punch is of another round")]
    OtherRound,
    #[error("the punch's tag does not verify")]
    Forged,
}

/// The key of one round, which both ends hold.
#[derive(Clone)]
pub struct PunchKey(hmac::Key);

impl PunchKey {
    pub fn new(bytes: &[u8; PUNCH_KEY_LEN]) -> Self {
        Self(hmac::Key::new(hmac::HMAC_SHA256, bytes))
    }

    /// A punch of `round` from the end in `role`, with a fresh nonce.
    pub fn punch(&self, role: PunchRole, round: u64) -> io::Result<[u8; PUNCH_LEN]> {
        let mut nonce = [0; NONCE_LEN];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| io::Error::other("no randomness for a punch nonce"))?;
        Ok(self.punch_with(role, round, nonce))
    }

    fn punch_with(&self, role: PunchRole, round: u64, nonce: [u8; NONCE_LEN]) -> [u8; PUNCH_LEN] {
        let mut packet = [0; PUNCH_LEN];
        packet[1..ROUND_AT - 1].copy_from_slice(MAGIC);
        packet[ROUND_AT - 1] = VERSION;
        packet[ROUND_AT..NONCE_AT].copy_from_slice(&round.to_be_bytes());
        packet[NONCE_AT..TAG_AT].copy_from_slice(&nonce);
        let tag = self.tag(role, &packet);
        packet[TAG_AT..].copy_from_slice(&tag.as_ref()[..TAG_LEN]);
        packet
    }

    fn tag(&self, role: PunchRole, packet: &[u8; PUNCH_LEN]) -> hmac::Tag {
        let mut context = hmac::Context::with_key(&self.0);
        context.update(&[role.byte()]);
        context.update(&packet[ROUND_AT..TAG_AT]);
        context.sign()
    }

    /// Whether `datagram` is a punch of `round` that the end in `role` sent
    /// with this key.
    pub fn verify(&self, role: PunchRole, round: u64, datagram: &[u8]) -> Result<(), PunchRefusal> {
        match round_of(datagram) {
            None => return Err(PunchRefusal::NotAPunch),
            Some(named) if named != round => return Err(PunchRefusal::OtherRound),
            Some(_) => {}
        }
        let packet: &[u8; PUNCH_LEN] = datagram.try_into().map_err(|_| PunchRefusal::NotAPunch)?;
        let tag = self.tag(role, packet);
        let differs = tag.as_ref()[..TAG_LEN]
            .iter()
            .zip(&packet[TAG_AT..])
            .fold(0, |differs, (expected, told)| differs | (expected ^ told));
        if differs == 0 {
            Ok(())
        } else {
            Err(PunchRefusal::Forged)
        }
    }
}

impl Debug for PunchKey {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("PunchKey")
    }
}

/// A fresh key for a round.
pub fn punch_key() -> io::Result<[u8; PUNCH_KEY_LEN]> {
    let mut key = [0; PUNCH_KEY_LEN];
    SystemRandom::new()
        .fill(&mut key)
        .map_err(|_| io::Error::other("no randomness for a punch key"))?;
    Ok(key)
}

/// The round `datagram` names, if it is shaped as a punch.
fn round_of(datagram: &[u8]) -> Option<u64> {
    let packet: &[u8; PUNCH_LEN] = datagram.try_into().ok()?;
    let shaped =
        packet[0] == 0 && &packet[1..ROUND_AT - 1] == MAGIC && packet[ROUND_AT - 1] == VERSION;
    shaped.then(|| u64::from_be_bytes(packet[ROUND_AT..NONCE_AT].try_into().unwrap_or_default()))
}

/// A punch that arrived, and where from.
type Heard = (SocketAddr, [u8; PUNCH_LEN]);

/// Where the punches of each round being listened for go.
#[derive(Debug, Default)]
struct Rounds(Mutex<HashMap<u64, mpsc::Sender<Heard>>>);

impl Rounds {
    fn deliver(&self, from: SocketAddr, datagram: &[u8]) {
        let (Some(round), Ok(packet)) = (round_of(datagram), datagram.try_into()) else {
            return;
        };
        let rounds = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(listener) = rounds.get(&round) {
            let _ = listener.try_send((canonical(from), packet));
        }
    }
}

/// `address` with an IPv4-mapped IPv6 address as the IPv4 one, as a
/// dual-stack socket reports an IPv4 peer.
fn canonical(address: SocketAddr) -> SocketAddr {
    SocketAddr::new(address.ip().to_canonical(), address.port())
}

/// A set of address families, IPv4 and IPv6, such as those a socket
/// reached a peer over. An IPv4-mapped IPv6 address counts as IPv4.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Families {
    ipv4: bool,
    ipv6: bool,
}

impl Families {
    /// The families of `addresses`.
    pub fn of(addresses: impl IntoIterator<Item = SocketAddr>) -> Self {
        addresses
            .into_iter()
            .fold(Self::default(), |families, address| families.with(address))
    }

    /// These families and the family of `address`.
    #[must_use]
    pub fn with(self, address: SocketAddr) -> Self {
        if canonical(address).is_ipv6() {
            Self { ipv6: true, ..self }
        } else {
            Self { ipv4: true, ..self }
        }
    }

    /// Whether the family of `address` is among these.
    pub fn holds(self, address: SocketAddr) -> bool {
        if canonical(address).is_ipv6() {
            self.ipv6
        } else {
            self.ipv4
        }
    }

    pub fn is_empty(self) -> bool {
        !self.ipv4 && !self.ipv6
    }
}

/// A UDP socket a QUIC endpoint runs on that keeps punches from it.
#[derive(Debug)]
pub struct PunchSocket {
    inner: Arc<dyn AsyncUdpSocket>,
    rounds: Arc<Rounds>,
}

impl PunchSocket {
    /// `inner`, keeping punches from its reader, and what punches from it.
    pub fn wrap(inner: Arc<dyn AsyncUdpSocket>) -> (Arc<Self>, Puncher) {
        let rounds = Arc::default();
        let puncher = Puncher {
            socket: Arc::clone(&inner),
            rounds: Arc::clone(&rounds),
        };
        (Arc::new(Self { inner, rounds }), puncher)
    }

    /// Hands each punch among the `len` bytes of one receive, `stride`
    /// apart, to its round, and moves the datagrams that follow it down
    /// over it. The bytes left.
    fn keep_quic(&self, from: SocketAddr, buffer: &mut [u8], len: usize, stride: usize) -> usize {
        let stride = stride.clamp(1, len.max(1));
        let mut kept = 0;
        for start in (0..len).step_by(stride) {
            let end = (start + stride).min(len);
            if buffer[start] & FIXED_BIT == 0 {
                self.rounds.deliver(from, &buffer[start..end]);
                continue;
            }
            if kept != start {
                buffer.copy_within(start..end, kept);
            }
            kept += end - start;
        }
        kept
    }
}

impl AsyncUdpSocket for PunchSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Arc::clone(&self.inner).create_io_poller()
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        self.inner.try_send(transmit)
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        loop {
            let received = ready!(self.inner.poll_recv(cx, bufs, meta))?;
            let mut kept = 0;
            for index in 0..received {
                let found = meta[index];
                let len = self.keep_quic(found.addr, &mut bufs[index], found.len, found.stride);
                if len == 0 {
                    continue;
                }
                if kept != index {
                    let (head, tail) = bufs.split_at_mut(index);
                    head[kept][..len].copy_from_slice(&tail[0][..len]);
                }
                meta[kept] = RecvMeta { len, ..found };
                kept += 1;
            }
            if kept > 0 {
                return Poll::Ready(Ok(kept));
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        self.inner.max_transmit_segments()
    }

    fn max_receive_segments(&self) -> usize {
        self.inner.max_receive_segments()
    }

    fn may_fragment(&self) -> bool {
        self.inner.may_fragment()
    }
}

/// Punches from a [`PunchSocket`]'s socket, and hears the punches of the
/// rounds it listens for.
#[derive(Clone, Debug)]
pub struct Puncher {
    socket: Arc<dyn AsyncUdpSocket>,
    rounds: Arc<Rounds>,
}

impl Puncher {
    /// The punches of `round` from now on, until the round is dropped.
    /// `None` while another listens for it.
    pub fn listen(&self, round: u64) -> Option<PunchRound> {
        let mut rounds = self.rounds.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Entry::Vacant(vacant) = rounds.entry(round) else {
            return None;
        };
        let (sender, heard) = mpsc::channel(PUNCHES_HELD);
        vacant.insert(sender);
        Some(PunchRound {
            round,
            heard,
            rounds: Arc::clone(&self.rounds),
        })
    }

    /// Sends `datagram` to `to` from the socket, once it takes it.
    pub async fn send(&self, to: SocketAddr, datagram: &[u8]) -> io::Result<()> {
        let destination = match (to.ip(), self.socket.local_addr()?.ip()) {
            (IpAddr::V4(ip), IpAddr::V6(_)) => {
                SocketAddr::new(ip.to_ipv6_mapped().into(), to.port())
            }
            _ => to,
        };
        let transmit = Transmit {
            destination,
            ecn: None,
            contents: datagram,
            segment_size: None,
            src_ip: None,
        };
        let mut poller = None;
        loop {
            match self.socket.try_send(&transmit) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    let poller =
                        poller.get_or_insert_with(|| Arc::clone(&self.socket).create_io_poller());
                    poll_fn(|cx| poller.as_mut().poll_writable(cx)).await?;
                }
                sent => return sent,
            }
        }
    }
}

/// The punches of one round as they arrive.
pub struct PunchRound {
    round: u64,
    heard: mpsc::Receiver<Heard>,
    rounds: Arc<Rounds>,
}

impl PunchRound {
    pub fn round(&self) -> u64 {
        self.round
    }

    /// The next punch of the round, and where it came from.
    pub async fn heard(&mut self) -> Option<Heard> {
        self.heard.recv().await
    }
}

impl Drop for PunchRound {
    fn drop(&mut self) {
        self.rounds
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.round);
    }
}

/// Punches each of `targets` from `puncher` every [`PUNCH_EVERY`] as the
/// end in `role` of `round`, until `within` passes, and answers each punch
/// of the other end that `key` verifies with one punch back to where it
/// came from, telling `verified` that address. Ends early once `verified`
/// breaks. A punch that does not go out counts as one the network lost.
pub async fn punch(
    puncher: &Puncher,
    round: &mut PunchRound,
    key: &PunchKey,
    role: PunchRole,
    targets: &[SocketAddr],
    within: Duration,
    mut verified: impl FnMut(SocketAddr) -> ControlFlow<()>,
) {
    let number = round.round;
    let send = async |to| {
        if let Ok(packet) = key.punch(role, number) {
            let _ = puncher.send(to, &packet).await;
        }
    };
    let mut over = pin!(time::sleep_until(Instant::now() + within));
    let mut every = time::interval(PUNCH_EVERY);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = &mut over => return,
            _ = every.tick() => {
                for target in targets {
                    send(*target).await;
                }
            }
            heard = round.heard.recv() => {
                let Some((from, packet)) = heard else {
                    return;
                };
                if key.verify(role.peer(), number, &packet).is_err() {
                    continue;
                }
                send(from).await;
                if verified(from).is_break() {
                    return;
                }
            }
        }
    }
}

/// An endpoint on `socket` that takes no greased QUIC bit, serving with
/// `server` if any, and what punches from its socket. Must be called within
/// a Tokio runtime.
pub fn punching_endpoint(
    socket: Arc<dyn AsyncUdpSocket>,
    server: Option<ServerConfig>,
) -> io::Result<(Endpoint, Puncher)> {
    let (socket, puncher) = PunchSocket::wrap(socket);
    let mut config = EndpointConfig::default();
    config.grease_quic_bit(false);
    let endpoint =
        Endpoint::new_with_abstract_socket(config, server, socket, Arc::new(TokioRuntime))?;
    Ok((endpoint, puncher))
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::io::IoSliceMut;
    use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
    use std::ops::ControlFlow;
    use std::sync::Arc;
    use std::time::Duration;

    use quinn::udp::RecvMeta;
    use quinn::{AsyncUdpSocket, Runtime, TokioRuntime};
    use test_case::test_case;

    use super::{
        Families, PUNCH_KEY_LEN, PUNCH_LEN, PunchKey, PunchRefusal, PunchRole, PunchSocket, punch,
    };

    const ROUND: u64 = 0x0123_4567_89ab_cdef;
    const IPV4: &str = "198.51.100.4:51000";
    const MAPPED: &str = "[::ffff:198.51.100.4]:51000";
    const IPV6: &str = "[2001:db8::7]:51000";
    const KEY: [u8; PUNCH_KEY_LEN] = [7; PUNCH_KEY_LEN];
    const OTHER_KEY: [u8; PUNCH_KEY_LEN] = [8; PUNCH_KEY_LEN];
    const NONCE: [u8; 16] = [3; 16];
    const QUIC_BYTE: u8 = 0xc3;
    const QUIC_LEN: usize = 60;
    const STRIDE: usize = PUNCH_LEN;
    const ARRIVED: usize = 3;
    const RECEIVE_BUFFER: usize = 4096;
    /// Far past what a round on loopback takes: each end stops at the
    /// first punch of the other's it verifies.
    const WITHIN: Duration = Duration::from_secs(30);
    const NEVER_HEARD: &str = "the round never heard the punch";

    fn key(bytes: &[u8; PUNCH_KEY_LEN]) -> PunchKey {
        PunchKey::new(bytes)
    }

    #[test_case(&[], &[] ; "none")]
    #[test_case(&[IPV4], &[IPV4, MAPPED] ; "ipv4")]
    #[test_case(&[MAPPED], &[IPV4, MAPPED] ; "mapped_as_ipv4")]
    #[test_case(&[IPV6], &[IPV6] ; "ipv6")]
    #[test_case(&[IPV4, IPV6], &[IPV4, MAPPED, IPV6] ; "both")]
    fn families_hold_the_family_of_each_address_they_were_made_of(
        addresses: &[&str],
        held: &[&str],
    ) {
        let families = Families::of(addresses.iter().map(|text| text.parse().unwrap()));

        let holds: Vec<&str> = [IPV4, MAPPED, IPV6]
            .into_iter()
            .filter(|text| families.holds(text.parse().unwrap()))
            .collect();
        assert_eq!(holds, held);
        assert_eq!(families.is_empty(), addresses.is_empty());
    }

    #[test]
    fn a_punch_is_49_bytes_with_the_fixed_bit_clear() {
        let packet = key(&KEY).punch_with(PunchRole::Dialer, ROUND, NONCE);

        assert_eq!(packet.len(), PUNCH_LEN);
        assert_eq!(packet[0], 0);
        assert_eq!(&packet[1..8], b"CDRPNCH");
        assert_eq!(packet[9..17], ROUND.to_be_bytes());
    }

    #[test_case(&KEY, PunchRole::Dialer, ROUND, None ; "the_same_key_role_and_round")]
    #[test_case(&OTHER_KEY, PunchRole::Dialer, ROUND, Some(PunchRefusal::Forged) ; "another_key")]
    #[test_case(&KEY, PunchRole::Listener, ROUND, Some(PunchRefusal::Forged) ; "the_other_role")]
    #[test_case(&KEY, PunchRole::Dialer, ROUND + 1, Some(PunchRefusal::OtherRound) ; "another_round")]
    fn a_punch_verifies_only_with_its_key_role_and_round(
        with: &[u8; PUNCH_KEY_LEN],
        role: PunchRole,
        round: u64,
        refusal: Option<PunchRefusal>,
    ) {
        let packet = key(&KEY).punch_with(PunchRole::Dialer, ROUND, NONCE);

        assert_eq!(key(with).verify(role, round, &packet).err(), refusal);
    }

    #[test_case(|packet| packet.truncate(PUNCH_LEN - 1) ; "truncated")]
    #[test_case(|packet| packet.push(0) ; "lengthened")]
    #[test_case(|packet| packet[1] ^= 1 ; "another_magic")]
    #[test_case(|packet| packet[8] += 1 ; "another_version")]
    #[test_case(|packet| packet[0] = 1 ; "a_first_byte_other_than_zero")]
    fn a_misshapen_punch_is_no_punch(change: fn(&mut Vec<u8>)) {
        let mut packet = key(&KEY)
            .punch_with(PunchRole::Dialer, ROUND, NONCE)
            .to_vec();
        change(&mut packet);

        assert_eq!(
            key(&KEY).verify(PunchRole::Dialer, ROUND, &packet),
            Err(PunchRefusal::NotAPunch)
        );
    }

    #[test]
    fn a_flipped_tag_bit_is_forged() {
        let mut packet = key(&KEY).punch_with(PunchRole::Dialer, ROUND, NONCE);
        packet[PUNCH_LEN - 1] ^= 1;

        assert_eq!(
            key(&KEY).verify(PunchRole::Dialer, ROUND, &packet),
            Err(PunchRefusal::Forged)
        );
    }

    fn loopback() -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0))
    }

    fn socket() -> Arc<dyn AsyncUdpSocket> {
        let socket = UdpSocket::bind(loopback()).unwrap();
        TokioRuntime.wrap_udp_socket(socket).unwrap()
    }

    /// The punch socket's reader keeps QUIC datagrams, in order, and hands
    /// the round each punch among them names to its listener.
    #[tokio::test]
    async fn the_reader_keeps_quic_and_the_round_hears_its_punches() {
        let (socket, puncher) = PunchSocket::wrap(socket());
        let mut round = puncher.listen(ROUND).unwrap();
        let sender = UdpSocket::bind(loopback()).unwrap();
        let to = socket.local_addr().unwrap();
        let punch = key(&KEY).punch_with(PunchRole::Dialer, ROUND, NONCE);
        let other_round = key(&KEY).punch_with(PunchRole::Dialer, ROUND + 1, NONCE);
        for datagram in [
            punch.to_vec(),
            vec![QUIC_BYTE; QUIC_LEN],
            other_round.to_vec(),
            vec![QUIC_BYTE + 1; QUIC_LEN],
        ] {
            sender.send_to(&datagram, to).unwrap();
        }

        let mut read = Vec::new();
        while read.len() < 2 {
            let mut buffers = [[0; RECEIVE_BUFFER]; ARRIVED];
            let mut slices = buffers.each_mut().map(|buffer| IoSliceMut::new(buffer));
            let mut meta = [RecvMeta::default(); ARRIVED];
            let received = poll_fn(|cx| socket.poll_recv(cx, &mut slices, &mut meta))
                .await
                .unwrap();
            for (slice, meta) in slices.iter().zip(&meta).take(received) {
                read.push(slice[..meta.len].to_vec());
            }
        }

        assert_eq!(
            read,
            [vec![QUIC_BYTE; QUIC_LEN], vec![QUIC_BYTE + 1; QUIC_LEN]]
        );
        let heard = round.heard.try_recv().expect(NEVER_HEARD);
        assert_eq!(heard, (sender.local_addr().unwrap(), punch));
        assert!(round.heard.try_recv().is_err());
    }

    /// Within one coalesced receive, the punches go to their round and the
    /// QUIC datagrams after them move down, still a stride apart.
    #[tokio::test]
    async fn a_coalesced_receive_loses_only_its_punches() {
        let (socket, puncher) = PunchSocket::wrap(socket());
        let mut round = puncher.listen(ROUND).unwrap();
        let punch = key(&KEY).punch_with(PunchRole::Dialer, ROUND, NONCE);
        let quic = [QUIC_BYTE; STRIDE];
        let mut buffer = [quic, punch, quic, punch].concat();
        buffer.extend_from_slice(&quic[..STRIDE / 2]);
        let len = buffer.len();

        let kept = socket.keep_quic(loopback(), &mut buffer, len, STRIDE);

        let expected = [&quic[..], &quic[..], &quic[..STRIDE / 2]].concat();
        assert_eq!(&buffer[..kept], expected);
        assert_eq!(round.heard.try_recv().unwrap().1, punch);
        assert_eq!(round.heard.try_recv().unwrap().1, punch);
    }

    #[tokio::test]
    async fn a_round_listened_for_twice_is_refused_until_dropped() {
        let (_socket, puncher) = PunchSocket::wrap(socket());
        let round = puncher.listen(ROUND).unwrap();

        assert!(puncher.listen(ROUND).is_none());
        drop(round);
        assert!(puncher.listen(ROUND).is_some());
    }

    /// Two ends punching each other's sockets with the same key both hear
    /// the other, and each tells where the other's punch came from.
    #[tokio::test]
    async fn two_ends_of_a_round_each_verify_the_other() {
        let (listener_socket, listener) = PunchSocket::wrap(socket());
        let (dialer_socket, dialer) = PunchSocket::wrap(socket());
        let (listener_at, dialer_at) = (
            listener_socket.local_addr().unwrap(),
            dialer_socket.local_addr().unwrap(),
        );
        let (mut listening, mut dialing) = (
            listener.listen(ROUND).unwrap(),
            dialer.listen(ROUND).unwrap(),
        );
        let shared = key(&KEY);
        let drain = |socket: Arc<PunchSocket>| async move {
            let mut buffer = [0; RECEIVE_BUFFER];
            let mut slices = [IoSliceMut::new(&mut buffer)];
            let mut meta = [RecvMeta::default()];
            let _ = poll_fn(|cx| socket.poll_recv(cx, &mut slices, &mut meta)).await;
        };
        let (_reading_listener, _reading_dialer) = (
            tokio::spawn(drain(listener_socket)),
            tokio::spawn(drain(dialer_socket)),
        );
        let (mut heard_by_listener, mut heard_by_dialer) = (None, None);
        let (to_dialer, to_listener) = ([dialer_at], [listener_at]);

        tokio::join!(
            punch(
                &listener,
                &mut listening,
                &shared,
                PunchRole::Listener,
                &to_dialer,
                WITHIN,
                |from| {
                    heard_by_listener = Some(from);
                    ControlFlow::Break(())
                },
            ),
            punch(
                &dialer,
                &mut dialing,
                &shared,
                PunchRole::Dialer,
                &to_listener,
                WITHIN,
                |from| {
                    heard_by_dialer = Some(from);
                    ControlFlow::Break(())
                },
            ),
        );

        assert_eq!(heard_by_listener, Some(dialer_at));
        assert_eq!(heard_by_dialer, Some(listener_at));
    }
}
