//! Where a socket's QUIC connection comes from: the TLS it trusts, the
//! transport it is bounded by, the endpoint every connection sends from,
//! the connections sockets share, and the runtime they run on.

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use caudra_h3::{
    ANSWER_WITHIN, H3_ALPN, IDLE_TIMEOUT, MAX_FIELD_SECTION, Session, Unanswered, client_endpoint,
    client_socket, client_transport, connect,
};
use quinn::crypto::rustls::QuicClientConfig;
use quinn::{ClientConfig, Endpoint};
use rustls::crypto::ring::default_provider;
use rustls::{ClientConfig as TlsConfig, RootCertStore};
use tokio::net::lookup_host;
use tokio::runtime::{Builder, Handle, Runtime};

use crate::SocketError;
#[cfg(test)]
use crate::pool::Pooled;
use crate::pool::{Dial, Lease, Origin, Pool, Taken};
use crate::socket::Failure;

/// The threads the library's runtime runs sockets on, off the app's own.
const WORKER_THREADS: usize = 2;
const THREAD_NAME: &str = "caudra-quic";
/// How often an idle connection tells the server it is still there, well
/// within the [`IDLE_TIMEOUT`] either end closes it after.
const KEEP_ALIVE: Duration = Duration::from_secs(IDLE_TIMEOUT.as_secs() / 2);
/// How long a socket's QUIC connection and HTTP/3 session may take to
/// start before the socket is unanswered: what the web gives WebTransport
/// before it opens a WebSocket instead.
const OPEN_WITHIN: Duration = Duration::from_secs(3);
/// How long a socket that started its close handshake, or heard the
/// server start it, waits for the handshake to end, as the web's sockets do.
const CLOSING_WITHIN: Duration = Duration::from_secs(5);
/// How long a connection outlives the last socket it carried, for the
/// next socket to the same host to take.
const LINGER: Duration = Duration::from_secs(10);

static RUNTIME: LazyLock<io::Result<Runtime>> = LazyLock::new(|| {
    Builder::new_multi_thread()
        .worker_threads(WORKER_THREADS)
        .thread_name(THREAD_NAME)
        .enable_all()
        .build()
});

/// The dialer every socket the app opens shares, so sockets to a host
/// share its connection and a later connection resumes the TLS session of
/// an earlier one.
static PUBLIC: LazyLock<Result<Dialer, SocketError>> = LazyLock::new(|| {
    let runtime = RUNTIME.as_ref().map_err(SocketError::unavailable)?;
    Dialer::trusting(public_roots(), runtime.handle().clone())
});

/// How long each stage of a socket's life may take.
#[derive(Clone, Debug)]
pub struct Timing {
    /// The QUIC connection, the HTTP/3 session, and the request stream the
    /// opening goes out on, before the socket is unanswered.
    pub open_within: Duration,
    /// The server's answer, once the opening went out.
    pub answer_within: Duration,
    /// The close handshake, from either side.
    pub closing_within: Duration,
    /// A connection without sockets.
    pub linger: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            open_within: OPEN_WITHIN,
            answer_within: ANSWER_WITHIN,
            closing_within: CLOSING_WITHIN,
            linger: LINGER,
        }
    }
}

/// Opens QUIC connections from one endpoint that verify the server's
/// certificate against a set of roots, never send early data, which a
/// replay could repeat, and carry every socket to their host until they
/// fail, drain, or linger unused.
#[derive(Clone)]
pub struct Dialer {
    client: ClientConfig,
    runtime: Handle,
    endpoint: Endpoint,
    pool: Arc<Pool>,
    timing: Timing,
    #[cfg(debug_assertions)]
    reaching: Option<Vec<SocketAddr>>,
}

impl Dialer {
    /// The dialer the app's sockets use: Mozilla's roots, as connect hosts
    /// carry publicly trusted certificates, on the library's own runtime.
    pub fn public() -> Result<Self, SocketError> {
        PUBLIC.clone()
    }

    /// A dialer that trusts `roots` alone, and runs its sockets on
    /// `runtime`. QUIC takes TLS 1.3 alone, so the versions offered are
    /// rustls's defaults.
    pub fn trusting(roots: RootCertStore, runtime: Handle) -> Result<Self, SocketError> {
        let mut tls = TlsConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(SocketError::unavailable)?
            .with_root_certificates(roots)
            .with_no_client_auth();
        tls.alpn_protocols = vec![H3_ALPN.to_vec()];
        let crypto = QuicClientConfig::try_from(tls).map_err(SocketError::unavailable)?;
        let mut transport = client_transport();
        transport.keep_alive_interval(Some(KEEP_ALIVE));
        let mut client = ClientConfig::new(Arc::new(crypto));
        client.transport_config(Arc::new(transport));
        let endpoint = {
            let _entered = runtime.enter();
            client_endpoint().map_err(SocketError::unavailable)?
        };
        Ok(Self {
            client,
            runtime,
            endpoint,
            pool: Arc::default(),
            timing: Timing::default(),
            #[cfg(debug_assertions)]
            reaching: None,
        })
    }

    /// The dialer, reaching `addresses` whatever name a socket dials.
    #[cfg(debug_assertions)]
    pub fn reaching(self, addresses: Vec<SocketAddr>) -> Self {
        Self {
            reaching: Some(addresses),
            ..self
        }
    }

    /// The dialer, with its sockets timed by `timing`.
    #[cfg(debug_assertions)]
    pub fn timed(self, timing: Timing) -> Self {
        Self { timing, ..self }
    }

    /// Moves every connection to a new UDP socket, as the device's network
    /// changed: QUIC migrates each to the new path, and its sockets carry
    /// on over it, while later sockets dial connections of their own. A
    /// connection still in its handshake cannot move, so the sockets
    /// waiting on it dial anew from the new socket, within their opening
    /// time. Without a new socket, everything stays as it was.
    pub fn network_changed(&self) -> Result<(), SocketError> {
        self.move_to(client_socket)
    }

    /// [`Self::network_changed`], to the UDP socket `socket` gives.
    #[cfg(debug_assertions)]
    pub fn network_changed_to(
        &self,
        socket: impl FnOnce() -> io::Result<UdpSocket>,
    ) -> Result<(), SocketError> {
        self.move_to(socket)
    }

    fn move_to(&self, socket: impl FnOnce() -> io::Result<UdpSocket>) -> Result<(), SocketError> {
        let socket = socket().map_err(SocketError::unavailable)?;
        let _entered = self.runtime.enter();
        self.pool
            .moved(|| self.endpoint.rebind(socket))
            .map_err(SocketError::unavailable)
    }

    pub(crate) fn runtime(&self) -> &Handle {
        &self.runtime
    }

    pub(crate) fn timing(&self) -> &Timing {
        &self.timing
    }

    /// A session to `host` at `port` for one socket: the open one sockets
    /// there share, else the one dial to it under way, which fails every
    /// socket waiting on it alike, else a new dial. A dial the network
    /// changed under gives way to a new one, failed or not, and a session
    /// that was draining by the time its dial ended to one more.
    pub(crate) async fn lease(&self, host: &str, port: u16) -> Result<Lease, Failure> {
        let origin = Origin::new(host, port);
        self.leased(&origin, |id| self.dial(host, port, &origin, id))
            .await
    }

    /// [`Self::lease`] to `origin`, starting each dial with `dial`.
    pub(crate) async fn leased(
        &self,
        origin: &Origin,
        mut dial: impl FnMut(u64) -> Dial,
    ) -> Result<Lease, Failure> {
        let mut redialed = false;
        loop {
            let mut waiting = match self.pool.take(origin, &mut dial) {
                Taken::Leased(lease) => return Ok(lease),
                Taken::Dialing(waiting) => waiting,
            };
            let dialed = tokio::select! {
                biased;
                () = waiting.forgotten.cancelled() => continue,
                dialed = &mut waiting.dial => dialed,
            };
            let pooled = match dialed {
                Err(_) if waiting.forgotten.is_cancelled() => continue,
                dialed => dialed?,
            };
            if let Some(lease) = self.pool.hold(&pooled) {
                return Ok(lease);
            }
            if !pooled.session().is_open() {
                if redialed {
                    return Err(Unanswered::Draining.into());
                }
                redialed = true;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn pool(&self) -> &Arc<Pool> {
        &self.pool
    }

    fn dial(&self, host: &str, port: u16, origin: &Origin, id: u64) -> Dial {
        let dialer = self.clone();
        let (host, origin) = (host.to_owned(), origin.clone());
        Box::pin(async move {
            match dialer.session(&host, port).await {
                Ok(session) => Ok(dialer.pool.open(origin, id, session, dialer.timing.linger)),
                Err(failure) => {
                    dialer.pool.failed(&origin, id);
                    Err(failure)
                }
            }
        })
    }

    async fn session(&self, host: &str, port: u16) -> Result<Session, Failure> {
        let addresses = self
            .resolve(host, port)
            .await
            .map_err(Failure::unresolved)?;
        let connection = connect(&self.endpoint, self.client.clone(), &addresses, host).await?;
        Ok(Session::new(connection, MAX_FIELD_SECTION).await?)
    }

    /// The session sockets to `host` at `port` share.
    #[cfg(test)]
    pub(crate) fn shared(&self, host: &str, port: u16) -> Option<Arc<Pooled>> {
        self.pool.shared(&Origin::new(host, port))
    }

    /// Leaves the session `lease` holds to the sockets it carries, as no
    /// other socket may take it.
    pub(crate) fn forget(&self, lease: &Lease) {
        self.pool.forget(lease);
    }

    async fn resolve(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        #[cfg(debug_assertions)]
        if let Some(addresses) = &self.reaching {
            return Ok(addresses.clone());
        }
        Ok(lookup_host((host, port)).await?.collect())
    }
}

/// Mozilla's root certificates, compiled in.
pub fn public_roots() -> RootCertStore {
    RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    }
}
