//! The issuer's abuse commands: suspend a device, lift a network ban, close or open a location
//! to new devices, and review what the abuse checks found. Each works on the registry, so it
//! takes effect while the issuer runs.

use std::{
    io::{self, Write},
    path::PathBuf,
    time::{Duration, UNIX_EPOCH},
};

use caudra_connect::api::SuspensionReason;
use caudra_relay::{
    AbuseAction, AcmeAccount, AcmeRevoker, CaRevocation, LETS_ENCRYPT_DIRECTORY, Registry,
    RelayPins, parse_network, reason_label, reason_named, revoke_queued, unix_now,
};
use clap::{Args, Subcommand, ValueEnum};
use color_eyre::eyre::{Result, WrapErr, bail};
use humantime::{format_rfc3339_seconds, parse_duration};
use tracing::{info, warn};

const REASONS: &str = "phishing, malware, c2, report, cap or other";

/// A device's id or name, and why it is suspended.
#[derive(Args)]
pub struct SuspendArgs {
    /// The device's id or name.
    #[arg(long)]
    device: String,
    /// Why: phishing, malware, c2, report, cap or other. The device hears it, with the abuse
    /// contact.
    #[arg(long, value_parser = suspension_reason)]
    reason: SuspensionReason,
    /// A note for the registry, which the device never sees.
    #[arg(long)]
    note: Option<String>,
    /// Also bans the network the device registered from, an IPv4 address or IPv6 /48, from
    /// registering new devices for this many days.
    #[arg(long, value_name = "DAYS", value_parser = clap::value_parser!(u64).range(1..))]
    ban_network: Option<u64>,
    #[command(flatten)]
    ca: CaArgs,
}

#[derive(Args)]
pub struct UnbanArgs {
    /// The banned network: an IPv4 address, or an IPv6 address or /48, which names the /48
    /// around it.
    #[arg(long, value_parser = network)]
    network: String,
    #[command(flatten)]
    registry: RegistryArgs,
}

#[derive(Clone, Copy, ValueEnum)]
enum Registrations {
    Close,
    Open,
}

#[derive(Args)]
pub struct RegistrationsArgs {
    /// Close the location to new devices, or open it again. Existing devices keep registering,
    /// ordering and renewing either way.
    #[arg(value_enum)]
    action: Registrations,
    /// The location, as `--relays` names it. Required when the relays have locations.
    #[arg(long)]
    location: Option<String>,
    /// The relays the issuer serves, as `issuer serve` takes them, which name the locations
    /// that exist.
    #[arg(long, env = "CAUDRA_ISSUER_RELAYS")]
    relays: RelayPins,
    #[command(flatten)]
    registry: RegistryArgs,
}

#[derive(Subcommand)]
pub enum AbuseCommand {
    /// List abuse events, oldest first.
    List {
        /// Only the events waiting for review.
        #[arg(long)]
        pending: bool,
        /// Only events observed this long ago or later, such as `7d` or `12h`.
        #[arg(long, value_parser = parse_duration)]
        since: Option<Duration>,
        #[command(flatten)]
        registry: RegistryArgs,
    },
    /// End the review of an event: suspend its device for the event's reason, or ignore it.
    Resolve {
        /// The event's id, as `list` shows it.
        id: i64,
        #[arg(long, value_enum)]
        action: Resolution,
        #[command(flatten)]
        ca: CaArgs,
    },
    /// Let the checks suspend devices again after too many automatic suspensions paused them.
    Resume {
        #[command(flatten)]
        registry: RegistryArgs,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Resolution {
    Suspend,
    Ignore,
}

#[derive(Args)]
pub struct RegistryArgs {
    /// The issuer's SQLite registry.
    #[arg(long, env = "CAUDRA_ISSUER_DB")]
    db: PathBuf,
}

impl RegistryArgs {
    fn open(&self) -> Result<Registry> {
        if !self.db.is_file() {
            bail!("the registry {} does not exist", self.db.display());
        }
        Registry::open(&self.db)
            .wrap_err_with(|| format!("opening the registry {}", self.db.display()))
    }
}

#[derive(Args)]
pub struct CaArgs {
    #[command(flatten)]
    registry: RegistryArgs,
    /// The ACME account key that ordered the device's certificates, PEM.
    #[arg(long, env = "CAUDRA_ISSUER_ACME_ACCOUNT")]
    acme_account: PathBuf,
    /// The ACME directory URL of the certificate authority.
    #[arg(long, env = "CAUDRA_ISSUER_ACME_DIRECTORY", default_value = LETS_ENCRYPT_DIRECTORY)]
    acme_directory: String,
}

impl CaArgs {
    /// Opens the ACME account first, so nothing is marked when it cannot revoke, then the
    /// registry.
    async fn open(&self, http: reqwest::Client) -> Result<(AcmeRevoker, Registry)> {
        let account = AcmeAccount {
            directory: self.acme_directory.clone(),
            key_file: self.acme_account.clone(),
            contact: None,
        };
        let revoker = AcmeRevoker::open(&account, http).await.wrap_err_with(|| {
            format!(
                "opening the ACME account {}, nothing was suspended",
                account.key_file.display()
            )
        })?;
        Ok((revoker, self.registry.open()?))
    }
}

fn suspension_reason(text: &str) -> Result<SuspensionReason, String> {
    reason_named(text).ok_or_else(|| format!("expected {REASONS}"))
}

fn network(text: &str) -> Result<String, String> {
    parse_network(text).map_err(|error| error.to_string())
}

/// Suspends the device: revokes it and its certificates, records why, and with `--ban-network`
/// bans its registration network. The relay closes its tunnel at its next sync.
pub async fn suspend(args: SuspendArgs, http: reqwest::Client) -> Result<()> {
    let (revoker, registry) = args.ca.open(http).await?;
    let Some(device) = registry.find(args.device.clone()).await? else {
        bail!("no device has the id or name {}", args.device);
    };
    let suspension = registry
        .suspend(device, args.reason, args.note, args.ban_network, unix_now())
        .await?;
    let (id, name) = (&suspension.device.id, &suspension.device.name);
    info!(
        device = id,
        name,
        reason = reason_label(args.reason),
        banned = suspension.banned,
        "suspended by an operator"
    );
    if args.ban_network.is_some() && suspension.banned.is_none() {
        warn!(
            device = id,
            name, "the registry holds no registration network for the device, so none was banned"
        );
    }
    let answers = revoke_queued(&registry, &revoker, Some(id.clone())).await?;
    confirm(name, &answers)
}

/// Fails when the CA did not confirm every revocation, which the issuer retries.
fn confirm(name: &str, answers: &[CaRevocation]) -> Result<()> {
    let unconfirmed: Vec<_> = answers
        .iter()
        .filter_map(|answer| answer.outcome.as_ref().err().map(|error| (answer, error)))
        .collect();
    for (answer, error) in &unconfirmed {
        warn!(name, cert_id = answer.cert_id, %error, "the certificate authority did not revoke the certificate");
    }
    if !unconfirmed.is_empty() {
        bail!(
            "the registry marks {name} suspended, but the certificate authority did not confirm {} of its certificates. The issuer retries every few minutes",
            unconfirmed.len()
        );
    }
    info!(
        name,
        certificates = answers.len(),
        "revoked with the certificate authority"
    );
    Ok(())
}

pub async fn unban(args: UnbanArgs) -> Result<()> {
    let registry = args.registry.open()?;
    match registry.unban(args.network.clone()).await? {
        true => info!(network = args.network, "lifted the ban"),
        false => warn!(network = args.network, "the network was not banned"),
    }
    Ok(())
}

pub async fn registrations(args: RegistrationsArgs) -> Result<()> {
    let location = served_location(&args.relays, args.location.as_deref())?;
    let registry = args.registry.open()?;
    let open = matches!(args.action, Registrations::Open);
    registry
        .set_registrations(location.clone(), open, unix_now())
        .await?;
    info!(location, open, "set whether the location takes new devices");
    Ok(())
}

/// The location `--location` names among those `relays` serve. The relays the issuer is
/// configured with define its locations, where the registry knows only those that hold devices.
fn served_location(relays: &RelayPins, location: Option<&str>) -> Result<String> {
    let served = relays.locations();
    match (served.as_slice(), location) {
        ([only], None | Some("")) if only.is_empty() => Ok(String::new()),
        ([only], Some(location)) if only.is_empty() => {
            bail!("the relays have no locations, so drop --location {location}")
        }
        (_, None) => bail!(
            "name the location with --location, one of: {}",
            served.join(", ")
        ),
        (_, Some(location)) if served.iter().any(|served| served == location) => {
            Ok(location.to_owned())
        }
        (_, Some(location)) => bail!(
            "the relays have no location {location}; the locations are: {}",
            served.join(", ")
        ),
    }
}

pub async fn abuse(command: AbuseCommand, http: reqwest::Client) -> Result<()> {
    match command {
        AbuseCommand::List {
            pending,
            since,
            registry,
        } => {
            let since = since.map_or(0, |since| unix_now().saturating_sub(since.as_secs()));
            let events = registry.open()?.abuse_events(pending, since).await?;
            let mut out = io::stdout().lock();
            for event in events {
                let observed =
                    format_rfc3339_seconds(UNIX_EPOCH + Duration::from_secs(event.observed_at));
                writeln!(
                    out,
                    "{}\t{observed}\t{}\t{}\t{}\t{}\t{}",
                    event.id,
                    event.action.label(),
                    event.source.label(),
                    reason_label(event.reason),
                    printable(&event.name),
                    printable(&event.detail)
                )?;
            }
            Ok(())
        }
        AbuseCommand::Resolve { id, action, ca } => {
            let suspend = matches!(action, Resolution::Suspend);
            let (revoker, registry) = match suspend {
                true => {
                    let (revoker, registry) = ca.open(http).await?;
                    (Some(revoker), registry)
                }
                false => (None, ca.registry.open()?),
            };
            let Some(resolved) = registry.resolve_abuse(id, suspend, unix_now()).await? else {
                bail!("no abuse event has the id {id}");
            };
            let event = &resolved.event;
            info!(
                event = id,
                device = event.device_id,
                name = event.name,
                action = event.action.label(),
                "resolved the abuse event"
            );
            match revoker {
                Some(revoker) if event.action == AbuseAction::Suspended => {
                    let answers =
                        revoke_queued(&registry, &revoker, Some(event.device_id.clone())).await?;
                    confirm(&event.name, &answers)
                }
                _ => Ok(()),
            }
        }
        AbuseCommand::Resume { registry } => {
            match registry.open()?.resume_auto_suspend().await? {
                true => info!("automatic suspensions resume"),
                false => info!("automatic suspensions were not paused"),
            }
            Ok(())
        }
    }
}

/// `text` with its control characters escaped, so a detail an outside service chose can
/// neither forge columns or lines nor drive the terminal.
fn printable(text: &str) -> String {
    text.chars()
        .fold(String::with_capacity(text.len()), |mut out, char| {
            match char.is_control() {
                true => out.extend(char.escape_default()),
                false => out.push(char),
            }
            out
        })
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use caudra_relay::RelayPins;

    use super::{network, printable, served_location, suspension_reason};

    const PIN: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const LOCATED: &str = "eu=1111111111111111111111111111111111111111111111111111111111111111,us=2222222222222222222222222222222222222222222222222222222222222222";
    const EU: &str = "eu";

    #[test_case("phishing", true ; "phishing")]
    #[test_case("c2", true ; "c2")]
    #[test_case("C2", false ; "upper_case")]
    #[test_case("spam", false ; "unknown")]
    fn suspend_takes_the_reasons_the_device_understands(text: &str, accepted: bool) {
        assert_eq!(suspension_reason(text).is_ok(), accepted);
    }

    #[test_case("2001:db8:1::/48", true ; "ipv6_slash_48")]
    #[test_case("2001:db8::1/64", false ; "ipv6_slash_64")]
    #[test_case("10.0.0.0/8", false ; "wider_ipv4")]
    fn unban_takes_a_registration_network(text: &str, accepted: bool) {
        assert_eq!(network(text).is_ok(), accepted);
    }

    #[test_case("https://a.test/ü", "https://a.test/ü" ; "printable")]
    #[test_case("a\tb\nc\r", "a\\tb\\nc\\r" ; "columns_and_lines")]
    #[test_case("\u{1b}[2J\u{7}\u{9b}", "\\u{1b}[2J\\u{7}\\u{9b}" ; "terminal_controls")]
    fn abuse_list_escapes_control_characters(text: &str, shown: &str) {
        assert_eq!(printable(text), shown);
    }

    #[test_case(PIN, None, Some("") ; "no_locations")]
    #[test_case(PIN, Some(""), Some("") ; "no_locations_named_empty")]
    #[test_case(PIN, Some(EU), None ; "a_location_without_locations")]
    #[test_case(LOCATED, Some(EU), Some(EU) ; "a_served_location")]
    #[test_case(LOCATED, Some("EU"), None ; "misspelled")]
    #[test_case(LOCATED, Some("ap"), None ; "unknown")]
    #[test_case(LOCATED, None, None ; "unnamed")]
    fn registrations_name_a_location_the_relays_serve(
        relays: &str,
        location: Option<&str>,
        served: Option<&str>,
    ) {
        let relays: RelayPins = relays.parse().unwrap();
        assert_eq!(served_location(&relays, location).ok().as_deref(), served);
    }
}
