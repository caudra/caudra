use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};

use bytes::{BufMut, Bytes, BytesMut};
use futures::{Sink, SinkExt, Stream, StreamExt};
use http::{HeaderMap, header::SEC_WEBSOCKET_PROTOCOL};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_tungstenite::tungstenite::{Error as WebSocketError, Message, protocol::WebSocketConfig};

use crate::{ConnectError, Result, quic::Route};

pub const CONNECT_WIRE_VERSION: u16 = 2;
/// The WebSocket subprotocol keeps its first name, so a device of another wire version still
/// reaches the handshake and hears [`RefuseCode::Version`].
pub const SUBPROTOCOL: &str = "caudra-connect.v1";
/// The ALPN protocol of a QUIC tunnel between a device and its relay.
pub const QUIC_ALPN: &[u8] = b"caudra-connect/2";
/// The largest UDP payload the device's QUIC endpoint sends, where its path MTU discovery
/// stops. A packet larger than a QUIC tunnel's DATAGRAM frames carry goes by the spill stream.
pub const MAX_INNER_PACKET: usize = 1350;
/// The largest client UDP payload the relay forwards, IPv4 at a 1500-byte MTU, and so the
/// largest [`Packet`] either side sends.
pub const MAX_CLIENT_PACKET: usize = 1472;
/// The largest encoded [`Packet`]: an IPv6 address with its port, then the packet.
pub const MAX_FRAME: usize = ADDRESS_V6_BYTES + MAX_CLIENT_PACKET;
/// The most ClientHello bytes the relay peeks before it routes by SNI.
pub const MAX_CLIENT_HELLO: usize = 16 * 1024;
/// Concurrent streams a device accepts on its tunnel. The relay opens fewer, at most
/// [`crate::relay_side::MAX_RELAY_STREAMS`].
pub const MAX_STREAMS: usize = 256;
pub const MAX_HANDSHAKE_MESSAGE: usize = 4 * 1024;
pub const MAX_STREAM_OPEN: usize = 1024;
/// Largest WebSocket message either side sends or accepts once the tunnel is up.
pub const MAX_MESSAGE: usize = 64 * 1024;
pub const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(10);
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(20);
pub const SILENCE_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_PENDING_WRITE: usize = 4 * MAX_MESSAGE;
const TUNNEL_DOMAIN: &str = "caudra-connect-tunnel-v1";
pub(crate) const CHALLENGE_NONCE_BYTES: usize = 32;
const FAMILY_V4: u8 = 4;
const FAMILY_V6: u8 = 6;
const IPV4_BYTES: usize = 4;
const IPV6_BYTES: usize = 16;
const PORT_BYTES: usize = 2;
const ADDRESS_V6_BYTES: usize = 1 + IPV6_BYTES + PORT_BYTES;
const RECORD_PREFIX: usize = 2;
const MALFORMED_HANDSHAKE: &str = "handshake message is malformed";

/// One tunnel handshake message, sent as JSON in a single binary WebSocket message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Handshake {
    Challenge(Challenge),
    Auth(Auth),
    Ready(Ready),
    Refused(Refused),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Challenge {
    pub v: u16,
    pub nonce: String,
    pub relay: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Auth {
    pub v: u16,
    pub device: String,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ready {
    pub v: u16,
    pub name: String,
    pub host: String,
    /// Present when the relay accepts client QUIC for this device: the route that starts
    /// every connection ID the device's QUIC endpoint issues, so the relay routes the packets
    /// bearing them here.
    pub route: Option<Route>,
    /// The address the relay saw a QUIC tunnel arrive from: the device's own UDP socket as
    /// the internet reaches it. Absent over WebSocket and from relays that predate it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed: Option<SocketAddr>,
}

impl Ready {
    pub fn new(name: String, host: String) -> Self {
        Self {
            v: CONNECT_WIRE_VERSION,
            name,
            host,
            route: None,
            observed: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refused {
    pub v: u16,
    pub code: RefuseCode,
    pub reason: String,
}

impl Refused {
    pub fn new(code: RefuseCode, reason: impl Into<String>) -> Self {
        Self {
            v: CONNECT_WIRE_VERSION,
            code,
            reason: reason.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefuseCode {
    Unauthorized,
    UnknownDevice,
    Revoked,
    Overloaded,
    Version,
    #[serde(other)]
    Other,
}

/// What the device signs to answer a [`Challenge`].
pub fn tunnel_message(relay: &str, nonce: &str) -> String {
    format!("{TUNNEL_DOMAIN}\n{relay}\n{nonce}")
}

/// The header the relay writes at the start of every tunnel stream, before the client bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamOpen {
    pub v: u16,
    pub client_addr: SocketAddr,
    pub sni: String,
}

impl StreamOpen {
    pub fn new(client_addr: SocketAddr, sni: String) -> Self {
        Self {
            v: CONNECT_WIRE_VERSION,
            client_addr,
            sni,
        }
    }

    /// The header as it goes on the wire: a big-endian `u16` length, then the JSON.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let json = serde_json::to_vec(self)?;
        let length = u16::try_from(json.len())
            .ok()
            .filter(|&length| usize::from(length) <= MAX_STREAM_OPEN)
            .ok_or(ConnectError::Oversized {
                limit: MAX_STREAM_OPEN,
            })?;
        Ok([&length.to_be_bytes()[..], &json].concat())
    }

    pub async fn write_to(&self, io: &mut (impl AsyncWrite + Unpin)) -> Result<()> {
        io.write_all(&self.encode()?).await?;
        io.flush().await?;
        Ok(())
    }

    pub async fn read_from(io: &mut (impl AsyncRead + Unpin)) -> Result<Self> {
        let length = usize::from(io.read_u16().await?);
        if length > MAX_STREAM_OPEN {
            return Err(ConnectError::Oversized {
                limit: MAX_STREAM_OPEN,
            });
        }
        let mut json = vec![0; length];
        io.read_exact(&mut json).await?;
        let Versioned { v } = serde_json::from_slice(&json)?;
        if v != CONNECT_WIRE_VERSION {
            return Err(ConnectError::Version(v));
        }
        Ok(serde_json::from_slice(&json)?)
    }
}

/// The WebSocket limits both ends of a tunnel use.
pub fn websocket_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE))
        .write_buffer_size(0)
        .max_write_buffer_size(MAX_PENDING_WRITE)
}

/// Whether an upgrade request offers the tunnel subprotocol, which the relay must echo back.
pub fn offers_subprotocol(headers: &HeaderMap) -> bool {
    headers
        .get_all(SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|protocol| protocol.trim() == SUBPROTOCOL)
}

fn encode_handshake(message: &Handshake) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(message)?;
    if json.len() > MAX_HANDSHAKE_MESSAGE {
        return Err(ConnectError::Oversized {
            limit: MAX_HANDSHAKE_MESSAGE,
        });
    }
    Ok(json)
}

/// Reads a handshake message, checking its version before its other fields, which another
/// version may shape differently.
fn decode_handshake(json: &[u8]) -> Result<Handshake> {
    if json.len() > MAX_HANDSHAKE_MESSAGE {
        return Err(ConnectError::Oversized {
            limit: MAX_HANDSHAKE_MESSAGE,
        });
    }
    let Versioned { v } = serde_json::from_slice(json)?;
    if v != CONNECT_WIRE_VERSION {
        return Err(ConnectError::Version(v));
    }
    serde_json::from_slice(json).map_err(|_| ConnectError::Protocol(MALFORMED_HANDSHAKE))
}

#[derive(Deserialize)]
struct Versioned {
    v: u16,
}

pub(crate) async fn send<S>(socket: &mut S, message: &Handshake) -> Result<()>
where
    S: Sink<Message, Error = WebSocketError> + Unpin,
{
    socket
        .send(Message::Binary(encode_handshake(message)?.into()))
        .await?;
    Ok(())
}

pub(crate) async fn receive<S>(socket: &mut S) -> Result<Handshake>
where
    S: Stream<Item = Result<Message, WebSocketError>> + Unpin,
{
    loop {
        match socket.next().await.ok_or(ConnectError::Closed)?? {
            Message::Binary(json) => return decode_handshake(&json),
            Message::Ping(_) | Message::Pong(_) => {}
            Message::Close(_) => return Err(ConnectError::Closed),
            Message::Text(_) | Message::Frame(_) => {
                return Err(ConnectError::Protocol(
                    "tunnel handshake requires binary messages",
                ));
            }
        }
    }
}

/// Sends a handshake message on a QUIC tunnel's control stream: a big-endian `u16` length,
/// then the JSON.
pub(crate) async fn send_framed(
    io: &mut (impl AsyncWrite + Unpin),
    message: &Handshake,
) -> Result<()> {
    let json = encode_handshake(message)?;
    let length = u16::try_from(json.len()).map_err(|_| ConnectError::Oversized {
        limit: MAX_HANDSHAKE_MESSAGE,
    })?;
    io.write_all(&[&length.to_be_bytes()[..], &json].concat())
        .await?;
    io.flush().await?;
    Ok(())
}

pub(crate) async fn receive_framed(io: &mut (impl AsyncRead + Unpin)) -> Result<Handshake> {
    let length = usize::from(io.read_u16().await?);
    if length > MAX_HANDSHAKE_MESSAGE {
        return Err(ConnectError::Oversized {
            limit: MAX_HANDSHAKE_MESSAGE,
        });
    }
    let mut json = vec![0; length];
    io.read_exact(&mut json).await?;
    decode_handshake(&json)
}

/// One client QUIC packet, the only thing a tunnel carries beside its streams: from the client
/// when the relay sends it, to the client when the device does. It travels as one QUIC
/// DATAGRAM, or as one record of a frame stream, big-endian: a family byte (4 or 6), the 4 or
/// 16 IP bytes, a `u16` port, then the packet to the end, 1 to [`MAX_CLIENT_PACKET`] bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub client: SocketAddr,
    pub payload: Bytes,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FrameError {
    #[error("tunnel packet frame ends early")]
    Truncated,
    #[error("tunnel packet frame has unknown address family {0}")]
    UnknownFamily(u8),
    #[error("tunnel packet is empty")]
    EmptyPacket,
    #[error("tunnel packet of {0} bytes exceeds {MAX_CLIENT_PACKET}")]
    PacketTooLarge(usize),
    #[error("tunnel frame record of {0} bytes is empty or exceeds {MAX_FRAME}")]
    RecordLength(usize),
}

impl Packet {
    pub fn encode(&self) -> Result<Bytes, FrameError> {
        if self.payload.is_empty() {
            return Err(FrameError::EmptyPacket);
        }
        if self.payload.len() > MAX_CLIENT_PACKET {
            return Err(FrameError::PacketTooLarge(self.payload.len()));
        }
        let mut bytes = BytesMut::with_capacity(ADDRESS_V6_BYTES + self.payload.len());
        put_address(&mut bytes, self.client);
        bytes.put_slice(&self.payload);
        Ok(bytes.freeze())
    }

    /// Decodes one whole frame. The payload shares `bytes`.
    pub fn decode(mut bytes: Bytes) -> Result<Self, FrameError> {
        let (client, address_length) = read_address(&bytes)?;
        let payload = bytes.split_off(address_length);
        if payload.is_empty() {
            return Err(FrameError::EmptyPacket);
        }
        if payload.len() > MAX_CLIENT_PACKET {
            return Err(FrameError::PacketTooLarge(payload.len()));
        }
        Ok(Self { client, payload })
    }
}

fn put_address(bytes: &mut BytesMut, address: SocketAddr) {
    match address.ip() {
        IpAddr::V4(ip) => {
            bytes.put_u8(FAMILY_V4);
            bytes.put_slice(&ip.octets());
        }
        IpAddr::V6(ip) => {
            bytes.put_u8(FAMILY_V6);
            bytes.put_slice(&ip.octets());
        }
    }
    bytes.put_u16(address.port());
}

/// The address at the start of `bytes`, and how many bytes it took.
fn read_address(bytes: &[u8]) -> Result<(SocketAddr, usize), FrameError> {
    let (&family, rest) = bytes.split_first().ok_or(FrameError::Truncated)?;
    let (ip, ip_length) = match family {
        FAMILY_V4 => {
            let octets = rest
                .first_chunk::<IPV4_BYTES>()
                .ok_or(FrameError::Truncated)?;
            (IpAddr::from(Ipv4Addr::from(*octets)), IPV4_BYTES)
        }
        FAMILY_V6 => {
            let octets = rest
                .first_chunk::<IPV6_BYTES>()
                .ok_or(FrameError::Truncated)?;
            (IpAddr::from(Ipv6Addr::from(*octets)), IPV6_BYTES)
        }
        other => return Err(FrameError::UnknownFamily(other)),
    };
    let port = rest[ip_length..]
        .first_chunk::<PORT_BYTES>()
        .ok_or(FrameError::Truncated)?;
    Ok((
        SocketAddr::new(ip, u16::from_be_bytes(*port)),
        1 + ip_length + PORT_BYTES,
    ))
}

/// Writes an encoded frame as a frame stream record: a big-endian `u16` length, then the
/// frame.
pub(crate) async fn write_record(io: &mut (impl AsyncWrite + Unpin), encoded: &[u8]) -> Result<()> {
    let length = u16::try_from(encoded.len())
        .ok()
        .filter(|&length| length > 0 && usize::from(length) <= MAX_FRAME)
        .ok_or(FrameError::RecordLength(encoded.len()))?;
    io.write_all(&length.to_be_bytes()).await?;
    io.write_all(encoded).await?;
    Ok(())
}

/// What a device writes first on a stream it opens for frames, before its peer sees the
/// stream: the wire version.
pub(crate) async fn write_preamble(io: &mut (impl AsyncWrite + Unpin)) -> Result<()> {
    io.write_u16(CONNECT_WIRE_VERSION).await?;
    io.flush().await?;
    Ok(())
}

pub(crate) async fn read_preamble(io: &mut (impl AsyncRead + Unpin)) -> Result<()> {
    match io.read_u16().await? {
        CONNECT_WIRE_VERSION => Ok(()),
        version => Err(ConnectError::Version(version)),
    }
}

/// Reads the next frame stream record, or `None` once the stream ends cleanly between
/// records. A stream that ends inside a record fails.
pub(crate) async fn read_record(io: &mut (impl AsyncRead + Unpin)) -> Result<Option<Packet>> {
    let mut prefix = [0; RECORD_PREFIX];
    if io.read(&mut prefix[..1]).await? == 0 {
        return Ok(None);
    }
    io.read_exact(&mut prefix[1..]).await?;
    let length = usize::from(u16::from_be_bytes(prefix));
    if length == 0 || length > MAX_FRAME {
        return Err(FrameError::RecordLength(length).into());
    }
    let mut frame = BytesMut::zeroed(length);
    io.read_exact(&mut frame).await?;
    Ok(Some(Packet::decode(frame.freeze())?))
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

    use bytes::Bytes;
    use futures::SinkExt;
    use http::{HeaderMap, header::SEC_WEBSOCKET_PROTOCOL};
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_tungstenite::tungstenite::Message;

    use super::{
        Auth, Challenge, FrameError, Handshake, MALFORMED_HANDSHAKE, MAX_CLIENT_PACKET, MAX_FRAME,
        MAX_HANDSHAKE_MESSAGE, MAX_MESSAGE, MAX_STREAM_OPEN, Packet, Ready, RefuseCode, Refused,
        StreamOpen, offers_subprotocol, read_record, receive, tunnel_message, write_record,
    };
    use crate::{ConnectError, key::tests::golden_key, testing::memory_sockets};

    const GOLDEN_NONCE: &str = "IiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiI";
    const GOLDEN_RELAY: &str = "relay.caudra.net";
    const GOLDEN_TUNNEL_SIGNATURE: &str =
        "JncbMq38gS8wtVtZHborFcTSXBwL77Vtxc7SS_9a1jSRBotdL1ivICqytiGtrObHtHNTW8tSTqTen9qN1HWsCQ";
    const CLIENT_PORT: u16 = 51234;
    const PAYLOAD_BYTE: u8 = 0xab;

    fn client_v4() -> SocketAddr {
        SocketAddr::from((Ipv4Addr::new(203, 0, 113, 7), CLIENT_PORT))
    }

    fn client_v6() -> SocketAddr {
        SocketAddr::from((Ipv6Addr::LOCALHOST, CLIENT_PORT))
    }

    fn packet(client: SocketAddr, length: usize) -> Packet {
        Packet {
            client,
            payload: Bytes::from(vec![PAYLOAD_BYTE; length]),
        }
    }

    #[test_case(packet(client_v4(), 2), b"\x04\xcb\x00\x71\x07\xc8\x22\xab\xab" ; "ipv4")]
    #[test_case(
        packet(client_v6(), 1),
        b"\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x01\xc8\x22\xab" ;
        "ipv6"
    )]
    fn packets_match_golden_bytes_and_round_trip(packet: Packet, bytes: &[u8]) {
        let encoded = packet.encode().unwrap();
        assert_eq!(&encoded[..], bytes);
        assert_eq!(Packet::decode(encoded).unwrap(), packet);
    }

    #[test]
    fn largest_packet_fills_the_largest_frame() {
        let packet = packet(client_v6(), MAX_CLIENT_PACKET);
        let encoded = packet.encode().unwrap();
        assert_eq!(encoded.len(), MAX_FRAME);
        assert_eq!(Packet::decode(encoded).unwrap(), packet);
    }

    #[test_case(packet(client_v4(), 0), FrameError::EmptyPacket ; "empty_packet")]
    #[test_case(
        packet(client_v4(), MAX_CLIENT_PACKET + 1),
        FrameError::PacketTooLarge(MAX_CLIENT_PACKET + 1) ;
        "oversized_packet"
    )]
    fn encode_refuses_out_of_bounds_packets(packet: Packet, error: FrameError) {
        assert_eq!(packet.encode(), Err(error));
    }

    #[test_case(b"", FrameError::Truncated ; "empty")]
    #[test_case(b"\x05\x7f\x00\x00\x01\x00\x09\xab", FrameError::UnknownFamily(5) ; "unknown_family")]
    #[test_case(b"\x04\x7f\x00\x00", FrameError::Truncated ; "truncated_ip")]
    #[test_case(b"\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x01\x00", FrameError::Truncated ; "truncated_port")]
    #[test_case(b"\x04\x7f\x00\x00\x01\x00\x09", FrameError::EmptyPacket ; "no_payload")]
    fn decode_rejects_malformed_packets(bytes: &'static [u8], error: FrameError) {
        assert_eq!(Packet::decode(Bytes::from_static(bytes)), Err(error));
    }

    #[test]
    fn decode_rejects_an_oversized_packet() {
        let mut bytes = packet(client_v4(), MAX_CLIENT_PACKET)
            .encode()
            .unwrap()
            .to_vec();
        bytes.push(PAYLOAD_BYTE);
        assert_eq!(
            Packet::decode(Bytes::from(bytes)),
            Err(FrameError::PacketTooLarge(MAX_CLIENT_PACKET + 1))
        );
    }

    async fn records(packets: &[Packet]) -> Vec<u8> {
        let mut stream = Vec::new();
        for packet in packets {
            write_record(&mut stream, &packet.encode().unwrap())
                .await
                .unwrap();
        }
        stream
    }

    #[tokio::test]
    async fn records_round_trip_and_end_cleanly_at_a_boundary() {
        let packets = [
            packet(client_v6(), MAX_CLIENT_PACKET),
            packet(client_v4(), 1),
        ];
        let stream = records(&packets).await;
        let mut reader = &stream[..];
        for packet in packets {
            assert_eq!(read_record(&mut reader).await.unwrap(), Some(packet));
        }
        assert_eq!(read_record(&mut reader).await.unwrap(), None);
    }

    #[test_case(1 ; "inside_the_prefix")]
    #[test_case(2 ; "after_the_prefix")]
    #[test_case(6 ; "inside_the_frame")]
    #[tokio::test]
    async fn a_stream_ending_inside_a_record_is_truncation(kept: usize) {
        let stream = records(&[packet(client_v4(), 2)]).await;
        assert!(matches!(
            read_record(&mut &stream[..kept]).await,
            Err(ConnectError::Io(_))
        ));
    }

    #[test_case(0 ; "empty")]
    #[test_case(MAX_FRAME + 1 ; "oversized")]
    #[tokio::test]
    async fn read_record_rejects_out_of_bounds_records(length: usize) {
        let mut bytes = u16::try_from(length).unwrap().to_be_bytes().to_vec();
        bytes.resize(2 + length, PAYLOAD_BYTE);
        assert!(matches!(
            read_record(&mut &bytes[..]).await,
            Err(ConnectError::Frame(FrameError::RecordLength(read))) if read == length
        ));
    }

    #[test]
    fn tunnel_auth_matches_golden_vector() {
        let message = tunnel_message(GOLDEN_RELAY, GOLDEN_NONCE);
        assert_eq!(
            message,
            "caudra-connect-tunnel-v1\nrelay.caudra.net\nIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiI"
        );
        assert_eq!(
            golden_key().sign(message.as_bytes()),
            GOLDEN_TUNNEL_SIGNATURE
        );
    }

    #[test_case(
        Handshake::Challenge(Challenge { v: 2, nonce: GOLDEN_NONCE.into(), relay: GOLDEN_RELAY.into() }),
        r#"{"type":"challenge","v":2,"nonce":"IiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiI","relay":"relay.caudra.net"}"#
        ; "challenge"
    )]
    #[test_case(
        Handshake::Auth(Auth { v: 2, device: "Vkdap1RjR0wChd9dvyvKtz".into(), signature: GOLDEN_TUNNEL_SIGNATURE.into() }),
        r#"{"type":"auth","v":2,"device":"Vkdap1RjR0wChd9dvyvKtz","signature":"JncbMq38gS8wtVtZHborFcTSXBwL77Vtxc7SS_9a1jSRBotdL1ivICqytiGtrObHtHNTW8tSTqTen9qN1HWsCQ"}"#
        ; "auth"
    )]
    #[test_case(
        Handshake::Ready(Ready::new("quiet-otter-7f3k".into(), "quiet-otter-7f3k.d.caudra.net".into())),
        r#"{"type":"ready","v":2,"name":"quiet-otter-7f3k","host":"quiet-otter-7f3k.d.caudra.net","route":null}"#
        ; "ready"
    )]
    #[test_case(
        Handshake::Ready(Ready {
            observed: Some(SocketAddr::from((Ipv4Addr::new(203, 0, 113, 7), 51234))),
            ..Ready::new("quiet-otter-7f3k".into(), "quiet-otter-7f3k.d.caudra.net".into())
        }),
        r#"{"type":"ready","v":2,"name":"quiet-otter-7f3k","host":"quiet-otter-7f3k.d.caudra.net","route":null,"observed":"203.0.113.7:51234"}"#
        ; "ready_observed"
    )]
    #[test_case(
        Handshake::Refused(Refused::new(RefuseCode::UnknownDevice, "no such device")),
        r#"{"type":"refused","v":2,"code":"unknown_device","reason":"no such device"}"#
        ; "refused"
    )]
    fn handshake_frames_match_golden_json(frame: Handshake, json: &str) {
        assert_eq!(serde_json::to_string(&frame).unwrap(), json);
        assert_eq!(serde_json::from_str::<Handshake>(json).unwrap(), frame);
    }

    #[test]
    fn unknown_refuse_code_decodes_as_other() {
        let refused: Refused =
            serde_json::from_str(r#"{"v":1,"code":"quota_exceeded","reason":"later"}"#).unwrap();
        assert_eq!(refused.code, RefuseCode::Other);
    }

    #[test_case(
        StreamOpen::new(SocketAddr::from((Ipv4Addr::new(203, 0, 113, 7), 51234)), "quiet-otter-7f3k.d.caudra.net".into()),
        b"\x00\x4f{\"v\":2,\"client_addr\":\"203.0.113.7:51234\",\"sni\":\"quiet-otter-7f3k.d.caudra.net\"}"
        ; "ipv4"
    )]
    #[test_case(
        StreamOpen::new(SocketAddr::from((Ipv6Addr::LOCALHOST, 443)), "a.d.caudra.net".into()),
        b"\x00\x38{\"v\":2,\"client_addr\":\"[::1]:443\",\"sni\":\"a.d.caudra.net\"}"
        ; "ipv6"
    )]
    fn stream_open_matches_golden_bytes(open: StreamOpen, bytes: &[u8]) {
        assert_eq!(open.encode().unwrap(), bytes);
    }

    #[tokio::test]
    async fn stream_open_round_trips_and_leaves_client_bytes() {
        let open = StreamOpen::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 9)),
            "a.d.caudra.net".into(),
        );
        let (mut writer, mut reader) = tokio::io::duplex(MAX_MESSAGE);
        open.write_to(&mut writer).await.unwrap();
        writer.write_all(b"client hello").await.unwrap();
        assert_eq!(StreamOpen::read_from(&mut reader).await.unwrap(), open);
        let mut rest = [0; 12];
        reader.read_exact(&mut rest).await.unwrap();
        assert_eq!(&rest, b"client hello");
    }

    #[test]
    fn stream_open_refuses_to_encode_oversized_header() {
        let open = StreamOpen::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 9)),
            "a".repeat(MAX_STREAM_OPEN),
        );
        assert!(matches!(
            open.encode(),
            Err(ConnectError::Oversized {
                limit: MAX_STREAM_OPEN
            })
        ));
    }

    #[tokio::test]
    async fn stream_open_rejects_oversized_length_prefix() {
        let length = u16::try_from(MAX_STREAM_OPEN + 1).unwrap();
        let mut bytes = &length.to_be_bytes()[..];
        assert!(matches!(
            StreamOpen::read_from(&mut bytes).await,
            Err(ConnectError::Oversized {
                limit: MAX_STREAM_OPEN
            })
        ));
    }

    #[tokio::test]
    async fn stream_open_rejects_other_wire_version() {
        let json = br#"{"v":1,"client_addr":"127.0.0.1:9","sni":"a"}"#;
        let bytes = [&u16::try_from(json.len()).unwrap().to_be_bytes()[..], json].concat();
        assert!(matches!(
            StreamOpen::read_from(&mut &bytes[..]).await,
            Err(ConnectError::Version(1))
        ));
    }

    #[tokio::test]
    async fn receive_rejects_oversized_handshake_message() {
        let (mut left, mut right) = memory_sockets().await;
        left.send(Message::Binary(
            vec![b' '; MAX_HANDSHAKE_MESSAGE + 1].into(),
        ))
        .await
        .unwrap();
        assert!(matches!(
            receive(&mut right).await,
            Err(ConnectError::Oversized {
                limit: MAX_HANDSHAKE_MESSAGE
            })
        ));
    }

    #[tokio::test]
    async fn receive_rejects_other_wire_version() {
        let (mut left, mut right) = memory_sockets().await;
        let json = r#"{"type":"ready","v":7,"name":"a","host":"a.d.caudra.net"}"#;
        left.send(Message::Binary(json.as_bytes().to_vec().into()))
            .await
            .unwrap();
        assert!(matches!(
            receive(&mut right).await,
            Err(ConnectError::Version(7))
        ));
    }

    #[test_case(r#""fn5-fn5-fn4""#, None ; "valid")]
    #[test_case(r#""fn5""#, Some(MALFORMED_HANDSHAKE) ; "short")]
    #[test_case("7", Some(MALFORMED_HANDSHAKE) ; "not_a_string")]
    #[tokio::test]
    async fn receive_validates_the_route_in_ready(route: &str, refused: Option<&str>) {
        let (mut left, mut right) = memory_sockets().await;
        let json = format!(
            r#"{{"type":"ready","v":2,"name":"a","host":"a.d.caudra.net","route":{route}}}"#
        );
        left.send(Message::Binary(json.into_bytes().into()))
            .await
            .unwrap();
        match (receive(&mut right).await, refused) {
            (Ok(Handshake::Ready(ready)), None) => assert!(ready.route.is_some()),
            (Err(ConnectError::Protocol(reason)), Some(expected)) => assert_eq!(reason, expected),
            (other, _) => panic!("unexpected answer {other:?}"),
        }
    }

    #[test_case("caudra-connect.v1", true ; "exact")]
    #[test_case("other, caudra-connect.v1", true ; "listed")]
    #[test_case("caudra-connect.v2", false ; "other_version")]
    fn offers_subprotocol_reads_the_header_list(value: &str, offered: bool) {
        let mut headers = HeaderMap::new();
        headers.insert(SEC_WEBSOCKET_PROTOCOL, value.parse().unwrap());
        assert_eq!(offers_subprotocol(&headers), offered);
    }
}
