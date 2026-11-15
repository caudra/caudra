use std::{net::SocketAddr, time::Duration};

use futures::{SinkExt, StreamExt};
use http::{HeaderMap, header::SEC_WEBSOCKET_PROTOCOL};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, protocol::WebSocketConfig},
};

use crate::{ConnectError, Result};

pub const CONNECT_WIRE_VERSION: u16 = 1;
pub const SUBPROTOCOL: &str = "caudra-connect.v1";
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

/// One tunnel handshake message, sent as JSON in a single binary WebSocket message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Handshake {
    Challenge(Challenge),
    Auth(Auth),
    Ready(Ready),
    Refused(Refused),
}

impl Handshake {
    fn version(&self) -> u16 {
        match self {
            Self::Challenge(Challenge { v, .. })
            | Self::Auth(Auth { v, .. })
            | Self::Ready(Ready { v, .. })
            | Self::Refused(Refused { v, .. }) => *v,
        }
    }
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
}

impl Ready {
    pub fn new(name: String, host: String) -> Self {
        Self {
            v: CONNECT_WIRE_VERSION,
            name,
            host,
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
        let open: Self = serde_json::from_slice(&json)?;
        if open.v != CONNECT_WIRE_VERSION {
            return Err(ConnectError::Version(open.v));
        }
        Ok(open)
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

pub(crate) async fn send<S>(socket: &mut WebSocketStream<S>, message: &Handshake) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let json = serde_json::to_vec(message)?;
    if json.len() > MAX_HANDSHAKE_MESSAGE {
        return Err(ConnectError::Oversized {
            limit: MAX_HANDSHAKE_MESSAGE,
        });
    }
    socket.send(Message::Binary(json.into())).await?;
    Ok(())
}

pub(crate) async fn receive<S>(socket: &mut WebSocketStream<S>) -> Result<Handshake>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        match socket.next().await.ok_or(ConnectError::Closed)?? {
            Message::Binary(json) if json.len() > MAX_HANDSHAKE_MESSAGE => {
                return Err(ConnectError::Oversized {
                    limit: MAX_HANDSHAKE_MESSAGE,
                });
            }
            Message::Binary(json) => {
                let message: Handshake = serde_json::from_slice(&json)?;
                if message.version() != CONNECT_WIRE_VERSION {
                    return Err(ConnectError::Version(message.version()));
                }
                return Ok(message);
            }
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

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

    use futures::SinkExt;
    use http::{HeaderMap, header::SEC_WEBSOCKET_PROTOCOL};
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_tungstenite::tungstenite::Message;

    use super::{
        Auth, Challenge, Handshake, MAX_HANDSHAKE_MESSAGE, MAX_MESSAGE, MAX_STREAM_OPEN, Ready,
        RefuseCode, Refused, StreamOpen, offers_subprotocol, receive, tunnel_message,
    };
    use crate::{ConnectError, key::tests::golden_key, testing::memory_sockets};

    const GOLDEN_NONCE: &str = "IiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiI";
    const GOLDEN_RELAY: &str = "relay.caudra.net";
    const GOLDEN_TUNNEL_SIGNATURE: &str =
        "JncbMq38gS8wtVtZHborFcTSXBwL77Vtxc7SS_9a1jSRBotdL1ivICqytiGtrObHtHNTW8tSTqTen9qN1HWsCQ";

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
        Handshake::Challenge(Challenge { v: 1, nonce: GOLDEN_NONCE.into(), relay: GOLDEN_RELAY.into() }),
        r#"{"type":"challenge","v":1,"nonce":"IiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiI","relay":"relay.caudra.net"}"#
        ; "challenge"
    )]
    #[test_case(
        Handshake::Auth(Auth { v: 1, device: "Vkdap1RjR0wChd9dvyvKtz".into(), signature: GOLDEN_TUNNEL_SIGNATURE.into() }),
        r#"{"type":"auth","v":1,"device":"Vkdap1RjR0wChd9dvyvKtz","signature":"JncbMq38gS8wtVtZHborFcTSXBwL77Vtxc7SS_9a1jSRBotdL1ivICqytiGtrObHtHNTW8tSTqTen9qN1HWsCQ"}"#
        ; "auth"
    )]
    #[test_case(
        Handshake::Ready(Ready::new("quiet-otter-7f3k".into(), "quiet-otter-7f3k.d.caudra.net".into())),
        r#"{"type":"ready","v":1,"name":"quiet-otter-7f3k","host":"quiet-otter-7f3k.d.caudra.net"}"#
        ; "ready"
    )]
    #[test_case(
        Handshake::Refused(Refused::new(RefuseCode::UnknownDevice, "no such device")),
        r#"{"type":"refused","v":1,"code":"unknown_device","reason":"no such device"}"#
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
        b"\x00\x4f{\"v\":1,\"client_addr\":\"203.0.113.7:51234\",\"sni\":\"quiet-otter-7f3k.d.caudra.net\"}"
        ; "ipv4"
    )]
    #[test_case(
        StreamOpen::new(SocketAddr::from((Ipv6Addr::LOCALHOST, 443)), "a.d.caudra.net".into()),
        b"\x00\x38{\"v\":1,\"client_addr\":\"[::1]:443\",\"sni\":\"a.d.caudra.net\"}"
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
        let json = br#"{"v":2,"client_addr":"127.0.0.1:9","sni":"a"}"#;
        let bytes = [&u16::try_from(json.len()).unwrap().to_be_bytes()[..], json].concat();
        assert!(matches!(
            StreamOpen::read_from(&mut &bytes[..]).await,
            Err(ConnectError::Version(2))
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

    #[test_case("caudra-connect.v1", true ; "exact")]
    #[test_case("other, caudra-connect.v1", true ; "listed")]
    #[test_case("caudra-connect.v2", false ; "other_version")]
    fn offers_subprotocol_reads_the_header_list(value: &str, offered: bool) {
        let mut headers = HeaderMap::new();
        headers.insert(SEC_WEBSOCKET_PROTOCOL, value.parse().unwrap());
        assert_eq!(offers_subprotocol(&headers), offered);
    }
}
