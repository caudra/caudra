use std::{
    env,
    ffi::OsString,
    future::Future,
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    str::FromStr,
    sync::Arc,
    time::Duration,
};

use caudra_connect::work::MAX_WORK_BITS;
use caudra_connect::{api::DEFAULT_DEVICE_ZONE, relay_side::MAX_RELAY_STREAMS};
use caudra_relay::{
    AbuseMonitor, AcmeAccount, AcmeIssuer, AcmeRevoker, AlertWebhook, AlpnChallenges, Authority,
    AuthorityConfig, CertPin, Challenges, DEFAULT_ABUSE_CONTACT, DEFAULT_ALERT_BACKOFF,
    DEFAULT_DRAIN, DEFAULT_INACTIVE_AFTER, DEFAULT_REGISTRATION_WORK_BITS, DeviceAuthority,
    Identity, IssuerServer, LETS_ENCRYPT_DIRECTORY, Limits, MAX_DRAIN, MonitorConfig,
    OwnCertificate, Registry, Relay, RelayConfig, RelayPins, RemoteIssuer, Revocation, Secret,
    Solver,
    dns::{ChallengeDns, ZoneAccess},
    revoke,
};
use clap::{ArgAction, Args, Parser, Subcommand, builder::RangedU64ValueParser};
use color_eyre::eyre::{Result, WrapErr, bail};
use socket2::{Domain, Protocol, Socket, Type};
#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};
use tokio::{
    net::{TcpListener, UdpSocket},
    signal::ctrl_c,
};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use url::Url;

use crate::{
    issuer_command::{AbuseCommand, RegistrationsArgs, SuspendArgs, UnbanArgs},
    zone_command::{DEFAULT_DNS_ZONE, DnsCommand, DnsFlags, DnsHost, check_device_zone},
};

mod issuer_command;
mod zone_command;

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
const ISSUER_SUBCOMMANDS: [&str; 6] = [
    SERVE_COMMAND,
    "revoke",
    "suspend",
    "unban",
    "registrations",
    "abuse",
];
/// Beside the relay's identity, or its registry without one: keys the client network hashes.
const CLIENT_NETWORK_KEY_FILE: &str = "client-networks.key";
/// Beside the issuer's identity, or a local issuer's registry: seals registration challenges.
const REGISTRATION_WORK_KEY_FILE: &str = "registration-work.key";
const DNS_COMMAND: &str = "dns";
const RELAY_ENV: &str = "CAUDRA_RELAY";
const ISSUER_ENV: &str = "CAUDRA_ISSUER";
const HELP_WORDS: [&str; 5] = ["help", "-h", "--help", "-V", "--version"];
const DEFAULT_RELAY_HOST: &str = "relay.caudra.net";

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
        if !names(&args, 1, &[RELAY_COMMAND, ISSUER_COMMAND, DNS_COMMAND]) {
            args.insert(1, OsString::from(RELAY_COMMAND));
        } else if args[1] == ISSUER_COMMAND && !names(&args, 2, &ISSUER_SUBCOMMANDS) {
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
    /// Keep every record of the DNS zone as the relay needs it, from an operator's machine with
    /// its own DNS credentials.
    Dns {
        #[command(subcommand)]
        command: DnsCommand,
    },
}

#[derive(Subcommand)]
enum IssuerCommand {
    /// Run the issuer.
    Serve(Box<IssuerArgs>),
    /// Revoke a device's current certificate, so the device orders one for a fresh key, or with
    /// `--device` the device itself. Works while the issuer runs.
    Revoke(RevokeArgs),
    /// Suspend a device for abuse: revoke it and its certificates, and tell its key why and whom
    /// to contact. Works while the issuer runs.
    Suspend(SuspendArgs),
    /// Lift a network's ban on registering new devices.
    Unban(UnbanArgs),
    /// Close a location to new devices, or open it again, without a restart.
    Registrations(RegistrationsArgs),
    /// Review what the abuse checks found.
    Abuse {
        #[command(subcommand)]
        command: AbuseCommand,
    },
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
    /// The zone under which each device gets the address `<label>.<name>.<zone>`. A relay for one
    /// location of a remote issuer serves `<location>.<issuer's device zone>`.
    #[arg(long, env = "CAUDRA_RELAY_DEVICE_ZONE", default_value = DEFAULT_DEVICE_ZONE)]
    device_zone: String,
    /// The relay's own host, which serves the API and the device tunnels.
    #[arg(long, env = "CAUDRA_RELAY_HOST", default_value = DEFAULT_RELAY_HOST)]
    relay_host: String,
    /// An additional host that redirects every HTTPS request to --apex-redirect.
    #[arg(long, env = "CAUDRA_RELAY_APEX_HOST", requires = "apex_redirect")]
    apex_host: Option<String>,
    /// The absolute https URL served as the apex redirect, without appending the request path.
    #[arg(long, env = "CAUDRA_RELAY_APEX_REDIRECT", requires = "apex_host")]
    apex_redirect: Option<String>,
    /// The email address the apex host's `/.well-known/security.txt` names. Without it the apex
    /// redirects that path too.
    #[arg(
        long,
        env = "CAUDRA_RELAY_APEX_SECURITY_CONTACT",
        requires = "apex_host"
    )]
    apex_security_contact: Option<String>,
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
    /// The DNS host that holds the relay host and the device zone. Only a local issuer reads
    /// it.
    #[arg(long, env = "CAUDRA_RELAY_DNS_PROVIDER", value_enum, default_value_t = DnsHost::Cloudflare)]
    dns_provider: DnsHost,
    /// A Cloudflare API token that may edit DNS in the zone. Only a local issuer on Cloudflare
    /// takes one.
    #[arg(long, env = "CAUDRA_RELAY_CLOUDFLARE_TOKEN", hide_env_values = true)]
    cloudflare_token: Option<String>,
    /// The Cloudflare zone that holds the relay host and the device zone. Only a local issuer
    /// on Cloudflare takes one.
    #[arg(long, env = "CAUDRA_RELAY_CLOUDFLARE_ZONE_ID")]
    cloudflare_zone_id: Option<String>,
    /// A Porkbun API key with DNS access to the domain. Only a local issuer on Porkbun takes
    /// one.
    #[arg(long, env = "CAUDRA_RELAY_PORKBUN_API_KEY", hide_env_values = true)]
    porkbun_api_key: Option<String>,
    /// The secret of the Porkbun API key.
    #[arg(
        long,
        env = "CAUDRA_RELAY_PORKBUN_SECRET_API_KEY",
        hide_env_values = true
    )]
    porkbun_secret_api_key: Option<String>,
    /// The registered domain that holds the relay host and the device zone, which Porkbun's
    /// API addresses records by.
    #[arg(long, env = "CAUDRA_RELAY_DNS_ZONE", default_value = DEFAULT_DNS_ZONE)]
    dns_zone: String,
    /// Addresses the TLS router listens on, and with --udp the UDP ports for client QUIC and
    /// QUIC device tunnels unless --udp-listen names others.
    #[arg(long, default_values = ["0.0.0.0:443", "[::]:443"])]
    listen: Vec<SocketAddr>,
    /// Whether to take client QUIC (HTTP/3) and QUIC device tunnels on UDP beside each TCP
    /// listener.
    #[arg(long, env = "CAUDRA_RELAY_UDP", default_value_t = true, action = ArgAction::Set)]
    udp: bool,
    /// UDP addresses to take QUIC on in place of the --listen addresses. A UDP socket on a
    /// wildcard address answers from the address the kernel picks, which QUIC clients drop
    /// when it is not the one they wrote to, so a host with several public addresses gives
    /// each address clients reach.
    #[arg(long, env = "CAUDRA_RELAY_UDP_LISTEN", value_delimiter = ',')]
    udp_listen: Vec<SocketAddr>,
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
    /// Client networks, each an IPv4 address or IPv6 /48, active for one device within any 24
    /// hours at which the issuer records a review event for the device. Clients are still
    /// admitted. At most --client-networks-per-device. [default: 32, or
    /// --client-networks-per-device when that is lower]
    #[arg(
        long,
        env = "CAUDRA_RELAY_CLIENT_NETWORKS_REVIEW_AT",
        value_parser = clap::value_parser!(u32).range(1..),
    )]
    client_networks_review_at: Option<u32>,
    /// Client networks, each an IPv4 address or IPv6 /48, that may be active for one device
    /// within any 24 hours. Clients from further networks get a TLS access_denied alert.
    #[arg(
        long,
        env = "CAUDRA_RELAY_CLIENT_NETWORKS_PER_DEVICE",
        default_value_t = Limits::default().client_networks_per_device_per_day,
        value_parser = clap::value_parser!(u32).range(1..),
    )]
    client_networks_per_device: u32,
    /// Client QUIC flows open at once, each a device and a client address.
    #[arg(
        long,
        env = "CAUDRA_RELAY_MAX_FLOWS",
        default_value_t = Limits::default().max_flows,
        value_parser = at_least_one(),
    )]
    max_flows: usize,
    /// Client QUIC flows one device may hold open at once.
    #[arg(
        long,
        env = "CAUDRA_RELAY_FLOWS_PER_DEVICE",
        default_value_t = Limits::default().flows_per_device,
        value_parser = at_least_one(),
    )]
    flows_per_device: usize,
    /// Client QUIC flows open at once per IPv4 address or IPv6 /64, to any device.
    #[arg(
        long,
        env = "CAUDRA_RELAY_FLOWS_PER_IP",
        default_value_t = Limits::default().flows_per_client,
        value_parser = at_least_one(),
    )]
    flows_per_ip: usize,
    /// QUIC handshakes and migrations one IPv4 address or IPv6 /64 may start per minute.
    #[arg(
        long,
        env = "CAUDRA_RELAY_QUIC_INITIALS_PER_IP",
        default_value_t = Limits::default().initials_per_ip_per_minute,
        value_parser = clap::value_parser!(u32).range(1..),
    )]
    quic_initials_per_ip: u32,
}

#[derive(Args)]
struct IssuerArgs {
    /// The address the relays reach the issuer at, on a private network.
    #[arg(long, env = "CAUDRA_ISSUER_LISTEN")]
    listen: SocketAddr,
    /// The relays the issuer admits, as `<location>=<sha256>` entries separated by commas, each
    /// the SHA-256 of a relay's certificate DER in 64 hexadecimal characters. A relay serves
    /// the devices at `<label>.<name>.<location>.<device zone>`. One bare `<sha256>` admits a
    /// single relay for `<label>.<name>.<device zone>`. An all-zero pin admits no relay.
    #[arg(long, env = "CAUDRA_ISSUER_RELAYS")]
    relays: RelayPins,
    /// The issuer's identity toward the relays: a self-signed certificate and its key in one
    /// PEM file, created on first start.
    #[arg(long, env = "CAUDRA_ISSUER_IDENTITY")]
    identity: PathBuf,
    /// The SQLite registry of devices, names, certificates and quotas.
    #[arg(long, env = "CAUDRA_ISSUER_DB")]
    db: PathBuf,
    /// The zone under which each device gets the address `<label>.<name>.<location>.<zone>`,
    /// or `<label>.<name>.<zone>` for a relay without a location.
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
    /// The DNS host that holds the device zone.
    #[arg(long, env = "CAUDRA_ISSUER_DNS_PROVIDER", value_enum, default_value_t = DnsHost::Cloudflare)]
    dns_provider: DnsHost,
    /// A Cloudflare API token that may edit DNS in the device zone.
    #[arg(long, env = "CAUDRA_ISSUER_CLOUDFLARE_TOKEN", hide_env_values = true)]
    cloudflare_token: Option<String>,
    /// The Cloudflare zone that holds the device zone.
    #[arg(long, env = "CAUDRA_ISSUER_CLOUDFLARE_ZONE_ID")]
    cloudflare_zone_id: Option<String>,
    /// A Porkbun API key with DNS access to the domain.
    #[arg(long, env = "CAUDRA_ISSUER_PORKBUN_API_KEY", hide_env_values = true)]
    porkbun_api_key: Option<String>,
    /// The secret of the Porkbun API key.
    #[arg(
        long,
        env = "CAUDRA_ISSUER_PORKBUN_SECRET_API_KEY",
        hide_env_values = true
    )]
    porkbun_secret_api_key: Option<String>,
    /// The registered domain that holds the device zone, which Porkbun's API addresses records
    /// by.
    #[arg(long, env = "CAUDRA_ISSUER_DNS_ZONE", default_value = DEFAULT_DNS_ZONE)]
    dns_zone: String,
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
    /// New devices per IPv4 address or IPv6 /64 per day, by the address the relay saw. An
    /// IPv6 /48 may register four times as many.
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
    /// Leading zero bits of SHA-256 a new device key's registration work needs. Each bit
    /// doubles the work.
    #[arg(
        long,
        env = "CAUDRA_ISSUER_REGISTRATION_WORK_BITS",
        default_value_t = DEFAULT_REGISTRATION_WORK_BITS,
        value_parser = clap::value_parser!(u8).range(0..=i64::from(MAX_WORK_BITS)),
    )]
    registration_work_bits: u8,
    /// Where a suspended device's owner appeals, which the device shows.
    #[arg(long, env = "CAUDRA_ISSUER_ABUSE_CONTACT", default_value = DEFAULT_ABUSE_CONTACT)]
    abuse_contact: String,
    /// A URL that receives each abuse event as JSON: event, device, source, detail and action.
    #[arg(long, env = "CAUDRA_ISSUER_ABUSE_WEBHOOK", hide_env_values = true)]
    abuse_webhook: Option<Url>,
    /// A plaintext or CSV list of malicious URLs, fetched hourly. A live device a listed URL
    /// names is suspended. Repeat for more feeds, or separate them with spaces.
    #[arg(
        long = "abuse-feed",
        env = "CAUDRA_ISSUER_ABUSE_FEEDS",
        value_delimiter = ' '
    )]
    abuse_feeds: Vec<Url>,
    /// A Google Web Risk API key. With one, every live device's site is looked up every 6
    /// hours, and an hour and a day after its first certificate.
    #[arg(long, env = "CAUDRA_ISSUER_WEB_RISK_KEY", hide_env_values = true)]
    web_risk_key: Option<String>,
    /// A urlscan.io API key. With one, scans of device names are searched every 15 minutes.
    #[arg(long, env = "CAUDRA_ISSUER_URLSCAN_KEY", hide_env_values = true)]
    urlscan_key: Option<String>,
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
    Local(ZoneAccess),
    Remote {
        url: Url,
        pin: CertPin,
        identity: PathBuf,
    },
}

impl RelayArgs {
    /// A local issuer needs its DNS provider's credentials, and a relay with a remote issuer
    /// refuses any, so they never reach its host.
    fn mode(&self) -> Result<Mode> {
        let dns = DnsFlags {
            provider: self.dns_provider,
            env_prefix: RELAY_ENV,
            cloudflare_token: self.cloudflare_token.as_deref(),
            cloudflare_zone_id: self.cloudflare_zone_id.as_deref(),
            porkbun_api_key: self.porkbun_api_key.as_deref(),
            porkbun_secret_api_key: self.porkbun_secret_api_key.as_deref(),
            domain: &self.dns_zone,
        };
        match self.issuer.clone() {
            IssuerTarget::Local => {
                check_device_zone(self.dns_provider, &self.device_zone, &self.dns_zone)?;
                Ok(Mode::Local(dns.access()?))
            }
            IssuerTarget::Remote(url) => {
                if dns.any_set() {
                    bail!(
                        "a relay with a remote issuer holds no DNS credentials: remove CAUDRA_RELAY_CLOUDFLARE_TOKEN, CAUDRA_RELAY_CLOUDFLARE_ZONE_ID, CAUDRA_RELAY_PORKBUN_API_KEY and CAUDRA_RELAY_PORKBUN_SECRET_API_KEY, which only the issuer needs"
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

    fn udp_addresses(&self) -> &[SocketAddr] {
        match (self.udp, self.udp_listen.is_empty()) {
            (false, _) => &[],
            (true, true) => &self.listen,
            (true, false) => &self.udp_listen,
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
            client_networks_review_at: self.client_networks_review_at.unwrap_or_else(|| {
                Limits::default()
                    .client_networks_review_at
                    .min(self.client_networks_per_device)
            }),
            client_networks_per_device_per_day: self.client_networks_per_device,
            max_flows: self.max_flows,
            flows_per_device: self.flows_per_device,
            flows_per_client: self.flows_per_ip,
            initials_per_ip_per_minute: self.quic_initials_per_ip,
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

#[tokio::main]
async fn main() -> Result<()> {
    color_eyre::install()?;
    let cli = Cli::parse_with_default(env::args_os()).unwrap_or_else(|error| error.exit());
    let logs = tracing_subscriber::fmt().with_env_filter(
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_FILTER)),
    );
    match cli.command {
        Command::Dns { .. }
        | Command::Issuer {
            command: IssuerCommand::Abuse { .. },
        } => logs.with_writer(io::stderr).without_time().init(),
        _ => logs.json().init(),
    }
    match cli.command {
        Command::Dns { command } => zone_command::run(command, HTTP_TIMEOUT).await,
        Command::Relay(args) => run_relay(*args).await,
        Command::Issuer {
            command: IssuerCommand::Serve(args),
        } => run_issuer(*args).await,
        Command::Issuer {
            command: IssuerCommand::Revoke(args),
        } => run_revoke(args).await,
        Command::Issuer {
            command: IssuerCommand::Suspend(args),
        } => issuer_command::suspend(args, http_client()?).await,
        Command::Issuer {
            command: IssuerCommand::Unban(args),
        } => issuer_command::unban(args).await,
        Command::Issuer {
            command: IssuerCommand::Registrations(args),
        } => issuer_command::registrations(args).await,
        Command::Issuer {
            command: IssuerCommand::Abuse { command },
        } => issuer_command::abuse(command, http_client()?).await,
    }
}

fn http_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder().timeout(HTTP_TIMEOUT).build()?)
}

/// The file `name` beside `path`.
fn beside(path: &Path, name: &str) -> PathBuf {
    path.with_file_name(name)
}

fn load_key(path: &Path) -> Result<Secret> {
    Secret::load_or_create(path).wrap_err_with(|| format!("loading the key {}", path.display()))
}

async fn run_relay(args: RelayArgs) -> Result<()> {
    let mut config = RelayConfig::new(args.relay_host.clone(), args.device_zone.clone());
    config.check_hosts()?;
    config.set_apex(args.apex_host.as_deref(), args.apex_redirect.as_deref())?;
    config.set_security_contact(args.apex_security_contact.as_deref())?;
    let mode = args.mode()?;
    config.limits = args.limits();
    config.udp = args.udp;
    config.client_network_key = Some(load_key(&beside(
        args.identity.as_deref().unwrap_or(&args.db),
        CLIENT_NETWORK_KEY_FILE,
    ))?);
    let account = args.acme_account();
    account.ensure_key().wrap_err_with(|| {
        format!(
            "creating the ACME account key {}",
            account.key_file.display()
        )
    })?;
    let registry = Registry::open(&args.db)
        .wrap_err_with(|| format!("opening the registry {}", args.db.display()))?;
    let http = reqwest::Client::builder().timeout(HTTP_TIMEOUT).build()?;
    config.drain = Duration::from_secs(args.drain_secs);
    config.inactive_after = Duration::from_secs(args.inactive_days * SECS_PER_DAY);
    let shutdown = shutdown_signal()?;
    let challenges = Arc::new(AlpnChallenges::default());
    let own = OwnCertificate {
        issuer: AcmeIssuer::spawn(
            account,
            Solver::TlsAlpn(Arc::clone(&challenges)),
            http.clone(),
        ),
        challenges,
    };
    let relay = match mode {
        Mode::Local(access) => {
            let dns = Arc::new(ChallengeDns::new(
                access.connect(http.clone()),
                http.clone(),
                &args.device_zone,
                &[String::new()],
            ));
            let issuer = AcmeIssuer::spawn(
                args.acme_account(),
                Solver::Dns(Challenges::new(dns, registry.clone())),
                http.clone(),
            );
            let mut authority_config = AuthorityConfig::from(&config);
            authority_config.work_key =
                Some(load_key(&beside(&args.db, REGISTRATION_WORK_KEY_FILE))?);
            let authority = Authority::start(authority_config, registry.clone(), issuer).await?;
            Relay::start(config, registry, DeviceAuthority::Local(authority), own).await?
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
    let udp_addresses = args.udp_addresses();
    let sockets = udp_addresses
        .iter()
        .map(|&address| bind_udp(address).wrap_err_with(|| format!("listening on UDP {address}")))
        .collect::<Result<Vec<_>>>()?;
    info!(listen = ?args.listen, udp = ?udp_addresses, metrics = %args.metrics, "relay listening");
    relay.serve(listeners, sockets, shutdown).await;
    Ok(())
}

async fn run_issuer(args: IssuerArgs) -> Result<()> {
    check_device_zone(args.dns_provider, &args.device_zone, &args.dns_zone)?;
    let access = DnsFlags {
        provider: args.dns_provider,
        env_prefix: ISSUER_ENV,
        cloudflare_token: args.cloudflare_token.as_deref(),
        cloudflare_zone_id: args.cloudflare_zone_id.as_deref(),
        porkbun_api_key: args.porkbun_api_key.as_deref(),
        porkbun_secret_api_key: args.porkbun_secret_api_key.as_deref(),
        domain: &args.dns_zone,
    }
    .access()?;
    let identity = Identity::load_or_create(&args.identity, ISSUER_IDENTITY_NAME)
        .wrap_err_with(|| format!("loading the issuer identity {}", args.identity.display()))?;
    let registry = Registry::open(&args.db)
        .wrap_err_with(|| format!("opening the registry {}", args.db.display()))?;
    let http = reqwest::Client::builder().timeout(HTTP_TIMEOUT).build()?;
    let dns = Arc::new(ChallengeDns::new(
        access.connect(http.clone()),
        http.clone(),
        &args.device_zone,
        &args.relays.locations(),
    ));
    let issuer = AcmeIssuer::spawn(
        AcmeAccount {
            directory: args.acme_directory,
            key_file: args.acme_account,
            contact: args.acme_contact,
        },
        Solver::Dns(Challenges::new(dns, registry.clone())),
        http.clone(),
    );
    let limits = Limits {
        registrations_per_ip_per_day: args.registrations_per_ip,
        registrations_per_day: args.registrations_per_day,
        orders_per_week: args.orders_per_week,
        new_certificates_per_week: args.new_certificates_per_week,
        ..Limits::default()
    };
    let mut config = AuthorityConfig::new(
        args.device_zone,
        &limits,
        Duration::from_secs(args.inactive_days * SECS_PER_DAY),
    );
    config.work_bits = args.registration_work_bits;
    config.work_key = Some(load_key(&beside(
        &args.identity,
        REGISTRATION_WORK_KEY_FILE,
    ))?);
    config.abuse_contact = args.abuse_contact;
    config.abuse_webhook = args.abuse_webhook.map(|url| AlertWebhook {
        url,
        http: http.clone(),
        backoff: DEFAULT_ALERT_BACKOFF,
    });
    let authority = Authority::start(config, registry, issuer).await?;
    tokio::spawn(Arc::clone(&authority).maintain());
    let monitor = MonitorConfig::new(args.web_risk_key, args.urlscan_key, args.abuse_feeds)?;
    tokio::spawn(AbuseMonitor::new(Arc::clone(&authority), monitor, http).run());
    let server = IssuerServer::new(
        authority,
        &identity,
        args.relays,
        Duration::from_secs(args.drain_secs),
    )
    .await?;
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

/// A UDP socket per address, IPv6 ones taking only IPv6 as the TCP listeners do.
fn bind_udp(address: SocketAddr) -> io::Result<UdpSocket> {
    let socket = Socket::new(
        Domain::for_address(address),
        Type::DGRAM,
        Some(Protocol::UDP),
    )?;
    if address.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    socket.set_nonblocking(true)?;
    socket.bind(&address.into())?;
    UdpSocket::from_std(socket.into())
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
    use std::net::SocketAddr;

    use clap::CommandFactory;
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
    const DB: [&str; 2] = ["--db", "issuer.db"];
    const DB_AND_RELAYS: [&str; 4] = ["--db", "issuer.db", "--relays", LABELED_RELAYS];
    const RELAY_REQUIRED: [&str; 4] = ["--db", "relay.db", "--acme-account", "account.pem"];
    const CLOUDFLARE: [&str; 4] = [
        "--cloudflare-token",
        "token",
        "--cloudflare-zone-id",
        "zone",
    ];
    const PORKBUN: [&str; 4] = [
        "--porkbun-api-key",
        "pk1_key",
        "--porkbun-secret-api-key",
        "sk1_secret",
    ];
    const DNS_PROVIDER: &str = "--dns-provider";
    const PORKBUN_PROVIDER: &str = "porkbun";
    const DNS: &str = "dns";
    const PLAN: &str = "plan";
    const APPLY: &str = "apply";
    const PLAN_FLAG: &str = "--plan";
    const PLAN_DIGEST: &str = "0123456789abcdef0123456789abcdef";
    const CREDENTIAL_SUFFIXES: [&str; 2] = ["-token", "-key"];
    /// A Cloudflare token and the two Porkbun keys, for the relay, the issuer and `dns plan`
    /// and `dns apply`, and the issuer's Web Risk and urlscan.io keys.
    const CREDENTIAL_FLAGS: usize = 3 * 4 + 2;
    const DNS_REQUIRED: [&str; 6] = [
        "--relay-ipv4",
        "192.0.2.1",
        "--relay-ipv6",
        "2001:db8::1",
        "--acme-account-url",
        "https://acme-v02.api.letsencrypt.org/acme/acct/1",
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
        "--relays",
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
    const LABELED_RELAYS: &str = "eu=1111111111111111111111111111111111111111111111111111111111111111,us=2222222222222222222222222222222222222222222222222222222222222222";
    const MIXED_RELAYS: &str = "1111111111111111111111111111111111111111111111111111111111111111,us=2222222222222222222222222222222222222222222222222222222222222222";
    const ZERO: &str = "0";
    const ONE: &str = "1";
    const APEX_HOST: &str = "caudra.net";
    const APEX_REDIRECT: &str = "https://caudra.ai/";
    const WILDCARD_V4: &str = "0.0.0.0:443";
    const WILDCARD_V6: &str = "[::]:443";
    const FLOATING_V4: &str = "192.0.2.1:443";
    const FLOATING_V6: &str = "[2001:db8::1]:443";
    const UDP_LISTEN: &str = "192.0.2.1:443,[2001:db8::1]:443";

    #[test_case(&[], true ; "neither")]
    #[test_case(&["--apex-host", APEX_HOST, "--apex-redirect", APEX_REDIRECT], true ; "both")]
    #[test_case(&["--apex-host", APEX_HOST], false ; "host_only")]
    #[test_case(&["--apex-redirect", APEX_REDIRECT], false ; "redirect_only")]
    fn apex_flags_require_each_other(flags: &[&str], valid: bool) {
        let result = parse(RELAY_REQUIRED.into_iter().chain(flags.iter().copied()));
        assert_eq!(result.is_ok(), valid);
    }

    fn parse<'a>(args: impl IntoIterator<Item = &'a str>) -> clap::error::Result<Cli> {
        Cli::parse_with_default([PROGRAM].into_iter().chain(args))
    }

    fn relay_mode(cli: Cli) -> color_eyre::Result<Mode> {
        match cli.command {
            Command::Relay(args) => args.mode(),
            Command::Issuer { .. } | Command::Dns { .. } => panic!("expected the relay"),
        }
    }

    #[test_case("--max-connections" ; "max_connections")]
    #[test_case("--connections-per-ip" ; "connections_per_ip")]
    #[test_case("--streams-per-device" ; "streams_per_device")]
    #[test_case("--streams-per-client" ; "streams_per_client")]
    #[test_case("--client-networks-review-at" ; "client_networks_review_at")]
    #[test_case("--client-networks-per-device" ; "client_networks_per_device")]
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

    #[test_case(&[], 32, true ; "defaults")]
    #[test_case(&["--client-networks-per-device", "16"], 16, true ; "default_review_follows_a_lower_cap")]
    #[test_case(&["--client-networks-review-at", "300", "--client-networks-per-device", "300"], 300, true ; "review_at_a_raised_cap")]
    #[test_case(&["--client-networks-review-at", "32"], 32, true ; "explicit_review_at_the_cap")]
    #[test_case(&["--client-networks-review-at", "33"], 33, false ; "explicit_review_above_the_cap")]
    fn the_review_threshold_defaults_to_at_most_the_client_network_cap(
        flags: &[&str],
        review_at: u32,
        accepted: bool,
    ) {
        let cli = parse(
            RELAY_REQUIRED
                .into_iter()
                .chain(CLOUDFLARE)
                .chain(flags.iter().copied()),
        )
        .unwrap();
        let Command::Relay(args) = cli.command else {
            panic!("expected the relay");
        };
        let limits = args.limits();
        assert_eq!(
            (limits.client_networks_review_at, limits.check().is_ok()),
            (review_at, accepted)
        );
    }

    #[test_case(&[], &[WILDCARD_V4, WILDCARD_V6] ; "listen_addresses_by_default")]
    #[test_case(&["--udp-listen", UDP_LISTEN], &[FLOATING_V4, FLOATING_V6] ; "named_addresses")]
    #[test_case(&["--udp", "false", "--udp-listen", UDP_LISTEN], &[] ; "udp_off")]
    fn udp_binds_the_named_addresses_or_else_the_listen_ones(flags: &[&str], expected: &[&str]) {
        let cli = parse(RELAY_REQUIRED.into_iter().chain(flags.iter().copied())).unwrap();
        let Command::Relay(args) = cli.command else {
            panic!("expected the relay");
        };
        let expected: Vec<SocketAddr> = expected.iter().map(|a| a.parse().unwrap()).collect();
        assert_eq!(args.udp_addresses(), expected);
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

    #[test_case(&[], false ; "no_credentials")]
    #[test_case(&CLOUDFLARE, true ; "cloudflare")]
    #[test_case(&PORKBUN, false ; "porkbun_keys_for_cloudflare")]
    #[test_case(&[DNS_PROVIDER, PORKBUN_PROVIDER], false ; "porkbun_without_keys")]
    #[test_case(&[DNS_PROVIDER, PORKBUN_PROVIDER, PORKBUN[0], PORKBUN[1], PORKBUN[2], PORKBUN[3]], true ; "porkbun")]
    fn a_local_issuer_needs_its_dns_providers_credentials(dns: &[&str], accepted: bool) {
        let cli = parse(RELAY_REQUIRED.into_iter().chain(dns.iter().copied())).unwrap();
        assert_eq!(relay_mode(cli).is_ok(), accepted);
    }

    #[test_case(&[], true ; "none")]
    #[test_case(&CLOUDFLARE, false ; "cloudflare")]
    #[test_case(&PORKBUN, false ; "porkbun")]
    fn a_remote_issuer_takes_no_dns_credentials(dns: &[&str], accepted: bool) {
        let cli = parse(
            RELAY_REQUIRED
                .into_iter()
                .chain(REMOTE)
                .chain(dns.iter().copied()),
        )
        .unwrap();
        let mode = relay_mode(cli);
        assert_eq!(mode.is_ok(), accepted);
        assert!(mode.is_err() || matches!(mode, Ok(Mode::Remote { .. })));
    }

    #[test_case(&[PLAN] ; "plan")]
    #[test_case(&[APPLY, PLAN_FLAG, PLAN_DIGEST] ; "apply")]
    fn dns_is_a_command_of_its_own(action: &[&str]) {
        let cli = parse(
            [DNS]
                .into_iter()
                .chain(action.iter().copied())
                .chain(DNS_REQUIRED),
        )
        .unwrap();
        assert!(matches!(cli.command, Command::Dns { .. }));
    }

    #[test]
    fn apply_needs_the_reviewed_plan() {
        assert!(parse([DNS, APPLY].into_iter().chain(DNS_REQUIRED)).is_err());
    }

    /// Every flag that takes a credential hides the value its environment variable holds, so
    /// `--help` never shows it.
    #[test]
    fn help_never_shows_a_credential_from_the_environment() {
        let mut pending = vec![Cli::command()];
        let mut credentials = 0;
        while let Some(command) = pending.pop() {
            for arg in command.get_arguments() {
                let long = arg.get_long().unwrap_or_default();
                if CREDENTIAL_SUFFIXES
                    .iter()
                    .any(|suffix| long.ends_with(suffix))
                {
                    credentials += 1;
                    assert!(arg.is_hide_env_values_set(), "--{long} shows its value");
                }
            }
            pending.extend(command.get_subcommands().cloned());
        }
        assert_eq!(credentials, CREDENTIAL_FLAGS);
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

    #[test_case(&["suspend", DEVICE, DEVICE_NAME, "--reason", "phishing", "--ban-network", "30"], &REVOKE_REQUIRED, true ; "suspend")]
    #[test_case(&["suspend", DEVICE, DEVICE_NAME, "--reason", "spam"], &REVOKE_REQUIRED, false ; "suspend_for_an_unknown_reason")]
    #[test_case(&["suspend", DEVICE, DEVICE_NAME, "--reason", "c2", "--ban-network", ZERO], &REVOKE_REQUIRED, false ; "ban_for_no_days")]
    #[test_case(&["suspend", DEVICE, DEVICE_NAME, "--reason", "c2"], &DB, false ; "suspend_without_the_account")]
    #[test_case(&["unban", "--network", "2001:db8:1::/48"], &DB, true ; "unban")]
    #[test_case(&["unban", "--network", "10.0.0.0/8"], &DB, false ; "unban_a_wider_network")]
    #[test_case(&["registrations", "close", "--location", "eu"], &DB_AND_RELAYS, true ; "close")]
    #[test_case(&["registrations", "open"], &DB_AND_RELAYS, true ; "open")]
    #[test_case(&["registrations", "open"], &DB, false ; "open_without_the_relays")]
    #[test_case(&["abuse", "list", "--pending", "--since", "7d"], &DB, true ; "abuse_list")]
    #[test_case(&["abuse", "resolve", "7", "--action", "ignore"], &REVOKE_REQUIRED, true ; "abuse_resolve")]
    #[test_case(&["abuse", "resolve", "7", "--action", "delete"], &REVOKE_REQUIRED, false ; "abuse_resolve_unknown_action")]
    #[test_case(&["abuse", "resume"], &DB, true ; "abuse_resume")]
    fn the_issuers_abuse_commands_parse(command: &[&str], required: &[&str], accepted: bool) {
        let args = [ISSUER]
            .into_iter()
            .chain(command.iter().copied())
            .chain(required.iter().copied());
        assert_eq!(parse(args).is_ok(), accepted);
    }

    #[test_case(&["--registration-work-bits", "4"], true ; "work_bits")]
    #[test_case(&["--registration-work-bits", "33"], false ; "too_much_work")]
    #[test_case(&["--abuse-feed", "https://feed.test/a.txt", "--abuse-feed", "https://feed.test/b.csv"], true ; "feeds")]
    #[test_case(&["--abuse-webhook", "not a url"], false ; "webhook_not_a_url")]
    fn the_issuer_takes_its_abuse_flags(flags: &[&str], accepted: bool) {
        let args = [ISSUER]
            .into_iter()
            .chain(ISSUER_REQUIRED)
            .chain(flags.iter().copied());
        assert_eq!(parse(args).is_ok(), accepted);
    }

    #[test_case(LABELED_RELAYS, true ; "labeled")]
    #[test_case(MIXED_RELAYS, false ; "mixed")]
    fn the_issuer_takes_a_relay_per_location(relays: &str, accepted: bool) {
        let args = ISSUER_REQUIRED.map(|arg| if arg == ZERO_PIN { relays } else { arg });
        assert_eq!(parse([ISSUER].into_iter().chain(args)).is_ok(), accepted);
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
