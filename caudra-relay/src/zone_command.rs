//! `caudra-relay dns plan` and `caudra-relay dns apply`, and the DNS host flags every command
//! shares.

use std::{
    collections::HashSet,
    io::{self, Write},
    iter,
    net::{Ipv4Addr, Ipv6Addr},
    time::Duration,
};

use caudra_connect::api::DEFAULT_DEVICE_ZONE;
use caudra_relay::dns::{
    Location, RelayAddresses, Relays, ZoneAccess, ZoneApi, ZoneSpec, at_or_below, below, diff,
    digest, is_dns_label, is_lets_encrypt_account, overlap, plan,
};
use clap::{Args, Subcommand, ValueEnum};
use color_eyre::eyre::{Result, WrapErr, bail};
use url::Url;

pub const DEFAULT_DNS_ZONE: &str = "caudra.net";
const DNS_ENV: &str = "CAUDRA_DNS";
const RELAY_LABEL: &str = "relay";
const NOT_AN_ACCOUNT: &str = "expected a production Let's Encrypt account URL, https://acme-v02.api.letsencrypt.org/acme/acct/<number>";
const HOSTS_OVERLAP: &str =
    "the relay host and the device zone must not be equal or lie one below the other";
const OUTSIDE_ZONE: &str = "the DNS host lists a record outside the zone, so its credentials address another zone. Check the zone id or domain. Nothing was changed";
const PLAN_CHANGED: &str = "the zone no longer matches the plan you reviewed, so nothing was changed. Review the changes above and apply their plan instead";
const APPLY_STOPPED: &str =
    "a change failed, so the changes after it, deletes included, were not made";
const STILL_DIFFERS: &str = "every change was made, but the zone still differs";
const DEVICE_ZONE_OUTSIDE_DOMAIN: &str = "with the porkbun DNS provider, the device zone must lie below --dns-zone, the registered domain whose records Porkbun's API addresses";
const LOCATION_FORMAT: &str =
    "expected <id>=<ipv4>,<ipv6>, with the id a lower-case DNS label such as eu";
const LOCATION_TWICE: &str = "a location is named twice";
const APEX_LOCATION_REQUIRED: &str =
    "--apex-redirect with --location needs --apex-location, the location whose relay serves it";
const APEX_LOCATION_UNKNOWN: &str = "--apex-location names no --location";
const APEX_LOCATION_SINGLE: &str = "--apex-location picks a --location relay, so it needs --location instead of --relay-ipv4 and --relay-ipv6";
const APEX_LOCATION_UNUSED: &str =
    "--apex-location names where --apex-redirect points, so it needs --apex-redirect";
const NOT_A_PULL_REQUEST: &str = "expected the https URL of a Public Suffix List pull request";
const HTTPS: &str = "https";
const LOCATION_SEPARATOR: char = '=';
const ADDRESS_SEPARATOR: char = ',';

/// Which DNS host holds the zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DnsHost {
    Cloudflare,
    Porkbun,
}

/// One command's DNS host and credentials, before they are checked. An empty value counts as
/// unset.
pub struct DnsFlags<'a> {
    pub provider: DnsHost,
    /// The prefix of the command's environment variables, for error messages.
    pub env_prefix: &'a str,
    pub cloudflare_token: Option<&'a str>,
    pub cloudflare_zone_id: Option<&'a str>,
    pub porkbun_api_key: Option<&'a str>,
    pub porkbun_secret_api_key: Option<&'a str>,
    pub domain: &'a str,
}

impl DnsFlags<'_> {
    fn values(&self) -> [Option<&str>; 4] {
        [
            self.cloudflare_token,
            self.cloudflare_zone_id,
            self.porkbun_api_key,
            self.porkbun_secret_api_key,
        ]
        .map(|value| value.filter(|value| !value.is_empty()))
    }

    pub fn any_set(&self) -> bool {
        self.values().iter().any(Option::is_some)
    }

    /// The chosen host's credentials, or an error naming the flags it still needs.
    pub fn access(&self) -> Result<ZoneAccess> {
        let prefix = self.env_prefix;
        let [
            cloudflare_token,
            cloudflare_zone_id,
            api_key,
            secret_api_key,
        ] = self.values();
        match self.provider {
            DnsHost::Cloudflare => {
                let (Some(token), Some(zone_id)) = (cloudflare_token, cloudflare_zone_id) else {
                    bail!(
                        "the cloudflare DNS provider needs --cloudflare-token ({prefix}_CLOUDFLARE_TOKEN) and --cloudflare-zone-id ({prefix}_CLOUDFLARE_ZONE_ID)"
                    );
                };
                Ok(ZoneAccess::Cloudflare {
                    token: token.to_owned(),
                    zone_id: zone_id.to_owned(),
                })
            }
            DnsHost::Porkbun => {
                let (Some(api_key), Some(secret_api_key)) = (api_key, secret_api_key) else {
                    bail!(
                        "the porkbun DNS provider needs --porkbun-api-key ({prefix}_PORKBUN_API_KEY) and --porkbun-secret-api-key ({prefix}_PORKBUN_SECRET_API_KEY)"
                    );
                };
                Ok(ZoneAccess::Porkbun {
                    api_key: api_key.to_owned(),
                    secret_api_key: secret_api_key.to_owned(),
                    domain: self.domain.to_owned(),
                })
            }
        }
    }
}

#[derive(Subcommand)]
pub enum DnsCommand {
    /// Print the changes that would make the zone match and the plan's digest, and change
    /// nothing.
    Plan(Box<ZoneArgs>),
    /// Make the changes of the plan `dns plan` printed, then list the zone again and fail unless
    /// it matches. Refuses when the zone no longer gives that plan.
    Apply(Box<ApplyArgs>),
}

#[derive(Args)]
pub struct ApplyArgs {
    #[command(flatten)]
    zone: ZoneArgs,
    /// The digest `caudra-relay dns plan` printed for the changes you reviewed.
    #[arg(long = "plan", env = "CAUDRA_DNS_PLAN")]
    plan_digest: String,
}

/// The zone the relay needs. Every record outside it is deleted, except NS, SOA, the issuer's
/// `_acme-challenge` TXT records, and each device name's CNAME to `_relay.<device zone>`, or to
/// `_relay.<location>.<device zone>` with a relay per location.
#[derive(Args)]
pub struct ZoneArgs {
    /// The DNS host that holds the zone.
    #[arg(long, env = "CAUDRA_DNS_PROVIDER", value_enum, default_value_t = DnsHost::Cloudflare)]
    dns_provider: DnsHost,
    /// A Cloudflare API token with DNS Edit on the zone. SSL and Certificates Read lets the plan
    /// check Universal SSL.
    #[arg(long, env = "CAUDRA_DNS_CLOUDFLARE_TOKEN", hide_env_values = true)]
    cloudflare_token: Option<String>,
    /// The Cloudflare zone id.
    #[arg(long, env = "CAUDRA_DNS_CLOUDFLARE_ZONE_ID")]
    cloudflare_zone_id: Option<String>,
    /// A Porkbun API key with DNS access to the domain.
    #[arg(long, env = "CAUDRA_DNS_PORKBUN_API_KEY", hide_env_values = true)]
    porkbun_api_key: Option<String>,
    /// The secret of the Porkbun API key.
    #[arg(
        long,
        env = "CAUDRA_DNS_PORKBUN_SECRET_API_KEY",
        hide_env_values = true
    )]
    porkbun_secret_api_key: Option<String>,
    /// The zone, a registered domain.
    #[arg(long, env = "CAUDRA_DNS_ZONE", default_value = DEFAULT_DNS_ZONE)]
    zone: String,
    /// The zone under which each device gets the address `<label>.<name>.<zone>`.
    #[arg(long, env = "CAUDRA_DNS_DEVICE_ZONE", default_value = DEFAULT_DEVICE_ZONE)]
    device_zone: String,
    /// The relay's own host. Defaults to `relay.<zone>`.
    #[arg(long, env = "CAUDRA_DNS_RELAY_HOST")]
    relay_host: Option<String>,
    /// The relay's floating IPv4 address, for a single relay at the relay host.
    #[arg(
        long,
        env = "CAUDRA_DNS_RELAY_IPV4",
        required_unless_present = "locations",
        conflicts_with = "locations"
    )]
    relay_ipv4: Option<Ipv4Addr>,
    /// The relay's floating IPv6 address, for a single relay at the relay host.
    #[arg(
        long,
        env = "CAUDRA_DNS_RELAY_IPV6",
        required_unless_present = "locations",
        conflicts_with = "locations"
    )]
    relay_ipv6: Option<Ipv6Addr>,
    /// A relay of its own for a location, as `<id>=<ipv4>,<ipv6>`, at `<id>.<relay host>` for
    /// the device addresses `<label>.<name>.<id>.<device zone>`. Repeat it per location, or separate them
    /// with spaces in the environment variable. Replaces --relay-ipv4 and --relay-ipv6.
    #[arg(
        long = "location",
        env = "CAUDRA_DNS_LOCATIONS",
        value_delimiter = ' ',
        value_parser = parse_location
    )]
    locations: Vec<Location>,
    /// The location whose relay serves the apex redirect, with --location and
    /// --apex-redirect.
    #[arg(long, env = "CAUDRA_DNS_APEX_LOCATION")]
    apex_location: Option<String>,
    /// The issuer's production Let's Encrypt account URL, the only account CAA lets issue for
    /// device names.
    #[arg(long, env = "CAUDRA_DNS_ACME_ACCOUNT_URL", value_parser = lets_encrypt_account)]
    acme_account_url: String,
    /// Publish the relay's addresses at the zone apex too, for a relay started with
    /// --apex-host and --apex-redirect, the --apex-location relay's with --location. This only
    /// adds the A and AAAA records.
    #[arg(long, env = "CAUDRA_DNS_APEX_REDIRECT")]
    apex_redirect: bool,
    /// The Public Suffix List pull request that adds the device zone, published as the TXT
    /// record `_psl.<device zone>` the list's reviewers check.
    #[arg(long, env = "CAUDRA_DNS_PSL_PULL", value_parser = psl_pull)]
    psl_pull: Option<String>,
}

impl ZoneArgs {
    fn dns(&self) -> DnsFlags<'_> {
        DnsFlags {
            provider: self.dns_provider,
            env_prefix: DNS_ENV,
            cloudflare_token: self.cloudflare_token.as_deref(),
            cloudflare_zone_id: self.cloudflare_zone_id.as_deref(),
            porkbun_api_key: self.porkbun_api_key.as_deref(),
            porkbun_secret_api_key: self.porkbun_secret_api_key.as_deref(),
            domain: &self.zone,
        }
    }

    /// The desired zone, with every relay host and device zone, a location's included, inside
    /// it and apart.
    fn spec(&self) -> Result<ZoneSpec> {
        let zone = host_name(&self.zone);
        let device_zone = host_name(&self.device_zone);
        let relay_host = self
            .relay_host
            .as_deref()
            .map_or_else(|| format!("{RELAY_LABEL}.{zone}"), host_name);
        let (relays, apex) = self.relays()?;
        let ids: Vec<&str> = match &relays {
            Relays::Single(_) => Vec::new(),
            Relays::Regional(locations) => locations
                .iter()
                .map(|location| location.id.as_str())
                .collect(),
        };
        let within = |parent: &str| -> Vec<String> {
            iter::once(parent.to_owned())
                .chain(ids.iter().map(|id| format!("{id}.{parent}")))
                .collect()
        };
        let (relay_hosts, device_zones) = (within(&relay_host), within(&device_zone));
        for name in device_zones.iter().chain(&relay_hosts) {
            if !below(name, &zone) {
                bail!("{name} is not a name below the zone {zone}");
            }
        }
        if relay_hosts
            .iter()
            .any(|host| device_zones.iter().any(|devices| overlap(host, devices)))
        {
            bail!(HOSTS_OVERLAP);
        }
        Ok(ZoneSpec {
            zone,
            device_zone,
            relay_host,
            relays,
            acme_account_url: self.acme_account_url.clone(),
            apex,
            psl_pull: self.psl_pull.clone(),
        })
    }

    /// The relays, one or a relay per location, and the one the apex points at when it
    /// redirects.
    fn relays(&self) -> Result<(Relays, Option<RelayAddresses>)> {
        if let (Some(ipv4), Some(ipv6)) = (self.relay_ipv4, self.relay_ipv6) {
            if self.apex_location.is_some() {
                bail!(APEX_LOCATION_SINGLE);
            }
            let relay = RelayAddresses { ipv4, ipv6 };
            let apex = self.apex_redirect.then(|| relay.clone());
            return Ok((Relays::Single(relay), apex));
        }
        let mut ids = HashSet::new();
        if !self
            .locations
            .iter()
            .all(|location| ids.insert(location.id.as_str()))
        {
            bail!(LOCATION_TWICE);
        }
        let apex = match (&self.apex_location, self.apex_redirect) {
            (None, false) => None,
            (None, true) => bail!(APEX_LOCATION_REQUIRED),
            (Some(_), false) => bail!(APEX_LOCATION_UNUSED),
            (Some(id), true) => match self.locations.iter().find(|location| location.id == *id) {
                Some(location) => Some(location.addresses.clone()),
                None => bail!("{APEX_LOCATION_UNKNOWN}: {id}"),
            },
        };
        Ok((Relays::Regional(self.locations.clone()), apex))
    }
}

/// A location's relay as `<id>=<ipv4>,<ipv6>`.
fn parse_location(text: &str) -> Result<Location, &'static str> {
    let (id, addresses) = text.split_once(LOCATION_SEPARATOR).ok_or(LOCATION_FORMAT)?;
    let (ipv4, ipv6) = addresses
        .split_once(ADDRESS_SEPARATOR)
        .ok_or(LOCATION_FORMAT)?;
    if !is_dns_label(id) {
        return Err(LOCATION_FORMAT);
    }
    Ok(Location {
        id: id.to_owned(),
        addresses: RelayAddresses {
            ipv4: ipv4.parse().map_err(|_| LOCATION_FORMAT)?,
            ipv6: ipv6.parse().map_err(|_| LOCATION_FORMAT)?,
        },
    })
}

fn host_name(name: &str) -> String {
    name.trim().trim_end_matches('.').to_ascii_lowercase()
}

fn psl_pull(url: &str) -> Result<String, &'static str> {
    match Url::parse(url) {
        Ok(parsed) if parsed.scheme() == HTTPS => Ok(url.to_owned()),
        _ => Err(NOT_A_PULL_REQUEST),
    }
}

fn lets_encrypt_account(url: &str) -> Result<String, &'static str> {
    match is_lets_encrypt_account(url) {
        true => Ok(url.to_owned()),
        false => Err(NOT_AN_ACCOUNT),
    }
}

/// Porkbun addresses records by registered domain, so the device zone must lie below it.
pub fn check_device_zone(provider: DnsHost, device_zone: &str, domain: &str) -> Result<()> {
    if provider == DnsHost::Porkbun && !below(device_zone, domain) {
        bail!("{DEVICE_ZONE_OUTSIDE_DOMAIN}: {device_zone} is not below {domain}");
    }
    Ok(())
}

/// What `dns` does with the plan.
enum Action<'a> {
    Plan,
    /// Make the changes, if the plan's digest is this one.
    Apply(&'a str),
}

/// Checks every flag, then prints the plan, and with `apply` makes its changes. Fails when a
/// change fails or the zone still differs afterwards.
pub async fn run(command: DnsCommand, http_timeout: Duration) -> Result<()> {
    let (args, action) = match &command {
        DnsCommand::Plan(args) => (args.as_ref(), Action::Plan),
        DnsCommand::Apply(apply) => (&apply.zone, Action::Apply(&apply.plan_digest)),
    };
    let spec = args.spec()?;
    let access = args.dns().access()?;
    let http = reqwest::Client::builder().timeout(http_timeout).build()?;
    let zone = access.connect(http);
    for notice in zone.notices().await {
        eprintln!("warning: {notice}");
    }
    execute(zone.as_ref(), &spec, action, &mut io::stdout()).await
}

/// Plans against the zone's records as listed now. Applying stops at the first change that
/// fails, so no record is deleted unless every record that replaces it is in place.
async fn execute(
    zone: &dyn ZoneApi,
    spec: &ZoneSpec,
    action: Action<'_>,
    out: &mut dyn Write,
) -> Result<()> {
    let desired = spec.records(zone.min_ttl());
    let live = zone
        .list()
        .await
        .wrap_err_with(|| format!("listing the records of {}", spec.zone))?;
    if let Some(outside) = live
        .iter()
        .find(|listed| !at_or_below(&listed.record.name, &spec.zone))
    {
        bail!(
            "{OUTSIDE_ZONE}: {} is not in {}",
            outside.record.name,
            spec.zone
        );
    }
    let aliases = spec.aliases();
    let changes = diff(&desired, &live, &aliases);
    if changes.is_empty() {
        writeln!(out, "{} matches, nothing to change", spec.zone)?;
        return Ok(());
    }
    for change in &changes {
        writeln!(out, "{change}")?;
    }
    let planned = digest(&changes);
    writeln!(out, "{} changes, plan {planned}", changes.len())?;
    let reviewed = match action {
        Action::Plan => {
            writeln!(
                out,
                "nothing changed. To make these changes, run caudra-relay dns apply --plan {planned}"
            )?;
            return Ok(());
        }
        Action::Apply(reviewed) => reviewed,
    };
    if reviewed != planned {
        bail!("{PLAN_CHANGED}: plan {reviewed} is now plan {planned}");
    }
    for (made, change) in changes.iter().enumerate() {
        if let Err(error) = change.apply(zone).await {
            writeln!(out, "failed: {change}: {error}")?;
            for skipped in &changes[made + 1..] {
                writeln!(out, "not done: {skipped}")?;
            }
            bail!("{APPLY_STOPPED}: made {made} of {} changes", changes.len());
        }
        writeln!(out, "done: {change}")?;
    }
    let left = plan(zone, &desired, &aliases)
        .await
        .wrap_err_with(|| format!("listing the records of {} again", spec.zone))?;
    for change in &left {
        writeln!(out, "still differs: {change}")?;
    }
    if !left.is_empty() {
        bail!(
            "{STILL_DIFFERS}: {} changes left in {}",
            left.len(),
            spec.zone
        );
    }
    writeln!(out, "made {} changes, {} matches", changes.len(), spec.zone)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use caudra_relay::dns::{
        ALIAS, CAA, CNAME, Location, NS, Record, RecordData, RelayAddresses, Relays, ZoneApi,
        ZoneSpec, diff, digest, fake::FakeZone, plan,
    };
    use clap::Parser;
    use color_eyre::eyre::Result;
    use test_case::test_case;

    use super::{
        APEX_LOCATION_REQUIRED, APEX_LOCATION_SINGLE, APEX_LOCATION_UNKNOWN, APEX_LOCATION_UNUSED,
        APPLY_STOPPED, Action, DEVICE_ZONE_OUTSIDE_DOMAIN, DnsCommand, DnsFlags, DnsHost,
        HOSTS_OVERLAP, LOCATION_TWICE, OUTSIDE_ZONE, PLAN_CHANGED, ZoneArgs, check_device_zone,
        execute,
    };

    const ACCOUNT: &str = "https://acme-v02.api.letsencrypt.org/acme/acct/1";
    const REQUIRED: [&str; 6] = [
        "--relay-ipv4",
        "192.0.2.1",
        "--relay-ipv6",
        "2001:db8::1",
        "--acme-account-url",
        ACCOUNT,
    ];
    const ZONE: &str = "caudra.net";
    const DEVICE_ZONE: &str = "d.caudra.net";
    const RELAY_HOST: &str = "relay.caudra.net";
    const SECRET: &str = "credential-value-7f3k";
    const APEX_REDIRECT: &str = "--apex-redirect";
    const PORKBUN_PARKING: &str = "pixie.porkbun.com";
    const PORKBUN_NS: &str = "curitiba.porkbun.com";
    const PORKBUN_SPF: &str = "v=spf1 include:_spf.porkbun.com ~all";
    const PORKBUN_MX: [&str; 2] = ["fwd1.porkbun.com", "fwd2.porkbun.com"];
    const PORKBUN_MX_PRIORITY: [u16; 2] = [10, 20];
    const CHALLENGE: &str = "_acme-challenge.quiet-otter-7f3k.d.caudra.net";
    const CHALLENGE_VALUE: &str = "challenge-digest";
    const STRAY: &str = "www.caudra.net";
    const DMARC: &str = "_dmarc.caudra.net";
    const ELSEWHERE: &str = "www.example.org";
    const STALE_PLAN: &str = "00000000000000000000000000000000";
    const NOT_DONE: &str = "not done: - ";
    const TTL: u32 = 600;
    const STRAY_IPV4: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 9);
    const LOCATION: &str = "--location";
    const APEX_LOCATION: &str = "--apex-location";
    const EU_RELAY: &str = "eu=192.0.2.1,2001:db8::1";
    const US_RELAY: &str = "us=198.51.100.1,2001:db8::2";
    const EU: &str = "eu";
    const EU_IPV4: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
    const EU_IPV6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);
    const US_IPV4: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 1);
    const US_IPV6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 2);
    const EU_CHALLENGE: &str = "_acme-challenge.quiet-otter-7f3k.eu.d.caudra.net";
    const EU_DEVICE: &str = "quiet-otter-7f3k.eu.d.caudra.net";
    const EU_ALIAS_TARGET: &str = "_relay.eu.d.caudra.net";
    const PSL_PULL: &str = "https://github.com/publicsuffix/list/pull/1";

    #[derive(Parser)]
    struct Dns {
        #[command(subcommand)]
        command: DnsCommand,
    }

    /// Parses `dns plan` with the required flags, each overridden by `extra`.
    fn zone_args(extra: &[&str]) -> clap::error::Result<ZoneArgs> {
        let required = REQUIRED
            .chunks(2)
            .filter(|pair| !extra.contains(&pair[0]))
            .flatten();
        parse_plan(required.chain(extra.iter()))
    }

    fn parse_plan<'a>(args: impl Iterator<Item = &'a &'a str>) -> clap::error::Result<ZoneArgs> {
        let dns = Dns::try_parse_from(["dns", "plan"].iter().chain(args))?;
        match dns.command {
            DnsCommand::Plan(args) => Ok(*args),
            DnsCommand::Apply(apply) => Ok(apply.zone),
        }
    }

    /// Parses `dns plan` with the regional form's flags instead of the relay's addresses.
    fn regional_args(extra: &[&str]) -> clap::error::Result<ZoneArgs> {
        let account = ["--acme-account-url", ACCOUNT];
        parse_plan(account.iter().chain(extra))
    }

    fn flags(provider: DnsHost, values: [Option<&str>; 4]) -> DnsFlags<'_> {
        let [
            cloudflare_token,
            cloudflare_zone_id,
            porkbun_api_key,
            porkbun_secret_api_key,
        ] = values;
        DnsFlags {
            provider,
            env_prefix: "CAUDRA_TEST",
            cloudflare_token,
            cloudflare_zone_id,
            porkbun_api_key,
            porkbun_secret_api_key,
            domain: ZONE,
        }
    }

    fn record(name: &str, data: RecordData) -> Record {
        Record::new(name, TTL, data)
    }

    fn other(name: &str, kind: &str, content: &str) -> Record {
        record(
            name,
            RecordData::Other {
                kind: kind.into(),
                content: content.into(),
            },
        )
    }

    /// The zone Porkbun parks a new domain with, a CNAME on the relay host, an issuer's
    /// challenge and a stray record.
    fn parked() -> Vec<Record> {
        let mut records = vec![
            other(ZONE, ALIAS, PORKBUN_PARKING),
            other(&format!("*.{ZONE}"), CNAME, PORKBUN_PARKING),
            other(RELAY_HOST, CNAME, PORKBUN_PARKING),
            other(ZONE, NS, PORKBUN_NS),
            record(ZONE, RecordData::Txt(PORKBUN_SPF.into())),
            record(CHALLENGE, RecordData::Txt(CHALLENGE_VALUE.into())),
            record(STRAY, RecordData::A(STRAY_IPV4)),
        ];
        records.extend(
            PORKBUN_MX
                .iter()
                .zip(PORKBUN_MX_PRIORITY)
                .map(|(exchange, priority)| {
                    record(
                        ZONE,
                        RecordData::Mx {
                            priority,
                            exchange: (*exchange).into(),
                        },
                    )
                }),
        );
        records
    }

    fn apex_spec() -> ZoneSpec {
        zone_args(&[APEX_REDIRECT]).unwrap().spec().unwrap()
    }

    async fn current_plan(zone: &FakeZone, spec: &ZoneSpec) -> String {
        let desired = spec.records(zone.min_ttl());
        digest(&diff(
            &desired,
            &zone.list().await.unwrap(),
            &spec.aliases(),
        ))
    }

    async fn run_on(zone: &FakeZone, spec: &ZoneSpec, action: Action<'_>) -> (Result<()>, String) {
        let mut out = Vec::new();
        let result = execute(zone, spec, action, &mut out).await;
        (result, String::from_utf8(out).unwrap())
    }

    #[test_case(DnsHost::Cloudflare, [Some(SECRET), Some(SECRET), None, None], true ; "cloudflare")]
    #[test_case(DnsHost::Cloudflare, [Some(SECRET), None, None, None], false ; "cloudflare_without_zone")]
    #[test_case(DnsHost::Cloudflare, [None, None, Some(SECRET), Some(SECRET)], false ; "cloudflare_with_porkbun_keys")]
    #[test_case(DnsHost::Porkbun, [None, None, Some(SECRET), Some(SECRET)], true ; "porkbun")]
    #[test_case(DnsHost::Porkbun, [None, None, Some(SECRET), Some("")], false ; "porkbun_empty_secret")]
    #[test_case(DnsHost::Porkbun, [Some(SECRET), Some(SECRET), None, None], false ; "porkbun_with_cloudflare_token")]
    fn a_provider_needs_its_own_credentials(
        provider: DnsHost,
        values: [Option<&str>; 4],
        accepted: bool,
    ) {
        let access = flags(provider, values).access();
        assert_eq!(access.is_ok(), accepted);
        if let Err(error) = access {
            assert!(!format!("{error:?}").contains(SECRET));
        }
    }

    #[test]
    fn the_relay_host_defaults_to_relay_under_the_zone() {
        let spec = zone_args(&["--zone", "Caudra.net."])
            .unwrap()
            .spec()
            .unwrap();
        assert_eq!(spec.zone, ZONE);
        assert_eq!(spec.relay_host, RELAY_HOST);
    }

    #[test_case(&["--device-zone", "d.example.net"] ; "device_zone_elsewhere")]
    #[test_case(&["--relay-host", "caudra.net"] ; "relay_host_at_apex")]
    #[test_case(&["--relay-host", "relay.notcaudra.net"] ; "relay_host_sharing_a_suffix")]
    fn names_must_lie_below_the_zone(extra: &[&str]) {
        assert!(zone_args(extra).unwrap().spec().is_err());
    }

    #[test_case(&["--relay-host", DEVICE_ZONE] ; "relay_host_is_the_device_zone")]
    #[test_case(&["--relay-host", "relay.d.caudra.net"] ; "relay_host_in_the_device_zone")]
    #[test_case(&["--device-zone", "d.relay.caudra.net"] ; "device_zone_below_the_relay_host")]
    fn the_relay_host_and_device_zone_must_not_overlap(extra: &[&str]) {
        let refused = zone_args(extra).unwrap().spec().unwrap_err();
        assert_eq!(refused.to_string(), HOSTS_OVERLAP);
    }

    #[test_case(DnsHost::Porkbun, DEVICE_ZONE, None ; "porkbun_below")]
    #[test_case(DnsHost::Porkbun, "d.example.net", Some(DEVICE_ZONE_OUTSIDE_DOMAIN) ; "porkbun_elsewhere")]
    #[test_case(DnsHost::Porkbun, ZONE, Some(DEVICE_ZONE_OUTSIDE_DOMAIN) ; "porkbun_the_domain")]
    #[test_case(DnsHost::Cloudflare, "d.example.net", None ; "cloudflare_addresses_records_by_zone_id")]
    fn porkbun_needs_the_device_zone_below_its_domain(
        provider: DnsHost,
        device_zone: &str,
        error: Option<&str>,
    ) {
        let checked = check_device_zone(provider, device_zone, ZONE);
        assert_eq!(
            checked
                .err()
                .is_some_and(|refused| refused.to_string().starts_with(error.unwrap_or_default())),
            error.is_some()
        );
    }

    #[test_case(&["--acme-account-url", "https://acme-staging-v02.api.letsencrypt.org/acme/acct/1"] ; "staging_account")]
    #[test_case(&["--relay-ipv4", "2001:db8::1"] ; "ipv6_as_ipv4")]
    #[test_case(&["--dns-provider", "route53"] ; "unknown_provider")]
    #[test_case(&["--psl-pull", "github.com/publicsuffix/list/pull/1"] ; "psl_pull_without_scheme")]
    fn refuses_bad_flags(extra: &[&str]) {
        assert!(zone_args(extra).is_err());
    }

    #[test]
    fn the_psl_pull_request_reaches_the_spec() {
        let spec = zone_args(&["--psl-pull", PSL_PULL])
            .unwrap()
            .spec()
            .unwrap();
        assert_eq!(spec.psl_pull.as_deref(), Some(PSL_PULL));
    }

    #[test_case(&[], false ; "relay_only")]
    #[test_case(&[APEX_REDIRECT], true ; "apex_redirect")]
    fn the_apex_follows_the_flag(extra: &[&str], apex_redirect: bool) {
        assert_eq!(
            zone_args(extra).unwrap().spec().unwrap().apex.is_some(),
            apex_redirect
        );
    }

    #[tokio::test]
    async fn apply_makes_the_reviewed_plan_and_the_zone_converges() {
        let zone = FakeZone::with(parked());
        let spec = apex_spec();
        let (planned, _) = run_on(&zone, &spec, Action::Plan).await;
        planned.unwrap();
        assert_eq!(zone.snapshot(), parked());

        let reviewed = current_plan(&zone, &spec).await;
        let (applied, _) = run_on(&zone, &spec, Action::Apply(&reviewed)).await;
        applied.unwrap();

        assert_eq!(
            plan(&zone, &spec.records(zone.min_ttl()), &spec.aliases())
                .await
                .unwrap(),
            Vec::new()
        );
        let kept = zone.snapshot();
        assert!(kept.contains(&record(CHALLENGE, RecordData::Txt(CHALLENGE_VALUE.into()))));
        assert!(kept.contains(&other(ZONE, NS, PORKBUN_NS)));
        assert!(
            !kept
                .iter()
                .any(|kept| [ALIAS, CNAME].contains(&kept.data.kind()) || kept.name == STRAY)
        );
    }

    #[tokio::test]
    async fn a_failed_create_stops_before_any_delete() {
        let zone = FakeZone::with(parked()).refusing(DMARC);
        let spec = apex_spec();
        let reviewed = current_plan(&zone, &spec).await;

        let (applied, out) = run_on(&zone, &spec, Action::Apply(&reviewed)).await;

        assert!(applied.unwrap_err().to_string().starts_with(APPLY_STOPPED));
        assert!(out.contains(NOT_DONE));
        let kept = zone.snapshot();
        assert!(kept.contains(&record(STRAY, RecordData::A(STRAY_IPV4))));
        assert!(kept.iter().any(|kept| kept.name == format!("*.{ZONE}")));
    }

    #[tokio::test]
    async fn apply_refuses_a_plan_the_zone_no_longer_gives() {
        let zone = FakeZone::with(parked());
        let (applied, out) = run_on(&zone, &apex_spec(), Action::Apply(STALE_PLAN)).await;
        assert!(applied.unwrap_err().to_string().starts_with(PLAN_CHANGED));
        assert!(out.contains(&current_plan(&zone, &apex_spec()).await));
        assert_eq!(zone.snapshot(), parked());
    }

    #[test_case(Action::Plan ; "plan")]
    #[test_case(Action::Apply(STALE_PLAN) ; "apply")]
    #[tokio::test]
    async fn a_zone_listing_another_domain_is_refused(action: Action<'static>) {
        let foreign = vec![
            record(ELSEWHERE, RecordData::A(STRAY_IPV4)),
            record(ELSEWHERE, RecordData::Txt(PORKBUN_SPF.into())),
        ];
        let zone = FakeZone::with(foreign.clone());
        let (result, out) = run_on(&zone, &apex_spec(), action).await;
        assert!(result.unwrap_err().to_string().starts_with(OUTSIDE_ZONE));
        assert!(out.is_empty());
        assert_eq!(zone.snapshot(), foreign);
    }

    #[test_case(&[LOCATION, EU_RELAY, LOCATION, US_RELAY] ; "repeated")]
    #[test_case(&[LOCATION, "eu=192.0.2.1,2001:db8::1 us=198.51.100.1,2001:db8::2"] ; "space_separated")]
    fn locations_give_a_relay_per_location(extra: &[&str]) {
        let spec = regional_args(extra).unwrap().spec().unwrap();
        let Relays::Regional(locations) = spec.relays else {
            panic!("expected a relay per location");
        };
        assert_eq!(
            locations,
            [
                Location {
                    id: EU.into(),
                    addresses: RelayAddresses {
                        ipv4: EU_IPV4,
                        ipv6: EU_IPV6,
                    },
                },
                Location {
                    id: "us".into(),
                    addresses: RelayAddresses {
                        ipv4: US_IPV4,
                        ipv6: US_IPV6,
                    },
                },
            ]
        );
        assert_eq!(spec.apex, None);
    }

    #[test_case(&[LOCATION, EU_RELAY, "--relay-ipv4", "192.0.2.1", "--relay-ipv6", "2001:db8::1"] ; "both_forms")]
    #[test_case(&[LOCATION, EU_RELAY, "--relay-ipv4", "192.0.2.1"] ; "location_and_ipv4")]
    #[test_case(&[] ; "neither_form")]
    #[test_case(&["--relay-ipv4", "192.0.2.1"] ; "ipv4_alone")]
    #[test_case(&[LOCATION, "EU=192.0.2.1,2001:db8::1"] ; "upper_case_id")]
    #[test_case(&[LOCATION, "eu.west=192.0.2.1,2001:db8::1"] ; "dotted_id")]
    #[test_case(&[LOCATION, "eu=192.0.2.1"] ; "missing_ipv6")]
    #[test_case(&[LOCATION, "eu=2001:db8::1,192.0.2.1"] ; "swapped_addresses")]
    #[test_case(&[LOCATION, "192.0.2.1,2001:db8::1"] ; "missing_id")]
    fn exactly_one_relay_form_with_valid_locations_parses(extra: &[&str]) {
        assert!(regional_args(extra).is_err());
    }

    #[test_case(&[LOCATION, EU_RELAY, LOCATION, EU_RELAY], LOCATION_TWICE ; "location_twice")]
    #[test_case(&[LOCATION, EU_RELAY, APEX_REDIRECT], APEX_LOCATION_REQUIRED ; "redirect_without_apex_location")]
    #[test_case(&[LOCATION, EU_RELAY, APEX_REDIRECT, APEX_LOCATION, "us"], APEX_LOCATION_UNKNOWN ; "unknown_apex_location")]
    #[test_case(&[LOCATION, EU_RELAY, APEX_LOCATION, EU], APEX_LOCATION_UNUSED ; "apex_location_without_redirect")]
    #[test_case(&["--relay-ipv4", "192.0.2.1", "--relay-ipv6", "2001:db8::1", APEX_LOCATION, EU], APEX_LOCATION_SINGLE ; "apex_location_without_locations")]
    fn regional_specs_are_refused(extra: &[&str], error: &str) {
        let refused = regional_args(extra).unwrap().spec().unwrap_err();
        assert!(refused.to_string().starts_with(error), "{refused}");
    }

    #[test]
    fn the_apex_points_at_its_locations_relay() {
        let spec = regional_args(&[
            LOCATION,
            EU_RELAY,
            LOCATION,
            US_RELAY,
            APEX_REDIRECT,
            APEX_LOCATION,
            "us",
        ])
        .unwrap()
        .spec()
        .unwrap();
        assert_eq!(
            spec.apex,
            Some(RelayAddresses {
                ipv4: US_IPV4,
                ipv6: US_IPV6,
            })
        );
    }

    #[test_case(&["--device-zone", "d.example.net"] ; "device_zone_elsewhere")]
    #[test_case(&["--relay-host", DEVICE_ZONE] ; "relay_host_is_the_device_zone")]
    #[test_case(&["--relay-host", "eu.d.caudra.net"] ; "relay_host_is_a_locations_device_zone")]
    fn regional_names_lie_below_the_zone_and_apart(extra: &[&str]) {
        let args: Vec<&str> = [LOCATION, EU_RELAY].iter().chain(extra).copied().collect();
        assert!(regional_args(&args).unwrap().spec().is_err());
    }

    #[tokio::test]
    async fn the_regional_plan_keeps_a_locations_aliases_and_converges() {
        let alias = record(EU_DEVICE, RecordData::Cname(EU_ALIAS_TARGET.into()));
        let challenge = record(EU_CHALLENGE, RecordData::Txt(CHALLENGE_VALUE.into()));
        let zone = FakeZone::with(
            parked()
                .into_iter()
                .chain([alias.clone(), challenge.clone()])
                .collect(),
        );
        let spec = regional_args(&[LOCATION, EU_RELAY, LOCATION, US_RELAY])
            .unwrap()
            .spec()
            .unwrap();
        let reviewed = current_plan(&zone, &spec).await;

        let (applied, _) = run_on(&zone, &spec, Action::Apply(&reviewed)).await;

        applied.unwrap();
        let kept = zone.snapshot();
        assert!(kept.contains(&alias) && kept.contains(&challenge));
        assert!(
            !kept
                .iter()
                .any(|kept| kept.name == RELAY_HOST && kept.data.kind() != CAA)
        );
    }
}
