use std::{
    env, ffi::OsString, future::Future, io, net::SocketAddr, path::PathBuf, str::FromStr,
    sync::Arc, time::Duration,
};

use caudra_connect::{
    api::{DEFAULT_DEVICE_ZONE, DEFAULT_RELAY_URL},
    relay_side::MAX_RELAY_STREAMS,
};
use caudra_relay::{
    AcmeAccount, AcmeIssuer, AcmeRevoker, AlpnChallenges, Authority, AuthorityConfig, CertPin,
    Challenges, CloudflareDns, DEFAULT_DRAIN, DEFAULT_INACTIVE_AFTER, DeviceAuthority, Identity,
    IssuerServer, LETS_ENCRYPT_DIRECTORY, Limits, MAX_DRAIN, OwnCertificate, Registry, Relay,
    RelayConfig, RemoteIssuer, Revocation, Solver, revoke,
};
use clap::{Args, Parser, Subcommand, builder::RangedU64ValueParser};
use color_eyre::eyre::{Result, WrapErr, bail};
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
const LOCAL_ISSUER: &str = "local";
const RELAY_IDENTITY_NAME: &str = "caudra-relay";
const ISSUER_IDENTITY_NAME: &str = "caudra-issuer";
const RELAY_COMMAND: &str = "relay";
const ISSUER_COMMAND: &str = "issuer";
const SERVE_COMMAND: &str = "serve";
const REVOKE_COMMAND: &str = "revoke";
const HELP_WORDS: [&str; 5] = ["help", "-h", "--help", "-V", "--version"];

/// The caudra connect relay: an SNI router, device tunnels, a signed API and a certificate
/// issuer, which can run on a host of its own.
///
/// Without a subcommand it runs the relay, and `issuer` without one serves the issuer. A flag
/// whose help shows an `env` name also reads that environment variable.
#[derive(Parser)]
#[command(name = "caudra-relay", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

impl Cli {
    /// Parses the command line, reading arguments without a subcommand as the relay's, and
    /// `issuer` arguments without one as `issuer serve`'s.
    fn parse_with_default<I>(args: I) -> clap::error::Result<Self>
    where
        I: IntoIterator,
        I::Item: Into<OsString>,
    {
        let mut args = args.into_iter().map(Into::into).collect::<Vec<OsString>>();
        if !names(&args, 1, &[RELAY_COMMAND, ISSUER_COMMAND]) {
            args.insert(1, OsString::from(RELAY_COMMAND));
        } else if args[1] == ISSUER_COMMAND && !names(&args, 2, &[SERVE_COMMAND, REVOKE_COMMAND]) {
            args.insert(2, OsString::from(SERVE_COMMAND));
        }
        Self::try_parse_from(args)
    }
}

/// Whether the argument at `index` is one of `words` or asks for help.
fn names(args: &[OsString], index: usize, words: &[&str]) -> bool {
    args.get(index)
        .and_then(|arg| arg.to_str())
        .is_some_and(|arg| words.contains(&arg) || HELP_WORDS.contains(&arg))
}

#[derive(Subcommand)]
enum Command {
    /// Run the relay: the SNI router, the device tunnels and the signed API.
    Relay(Box<RelayArgs>),
    /// The device authority on a host of its own, reached only by the relay it pins.
    Issuer {
        #[command(subcommand)]
        command: IssuerCommand,
    },
}

#[derive(Subcommand)]
enum IssuerCommand {
    /// Run the issuer.
    Serve(Box<IssuerArgs>),
    /// Revoke a device's current certificate, so the device orders one for a fresh key, or with
    /// `--device` the device itself. Works while the issuer runs.
    Revoke(RevokeArgs),
}

/// Who answers device registrations and certificate orders.
#[derive(Debug, Clone, PartialEq, Eq)]
enum IssuerTarget {
    /// In this process, with the DNS token and the ACME account.
    Local,
    /// A `caudra-relay issuer` at this URL.
    Remote(Url),
}

impl FromStr for IssuerTarget {
    type Err = url::ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            LOCAL_ISSUER => Ok(Self::Local),
            url => Url::parse(url).map(Self::Remote),
        }
    }
}

#[derive(Args)]
struct RelayArgs {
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
    /// The ACME account key, PEM. Created on first start when missing. With a remote issuer
    /// it orders only the relay's own certificate.
    #[arg(long, env = "CAUDRA_RELAY_ACME_ACCOUNT")]
    acme_account: PathBuf,
    /// Contact address for the ACME account.
    #[arg(long, env = "CAUDRA_RELAY_ACME_CONTACT")]
    acme_contact: Option<String>,
    /// `local` runs the device authority in this process. An `https://` URL forwards device
    /// requests to the `caudra-relay issuer` there instead.
    #[arg(long, env = "CAUDRA_RELAY_ISSUER_URL", default_value = LOCAL_ISSUER)]
    issuer: IssuerTarget,
    /// SHA-256 of a remote issuer's certificate DER, 64 hexadecimal characters.
    #[arg(long, env = "CAUDRA_RELAY_ISSUER_CERT_SHA256")]
    issuer_cert_sha256: Option<CertPin>,
    /// The relay's identity toward a remote issuer: a self-signed certificate and its key in one
    /// PEM file, created on first start.
    #[arg(long, env = "CAUDRA_RELAY_IDENTITY")]
    identity: Option<PathBuf>,
    /// A Cloudflare API token that may edit DNS in the zone. Only a local issuer takes one.
    #[arg(long, env = "CAUDRA_RELAY_CLOUDFLARE_TOKEN", hide_env_values = true)]
    cloudflare_token: Option<String>,
    /// The Cloudflare zone that holds the relay host and the device zone. Only a local issuer
    /// takes one.
    #[arg(long, env = "CAUDRA_RELAY_CLOUDFLARE_ZONE_ID")]
    cloudflare_zone_id: Option<String>,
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
    /// Days without contact before a device is expired and its name retired. Only a local
    /// issuer reads it.
    #[arg(long, env = "CAUDRA_RELAY_INACTIVE_DAYS", default_value_t = DEFAULT_INACTIVE_AFTER.as_secs() / SECS_PER_DAY)]
    inactive_days: u64,
    /// New devices per IPv4 address or IPv6 /64 per day. An IPv6 /48 may register four times
    /// as many. Only a local issuer reads it.
    #[arg(long, env = "CAUDRA_RELAY_REGISTRATIONS_PER_IP", default_value_t = Limits::default().registrations_per_ip_per_day)]
    registrations_per_ip: u32,
    /// New devices per day from every address together. Only a local issuer reads it.
    #[arg(long, env = "CAUDRA_RELAY_REGISTRATIONS_PER_DAY", default_value_t = Limits::default().registrations_per_day)]
    registrations_per_day: u32,
    /// Certificate orders per device per week, renewals excluded. Only a local issuer reads it.
    #[arg(long, env = "CAUDRA_RELAY_ORDERS_PER_WEEK", default_value_t = Limits::default().orders_per_week)]
    orders_per_week: u32,
    /// Certificate orders across all devices per week, renewals excluded. Keep it under the
    /// CA's limit for the device zone, which is 50 at Let's Encrypt. Only a local issuer reads
    /// it.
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

#[derive(Args)]
struct IssuerArgs {
    /// The address the relay reaches the issuer at, on a private network.
    #[arg(long, env = "CAUDRA_ISSUER_LISTEN")]
    listen: SocketAddr,
    /// SHA-256 of the relay's certificate DER, 64 hexadecimal characters. All zeros admits no
    /// relay.
    #[arg(long, env = "CAUDRA_ISSUER_PEER_CERT_SHA256")]
    peer_cert_sha256: CertPin,
    /// The issuer's identity toward the relay: a self-signed certificate and its key in one PEM
    /// file, created on first start.
    #[arg(long, env = "CAUDRA_ISSUER_IDENTITY")]
    identity: PathBuf,
    /// The SQLite registry of devices, names, certificates and quotas.
    #[arg(long, env = "CAUDRA_ISSUER_DB")]
    db: PathBuf,
    /// The zone under which each device gets the address `<name>.<zone>`.
    #[arg(long, env = "CAUDRA_ISSUER_DEVICE_ZONE", default_value = DEFAULT_DEVICE_ZONE)]
    device_zone: String,
    /// The ACME directory URL of the certificate authority.
    #[arg(long, env = "CAUDRA_ISSUER_ACME_DIRECTORY", default_value = LETS_ENCRYPT_DIRECTORY)]
    acme_directory: String,
    /// The ACME account key that orders device certificates, PEM. Created on first start when
    /// missing.
    #[arg(long, env = "CAUDRA_ISSUER_ACME_ACCOUNT")]
    acme_account: PathBuf,
    /// Contact address for the ACME account.
    #[arg(long, env = "CAUDRA_ISSUER_ACME_CONTACT")]
    acme_contact: Option<String>,
    /// A Cloudflare API token that may edit DNS in the device zone.
    #[arg(long, env = "CAUDRA_ISSUER_CLOUDFLARE_TOKEN", hide_env_values = true)]
    cloudflare_token: String,
    /// The Cloudflare zone that holds the device zone.
    #[arg(long, env = "CAUDRA_ISSUER_CLOUDFLARE_ZONE_ID")]
    cloudflare_zone_id: String,
    /// Address of the Prometheus `/metrics` and `/healthz` listener.
    #[arg(long, default_value = "127.0.0.1:9091")]
    metrics: SocketAddr,
    /// Seconds a shutdown waits for requests and orders in flight.
    #[arg(
        long,
        env = "CAUDRA_ISSUER_DRAIN_SECS",
        default_value_t = DEFAULT_DRAIN.as_secs(),
        value_parser = clap::value_parser!(u64).range(0..=MAX_DRAIN.as_secs()),
    )]
    drain_secs: u64,
    /// Days without contact before a device is expired and its name retired.
    #[arg(long, env = "CAUDRA_ISSUER_INACTIVE_DAYS", default_value_t = DEFAULT_INACTIVE_AFTER.as_secs() / SECS_PER_DAY)]
    inactive_days: u64,
    /// New devices per IPv4 address or IPv6 /64 per day, by the address the relay saw. An IPv6
    /// /48 may register four times as many.
    #[arg(long, env = "CAUDRA_ISSUER_REGISTRATIONS_PER_IP", default_value_t = Limits::default().registrations_per_ip_per_day)]
    registrations_per_ip: u32,
    /// New devices per day from every address together, by the addresses the relay reports.
    #[arg(long, env = "CAUDRA_ISSUER_REGISTRATIONS_PER_DAY", default_value_t = Limits::default().registrations_per_day)]
    registrations_per_day: u32,
    /// Certificate orders per device per week, renewals excluded.
    #[arg(long, env = "CAUDRA_ISSUER_ORDERS_PER_WEEK", default_value_t = Limits::default().orders_per_week)]
    orders_per_week: u32,
    /// Certificate orders across all devices per week, renewals excluded. Keep it under the
    /// CA's limit for the device zone, which is 50 at Let's Encrypt.
    #[arg(long, env = "CAUDRA_ISSUER_NEW_CERTIFICATES_PER_WEEK", default_value_t = Limits::default().new_certificates_per_week)]
    new_certificates_per_week: u32,
}

#[derive(Args)]
struct RevokeArgs {
    /// The device's id or name.
    target: String,
    /// Revoke the device and retire its name, not only its certificate. The relay drops its
    /// tunnel at the next sync, and the device can never register again under that key.
    #[arg(long)]
    device: bool,
    /// The issuer's SQLite registry.
    #[arg(long, env = "CAUDRA_ISSUER_DB")]
    db: PathBuf,
    /// The ACME account key that ordered the certificate, PEM.
    #[arg(long, env = "CAUDRA_ISSUER_ACME_ACCOUNT")]
    acme_account: PathBuf,
    /// The ACME directory URL of the certificate authority.
    #[arg(long, env = "CAUDRA_ISSUER_ACME_DIRECTORY", default_value = LETS_ENCRYPT_DIRECTORY)]
    acme_directory: String,
}

/// How the relay reaches its device authority, once its flags agree.
enum Mode {
    Local {
        cloudflare_token: String,
        cloudflare_zone_id: String,
    },
    Remote {
        url: Url,
        pin: CertPin,
        identity: PathBuf,
    },
}

impl RelayArgs {
    /// A local issuer needs the Cloudflare token, and a relay with a remote issuer refuses one,
    /// so the token never reaches its host.
    fn mode(&self) -> Result<Mode> {
        match self.issuer.clone() {
            IssuerTarget::Local => {
                let (Some(cloudflare_token), Some(cloudflare_zone_id)) = (
                    self.cloudflare_token.clone(),
                    self.cloudflare_zone_id.clone(),
                ) else {
                    bail!(
                        "a local issuer needs --cloudflare-token (CAUDRA_RELAY_CLOUDFLARE_TOKEN) and --cloudflare-zone-id (CAUDRA_RELAY_CLOUDFLARE_ZONE_ID)"
                    );
                };
                Ok(Mode::Local {
                    cloudflare_token,
                    cloudflare_zone_id,
                })
            }
            IssuerTarget::Remote(url) => {
                if self.cloudflare_token.is_some() || self.cloudflare_zone_id.is_some() {
                    bail!(
                        "a relay with a remote issuer holds no Cloudflare token: remove CAUDRA_RELAY_CLOUDFLARE_TOKEN and CAUDRA_RELAY_CLOUDFLARE_ZONE_ID, which only the issuer needs"
                    );
                }
                let Some(pin) = self.issuer_cert_sha256 else {
                    bail!(
                        "a remote issuer needs --issuer-cert-sha256 (CAUDRA_RELAY_ISSUER_CERT_SHA256)"
                    );
                };
                let Some(identity) = self.identity.clone() else {
                    bail!("a remote issuer needs --identity (CAUDRA_RELAY_IDENTITY)");
                };
                Ok(Mode::Remote { url, pin, identity })
            }
        }
    }

    fn limits(&self) -> Limits {
        Limits {
            registrations_per_ip_per_day: self.registrations_per_ip,
            registrations_per_day: self.registrations_per_day,
            orders_per_week: self.orders_per_week,
            new_certificates_per_week: self.new_certificates_per_week,
            api_requests_per_ip_per_minute: self.api_requests_per_ip,
            registration_attempts_per_ip_per_hour: self.registration_attempts_per_ip,
            max_connections: self.max_connections,
            connections_per_ip: self.connections_per_ip,
            streams_per_device: self.streams_per_device,
            streams_per_client: self.streams_per_client,
            bandwidth_per_device: self.bandwidth_per_device,
            idle_timeout: Duration::from_secs(self.idle_secs),
        }
    }

    fn acme_account(&self) -> AcmeAccount {
        AcmeAccount {
            directory: self.acme_directory.clone(),
            key_file: self.acme_account.clone(),
            contact: self.acme_contact.clone(),
        }
    }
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
    let cli = Cli::parse_with_default(env::args_os()).unwrap_or_else(|error| error.exit());
    match cli.command {
        Command::Relay(args) => run_relay(*args).await,
        Command::Issuer {
            command: IssuerCommand::Serve(args),
        } => run_issuer(*args).await,
        Command::Issuer {
            command: IssuerCommand::Revoke(args),
        } => run_revoke(args).await,
    }
}

async fn run_relay(args: RelayArgs) -> Result<()> {
    let mode = args.mode()?;
    let registry = Registry::open(&args.db)
        .wrap_err_with(|| format!("opening the registry {}", args.db.display()))?;
    let http = reqwest::Client::builder().timeout(HTTP_TIMEOUT).build()?;
    let mut config = RelayConfig::new(args.relay_host.clone(), args.device_zone.clone());
    config.limits = args.limits();
    config.drain = Duration::from_secs(args.drain_secs);
    config.inactive_after = Duration::from_secs(args.inactive_days * SECS_PER_DAY);
    let shutdown = shutdown_signal()?;
    let relay = match mode {
        Mode::Local {
            cloudflare_token,
            cloudflare_zone_id,
        } => {
            let dns = Arc::new(CloudflareDns::new(
                http.clone(),
                cloudflare_token,
                cloudflare_zone_id,
                Some(args.relay_host.clone()),
                args.device_zone.clone(),
            ));
            let issuer = AcmeIssuer::spawn(
                args.acme_account(),
                Solver::Dns(Challenges::new(dns, registry.clone())),
                http,
            );
            Relay::start_local(config, registry, issuer).await?
        }
        Mode::Remote { url, pin, identity } => {
            let identity = Identity::load_or_create(&identity, RELAY_IDENTITY_NAME)
                .wrap_err_with(|| format!("loading the relay identity {}", identity.display()))?;
            if pin.is_unset() {
                warn!(
                    "the issuer pin is all zeros, so every device request answers busy until it is set"
                );
            }
            let remote = RemoteIssuer::new(url, &identity, pin)?;
            let challenges = Arc::new(AlpnChallenges::default());
            let own = OwnCertificate {
                issuer: AcmeIssuer::spawn(
                    args.acme_account(),
                    Solver::TlsAlpn(Arc::clone(&challenges)),
                    http,
                ),
                challenges: Some(challenges),
            };
            Relay::start(config, registry, DeviceAuthority::Remote(remote), own).await?
        }
    };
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

async fn run_issuer(args: IssuerArgs) -> Result<()> {
    let identity = Identity::load_or_create(&args.identity, ISSUER_IDENTITY_NAME)
        .wrap_err_with(|| format!("loading the issuer identity {}", args.identity.display()))?;
    let registry = Registry::open(&args.db)
        .wrap_err_with(|| format!("opening the registry {}", args.db.display()))?;
    let http = reqwest::Client::builder().timeout(HTTP_TIMEOUT).build()?;
    let dns = Arc::new(CloudflareDns::new(
        http.clone(),
        args.cloudflare_token,
        args.cloudflare_zone_id,
        None,
        args.device_zone.clone(),
    ));
    let issuer = AcmeIssuer::spawn(
        AcmeAccount {
            directory: args.acme_directory,
            key_file: args.acme_account,
            contact: args.acme_contact,
        },
        Solver::Dns(Challenges::new(dns, registry.clone())),
        http,
    );
    let limits = Limits {
        registrations_per_ip_per_day: args.registrations_per_ip,
        registrations_per_day: args.registrations_per_day,
        orders_per_week: args.orders_per_week,
        new_certificates_per_week: args.new_certificates_per_week,
        ..Limits::default()
    };
    let config = AuthorityConfig::new(
        args.device_zone,
        &limits,
        Duration::from_secs(args.inactive_days * SECS_PER_DAY),
    );
    let authority = Authority::start(config, registry, issuer).await?;
    tokio::spawn(Arc::clone(&authority).maintain());
    let server = IssuerServer::new(
        authority,
        &identity,
        args.peer_cert_sha256,
        Duration::from_secs(args.drain_secs),
    )?;
    let shutdown = shutdown_signal()?;
    let listener = TcpListener::bind(args.listen)
        .await
        .wrap_err_with(|| format!("listening on {}", args.listen))?;
    let metrics = TcpListener::bind(args.metrics)
        .await
        .wrap_err_with(|| format!("listening for metrics on {}", args.metrics))?;
    let metrics_router = server.metrics_router();
    tokio::spawn(async move {
        if let Err(error) = axum::serve(metrics, metrics_router).await {
            warn!(%error, "metrics listener failed");
        }
    });
    info!(listen = %args.listen, metrics = %args.metrics, "issuer listening");
    server.serve(listener, shutdown).await;
    Ok(())
}

/// Opens the ACME account first, so nothing is marked when it cannot revoke. Then marks the
/// revocation in the registry, which the relay mirrors at its next sync, and revokes the
/// marked certificates with the CA. Run again, it finishes what the CA did not confirm.
async fn run_revoke(args: RevokeArgs) -> Result<()> {
    if !args.db.is_file() {
        bail!("the registry {} does not exist", args.db.display());
    }
    let account = AcmeAccount {
        directory: args.acme_directory,
        key_file: args.acme_account,
        contact: None,
    };
    let http = reqwest::Client::builder().timeout(HTTP_TIMEOUT).build()?;
    let revoker = AcmeRevoker::open(&account, http).await.wrap_err_with(|| {
        format!(
            "opening the ACME account {}, nothing was revoked",
            account.key_file.display()
        )
    })?;
    let registry = Registry::open(&args.db)
        .wrap_err_with(|| format!("opening the registry {}", args.db.display()))?;
    let revocation = match args.device {
        true => Revocation::Device,
        false => Revocation::Certificate,
    };
    let revoked = revoke(&registry, &revoker, args.target, revocation).await?;
    let (device, name) = (&revoked.device.id, &revoked.device.name);
    if !revoked.marked {
        info!(
            device,
            name, "finished the revocations the certificate authority had not confirmed"
        );
    }
    let unconfirmed: Vec<_> = revoked
        .answers
        .iter()
        .filter_map(|answer| answer.outcome.as_ref().err().map(|error| (answer, error)))
        .collect();
    for (answer, error) in &unconfirmed {
        warn!(device, name, cert_id = answer.cert_id, %error, "the certificate authority did not revoke the certificate");
    }
    if !unconfirmed.is_empty() {
        bail!(
            "the registry marks {name} revoked, but the certificate authority did not confirm {} of its certificates. Run the same command again to retry. The issuer also retries every few minutes",
            unconfirmed.len()
        );
    }
    info!(
        device,
        name,
        certificates = revoked.answers.len(),
        "revoked with the certificate authority"
    );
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
    use test_case::test_case;

    use super::{Cli, Command, IssuerCommand, Mode};

    const PROGRAM: &str = "caudra-relay";
    const RELAY: &str = "relay";
    const ISSUER: &str = "issuer";
    const SERVE: &str = "serve";
    const REVOKE: &str = "revoke";
    const DEVICE: &str = "--device";
    const DEVICE_NAME: &str = "quiet-otter-7f3k";
    const REVOKE_REQUIRED: [&str; 4] = ["--db", "issuer.db", "--acme-account", "account.pem"];
    const RELAY_REQUIRED: [&str; 4] = ["--db", "relay.db", "--acme-account", "account.pem"];
    const CLOUDFLARE: [&str; 4] = [
        "--cloudflare-token",
        "token",
        "--cloudflare-zone-id",
        "zone",
    ];
    const REMOTE: [&str; 6] = [
        "--issuer",
        "https://10.20.0.3:8443",
        "--issuer-cert-sha256",
        ZERO_PIN,
        "--identity",
        "identity.pem",
    ];
    const ISSUER_REQUIRED: [&str; 14] = [
        "--listen",
        "10.20.0.3:8443",
        "--peer-cert-sha256",
        ZERO_PIN,
        "--identity",
        "identity.pem",
        "--db",
        "issuer.db",
        "--acme-account",
        "account.pem",
        "--cloudflare-token",
        "token",
        "--cloudflare-zone-id",
        "zone",
    ];
    const ZERO_PIN: &str = "0000000000000000000000000000000000000000000000000000000000000000";
    const PLACEHOLDER_PIN: &str = "REPLACE_WITH_RELAY_CERT_SHA256";
    const ZERO: &str = "0";
    const ONE: &str = "1";

    fn parse<'a>(args: impl IntoIterator<Item = &'a str>) -> clap::error::Result<Cli> {
        Cli::parse_with_default([PROGRAM].into_iter().chain(args))
    }

    fn relay_mode(cli: Cli) -> color_eyre::Result<Mode> {
        match cli.command {
            Command::Relay(args) => args.mode(),
            Command::Issuer { .. } => panic!("expected the relay"),
        }
    }

    #[test_case("--max-connections" ; "max_connections")]
    #[test_case("--connections-per-ip" ; "connections_per_ip")]
    #[test_case("--streams-per-device" ; "streams_per_device")]
    #[test_case("--streams-per-client" ; "streams_per_client")]
    fn connection_and_stream_caps_refuse_zero(flag: &str) {
        let with = |value| {
            RELAY_REQUIRED
                .into_iter()
                .chain(CLOUDFLARE)
                .chain([flag, value])
        };
        assert!(parse(with(ZERO)).is_err());
        assert!(parse(with(ONE)).is_ok());
    }

    #[test_case(&[] ; "bare")]
    #[test_case(&[RELAY] ; "subcommand")]
    fn the_relay_runs_with_or_without_its_subcommand(subcommand: &[&str]) {
        let cli = parse(
            subcommand
                .iter()
                .copied()
                .chain(RELAY_REQUIRED)
                .chain(CLOUDFLARE),
        )
        .unwrap();
        assert!(matches!(relay_mode(cli).unwrap(), Mode::Local { .. }));
    }

    #[test]
    fn a_local_issuer_needs_the_cloudflare_token() {
        assert!(relay_mode(parse(RELAY_REQUIRED).unwrap()).is_err());
    }

    #[test]
    fn a_remote_issuer_takes_no_cloudflare_token() {
        let remote = parse(RELAY_REQUIRED.into_iter().chain(REMOTE)).unwrap();
        assert!(matches!(relay_mode(remote).unwrap(), Mode::Remote { .. }));
        let with_token = parse(RELAY_REQUIRED.into_iter().chain(REMOTE).chain(CLOUDFLARE)).unwrap();
        assert!(relay_mode(with_token).is_err());
    }

    #[test_case(2 ; "pin")]
    #[test_case(4 ; "identity")]
    fn a_remote_issuer_needs_its_pin_and_the_relay_identity(dropped: usize) {
        let mut remote = REMOTE.to_vec();
        remote.drain(dropped..dropped + 2);
        let cli = parse(RELAY_REQUIRED.into_iter().chain(remote)).unwrap();
        assert!(relay_mode(cli).is_err());
    }

    #[test_case(&[ISSUER] ; "bare")]
    #[test_case(&[ISSUER, SERVE] ; "subcommand")]
    fn the_issuer_serves_with_or_without_its_subcommand(subcommand: &[&str]) {
        let cli = parse(subcommand.iter().copied().chain(ISSUER_REQUIRED)).unwrap();
        assert!(matches!(
            cli.command,
            Command::Issuer {
                command: IssuerCommand::Serve(_)
            }
        ));
    }

    #[test_case(&[] ; "certificate")]
    #[test_case(&[DEVICE] ; "device")]
    fn revoke_takes_a_device_and_needs_only_the_registry_and_account(device: &[&str]) {
        let cli = parse(
            [ISSUER, REVOKE, DEVICE_NAME]
                .into_iter()
                .chain(device.iter().copied())
                .chain(REVOKE_REQUIRED),
        )
        .unwrap();
        let Command::Issuer {
            command: IssuerCommand::Revoke(args),
        } = cli.command
        else {
            panic!("expected revoke");
        };
        assert_eq!(args.target, DEVICE_NAME);
        assert_eq!(args.device, !device.is_empty());
    }

    #[test]
    fn the_issuer_starts_with_an_all_zero_pin_and_refuses_a_placeholder() {
        assert!(parse([ISSUER].into_iter().chain(ISSUER_REQUIRED)).is_ok());
        let placeholder = ISSUER_REQUIRED.map(|arg| {
            if arg == ZERO_PIN {
                PLACEHOLDER_PIN
            } else {
                arg
            }
        });
        assert!(parse([ISSUER].into_iter().chain(placeholder)).is_err());
    }
}
