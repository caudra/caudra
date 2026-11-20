//! Sockets over HTTP/3. A WebSocket opening (RFC 9220) reaches its route
//! as one over HTTP/2 does, and so does a WebTransport opening, whose
//! session's first bidirectional stream carries the WebSocket's frames, for
//! browsers, which open WebSockets over HTTP/1.1 and HTTP/2 only. Either way
//! the route answers, checks and serves the socket as it always does. The
//! connection goes on answering requests beside a session, and drains as
//! any other.

use std::borrow::Cow;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::Body;
use h3::ConnectionState;
use h3::error::StreamError;
use h3::stream::BufRecvStream;
use h3::webtransport::SessionId;
use http::header::{SEC_WEBSOCKET_PROTOCOL, SEC_WEBSOCKET_VERSION};
use http::uri::{Parts, PathAndQuery};
use http::{HeaderName, HeaderValue, Method, Request, Response, StatusCode, Uri, Version};
use hyper::body::Bytes;
use tokio::io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError, oneshot};
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;
use url::form_urlencoded;

use super::frames::Bounded;
use super::{
    Bridge, Http3Protocol, Malformed, Protocol, ReceiveStream, SendStream, ServerStream, call,
    declared_length, refuse, respond, strip_connection_fields,
};
use crate::websocket::{H3Upgrade, Stream, WEBSOCKET, WEBSOCKET_VERSION};

/// The query parameter a WebTransport opening names its WebSocket
/// subprotocols in, as a WebSocket opening does in its field of this name:
/// a page cannot set fields on a WebTransport opening.
pub(crate) const PROTOCOLS_PARAMETER: &str = "sec-websocket-protocol";
const QUERY_SEPARATOR: char = '&';
/// What a socket over RFC 9220 holds between its stream and its route.
const SOCKET_BUFFER: usize = 64 * 1024;
/// The field Chrome reads in a WebTransport session's answer for the draft
/// it speaks.
const DRAFT_FIELD: HeaderName = HeaderName::from_static("sec-webtransport-http3-draft");
const DRAFT: &str = "draft02";
/// How often an opening that came before the client's SETTINGS looks for
/// them.
const SETTINGS_POLL: Duration = Duration::from_millis(10);

/// A WebTransport session's stream, past the frame that names its session.
type SessionStream = BufRecvStream<Bounded<h3_quinn::BidiStream<Bytes>>, Bytes>;

/// The WebTransport session of a connection, which carries one at a time:
/// the reservation an opening takes before its route sees it, the session
/// that waits for its first stream, and the drain that refuses both.
pub(super) struct Sessions {
    reserved: Arc<Semaphore>,
    expecting: Mutex<Option<Expecting>>,
    draining: CancellationToken,
    within: Duration,
}

/// A session that waits for its first stream, which becomes its socket.
struct Expecting {
    id: SessionId,
    first: oneshot::Sender<SessionStream>,
}

/// The first stream session `id` waits for. Dropped, it stops waiting.
struct Expected<'a> {
    sessions: &'a Sessions,
    id: SessionId,
    delivered: oneshot::Receiver<SessionStream>,
}

impl Drop for Expected<'_> {
    fn drop(&mut self) {
        self.sessions
            .expecting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take_if(|expecting| expecting.id == self.id);
    }
}

impl Sessions {
    /// Room for `sessions` at once, each of which gets its socket within
    /// `within` of its opening, or is let go.
    pub(super) fn new(sessions: usize, within: Duration) -> Self {
        Self {
            reserved: Arc::new(Semaphore::new(sessions)),
            expecting: Mutex::new(None),
            draining: CancellationToken::new(),
            within,
        }
    }

    /// Refuses openings from now on, and lets go of a session that still
    /// waits for its socket, so its route lets go of the connection.
    pub(super) fn close(&self) {
        self.reserved.close();
        self.draining.cancel();
    }

    /// Hands `stream` to session `id` when it waits for its first stream.
    /// Any other stream of a session is dropped.
    pub(super) fn deliver(&self, id: SessionId, stream: SessionStream) {
        let expecting = self
            .expecting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take_if(|expecting| expecting.id == id);
        match expecting {
            Some(expecting) => {
                let _ = expecting.first.send(stream);
            }
            None => tracing::debug!("dropped a WebTransport stream past its session's socket"),
        }
    }

    /// Waits for session `id`'s first stream from now on.
    fn expect(&self, id: SessionId) -> Expected<'_> {
        let (first, delivered) = oneshot::channel();
        *self
            .expecting
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Expecting { id, first });
        Expected {
            sessions: self,
            id,
            delivered,
        }
    }

    /// What `future` gives, unless `deadline` passes or the connection
    /// drains first. A drain wins over an output that is ready with it, so
    /// a draining connection hands over no socket.
    async fn until<F: Future>(&self, deadline: Instant, future: F) -> Option<F::Output> {
        tokio::select! {
            biased;
            () = self.draining.cancelled() => None,
            output = time::timeout_at(deadline, future) => output.ok(),
        }
    }
}

/// Why an opening does not open, which the opening answers once it let go
/// of its session's place and its route.
enum Refusal {
    Status(StatusCode),
    Answer(Box<Response<Body>>),
}

/// An opening its route let through, with the session's place and the
/// route's wait for its socket.
struct Admitted {
    response: Response<Body>,
    id: SessionId,
    reserved: OwnedSemaphorePermit,
    socket: oneshot::Sender<Stream>,
}

pub(super) fn is_webtransport(request: &Request<()>) -> bool {
    request.method() == Method::CONNECT
        && request.extensions().get::<Http3Protocol>() == Some(&Http3Protocol::WEB_TRANSPORT)
}

/// Whether the client's settings allow WebTransport, once they arrive. h3
/// reads the defaults, which allow none, until the client's SETTINGS
/// arrive, and they arrive on a stream of their own, which can come after
/// a request's.
async fn allows_webtransport(stream: &ServerStream) -> bool {
    loop {
        if let Cow::Borrowed(settings) = stream.settings() {
            return settings.enable_webtransport() && settings.enable_datagram();
        }
        time::sleep(SETTINGS_POLL).await;
    }
}

/// Takes a WebTransport opening through the router as the WebSocket opening
/// it stands for, once it holds the connection's one session, and when the
/// route lets it open, opens the session, whose first stream becomes the
/// route's socket. A client whose settings do not allow WebTransport is
/// refused, and so is an opening while another holds the session or while
/// the connection drains. Everything up to the socket happens within the
/// connection's setup time, or the opening ends and drops its route, which
/// lets go of what the route holds.
pub(super) async fn open_session(
    request: Request<()>,
    mut stream: ServerStream,
    bridge: &Bridge,
    sessions: &Sessions,
) -> Result<(), StreamError> {
    let deadline = Instant::now() + sessions.within;
    let id = stream.id().into_inner();
    let admitted = match sessions.until(deadline, allows_webtransport(&stream)).await {
        Some(true) => admit(request, id, bridge, sessions, deadline).await,
        Some(false) => {
            tracing::debug!("refused WebTransport to a client that did not enable it");
            Err(Refusal::Status(StatusCode::BAD_REQUEST))
        }
        None => {
            tracing::debug!("refused WebTransport to a client whose settings did not come in time");
            Err(Refusal::Status(StatusCode::SERVICE_UNAVAILABLE))
        }
    };
    let Admitted {
        response,
        id,
        reserved,
        socket,
    } = match admitted {
        Ok(admitted) => admitted,
        Err(Refusal::Status(status)) => return refuse(&mut stream, status).await,
        Err(Refusal::Answer(response)) => return respond(&mut stream, *response).await,
    };
    let mut expected = sessions.expect(id);
    let (mut parts, _) = response.into_parts();
    strip_connection_fields(&mut parts.headers);
    parts
        .headers
        .insert(DRAFT_FIELD, HeaderValue::from_static(DRAFT));
    // A drain does not cut the answer short, which could leave it half
    // sent: the wait for the first stream sees the drain.
    let answer = stream.send_response(Response::from_parts(parts, ()));
    match time::timeout_at(deadline, answer).await {
        Ok(answered) => answered?,
        Err(_) => {
            tracing::debug!("a WebTransport session's answer did not go out in time");
            return Ok(());
        }
    }
    match sessions.until(deadline, &mut expected.delivered).await {
        Some(Ok(first)) => {
            let _ = socket.send(Box::new(SessionSocket {
                first,
                _session: stream,
                _reserved: reserved,
            }));
        }
        _ => tracing::debug!("a WebTransport session got no stream in time"),
    }
    Ok(())
}

/// Takes the opening on stream `id` through its route once it holds the
/// connection's one session. A refusal lets go of the session's place and
/// the route before it is answered, so an answer the client is slow to take
/// holds neither.
async fn admit(
    request: Request<()>,
    id: u64,
    bridge: &Bridge,
    sessions: &Sessions,
    deadline: Instant,
) -> Result<Admitted, Refusal> {
    let mut opening = websocket_opening(request).map_err(|malformed| {
        tracing::debug!(%malformed, "refused a malformed WebTransport opening");
        Refusal::Status(StatusCode::BAD_REQUEST)
    })?;
    let reserved = Arc::clone(&sessions.reserved)
        .try_acquire_owned()
        .map_err(|error| {
            Refusal::Status(match error {
                TryAcquireError::NoPermits => StatusCode::TOO_MANY_REQUESTS,
                TryAcquireError::Closed => StatusCode::SERVICE_UNAVAILABLE,
            })
        })?;
    let (upgrade, socket) = H3Upgrade::new();
    opening.extensions_mut().insert(upgrade);
    let Some(response) = sessions.until(deadline, call(bridge, opening)).await else {
        tracing::debug!("a WebTransport opening's route did not answer in time");
        return Err(Refusal::Status(StatusCode::SERVICE_UNAVAILABLE));
    };
    if !response.status().is_success() {
        return Err(Refusal::Answer(Box::new(response)));
    }
    // A session is named by its opening's whole stream id, not the quarter
    // that `StreamId::index` gives.
    let (Ok(id), false) = (SessionId::try_from(id), sessions.draining.is_cancelled()) else {
        return Err(Refusal::Status(StatusCode::SERVICE_UNAVAILABLE));
    };
    Ok(Admitted {
        response,
        id,
        reserved,
        socket,
    })
}

/// The WebSocket opening (RFC 9220) a WebTransport opening stands for, with
/// the subprotocols its query named in their field.
fn websocket_opening(request: Request<()>) -> Result<Request<Body>, Malformed> {
    let (mut parts, ()) = request.into_parts();
    declared_length(&parts.headers)?;
    let (uri, protocols) = without_protocols(parts.uri)?;
    parts.uri = uri;
    parts.version = Version::HTTP_3;
    parts.extensions.remove::<Http3Protocol>();
    parts.extensions.insert(Protocol::from_static(WEBSOCKET));
    parts.headers.insert(
        SEC_WEBSOCKET_VERSION,
        HeaderValue::from_static(WEBSOCKET_VERSION),
    );
    parts.headers.remove(SEC_WEBSOCKET_PROTOCOL);
    if let Some(protocols) = protocols {
        let protocols = HeaderValue::try_from(protocols).map_err(|_| Malformed::ProtocolsValue)?;
        parts.headers.insert(SEC_WEBSOCKET_PROTOCOL, protocols);
    }
    Ok(Request::from_parts(parts, Body::empty()))
}

/// `uri` without its [`PROTOCOLS_PARAMETER`], whose value it holds at most
/// once, and that value. The rest of its query stays as it was sent.
fn without_protocols(uri: Uri) -> Result<(Uri, Option<String>), Malformed> {
    let Some(query) = uri.query() else {
        return Ok((uri, None));
    };
    let mut protocols = None;
    let mut kept = Vec::new();
    for pair in query.split(QUERY_SEPARATOR) {
        match form_urlencoded::parse(pair.as_bytes()).next() {
            Some((name, value)) if name == PROTOCOLS_PARAMETER => {
                if protocols.replace(value.into_owned()).is_some() {
                    return Err(Malformed::ProtocolsTwice);
                }
            }
            _ => kept.push(pair),
        }
    }
    let path = match kept.is_empty() {
        true => uri.path().to_owned(),
        false => format!("{}?{}", uri.path(), kept.join(&QUERY_SEPARATOR.to_string())),
    };
    let mut parts = Parts::from(uri);
    parts.path_and_query = Some(PathAndQuery::try_from(path).map_err(|_| Malformed::Target)?);
    let uri = Uri::from_parts(parts).map_err(|_| Malformed::Target)?;
    Ok((uri, protocols))
}

/// A request stream as a socket's bytes: what the route writes leaves as
/// DATA frames, and the DATA the client sends arrives.
pub(super) fn request_socket(mut send: SendStream, mut receive: ReceiveStream) -> DuplexStream {
    let (socket, carried) = io::duplex(SOCKET_BUFFER);
    let (mut from_route, mut to_route) = io::split(carried);
    tokio::spawn(async move {
        while let Ok(Some(mut chunk)) = receive.recv_data().await {
            if to_route.write_all_buf(&mut chunk).await.is_err() {
                return;
            }
        }
        let _ = to_route.shutdown().await;
    });
    tokio::spawn(async move {
        let mut buffer = vec![0; SOCKET_BUFFER];
        while let Ok(read @ 1..) = from_route.read(&mut buffer).await {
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
    socket
}

/// A session's first stream as its route's socket. It holds the session's
/// opening, so the session ends with the socket, and the session's place
/// on the connection.
struct SessionSocket {
    first: SessionStream,
    _session: ServerStream,
    _reserved: OwnedSemaphorePermit,
}

impl AsyncRead for SessionSocket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.first).poll_read(context, buffer)
    }
}

impl AsyncWrite for SessionSocket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.first).poll_write(context, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.first).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.first).poll_shutdown(context)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use h3::webtransport::SessionId;
    use http::Uri;
    use test_case::test_case;
    use tokio::sync::oneshot;
    use tokio::time::Instant;

    use super::{Malformed, Sessions, without_protocols};

    const PROTOCOLS: &str = "caudra.acp, caudra.ticket.AAAA";
    const HOST: &str = "quiet-otter.d.caudra.net";
    const WITHIN: Duration = Duration::from_secs(1);
    const SESSION_STREAM: u64 = 4;

    /// A session that stops waiting for its first stream, at its deadline
    /// or a drain, leaves nothing a later stream could reach.
    #[test]
    fn a_session_that_stops_waiting_leaves_no_entry() {
        let sessions = Sessions::new(1, WITHIN);

        drop(sessions.expect(SessionId::try_from(SESSION_STREAM).unwrap()));

        assert!(sessions.expecting.lock().unwrap().is_none());
    }

    /// A first stream already queued when the connection drains is not
    /// handed over as a socket.
    #[tokio::test]
    async fn a_drain_wins_over_a_first_stream_ready_with_it() {
        let sessions = Sessions::new(1, WITHIN);
        let (first, mut delivered) = oneshot::channel();
        first.send(()).unwrap();

        sessions.close();
        let handed = sessions
            .until(Instant::now() + WITHIN, &mut delivered)
            .await;

        assert_eq!(handed, None);
    }

    #[test_case("/api/acp?node=self&sec-websocket-protocol=caudra.acp%2C%20caudra.ticket.AAAA", "/api/acp?node=self", Some(PROTOCOLS) ; "after_another_parameter")]
    #[test_case("/api/acp?sec-websocket-protocol=caudra.acp%2C+caudra.ticket.AAAA&node=a%20b", "/api/acp?node=a%20b", Some(PROTOCOLS) ; "before_another_parameter")]
    #[test_case("/api/acp?sec-websocket-protocol=caudra.acp%2C%20caudra.ticket.AAAA", "/api/acp", Some(PROTOCOLS) ; "alone")]
    #[test_case("/api/acp?node=self", "/api/acp?node=self", None ; "absent")]
    #[test_case("/api/acp", "/api/acp", None ; "no_query")]
    fn the_subprotocols_leave_the_query(uri: &str, path: &str, protocols: Option<&str>) {
        let uri = format!("https://{HOST}{uri}").parse::<Uri>().unwrap();

        let (stripped, named) = without_protocols(uri).unwrap();

        assert_eq!(stripped.path_and_query().unwrap().as_str(), path);
        assert_eq!(stripped.authority().unwrap().as_str(), HOST);
        assert_eq!(named.as_deref(), protocols);
    }

    #[test]
    fn subprotocols_named_twice_are_malformed() {
        let uri = "/api/acp?sec-websocket-protocol=a&sec-websocket-protocol=b"
            .parse::<Uri>()
            .unwrap();

        assert_eq!(
            without_protocols(uri).unwrap_err(),
            Malformed::ProtocolsTwice
        );
    }
}
