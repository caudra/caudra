//! The client side of a WebSocket over HTTP/3 (RFC 9220): a QUIC connection
//! to the server, raced across its addresses; an HTTP/3 session once the
//! server's SETTINGS enable extended CONNECT; and an opened request stream
//! as each socket's bytes.

use std::fmt::{self, Debug, Formatter};
use std::future;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::{Buf, Bytes};
use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use h3::client::{RequestStream, SendRequest};
use h3::error::StreamError;
use h3::ext::Protocol;
use h3::quic::{RecvStream, SendStream};
use http::header::SEC_WEBSOCKET_VERSION;
use http::request::Builder;
use http::{HeaderMap, Method, Request};
use quinn::{
    ClientConfig, ConnectError, Connection, ConnectionError, Endpoint, EndpointConfig, Runtime,
    TokioRuntime,
};
use socket2::{Domain, Protocol as IpProtocol, Socket, Type};
use thiserror::Error;
use tokio::io::{
    self as tokio_io, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf,
};
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::H3_NO_ERROR;
use crate::acked::AckedBidi;
use crate::frames::{Bounded, ClientConnection, ClientOpener, STREAM_OPENED};
use crate::punch::{Puncher, punching_endpoint};

/// What a socket holds between its stream and its user.
pub const SOCKET_BUFFER: usize = 64 * 1024;
/// How long the other direction of a socket gets to end once one did, and
/// the server to acknowledge the last bytes sent, before its stream, and a
/// connection of its own, close.
pub const CLOSE_WITHIN: Duration = Duration::from_secs(1);
/// How long a connect host gives a connection to set up a request: what a
/// client waits for the answer to an opening it sent.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(10);
/// The longest frame other than DATA, and the largest field section, a
/// client reads from a connect host: what the host reads from its clients.
pub const MAX_FIELD_SECTION: u64 = 64 * 1024;
pub const WEBSOCKET_VERSION: &str = "13";
/// How long a [`gather`] before a punch round may take: a handshake and a
/// request to a relay nearby take a fraction of it, and a family the
/// network does not route never answers, so the round starts without it.
pub const GATHER_WITHIN: Duration = Duration::from_secs(2);
/// How long a dial to one address runs alone before the next address
/// joins it (RFC 8305 section 5).
pub const ATTEMPT_STAGGER: Duration = Duration::from_millis(250);
/// The most of a refusal's body kept to tell.
const MAX_REFUSAL: usize = 16 * 1024;
const HTTPS: &str = "https";
const CLOSED: &[u8] = b"";
const STILL_SENDING: &str = "the opening was still going out at its deadline";

/// Why a socket's opening never went out, so another transport may carry
/// it.
#[derive(Debug, Error)]
pub enum Unanswered {
    #[error("the server's name resolves to no address")]
    NoAddress,
    #[error("no UDP socket to send from: {0}")]
    Endpoint(#[source] io::Error),
    #[error("a QUIC connection could not start: {0}")]
    Connect(#[from] ConnectError),
    #[error("the QUIC connection failed: {0}")]
    Connection(#[from] ConnectionError),
    #[error("the HTTP/3 session failed to start: {0}")]
    Session(String),
    #[error("the server's HTTP/3 SETTINGS do not enable extended CONNECT")]
    NoExtendedConnect,
    #[error("the server is closing the connection")]
    Draining,
    #[error("no request stream opened: {0}")]
    NoStream(String),
    #[error("the opening did not go out in time")]
    TimedOut,
}

/// Why a socket did not open, and whether its opening went out first.
#[derive(Debug, Error)]
pub enum OpenError {
    /// The opening never went out.
    #[error("a WebSocket over HTTP/3 failed before its opening went out: {0}")]
    Unanswered(#[from] Unanswered),
    /// The opening went out and no final answer came.
    #[error("a WebSocket over HTTP/3 failed after its opening went out: {0}")]
    Lost(String),
    /// The server answered the opening with `status`.
    #[error("the server refused a WebSocket over HTTP/3 with status {status}")]
    Refused { status: u16, refusal: Refusal },
}

impl OpenError {
    fn lost(error: impl ToString) -> Self {
        Self::Lost(error.to_string())
    }
}

/// The body of a refusal, read only if asked for.
pub struct Refusal(BoxFuture<'static, String>);

impl Refusal {
    /// What the server said as it refused, as much as is kept of it.
    pub async fn said(self) -> String {
        self.0.await
    }
}

impl Debug for Refusal {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("Refusal")
    }
}

/// A socket the server opened, and the fields it answered with.
pub struct Opened {
    pub headers: HeaderMap,
    pub socket: Carried,
}

/// A UDP socket to dial from on any address: dual-stack where the system
/// allows it, else IPv4 alone.
pub fn client_socket() -> io::Result<UdpSocket> {
    let dual = || -> io::Result<UdpSocket> {
        let socket = Socket::new(Domain::IPV6, Type::DGRAM, Some(IpProtocol::UDP))?;
        socket.set_only_v6(false)?;
        socket.bind(&SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0).into())?;
        Ok(socket.into())
    };
    let socket =
        dual().or_else(|_| UdpSocket::bind(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0)))?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

/// An endpoint to dial from, on [`client_socket`]. Must be called within a
/// Tokio runtime.
pub fn client_endpoint() -> Result<Endpoint, Unanswered> {
    let socket = client_socket().map_err(Unanswered::Endpoint)?;
    Endpoint::new(
        EndpointConfig::default(),
        None,
        socket,
        Arc::new(TokioRuntime),
    )
    .map_err(Unanswered::Endpoint)
}

/// [`client_endpoint`], taking no greased QUIC bit, and what punches holes
/// from its socket. Must be called within a Tokio runtime.
pub fn punch_endpoint() -> Result<(Endpoint, Puncher), Unanswered> {
    let socket = client_socket().map_err(Unanswered::Endpoint)?;
    TokioRuntime
        .wrap_udp_socket(socket)
        .and_then(|socket| punching_endpoint(socket, None))
        .map_err(Unanswered::Endpoint)
}

/// A QUIC connection from `endpoint` with `config` to `host` at one of
/// `addresses`, dialed in turn with the families interleaved, each joining
/// the dials before it once they had [`ATTEMPT_STAGGER`] alone, or at once
/// as one fails (RFC 8305 sections 4 and 5). The first handshake to
/// complete wins, and the rest are dropped.
pub async fn connect(
    endpoint: &Endpoint,
    config: ClientConfig,
    addresses: &[SocketAddr],
    host: &str,
) -> Result<Connection, Unanswered> {
    let attempt = |at| {
        let connecting = endpoint.connect_with(config.clone(), at, host);
        async move { Ok(connecting?.await?) }
    };
    let mut untried = interleaved(addresses).into_iter().peekable();
    let mut attempts = FuturesUnordered::new();
    let mut failed = Unanswered::NoAddress;
    loop {
        if attempts.is_empty() {
            let Some(at) = untried.next() else {
                return Err(failed);
            };
            attempts.push(attempt(at));
        }
        let more = untried.peek().is_some();
        let stagger = async move {
            if more {
                time::sleep(ATTEMPT_STAGGER).await;
            } else {
                future::pending::<()>().await;
            }
        };
        tokio::select! {
            Some(attempted) = attempts.next() => match attempted {
                Ok(connection) => return Ok(connection),
                Err(error) => {
                    failed = error;
                    if let Some(at) = untried.next() {
                        attempts.push(attempt(at));
                    }
                }
            },
            () = stagger => {
                if let Some(at) = untried.next() {
                    attempts.push(attempt(at));
                }
            }
        }
    }
}

/// `addresses` with their families taking turns, IPv6 first, each family
/// in its own order.
fn interleaved(addresses: &[SocketAddr]) -> Vec<SocketAddr> {
    let (six, four): (Vec<_>, Vec<_>) = addresses.iter().copied().partition(SocketAddr::is_ipv6);
    let (mut six, mut four) = (six.into_iter(), four.into_iter());
    let mut turns = Vec::with_capacity(addresses.len());
    loop {
        match (six.next(), four.next()) {
            (None, None) => return turns,
            (six, four) => turns.extend(six.into_iter().chain(four)),
        }
    }
}

/// The extended `CONNECT` that opens a WebSocket at `url`, a `ws:` or
/// `wss:` URL, for the caller to add its fields to. `None` if `url` cannot
/// be named as an `https:` target.
pub fn websocket_opening(url: &Url) -> Option<Builder> {
    let mut target = url.clone();
    target.set_scheme(HTTPS).ok()?;
    Some(
        Request::builder()
            .method(Method::CONNECT)
            .uri(target.as_str())
            .header(SEC_WEBSOCKET_VERSION, WEBSOCKET_VERSION)
            .extension(Protocol::WEBSOCKET),
    )
}

/// An HTTP/3 session whose server's SETTINGS enabled extended CONNECT, on
/// which sockets open as request streams.
pub struct Session {
    connection: Connection,
    /// Under a lock only so the session is `Sync`: each opening sends on a
    /// clone of its own.
    requests: Mutex<SendRequest<ClientOpener, Bytes>>,
    /// Cancelled once the server's GOAWAY came.
    draining: CancellationToken,
}

/// An opening that went out, once its request stream opened and its
/// headers were handed to QUIC. h3 tells no more of what was sent, so an
/// opening counts as out from then on.
pub struct Sent {
    stream: RequestStream<Bounded<AckedBidi<Bytes>>, Bytes>,
    kept: (SendRequest<ClientOpener, Bytes>, Option<Closing>),
}

impl Session {
    /// The session over `connection`, once the server's SETTINGS enabled
    /// extended CONNECT, reading frames other than DATA, and field
    /// sections, up to `limit` bytes.
    pub async fn new(connection: Connection, limit: u64) -> Result<Self, Unanswered> {
        let (client, heard) = ClientConnection::new(connection.clone(), limit);
        let draining = client.draining();
        let (mut driver, requests) = h3::client::builder()
            .max_field_section_size(limit)
            .enable_extended_connect(true)
            .build(client)
            .await
            .map_err(|error| Unanswered::Session(error.to_string()))?;
        tokio::spawn(async move { driver.wait_idle().await });
        if !heard.await.unwrap_or(false) {
            return Err(connection
                .close_reason()
                .map_or(Unanswered::NoExtendedConnect, Unanswered::Connection));
        }
        Ok(Self {
            connection,
            requests: Mutex::new(requests),
            draining,
        })
    }

    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Whether the session takes openings: its connection is open, and
    /// the server has not started closing it.
    pub fn is_open(&self) -> bool {
        self.connection.close_reason().is_none() && !self.draining.is_cancelled()
    }

    /// Resolves once the server's GOAWAY came.
    pub async fn draining(&self) {
        self.draining.cancelled().await;
    }

    /// Closes the session's connection.
    pub fn close(&self) {
        self.connection.close(H3_NO_ERROR, CLOSED);
    }

    /// Sends `opening`, whose request stream must open by `deadline`: past
    /// it, or as the stream fails to open, the opening never went out. The
    /// session's connection outlives the socket.
    pub async fn send(&self, opening: Request<()>, deadline: Instant) -> Result<Sent, OpenError> {
        self.send_keeping(opening, None, Some(deadline)).await
    }

    async fn send_keeping(
        &self,
        opening: Request<()>,
        closing: Option<Closing>,
        deadline: Option<Instant>,
    ) -> Result<Sent, OpenError> {
        let mut requests = self
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let opened = Arc::new(AtomicBool::new(false));
        let sent = {
            let sending = STREAM_OPENED.scope(Arc::clone(&opened), requests.send_request(opening));
            match deadline {
                Some(deadline) => time::timeout_at(deadline, sending).await.ok(),
                None => Some(sending.await),
            }
        };
        let unsent = match sent {
            Some(Ok(stream)) => {
                return Ok(Sent {
                    stream,
                    kept: (requests, closing),
                });
            }
            Some(Err(error)) => Unsent::Failed {
                draining: matches!(error, StreamError::RemoteClosing),
                error: error.to_string(),
            },
            None => Unsent::Late,
        };
        Err(unsent.error(
            opened.load(Ordering::Acquire),
            self.connection.close_reason(),
        ))
    }
}

/// How an opening failed to go out whole.
enum Unsent {
    /// Its deadline came first.
    Late,
    /// h3 failed it, `draining` as the server's GOAWAY had come.
    Failed { error: String, draining: bool },
}

impl Unsent {
    /// The opening's failure: before its request stream `opened`, it never
    /// went out, through `closed` if the connection closed. After, it may
    /// have.
    fn error(self, opened: bool, closed: Option<ConnectionError>) -> OpenError {
        match (self, opened) {
            (Self::Late, false) => Unanswered::TimedOut.into(),
            (Self::Late, true) => OpenError::lost(STILL_SENDING),
            (Self::Failed { draining: true, .. }, false) => Unanswered::Draining.into(),
            (Self::Failed { error, .. }, false) => closed
                .map_or_else(|| Unanswered::NoStream(error), Unanswered::Connection)
                .into(),
            (Self::Failed { error, .. }, true) => OpenError::Lost(error),
        }
    }
}

impl Sent {
    /// The WebSocket the opening opened, decided on the first final answer
    /// alone, past any informational one.
    pub async fn answer(self) -> Result<Opened, OpenError> {
        let Self { mut stream, kept } = self;
        let response = loop {
            let response = stream.recv_response().await.map_err(OpenError::lost)?;
            if !response.status().is_informational() {
                break response;
            }
        };
        let status = response.status();
        if !status.is_success() {
            let refusal = Box::pin(async move {
                let _kept = kept;
                refusal(&mut stream).await
            });
            return Err(OpenError::Refused {
                status: status.as_u16(),
                refusal: Refusal(refusal),
            });
        }
        let (send, receive) = stream.split();
        Ok(Opened {
            headers: response.into_parts().0.headers,
            socket: carried(send, receive, kept),
        })
    }
}

/// The WebSocket `opening` opens over `connection`, a connection of its own,
/// on a [`Session`] bounded by `limit`. The connection closes once the
/// socket ended, or as the opening fails.
pub async fn open_websocket(
    connection: Connection,
    opening: Request<()>,
    limit: u64,
) -> Result<Opened, OpenError> {
    let closing = Closing(connection.clone());
    let session = Session::new(connection, limit).await?;
    session
        .send_keeping(opening, Some(closing), None)
        .await?
        .answer()
        .await
}

/// What a request sent over a QUIC connection of its own came to.
#[derive(Debug)]
pub enum Gathered {
    /// No QUIC connection reached the server.
    Unreached(Unanswered),
    /// A QUIC connection reached the server at `at`, which took the
    /// request with a successful answer unless `answer` says otherwise.
    Reached {
        at: SocketAddr,
        answer: Result<(), OpenError>,
    },
}

/// Sends `request` to `host` at one of `addresses` over a QUIC connection
/// of its own from `endpoint` with `config`, so the server sees it arrive
/// from the address the endpoint's socket sends to those addresses from,
/// then closes the connection, once answered or once `within` passed. The
/// server's SETTINGS must enable extended CONNECT, as a connect host's do.
pub async fn gather(
    endpoint: &Endpoint,
    config: ClientConfig,
    addresses: &[SocketAddr],
    host: &str,
    request: Request<()>,
    within: Duration,
) -> Gathered {
    let deadline = Instant::now() + within;
    let connection =
        match time::timeout_at(deadline, connect(endpoint, config, addresses, host)).await {
            Ok(Ok(connection)) => connection,
            Ok(Err(error)) => return Gathered::Unreached(error),
            Err(_) => return Gathered::Unreached(Unanswered::TimedOut),
        };
    let at = connection.remote_address();
    let answer = time::timeout_at(deadline, async {
        let session = Session::new(connection.clone(), MAX_FIELD_SECTION).await?;
        session.send(request, deadline).await?.answer().await?;
        Ok(())
    })
    .await
    .unwrap_or_else(|_| Err(Unanswered::TimedOut.into()));
    connection.close(H3_NO_ERROR, CLOSED);
    Gathered::Reached {
        at: SocketAddr::new(at.ip().to_canonical(), at.port()),
        answer,
    }
}

/// What the server said as it refused an opening, as much as is kept of it.
async fn refusal<S: RecvStream>(opening: &mut RequestStream<S, Bytes>) -> String {
    let mut said = Vec::new();
    while said.len() < MAX_REFUSAL
        && let Ok(Some(mut chunk)) = opening.recv_data().await
    {
        said.extend_from_slice(&chunk.copy_to_bytes(chunk.remaining()));
    }
    said.truncate(MAX_REFUSAL);
    String::from_utf8_lossy(&said).trim().to_owned()
}

/// Closes a connection once dropped, which the h3 driver otherwise keeps
/// open until it idles out.
struct Closing(Connection);

impl Drop for Closing {
    fn drop(&mut self) {
        self.0.close(H3_NO_ERROR, CLOSED);
    }
}

/// A socket's bytes over a request stream. Dropping it once shut down still
/// sends what it holds and ends the stream, within [`CLOSE_WITHIN`].
/// Dropping it otherwise ends at once whichever direction is held up, so
/// its stream ends however stalled the server is.
pub struct Carried {
    socket: DuplexStream,
    shut_down: bool,
    /// Cancelled once the socket is dropped.
    gone: CancellationToken,
    /// Cancelled once the socket is dropped without being shut down.
    abandoned: CancellationToken,
}

impl Drop for Carried {
    fn drop(&mut self) {
        if !self.shut_down {
            self.abandoned.cancel();
        }
        self.gone.cancel();
    }
}

impl AsyncRead for Carried {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().socket).poll_read(cx, buf)
    }
}

impl AsyncWrite for Carried {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().socket).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().socket).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let carried = self.get_mut();
        ready!(Pin::new(&mut carried.socket).poll_shutdown(cx))?;
        carried.shut_down = true;
        Poll::Ready(Ok(()))
    }
}

/// An opened request stream as a socket's bytes: what the user writes
/// leaves as DATA frames, and the DATA the server sends arrives. Once
/// either side ends, the other gets [`CLOSE_WITHIN`] to end too, and the
/// server as long to acknowledge the last bytes, before `kept` goes. A drop
/// of the socket ends what comes from the server at once, and what goes to
/// it too unless the socket was shut down first.
fn carried<S, R>(
    mut send: RequestStream<S, Bytes>,
    mut receive: RequestStream<R, Bytes>,
    kept: impl Send + 'static,
) -> Carried
where
    S: SendStream<Bytes> + Send + 'static,
    R: RecvStream + Send + 'static,
{
    let (socket, carried) = tokio_io::duplex(SOCKET_BUFFER);
    let (mut from_user, mut to_user) = tokio_io::split(carried);
    let (gone, abandoned) = (CancellationToken::new(), CancellationToken::new());
    let to_server = {
        let abandoned = abandoned.clone();
        async move {
            let mut buffer = vec![0; SOCKET_BUFFER];
            while let Ok(read @ 1..) = from_user.read(&mut buffer).await {
                let sent = tokio::select! {
                    biased;
                    () = abandoned.cancelled() => return,
                    sent = send.send_data(Bytes::copy_from_slice(&buffer[..read])) => sent,
                };
                if sent.is_err() {
                    return;
                }
            }
            tokio::select! {
                biased;
                () = abandoned.cancelled() => {}
                _ = time::timeout(CLOSE_WITHIN, send.finish()) => {}
            }
        }
    };
    let from_server = {
        let gone = gone.clone();
        async move {
            loop {
                let chunk = tokio::select! {
                    chunk = receive.recv_data() => chunk,
                    () = gone.cancelled() => return,
                };
                let Ok(Some(mut chunk)) = chunk else {
                    break;
                };
                if to_user.write_all_buf(&mut chunk).await.is_err() {
                    return;
                }
            }
            let _ = to_user.shutdown().await;
        }
    };
    tokio::spawn(async move {
        let (mut to_server, mut from_server) = (pin!(to_server), pin!(from_server));
        tokio::select! {
            () = &mut to_server => {
                let _ = time::timeout(CLOSE_WITHIN, from_server).await;
            }
            () = &mut from_server => {
                let _ = time::timeout(CLOSE_WITHIN, to_server).await;
            }
        }
        drop(kept);
    });
    Carried {
        socket,
        shut_down: false,
        gone,
        abandoned,
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

    use test_case::test_case;

    use super::{OpenError, Unanswered, Unsent, interleaved};

    const PORT: u16 = 443;
    const REMOTE_CLOSING: &str = "Remote is closing the connection";

    fn four(last: u8) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, last)), PORT)
    }

    fn six(last: u16) -> SocketAddr {
        SocketAddr::new(
            IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, last)),
            PORT,
        )
    }

    #[test_case(&[four(1), four(2), six(1), six(2)], &[six(1), four(1), six(2), four(2)] ; "ipv6_first")]
    #[test_case(&[six(1), six(2), six(3), four(1)], &[six(1), four(1), six(2), six(3)] ; "more_ipv6")]
    #[test_case(&[four(1), four(2), six(1)], &[six(1), four(1), four(2)] ; "more_ipv4")]
    #[test_case(&[four(2), four(1)], &[four(2), four(1)] ; "one_family_in_its_order")]
    #[test_case(&[], &[] ; "none")]
    fn addresses_are_dialed_with_the_families_taking_turns(
        resolved: &[SocketAddr],
        dialed: &[SocketAddr],
    ) {
        assert_eq!(interleaved(resolved), dialed);
    }

    /// The server's GOAWAY leaves an opening for a new session only while
    /// its request stream had not opened, as it may have gone out after.
    #[test_case(false, true ; "before_its_stream_opened")]
    #[test_case(true, false ; "after_its_stream_opened")]
    fn an_opening_a_goaway_failed_goes_again_only_if_unsent(opened: bool, again: bool) {
        let unsent = Unsent::Failed {
            error: REMOTE_CLOSING.to_owned(),
            draining: true,
        };

        let error = unsent.error(opened, None);

        assert_eq!(
            matches!(error, OpenError::Unanswered(Unanswered::Draining)),
            again
        );
        assert_eq!(matches!(error, OpenError::Lost(_)), !again);
    }
}
