//! A SOCKS5 proxy a browser sends a page's connections through, so the network rules hold at
//! the connection itself, whatever opened it: a document, a worker, a WebSocket or a preconnect.
//!
//! Dialling directly, the proxy resolves each name, checks every answer as
//! [`PrivateAllowlist::check_hop`] does, and connects only to an address it checked, so a name
//! that answers differently the second time reaches nothing new. Through an upstream proxy, the
//! upstream resolves the name, so the proxy checks only the name, as [`crate::HttpClient`] does.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::time;
use tokio_util::sync::{CancellationToken, DropGuard};
use url::{Host, Url};

use crate::{
    DnsResolver, PrivateAllowlist, ProxyConfiguration, ProxyEndpoint, ProxyRoute, UrlPolicy,
};

const SOCKS_VERSION: u8 = 5;
const NO_AUTHENTICATION: u8 = 0;
const NO_ACCEPTABLE_METHOD: u8 = 0xff;
const CONNECT: u8 = 1;
const ADDRESS_V4: u8 = 1;
const ADDRESS_DOMAIN: u8 = 3;
const ADDRESS_V6: u8 = 4;
const SUCCEEDED: u8 = 0;
const GENERAL_FAILURE: u8 = 1;
const NOT_ALLOWED: u8 = 2;
const HOST_UNREACHABLE: u8 = 4;
const COMMAND_NOT_SUPPORTED: u8 = 7;
const ADDRESS_NOT_SUPPORTED: u8 = 8;
/// Connections relayed at once; the next waits for one to end.
const MAX_CONNECTIONS: usize = 64;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const DIAL_TIMEOUT: Duration = Duration::from_secs(10);
/// A relayed connection that carries nothing either way for this long is closed.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const RELAY_BUFFER: usize = 16 * 1024;
const MAX_UPSTREAM_HEAD: u64 = 8 * 1024;
const HTTPS_PORT: u16 = 443;
const HEAD_END: &[u8] = b"\r\n";

/// What [`PolicyProxy`] lets through and how it dials.
pub struct PolicyProxyRules {
    pub policy: UrlPolicy,
    pub allowlist: PrivateAllowlist,
    /// The proxy a connection goes through, as for any other request of the host.
    pub upstream: ProxyConfiguration,
    pub resolver: Arc<dyn DnsResolver>,
}

/// A SOCKS5 proxy on a loopback port that relays only the connections its rules admit, until it
/// is dropped.
pub struct PolicyProxy {
    address: SocketAddr,
    open: Arc<AtomicBool>,
    _stop: DropGuard,
}

struct Shared {
    rules: PolicyProxyRules,
    open: Arc<AtomicBool>,
}

impl PolicyProxy {
    /// Listens on an unused loopback port.
    pub async fn bind(rules: PolicyProxyRules) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = listener.local_addr()?;
        let open = Arc::new(AtomicBool::new(true));
        let stop = CancellationToken::new();
        let shared = Arc::new(Shared {
            rules,
            open: Arc::clone(&open),
        });
        tokio::spawn(serve(listener, shared, stop.clone()));
        Ok(Self {
            address,
            open,
            _stop: stop.drop_guard(),
        })
    }

    #[must_use]
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Whether the allowlist may admit the connections that start from now on, as
    /// [`PrivateAllowlist::check_hop`]'s `open`. Open at first.
    pub fn admit_private(&self, open: bool) {
        self.open.store(open, Ordering::Relaxed);
    }
}

async fn serve(listener: TcpListener, shared: Arc<Shared>, stop: CancellationToken) {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let slot = tokio::select! {
            () = stop.cancelled() => return,
            slot = Arc::clone(&slots).acquire_owned() => match slot {
                Ok(slot) => slot,
                Err(_) => return,
            },
        };
        let client = tokio::select! {
            () = stop.cancelled() => return,
            accepted = listener.accept() => match accepted {
                Ok((client, _)) => client,
                Err(_) => continue,
            },
        };
        let shared = Arc::clone(&shared);
        let stop = stop.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = stop.cancelled() => {}
                _ = relay_one(client, &shared) => {}
            }
            drop(slot);
        });
    }
}

/// The host and port a client asked to reach.
struct Target {
    host: Host<String>,
    port: u16,
}

async fn relay_one(mut client: TcpStream, shared: &Shared) -> io::Result<()> {
    let target = match time::timeout(HANDSHAKE_TIMEOUT, handshake(&mut client)).await {
        Ok(Ok(Ok(target))) => target,
        Ok(Ok(Err(code))) => return reply(&mut client, code).await,
        Ok(Err(error)) => return Err(error),
        Err(_) => return Ok(()),
    };
    let server = match time::timeout(DIAL_TIMEOUT, shared.dial(&target)).await {
        Ok(Ok(server)) => server,
        Ok(Err(code)) => return reply(&mut client, code).await,
        Err(_) => return reply(&mut client, HOST_UNREACHABLE).await,
    };
    reply(&mut client, SUCCEEDED).await?;
    relay(client, server).await
}

/// Reads the client's greeting and request. `Ok(Err(code))` is a request to refuse with `code`.
async fn handshake(client: &mut TcpStream) -> io::Result<Result<Target, u8>> {
    let [version, methods] = read_array(client).await?;
    let mut offered = vec![0; usize::from(methods)];
    client.read_exact(&mut offered).await?;
    if version != SOCKS_VERSION {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if !offered.contains(&NO_AUTHENTICATION) {
        client
            .write_all(&[SOCKS_VERSION, NO_ACCEPTABLE_METHOD])
            .await?;
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    client
        .write_all(&[SOCKS_VERSION, NO_AUTHENTICATION])
        .await?;
    let [version, command, _, kind] = read_array(client).await?;
    if version != SOCKS_VERSION {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let host = match kind {
        ADDRESS_V4 => Host::Ipv4(Ipv4Addr::from(read_array::<4>(client).await?)),
        ADDRESS_V6 => Host::Ipv6(Ipv6Addr::from(read_array::<16>(client).await?)),
        ADDRESS_DOMAIN => {
            let [length] = read_array(client).await?;
            let mut name = vec![0; usize::from(length)];
            client.read_exact(&mut name).await?;
            match String::from_utf8(name)
                .ok()
                .and_then(|name| parse_host(&name))
            {
                Some(host) => host,
                None => return Ok(Err(ADDRESS_NOT_SUPPORTED)),
            }
        }
        _ => return Ok(Err(ADDRESS_NOT_SUPPORTED)),
    };
    let port = u16::from_be_bytes(read_array(client).await?);
    Ok(match command {
        CONNECT => Ok(Target { host, port }),
        _ => Err(COMMAND_NOT_SUPPORTED),
    })
}

/// A name as a client sends it: an address literal, bracketed or not, or a domain name.
fn parse_host(name: &str) -> Option<Host<String>> {
    match name.parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => Some(Host::Ipv4(address)),
        Ok(IpAddr::V6(address)) => Some(Host::Ipv6(address)),
        Err(_) => Host::parse(name).ok(),
    }
}

async fn read_array<const N: usize>(stream: &mut TcpStream) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    stream.read_exact(&mut bytes).await?;
    Ok(bytes)
}

async fn reply(client: &mut TcpStream, code: u8) -> io::Result<()> {
    client
        .write_all(&[SOCKS_VERSION, code, 0, ADDRESS_V4, 0, 0, 0, 0, 0, 0])
        .await
}

impl Shared {
    /// A connection to `target` if the rules admit it, else the reply code that refuses it.
    async fn dial(&self, target: &Target) -> Result<BufReader<TcpStream>, u8> {
        let scheme = match target.port {
            HTTPS_PORT => "https",
            _ => "http",
        };
        let url = Url::parse(&format!("{scheme}://{}:{}/", target.host, target.port))
            .map_err(|_| ADDRESS_NOT_SUPPORTED)?;
        let rules = &self.rules;
        let open = self.open.load(Ordering::Relaxed);
        match rules.upstream.route(&url) {
            ProxyRoute::Direct => {
                let answers = match &target.host {
                    Host::Domain(name) => rules
                        .resolver
                        .resolve(name)
                        .await
                        .map_err(|_| HOST_UNREACHABLE)?,
                    Host::Ipv4(address) => vec![IpAddr::V4(*address)],
                    Host::Ipv6(address) => vec![IpAddr::V6(*address)],
                };
                rules
                    .allowlist
                    .check_hop(rules.policy, &url, open, &answers)
                    .map_err(|_| NOT_ALLOWED)?;
                for address in answers {
                    if let Ok(server) = TcpStream::connect((address, target.port)).await {
                        return Ok(BufReader::new(server));
                    }
                }
                Err(HOST_UNREACHABLE)
            }
            ProxyRoute::Proxy(endpoint) => {
                rules
                    .allowlist
                    .admit_hop(rules.policy, &url, open, false)
                    .map_err(|_| NOT_ALLOWED)?;
                tunnel(&endpoint, target).await
            }
        }
    }
}

/// A connection to `target` through the HTTP proxy `endpoint`, by `CONNECT`.
async fn tunnel(endpoint: &ProxyEndpoint, target: &Target) -> Result<BufReader<TcpStream>, u8> {
    if endpoint.secure() {
        return Err(GENERAL_FAILURE);
    }
    let server = TcpStream::connect(endpoint.address())
        .await
        .map_err(|_| GENERAL_FAILURE)?;
    let mut server = BufReader::new(server);
    let authority = format!("{}:{}", target.host, target.port);
    let authorization = endpoint
        .authorization()
        .map(|value| format!("Proxy-Authorization: {value}\r\n"))
        .unwrap_or_default();
    let request =
        format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n{authorization}\r\n");
    server
        .write_all(request.as_bytes())
        .await
        .map_err(|_| GENERAL_FAILURE)?;
    let mut head = Vec::new();
    let mut lines = (&mut server).take(MAX_UPSTREAM_HEAD);
    let mut status = None;
    loop {
        let start = head.len();
        let read = lines
            .read_until(b'\n', &mut head)
            .await
            .map_err(|_| GENERAL_FAILURE)?;
        let line = &head[start..];
        if read == 0 || !line.ends_with(b"\n") {
            return Err(GENERAL_FAILURE);
        }
        if status.is_none() {
            status = Some(connected(line));
        } else if line == HEAD_END {
            break;
        }
    }
    match status {
        Some(true) => Ok(server),
        _ => Err(NOT_ALLOWED),
    }
}

/// Whether the status line of a `CONNECT` answer says the tunnel is open.
fn connected(line: &[u8]) -> bool {
    let line = String::from_utf8_lossy(line);
    let mut parts = line.split_whitespace();
    parts
        .next()
        .is_some_and(|version| version.starts_with("HTTP/1."))
        && parts
            .next()
            .is_some_and(|code| code.len() == 3 && code.starts_with('2'))
}

/// Copies bytes both ways until both sides finish or the connection idles for [`IDLE_TIMEOUT`].
async fn relay<S: AsyncRead + AsyncWrite + Unpin>(
    mut client: TcpStream,
    mut server: S,
) -> io::Result<()> {
    let mut upward = vec![0; RELAY_BUFFER];
    let mut downward = vec![0; RELAY_BUFFER];
    let (mut client_open, mut server_open) = (true, true);
    while client_open || server_open {
        tokio::select! {
            read = client.read(&mut upward), if client_open => match read? {
                0 => {
                    client_open = false;
                    server.shutdown().await?;
                }
                count => server.write_all(&upward[..count]).await?,
            },
            read = server.read(&mut downward), if server_open => match read? {
                0 => {
                    server_open = false;
                    client.shutdown().await?;
                }
                count => client.write_all(&downward[..count]).await?,
            },
            () = time::sleep(IDLE_TIMEOUT) => break,
        }
    }
    Ok(())
}
