//! HTTP/3 connections served by the same router as every TCP connection:
//! each request stream becomes a request the router answers, as a client at
//! the address its QUIC handshake came from, with both bodies and their
//! trailers streamed. A connection drains as an HTTP/2 one does, with
//! GOAWAY once its lifetime ends or a stop comes.

mod frames;
#[cfg(test)]
mod serve_tests;
#[cfg(test)]
pub(crate) mod udp_gate;

use std::future::poll_fn;
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use caudra_connect::quic::QUIC_IDLE_TIMEOUT;
use caudra_connect::wire::MAX_INNER_PACKET;
use futures_util::future::{BoxFuture, Fuse, FutureExt};
use h3::error::{Code, StreamError};
use h3::server::{RequestResolver, RequestStream};
use http::header::{CONNECTION, CONTENT_LENGTH, TE, TRANSFER_ENCODING, UPGRADE};
use http::{HeaderMap, HeaderName, Method, Request, Response, StatusCode, Version};
use hyper::body::{Body as HttpBody, Buf, Bytes, Frame, SizeHint};
use hyper::service::Service;
use hyper_util::service::TowerToHyperService;
use quinn::{Connection, IdleTimeout, MtuDiscoveryConfig, TransportConfig, VarInt};
use thiserror::Error;
use tokio::task::JoinSet;
use tokio::time;
use tokio_util::sync::CancellationToken;

use self::frames::{Bounded, BoundedConnection};
use crate::lifetime::Lifetime;
use crate::{
    CONNECT_HEADER_TIMEOUT, DRAIN_BUDGET, Ingress, Local, MAX_H2_HEADER_LIST_BYTES, MAX_H2_STREAMS,
    Peer, Tailnet, WithPeer, ending, wound_down,
};

/// The ALPN protocol of HTTP/3.
pub(crate) const H3_ALPN: &[u8] = b"h3";
/// The streams a client opens one way: its control stream, the two QPACK
/// streams, and room for streams it sends to be ignored.
const PEER_UNI_STREAMS: u32 = 8;
/// H3_NO_ERROR, which closes a connection that wound down (RFC 9114 section 8.1).
const H3_NO_ERROR: VarInt = VarInt::from_u32(0x100);
/// The packets a connection starts with: the smallest UDP payload QUIC
/// allows a path (RFC 9000 section 14), which path MTU discovery grows up
/// to [`MAX_INNER_PACKET`].
const INITIAL_MTU: u16 = 1200;
const _: () = assert!(MAX_INNER_PACKET <= u16::MAX as usize);
const LARGEST_PACKET: u16 = MAX_INNER_PACKET as u16;
/// What a client may send ahead of what the server read, on one request
/// stream and on the whole connection, and what the server sends ahead of
/// what the client acknowledged, as the tunnel's HTTP/2 connections allow.
const STREAM_WINDOW: u32 = 1024 * 1024;
const CONNECTION_WINDOW: u32 = 1024 * 1024;
const SEND_WINDOW: u64 = 1024 * 1024;
/// GOAWAY names the request stream after the last one accepted, so the
/// client sends every later request again on another connection.
const GOAWAY_PAST_ACCEPTED: usize = 1;
/// The fields that name a connection, which an HTTP/3 message must not
/// carry (RFC 9114 section 4.2).
const CONNECTION_FIELDS: [HeaderName; 5] = [
    CONNECTION,
    TRANSFER_ENCODING,
    UPGRADE,
    HeaderName::from_static("keep-alive"),
    HeaderName::from_static("proxy-connection"),
];
/// The one value of `te` an HTTP/3 request may carry.
const TE_TRAILERS: &str = "trailers";

type ServerConnection = h3::server::Connection<BoundedConnection, Bytes>;
type ReceiveStream = RequestStream<Bounded<h3_quinn::RecvStream>, Bytes>;
type Bridge = WithPeer<TowerToHyperService<Router>>;

/// Why a request is malformed (RFC 9114 section 4.1.2).
#[derive(Debug, Error, PartialEq, Eq)]
enum Malformed {
    #[error("an HTTP/3 request carries the connection field {0}")]
    ConnectionField(HeaderName),
    #[error("an HTTP/3 request carries te other than trailers")]
    Te,
    #[error("an HTTP/3 request carries a content-length that is not one number")]
    ContentLength,
    #[error("an HTTP/3 request body does not match its content-length of {declared} bytes")]
    BodyLength { declared: u64 },
}

#[derive(Debug, Error)]
enum BodyError {
    #[error(transparent)]
    Stream(#[from] StreamError),
    #[error(transparent)]
    Malformed(#[from] Malformed),
}

/// The transport of an HTTP/3 connection, bounded as the tunnel's HTTP/2
/// connections are: as many concurrent requests, as much sent ahead on a
/// stream and on the connection, and an idle timeout that finds a peer that
/// is gone, within what the relay keeps its flow for.
pub(crate) fn transport() -> TransportConfig {
    let mut config = TransportConfig::default();
    let mut discovery = MtuDiscoveryConfig::default();
    discovery.upper_bound(LARGEST_PACKET);
    config
        .max_concurrent_bidi_streams(VarInt::from_u32(MAX_H2_STREAMS))
        .max_concurrent_uni_streams(VarInt::from_u32(PEER_UNI_STREAMS))
        .stream_receive_window(VarInt::from_u32(STREAM_WINDOW))
        .receive_window(VarInt::from_u32(CONNECTION_WINDOW))
        .send_window(SEND_WINDOW)
        .max_idle_timeout(IdleTimeout::try_from(QUIC_IDLE_TIMEOUT).ok())
        .initial_mtu(INITIAL_MTU)
        .mtu_discovery_config(Some(discovery))
        .datagram_receive_buffer_size(None);
    config
}

/// Serves `connection`, from the client at `peer`, with `router` as connect
/// ingress until it ends, it reaches `lifetime`, or a stop, then sends
/// GOAWAY and lets it wind down within the drain budget, as
/// [`crate::serve_connection`] does. A client that keeps the server from
/// opening its streams for `setup_within` is let go.
pub(crate) async fn serve_http3(
    connection: Connection,
    peer: SocketAddr,
    router: Router,
    lifetime: Duration,
    setup_within: Duration,
    stop: CancellationToken,
) {
    let lifetime = Lifetime::starting_now(lifetime);
    let peer = Peer::from(peer);
    let bridge = Arc::new(WithPeer {
        service: TowerToHyperService::new(router),
        tailnet: Tailnet::between(&peer, None),
        peer,
        local: Local(None),
        ingress: Ingress::Connect,
        lifetime: lifetime.clone(),
    });
    let mut builder = h3::server::builder();
    builder.max_field_section_size(u64::from(MAX_H2_HEADER_LIST_BYTES));
    let built = builder.build(BoundedConnection::new(
        connection.clone(),
        u64::from(MAX_H2_HEADER_LIST_BYTES),
    ));
    let server = tokio::select! {
        built = time::timeout(setup_within, built) => match built {
            Ok(Ok(server)) => Some(server),
            Ok(Err(error)) => {
                tracing::debug!(%error, client = %bridge.peer, "an HTTP/3 connection failed to start");
                None
            }
            Err(_) => {
                tracing::debug!(client = %bridge.peer, "an HTTP/3 connection timed out starting");
                None
            }
        },
        () = ending(&lifetime, &stop) => None,
    };
    if let Some(server) = server {
        drive(server, &connection, bridge, &lifetime, &stop).await;
    }
    connection.close(H3_NO_ERROR, &[]);
}

/// Dispatches requests until the connection ends, the lifetime, or a stop.
/// Then it sends GOAWAY, dispatches no more, and lets the requests it took
/// finish until the drain budget, which starts before GOAWAY goes out.
/// A client's GOAWAY starts the drain budget once its requests finished.
/// A response that finished may still be on its way, and closing a QUIC
/// connection drops what the client has not acknowledged, so once the last
/// one finished it waits, within the same budget, for the client to close.
async fn drive(
    mut server: ServerConnection,
    connection: &Connection,
    bridge: Arc<Bridge>,
    lifetime: &Lifetime,
    stop: &CancellationToken,
) {
    let mut requests = JoinSet::new();
    let mut ending = pin!(ending(lifetime, stop));
    let mut dropped: Fuse<BoxFuture<'_, ()>> = Fuse::terminated();
    let mut draining = false;
    loop {
        tokio::select! {
            accepted = server.accept(), if !draining => match accepted {
                Ok(Some(resolver)) => {
                    requests.spawn(serve_request(resolver, Arc::clone(&bridge)));
                }
                Ok(None) => {
                    draining = true;
                    dropped = time::sleep(DRAIN_BUDGET).boxed().fuse();
                    if requests.is_empty() {
                        break;
                    }
                }
                Err(error) => {
                    tracing::debug!(%error, "an HTTP/3 connection ended");
                    return;
                }
            },
            Some(_) = requests.join_next() => {
                if draining && requests.is_empty() {
                    break;
                }
            }
            () = &mut ending, if !draining => {
                draining = true;
                dropped = wound_down(lifetime, stop).boxed().fuse();
                let goaway = tokio::select! {
                    sent = server.shutdown(GOAWAY_PAST_ACCEPTED) => sent,
                    () = &mut dropped => {
                        tracing::debug!("dropped an HTTP/3 connection that took no GOAWAY");
                        return;
                    }
                };
                if let Err(error) = goaway {
                    tracing::debug!(%error, "an HTTP/3 connection ended before GOAWAY");
                    return;
                }
                if requests.is_empty() {
                    break;
                }
            }
            () = &mut dropped => {
                tracing::debug!("dropped an HTTP/3 connection that did not wind down");
                return;
            }
        }
    }
    tokio::select! {
        _ = connection.closed() => {}
        () = &mut dropped => {
            tracing::debug!("closed an HTTP/3 connection its client kept open past the drain budget");
        }
    }
}

async fn serve_request(resolver: RequestResolver<BoundedConnection, Bytes>, bridge: Arc<Bridge>) {
    let (request, stream) =
        match time::timeout(CONNECT_HEADER_TIMEOUT, resolver.resolve_request()).await {
            Ok(Ok(resolved)) => resolved,
            Ok(Err(error)) => {
                tracing::debug!(%error, "an HTTP/3 request had no valid head");
                return;
            }
            Err(_) => {
                tracing::debug!("an HTTP/3 request timed out in its head");
                return;
            }
        };
    if let Err(error) = answer(request, stream, &bridge).await {
        tracing::debug!(%error, "an HTTP/3 request ended early");
    }
}

/// Answers one request through the router. Extended `CONNECT` is refused
/// with 501, so a browser opens its sockets over HTTP/1.1 or HTTP/2, and a
/// malformed request with 400.
async fn answer(
    request: Request<()>,
    stream: RequestStream<Bounded<h3_quinn::BidiStream<Bytes>>, Bytes>,
    bridge: &Bridge,
) -> Result<(), StreamError> {
    let (mut send, receive) = stream.split();
    if request.method() == Method::CONNECT {
        return refuse(&mut send, StatusCode::NOT_IMPLEMENTED).await;
    }
    let declared = match declared_length(request.headers()) {
        Ok(declared) => declared,
        Err(malformed) => {
            tracing::debug!(%malformed, "refused a malformed HTTP/3 request");
            return refuse(&mut send, StatusCode::BAD_REQUEST).await;
        }
    };
    let (mut parts, ()) = request.into_parts();
    parts.version = Version::HTTP_3;
    let body = RequestBody {
        receive,
        length: BodyLength::new(declared),
        data_ended: false,
        ended: false,
    };
    let Ok(response) = bridge
        .call(Request::from_parts(parts, Body::new(body)))
        .await;
    let (mut parts, mut body) = response.into_parts();
    strip_connection_fields(&mut parts.headers);
    send.send_response(Response::from_parts(parts, ())).await?;
    while let Some(frame) = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
        let frame = match frame {
            Ok(frame) => frame,
            Err(error) => {
                tracing::debug!(%error, "an HTTP/3 response body failed");
                send.stop_stream(Code::H3_INTERNAL_ERROR);
                return Ok(());
            }
        };
        match frame.into_data() {
            Ok(chunk) => send.send_data(chunk).await?,
            Err(frame) => {
                if let Ok(mut trailers) = frame.into_trailers() {
                    strip_connection_fields(&mut trailers);
                    send.send_trailers(trailers).await?;
                    break;
                }
            }
        }
    }
    send.finish().await
}

async fn refuse<S: h3::quic::SendStream<Bytes>>(
    send: &mut RequestStream<S, Bytes>,
    status: StatusCode,
) -> Result<(), StreamError> {
    let mut refused = Response::new(());
    *refused.status_mut() = status;
    send.send_response(refused).await?;
    send.finish().await
}

/// Drops what names a connection from a section the router answered with.
fn strip_connection_fields(fields: &mut HeaderMap) {
    for name in CONNECTION_FIELDS {
        fields.remove(name);
    }
}

/// Fails a header or trailer section that names a connection (RFC 9114
/// section 4.2).
fn connectionless(fields: &HeaderMap) -> Result<(), Malformed> {
    match CONNECTION_FIELDS
        .iter()
        .find(|name| fields.contains_key(*name))
    {
        Some(name) => Err(Malformed::ConnectionField(name.clone())),
        None => Ok(()),
    }
}

/// The body length a request declares, unless RFC 9114 section 4.2 makes
/// it malformed: it names a connection, carries `te` other than
/// `trailers`, or a content-length that is not one number.
fn declared_length(headers: &HeaderMap) -> Result<Option<u64>, Malformed> {
    connectionless(headers)?;
    if headers
        .get_all(TE)
        .iter()
        .any(|te| !te.as_bytes().eq_ignore_ascii_case(TE_TRAILERS.as_bytes()))
    {
        return Err(Malformed::Te);
    }
    let mut declared = None;
    for value in headers.get_all(CONTENT_LENGTH) {
        let length = value
            .to_str()
            .ok()
            .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or(Malformed::ContentLength)?;
        if declared.is_some_and(|declared| declared != length) {
            return Err(Malformed::ContentLength);
        }
        declared = Some(length);
    }
    Ok(declared)
}

/// The DATA a request body carried against what its content-length
/// declared, a mismatch being a stream error (RFC 9114 section 4.1.2).
#[derive(Debug)]
struct BodyLength {
    declared: Option<u64>,
    received: u64,
}

impl BodyLength {
    fn new(declared: Option<u64>) -> Self {
        Self {
            declared,
            received: 0,
        }
    }

    fn take(&mut self, bytes: usize) -> Result<(), Malformed> {
        self.received = self.received.saturating_add(bytes as u64);
        match self.declared {
            Some(declared) if self.received > declared => Err(Malformed::BodyLength { declared }),
            _ => Ok(()),
        }
    }

    fn end(&self) -> Result<(), Malformed> {
        match self.declared {
            Some(declared) if self.received != declared => Err(Malformed::BodyLength { declared }),
            _ => Ok(()),
        }
    }

    fn size_hint(&self) -> SizeHint {
        self.declared.map_or_else(SizeHint::default, |declared| {
            SizeHint::with_exact(declared.saturating_sub(self.received))
        })
    }
}

/// A request's body: its DATA, checked against its content-length, then
/// its trailers.
struct RequestBody {
    receive: ReceiveStream,
    length: BodyLength,
    data_ended: bool,
    ended: bool,
}

impl RequestBody {
    fn failed(&mut self, error: BodyError) -> Poll<Option<Result<Frame<Bytes>, BodyError>>> {
        self.ended = true;
        if matches!(error, BodyError::Malformed(_)) {
            self.receive.stop_sending(Code::H3_MESSAGE_ERROR);
        }
        Poll::Ready(Some(Err(error)))
    }
}

impl HttpBody for RequestBody {
    type Data = Bytes;
    type Error = BodyError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BodyError>>> {
        let body = self.get_mut();
        if body.ended {
            return Poll::Ready(None);
        }
        if !body.data_ended {
            match ready!(body.receive.poll_recv_data(cx)) {
                Ok(Some(mut chunk)) => {
                    let chunk = chunk.copy_to_bytes(chunk.remaining());
                    if let Err(malformed) = body.length.take(chunk.len()) {
                        return body.failed(malformed.into());
                    }
                    return Poll::Ready(Some(Ok(Frame::data(chunk))));
                }
                Ok(None) => {
                    if let Err(malformed) = body.length.end() {
                        return body.failed(malformed.into());
                    }
                    body.data_ended = true;
                }
                Err(error) => return body.failed(error.into()),
            }
        }
        let trailers = match ready!(body.receive.poll_recv_trailers(cx)) {
            Ok(trailers) => trailers,
            Err(error) => return body.failed(error.into()),
        };
        if let Some(Err(malformed)) = trailers.as_ref().map(connectionless) {
            return body.failed(malformed.into());
        }
        body.ended = true;
        Poll::Ready(trailers.map(|trailers| Ok(Frame::trailers(trailers))))
    }

    fn is_end_stream(&self) -> bool {
        self.ended
    }

    fn size_hint(&self) -> SizeHint {
        self.length.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use http::header::{CONTENT_LENGTH, HeaderValue, TE};
    use http::{HeaderMap, HeaderName};
    use test_case::test_case;

    use super::{
        BodyLength, Malformed, TE_TRAILERS, connectionless, declared_length,
        strip_connection_fields,
    };

    const FIELD_VALUE: &str = "close";
    const TRAILER: &str = "x-checksum";
    const DECLARED: u64 = 10;

    fn headers(fields: &[(&str, &str)]) -> HeaderMap {
        fields
            .iter()
            .map(|(name, value)| {
                (
                    HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    HeaderValue::from_str(value).unwrap(),
                )
            })
            .collect()
    }

    #[test_case("connection" ; "connection")]
    #[test_case("keep-alive" ; "keep_alive")]
    #[test_case("proxy-connection" ; "proxy_connection")]
    #[test_case("transfer-encoding" ; "transfer_encoding")]
    #[test_case("upgrade" ; "upgrade")]
    fn a_connection_field_makes_a_request_malformed(name: &str) {
        assert_eq!(
            declared_length(&headers(&[(name, FIELD_VALUE)])),
            Err(Malformed::ConnectionField(
                HeaderName::from_bytes(name.as_bytes()).unwrap()
            ))
        );
    }

    #[test_case("connection" ; "connection")]
    #[test_case("transfer-encoding" ; "transfer_encoding")]
    fn a_connection_field_makes_trailers_malformed(name: &str) {
        let mut trailers = headers(&[(TRAILER, FIELD_VALUE), (name, FIELD_VALUE)]);

        assert_eq!(
            connectionless(&trailers),
            Err(Malformed::ConnectionField(
                HeaderName::from_bytes(name.as_bytes()).unwrap()
            ))
        );
        strip_connection_fields(&mut trailers);
        assert_eq!(trailers, headers(&[(TRAILER, FIELD_VALUE)]));
    }

    #[test_case("gzip", Err(Malformed::Te) ; "other_te")]
    #[test_case(TE_TRAILERS, Ok(None) ; "trailers_te")]
    #[test_case("Trailers", Ok(None) ; "trailers_te_in_capitals")]
    fn only_te_trailers_is_allowed(te: &str, expected: Result<Option<u64>, Malformed>) {
        assert_eq!(declared_length(&headers(&[(TE.as_str(), te)])), expected);
    }

    #[test_case(&["10"], Ok(Some(DECLARED)) ; "one_length")]
    #[test_case(&["10", "10"], Ok(Some(DECLARED)) ; "repeated_length")]
    #[test_case(&["10", "11"], Err(Malformed::ContentLength) ; "differing_lengths")]
    #[test_case(&["ten"], Err(Malformed::ContentLength) ; "not_a_number")]
    #[test_case(&["-1"], Err(Malformed::ContentLength) ; "negative")]
    #[test_case(&["+10"], Err(Malformed::ContentLength) ; "signed")]
    #[test_case(&[" 10"], Err(Malformed::ContentLength) ; "padded")]
    #[test_case(&[""], Err(Malformed::ContentLength) ; "empty")]
    fn content_length_is_one_number(values: &[&str], expected: Result<Option<u64>, Malformed>) {
        let fields: Vec<_> = values
            .iter()
            .map(|value| (CONTENT_LENGTH.as_str(), *value))
            .collect();
        assert_eq!(declared_length(&headers(&fields)), expected);
    }

    #[test_case(Some(DECLARED), &[4, 6], true ; "exact")]
    #[test_case(Some(DECLARED), &[4], false ; "short")]
    #[test_case(None, &[4, 6, 100], true ; "undeclared")]
    fn the_body_must_end_at_its_content_length(
        declared: Option<u64>,
        chunks: &[usize],
        matches: bool,
    ) {
        let mut length = BodyLength::new(declared);
        for &chunk in chunks {
            length.take(chunk).unwrap();
        }
        assert_eq!(length.end().is_ok(), matches);
    }

    #[test]
    fn a_body_past_its_content_length_fails_at_once() {
        let mut length = BodyLength::new(Some(DECLARED));
        assert_eq!(
            length.take(DECLARED as usize + 1),
            Err(Malformed::BodyLength { declared: DECLARED })
        );
    }
}
