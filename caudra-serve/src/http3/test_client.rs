//! HTTP/3 clients for tests that open sockets: over RFC 9220, and over
//! WebTransport, whose settings h3's own client cannot announce.

use std::task::{Context, Poll};

use h3::client::{Connection as ClientConnection, RequestStream, SendRequest};
use h3::error::Code;
use h3::ext::Protocol;
use h3::proto::frame::{SettingId, Settings};
use h3::quic::{self, ConnectionErrorIncoming, StreamErrorIncoming, StreamId, WriteBuf};
use h3::stream::UniStreamHeader;
use http::header::{ORIGIN, SEC_WEBSOCKET_PROTOCOL, SEC_WEBSOCKET_VERSION};
use http::{Method, Request, Response};
use hyper::body::{Buf, Bytes};
use quinn::{Connection, RecvStream, SendStream};
use tokio::io::{self, AsyncReadExt, AsyncWriteExt, DuplexStream, Join};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::Role;
use url::form_urlencoded;

use super::sockets::PROTOCOLS_PARAMETER;
use crate::websocket::WEBSOCKET_VERSION;

const ENABLED: u64 = 1;
/// What a WebTransport stream starts with: its type, 0x41, as a two-byte
/// varint, before the session's id.
const WEBTRANSPORT_STREAM: [u8; 2] = [0x40, 0x41];
const SOCKET_BUFFER: usize = 64 * 1024;
const QUERY: char = '?';
const QUERY_SEPARATOR: char = '&';

pub(crate) type Requests = SendRequest<Opener, Bytes>;
pub(crate) type Opened = RequestStream<h3_quinn::BidiStream<Bytes>, Bytes>;
pub(crate) type Driver = ClientConnection<Announcing, Bytes>;

/// Whether a client sends its SETTINGS as h3 opens its control stream, or
/// withholds them for the test to send later with [`send_settings`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClientSettings {
    Sent,
    Withheld,
}

/// A client's QUIC connection that announces WebTransport and extended
/// `CONNECT` in its settings, as a browser does.
pub(crate) struct Announcing {
    inner: h3_quinn::Connection,
    control: bool,
    settings: ClientSettings,
}

#[derive(Clone)]
pub(crate) struct Opener(h3_quinn::OpenStreams);

/// A stream the client sends on, which on the control stream replaces the
/// settings h3 wrote with the ones a browser sends.
pub(crate) struct Announced {
    inner: h3_quinn::SendStream<Bytes>,
    control: bool,
    settings: ClientSettings,
}

fn settings() -> Settings {
    let mut settings = Settings::default();
    for id in [
        SettingId::ENABLE_CONNECT_PROTOCOL,
        SettingId::H3_DATAGRAM,
        SettingId::ENABLE_WEBTRANSPORT,
    ] {
        settings.insert(id, ENABLED).unwrap();
    }
    settings
}

impl quic::Connection<Bytes> for Announcing {
    type RecvStream = h3_quinn::RecvStream;
    type OpenStreams = Opener;

    fn poll_accept_recv(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::RecvStream, ConnectionErrorIncoming>> {
        quic::Connection::<Bytes>::poll_accept_recv(&mut self.inner, cx)
    }

    fn poll_accept_bidi(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::BidiStream, ConnectionErrorIncoming>> {
        quic::Connection::<Bytes>::poll_accept_bidi(&mut self.inner, cx)
    }

    fn opener(&self) -> Opener {
        Opener(quic::Connection::<Bytes>::opener(&self.inner))
    }
}

impl quic::OpenStreams<Bytes> for Announcing {
    type BidiStream = h3_quinn::BidiStream<Bytes>;
    type SendStream = Announced;

    fn poll_open_bidi(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::BidiStream, StreamErrorIncoming>> {
        quic::OpenStreams::<Bytes>::poll_open_bidi(&mut self.inner, cx)
    }

    fn poll_open_send(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Announced, StreamErrorIncoming>> {
        let (control, settings) = (self.control, self.settings);
        quic::OpenStreams::<Bytes>::poll_open_send(&mut self.inner, cx).map_ok(|inner| {
            self.control = false;
            Announced {
                inner,
                control,
                settings,
            }
        })
    }

    fn close(&mut self, code: Code, reason: &[u8]) {
        quic::OpenStreams::<Bytes>::close(&mut self.inner, code, reason);
    }
}

impl quic::OpenStreams<Bytes> for Opener {
    type BidiStream = h3_quinn::BidiStream<Bytes>;
    type SendStream = Announced;

    fn poll_open_bidi(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::BidiStream, StreamErrorIncoming>> {
        quic::OpenStreams::<Bytes>::poll_open_bidi(&mut self.0, cx)
    }

    fn poll_open_send(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Announced, StreamErrorIncoming>> {
        quic::OpenStreams::<Bytes>::poll_open_send(&mut self.0, cx).map_ok(|inner| Announced {
            inner,
            control: false,
            settings: ClientSettings::Sent,
        })
    }

    fn close(&mut self, code: Code, reason: &[u8]) {
        quic::OpenStreams::<Bytes>::close(&mut self.0, code, reason);
    }
}

impl quic::SendStream<Bytes> for Announced {
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        self.inner.poll_ready(cx)
    }

    fn send_data<T: Into<WriteBuf<Bytes>>>(&mut self, data: T) -> Result<(), StreamErrorIncoming> {
        if self.control {
            self.control = false;
            if self.settings == ClientSettings::Withheld {
                return Ok(());
            }
            return self
                .inner
                .send_data(WriteBuf::from(UniStreamHeader::Control(settings())));
        }
        self.inner.send_data(data)
    }

    fn poll_finish(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        self.inner.poll_finish(cx)
    }

    fn reset(&mut self, reset_code: u64) {
        self.inner.reset(reset_code);
    }

    fn send_id(&self) -> StreamId {
        self.inner.send_id()
    }
}

/// Requests on `connection` from a client that speaks WebTransport.
pub(crate) async fn requests(connection: Connection) -> Requests {
    let (mut driver, requests) = connect(connection, ClientSettings::Sent).await;
    tokio::spawn(async move { driver.wait_idle().await });
    requests
}

/// A client that speaks WebTransport on `connection`, whose driver the test
/// polls, which reads what the server says on its control stream.
pub(crate) async fn connect(
    connection: Connection,
    settings: ClientSettings,
) -> (Driver, Requests) {
    h3::client::builder()
        .enable_extended_connect(true)
        .build(Announcing {
            inner: h3_quinn::Connection::new(connection),
            control: true,
            settings,
        })
        .await
        .unwrap()
}

/// Sends the SETTINGS a client withheld, on a control stream of their own,
/// which stays open while the test holds it.
pub(crate) async fn send_settings(connection: &Connection) -> SendStream {
    let mut control = connection.open_uni().await.unwrap();
    let mut header = WriteBuf::<Bytes>::from(UniStreamHeader::Control(settings()));
    control
        .write_all(&header.copy_to_bytes(header.remaining()))
        .await
        .unwrap();
    control
}

/// Opens a socket at `url` for a page at `origin`: over WebTransport with
/// `protocols` in the query, as a browser page does, else over RFC 9220
/// with `protocols` in their field. The answer, and the open stream.
pub(crate) async fn open(
    requests: &mut Requests,
    url: &str,
    origin: &str,
    protocols: &str,
    webtransport: bool,
) -> (Response<()>, Opened) {
    let mut stream = send_opening(requests, url, origin, protocols, webtransport).await;
    let response = stream.recv_response().await.unwrap();
    (response, stream)
}

/// Sends the opening [`open`] sends, without waiting for its answer.
pub(crate) async fn send_opening(
    requests: &mut Requests,
    url: &str,
    origin: &str,
    protocols: &str,
    webtransport: bool,
) -> Opened {
    let request = Request::builder()
        .method(Method::CONNECT)
        .header(ORIGIN, origin);
    let request = if webtransport {
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair(PROTOCOLS_PARAMETER, protocols)
            .finish();
        let separator = if url.contains(QUERY) {
            QUERY_SEPARATOR
        } else {
            QUERY
        };
        request
            .uri(format!("{url}{separator}{query}"))
            .extension(Protocol::WEB_TRANSPORT)
    } else {
        request
            .uri(url)
            .header(SEC_WEBSOCKET_VERSION, WEBSOCKET_VERSION)
            .header(SEC_WEBSOCKET_PROTOCOL, protocols)
            .extension(Protocol::WEBSOCKET)
    };
    requests
        .send_request(request.body(()).unwrap())
        .await
        .unwrap()
}

/// The WebSocket a page speaks over the first stream of the WebTransport
/// session `opened` started on `connection`.
pub(crate) async fn webtransport_socket(
    connection: &Connection,
    opened: &Opened,
) -> WebSocketStream<Join<RecvStream, SendStream>> {
    let (mut send, receive) = connection.open_bi().await.unwrap();
    let mut header = WEBTRANSPORT_STREAM.to_vec();
    header.extend(varint(opened.id().into_inner()));
    send.write_all(&header).await.unwrap();
    WebSocketStream::from_raw_socket(io::join(receive, send), Role::Client, None).await
}

/// The WebSocket a client speaks over the RFC 9220 stream `opened`.
pub(crate) async fn request_socket(opened: Opened) -> WebSocketStream<DuplexStream> {
    let (mut send, mut receive) = opened.split();
    let (socket, carried) = io::duplex(SOCKET_BUFFER);
    let (mut from_socket, mut to_socket) = io::split(carried);
    tokio::spawn(async move {
        while let Ok(Some(mut chunk)) = receive.recv_data().await {
            if to_socket.write_all_buf(&mut chunk).await.is_err() {
                return;
            }
        }
    });
    tokio::spawn(async move {
        let mut buffer = vec![0; SOCKET_BUFFER];
        while let Ok(read @ 1..) = from_socket.read(&mut buffer).await {
            if send
                .send_data(Bytes::copy_from_slice(&buffer[..read]))
                .await
                .is_err()
            {
                return;
            }
        }
        let _ = send.finish().await;
    });
    WebSocketStream::from_raw_socket(socket, Role::Client, None).await
}

/// `value` as a QUIC variable-length integer (RFC 9000 section 16).
pub(crate) fn varint(value: u64) -> Vec<u8> {
    match value {
        0..0x40 => vec![value as u8],
        0x40..0x4000 => (0x4000 | value as u16).to_be_bytes().to_vec(),
        0x4000..0x4000_0000 => (0x8000_0000 | value as u32).to_be_bytes().to_vec(),
        _ => (0xc000_0000_0000_0000 | value).to_be_bytes().to_vec(),
    }
}
