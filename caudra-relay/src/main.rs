use std::{future::Future, io, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use caudra_connect::{
    api::{DEFAULT_DEVICE_ZONE, DEFAULT_RELAY_URL},
    relay_side::MAX_RELAY_STREAMS,
};
use caudra_relay::{
    AcmeAccount, AcmeIssuer, Challenges, CloudflareDns, DEFAULT_DRAIN, DEFAULT_INACTIVE_AFTER,
    LETS_ENCRYPT_DIRECTORY, Limits, MAX_DRAIN, Registry, Relay, RelayConfig,
};
use clap::{Parser, builder::RangedU64ValueParser};
use color_eyre::eyre::{Result, WrapErr};
use socket2::{Domain, Protocol, Socket, Type};
#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};
use tokio::{net::TcpListener, signal::ctrl_c};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use url::Url;

const LISTEN_BACKLOG: i32 = 1024;
const HTTP_TIMEOUT: Duration = Duration::from_secs(60);
const SECS_PER_DAY: u64 = 24 * 60 * 60;
const DEFAULT_LOG_FILTER: &str = "info";

/// The caudra connect relay: an SNI router, device tunnels, a signed API and a certificate issuer.
///
/// A flag whose help shows an `env` name also reads that environment variable.
#[derive(Parser)]
#[command(name = "caudra-relay", version)]
struct Args {
    /// The zone under which each device gets the address `<name>.<zone>`.
    #[arg(long, env = "CAUDRA_RELAY_DEVICE_ZONE", default_value = DEFAULT_DEVICE_ZONE)]
    device_zone: String,
    /// The relay's own host, which serves the API and the device tunnels.
    #[arg(long, env = "CAUDRA_RELAY_HOST", default_value_t = default_relay_host())]
    relay_host: String,
    /// The SQLite registry file.
    #[arg(long, env = "CAUDRA_RELAY_DB")]
    db: PathBuf,
    /// The ACME directory URL of the certificate authority.
    #[arg(long, env = "CAUDRA_RELAY_ACME_DIRECTORY", default_value = LETS_ENCRYPT_DIRECTORY)]
    acme_directory: String,
    /// The ACME account key, PEM. Created on first start when missing.
    #[arg(long, env = "CAUDRA_RELAY_ACME_ACCOUNT")]
    acme_account: PathBuf,
    /// Contact address for the ACME account.
    #[arg(long, env = "CAUDRA_RELAY_ACME_CONTACT")]
    acme_contact: Option<String>,
    /// A Cloudflare API token that may edit DNS in the zone.
    #[arg(long, env = "CAUDRA_RELAY_CLOUDFLARE_TOKEN", hide_env_values = true)]
    cloudflare_token: String,
    /// The Cloudflare zone that holds the relay host and the device zone.
    #[arg(long, env = "CAUDRA_RELAY_CLOUDFLARE_ZONE_ID")]
    cloudflare_zone_id: String,
    /// Addresses the TLS router listens on.
    #[arg(long, default_values = ["0.0.0.0:443", "[::]:443"])]
    listen: Vec<SocketAddr>,
    /// Address of the Prometheus `/metrics` and `/healthz` listener.
    #[arg(long, default_value = "127.0.0.1:9090")]
    metrics: SocketAddr,
    /// Seconds a shutdown waits for open streams.
    #[arg(
        long,
        env = "CAUDRA_RELAY_DRAIN_SECS",
        default_value_t = DEFAULT_DRAIN.as_secs(),
        value_parser = clap::value_parser!(u64).range(0..=MAX_DRAIN.as_secs()),
    )]
    drain_secs: u64,
    /// Days without contact before a device is expired and its name retired.
    #[arg(long, env = "CAUDRA_RELAY_INACTIVE_DAYS", default_value_t = DEFAULT_INACTIVE_AFTER.as_secs() / SECS_PER_DAY)]
    inactive_days: u64,
    /// New devices per IPv4 address or IPv6 /64 per day. An IPv6 /48 may register four times
    /// as many.
    #[arg(long, env = "CAUDRA_RELAY_REGISTRATIONS_PER_IP", default_value_t = Limits::default().registrations_per_ip_per_day)]
    registrations_per_ip: u32,
    /// Certificate orders per device per week, renewals excluded.
    #[arg(long, env = "CAUDRA_RELAY_ORDERS_PER_WEEK", default_value_t = Limits::default().orders_per_week)]
    orders_per_week: u32,
    /// Certificate orders across all devices per week, renewals excluded. Keep it under the
    /// CA's limit for the device zone, which is 50 at Let's Encrypt.
    #[arg(long, env = "CAUDRA_RELAY_NEW_CERTIFICATES_PER_WEEK", default_value_t = Limits::default().new_certificates_per_week)]
    new_certificates_per_week: u32,
    /// API requests per IPv4 address or IPv6 /64 per minute. An IPv6 /48 may send four times
    /// as many.
    #[arg(long, env = "CAUDRA_RELAY_API_REQUESTS_PER_IP", default_value_t = Limits::default().api_requests_per_ip_per_minute)]
    api_requests_per_ip: u32,
    /// Registration attempts per IPv4 address or IPv6 /64 per hour. An IPv6 /48 may send four
    /// times as many.
    #[arg(long, env = "CAUDRA_RELAY_REGISTRATION_ATTEMPTS_PER_IP", default_value_t = Limits::default().registration_attempts_per_ip_per_hour)]
    registration_attempts_per_ip: u32,
    /// Connections open at once on the TLS listener, device tunnels included.
    #[arg(
        long,
        env = "CAUDRA_RELAY_MAX_CONNECTIONS",
        default_value_t = Limits::default().max_connections,
        value_parser = at_least_one(),
    )]
    max_connections: usize,
    /// Connections open at once per IPv4 address or IPv6 /64, device tunnels included. An
    /// IPv6 /48 may hold four times as many.
    #[arg(
        long,
        env = "CAUDRA_RELAY_CONNECTIONS_PER_IP",
        default_value_t = Limits::default().connections_per_ip,
        value_parser = at_least_one(),
    )]
    connections_per_ip: usize,
    /// Concurrent client streams per device.
    #[arg(
        long,
        env = "CAUDRA_RELAY_STREAMS_PER_DEVICE",
        default_value_t = MAX_RELAY_STREAMS,
        value_parser = RangedU64ValueParser::<usize>::new().range(1..=MAX_RELAY_STREAMS as u64),
    )]
    streams_per_device: usize,
    /// Concurrent streams per client address to one device.
    #[arg(
        long,
        env = "CAUDRA_RELAY_STREAMS_PER_CLIENT",
        default_value_t = Limits::default().streams_per_client,
        value_parser = at_least_one(),
    )]
    streams_per_client: usize,
    /// Bytes per second per device, both directions together.
    #[arg(long, env = "CAUDRA_RELAY_BANDWIDTH", default_value_t = Limits::default().bandwidth_per_device)]
    bandwidth_per_device: u64,
    /// Seconds a spliced stream may carry nothing before it is closed.
    #[arg(long, env = "CAUDRA_RELAY_IDLE_SECS", default_value_t = Limits::default().idle_timeout.as_secs())]
    idle_secs: u64,
}

fn at_least_one() -> RangedU64ValueParser<usize> {
    RangedU64ValueParser::new().range(1..)
}

fn default_relay_host() -> String {
    Url::parse(DEFAULT_RELAY_URL)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_default()
}

#[tokio::main]
async fn main() -> Result<()> {
    color_eyre::install()?;
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_FILTER)),
        )
        .init();
    run(Args::parse()).await
}

async fn run(args: Args) -> Result<()> {
    let registry = Registry::open(&args.db)
        .wrap_err_with(|| format!("opening the registry {}", args.db.display()))?;
    let http = reqwest::Client::builder().timeout(HTTP_TIMEOUT).build()?;
    let dns = Arc::new(CloudflareDns::new(
        http.clone(),
        args.cloudflare_token,
        args.cloudflare_zone_id,
        args.relay_host.clone(),
        args.device_zone.clone(),
    ));
    let mut config = RelayConfig::new(args.relay_host, args.device_zone);
    config.limits = Limits {
        registrations_per_ip_per_day: args.registrations_per_ip,
        orders_per_week: args.orders_per_week,
        new_certificates_per_week: args.new_certificates_per_week,
        api_requests_per_ip_per_minute: args.api_requests_per_ip,
        registration_attempts_per_ip_per_hour: args.registration_attempts_per_ip,
        max_connections: args.max_connections,
        connections_per_ip: args.connections_per_ip,
        streams_per_device: args.streams_per_device,
        streams_per_client: args.streams_per_client,
        bandwidth_per_device: args.bandwidth_per_device,
        idle_timeout: Duration::from_secs(args.idle_secs),
    };
    config.drain = Duration::from_secs(args.drain_secs);
    config.inactive_after = Duration::from_secs(args.inactive_days * SECS_PER_DAY);
    let shutdown = shutdown_signal()?;
    let issuer = AcmeIssuer::spawn(
        AcmeAccount {
            directory: args.acme_directory,
            key_file: args.acme_account,
            contact: args.acme_contact,
        },
        Challenges::new(dns, registry.clone()),
        http,
    );
    let relay = Relay::start(config, registry, issuer).await?;
    let metrics = TcpListener::bind(args.metrics)
        .await
        .wrap_err_with(|| format!("listening for metrics on {}", args.metrics))?;
    let metrics_router = relay.metrics_router();
    tokio::spawn(async move {
        if let Err(error) = axum::serve(metrics, metrics_router).await {
            warn!(%error, "metrics listener failed");
        }
    });
    let listeners = args
        .listen
        .iter()
        .map(|&address| bind(address).wrap_err_with(|| format!("listening on {address}")))
        .collect::<Result<Vec<_>>>()?;
    info!(listen = ?args.listen, metrics = %args.metrics, "relay listening");
    relay.serve(listeners, shutdown).await;
    Ok(())
}

/// A listener per address; IPv6 sockets take only IPv6, so `0.0.0.0` and `[::]` can share a port.
fn bind(address: SocketAddr) -> io::Result<TcpListener> {
    let socket = Socket::new(
        Domain::for_address(address),
        Type::STREAM,
        Some(Protocol::TCP),
    )?;
    if address.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&address.into())?;
    socket.listen(LISTEN_BACKLOG)?;
    TcpListener::from_std(socket.into())
}

#[cfg(unix)]
fn shutdown_signal() -> Result<impl Future<Output = ()>> {
    let mut terminate = signal(SignalKind::terminate()).wrap_err("watching for SIGTERM")?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = ctrl_c() => {}
        }
    })
}

#[cfg(not(unix))]
fn shutdown_signal() -> Result<impl Future<Output = ()>> {
    Ok(async {
        let _ = ctrl_c().await;
    })
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use test_case::test_case;

    use super::Args;

    const REQUIRED: [&str; 9] = [
        "caudra-relay",
        "--db",
        "relay.db",
        "--acme-account",
        "account.pem",
        "--cloudflare-token",
        "token",
        "--cloudflare-zone-id",
        "zone",
    ];
    const ZERO: &str = "0";
    const ONE: &str = "1";

    #[test_case("--max-connections" ; "max_connections")]
    #[test_case("--connections-per-ip" ; "connections_per_ip")]
    #[test_case("--streams-per-device" ; "streams_per_device")]
    #[test_case("--streams-per-client" ; "streams_per_client")]
    fn connection_and_stream_caps_refuse_zero(flag: &str) {
        let with = |value| REQUIRED.into_iter().chain([flag, value]);
        assert!(Args::try_parse_from(with(ZERO)).is_err());
        assert!(Args::try_parse_from(with(ONE)).is_ok());
    }
}
