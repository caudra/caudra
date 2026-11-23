//! The HTTP/3 pieces Caudra's server and its clients share: QUIC streams
//! whose frames are checked before h3 reads them, request streams that
//! finish only once acknowledged, the transport of a connection to a
//! connect host, and the client side of a WebSocket over HTTP/3 (RFC 9220).

mod acked;
mod client;
mod frames;
#[cfg(debug_assertions)]
pub mod nat;
mod punch;

use std::time::Duration;

use quinn::{IdleTimeout, MtuDiscoveryConfig, TransportConfig, VarInt};

pub use self::client::{
    ANSWER_WITHIN, ATTEMPT_STAGGER, CLOSE_WITHIN, Carried, GATHER_WITHIN, Gathered,
    MAX_FIELD_SECTION, OpenError, Opened, Refusal, SOCKET_BUFFER, Sent, Session, Unanswered,
    WEBSOCKET_VERSION, client_endpoint, client_socket, connect, gather, open_websocket,
    punch_endpoint, websocket_opening,
};
pub use self::frames::{Bounded, BoundedConnection};
pub use self::punch::{
    Families, MAX_PUNCH_GATHER, PUNCH_EVERY, PUNCH_GATHER_HEADER, PUNCH_KEY_LEN, PUNCH_LEN,
    PUNCH_WITHIN, PunchKey, PunchRefusal, PunchRole, PunchRound, PunchSocket, Puncher, punch,
    punch_key, punching_endpoint,
};

/// The ALPN protocol of HTTP/3.
pub const H3_ALPN: &[u8] = b"h3";
/// H3_NO_ERROR, which closes a connection that wound down (RFC 9114 section 8.1).
pub const H3_NO_ERROR: VarInt = VarInt::from_u32(0x100);
/// How long a connection to a connect host lasts without a packet: what
/// the relay keeps a QUIC flow for, and no longer.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// The largest UDP payload a connection to a connect host sends: what a
/// relay carries in one datagram of a device's tunnel.
pub const LARGEST_PACKET: u16 = 1350;
/// The streams a peer opens one way: its control stream, the two QPACK
/// streams, and room for streams it sends to be ignored, such as the
/// WebTransport ones a server drops.
const PEER_UNI_STREAMS: u32 = 8;
/// The packets a connection starts with: the smallest UDP payload QUIC
/// allows a path (RFC 9000 section 14), which path MTU discovery grows up
/// to [`LARGEST_PACKET`].
const INITIAL_MTU: u16 = 1200;
/// What a peer may send ahead of what was read, on one stream and on the
/// whole connection, and what is sent ahead of what the peer acknowledged,
/// as the tunnel's HTTP/2 connections allow.
const STREAM_WINDOW: u32 = 1024 * 1024;
const CONNECTION_WINDOW: u32 = 1024 * 1024;
const SEND_WINDOW: u64 = 1024 * 1024;

/// What both ends of an HTTP/3 connection to a connect host bound alike.
pub fn bounded_transport() -> TransportConfig {
    let mut config = TransportConfig::default();
    let mut discovery = MtuDiscoveryConfig::default();
    discovery.upper_bound(LARGEST_PACKET);
    config
        .max_concurrent_uni_streams(VarInt::from_u32(PEER_UNI_STREAMS))
        .stream_receive_window(VarInt::from_u32(STREAM_WINDOW))
        .receive_window(VarInt::from_u32(CONNECTION_WINDOW))
        .send_window(SEND_WINDOW)
        .max_idle_timeout(IdleTimeout::try_from(IDLE_TIMEOUT).ok())
        .initial_mtu(INITIAL_MTU)
        .mtu_discovery_config(Some(discovery));
    config
}

/// The transport of a client's HTTP/3 connection to a connect host,
/// bounded as the server's are. The server may open no bidirectional
/// stream (RFC 9114 section 6.1), and the client takes no datagrams.
pub fn client_transport() -> TransportConfig {
    let mut config = bounded_transport();
    config
        .max_concurrent_bidi_streams(VarInt::from_u32(0))
        .datagram_receive_buffer_size(None);
    config
}
