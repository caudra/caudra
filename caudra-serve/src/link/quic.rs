//! Links to connect addresses over QUIC: a WebSocket opened with an HTTP/3
//! extended `CONNECT` (RFC 9220) at the hub's link path, raced against the
//! WebSocket over TCP as Happy Eyeballs races addresses (RFC 8305). The
//! same Noise handshake runs inside either, so the TLS of both takes any
//! certificate.

use std::collections::HashMap;
use std::fmt::Display;
use std::future;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use caudra_link::transport::{Frames, WebSocketTransport, connect_tls};
use caudra_link::{AddressKind, CloseCode, HubAddress, LinkError};
use caudra_proxy::ProxyRoute;
use h3::client::RequestStream;
use h3::ext::Protocol;
use h3::quic::{RecvStream, SendStream};
use http::header::SEC_WEBSOCKET_VERSION;
use http::{Method, Request, Uri};
use hyper::body::{Buf, Bytes};
use quinn::crypto::rustls::QuicClientConfig;
use quinn::{ClientConfig, Connection, Endpoint};
use tokio::io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};
#[cfg(not(test))]
use tokio::net::lookup_host;
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::MAX_H2_HEADER_LIST_BYTES;
use crate::connect::route_intercept;
use crate::http3::{ClientConnection, H3_ALPN, H3_NO_ERROR, client_transport};
use crate::websocket::WEBSOCKET_VERSION;

/// How long QUIC dials alone before TCP joins the race.
const HEAD_START: Duration = Duration::from_millis(250);
/// How long a dial over QUIC whose QUIC handshake has not completed gets
/// once the hub refused the race's other dial, before the refusal is the
/// race's answer: UDP to the hub is likely dropped, and a QUIC handshake
/// takes about one round trip. A dial over TCP, or over QUIC past its QUIC
/// handshake, keeps all the time the race has left.
const REFUSAL_GRACE: Duration = Duration::from_millis(1500);
/// How long TCP leads an address with QUIC's head start after a handshake
/// over QUIC there failed.
const QUIC_BROKEN_FOR: Duration = Duration::from_secs(5 * 60);
/// The longest spell of QUIC kept behind, however often it failed.
const QUIC_BROKEN_AT_MOST: Duration = Duration::from_secs(6 * 60 * 60);
const SECURE_WEBSOCKET: &str = "wss";
const HTTPS: &str = "https";
/// What a socket holds between its stream and its link.
const SOCKET_BUFFER: usize = 64 * 1024;
/// The most of a refusal's body kept to tell.
const MAX_REFUSAL: usize = 16 * 1024;
/// The longest frame other than DATA, and the largest field section, a
/// node reads from a hub: what the hub reads from its clients.
const MAX_FIELD_SECTION: u64 = MAX_H2_HEADER_LIST_BYTES as u64;
/// How long the other direction of a socket gets to end once one did, and
/// the hub to acknowledge the last bytes sent, before its connection closes.
const CLOSE_WITHIN: Duration = Duration::from_secs(1);
const CLOSED: &[u8] = b"";
/// How long a node that is about to drop its runtime waits for its QUIC
/// connections to close: the [`CLOSE_WITHIN`] each direction of a socket
/// gets, and the drain of the close.
const WIND_DOWN_WITHIN: Duration = Duration::from_secs(3);
const NO_EXTENDED_CONNECT: &str = "the hub's HTTP/3 SETTINGS do not enable extended CONNECT";

/// The client configuration every QUIC dial shares, so a later one resumes
/// the TLS session of an earlier one. Never with 0-RTT.
static CLIENT: LazyLock<Option<ClientConfig>> = LazyLock::new(|| {
    let mut tls = connect_tls().ok()?;
    tls.alpn_protocols = vec![H3_ALPN.to_vec()];
    let crypto = QuicClientConfig::try_from(tls).ok()?;
    let mut config = ClientConfig::new(Arc::new(crypto));
    config.transport_config(Arc::new(client_transport()));
    Some(config)
});

/// What carries a link to a hub.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkTransport {
    Quic,
    Tcp,
}

impl LinkTransport {
    pub fn label(self) -> &'static str {
        match self {
            Self::Quic => "QUIC",
            Self::Tcp => "TCP",
        }
    }
}

/// A link socket a race dialed, what carries it if to a connect address,
/// and the endpoint its QUIC connection sends from.
pub(super) struct Dialed {
    pub(super) frames: Frames,
    pub(super) transport: Option<LinkTransport>,
    pub(super) endpoint: Option<Endpoint>,
}

/// Which transport the next dial to a connect address starts with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lead {
    /// QUIC, and TCP once QUIC had its head start or failed.
    Quic,
    /// TCP, which carried the last proven link, and QUIC with it.
    Tcp,
    /// TCP, with the head start QUIC otherwise gets: a handshake over QUIC
    /// to the address failed not long ago, so QUIC joins only if TCP is
    /// slow.
    TcpAhead,
    /// The transport alone, with all of the try's time to open and prove
    /// the link, and nothing to fall back to: the try QUIC has alone never
    /// dials TCP again after a handshake over QUIC fails. As [`alone_after`]
    /// says, after a raced try that proved no link, the next try dials QUIC
    /// alone and the one after TCP alone, so each transport gets a whole
    /// try within three. Then the two race again.
    Alone(LinkTransport),
}

/// Which cycle of tries alone a try to a connect address takes its turn in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cycle {
    /// The address's own, which every try the node's links make there
    /// shares and advances.
    Shared,
    /// A pairing's own: the try dials the transport it holds alone, if
    /// any, else races as the address's last proven link and spell say,
    /// and leaves the address's cycle as it is.
    Pairing(Option<LinkTransport>),
}

/// What a try dialed, and whether a handshake over it, if over QUIC, gets
/// all the time the try has left with no TCP to fall back to: the try
/// dialed QUIC alone, or TCP failed in the race.
pub(super) struct Raced<T> {
    pub(super) dialed: T,
    pub(super) quic_whole: bool,
}

/// Which transport each connect address leads with, kept in memory, and
/// how long the transport that leads dials alone.
pub(super) struct Races {
    routes: Mutex<HashMap<String, Route>>,
    head_start: Duration,
}

/// What a connect address's last proven link and failed handshakes over
/// QUIC said.
#[derive(Clone, Copy, Default)]
struct Route {
    /// [`Lead::Quic`] or [`Lead::Tcp`]: what carried the last proven link.
    proven: Option<Lead>,
    /// Since a handshake over QUIC failed there and TCP carried the link
    /// instead, as long as no link over QUIC is proven.
    quic_broken: Option<Broken>,
    /// The transport the next try in the address's own [`Cycle`] dials
    /// alone, as [`Lead::Alone`] says. [`Races::race_for`] reads it and
    /// writes the next as each such try starts, as [`alone_after`] says, so
    /// it stands only once that try proved no link. Concurrent tries take
    /// successive turns: the cycle holds per address across try starts,
    /// not per caller. A linked try clears it through [`Races::remember`]
    /// or [`Races::fell_back_to_tcp`]. A pairing's tries never read or
    /// write it.
    alone_next: Option<LinkTransport>,
}

/// A spell of QUIC kept behind TCP at an address, as a browser marks an
/// alternative service broken.
#[derive(Clone, Copy)]
struct Broken {
    until: Instant,
    /// How long the spell lasts, which the next one doubles.
    lasts: Duration,
}

impl Route {
    fn lead(&self, now: Instant) -> Option<Lead> {
        self.alone_next.map(Lead::Alone).or(self.raced(now))
    }

    /// How a raced try leads, as the spell and the last proven link say.
    fn raced(&self, now: Instant) -> Option<Lead> {
        match self.quic_broken {
            Some(broken) if now < broken.until => Some(Lead::TcpAhead),
            _ => self.proven,
        }
    }
}

/// The transport the try after one that dialed `alone`, or raced if none,
/// dials alone should it prove no link: QUIC after a raced try, TCP after
/// the one QUIC had alone, and none after the one TCP had alone, so the try
/// after that races.
pub(super) fn alone_after(alone: Option<LinkTransport>) -> Option<LinkTransport> {
    match alone {
        None => Some(LinkTransport::Quic),
        Some(LinkTransport::Quic) => Some(LinkTransport::Tcp),
        Some(LinkTransport::Tcp) => None,
    }
}

impl Default for Races {
    fn default() -> Self {
        Self::with_head_start(HEAD_START)
    }
}

impl Races {
    pub(super) fn with_head_start(head_start: Duration) -> Self {
        Self {
            routes: Mutex::default(),
            head_start,
        }
    }

    /// Dials `address`: a connect address that no HTTP proxy carries over
    /// QUIC raced against TCP as its [`Lead`] in `cycle` says, until a
    /// refusal is all it has to tell at `until`, any other over TCP.
    pub(super) async fn dial(
        &self,
        address: &HubAddress,
        cycle: Cycle,
        until: Instant,
    ) -> Result<Raced<Dialed>, LinkError> {
        let url = Url::parse(&address.url).map_err(|_| LinkError::Invitation)?;
        let connect = address.kind == AddressKind::Connect;
        let tcp = async {
            Ok(Dialed {
                frames: WebSocketTransport.dial_address(&url, &address.kind).await?,
                transport: connect.then_some(LinkTransport::Tcp),
                endpoint: None,
            })
        };
        if !races(&url, &address.kind) {
            return Ok(Raced {
                dialed: tcp.await?,
                quic_whole: false,
            });
        }
        let handshake = QuicHandshake::default();
        let quic = async {
            let (frames, endpoint) = dial(&url, &handshake).await?;
            Ok(Dialed {
                frames,
                transport: Some(LinkTransport::Quic),
                endpoint: Some(endpoint),
            })
        };
        // On the heap: inline, both dials overflow a worker's stack in debug builds.
        Box::pin(self.race_for(&address.url, cycle, tcp, quic, handshake.clone(), until)).await
    }

    /// What `tcp` or `quic`, whose QUIC handshake `handshake` tells, dials
    /// to connect address `url`, raced as the address's [`Lead`] in `cycle`
    /// says, until `until`, or as [`Lead::Alone`] says, alone.
    pub(super) async fn race_for<T>(
        &self,
        url: &str,
        cycle: Cycle,
        tcp: impl Future<Output = Result<T, LinkError>>,
        quic: impl Future<Output = Result<T, LinkError>>,
        handshake: QuicHandshake,
        until: Instant,
    ) -> Result<Raced<T>, LinkError> {
        let lead = self.lead_for(url, cycle);
        let tcp_failed = AtomicBool::new(false);
        let tcp = Leg::new(async {
            let dialed = tcp.await;
            tcp_failed.store(dialed.is_err(), Ordering::Relaxed);
            dialed
        });
        let quic = Leg::over_quic(quic, handshake);
        let dialed = match lead {
            Some(Lead::Alone(LinkTransport::Quic)) => quic.dial.await,
            Some(Lead::Alone(LinkTransport::Tcp)) => tcp.dial.await,
            Some(Lead::Tcp) => race(tcp, quic, Duration::ZERO, until).await,
            Some(Lead::TcpAhead) => race(tcp, quic, self.head_start, until).await,
            Some(Lead::Quic) | None => race(quic, tcp, self.head_start, until).await,
        }?;
        Ok(Raced {
            dialed,
            quic_whole: lead == Some(Lead::Alone(LinkTransport::Quic))
                || tcp_failed.load(Ordering::Relaxed),
        })
    }

    /// How a try to `url` that takes its turn in `cycle` leads, as it
    /// starts. A try in the address's own cycle advances it.
    fn lead_for(&self, url: &str, cycle: Cycle) -> Option<Lead> {
        let mut routes = self.routes();
        let now = Instant::now();
        match cycle {
            Cycle::Shared => {
                let route = routes.entry(url.to_owned()).or_default();
                let lead = route.lead(now);
                route.alone_next = alone_after(route.alone_next);
                lead
            }
            Cycle::Pairing(alone) => alone
                .map(Lead::Alone)
                .or_else(|| routes.get(url).and_then(|route| route.raced(now))),
        }
    }

    /// Dials `address` over TCP only.
    pub(super) async fn dial_tcp(address: &HubAddress) -> Result<Frames, LinkError> {
        let url = Url::parse(&address.url).map_err(|_| LinkError::Invitation)?;
        WebSocketTransport.dial_address(&url, &address.kind).await
    }

    #[cfg(test)]
    pub(super) fn lead(&self, url: &str) -> Option<Lead> {
        self.routes()
            .get(url)
            .and_then(|route| route.lead(Instant::now()))
    }

    fn routes(&self) -> MutexGuard<'_, HashMap<String, Route>> {
        self.routes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes that `transport` carried a proven link to `url`, which ends the
    /// tries alone there. A link over QUIC ends any spell QUIC was kept
    /// behind there, and one over TCP leaves it to run out.
    pub(super) fn remember(&self, url: &str, transport: LinkTransport) {
        let proven = match transport {
            LinkTransport::Quic => Lead::Quic,
            LinkTransport::Tcp => Lead::Tcp,
        };
        let mut routes = self.routes();
        let route = routes.entry(url.to_owned()).or_default();
        route.proven = Some(proven);
        route.alone_next = None;
        if transport == LinkTransport::Quic {
            route.quic_broken = None;
        }
    }

    /// Notes that TCP carried a proven link to `url` after a handshake over
    /// QUIC there failed or stalled, so TCP leads there with QUIC's head
    /// start for [`QUIC_BROKEN_FOR`], twice as long as the last spell if
    /// QUIC failed again since, up to [`QUIC_BROKEN_AT_MOST`]. Then the two
    /// race fairly again. Ends the tries alone there.
    pub(super) fn fell_back_to_tcp(&self, url: &str) {
        let mut routes = self.routes();
        let route = routes.entry(url.to_owned()).or_default();
        let lasts = route.quic_broken.map_or(QUIC_BROKEN_FOR, |broken| {
            (broken.lasts * 2).min(QUIC_BROKEN_AT_MOST)
        });
        route.proven = Some(Lead::Tcp);
        route.alone_next = None;
        route.quic_broken = Some(Broken {
            until: Instant::now() + lasts,
            lasts,
        });
    }
}

/// Whether a dial to `url`, an address of `kind`, races QUIC against TCP:
/// only a connect address that no HTTP proxy carries does. A proxy carries
/// only TCP, so QUIC would bypass it.
pub(super) fn races(url: &Url, kind: &AddressKind) -> bool {
    races_by(url, kind, caudra_config::proxy_route)
}

/// [`races`], with the proxy `route` picks for an HTTPS URL.
fn races_by(url: &Url, kind: &AddressKind, route: impl FnOnce(&Url) -> ProxyRoute) -> bool {
    *kind == AddressKind::Connect && !proxied_by(url, route)
}

/// Whether an HTTP proxy, the one `route` picks for an HTTPS URL, carries
/// what Caudra sends to `url`.
fn proxied_by(url: &Url, route: impl FnOnce(&Url) -> ProxyRoute) -> bool {
    let mut https = url.clone();
    https.set_scheme(HTTPS).is_err()
        || https
            .as_str()
            .parse::<Uri>()
            .is_ok_and(|destination| route_intercept(&destination, &route(&https)).is_some())
}

/// Told once the QUIC handshake of a dial over QUIC completed, before its
/// request opened anything: from then on the hub's UDP arrives.
#[derive(Clone, Default)]
pub(super) struct QuicHandshake(CancellationToken);

impl QuicHandshake {
    fn complete(&self) {
        self.0.cancel();
    }

    fn is_complete(&self) -> bool {
        self.0.is_cancelled()
    }
}

/// Resolves once `handshake` completed, and never without one.
async fn completed(handshake: Option<&QuicHandshake>) {
    match handshake {
        Some(handshake) => handshake.0.cancelled().await,
        None => future::pending().await,
    }
}

/// One dial of a [`race`], and for a dial over QUIC, its [`QuicHandshake`].
struct Leg<F> {
    dial: F,
    quic: Option<QuicHandshake>,
}

impl<F> Leg<F> {
    fn new(dial: F) -> Self {
        Self { dial, quic: None }
    }

    fn over_quic(dial: F, handshake: QuicHandshake) -> Self {
        Self {
            dial,
            quic: Some(handshake),
        }
    }
}

/// What `first` dials, or `second`, which starts once `head_start` has
/// passed or `first` failed, whichever connects first. The other is
/// dropped, which closes what it opened. A hub that refused one, as a hub
/// path that refuses only HTTP/3 does, leaves the other until `until` to
/// connect, or [`REFUSAL_GRACE`] while it is a dial over QUIC short of its
/// QUIC handshake, before the refusal is the answer. When both fail, the
/// more telling of their errors.
async fn race<T>(
    first: Leg<impl Future<Output = Result<T, LinkError>>>,
    second: Leg<impl Future<Output = Result<T, LinkError>>>,
    head_start: Duration,
    until: Instant,
) -> Result<T, LinkError> {
    let (first_quic, second_quic) = (first.quic, second.quic);
    let (mut first, mut second) = (pin!(first.dial), pin!(second.dial));
    let mut second_due = pin!(time::sleep(head_start));
    let mut refusal_told = pin!(time::sleep_until(until));
    let (mut second_started, mut first_done, mut second_done) = (false, false, false);
    let mut failed = None;
    loop {
        let refused = matches!(failed, Some(LinkError::Refused { .. }));
        let left = if first_done {
            &second_quic
        } else {
            &first_quic
        };
        let graced = left.as_ref().filter(|left| refused && !left.is_complete());
        if refused && graced.is_none() {
            refusal_told.as_mut().reset(until);
        }
        let finished = tokio::select! {
            biased;
            dialed = &mut first, if !first_done => {
                first_done = true;
                dialed
            }
            dialed = &mut second, if !second_done && (second_started || first_done) => {
                second_done = true;
                dialed
            }
            () = &mut second_due, if !second_started => {
                second_started = true;
                continue;
            }
            () = completed(graced), if graced.is_some() => continue,
            () = &mut refusal_told, if refused => {
                return Err(failed.unwrap_or(LinkError::Closed(CloseCode::LinkLost)));
            }
        };
        let error = match (finished, failed.take()) {
            (Ok(dialed), _) => return Ok(dialed),
            (Err(error), Some(earlier)) => telling(earlier, error),
            (Err(error), None) => error,
        };
        if first_done && second_done {
            return Err(error);
        }
        if matches!(error, LinkError::Refused { .. }) {
            refusal_told
                .as_mut()
                .reset(until.min(Instant::now() + REFUSAL_GRACE));
        }
        failed = Some(error);
    }
}

/// Of two ways a try failed, `later` unless it says no more than that a
/// dial did not connect and `earlier` does.
pub(super) fn telling(earlier: LinkError, later: LinkError) -> LinkError {
    if vague(&later) && !vague(&earlier) {
        earlier
    } else {
        later
    }
}

/// Whether `error` says no more than that a dial did not connect.
fn vague(error: &LinkError) -> bool {
    matches!(
        error,
        LinkError::Closed(CloseCode::LinkLost) | LinkError::Timeout
    )
}

/// A link socket to the hub at connect address `url`, over a QUIC
/// connection of its own, and the endpoint that connection sends from.
/// Tells `handshake` once the connection's QUIC handshake completed.
pub(super) async fn dial(
    url: &Url,
    handshake: &QuicHandshake,
) -> Result<(Frames, Endpoint), LinkError> {
    let (socket, endpoint) = open(url, handshake).await?;
    Ok((WebSocketTransport.opened(socket).await, endpoint))
}

/// Waits, at most [`WIND_DOWN_WITHIN`], until each connection `endpoint`
/// sends from closed and its close went out, so a runtime about to go does
/// not drop the close and leave the hub to idle the connection out.
pub(super) async fn wind_down(endpoint: Endpoint) {
    let _ = time::timeout(WIND_DOWN_WITHIN, endpoint.wait_idle()).await;
}

/// The bytes of a WebSocket that a hub at connect address `url` opened
/// once its SETTINGS enabled extended CONNECT, telling `handshake` once the
/// QUIC handshake completed.
async fn open(url: &Url, handshake: &QuicHandshake) -> Result<(Carried, Endpoint), LinkError> {
    if url.scheme() != SECURE_WEBSOCKET || url.fragment().is_some() {
        return Err(LinkError::Invitation);
    }
    let host = url.host_str().ok_or(LinkError::Invitation)?;
    let config = CLIENT.clone().ok_or(LinkError::Authentication)?;
    let (endpoint, connection) = connect(config, &resolve(url, host).await?, host).await?;
    handshake.complete();
    let closing = Closing(connection.clone());
    let (client, heard) = ClientConnection::new(connection, MAX_FIELD_SECTION);
    let (mut driver, mut requests) = h3::client::builder()
        .max_field_section_size(MAX_FIELD_SECTION)
        .enable_extended_connect(true)
        .build(client)
        .await
        .map_err(lost)?;
    tokio::spawn(async move { driver.wait_idle().await });
    if !heard.await.unwrap_or(false) {
        return Err(lost(NO_EXTENDED_CONNECT));
    }
    let mut opening = requests
        .send_request(websocket_opening(url)?)
        .await
        .map_err(lost)?;
    let response = opening.recv_response().await.map_err(lost)?;
    if !response.status().is_success() {
        return Err(LinkError::Refused {
            status: response.status().as_u16(),
            said: refusal(&mut opening).await,
        });
    }
    let (send, receive) = opening.split();
    Ok((carried(send, receive, requests, closing), endpoint))
}

/// A QUIC connection to the first of `addresses` that takes one, tried in
/// the order the TCP dial tries them, and the endpoint it sends from.
async fn connect(
    config: ClientConfig,
    addresses: &[SocketAddr],
    host: &str,
) -> Result<(Endpoint, Connection), LinkError> {
    let mut failed = LinkError::Closed(CloseCode::LinkLost);
    for &at in addresses {
        match connect_to(config.clone(), at, host).await {
            Ok(connected) => return Ok(connected),
            Err(error) => failed = error,
        }
    }
    Err(failed)
}

async fn connect_to(
    config: ClientConfig,
    at: SocketAddr,
    host: &str,
) -> Result<(Endpoint, Connection), LinkError> {
    let unspecified = match at {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let endpoint = Endpoint::client(SocketAddr::new(unspecified, 0)).map_err(lost)?;
    let connection = endpoint
        .connect_with(config, at, host)
        .map_err(lost)?
        .await
        .map_err(lost)?;
    Ok((endpoint, connection))
}

fn lost(error: impl Display) -> LinkError {
    tracing::debug!(%error, "a QUIC dial to a hub failed");
    LinkError::Closed(CloseCode::LinkLost)
}

#[cfg(not(test))]
async fn resolve(url: &Url, host: &str) -> Result<Vec<SocketAddr>, LinkError> {
    let port = url.port_or_known_default().ok_or(LinkError::Invitation)?;
    Ok(lookup_host((host, port)).await.map_err(lost)?.collect())
}

/// Tests dial names no DNS knows, so only where a test made them reach.
#[cfg(test)]
async fn resolve(_url: &Url, host: &str) -> Result<Vec<SocketAddr>, LinkError> {
    Ok(testing::resolved(host))
}

fn websocket_opening(url: &Url) -> Result<Request<()>, LinkError> {
    let mut target = url.clone();
    target
        .set_scheme(HTTPS)
        .map_err(|()| LinkError::Invitation)?;
    Request::builder()
        .method(Method::CONNECT)
        .uri(target.as_str())
        .header(SEC_WEBSOCKET_VERSION, WEBSOCKET_VERSION)
        .extension(Protocol::WEBSOCKET)
        .body(())
        .map_err(|_| LinkError::Invitation)
}

/// What the hub said as it refused an opening, as much as is kept of it.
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

/// A link's socket over a request stream. Dropping it once shut down still
/// sends what it holds and ends the stream, within [`CLOSE_WITHIN`].
/// Dropping it otherwise ends at once whichever direction is held up, so
/// its connection closes however stalled the hub is.
struct Carried {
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

/// An opened request stream as a socket's bytes: what the link writes
/// leaves as DATA frames, and the DATA the hub sends arrives. Once either
/// side ends, the other gets [`CLOSE_WITHIN`] to end too, and the hub as
/// long to acknowledge the last bytes, before the connection closes. A drop
/// of the socket ends what comes from the hub at once, and what goes to it
/// too unless the socket was shut down first.
fn carried<S, R>(
    mut send: RequestStream<S, Bytes>,
    mut receive: RequestStream<R, Bytes>,
    requests: impl Send + 'static,
    closing: Closing,
) -> Carried
where
    S: SendStream<Bytes> + Send + 'static,
    R: RecvStream + Send + 'static,
{
    let (socket, carried) = io::duplex(SOCKET_BUFFER);
    let (mut from_link, mut to_link) = io::split(carried);
    let (gone, abandoned) = (CancellationToken::new(), CancellationToken::new());
    let to_hub = {
        let abandoned = abandoned.clone();
        async move {
            let mut buffer = vec![0; SOCKET_BUFFER];
            while let Ok(read @ 1..) = from_link.read(&mut buffer).await {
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
    let from_hub = {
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
                if to_link.write_all_buf(&mut chunk).await.is_err() {
                    return;
                }
            }
            let _ = to_link.shutdown().await;
        }
    };
    tokio::spawn(async move {
        let (mut to_hub, mut from_hub) = (pin!(to_hub), pin!(from_hub));
        tokio::select! {
            () = &mut to_hub => {
                let _ = time::timeout(CLOSE_WITHIN, from_hub).await;
            }
            () = &mut from_hub => {
                let _ = time::timeout(CLOSE_WITHIN, to_hub).await;
            }
        }
        drop((requests, closing));
    });
    Carried {
        socket,
        shut_down: false,
        gone,
        abandoned,
    }
}

/// Where tests make names reach over UDP, and QUIC hubs they script byte
/// by byte.
#[cfg(test)]
pub(super) mod testing {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};

    use quinn::crypto::rustls::QuicServerConfig;
    use quinn::{
        Connection, Endpoint, RecvStream, SendStream, ServerConfig, TransportConfig, VarInt,
    };
    use rcgen::generate_simple_self_signed;
    use rustls::ServerConfig as TlsServerConfig;
    use rustls::pki_types::PrivatePkcs8KeyDer;
    use rustls::version::TLS13;

    use crate::connect::provider;
    use crate::http3::H3_ALPN;

    const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    /// What a scripted hub's streams take ahead of what it read.
    pub(crate) const WINDOW: u32 = 1024 * 1024;
    /// A control stream whose SETTINGS enable extended CONNECT.
    pub(crate) const CONNECT_SETTINGS: &[u8] = &[0x00, 0x04, 0x02, 0x08, 0x01];
    /// A control stream whose SETTINGS leave extended CONNECT off.
    pub(crate) const PLAIN_SETTINGS: &[u8] = &[0x00, 0x04, 0x00];
    /// A response of `:status 200` as a HEADERS frame, its one field from
    /// QPACK's static table (RFC 9204 appendix A).
    pub(crate) const SWITCHED: &[u8] = &[0x01, 0x03, 0x00, 0x00, 0xd9];

    static RESOLVED: Mutex<Vec<(String, Vec<SocketAddr>)>> = Mutex::new(Vec::new());

    /// A QUIC server that every dial to `host` reaches, which a test
    /// scripts byte by byte, whose streams take `window` bytes ahead of
    /// what it read.
    pub(crate) fn scripted_hub(host: &str, window: u32) -> Endpoint {
        let certificate = generate_simple_self_signed(vec![host.to_owned()]).unwrap();
        let mut tls = TlsServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate.cert.der().clone()],
                PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into(),
            )
            .unwrap();
        tls.alpn_protocols = vec![H3_ALPN.to_vec()];
        let mut config =
            ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls).unwrap()));
        let mut transport = TransportConfig::default();
        transport.stream_receive_window(VarInt::from_u32(window));
        config.transport_config(Arc::new(transport));
        let endpoint = Endpoint::server(config, SocketAddr::new(LOOPBACK, 0)).unwrap();
        resolve_udp(host, endpoint.local_addr().unwrap());
        endpoint
    }

    /// The connection a node opened to `hub`, after `control` went out on
    /// the hub's control stream, which stays open.
    pub(crate) async fn accepted(hub: &Endpoint, control: &[u8]) -> (Connection, SendStream) {
        let connection = hub.accept().await.unwrap().await.unwrap();
        let mut stream = connection.open_uni().await.unwrap();
        stream.write_all(control).await.unwrap();
        (connection, stream)
    }

    /// The node's request stream on `connection`, answered with `response`.
    pub(crate) async fn answered(
        connection: &Connection,
        response: &[u8],
    ) -> (SendStream, RecvStream) {
        let (mut send, receive) = connection.accept_bi().await.unwrap();
        send.write_all(response).await.unwrap();
        (send, receive)
    }

    /// Serves every node that dials `hub` `control`, and if it requests a
    /// socket, opens one that no handshake gets through: it ends at once if
    /// `ends`, and otherwise stays open and silent. Counts each dial in
    /// `dialed`.
    pub(crate) async fn hollow(
        hub: Endpoint,
        control: &'static [u8],
        ends: bool,
        dialed: Arc<AtomicUsize>,
    ) {
        let mut held = Vec::new();
        while let Some(incoming) = hub.accept().await {
            dialed.fetch_add(1, Ordering::SeqCst);
            let Ok(connection) = incoming.await else {
                continue;
            };
            let Ok(mut stream) = connection.open_uni().await else {
                continue;
            };
            if stream.write_all(control).await.is_err() {
                continue;
            }
            let Ok((mut send, receive)) = connection.accept_bi().await else {
                continue;
            };
            if send.write_all(SWITCHED).await.is_ok() && (!ends || send.finish().is_ok()) {
                held.push((connection, stream, send, receive));
            }
        }
    }

    /// Makes every QUIC dial to `host` in this process reach `at`.
    pub(crate) fn resolve_udp(host: &str, at: SocketAddr) {
        resolve_udp_to(host, &[at]);
    }

    /// Makes every QUIC dial to `host` in this process try `addresses` in
    /// turn.
    pub(crate) fn resolve_udp_to(host: &str, addresses: &[SocketAddr]) {
        let mut resolved = RESOLVED.lock().unwrap_or_else(PoisonError::into_inner);
        resolved.retain(|(name, _)| !name.eq_ignore_ascii_case(host));
        resolved.push((host.to_owned(), addresses.to_vec()));
    }

    pub(super) fn resolved(host: &str) -> Vec<SocketAddr> {
        RESOLVED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(host))
            .map(|(_, addresses)| addresses.clone())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use std::future;
    use std::io::Cursor;
    use std::mem::discriminant;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::pin::pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use caudra_link::transport::WebSocketTransport;
    use caudra_link::{AddressKind, CloseCode, LinkError};
    use caudra_proxy::ProxyEnv;
    use futures_util::{SinkExt, StreamExt};
    use hyper::body::Bytes;
    use quinn::{ApplicationClose, ConnectionError, Endpoint, RecvStream, VarInt};
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::runtime::Builder;
    use tokio::sync::oneshot;
    use tokio::time::{self, Instant};
    use url::Url;

    use super::testing::{
        CONNECT_SETTINGS, PLAIN_SETTINGS, SWITCHED, WINDOW, accepted, answered, resolve_udp_to,
        scripted_hub,
    };
    use super::{
        CLOSE_WITHIN, Carried, Cycle, HEAD_START, Lead, Leg, LinkTransport, MAX_FIELD_SECTION,
        QUIC_BROKEN_AT_MOST, QUIC_BROKEN_FOR, QuicHandshake, REFUSAL_GRACE, Races, SOCKET_BUFFER,
        completed, open, race, races_by, wind_down,
    };
    use crate::http3::H3_NO_ERROR;

    const QUICK: Duration = Duration::from_millis(10);
    const SLOW: Duration = Duration::from_secs(1);
    const UNREACHED: Duration = Duration::from_secs(3600);
    const TICK: Duration = Duration::from_millis(1);
    /// How long a test waits on loopback QUIC before it fails.
    const WAIT: Duration = Duration::from_secs(20);
    const FIRST: &str = "first";
    const SECOND: &str = "second";
    const FORBIDDEN: u16 = 403;
    const CONNECT_ADDRESS: &str = "wss://quiet-otter.eu.d.caudra.net/api/link";
    const CONNECT_HOST: &str = "quiet-otter.eu.d.caudra.net";
    const PROXY: &str = "http://127.0.0.1:3128";
    const HTTPS_PROXY: &str = "HTTPS_PROXY";
    const NO_PROXY: &str = "NO_PROXY";
    const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    /// What a stalled hub's streams take ahead of what it read: far less
    /// than one read of a socket.
    const STALLED_WINDOW: u32 = 1024;
    /// What a link writes past [`STALLED_WINDOW`], short of what its socket
    /// holds.
    const HELD_BACK: usize = 16 * STALLED_WINDOW as usize;
    /// [`CONNECT_SETTINGS`], then a reserved frame whose length, a
    /// four-byte varint, is past any field section a node reads.
    const SETTINGS_THEN_LONG_FRAME: &[u8] =
        &[0x00, 0x04, 0x02, 0x08, 0x01, 0x21, 0x80, 0x10, 0x00, 0x00];
    const LONG_HEADERS_FRAME: &[u8] = &[0x01, 0x80, 0x10, 0x00, 0x00];
    const HEADERS_FRAME: u8 = 0x01;
    /// The flag of a two-byte varint.
    const TWO_BYTE_VARINT: u16 = 0x4000;
    /// A field section of `:status 200` alone.
    const OK_SECTION: &[u8] = &[0x00, 0x00, 0xd9];
    /// QPACK's static `accept-encoding: gzip, deflate, br` as an indexed
    /// field line: one byte that decodes to more than [`FIELD_OVERHEAD`].
    const INDEXED_STATIC_FIELD: u8 = 0xdf;
    /// What RFC 9204 counts for each field beyond its name and value.
    const FIELD_OVERHEAD: u64 = 32;
    const DATA_FRAME: u64 = 0x0;
    /// Where a varint's first byte holds its length, and the bits of its
    /// value it holds (RFC 9000 section 16).
    const VARINT_LENGTH_SHIFT: u8 = 6;
    const VARINT_FIRST_BITS: u8 = 0x3f;
    const NO_RESPONSE: &[u8] = &[];
    /// H3_EXCESSIVE_LOAD, which closes a connection whose control stream
    /// carried a frame past the limit (RFC 9114 section 8.1).
    const H3_EXCESSIVE_LOAD: VarInt = VarInt::from_u32(0x107);
    const LINK_PATH: &str = "/api/link";
    const MESSAGE_BYTE: u8 = b'm';
    const WROTE_PAST_THE_WINDOW: &str = "the socket took more than the hub let through";
    const DIAL_ENDED: &str = "the dial ended before its QUIC handshake";

    #[test_case(AddressKind::Connect, None, None, true ; "without_a_proxy")]
    #[test_case(AddressKind::Connect, Some(PROXY), None, false ; "through_an_https_proxy")]
    #[test_case(AddressKind::Connect, Some(PROXY), Some(CONNECT_HOST), true ; "bypassing_the_proxy")]
    #[test_case(AddressKind::Direct, None, None, false ; "direct_address")]
    fn an_http_proxy_keeps_a_connect_address_off_quic(
        kind: AddressKind,
        proxy: Option<&str>,
        bypass: Option<&str>,
        raced: bool,
    ) {
        let env = ProxyEnv::from_lookup(|key| match key {
            HTTPS_PROXY => proxy.map(str::to_owned),
            NO_PROXY => bypass.map(str::to_owned),
            _ => None,
        });

        let races = races_by(&Url::parse(CONNECT_ADDRESS).unwrap(), &kind, |https| {
            env.route(https)
        });

        assert_eq!(races, raced);
    }

    /// A dial that answers `answer` after `after`, and tells when it began.
    async fn dial(
        after: Duration,
        answer: Result<&'static str, LinkError>,
        began: oneshot::Sender<Instant>,
    ) -> Result<&'static str, LinkError> {
        let _ = began.send(Instant::now());
        time::sleep(after).await;
        answer
    }

    fn lost() -> LinkError {
        LinkError::Closed(CloseCode::LinkLost)
    }

    /// A deadline no race in these tests reaches.
    fn far() -> Instant {
        Instant::now() + UNREACHED
    }

    fn unauthenticated() -> LinkError {
        LinkError::Authentication
    }

    fn refused() -> LinkError {
        LinkError::Refused {
            status: FORBIDDEN,
            said: String::new(),
        }
    }

    #[test_case(QUICK, true, SLOW, true, Some(FIRST), None ; "first_connects_within_its_head_start")]
    #[test_case(SLOW, true, QUICK, true, Some(SECOND), Some(HEAD_START) ; "second_joins_after_the_head_start")]
    #[test_case(QUICK, false, SLOW, true, Some(SECOND), Some(QUICK) ; "second_starts_once_first_fails")]
    #[test_case(SLOW, true, QUICK, false, Some(FIRST), Some(HEAD_START) ; "first_still_wins_after_second_fails")]
    #[test_case(QUICK, false, QUICK, false, None, Some(QUICK) ; "both_fail")]
    #[tokio::test(start_paused = true)]
    async fn the_first_dial_to_connect_wins(
        first_after: Duration,
        first_connects: bool,
        second_after: Duration,
        second_connects: bool,
        winner: Option<&str>,
        second_began: Option<Duration>,
    ) {
        let started = Instant::now();
        let (first_began, _) = oneshot::channel();
        let (began, second_begins) = oneshot::channel();
        let answer = |connects, name| if connects { Ok(name) } else { Err(lost()) };

        let raced = race(
            Leg::new(dial(
                first_after,
                answer(first_connects, FIRST),
                first_began,
            )),
            Leg::new(dial(second_after, answer(second_connects, SECOND), began)),
            HEAD_START,
            far(),
        )
        .await;

        assert_eq!(raced.ok(), winner);
        let began = second_begins.await.ok().map(|at| at - started);
        assert_eq!(began, second_began);
    }

    #[tokio::test(start_paused = true)]
    async fn without_a_head_start_both_dial_at_once() {
        let started = Instant::now();
        let (first_began, _) = oneshot::channel();
        let (began, second_begins) = oneshot::channel();

        let raced = race(
            Leg::new(dial(SLOW, Ok(FIRST), first_began)),
            Leg::new(dial(QUICK, Ok(SECOND), began)),
            Duration::ZERO,
            far(),
        )
        .await;

        assert_eq!(raced.ok(), Some(SECOND));
        assert_eq!(second_begins.await.unwrap(), started);
    }

    #[tokio::test(start_paused = true)]
    async fn the_loser_is_dropped() {
        let (dropped, heard) = oneshot::channel::<()>();
        let (first_began, _) = oneshot::channel();

        let raced = race(
            Leg::new(dial(QUICK, Ok(FIRST), first_began)),
            Leg::new(async move {
                let _held = dropped;
                future::pending::<Result<&str, LinkError>>().await
            }),
            Duration::ZERO,
            far(),
        )
        .await;

        assert_eq!(raced.ok(), Some(FIRST));
        assert!(heard.await.is_err());
    }

    /// A hub path that refused one dial, as one that refuses only HTTP/3
    /// does, leaves the other to connect. A refused first dial starts the
    /// second at once, without waiting out its head start.
    #[test_case(true, QUICK, SLOW, Some(SECOND), QUICK ; "first_refused_second_starts_at_once_and_wins")]
    #[test_case(false, SLOW, QUICK, Some(FIRST), HEAD_START ; "second_refused_first_still_wins")]
    #[tokio::test(start_paused = true)]
    async fn after_a_refusal_the_other_dial_can_still_win(
        first_refused: bool,
        first_after: Duration,
        second_after: Duration,
        winner: Option<&str>,
        second_began: Duration,
    ) {
        let started = Instant::now();
        let (first_began, _) = oneshot::channel();
        let (began, second_begins) = oneshot::channel();
        let answer = |refused_here, name| {
            if refused_here {
                Err(refused())
            } else {
                Ok(name)
            }
        };

        let raced = race(
            Leg::new(dial(first_after, answer(first_refused, FIRST), first_began)),
            Leg::new(dial(second_after, answer(!first_refused, SECOND), began)),
            HEAD_START,
            far(),
        )
        .await;

        assert_eq!(raced.ok(), winner);
        assert_eq!(second_begins.await.unwrap() - started, second_began);
    }

    /// Of two failed dials, the one that says more than that it did not
    /// connect, a refusal among them, tells why the race failed, whichever
    /// failed last.
    #[test_case(refused, QUICK, SLOW ; "refusal_first")]
    #[test_case(refused, SLOW, QUICK ; "refusal_last")]
    #[test_case(unauthenticated, QUICK, SLOW ; "authentication_first")]
    #[test_case(unauthenticated, SLOW, QUICK ; "authentication_last")]
    #[tokio::test(start_paused = true)]
    async fn when_both_dials_fail_the_telling_error_is_kept(
        telling: fn() -> LinkError,
        telling_after: Duration,
        lost_after: Duration,
    ) {
        let (first_began, _) = oneshot::channel();
        let (second_began, _) = oneshot::channel();

        let raced = race(
            Leg::new(dial(telling_after, Err(telling()), first_began)),
            Leg::new(dial(lost_after, Err(lost()), second_began)),
            Duration::ZERO,
            far(),
        )
        .await;

        assert_eq!(discriminant(&raced.unwrap_err()), discriminant(&telling()));
    }

    /// After a handshake over QUIC fails and TCP carries the link instead,
    /// TCP leads with QUIC's head start for a spell, twice as long with each
    /// such fallback since QUIC was last proven, up to a cap. Then the two
    /// race again.
    #[test_case(1, QUIC_BROKEN_FOR ; "first_failure")]
    #[test_case(2, QUIC_BROKEN_FOR * 2 ; "second_failure_doubles")]
    #[test_case(3, QUIC_BROKEN_FOR * 4 ; "third_failure_doubles_again")]
    #[test_case(8, QUIC_BROKEN_AT_MOST ; "capped")]
    #[tokio::test(start_paused = true)]
    async fn after_quic_fails_tcp_leads_for_a_spell_that_doubles_with_each_failure(
        failures: u32,
        spell: Duration,
    ) {
        let races = Races::default();
        for _ in 0..failures {
            races.fell_back_to_tcp(CONNECT_ADDRESS);
        }

        time::advance(spell - TICK).await;
        assert_eq!(races.lead(CONNECT_ADDRESS), Some(Lead::TcpAhead));
        time::advance(TICK).await;
        assert_eq!(races.lead(CONNECT_ADDRESS), Some(Lead::Tcp));
    }

    /// A link over QUIC ends the spell QUIC was kept behind, and the next
    /// failure starts the spells over at their shortest.
    #[tokio::test(start_paused = true)]
    async fn a_link_over_quic_ends_the_spell_and_its_doubling() {
        let races = Races::default();
        races.fell_back_to_tcp(CONNECT_ADDRESS);
        races.fell_back_to_tcp(CONNECT_ADDRESS);

        races.remember(CONNECT_ADDRESS, LinkTransport::Quic);
        let proven = races.lead(CONNECT_ADDRESS);
        races.fell_back_to_tcp(CONNECT_ADDRESS);
        time::advance(QUIC_BROKEN_FOR).await;

        assert_eq!(proven, Some(Lead::Quic));
        assert_eq!(races.lead(CONNECT_ADDRESS), Some(Lead::Tcp));
    }

    /// A dial over QUIC that tells its QUIC handshake complete `handshook`
    /// into the test, if ever, and answers `answer` `answered` into it, if
    /// ever.
    async fn over_quic(
        handshake: QuicHandshake,
        started: Instant,
        handshook: Option<Duration>,
        answered: Option<Duration>,
        answer: Result<&'static str, LinkError>,
    ) -> Result<&'static str, LinkError> {
        if let Some(handshook) = handshook {
            time::sleep_until(started + handshook).await;
            handshake.complete();
        }
        match answered {
            Some(answered) => {
                time::sleep_until(started + answered).await;
                answer
            }
            None => future::pending().await,
        }
    }

    /// With both transports down, each raced try leaves the next to QUIC
    /// alone and the one after to TCP alone, and then the two race again.
    /// Each try ends with the refusal, if it saw one.
    #[tokio::test(start_paused = true)]
    async fn a_raced_try_that_links_nothing_leaves_quic_then_tcp_a_try_alone() {
        let races = Races::default();
        let (tcp_dials, quic_dials) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let mut tries = Vec::new();

        for _ in 0..4 {
            let dialed = (
                tcp_dials.load(Ordering::SeqCst),
                quic_dials.load(Ordering::SeqCst),
            );
            let raced = races
                .race_for(
                    CONNECT_ADDRESS,
                    Cycle::Shared,
                    async {
                        tcp_dials.fetch_add(1, Ordering::SeqCst);
                        Err::<&str, _>(refused())
                    },
                    async {
                        quic_dials.fetch_add(1, Ordering::SeqCst);
                        Err(lost())
                    },
                    QuicHandshake::default(),
                    far(),
                )
                .await;
            tries.push((
                tcp_dials.load(Ordering::SeqCst) - dialed.0,
                quic_dials.load(Ordering::SeqCst) - dialed.1,
                matches!(raced, Err(LinkError::Refused { .. })),
            ));
        }

        assert_eq!(
            tries,
            [(1, 1, true), (0, 1, false), (1, 0, true), (1, 1, true)]
        );
    }

    /// A link proven after a raced try that linked nothing ends the tries
    /// alone it left.
    #[test_case(Some(LinkTransport::Quic), Lead::Quic ; "over_quic")]
    #[test_case(Some(LinkTransport::Tcp), Lead::Tcp ; "over_tcp")]
    #[test_case(None, Lead::TcpAhead ; "over_tcp_after_quic_failed")]
    #[tokio::test(start_paused = true)]
    async fn a_proven_link_ends_the_tries_alone(over: Option<LinkTransport>, lead: Lead) {
        let races = Races::default();
        let raced = races
            .race_for(
                CONNECT_ADDRESS,
                Cycle::Shared,
                future::ready(Err::<&str, _>(lost())),
                future::ready(Err(lost())),
                QuicHandshake::default(),
                far(),
            )
            .await;

        match over {
            Some(transport) => races.remember(CONNECT_ADDRESS, transport),
            None => races.fell_back_to_tcp(CONNECT_ADDRESS),
        }

        assert!(raced.is_err());
        assert_eq!(races.lead(CONNECT_ADDRESS), Some(lead));
    }

    /// TCP that failed in a race QUIC won leaves the handshake over QUIC
    /// the whole try, and TCP still dialing does not.
    #[test_case(QUICK, Err(lost()), true ; "tcp_failed")]
    #[test_case(SLOW * 2, Ok(SECOND), false ; "tcp_still_dialing")]
    #[tokio::test(start_paused = true)]
    async fn quic_gets_the_whole_try_only_once_tcp_failed_in_the_race(
        tcp_after: Duration,
        tcp: Result<&'static str, LinkError>,
        quic_whole: bool,
    ) {
        let (tcp_began, _) = oneshot::channel();
        let quic = async {
            time::sleep(HEAD_START + SLOW).await;
            Ok(FIRST)
        };

        let raced = Races::default()
            .race_for(
                CONNECT_ADDRESS,
                Cycle::Shared,
                dial(tcp_after, tcp, tcp_began),
                quic,
                QuicHandshake::default(),
                far(),
            )
            .await
            .unwrap();

        assert_eq!((raced.dialed, raced.quic_whole), (FIRST, quic_whole));
    }

    /// A hub that refused the dial over QUIC past its QUIC handshake, as a
    /// hub path that refuses only HTTP/3 does, leaves the dial over TCP all
    /// the time the race has, however long past the grace it takes.
    #[tokio::test(start_paused = true)]
    async fn a_refused_quic_dial_leaves_tcp_all_the_time_left() {
        let started = Instant::now();
        let handshake = QuicHandshake::default();
        let (tcp_began, _) = oneshot::channel();
        let refusing = over_quic(
            handshake.clone(),
            started,
            Some(TICK),
            Some(QUICK),
            Err(refused()),
        );

        let raced = race(
            Leg::over_quic(refusing, handshake),
            Leg::new(dial(REFUSAL_GRACE + SLOW, Ok(SECOND), tcp_began)),
            HEAD_START,
            far(),
        )
        .await;

        assert_eq!(raced.ok(), Some(SECOND));
        assert_eq!(started.elapsed(), QUICK + REFUSAL_GRACE + SLOW);
    }

    /// A hub that refused the dial over TCP, as TCP refused while UDP is
    /// silently dropped, leaves a dial over QUIC [`REFUSAL_GRACE`] to
    /// complete its QUIC handshake, and then all the time the race has to
    /// open. Past either, or at the race's deadline, the refusal ends the
    /// race, never a connect deadline's lost link.
    #[test_case(true, None, None, UNREACHED, None, HEAD_START + QUICK + REFUSAL_GRACE ; "stalled_quic_leads")]
    #[test_case(false, None, None, UNREACHED, None, QUICK + REFUSAL_GRACE ; "quic_never_handshakes")]
    #[test_case(false, Some(TICK), Some(QUICK + REFUSAL_GRACE + SLOW), UNREACHED, Some(FIRST), QUICK + REFUSAL_GRACE + SLOW ; "handshook_quic_opens_past_the_grace")]
    #[test_case(false, Some(QUICK + REFUSAL_GRACE / 2), Some(QUICK + REFUSAL_GRACE * 2), UNREACHED, Some(FIRST), QUICK + REFUSAL_GRACE * 2 ; "quic_handshakes_within_the_grace")]
    #[test_case(false, Some(QUICK + REFUSAL_GRACE), Some(QUICK + REFUSAL_GRACE * 2), UNREACHED, Some(FIRST), QUICK + REFUSAL_GRACE * 2 ; "quic_handshakes_as_the_grace_ends")]
    #[test_case(false, None, None, QUICK + REFUSAL_GRACE / 2, None, QUICK + REFUSAL_GRACE / 2 ; "deadline_within_the_grace")]
    #[test_case(false, Some(TICK), None, REFUSAL_GRACE * 4, None, REFUSAL_GRACE * 4 ; "deadline_after_quic_handshook")]
    #[tokio::test(start_paused = true)]
    async fn a_refused_tcp_dial_leaves_quic_the_grace_only_short_of_its_handshake(
        quic_leads: bool,
        handshook: Option<Duration>,
        answered: Option<Duration>,
        until: Duration,
        winner: Option<&str>,
        ended_after: Duration,
    ) {
        let started = Instant::now();
        let handshake = QuicHandshake::default();
        let (tcp_began, _) = oneshot::channel();
        let tcp = Leg::new(dial(QUICK, Err(refused()), tcp_began));
        let quic = Leg::over_quic(
            over_quic(handshake.clone(), started, handshook, answered, Ok(FIRST)),
            handshake,
        );

        let raced = if quic_leads {
            race(quic, tcp, HEAD_START, started + until).await
        } else {
            race(tcp, quic, HEAD_START, started + until).await
        };

        match winner {
            Some(winner) => assert_eq!(raced.ok(), Some(winner)),
            None => assert!(matches!(raced, Err(LinkError::Refused { .. })), "{raced:?}"),
        }
        assert_eq!(started.elapsed(), ended_after);
    }

    /// A dial tells its QUIC handshake complete only once the hub took its
    /// connection, before the hub answered anything over it.
    #[tokio::test]
    async fn a_dial_tells_its_quic_handshake_once_the_hub_took_the_connection() {
        let host = "handshake-told.test";
        let hub = scripted_hub(host, WINDOW);
        let handshake = QuicHandshake::default();
        let url = Url::parse(&format!("wss://{host}{LINK_PATH}")).unwrap();
        let mut dialing = pin!(open(&url, &handshake));

        let (told_before, _connection) = time::timeout(WAIT, async {
            let incoming = tokio::select! {
                incoming = hub.accept() => incoming.unwrap(),
                _ = dialing.as_mut() => panic!("{DIAL_ENDED}"),
            };
            let told_before = handshake.is_complete();
            let connection = tokio::select! {
                connection = incoming => connection.unwrap(),
                _ = dialing.as_mut() => panic!("{DIAL_ENDED}"),
            };
            tokio::select! {
                () = completed(Some(&handshake)) => {}
                _ = dialing.as_mut() => panic!("{DIAL_ENDED}"),
            }
            (told_before, connection)
        })
        .await
        .unwrap();

        assert!(!told_before);
    }

    async fn opened(host: &str) -> Result<(Carried, Endpoint), LinkError> {
        open(
            &Url::parse(&format!("wss://{host}{LINK_PATH}")).unwrap(),
            &QuicHandshake::default(),
        )
        .await
    }

    /// The varint that starts next on `stream`, unless it ended.
    async fn varint(stream: &mut RecvStream) -> Option<u64> {
        let mut first = [0; 1];
        stream.read(&mut first).await.unwrap()?;
        let mut rest = vec![0; (1 << (first[0] >> VARINT_LENGTH_SHIFT)) - 1];
        stream.read_exact(&mut rest).await.unwrap();
        Some(
            rest.iter()
                .fold(u64::from(first[0] & VARINT_FIRST_BITS), |value, &byte| {
                    (value << u8::BITS) | u64::from(byte)
                }),
        )
    }

    /// The type and payload of the frame next on `stream`, unless it ended.
    async fn frame(stream: &mut RecvStream) -> Option<(u64, Vec<u8>)> {
        let frame_type = varint(stream).await?;
        let length = varint(stream).await.unwrap();
        let mut payload = vec![0; usize::try_from(length).unwrap()];
        stream.read_exact(&mut payload).await.unwrap();
        Some((frame_type, payload))
    }

    /// What the DATA frames left on `stream` carry, read until it ends.
    async fn data(stream: &mut RecvStream) -> Vec<u8> {
        let mut carried = Vec::new();
        while let Some((frame_type, payload)) = frame(stream).await {
            if frame_type == DATA_FRAME {
                carried.extend(payload);
            }
        }
        carried
    }

    /// A frame past what a node reads fails its dial without the node
    /// waiting for the frame's payload, which never comes.
    #[test_case("long-control.test", SETTINGS_THEN_LONG_FRAME, NO_RESPONSE, H3_EXCESSIVE_LOAD ; "on_the_control_stream")]
    #[test_case("long-headers.test", CONNECT_SETTINGS, LONG_HEADERS_FRAME, H3_NO_ERROR ; "as_the_response")]
    #[tokio::test]
    async fn a_hub_frame_past_the_limit_fails_the_dial_unread(
        host: &str,
        control: &[u8],
        response: &[u8],
        closed_with: VarInt,
    ) {
        let hub = scripted_hub(host, WINDOW);
        let script = async {
            let (connection, _control) = accepted(&hub, control).await;
            let _streams = if response.is_empty() {
                None
            } else {
                Some(answered(&connection, response).await)
            };
            connection.closed().await
        };

        let (opened, closed) = time::timeout(WAIT, async { tokio::join!(opened(host), script) })
            .await
            .unwrap();

        assert!(matches!(
            opened,
            Err(LinkError::Closed(CloseCode::LinkLost))
        ));
        assert!(matches!(
            closed,
            ConnectionError::ApplicationClosed(ApplicationClose { error_code, .. }) if error_code == closed_with
        ));
    }

    /// A `:status 200` response as a HEADERS frame far shorter than the
    /// limit, whose fields decode past it.
    fn swelling_headers() -> Vec<u8> {
        let fields = usize::try_from(MAX_FIELD_SECTION / FIELD_OVERHEAD).unwrap() + 1;
        let mut section = OK_SECTION.to_vec();
        section.resize(section.len() + fields, INDEXED_STATIC_FIELD);
        let length = u16::try_from(section.len()).unwrap() | TWO_BYTE_VARINT;
        let mut frame = vec![HEADERS_FRAME];
        frame.extend(length.to_be_bytes());
        frame.extend(section);
        frame
    }

    /// A response short enough to read whose fields decode past what a node
    /// takes fails the dial.
    #[tokio::test]
    async fn a_response_whose_fields_decode_past_the_limit_fails_the_dial() {
        let host = "swelling-headers.test";
        let hub = scripted_hub(host, WINDOW);
        let response = swelling_headers();
        let script = async {
            let (connection, control) = accepted(&hub, CONNECT_SETTINGS).await;
            let streams = answered(&connection, &response).await;
            (connection, control, streams)
        };

        let (opened, _hub_side) = time::timeout(WAIT, async { tokio::join!(opened(host), script) })
            .await
            .unwrap();

        assert!(matches!(
            opened,
            Err(LinkError::Closed(CloseCode::LinkLost))
        ));
    }

    /// A node sends its extended CONNECT only once the hub's SETTINGS
    /// enable it, so the dial fails before any request.
    #[tokio::test]
    async fn a_hub_whose_settings_do_not_enable_extended_connect_fails_the_dial() {
        let host = "plain-settings.test";
        let hub = scripted_hub(host, WINDOW);
        let script = async {
            let (connection, _control) = accepted(&hub, PLAIN_SETTINGS).await;
            connection.accept_bi().await.err()
        };

        let (opened, unrequested) =
            time::timeout(WAIT, async { tokio::join!(opened(host), script) })
                .await
                .unwrap();

        assert!(matches!(
            opened,
            Err(LinkError::Closed(CloseCode::LinkLost))
        ));
        assert!(matches!(
            unrequested,
            Some(ConnectionError::ApplicationClosed(_))
        ));
    }

    /// With the hub reading nothing and sending nothing, both directions of
    /// a socket wait on it, and dropping the socket still closes its
    /// connection rather than leaving it to idle out: at once, or once the
    /// time a socket shut down first gets to send what it holds is up.
    #[test_case(false, CLOSE_WITHIN / 2 ; "abandoned")]
    #[test_case(true, WAIT ; "shut_down_first")]
    #[tokio::test]
    async fn dropping_a_socket_the_hub_stalls_both_ways_closes_its_connection(
        shut_down_first: bool,
        closes_within: Duration,
    ) {
        let host = "stalled.test";
        let hub = scripted_hub(host, STALLED_WINDOW);
        let script = async {
            let (connection, control) = accepted(&hub, CONNECT_SETTINGS).await;
            let streams = answered(&connection, SWITCHED).await;
            (connection, control, streams)
        };
        let (opened, (connection, _control, (_send, mut receive))) =
            time::timeout(WAIT, async { tokio::join!(opened(host), script) })
                .await
                .unwrap();
        let (mut socket, _endpoint) = opened.unwrap();
        frame(&mut receive).await.unwrap();

        let mut first = [0; 1];
        tokio::select! {
            _ = socket.write_all(&[MESSAGE_BYTE; 3 * SOCKET_BUFFER]) => panic!("{WROTE_PAST_THE_WINDOW}"),
            read = receive.read_exact(&mut first) => read.unwrap(),
        }
        if shut_down_first {
            socket.shutdown().await.unwrap();
        }
        drop(socket);

        let closed = time::timeout(closes_within, connection.closed())
            .await
            .unwrap();
        assert_eq!(
            closed,
            ConnectionError::ApplicationClosed(ApplicationClose {
                error_code: H3_NO_ERROR,
                reason: Bytes::new(),
            })
        );
    }

    /// A link that writes past what the hub lets through, shuts its socket
    /// down, and drops it, still has every byte reach the hub once the hub
    /// reads, though the hub never ended its side.
    #[tokio::test]
    async fn a_socket_shut_down_past_the_window_sends_what_it_holds_once_the_hub_reads() {
        let host = "held-back.test";
        let hub = scripted_hub(host, STALLED_WINDOW);
        let script = async {
            let (connection, control) = accepted(&hub, CONNECT_SETTINGS).await;
            let streams = answered(&connection, SWITCHED).await;
            (connection, control, streams)
        };
        let (opened, (_connection, _control, (_send, mut receive))) =
            time::timeout(WAIT, async { tokio::join!(opened(host), script) })
                .await
                .unwrap();
        let (mut socket, _endpoint) = opened.unwrap();
        let message = vec![MESSAGE_BYTE; HELD_BACK];

        socket.write_all(&message).await.unwrap();
        socket.shutdown().await.unwrap();
        drop(socket);

        let carried = time::timeout(WAIT, data(&mut receive)).await.unwrap();
        assert_eq!(carried, message);
    }

    /// A link that writes its last bytes after the hub ended its side,
    /// shuts its socket down, and drops it, still has them reach the hub
    /// before its connection closes.
    #[tokio::test]
    async fn the_last_bytes_of_a_socket_reach_the_hub_before_its_connection_closes() {
        let host = "graceful.test";
        let hub = scripted_hub(host, WINDOW);
        let script = async {
            let (connection, control) = accepted(&hub, CONNECT_SETTINGS).await;
            let (mut send, receive) = answered(&connection, SWITCHED).await;
            send.finish().unwrap();
            (connection, control, send, receive)
        };
        let (opened, (_connection, _control, _send, mut receive)) =
            time::timeout(WAIT, async { tokio::join!(opened(host), script) })
                .await
                .unwrap();
        let (mut socket, _endpoint) = opened.unwrap();
        let message = vec![MESSAGE_BYTE; SOCKET_BUFFER];
        assert_eq!(socket.read(&mut [0; 1]).await.unwrap(), 0);

        socket.write_all(&message).await.unwrap();
        socket.shutdown().await.unwrap();
        drop(socket);

        let carried = time::timeout(WAIT, data(&mut receive)).await.unwrap();
        assert_eq!(carried, message);
    }

    /// A link that sends records past what the hub lets through and closes
    /// has every record, then its close frame, reach the hub once the hub
    /// reads, as a link over TCP does.
    #[tokio::test]
    async fn a_link_closed_past_the_window_delivers_its_records_and_close_frame() {
        let host = "closed-link.test";
        let hub = scripted_hub(host, STALLED_WINDOW);
        let script = async {
            let (connection, control) = accepted(&hub, CONNECT_SETTINGS).await;
            let streams = answered(&connection, SWITCHED).await;
            (connection, control, streams)
        };
        let (opened, (_connection, _control, (_send, mut receive))) =
            time::timeout(WAIT, async { tokio::join!(opened(host), script) })
                .await
                .unwrap();
        let (socket, _endpoint) = opened.unwrap();
        let mut link = WebSocketTransport.opened(socket).await;
        let record = Bytes::from(vec![MESSAGE_BYTE; STALLED_WINDOW as usize]);
        let records = vec![record; HELD_BACK / STALLED_WINDOW as usize];

        for record in &records {
            link.feed(record.clone()).await.unwrap();
        }
        link.close().await.unwrap();
        drop(link);

        let carried = time::timeout(WAIT, data(&mut receive)).await.unwrap();
        let heard: Vec<Bytes> = WebSocketTransport
            .accept(Cursor::new(carried))
            .await
            .unwrap()
            .map(Result::unwrap)
            .collect()
            .await;
        assert_eq!(heard, records);
    }

    /// A name that resolves to an address QUIC cannot reach and then to the
    /// hub's is dialed at the hub's.
    #[tokio::test]
    async fn a_dial_tries_each_address_its_name_resolves_to_in_turn() {
        let host = "two-addresses.test";
        let hub = scripted_hub(host, WINDOW);
        let unreachable = SocketAddr::new(LOOPBACK, 0);
        resolve_udp_to(host, &[unreachable, hub.local_addr().unwrap()]);
        let script = async {
            let (connection, control) = accepted(&hub, CONNECT_SETTINGS).await;
            let streams = answered(&connection, SWITCHED).await;
            (connection, control, streams)
        };

        let (opened, _hub_side) = time::timeout(WAIT, async { tokio::join!(opened(host), script) })
            .await
            .unwrap();

        assert!(opened.is_ok());
    }

    /// A node whose runtime goes as soon as it wound down its endpoint, as
    /// a command that paired does, still told the hub its connection
    /// closed, rather than leaving it to idle out.
    #[test]
    fn winding_down_closes_the_connection_before_the_runtime_goes() {
        let host = "wound-down.test";
        let hub_side = Builder::new_multi_thread().enable_all().build().unwrap();
        let hub = hub_side.block_on(async { scripted_hub(host, WINDOW) });
        let script = hub_side.spawn(async move {
            let (connection, _control) = accepted(&hub, CONNECT_SETTINGS).await;
            let _streams = answered(&connection, SWITCHED).await;
            connection.closed().await
        });
        let node = Builder::new_current_thread().enable_all().build().unwrap();

        node.block_on(async {
            let (socket, endpoint) = opened(host).await.unwrap();
            drop(socket);
            wind_down(endpoint).await;
        });
        drop(node);

        let closed = hub_side
            .block_on(async { time::timeout(WAIT, script).await })
            .unwrap()
            .unwrap();
        assert_eq!(
            closed,
            ConnectionError::ApplicationClosed(ApplicationClose {
                error_code: H3_NO_ERROR,
                reason: Bytes::new(),
            })
        );
    }
}
