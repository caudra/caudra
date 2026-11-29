//! What the relay reads from client QUIC without terminating it: the server name in a client's
//! QUIC v1 Initial packets (RFC 9000, RFC 9001), whose keys derive from public values, and the
//! route that starts the connection IDs of later packets. It also builds the two packets the
//! relay sends itself: Version Negotiation and a refusing server Initial.

use std::{
    mem,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use quinn::{ConnectionId, ConnectionIdGenerator};
use quinn_proto::InvalidCid;
use ring::{
    hmac::{self, HMAC_SHA256},
    rand::{SecureRandom, SystemRandom},
};
use rustls::{
    Side,
    crypto::aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256,
    quic::{DirectionalKeys, Keys, Version},
};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use thiserror::Error;

use crate::{
    client_hello::{ClientHello, Reader, message_end, parse_handshake},
    key::{decode, encode},
    wire::{MAX_CLIENT_HELLO, MAX_CLIENT_PACKET},
};

/// The length of every connection ID an endpoint behind a relay issues: its [`Route`], then
/// random bytes. The relay reads the route from the destination connection ID of a packet.
pub const CONNECTION_ID_LEN: usize = 16;
pub const ROUTE_LEN: usize = 8;
/// How long a client QUIC connection to a device may stay silent before the device's endpoint
/// closes it. The relay keeps a client's flow longer, so it never forgets a live connection.
pub const QUIC_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// The only QUIC version the relay reads Initials of and offers in Version Negotiation.
pub const QUIC_V1: u32 = 0x0000_0001;
/// QUIC packets one client may send before its ClientHello is whole, counting every coalesced
/// packet, malformed or not. A post-quantum hello spans two or three.
pub const MAX_INITIAL_PACKETS: usize = 8;
/// The smallest UDP payload a client may carry its Initial in (RFC 9000, section 14.1).
pub const MIN_CLIENT_DATAGRAM: usize = 1200;
/// The smallest short-header packet that can carry header protection: the first byte, a
/// routed connection ID, then the four bytes the sample skips and the sample.
pub const MIN_SHORT_PACKET: usize = 1 + CONNECTION_ID_LEN + MAX_PN_LEN + MAX_SAMPLE;
/// The most bytes [`InitialAssembler::refusal`] builds: a long header with the longest client
/// connection ID, a CONNECTION_CLOSE frame and the AEAD tag.
pub const MAX_REFUSAL: usize = 1
    + VERSION_BYTES
    + 1
    + MAX_CID_LEN
    + 1
    + CONNECTION_ID_LEN
    + 1
    + LENGTH_BYTES
    + REFUSAL_PN_LEN
    + CLOSE_FRAME_MAX
    + MAX_TAG;

const LONG_HEADER: u8 = 0x80;
const FIXED_BIT: u8 = 0x40;
const TYPE_SHIFT: u8 = 4;
const TYPE_MASK: u8 = 0x03;
const RESERVED_BITS: u8 = 0x0c;
const PN_LENGTH_MASK: u8 = 0x03;
const INITIAL: u8 = 0;
const RETRY: u8 = 3;
const VERSION_NEGOTIATION: u32 = 0;
const VERSION_BYTES: usize = 4;
/// The longest connection ID QUIC v1 allows (RFC 9000, section 17.2).
pub const MAX_CID_LEN: usize = 20;
const MIN_CLIENT_DCID: usize = 8;
const MAX_PN_LEN: usize = 4;
const MAX_SAMPLE: usize = 16;
const MAX_TAG: usize = 16;
const LENGTH_BYTES: usize = 2;
const TWO_BYTE_VARINT: u16 = 0x4000;
const VARINT_LENGTH_SHIFT: u8 = 6;
const VARINT_VALUE_MASK: u8 = 0x3f;
const MAX_PACKET_NUMBER: u64 = 1 << 62;
const REFUSAL_PN_LEN: usize = 1;
const REFUSAL_PACKET_NUMBER: u64 = 0;
const FRAME_PADDING: u8 = 0x00;
const FRAME_PING: u8 = 0x01;
const FRAME_ACK: u8 = 0x02;
const FRAME_ACK_ECN: u8 = 0x03;
const FRAME_CRYPTO: u8 = 0x06;
const FRAME_CONNECTION_CLOSE: u8 = 0x1c;
const ECN_COUNTS: usize = 3;
/// The TLS `access_denied` alert (49) a refusal closes a client handshake with, as a QUIC
/// CRYPTO_ERROR (RFC 9001 section 4.8).
pub const ACCESS_DENIED: u8 = 0x31;
const CRYPTO_ERROR_BASE: u16 = 0x100;
const REFUSAL_REASON: &[u8] = b"access denied";
/// Frame type 0x1c, a two-byte error code, frame type zero, then the reason's length and bytes.
const CLOSE_FRAME_MAX: usize = 1 + 2 + 1 + 1 + REFUSAL_REASON.len();
const WORD_BITS: usize = u64::BITS as usize;
const INVALID_ROUTE: &str = "a route is base64url of 8 bytes";

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum QuicError {
    #[error("the crypto provider has no QUIC Initial suite")]
    Suite,
    #[error("sealing a QUIC packet failed")]
    Seal,
    #[error("QUIC packet has a malformed connection ID")]
    ConnectionId,
    #[error("the system random generator failed")]
    Random,
}

/// The version-independent fields of a long-header packet (RFC 8999).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LongHeader<'a> {
    pub first: u8,
    pub version: u32,
    pub dcid: &'a [u8],
    pub scid: &'a [u8],
}

impl LongHeader<'_> {
    fn packet_type(&self) -> u8 {
        (self.first >> TYPE_SHIFT) & TYPE_MASK
    }

    /// The bytes up to the end of the source connection ID.
    fn length(&self) -> usize {
        1 + VERSION_BYTES + 1 + self.dcid.len() + 1 + self.scid.len()
    }
}

/// The long header at the start of `datagram`, or `None` for a short header or garbage.
pub fn long_header(datagram: &[u8]) -> Option<LongHeader<'_>> {
    let mut reader = Reader(datagram);
    let first = reader.u8()?;
    if first & LONG_HEADER == 0 {
        return None;
    }
    let version = reader.u32()?;
    let dcid_length = reader.u8()?;
    let dcid = reader.take(usize::from(dcid_length))?;
    let scid_length = reader.u8()?;
    let scid = reader.take(usize::from(scid_length))?;
    Some(LongHeader {
        first,
        version,
        dcid,
        scid,
    })
}

/// The prefix of every connection ID one device's QUIC endpoint issues. The relay derives it
/// and names it in [`crate::wire::Ready::route`], and routes packets by it. It travels as
/// base64url without padding, and a malformed one fails to deserialize.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Route(pub [u8; ROUTE_LEN]);

impl Route {
    pub fn encode(&self) -> String {
        encode(&self.0)
    }

    pub fn parse(text: &str) -> Option<Self> {
        decode(text).map(Self)
    }

    fn of(dcid: &[u8]) -> Option<Self> {
        let routed = (dcid.len() == CONNECTION_ID_LEN).then_some(dcid)?;
        routed.first_chunk().copied().map(Self)
    }
}

impl Serialize for Route {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.encode())
    }
}

impl<'de> Deserialize<'de> for Route {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| D::Error::custom(INVALID_ROUTE))
    }
}

/// What the relay may do with one datagram from a client address, read from its first
/// packet without keys.
///
/// The relay keys a pending handshake by the client address, the original destination
/// connection ID and the client's source connection ID ([`InitialAssembler::original_dcid`],
/// [`InitialAssembler::client_scid`]), and looks every [`Classified::Initial`] up there first,
/// whatever its `routed`: any client may choose a 16-byte original ID. An Initial sent after
/// the device's endpoint chose its connection ID continues an admitted connection only on
/// that exact ID, as the relay saw it in the device's reply, together with the client's
/// source connection ID; a route prefix never does. Every other Initial runs fresh server
/// name and policy admission, even from an address that already has a flow to the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Classified<'a> {
    /// A QUIC v1 Initial in a datagram of [`MIN_CLIENT_DATAGRAM`] to [`MAX_CLIENT_PACKET`]
    /// bytes, with its connection IDs. `routed` is the route prefix of a
    /// [`CONNECTION_ID_LEN`] destination connection ID: it names the device whose connection
    /// may hold that exact ID, and never matches a handshake by itself.
    Initial {
        dcid: &'a [u8],
        scid: &'a [u8],
        routed: Option<Route>,
    },
    /// A v1 Handshake or 0-RTT packet to a routed connection ID, in a datagram the tunnel
    /// carries. The relay forwards it only on an admitted connection of this client address.
    Handshake(Route),
    /// A short-header packet to a routed connection ID, long enough to carry header
    /// protection and small enough for the tunnel. The only kind that may open a flow for a
    /// migrated client, once the relay's per-network cap admits it.
    Short(Route),
    /// A long-header packet of another version that [`version_negotiation`] answers.
    VersionNegotiate,
    Drop,
}

/// Sorts a client datagram by its first packet. Short headers may grease the fixed bit
/// (RFC 9287), so it is not checked. Datagrams over [`MAX_CLIENT_PACKET`] bytes, which no
/// [`crate::wire::Packet`] carries, are only ever answered with Version Negotiation.
pub fn classify(datagram: &[u8]) -> Classified<'_> {
    let Some(&first) = datagram.first() else {
        return Classified::Drop;
    };
    let forwardable = datagram.len() <= MAX_CLIENT_PACKET;
    if first & LONG_HEADER == 0 {
        return datagram
            .get(1..=CONNECTION_ID_LEN)
            .filter(|_| forwardable && datagram.len() >= MIN_SHORT_PACKET)
            .and_then(Route::of)
            .map_or(Classified::Drop, Classified::Short);
    }
    let Some(header) = long_header(datagram) else {
        return Classified::Drop;
    };
    if negotiates(&header, datagram.len()) {
        return Classified::VersionNegotiate;
    }
    if header.version != QUIC_V1 {
        return Classified::Drop;
    }
    match header.packet_type() {
        INITIAL => {
            let valid = is_client_datagram(datagram)
                && (MIN_CLIENT_DCID..=MAX_CID_LEN).contains(&header.dcid.len())
                && header.scid.len() <= MAX_CID_LEN;
            if !valid {
                return Classified::Drop;
            }
            Classified::Initial {
                dcid: header.dcid,
                scid: header.scid,
                routed: Route::of(header.dcid),
            }
        }
        RETRY => Classified::Drop,
        _ => Route::of(header.dcid)
            .filter(|_| forwardable)
            .map_or(Classified::Drop, Classified::Handshake),
    }
}

/// Issues the connection IDs of a device's QUIC endpoint behind a relay: its [`Route`], then
/// bytes of HMAC-SHA256 over a counter under a key from the system random generator. Clones
/// share the key and the counter, so none issues an ID another issued.
#[derive(Clone)]
pub struct RoutedCidGenerator {
    route: Route,
    key: Arc<hmac::Key>,
    issued: Arc<AtomicU64>,
}

impl RoutedCidGenerator {
    pub fn new(route: Route) -> Result<Self, QuicError> {
        let key = hmac::Key::generate(HMAC_SHA256, &SystemRandom::new())
            .map_err(|_| QuicError::Random)?;
        Ok(Self {
            route,
            key: Arc::new(key),
            issued: Arc::default(),
        })
    }
}

impl ConnectionIdGenerator for RoutedCidGenerator {
    fn generate_cid(&mut self) -> ConnectionId {
        let count = self.issued.fetch_add(1, Ordering::Relaxed);
        let tag = hmac::sign(&self.key, &count.to_be_bytes());
        let mut cid = [0; CONNECTION_ID_LEN];
        let (route, random) = cid.split_at_mut(ROUTE_LEN);
        route.copy_from_slice(&self.route.0);
        random.copy_from_slice(&tag.as_ref()[..CONNECTION_ID_LEN - ROUTE_LEN]);
        ConnectionId::new(&cid)
    }

    fn validate(&self, cid: &ConnectionId) -> Result<(), InvalidCid> {
        let routed = cid.len() == CONNECTION_ID_LEN && cid.starts_with(&self.route.0);
        routed.then_some(()).ok_or(InvalidCid)
    }

    fn cid_len(&self) -> usize {
        CONNECTION_ID_LEN
    }

    fn cid_lifetime(&self) -> Option<Duration> {
        None
    }
}

/// Whether a datagram of `length` bytes that `header` starts earns a Version Negotiation
/// answer: a version other than v1 that is not itself Version Negotiation, in a datagram of at
/// least [`MIN_CLIENT_DATAGRAM`]. The answer, at most 7 + 255 + 255 + 4 bytes, is then
/// smaller than the datagram, so it amplifies nothing.
fn negotiates(header: &LongHeader<'_>, length: usize) -> bool {
    header.version != QUIC_V1
        && header.version != VERSION_NEGOTIATION
        && length >= MIN_CLIENT_DATAGRAM
}

/// The Version Negotiation packet answering `datagram`, or `None` when it must go unanswered:
/// see [`Classified::VersionNegotiate`].
pub fn version_negotiation(datagram: &[u8]) -> Option<Vec<u8>> {
    let header = long_header(datagram)?;
    if !negotiates(&header, datagram.len()) {
        return None;
    }
    let mut packet = Vec::with_capacity(header.length() + VERSION_BYTES);
    packet.push(LONG_HEADER | FIXED_BIT);
    packet.extend_from_slice(&VERSION_NEGOTIATION.to_be_bytes());
    push_cid(&mut packet, header.scid)?;
    push_cid(&mut packet, header.dcid)?;
    packet.extend_from_slice(&QUIC_V1.to_be_bytes());
    Some(packet)
}

fn push_cid(packet: &mut Vec<u8>, cid: &[u8]) -> Option<()> {
    packet.push(u8::try_from(cid.len()).ok()?);
    packet.extend_from_slice(cid);
    Some(())
}

fn initial_keys(client_dcid: &[u8], side: Side) -> Result<Keys, QuicError> {
    let suite = TLS13_AES_128_GCM_SHA256
        .tls13()
        .and_then(|suite| suite.quic_suite())
        .ok_or(QuicError::Suite)?;
    Ok(suite.keys(client_dcid, side, Version::V1))
}

fn is_client_datagram(datagram: &[u8]) -> bool {
    (MIN_CLIENT_DATAGRAM..=MAX_CLIENT_PACKET).contains(&datagram.len())
}

/// Collects the CRYPTO frames of one client's Initial packets until its ClientHello is whole,
/// and keeps the datagrams that carried them for replay to the device once admitted.
///
/// It exists only once a client datagram carried an Initial that authenticates. Initial keys
/// derive from the public destination connection ID, so that proves neither the client nor
/// its address: the relay keeps the reply budget and never sends an unvalidated address more
/// than it received from it. The relay also caps pending assemblers globally and per client
/// network, and
/// drops each after [`crate::wire::HANDSHAKE_DEADLINE`].
pub struct InitialAssembler {
    dcid: Vec<u8>,
    scid: Vec<u8>,
    keys: Keys,
    crypto: Vec<u8>,
    received: Vec<u64>,
    contiguous: usize,
    packet_numbers: Vec<u64>,
    packets: usize,
    datagrams: Vec<Bytes>,
    outcome: ClientHello,
    refusal: Option<Vec<u8>>,
}

impl InitialAssembler {
    /// Starts on a client's first datagram: `None` unless [`classify`] reads an Initial, whose
    /// packet holds a header protection sample, and it authenticates. Keys are derived only
    /// once the packet's bounds check out, and reassembly storage grows only with CRYPTO data
    /// that authenticated. Answers what the datagram made of the hello.
    pub fn start(datagram: &[u8]) -> Option<(Self, ClientHello)> {
        let Classified::Initial { dcid, scid, .. } = classify(datagram) else {
            return None;
        };
        packet_bounds(datagram)?;
        let mut assembler = Self {
            dcid: dcid.to_vec(),
            scid: scid.to_vec(),
            keys: initial_keys(dcid, Side::Server).ok()?,
            crypto: Vec::new(),
            received: Vec::new(),
            contiguous: 0,
            packet_numbers: Vec::with_capacity(MAX_INITIAL_PACKETS),
            packets: 0,
            datagrams: Vec::new(),
            outcome: ClientHello::Incomplete,
            refusal: None,
        };
        let hello = assembler.push(datagram);
        (!assembler.packet_numbers.is_empty()).then_some((assembler, hello))
    }

    /// The destination connection ID the client chose for its first Initial.
    pub fn original_dcid(&self) -> &[u8] {
        &self.dcid
    }

    /// The client's own connection ID.
    pub fn client_scid(&self) -> &[u8] {
        &self.scid
    }

    /// Adds the packets in one datagram from the client. Datagrams outside
    /// [`MIN_CLIENT_DATAGRAM`] to [`MAX_CLIENT_PACKET`] bytes are ignored. Every coalesced
    /// packet counts toward [`MAX_INITIAL_PACKETS`] before it is read; packets that do not
    /// authenticate, do not bear the client's connection IDs, or repeat a packet number are
    /// skipped. A packet that authenticates but breaks the protocol, or CRYPTO data that
    /// contradicts earlier data, makes the hello [`ClientHello::Invalid`]. A final answer
    /// stays, but unless it is [`ClientHello::Invalid`], later datagrams are still read within
    /// the same budget, so Initials that arrive while the relay admits the client reach
    /// [`take_datagrams`](Self::take_datagrams) too. A datagram that breaks the protocol never
    /// does.
    pub fn push(&mut self, datagram: &[u8]) -> ClientHello {
        if self.outcome != ClientHello::Invalid && is_client_datagram(datagram) {
            let opened = self.packet_numbers.len();
            let read = self.read_datagram(datagram);
            if self.outcome == ClientHello::Incomplete {
                self.outcome = match read {
                    Some(()) => self.parse(),
                    None => ClientHello::Invalid,
                };
            }
            if read.is_some() && self.packet_numbers.len() > opened {
                self.datagrams.push(Bytes::copy_from_slice(datagram));
            }
        }
        self.outcome.clone()
    }

    /// The client's datagrams in which a packet authenticated for the first time, in arrival
    /// order, for the relay to replay to the device that admits it. No other datagram carries
    /// anything the device lacks: QUIC never reuses a packet number, so the rest are network
    /// duplicates, byte for byte, and the device's endpoint takes no 0-RTT.
    pub fn take_datagrams(&mut self) -> Vec<Bytes> {
        mem::take(&mut self.datagrams)
    }

    /// Reads the coalesced packets of a datagram until the budget runs out or a packet is
    /// malformed or not this client's. Zero bytes or a short header after them end it free.
    /// `None` on a protocol violation in a packet that authenticated.
    fn read_datagram(&mut self, datagram: &[u8]) -> Option<()> {
        let mut rest = datagram;
        while rest.first().is_some_and(|&first| first & LONG_HEADER != 0)
            && self.packets < MAX_INITIAL_PACKETS
        {
            self.packets += 1;
            let Some((header, pn_offset, end)) = self.packet_bounds(rest) else {
                break;
            };
            if header.packet_type() == INITIAL {
                self.read_packet(&rest[..end], pn_offset)?;
            }
            rest = &rest[end..];
        }
        Some(())
    }

    /// The header of the long-header packet of this client at the start of `rest`, where its
    /// packet number starts, and where it ends.
    fn packet_bounds<'a>(&self, rest: &'a [u8]) -> Option<(LongHeader<'a>, usize, usize)> {
        let bounds = packet_bounds(rest)?;
        let header = &bounds.0;
        let ours = header.version == QUIC_V1
            && header.dcid == self.dcid.as_slice()
            && header.scid == self.scid.as_slice();
        ours.then_some(bounds)
    }

    /// Opens one Initial and reads its frames, unless it fails to authenticate or repeats a
    /// packet number. `None` on a protocol violation.
    fn read_packet(&mut self, packet: &[u8], pn_offset: usize) -> Option<()> {
        let mut buffer = [0; MAX_CLIENT_PACKET];
        let opened = buffer.get_mut(..packet.len())?;
        opened.copy_from_slice(packet);
        let expected = self
            .packet_numbers
            .iter()
            .max()
            .map_or(0, |&largest| largest + 1);
        let Some((first, number, payload)) =
            open_packet(&self.keys.remote, opened, pn_offset, expected)
        else {
            return Some(());
        };
        if self.packet_numbers.contains(&number) {
            return Some(());
        }
        self.packet_numbers.push(number);
        if first & RESERVED_BITS != 0 {
            return None;
        }
        self.read_frames(payload)
    }

    /// Reads the frames of a decrypted Initial. `None` on a frame an Initial must not carry,
    /// a malformed frame, an empty payload, or CRYPTO data past [`crypto_end`](Self::crypto_end)
    /// or at odds with what arrived before.
    fn read_frames(&mut self, payload: &[u8]) -> Option<()> {
        if payload.is_empty() {
            return None;
        }
        let mut frames = Reader(payload);
        while !frames.is_empty() {
            match frames.u8()? {
                FRAME_PADDING | FRAME_PING => {}
                kind @ (FRAME_ACK | FRAME_ACK_ECN) => {
                    frames.varint()?;
                    frames.varint()?;
                    let ranges = frames.varint()?;
                    frames.varint()?;
                    for _ in 0..ranges {
                        frames.varint()?;
                        frames.varint()?;
                    }
                    if kind == FRAME_ACK_ECN {
                        for _ in 0..ECN_COUNTS {
                            frames.varint()?;
                        }
                    }
                }
                FRAME_CRYPTO => {
                    let offset = usize::try_from(frames.varint()?).ok()?;
                    let length = usize::try_from(frames.varint()?).ok()?;
                    let data = frames.take(length)?;
                    self.add_crypto(offset, data)?;
                }
                FRAME_CONNECTION_CLOSE => {
                    frames.varint()?;
                    frames.varint()?;
                    let reason = usize::try_from(frames.varint()?).ok()?;
                    frames.take(reason)?;
                }
                _ => return None,
            }
        }
        Some(())
    }

    fn add_crypto(&mut self, offset: usize, data: &[u8]) -> Option<()> {
        let end = offset
            .checked_add(data.len())
            .filter(|&end| end <= self.crypto_end())?;
        if end > self.crypto.len() {
            self.crypto.resize(end, 0);
            self.received.resize(end.div_ceil(WORD_BITS), 0);
        }
        for (index, &byte) in (offset..end).zip(data) {
            if self.has(index) {
                if self.crypto[index] != byte {
                    return None;
                }
            } else {
                self.crypto[index] = byte;
                self.received[index / WORD_BITS] |= 1 << (index % WORD_BITS);
            }
        }
        while self.has(self.contiguous) {
            self.contiguous += 1;
        }
        (self.crypto.len() <= self.crypto_end()).then_some(())
    }

    /// Where the hello's CRYPTO data ends: as its handshake header declares once that has
    /// arrived, [`MAX_CLIENT_HELLO`] until then.
    fn crypto_end(&self) -> usize {
        message_end(&self.crypto[..self.contiguous])
            .map_or(MAX_CLIENT_HELLO, |end| end.min(MAX_CLIENT_HELLO))
    }

    fn has(&self, index: usize) -> bool {
        self.received
            .get(index / WORD_BITS)
            .is_some_and(|word| word & 1 << (index % WORD_BITS) != 0)
    }

    fn parse(&self) -> ClientHello {
        match parse_handshake(&self.crypto[..self.contiguous]) {
            ClientHello::Incomplete if self.packets >= MAX_INITIAL_PACKETS => ClientHello::Invalid,
            parsed => parsed,
        }
    }

    /// A server Initial that closes the client's connection attempt with the TLS
    /// `access_denied` crypto error, so a refused client fails at once, as the TCP path's
    /// alert does. At most [`MAX_REFUSAL`] bytes, far less than the client's Initial. It is
    /// sealed once: every call answers the same packet.
    pub fn refusal(&mut self) -> Result<&[u8], QuicError> {
        let refusal = match self.refusal.take() {
            Some(refusal) => refusal,
            None => self.seal_refusal()?,
        };
        Ok(self.refusal.insert(refusal))
    }

    fn seal_refusal(&self) -> Result<Vec<u8>, QuicError> {
        let mut scid = [0; CONNECTION_ID_LEN];
        SystemRandom::new()
            .fill(&mut scid)
            .map_err(|_| QuicError::Random)?;
        let mut frame = vec![FRAME_CONNECTION_CLOSE];
        frame.extend_from_slice(
            &(TWO_BYTE_VARINT | CRYPTO_ERROR_BASE | u16::from(ACCESS_DENIED)).to_be_bytes(),
        );
        frame.push(0);
        frame.push(u8::try_from(REFUSAL_REASON.len()).map_err(|_| QuicError::Seal)?);
        frame.extend_from_slice(REFUSAL_REASON);
        seal_initial(
            &self.keys.local,
            &self.scid,
            &scid,
            REFUSAL_PACKET_NUMBER,
            REFUSAL_PN_LEN,
            &frame,
        )
    }
}

/// The long-header packet at the start of `rest`, other than Retry: its header, where its
/// packet number starts, and where it ends. `None` unless it is whole and long enough for a
/// header protection sample.
fn packet_bounds(rest: &[u8]) -> Option<(LongHeader<'_>, usize, usize)> {
    let header = long_header(rest)?;
    if header.packet_type() == RETRY {
        return None;
    }
    let mut reader = Reader(rest.get(header.length()..)?);
    if header.packet_type() == INITIAL {
        let token_length = usize::try_from(reader.varint()?).ok()?;
        reader.take(token_length)?;
    }
    let length = usize::try_from(reader.varint()?).ok()?;
    let pn_offset = rest.len() - reader.0.len();
    let end = pn_offset
        .checked_add(length)
        .filter(|&end| end <= rest.len() && pn_offset + MAX_PN_LEN + MAX_SAMPLE <= end)?;
    Some((header, pn_offset, end))
}

/// Removes the header protection of `packet`, whose packet number starts at `pn_offset`, and
/// decrypts it in place: its first byte, its packet number, and its plaintext. `None` when it
/// does not authenticate.
fn open_packet<'p>(
    keys: &DirectionalKeys,
    packet: &'p mut [u8],
    pn_offset: usize,
    expected: u64,
) -> Option<(u8, u64, &'p [u8])> {
    let sample_length = keys.header.sample_len();
    let sample_start = pn_offset + MAX_PN_LEN;
    let mut sample = [0; MAX_SAMPLE];
    let sample = sample.get_mut(..sample_length)?;
    sample.copy_from_slice(packet.get(sample_start..sample_start + sample_length)?);
    let (head, tail) = packet.split_at_mut(pn_offset);
    let first = head.first_mut()?;
    keys.header
        .decrypt_in_place(sample, first, tail.get_mut(..MAX_PN_LEN)?)
        .ok()?;
    let first = *first;
    let pn_length = usize::from(first & PN_LENGTH_MASK) + 1;
    let truncated = tail[..pn_length]
        .iter()
        .fold(0_u64, |number, &byte| number << u8::BITS | u64::from(byte));
    let number = decode_packet_number(expected, truncated, pn_length);
    let (header, payload) = packet.split_at_mut(pn_offset + pn_length);
    let plain = keys.packet.decrypt_in_place(number, header, payload).ok()?;
    Some((first, number, plain))
}

/// RFC 9000, appendix A.3, from the packet number `expected` next.
fn decode_packet_number(expected: u64, truncated: u64, pn_length: usize) -> u64 {
    let window = 1_u64 << (u8::BITS as usize * pn_length);
    let half = window / 2;
    let mask = window - 1;
    let candidate = (expected & !mask) | truncated;
    if candidate + half <= expected && candidate < MAX_PACKET_NUMBER - window {
        candidate + window
    } else if candidate > expected + half && candidate >= window {
        candidate - window
    } else {
        candidate
    }
}

/// A v1 Initial packet carrying `frames`, sealed with `keys` and the low `pn_length` bytes of
/// `packet_number`, padded only as far as header protection needs.
fn seal_initial(
    keys: &DirectionalKeys,
    dcid: &[u8],
    scid: &[u8],
    packet_number: u64,
    pn_length: usize,
    frames: &[u8],
) -> Result<Vec<u8>, QuicError> {
    if !(1..=MAX_PN_LEN).contains(&pn_length) {
        return Err(QuicError::Seal);
    }
    let tag_length = keys.packet.tag_len();
    let sample_length = keys.header.sample_len();
    let minimum = (MAX_PN_LEN + sample_length).saturating_sub(pn_length + tag_length);
    let mut payload = frames.to_vec();
    if payload.len() < minimum {
        payload.resize(minimum, FRAME_PADDING);
    }
    let length = u16::try_from(pn_length + payload.len() + tag_length)
        .ok()
        .filter(|&length| length < TWO_BYTE_VARINT)
        .ok_or(QuicError::Seal)?;
    let pn_bits = u8::try_from(pn_length - 1).map_err(|_| QuicError::Seal)?;
    let mut packet = vec![LONG_HEADER | FIXED_BIT | INITIAL << TYPE_SHIFT | pn_bits];
    packet.extend_from_slice(&QUIC_V1.to_be_bytes());
    push_cid(&mut packet, dcid).ok_or(QuicError::ConnectionId)?;
    push_cid(&mut packet, scid).ok_or(QuicError::ConnectionId)?;
    packet.push(0);
    packet.extend_from_slice(&(TWO_BYTE_VARINT | length).to_be_bytes());
    let pn_offset = packet.len();
    let pn_bytes = packet_number.to_be_bytes();
    packet.extend_from_slice(&pn_bytes[pn_bytes.len() - pn_length..]);
    let tag = keys
        .packet
        .encrypt_in_place(packet_number, &packet, &mut payload)
        .map_err(|_| QuicError::Seal)?;
    packet.extend_from_slice(&payload);
    packet.extend_from_slice(tag.as_ref());
    let sample_start = pn_offset + MAX_PN_LEN;
    let mut sample = [0; MAX_SAMPLE];
    let sample = sample.get_mut(..sample_length).ok_or(QuicError::Seal)?;
    sample.copy_from_slice(
        packet
            .get(sample_start..sample_start + sample_length)
            .ok_or(QuicError::Seal)?,
    );
    let (head, tail) = packet.split_at_mut(pn_offset);
    let first = head.first_mut().ok_or(QuicError::Seal)?;
    keys.header
        .encrypt_in_place(sample, first, &mut tail[..pn_length])
        .map_err(|_| QuicError::Seal)?;
    Ok(packet)
}

impl Reader<'_> {
    fn varint(&mut self) -> Option<u64> {
        let first = self.u8()?;
        let length = 1_usize << (first >> VARINT_LENGTH_SHIFT);
        let rest = self.take(length - 1)?;
        Some(
            rest.iter()
                .fold(u64::from(first & VARINT_VALUE_MASK), |value, &byte| {
                    value << u8::BITS | u64::from(byte)
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::{
        net::{Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket},
        sync::Arc,
    };

    use caudra_proxy::tls::{crypto_provider, testing::classical};
    use quinn::{
        ClientConfig, Connection, ConnectionError, ConnectionIdGenerator, Endpoint, EndpointConfig,
        ServerConfig, TokioRuntime, TransportErrorCode,
        crypto::rustls::{QuicClientConfig, QuicServerConfig},
    };
    use rustls::{
        RootCertStore, Side,
        crypto::CryptoProvider,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
        quic::{ClientConnection, Version},
        version::TLS13,
    };
    use test_case::test_case;
    use tokio::{net::UdpSocket, sync::mpsc, task::JoinHandle};

    use super::{
        ACCESS_DENIED, CONNECTION_ID_LEN, Classified, ClientHello, FIXED_BIT, FRAME_CRYPTO,
        FRAME_PADDING, FRAME_PING, INITIAL, InitialAssembler, LONG_HEADER, MAX_INITIAL_PACKETS,
        MAX_REFUSAL, MIN_CLIENT_DATAGRAM, MIN_SHORT_PACKET, QUIC_V1, RETRY, ROUTE_LEN, Route,
        RoutedCidGenerator, TYPE_SHIFT, classify, decode_packet_number, initial_keys, long_header,
        open_packet, seal_initial, version_negotiation,
    };
    use crate::{
        testing::within,
        wire::{MAX_CLIENT_HELLO, MAX_CLIENT_PACKET},
    };

    const HOST: &str = "quiet-otter-7f3k.d.caudra.net";
    const LARGE_HELLO_ALPNS: u8 = 20;
    const ALPN_LENGTH: usize = 100;
    const ALPN_FIRST: u8 = b'a';
    const DRAFT_29: u32 = 0xff00_001d;
    const CHUNK: usize = 1000;
    const DCID: [u8; 8] = [0xd1; 8];
    const OTHER_DCID: [u8; 8] = [0xd2; 8];
    const SCID: [u8; 8] = [0x5c; 8];
    const OTHER_SCID: [u8; 8] = [0x5d; 8];
    const MAX_UDP: usize = 65_535;
    const FRAME_STREAM: u8 = 0x08;
    const HANDSHAKE_SERVER_HELLO: u8 = 2;
    const ROUTE: [u8; ROUTE_LEN] = [0x7e; ROUTE_LEN];
    const RANDOM_BYTE: u8 = 0x42;
    const ROUTED_CID: [u8; CONNECTION_ID_LEN] = {
        let mut cid = [RANDOM_BYTE; CONNECTION_ID_LEN];
        let mut index = 0;
        while index < ROUTE_LEN {
            cid[index] = ROUTE[index];
            index += 1;
        }
        cid
    };
    const LONG_INITIAL: u8 = LONG_HEADER | FIXED_BIT | INITIAL << TYPE_SHIFT;
    const ZERO_RTT: u8 = 1;
    const HELLO_HEADER: usize = 4;
    const LONG_ZERO_RTT: u8 = LONG_HEADER | FIXED_BIT | ZERO_RTT << TYPE_SHIFT;
    const LONG_RETRY: u8 = LONG_HEADER | FIXED_BIT | RETRY << TYPE_SHIFT;
    const V1_HANDSHAKE_FIRST: u8 = LONG_HEADER | FIXED_BIT | 0x20;
    const ECHO: &[u8] = b"routed";
    const CLIENT_PN_LENGTH: usize = 1;
    const ONE_BYTE_VARINT_MAX: usize = 63;
    const TWO_BYTE_VARINT: u16 = 0x4000;
    const ONE_BYTE_FRAMES_PER_PACKET: usize = 200;
    const GENERATED_CIDS: usize = 64;
    const ROUTE_TEXT: &str = "fn5-fn5-fn4";
    const RFC_DCID: &str = "8394c8f03e515708";
    const RFC_HOST: &str = "example.com";
    const RFC_CLIENT_PN: u64 = 2;
    const RFC_CLIENT_PN_LENGTH: usize = 4;
    const RFC_CLIENT_PAYLOAD: usize = 1162;
    const RFC_CLIENT_CRYPTO: &str = "060040f1010000ed0303ebf8fa56f12939b9584a3896472ec40bb863cfd3e86804fe3a47f06a2b69484c00000413011302010000c000000010000e00000b6578616d706c652e636f6dff01000100000a00080006001d0017001800100007000504616c706e000500050100000000003300260024001d00209370b2c9caa47fbabaf4559fedba753de171fa71f50f1ce15d43e994ec74d748002b0003020304000d0010000e0403050306030203080408050806002d00020101001c00024001003900320408ffffffffffffffff05048000ffff07048000ffff0801100104800075300901100f088394c8f03e51570806048000ffff";
    const RFC_CLIENT_PACKET: &str = "c000000001088394c8f03e5157080000449e7b9aec34d1b1c98dd7689fb8ec11d242b123dc9bd8bab936b47d92ec356c0bab7df5976d27cd449f63300099f3991c260ec4c60d17b31f8429157bb35a1282a643a8d2262cad67500cadb8e7378c8eb7539ec4d4905fed1bee1fc8aafba17c750e2c7ace01e6005f80fcb7df621230c83711b39343fa028cea7f7fb5ff89eac2308249a02252155e2347b63d58c5457afd84d05dfffdb20392844ae812154682e9cf012f9021a6f0be17ddd0c2084dce25ff9b06cde535d0f920a2db1bf362c23e596d11a4f5a6cf3948838a3aec4e15daf8500a6ef69ec4e3feb6b1d98e610ac8b7ec3faf6ad760b7bad1db4ba3485e8a94dc250ae3fdb41ed15fb6a8e5eba0fc3dd60bc8e30c5c4287e53805db059ae0648db2f64264ed5e39be2e20d82df566da8dd5998ccabdae053060ae6c7b4378e846d29f37ed7b4ea9ec5d82e7961b7f25a9323851f681d582363aa5f89937f5a67258bf63ad6f1a0b1d96dbd4faddfcefc5266ba6611722395c906556be52afe3f565636ad1b17d508b73d8743eeb524be22b3dcbc2c7468d54119c7468449a13d8e3b95811a198f3491de3e7fe942b330407abf82a4ed7c1b311663ac69890f4157015853d91e923037c227a33cdd5ec281ca3f79c44546b9d90ca00f064c99e3dd97911d39fe9c5d0b23a229a234cb36186c4819e8b9c5927726632291d6a418211cc2962e20fe47feb3edf330f2c603a9d48c0fcb5699dbfe5896425c5bac4aee82e57a85aaf4e2513e4f05796b07ba2ee47d80506f8d2c25e50fd14de71e6c418559302f939b0e1abd576f279c4b2e0feb85c1f28ff18f58891ffef132eef2fa09346aee33c28eb130ff28f5b766953334113211996d20011a198e3fc433f9f2541010ae17c1bf202580f6047472fb36857fe843b19f5984009ddc324044e847a4f4a0ab34f719595de37252d6235365e9b84392b061085349d73203a4a13e96f5432ec0fd4a1ee65accdd5e3904df54c1da510b0ff20dcc0c77fcb2c0e0eb605cb0504db87632cf3d8b4dae6e705769d1de354270123cb11450efc60ac47683d7b8d0f811365565fd98c4c8eb936bcab8d069fc33bd801b03adea2e1fbc5aa463d08ca19896d2bf59a071b851e6c239052172f296bfb5e72404790a2181014f3b94a4e97d117b438130368cc39dbb2d198065ae3986547926cd2162f40a29f0c3c8745c0f50fba3852e566d44575c29d39a03f0cda721984b6f440591f355e12d439ff150aab7613499dbd49adabc8676eef023b15b65bfc5ca06948109f23f350db82123535eb8a7433bdabcb909271a6ecbcb58b936a88cd4e8f2e6ff5800175f113253d8fa9ca8885c2f552e657dc603f252e1a8e308f76f0be79e2fb8f5d5fbbe2e30ecadd220723c8c0aea8078cdfcb3868263ff8f0940054da48781893a7e49ad5aff4af300cd804a6b6279ab3ff3afb64491c85194aab760d58a606654f9f4400e8b38591356fbf6425aca26dc85244259ff2b19c41b9f96f3ca9ec1dde434da7d2d392b905ddf3d1f9af93d1af5950bd493f5aa731b4056df31bd267b6b90a079831aaf579be0a39013137aac6d404f518cfd46840647e78bfe706ca4cf5e9c5453e9f7cfd2b8b4c8d169a44e55c88d4a9a7f9474241e221af44860018ab0856972e194cd934";
    const RFC_SERVER_SCID: &str = "f067a5502a4262b5";
    const RFC_SERVER_PN: u64 = 1;
    const RFC_SERVER_PN_LENGTH: usize = 2;
    const RFC_SERVER_PAYLOAD: &str = "02000000000600405a020000560303eefce7f7b37ba1d1632e96677825ddf73988cfc79825df566dc5430b9a045a1200130100002e00330024001d00209d3c940d89690b84d08a60993c144eca684d1081287c834d5311bcf32bb9da1a002b00020304";
    const RFC_SERVER_PACKET: &str = "cf000000010008f067a5502a4262b5004075c0d95a482cd0991cd25b0aac406a5816b6394100f37a1c69797554780bb38cc5a99f5ede4cf73c3ec2493a1839b3dbcba3f6ea46c5b7684df3548e7ddeb9c3bf9c73cc3f3bded74b562bfb19fb84022f8ef4cdd93795d77d06edbb7aaf2f58891850abbdca3d20398c276456cbc42158407dd074ee";

    #[derive(Debug, Clone, Copy)]
    enum Order {
        Sequential,
        Reversed,
        Duplicated,
        Overlapping,
    }

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    }

    fn loopback() -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0))
    }

    fn client_tls(provider: Arc<CryptoProvider>, alpns: u8) -> rustls::ClientConfig {
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&TLS13])
            .unwrap()
            .with_root_certificates(RootCertStore::empty())
            .with_no_client_auth();
        config.alpn_protocols = (0..alpns)
            .map(|index| vec![ALPN_FIRST + index; ALPN_LENGTH])
            .collect();
        config
    }

    /// The handshake bytes of a ClientHello offering `alpns` long protocol names.
    fn hello(alpns: u8) -> Vec<u8> {
        hello_on(crypto_provider(), alpns)
    }

    /// The hello of a build before post-quantum key exchange, which fits one Initial.
    fn classical_hello() -> Vec<u8> {
        hello_on(classical(), 0)
    }

    fn hello_on(provider: Arc<CryptoProvider>, alpns: u8) -> Vec<u8> {
        let mut connection = ClientConnection::new(
            Arc::new(client_tls(provider, alpns)),
            Version::V1,
            ServerName::try_from(HOST).unwrap(),
            Vec::new(),
        )
        .unwrap();
        let mut hello = Vec::new();
        connection.write_hs(&mut hello);
        hello
    }

    fn varint(value: usize) -> Vec<u8> {
        match u16::try_from(value) {
            Ok(small) if value <= ONE_BYTE_VARINT_MAX => vec![u8::try_from(small).unwrap()],
            Ok(medium) if medium < TWO_BYTE_VARINT => {
                (TWO_BYTE_VARINT | medium).to_be_bytes().to_vec()
            }
            _ => (0x8000_0000 | u32::try_from(value).unwrap())
                .to_be_bytes()
                .to_vec(),
        }
    }

    fn crypto_frame(offset: usize, data: &[u8]) -> Vec<u8> {
        [
            vec![FRAME_CRYPTO],
            varint(offset),
            varint(data.len()),
            data.to_vec(),
        ]
        .concat()
    }

    fn sealed(dcid: &[u8], scid: &[u8], packet_number: u8, frames: &[u8]) -> Vec<u8> {
        let keys = initial_keys(dcid, Side::Client).unwrap();
        seal_initial(
            &keys.local,
            dcid,
            scid,
            u64::from(packet_number),
            CLIENT_PN_LENGTH,
            frames,
        )
        .unwrap()
    }

    /// A client Initial to `dcid` carrying `frames`, padded to a whole client datagram.
    fn client_initial(dcid: &[u8], packet_number: u8, frames: &[u8]) -> Vec<u8> {
        let mut frames = frames.to_vec();
        frames.resize(frames.len().max(MIN_CLIENT_DATAGRAM), FRAME_PADDING);
        sealed(dcid, &SCID, packet_number, &frames)
    }

    fn initials(order: Order) -> Vec<Vec<u8>> {
        let hello = hello(LARGE_HELLO_ALPNS);
        assert!(hello.len() > CHUNK);
        let step = match order {
            Order::Overlapping => CHUNK / 2,
            Order::Sequential | Order::Reversed | Order::Duplicated => CHUNK,
        };
        let mut packets: Vec<Vec<u8>> = (0..hello.len())
            .step_by(step)
            .enumerate()
            .map(|(number, start)| {
                let frame = crypto_frame(start, &hello[start..(start + CHUNK).min(hello.len())]);
                client_initial(&DCID, u8::try_from(number).unwrap(), &frame)
            })
            .collect();
        match order {
            Order::Reversed => packets.reverse(),
            Order::Duplicated => {
                packets = packets
                    .into_iter()
                    .flat_map(|packet| [packet.clone(), packet])
                    .collect();
            }
            Order::Sequential | Order::Overlapping => {}
        }
        packets
    }

    fn assemble(datagrams: &[Vec<u8>]) -> ClientHello {
        let (first, rest) = datagrams.split_first().unwrap();
        let (mut assembler, mut answer) = InitialAssembler::start(first).unwrap();
        for datagram in rest {
            answer = assembler.push(datagram);
        }
        answer
    }

    #[test_case(Order::Sequential ; "in_order")]
    #[test_case(Order::Reversed ; "reversed")]
    #[test_case(Order::Overlapping ; "overlapping")]
    #[test_case(Order::Duplicated ; "duplicated")]
    fn reassembles_a_client_hello_across_initials(order: Order) {
        let datagrams = initials(order);
        assert!(datagrams.len() > 1);
        assert_eq!(assemble(&datagrams), ClientHello::ServerName(HOST.into()));
    }

    #[test]
    fn answers_incomplete_until_the_last_piece_arrives() {
        let datagrams = initials(Order::Reversed);
        let (last, rest) = datagrams.split_last().unwrap();
        let (first, middle) = rest.split_first().unwrap();
        let (mut assembler, answer) = InitialAssembler::start(first).unwrap();
        assert_eq!(answer, ClientHello::Incomplete);
        for datagram in middle {
            assert_eq!(assembler.push(datagram), ClientHello::Incomplete);
        }
        assert_eq!(assembler.push(last), ClientHello::ServerName(HOST.into()));
    }

    #[test]
    fn many_one_byte_disjoint_frames_reassemble() {
        let hello = hello(0);
        let offsets = (0..hello.len())
            .step_by(2)
            .rev()
            .chain((1..hello.len()).step_by(2));
        let frames: Vec<Vec<u8>> = offsets
            .map(|offset| crypto_frame(offset, &hello[offset..=offset]))
            .collect();
        let datagrams: Vec<Vec<u8>> = frames
            .chunks(ONE_BYTE_FRAMES_PER_PACKET)
            .enumerate()
            .map(|(number, frames)| {
                client_initial(&DCID, u8::try_from(number).unwrap(), &frames.concat())
            })
            .collect();
        assert!(datagrams.len() <= MAX_INITIAL_PACKETS);
        assert!(
            datagrams
                .iter()
                .all(|datagram| datagram.len() <= MAX_CLIENT_PACKET)
        );
        assert_eq!(assemble(&datagrams), ClientHello::ServerName(HOST.into()));
    }

    #[test]
    fn conflicting_crypto_bytes_are_invalid() {
        let hello = hello(LARGE_HELLO_ALPNS);
        let mut altered = hello[CHUNK / 2..CHUNK + CHUNK / 2].to_vec();
        altered[0] ^= 1;
        let datagrams = [
            client_initial(&DCID, 0, &crypto_frame(0, &hello[..CHUNK])),
            client_initial(&DCID, 1, &crypto_frame(CHUNK / 2, &altered)),
        ];
        assert_eq!(assemble(&datagrams), ClientHello::Invalid);
    }

    #[test]
    fn a_repeated_packet_number_is_ignored() {
        let mut datagrams = initials(Order::Sequential);
        let replay = client_initial(&DCID, 0, &crypto_frame(0, &[HANDSHAKE_SERVER_HELLO; CHUNK]));
        datagrams.insert(1, replay);
        assert_eq!(assemble(&datagrams), ClientHello::ServerName(HOST.into()));
    }

    /// One datagram coalescing `count` Initials that together carry a small hello, the last
    /// padded so the datagram is a whole client datagram.
    fn coalesced(count: usize) -> Vec<u8> {
        let hello = classical_hello();
        let packet = |index: usize, padding: usize| {
            let range = index * hello.len() / count..(index + 1) * hello.len() / count;
            let mut frames = crypto_frame(range.start, &hello[range]);
            frames.resize(frames.len() + padding, FRAME_PADDING);
            sealed(&DCID, &SCID, u8::try_from(index).unwrap(), &frames)
        };
        let unpadded: Vec<u8> = (0..count).flat_map(|index| packet(index, 0)).collect();
        let padding = MIN_CLIENT_DATAGRAM.saturating_sub(unpadded.len());
        let datagram: Vec<u8> = (0..count)
            .flat_map(|index| packet(index, if index + 1 == count { padding } else { 0 }))
            .collect();
        assert!((MIN_CLIENT_DATAGRAM..=MAX_CLIENT_PACKET).contains(&datagram.len()));
        datagram
    }

    #[test_case(MAX_INITIAL_PACKETS, ClientHello::ServerName(HOST.into()) ; "within_the_budget")]
    #[test_case(MAX_INITIAL_PACKETS + 1, ClientHello::Invalid ; "past_the_budget")]
    fn every_coalesced_packet_counts_toward_the_budget(count: usize, answer: ClientHello) {
        let (_, hello) = InitialAssembler::start(&coalesced(count)).unwrap();
        assert_eq!(hello, answer);
    }

    fn short_datagram(datagram: &[u8]) -> Vec<u8> {
        datagram[..MIN_CLIENT_DATAGRAM - 1].to_vec()
    }

    fn oversized_datagram(datagram: &[u8]) -> Vec<u8> {
        let mut oversized = datagram.to_vec();
        oversized.resize(MAX_CLIENT_PACKET + 1, FRAME_PADDING);
        oversized
    }

    #[test_case(short_datagram ; "short")]
    #[test_case(oversized_datagram ; "oversized")]
    fn ignores_datagrams_of_the_wrong_size_without_counting_them(resize: fn(&[u8]) -> Vec<u8>) {
        let datagrams = initials(Order::Sequential);
        let (first, rest) = datagrams.split_first().unwrap();
        let (mut assembler, _) = InitialAssembler::start(first).unwrap();
        let resized = resize(&datagrams[1]);
        for _ in 0..=MAX_INITIAL_PACKETS {
            assert_eq!(assembler.push(&resized), ClientHello::Incomplete);
        }
        let answers: Vec<ClientHello> = rest
            .iter()
            .map(|datagram| assembler.push(datagram))
            .collect();
        assert_eq!(answers.last(), Some(&ClientHello::ServerName(HOST.into())));
        assert!(InitialAssembler::start(&resize(first)).is_none());
    }

    fn cut_packet(datagram: &[u8]) -> Vec<u8> {
        datagram[..datagram.len() - 1].to_vec()
    }

    fn flipped_tag(datagram: &[u8]) -> Vec<u8> {
        let mut damaged = datagram.to_vec();
        if let Some(last) = damaged.last_mut() {
            *last ^= 1;
        }
        damaged
    }

    fn other_dcid(_: &[u8]) -> Vec<u8> {
        client_initial(&OTHER_DCID, 1, &crypto_frame(0, b"x"))
    }

    fn other_scid(_: &[u8]) -> Vec<u8> {
        let mut frames = crypto_frame(0, b"x");
        frames.resize(MIN_CLIENT_DATAGRAM, FRAME_PADDING);
        sealed(&DCID, &OTHER_SCID, 1, &frames)
    }

    fn garbage(datagram: &[u8]) -> Vec<u8> {
        let header = long_header(datagram).unwrap().length();
        let mut damaged = vec![FRAME_PADDING; datagram.len()];
        damaged[..header].copy_from_slice(&datagram[..header]);
        damaged
    }

    #[test_case(cut_packet ; "cut_packet")]
    #[test_case(flipped_tag ; "flipped_tag")]
    #[test_case(other_dcid ; "other_dcid")]
    #[test_case(other_scid ; "other_scid")]
    #[test_case(garbage ; "garbage")]
    fn skips_damaged_initials_until_the_packet_limit(damage: fn(&[u8]) -> Vec<u8>) {
        let datagrams = initials(Order::Sequential);
        let damaged = damage(&datagrams[1]);
        let (first, rest) = datagrams.split_first().unwrap();
        let (mut assembler, _) = InitialAssembler::start(first).unwrap();
        assert_eq!(assembler.push(&damaged), ClientHello::Incomplete);
        let answers: Vec<ClientHello> = rest
            .iter()
            .map(|datagram| assembler.push(datagram))
            .collect();
        assert_eq!(answers.last(), Some(&ClientHello::ServerName(HOST.into())));

        let (mut assembler, _) = InitialAssembler::start(first).unwrap();
        for _ in 2..MAX_INITIAL_PACKETS {
            assert_eq!(assembler.push(&damaged), ClientHello::Incomplete);
        }
        assert_eq!(assembler.push(&damaged), ClientHello::Invalid);
        assert_eq!(assembler.push(&datagrams[1]), ClientHello::Invalid);
    }

    #[test_case(&[FRAME_STREAM, 0, 1, 0xaa] ; "stream_frame")]
    #[test_case(&crypto_frame(MAX_CLIENT_HELLO, b"x") ; "crypto_past_the_limit")]
    #[test_case(&[FRAME_CRYPTO, 0, 0x50, 0x00] ; "crypto_past_the_packet")]
    #[test_case(&crypto_frame(0, &[HANDSHAKE_SERVER_HELLO, 0, 0, 0]) ; "not_a_client_hello")]
    fn an_authenticated_protocol_violation_is_invalid(frames: &[u8]) {
        let datagram = client_initial(&DCID, 0, frames);
        let (_, answer) = InitialAssembler::start(&datagram).unwrap();
        assert_eq!(answer, ClientHello::Invalid);
    }

    fn with_version(version: u32) -> Vec<u8> {
        let mut datagram = initials(Order::Sequential).remove(0);
        datagram[1..5].copy_from_slice(&version.to_be_bytes());
        datagram
    }

    fn with_first(first: u8) -> Vec<u8> {
        let mut datagram = initials(Order::Sequential).remove(0);
        datagram[0] = first;
        datagram
    }

    #[test_case(with_version(DRAFT_29) ; "draft_version")]
    #[test_case(with_first(V1_HANDSHAKE_FIRST) ; "handshake_packet")]
    #[test_case(client_initial(&DCID[..4], 0, b"\x01") ; "short_dcid")]
    #[test_case(flipped_tag(&initials(Order::Sequential)[0]) ; "unauthenticated")]
    #[test_case(long_packet(LONG_INITIAL, QUIC_V1, &DCID, MIN_CLIENT_DATAGRAM) ; "no_room_for_a_sample")]
    fn refuses_to_start_on_other_datagrams(datagram: Vec<u8>) {
        assert!(InitialAssembler::start(&datagram).is_none());
    }

    /// The halves of a small hello, each in a client Initial from `scid` to `dcid`.
    fn split_hello(dcid: &[u8], scid: &[u8]) -> [Vec<u8>; 2] {
        let hello = hello(0);
        let half = hello.len() / 2;
        [(0, 0..half), (1, half..hello.len())].map(|(number, range)| {
            let mut frames = crypto_frame(range.start, &hello[range]);
            frames.resize(MIN_CLIENT_DATAGRAM, FRAME_PADDING);
            sealed(dcid, scid, number, &frames)
        })
    }

    #[test]
    fn a_routed_looking_original_dcid_starts_a_handshake_like_any_other() {
        let [first, second] = split_hello(&ROUTED_CID, &SCID);
        assert_eq!(
            classify(&first),
            Classified::Initial {
                dcid: &ROUTED_CID,
                scid: &SCID,
                routed: Some(Route(ROUTE))
            }
        );
        let (mut assembler, answer) = InitialAssembler::start(&first).unwrap();
        assert_eq!(answer, ClientHello::Incomplete);
        assert_eq!(assembler.original_dcid(), ROUTED_CID);
        assert_eq!(
            assembler.push(&second),
            ClientHello::ServerName(HOST.into())
        );
        assert_eq!(assembler.take_datagrams(), [first, second]);
    }

    #[test]
    fn an_initial_with_another_client_scid_is_another_handshake() {
        let [first, _] = split_hello(&DCID, &SCID);
        let [_, other_client] = split_hello(&DCID, &OTHER_SCID);
        let (mut pending, _) = InitialAssembler::start(&first).unwrap();
        assert!(matches!(
            classify(&other_client),
            Classified::Initial { dcid, scid, .. }
                if dcid == pending.original_dcid() && scid != pending.client_scid()
        ));
        assert_eq!(pending.push(&other_client), ClientHello::Incomplete);
        assert_eq!(pending.take_datagrams(), [first]);
        let (fresh, _) = InitialAssembler::start(&other_client).unwrap();
        assert_eq!(fresh.client_scid(), OTHER_SCID);
    }

    #[test]
    fn a_new_handshake_from_the_same_address_is_a_new_admission() {
        let datagrams = initials(Order::Sequential);
        let (mut pending, _) = InitialAssembler::start(&datagrams[0]).unwrap();
        let other = client_initial(&OTHER_DCID, 0, &crypto_frame(0, &classical_hello()));
        let Classified::Initial { dcid, routed, .. } = classify(&other) else {
            panic!("expected an Initial");
        };
        assert_ne!(dcid, pending.original_dcid());
        assert_eq!(routed, None);
        assert_eq!(pending.push(&other), ClientHello::Incomplete);
        let (mut fresh, answer) = InitialAssembler::start(&other).unwrap();
        assert_eq!(answer, ClientHello::ServerName(HOST.into()));
        assert_eq!(fresh.take_datagrams(), [other]);
    }

    #[test]
    fn keeps_reading_after_the_answer_until_the_budget_runs_out() {
        let datagrams = initials(Order::Sequential);
        let (first, rest) = datagrams.split_first().unwrap();
        let (mut assembler, _) = InitialAssembler::start(first).unwrap();
        let answers: Vec<ClientHello> = rest
            .iter()
            .map(|datagram| assembler.push(datagram))
            .collect();
        assert_eq!(answers.last(), Some(&ClientHello::ServerName(HOST.into())));
        let later: Vec<Vec<u8>> = (datagrams.len()..MAX_INITIAL_PACKETS)
            .map(|number| client_initial(&DCID, u8::try_from(number).unwrap(), &[FRAME_PING]))
            .collect();
        assert_eq!(
            assembler.push(&flipped_tag(&later[0])),
            ClientHello::ServerName(HOST.into())
        );
        for datagram in &later {
            assert_eq!(
                assembler.push(datagram),
                ClientHello::ServerName(HOST.into())
            );
        }
        let within_budget = &later[..later.len() - 1];
        assert_eq!(
            assembler.take_datagrams(),
            [&datagrams[..], within_budget].concat()
        );
    }

    #[test_case(false ; "header_first")]
    #[test_case(true ; "header_last")]
    fn refuses_crypto_data_past_the_declared_hello(header_last: bool) {
        let hello = hello(0);
        let mut datagrams = [
            client_initial(&DCID, 0, &crypto_frame(0, &hello[..HELLO_HEADER])),
            client_initial(&DCID, 1, &crypto_frame(hello.len(), &[FRAME_PADDING])),
        ];
        if header_last {
            datagrams.reverse();
        }
        let (mut assembler, answer) = InitialAssembler::start(&datagrams[0]).unwrap();
        assert_eq!(answer, ClientHello::Incomplete);
        assert_eq!(assembler.push(&datagrams[1]), ClientHello::Invalid);
        if !header_last {
            assert!(assembler.crypto.len() <= hello.len());
        }
    }

    #[test]
    fn drops_a_datagram_that_breaks_the_protocol_after_the_answer() {
        let datagrams = initials(Order::Sequential);
        let (first, rest) = datagrams.split_first().unwrap();
        let (mut assembler, _) = InitialAssembler::start(first).unwrap();
        for datagram in rest {
            assembler.push(datagram);
        }
        let past_the_hello = client_initial(
            &DCID,
            u8::try_from(datagrams.len()).unwrap(),
            &crypto_frame(MAX_CLIENT_HELLO, &[FRAME_PADDING]),
        );
        assert_eq!(
            assembler.push(&past_the_hello),
            ClientHello::ServerName(HOST.into())
        );
        assert_eq!(assembler.take_datagrams(), datagrams);
    }

    #[test]
    fn keeps_each_datagram_that_carried_a_new_packet() {
        let datagrams = initials(Order::Duplicated);
        let (first, rest) = datagrams.split_first().unwrap();
        let (mut assembler, _) = InitialAssembler::start(first).unwrap();
        assembler.push(&short_datagram(first));
        assembler.push(&flipped_tag(&rest[1]));
        for datagram in rest {
            assembler.push(datagram);
        }
        let unique: Vec<Vec<u8>> = datagrams.iter().step_by(2).cloned().collect();
        assert_eq!(assembler.take_datagrams(), unique);
    }

    #[test]
    fn refusal_is_sealed_once() {
        let (mut assembler, _) = InitialAssembler::start(&initials(Order::Sequential)[0]).unwrap();
        let refusal = assembler.refusal().unwrap().to_vec();
        assert!(refusal.len() <= MAX_REFUSAL);
        assert_eq!(assembler.refusal().unwrap(), refusal);
    }

    #[test]
    fn version_negotiation_offers_v1_only_and_only_to_whole_datagrams() {
        assert_eq!(version_negotiation(&initials(Order::Sequential)[0]), None);
        let draft = with_version(DRAFT_29);
        assert_eq!(version_negotiation(&short_datagram(&draft)), None);
        let answer = version_negotiation(&draft).unwrap();
        let expected = [
            &[LONG_HEADER | FIXED_BIT, 0, 0, 0, 0][..],
            &[u8::try_from(SCID.len()).unwrap()],
            &SCID,
            &[u8::try_from(DCID.len()).unwrap()],
            &DCID,
            &QUIC_V1.to_be_bytes(),
        ]
        .concat();
        assert_eq!(answer, expected);
        assert_eq!(version_negotiation(&answer), None);
    }

    fn short_header(first: u8, size: usize) -> Vec<u8> {
        let mut packet = [&[first][..], &ROUTED_CID].concat();
        packet.resize(size, FRAME_PADDING);
        packet
    }

    fn long_packet(first: u8, version: u32, dcid: &[u8], size: usize) -> Vec<u8> {
        let mut packet = [
            &[first][..],
            &version.to_be_bytes(),
            &[u8::try_from(dcid.len()).unwrap()],
            dcid,
            &[u8::try_from(SCID.len()).unwrap()],
            &SCID,
        ]
        .concat();
        packet.resize(size, FRAME_PADDING);
        packet
    }

    #[test_case(Vec::new(), Classified::Drop ; "empty")]
    #[test_case(short_header(FIXED_BIT, MIN_SHORT_PACKET), Classified::Short(Route(ROUTE)) ; "short_header")]
    #[test_case(short_header(0, MIN_SHORT_PACKET), Classified::Short(Route(ROUTE)) ; "short_header_with_greased_fixed_bit")]
    #[test_case(short_header(FIXED_BIT, MIN_SHORT_PACKET - 1), Classified::Drop ; "short_header_without_room_for_a_sample")]
    #[test_case(short_header(FIXED_BIT, MAX_CLIENT_PACKET), Classified::Short(Route(ROUTE)) ; "largest_short_header")]
    #[test_case(short_header(FIXED_BIT, MAX_CLIENT_PACKET + 1), Classified::Drop ; "oversized_short_header")]
    #[test_case(long_packet(V1_HANDSHAKE_FIRST, QUIC_V1, &ROUTED_CID, MIN_SHORT_PACKET), Classified::Handshake(Route(ROUTE)) ; "handshake_to_issued_cid")]
    #[test_case(long_packet(V1_HANDSHAKE_FIRST, QUIC_V1, &ROUTED_CID, MAX_CLIENT_PACKET), Classified::Handshake(Route(ROUTE)) ; "largest_handshake")]
    #[test_case(long_packet(V1_HANDSHAKE_FIRST, QUIC_V1, &ROUTED_CID, MAX_CLIENT_PACKET + 1), Classified::Drop ; "oversized_handshake")]
    #[test_case(long_packet(LONG_ZERO_RTT, QUIC_V1, &ROUTED_CID, MIN_CLIENT_DATAGRAM), Classified::Handshake(Route(ROUTE)) ; "zero_rtt_to_issued_cid")]
    #[test_case(long_packet(V1_HANDSHAKE_FIRST, QUIC_V1, &DCID, MIN_CLIENT_DATAGRAM), Classified::Drop ; "handshake_to_client_cid")]
    #[test_case(long_packet(LONG_INITIAL, QUIC_V1, &DCID, MIN_CLIENT_DATAGRAM), Classified::Initial { dcid: &DCID, scid: &SCID, routed: None } ; "first_initial")]
    #[test_case(long_packet(LONG_INITIAL, QUIC_V1, &DCID, MAX_CLIENT_PACKET), Classified::Initial { dcid: &DCID, scid: &SCID, routed: None } ; "largest_initial")]
    #[test_case(long_packet(LONG_INITIAL, QUIC_V1, &DCID, MIN_CLIENT_DATAGRAM - 1), Classified::Drop ; "undersized_initial")]
    #[test_case(long_packet(LONG_INITIAL, QUIC_V1, &DCID, MAX_CLIENT_PACKET + 1), Classified::Drop ; "oversized_initial")]
    #[test_case(long_packet(LONG_INITIAL, QUIC_V1, &DCID[..7], MIN_CLIENT_DATAGRAM), Classified::Drop ; "initial_with_short_dcid")]
    #[test_case(long_packet(LONG_INITIAL, QUIC_V1, &ROUTED_CID, MIN_CLIENT_DATAGRAM), Classified::Initial { dcid: &ROUTED_CID, scid: &SCID, routed: Some(Route(ROUTE)) } ; "initial_to_a_routed_cid")]
    #[test_case(long_packet(LONG_RETRY, QUIC_V1, &ROUTED_CID, MIN_CLIENT_DATAGRAM), Classified::Drop ; "retry_from_a_client")]
    #[test_case(long_packet(LONG_INITIAL, DRAFT_29, &DCID, MIN_CLIENT_DATAGRAM), Classified::VersionNegotiate ; "other_version")]
    #[test_case(long_packet(LONG_INITIAL, DRAFT_29, &DCID, MIN_CLIENT_DATAGRAM - 1), Classified::Drop ; "other_version_too_small")]
    #[test_case(long_packet(LONG_INITIAL, 0, &DCID, MIN_CLIENT_DATAGRAM), Classified::Drop ; "version_negotiation")]
    fn classifies_datagrams(datagram: Vec<u8>, classified: Classified<'static>) {
        assert_eq!(classify(&datagram), classified);
    }

    #[test]
    fn route_serializes_as_base64url() {
        let route = Route(ROUTE);
        let json = serde_json::to_string(&route).unwrap();
        assert_eq!(json, format!("\"{ROUTE_TEXT}\""));
        assert_eq!(serde_json::from_str::<Route>(&json).unwrap(), route);
        assert!(serde_json::from_str::<Route>("\"not a route\"").is_err());
        assert!(serde_json::from_str::<Route>("\"fn5-fn5-fn5-\"").is_err());
    }

    #[test]
    fn routed_generators_issue_distinct_routed_ids() {
        let mut generator = RoutedCidGenerator::new(Route(ROUTE)).unwrap();
        let mut clone = generator.clone();
        let mut issued: Vec<_> = (0..GENERATED_CIDS)
            .flat_map(|_| [generator.generate_cid(), clone.generate_cid()])
            .collect();
        assert!(issued.iter().all(|cid| generator.validate(cid).is_ok()));
        issued.sort();
        issued.dedup();
        assert_eq!(issued.len(), 2 * GENERATED_CIDS);
    }

    fn rfc_client_payload() -> Vec<u8> {
        let mut payload = hex(RFC_CLIENT_CRYPTO);
        payload.resize(RFC_CLIENT_PAYLOAD, FRAME_PADDING);
        payload
    }

    #[test]
    fn rfc_9001_client_initial_seals_and_yields_its_server_name() {
        let dcid = hex(RFC_DCID);
        let keys = initial_keys(&dcid, Side::Client).unwrap();
        let packet = hex(RFC_CLIENT_PACKET);
        let sealed = seal_initial(
            &keys.local,
            &dcid,
            &[],
            RFC_CLIENT_PN,
            RFC_CLIENT_PN_LENGTH,
            &rfc_client_payload(),
        )
        .unwrap();
        assert_eq!(sealed, packet);
        let (_, answer) = InitialAssembler::start(&packet).unwrap();
        assert_eq!(answer, ClientHello::ServerName(RFC_HOST.into()));
    }

    #[test]
    fn rfc_9001_server_initial_keys_seal_and_open() {
        let dcid = hex(RFC_DCID);
        let payload = hex(RFC_SERVER_PAYLOAD);
        let mut packet = hex(RFC_SERVER_PACKET);
        let server = initial_keys(&dcid, Side::Server).unwrap();
        let sealed = seal_initial(
            &server.local,
            &[],
            &hex(RFC_SERVER_SCID),
            RFC_SERVER_PN,
            RFC_SERVER_PN_LENGTH,
            &payload,
        )
        .unwrap();
        assert_eq!(sealed, packet);
        let client = initial_keys(&dcid, Side::Client).unwrap();
        let pn_offset = long_header(&packet).unwrap().length() + 1 + 2;
        let (_, number, plain) = open_packet(&client.remote, &mut packet, pn_offset, 0).unwrap();
        assert_eq!((number, plain), (RFC_SERVER_PN, &payload[..]));
    }

    #[test_case(0xa82f_30eb, 0x9b32, 2, 0xa82f_9b32 ; "rfc_9000_example")]
    #[test_case(0, 0, 1, 0 ; "first")]
    #[test_case(0, 0xff, 1, 0xff ; "above_the_window_at_zero")]
    #[test_case(0x12c, 0x2b, 1, 0x12b ; "just_behind")]
    #[test_case(0x1fe, 0x01, 1, 0x201 ; "wraps_forward")]
    #[test_case(0x200, 0xff, 1, 0x1ff ; "wraps_back")]
    #[test_case(0x1_0000_0000, 0xffff_ffff, 4, 0xffff_ffff ; "wraps_back_four_bytes")]
    #[test_case((1 << 62) - 1, 0, 1, (1 << 62) - 0x100 ; "never_past_the_largest")]
    fn reconstructs_packet_numbers(expected: u64, truncated: u64, pn_length: usize, number: u64) {
        assert_eq!(decode_packet_number(expected, truncated, pn_length), number);
    }

    struct QuinnClient {
        socket: UdpSocket,
        _endpoint: Endpoint,
        connecting: JoinHandle<Result<Connection, ConnectionError>>,
    }

    /// A quinn client dialling a bare UDP socket that plays the relay.
    async fn quinn_client(version: u32, alpns: u8) -> QuinnClient {
        let socket = UdpSocket::bind(loopback()).await.unwrap();
        let endpoint = Endpoint::client(loopback()).unwrap();
        let mut config = ClientConfig::new(Arc::new(
            QuicClientConfig::try_from(client_tls(crypto_provider(), alpns)).unwrap(),
        ));
        config.version(version);
        let connecting = endpoint
            .connect_with(config, socket.local_addr().unwrap(), HOST)
            .unwrap();
        QuinnClient {
            socket,
            _endpoint: endpoint,
            connecting: tokio::spawn(connecting),
        }
    }

    async fn receive(socket: &UdpSocket) -> (Vec<u8>, SocketAddr) {
        let mut datagram = vec![0; MAX_UDP];
        let (length, from) = socket.recv_from(&mut datagram).await.unwrap();
        datagram.truncate(length);
        (datagram, from)
    }

    /// Reads a quinn client's Initials until its hello is whole: the assembler, the answer,
    /// the client's address, the datagrams read, and the smallest of them.
    async fn assemble_from(
        socket: &UdpSocket,
    ) -> (InitialAssembler, ClientHello, SocketAddr, usize, usize) {
        let (first, from) = receive(socket).await;
        let (mut assembler, mut answer) = InitialAssembler::start(&first).unwrap();
        let mut datagrams = 1;
        let mut smallest = first.len();
        while answer == ClientHello::Incomplete {
            let (datagram, _) = receive(socket).await;
            answer = assembler.push(&datagram);
            datagrams += 1;
            smallest = smallest.min(datagram.len());
        }
        (assembler, answer, from, datagrams, smallest)
    }

    #[test_case(0 ; "post_quantum_hello_alone")]
    #[test_case(LARGE_HELLO_ALPNS ; "with_long_protocol_names")]
    #[tokio::test]
    async fn reads_the_server_name_from_quinn_initials(alpns: u8) {
        let client = quinn_client(QUIC_V1, alpns).await;
        let (_, answer, _, datagrams, _) = within(assemble_from(&client.socket)).await;
        assert_eq!(answer, ClientHello::ServerName(HOST.into()));
        assert!(datagrams > 1);
    }

    #[tokio::test]
    async fn refusal_fails_a_quinn_client_with_access_denied() {
        let client = quinn_client(QUIC_V1, LARGE_HELLO_ALPNS).await;
        let (mut assembler, _, from, _, smallest) = within(assemble_from(&client.socket)).await;
        let refusal = assembler.refusal().unwrap();
        assert!(refusal.len() < smallest);
        client.socket.send_to(refusal, from).await.unwrap();
        match within(client.connecting).await.unwrap() {
            Err(ConnectionError::ConnectionClosed(close)) => {
                assert_eq!(close.error_code, TransportErrorCode::crypto(ACCESS_DENIED));
            }
            other => panic!("expected access_denied, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn version_negotiation_fails_a_quinn_client_with_a_version_mismatch() {
        let client = quinn_client(DRAFT_29, LARGE_HELLO_ALPNS).await;
        let (datagram, from) = within(receive(&client.socket)).await;
        assert_eq!(classify(&datagram), Classified::VersionNegotiate);
        let answer = version_negotiation(&datagram).unwrap();
        client.socket.send_to(&answer, from).await.unwrap();
        assert!(matches!(
            within(client.connecting).await.unwrap(),
            Err(ConnectionError::VersionMismatch)
        ));
    }

    /// Forwards datagrams between one client and `server`, reporting each the client sends.
    fn proxy(
        socket: UdpSocket,
        server: SocketAddr,
        seen: mpsc::UnboundedSender<Vec<u8>>,
    ) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut client = None;
            loop {
                let (datagram, from) = receive(&socket).await;
                let to = if from == server {
                    client
                } else {
                    client = Some(from);
                    let _ = seen.send(datagram.clone());
                    Some(server)
                };
                if let Some(to) = to {
                    let _ = socket.send_to(&datagram, to).await;
                }
            }
        })
    }

    #[tokio::test]
    async fn every_connection_id_a_routed_endpoint_issues_carries_its_route() {
        let certified = rcgen::generate_simple_self_signed(vec![HOST.into()]).unwrap();
        let certificate = CertificateDer::from(certified.cert);
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certified.signing_key.serialize_der(),
        ));
        let tls = rustls::ServerConfig::builder_with_provider(crypto_provider())
            .with_protocol_versions(&[&TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate.clone()], key)
            .unwrap();
        let server_config =
            ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls).unwrap()));
        let generator = RoutedCidGenerator::new(Route(ROUTE)).unwrap();
        let mut endpoint_config = EndpointConfig::default();
        endpoint_config.cid_generator(move || Box::new(generator.clone()));
        let server = Endpoint::new(
            endpoint_config,
            Some(server_config),
            StdUdpSocket::bind(loopback()).unwrap(),
            Arc::new(TokioRuntime),
        )
        .unwrap();
        let (seen, mut packets) = mpsc::unbounded_channel();
        let relay = UdpSocket::bind(loopback()).await.unwrap();
        let relay_address = relay.local_addr().unwrap();
        let forwarding = proxy(relay, server.local_addr().unwrap(), seen);

        let mut roots = RootCertStore::empty();
        roots.add(certificate).unwrap();
        let tls = rustls::ClientConfig::builder_with_provider(crypto_provider())
            .with_protocol_versions(&[&TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let client = Endpoint::client(loopback()).unwrap();
        let config = ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls).unwrap()));
        let connecting = client.connect_with(config, relay_address, HOST).unwrap();
        let exchange = async {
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
        };
        assert_eq!(within(exchange).await, ECHO);
        forwarding.abort();

        let mut short_headers = 0;
        while let Ok(packet) = packets.try_recv() {
            match classify(&packet) {
                Classified::Initial { routed: None, .. } => {}
                Classified::Initial {
                    routed: Some(route),
                    ..
                }
                | Classified::Handshake(route)
                | Classified::Short(route) => {
                    assert_eq!(route, Route(ROUTE));
                    short_headers += usize::from(packet[0] & LONG_HEADER == 0);
                }
                other => panic!("unexpected client packet {other:?}"),
            }
        }
        assert!(short_headers > 0);
    }
}
