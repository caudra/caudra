//! DNS-01 answers through any [`ZoneApi`], limited to the relay's own challenge records and the
//! aliases that keep device names resolving beside them, and the public-resolver checks around
//! them.

use std::{collections::HashSet, sync::Arc, time::Duration};

use async_trait::async_trait;
use http::header::ACCEPT;
use serde::Deserialize;
use tokio::time::{Instant, sleep};
use tracing::{debug, info, warn};
use url::Url;

use super::{CAA, QUOTE, Record, RecordData, TXT, ZoneApi, ZoneRecord, host_name, parse_caa};
use crate::issuer::{DnsError, DnsProvider, TxtRecord};

/// The label below the device zone, or below a location in it, that the wildcard below a device
/// name points at while the device name holds a challenge record. The `*.<device zone>`
/// wildcard, or `*.<location>.<device zone>`, answers it with the relay's addresses and no CAA.
/// The relay host would not do: its CAA allows only TLS-ALPN-01. A device label holds only
/// letters, digits and hyphens, so the label never names a device.
pub const RELAY_ALIAS_LABEL: &str = "_relay";

/// Cloudflare's public resolver, asked over DNS-over-HTTPS whether a new record is visible.
const RESOLVER: &str = "https://cloudflare-dns.com/dns-query";
const DNS_JSON: &str = "application/dns-json";
/// Hosts serve a new record within seconds, so the first look waits a little.
const PROPAGATION_FLOOR: Duration = Duration::from_secs(2);
const PROPAGATION_POLL: Duration = Duration::from_secs(2);
const CHALLENGE_PREFIX: &str = "_acme-challenge.";
const WILDCARD_PREFIX: &str = "*.";
/// The TTL challenge records and their aliases ask for, raised to the host's minimum.
const CHALLENGE_TTL: u32 = 60;
const CAA_ISSUE: &str = "issue";
const CAA_ISSUE_WILD: &str = "issuewild";
const CAA_SEPARATOR: char = ';';
const CAA_ACCOUNT: &str = "accounturi";
const CAA_METHODS: &str = "validationmethods";
const DNS_01: &str = "dns-01";

/// Changes TXT records through a [`ZoneApi`], and only `_acme-challenge.<name>.<device zone>`
/// or `_acme-challenge.<name>.<location>.<device zone>`, each with its [`ChallengeAlias`] at the
/// device name.
pub struct ChallengeDns {
    zone: Arc<dyn ZoneApi>,
    http: reqwest::Client,
    resolver: String,
    propagation: Propagation,
    alias: ChallengeAlias,
}

/// A challenge TXT at `_acme-challenge.<device name>` makes the device name an empty
/// non-terminal, so the wildcard of its location no longer answers the addresses below it
/// (RFC 4592), and resolvers may cache that empty answer. While the TXT exists, a CNAME from
/// `*.<device name>` to [`RELAY_ALIAS_LABEL`] in its location keeps them resolving to its
/// location's relay. The bare device name, which older relays pinned, serves nothing any more,
/// so its alias is always a stray.
///
/// Device names are `<name>.<location>.<device zone>` for each of `locations`, and
/// `<name>.<device zone>` for the empty location. Any other name is not a device's, so neither
/// its challenge record nor its alias is the issuer's to change.
#[derive(Debug, Clone)]
pub struct ChallengeAlias {
    device_zone: String,
    locations: Vec<String>,
}

/// A listed alias, the device label it serves, and whether a challenge record still needs it.
struct ListedAlias<'a> {
    listed: &'a ZoneRecord,
    label: String,
    needed: bool,
}

/// Why [`ChallengeDns::check_caa`] warns.
#[derive(Debug, PartialEq, Eq)]
enum CaaWarning {
    /// The device zone's CAA records, which do not bind issuance to the account and DNS-01.
    Unbound(Vec<String>),
    /// The device zone's CAA records, whose `issuewild` records let this account issue no
    /// wildcard certificate, so no device gets one.
    WildcardsBlocked(Vec<String>),
    /// CAA records at an alias target, which a CA uses for a device name during its challenge
    /// in place of the device zone's.
    AtAliasTarget {
        name: String,
        records: Vec<String>,
    },
    Unread {
        name: String,
        error: String,
    },
}

/// How [`ChallengeDns::wait_visible`] polls the resolver.
struct Propagation {
    floor: Duration,
    poll: Duration,
    deadline: Duration,
}

/// The part of a DNS JSON answer the relay reads.
#[derive(Deserialize)]
struct Resolution {
    #[serde(rename = "Answer", default)]
    answer: Vec<Answer>,
}

#[derive(Deserialize)]
struct Answer {
    data: String,
}

impl ChallengeDns {
    /// Answers challenges for the device names of `locations` under `device_zone`, the empty
    /// location for names right below it.
    pub fn new(
        zone: Arc<dyn ZoneApi>,
        http: reqwest::Client,
        device_zone: &str,
        locations: &[String],
    ) -> Self {
        let deadline = zone.propagation_deadline();
        Self {
            zone,
            http,
            resolver: RESOLVER.to_owned(),
            propagation: Propagation {
                floor: PROPAGATION_FLOOR,
                poll: PROPAGATION_POLL,
                deadline,
            },
            alias: ChallengeAlias::new(device_zone, locations),
        }
    }

    /// The device label of the challenge record `name`, or a refusal for any other name.
    fn check_name(&self, name: &str) -> Result<String, DnsError> {
        self.alias
            .challenge_label(name)
            .ok_or_else(|| DnsError::OutsideZone(name.to_owned()))
    }

    fn ttl(&self) -> u32 {
        CHALLENGE_TTL.max(self.zone.min_ttl())
    }

    /// Points the device name at the alias target, unless it already points there. A refused
    /// create counts when the alias is listed afterwards, as when a concurrent order for the
    /// same name created it first.
    async fn pin(&self, label: &str) -> Result<(), DnsError> {
        let alias = self.alias.record(label, self.ttl());
        let pinned = |listed: &[ZoneRecord]| {
            listed
                .iter()
                .any(|listed| listed.record.name == alias.name && listed.record.data == alias.data)
        };
        if pinned(&self.zone.list().await?) {
            return Ok(());
        }
        let Err(refused) = self.zone.create(&alias).await else {
            return Ok(());
        };
        match self.zone.list().await {
            Ok(listed) if pinned(&listed) => Ok(()),
            Ok(_) => Err(refused),
            Err(error) => {
                warn!(name = alias.name, %error, "listing the zone after a refused alias failed");
                Err(refused)
            }
        }
    }

    /// Deletes the aliases no challenge record needs any more, only the one of `label` when
    /// given.
    async fn unpin(&self, label: Option<&str>) -> Result<(), DnsError> {
        let listed = self.zone.list().await?;
        let strays = self
            .alias
            .aliases(&listed)
            .filter(|alias| !alias.needed && label.is_none_or(|label| label == alias.label));
        for stray in strays {
            self.zone.delete(&stray.listed.id).await?;
            info!(
                name = stray.listed.record.name,
                "removed the alias of a device name without a challenge record"
            );
        }
        Ok(())
    }

    /// The data of each record of `kind` public resolvers answer for `name`.
    async fn resolve(&self, name: &str, kind: &str) -> Result<Vec<String>, DnsError> {
        let url = Url::parse_with_params(&self.resolver, [("name", name), ("type", kind)])
            .map_err(|error| DnsError::Api(error.to_string()))?;
        let resolution: Resolution = self
            .http
            .get(url)
            .header(ACCEPT, DNS_JSON)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resolution
            .answer
            .into_iter()
            .map(|answer| answer.data)
            .collect())
    }

    /// Deletes the alias of `label` unless a challenge record still needs it, and only warns
    /// when that fails.
    async fn unpin_warning(&self, label: &str, name: &str) {
        if let Err(error) = self.unpin(Some(label)).await {
            warn!(name, %error, "removing the alias of a device name failed");
        }
    }

    /// What is wrong with the CAA records a CA would use for device names: the device zone's,
    /// and any at each location's alias target, which a CA reaches through a device name's
    /// alias first.
    async fn caa_warnings(&self, account_url: &str) -> Vec<CaaWarning> {
        let unread = |name: &str, error: DnsError| CaaWarning::Unread {
            name: name.to_owned(),
            error: error.to_string(),
        };
        let zone = self.alias.device_zone.as_str();
        let mut warnings = Vec::new();
        match self.resolve(zone, CAA).await {
            Ok(records) => {
                if !caa_binds(&records, account_url) {
                    warnings.push(CaaWarning::Unbound(records.clone()));
                }
                if wildcards_blocked(&records, account_url) {
                    warnings.push(CaaWarning::WildcardsBlocked(records));
                }
            }
            Err(error) => warnings.push(unread(zone, error)),
        }
        for target in self.alias.targets() {
            match self.resolve(&target, CAA).await {
                Ok(records) if records.is_empty() => {}
                Ok(records) => warnings.push(CaaWarning::AtAliasTarget {
                    name: target,
                    records,
                }),
                Err(error) => warnings.push(unread(&target, error)),
            }
        }
        warnings
    }

    async fn resolves(&self, name: &str, value: &str) -> Result<bool, DnsError> {
        Ok(self
            .resolve(name, TXT)
            .await?
            .iter()
            .any(|data| data.trim_matches(QUOTE) == value))
    }
}

impl ChallengeAlias {
    /// The aliases of device names in `locations` under `device_zone`, the empty location for
    /// names right below it.
    pub fn new(device_zone: &str, locations: &[String]) -> Self {
        Self {
            device_zone: host_name(device_zone),
            locations: locations
                .iter()
                .map(|location| location.to_ascii_lowercase())
                .collect(),
        }
    }

    /// `_relay.<location>.<device zone>`, or `_relay.<device zone>` for the empty location.
    fn target(&self, location: &str) -> String {
        match location {
            "" => format!("{RELAY_ALIAS_LABEL}.{}", self.device_zone),
            location => format!("{RELAY_ALIAS_LABEL}.{location}.{}", self.device_zone),
        }
    }

    /// The alias target of every location.
    fn targets(&self) -> Vec<String> {
        self.locations
            .iter()
            .map(|location| self.target(location))
            .collect()
    }

    /// The device label of `name` and its location after it, as `<name>` or
    /// `<name>.<location>`, in lower case, when `name` is a device name: one label of letters,
    /// digits and hyphens below one of the locations, in any case and with or without the final
    /// dot. Wildcards, underscore labels such as the alias target, unknown locations and deeper
    /// names never qualify.
    fn device_label(&self, name: &str) -> Option<String> {
        let name = host_name(name);
        let relative = name
            .strip_suffix(self.device_zone.as_str())?
            .strip_suffix('.')?;
        let (label, location) = relative.split_once('.').unwrap_or((relative, ""));
        let valid = !label.is_empty()
            && label
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
            && self.locations.iter().any(|known| known == location);
        valid.then(|| relative.to_owned())
    }

    /// The location of a device label [`ChallengeAlias::device_label`] returned.
    fn location(label: &str) -> &str {
        label.split_once('.').map_or("", |(_, location)| location)
    }

    /// The device label whose challenge record `name` is.
    fn challenge_label(&self, name: &str) -> Option<String> {
        self.device_label(host_name(name).strip_prefix(CHALLENGE_PREFIX)?)
    }

    fn challenge_name(&self, label: &str) -> String {
        format!("{CHALLENGE_PREFIX}{label}.{}", self.device_zone)
    }

    /// `*.<device label>.<device zone>`, which keeps every address below the device name
    /// resolving while the challenge record makes the device name an empty non-terminal.
    fn record(&self, label: &str, ttl: u32) -> Record {
        Record::new(
            &format!("{WILDCARD_PREFIX}{label}.{}", self.device_zone),
            ttl,
            RecordData::Cname(self.target(Self::location(label))),
        )
    }

    /// The device label `record` points at its location's target, when it is an alias, and
    /// whether it is the wildcard below the device name rather than the bare device name an
    /// older relay pinned.
    fn alias(&self, record: &Record) -> Option<(String, bool)> {
        let RecordData::Cname(target) = &record.data else {
            return None;
        };
        let name = host_name(&record.name);
        let (name, wildcard) = name
            .strip_prefix(WILDCARD_PREFIX)
            .map_or((name.as_str(), false), |below| (below, true));
        self.device_label(name)
            .filter(|label| host_name(target) == self.target(Self::location(label)))
            .map(|label| (label, wildcard))
    }

    /// The device label `record` points at its location's target, in either alias form.
    pub(super) fn pinned(&self, record: &Record) -> Option<String> {
        self.alias(record).map(|(label, _)| label)
    }

    /// The aliases in `listed`. A wildcard alias is needed while a challenge TXT for its device
    /// name is listed too, and a bare one never is.
    fn aliases<'a>(&'a self, listed: &'a [ZoneRecord]) -> impl Iterator<Item = ListedAlias<'a>> {
        let challenged: HashSet<String> = listed
            .iter()
            .filter(|listed| listed.record.data.kind() == TXT)
            .filter_map(|listed| self.challenge_label(&listed.record.name))
            .collect();
        listed.iter().filter_map(move |listed| {
            self.alias(&listed.record)
                .map(|(label, wildcard)| ListedAlias {
                    listed,
                    needed: wildcard && challenged.contains(&label),
                    label,
                })
        })
    }
}

/// The tag and value of each CAA record in `records`, in presentation format.
fn caa_tagged(records: &[String]) -> Vec<(String, String)> {
    records
        .iter()
        .filter_map(|record| match parse_caa(record) {
            Some(RecordData::Caa { tag, value, .. }) => Some((tag, value)),
            _ => None,
        })
        .collect()
}

/// Whether a CAA value lets only the ACME account at `account_url` issue, and only through
/// DNS-01.
fn caa_bound(value: &str, account_url: &str) -> bool {
    caa_parameter(value, CAA_ACCOUNT) == Some(account_url)
        && caa_parameter(value, CAA_METHODS)
            .is_some_and(|methods| methods.split(',').all(|method| method == DNS_01))
}

/// Whether the CAA records `records` let no ACME account but the one at `account_url` issue,
/// for device names and the wildcards below them alike, and only through DNS-01. With no `issue`
/// record any CA may issue. Without an `issuewild` record, the `issue` records govern wildcards
/// too. An `issuewild` record that names no CA lets nobody issue, which
/// [`wildcards_blocked`] reports.
fn caa_binds(records: &[String], account_url: &str) -> bool {
    let tagged = caa_tagged(records);
    let all = |wanted: &str, allowed: &dyn Fn(&str) -> bool| {
        tagged
            .iter()
            .filter(|(tag, _)| tag == wanted)
            .all(|(_, value)| allowed(value))
    };
    tagged.iter().any(|(tag, _)| tag == CAA_ISSUE)
        && all(CAA_ISSUE, &|value| caa_bound(value, account_url))
        && all(CAA_ISSUE_WILD, &|value| {
            !names_a_ca(value) || caa_bound(value, account_url)
        })
}

fn names_a_ca(value: &str) -> bool {
    value
        .split(CAA_SEPARATOR)
        .next()
        .is_some_and(|issuer| !issuer.trim().is_empty())
}

/// Whether a CAA value lets the ACME account at `account_url` issue through DNS-01: it names a
/// CA, and any account or methods it lists include them.
fn caa_permits(value: &str, account_url: &str) -> bool {
    names_a_ca(value)
        && caa_parameter(value, CAA_ACCOUNT).is_none_or(|account| account == account_url)
        && caa_parameter(value, CAA_METHODS)
            .is_none_or(|methods| methods.split(',').any(|method| method == DNS_01))
}

/// Whether `issuewild` records in `records` let no wildcard certificate be issued to the ACME
/// account at `account_url`, so every order for a device fails.
fn wildcards_blocked(records: &[String], account_url: &str) -> bool {
    let tagged = caa_tagged(records);
    let mut wild = tagged
        .iter()
        .filter(|(tag, _)| tag == CAA_ISSUE_WILD)
        .peekable();
    wild.peek().is_some() && !wild.any(|(_, value)| caa_permits(value, account_url))
}

/// The parameter `key` of a CAA value, after the issuer's domain.
fn caa_parameter<'a>(value: &'a str, key: &str) -> Option<&'a str> {
    value
        .split(CAA_SEPARATOR)
        .skip(1)
        .filter_map(|parameter| parameter.trim().split_once('='))
        .find_map(|(name, parameter)| (name == key).then_some(parameter))
}

#[async_trait]
impl DnsProvider for ChallengeDns {
    /// Points the device name at the alias target, then creates the record. A record the
    /// zone refuses takes its fresh alias with it, unless another challenge record needs it.
    async fn set_txt(&self, name: &str, value: &str) -> Result<TxtRecord, DnsError> {
        let label = self.check_name(name)?;
        self.pin(&label).await?;
        let record = Record::new(
            &self.alias.challenge_name(&label),
            self.ttl(),
            RecordData::Txt(value.to_owned()),
        );
        match self.zone.create(&record).await {
            Ok(id) => Ok(TxtRecord {
                name: record.name,
                id,
            }),
            Err(refused) => {
                self.unpin_warning(&label, name).await;
                Err(refused)
            }
        }
    }

    /// Deletes the record if the zone lists its id as this challenge record, and counts it
    /// removed when the zone lists no such id. Then deletes the alias unless another challenge
    /// record for the same device name remains. An alias left behind only warns, since the
    /// next start tries again.
    async fn remove_txt(&self, record: &TxtRecord) -> Result<(), DnsError> {
        let label = self.check_name(&record.name)?;
        let challenge = self.alias.challenge_name(&label);
        let listed = self.zone.list().await?;
        match listed.iter().find(|listed| listed.id == record.id) {
            None => debug!(
                name = record.name,
                id = record.id,
                "the challenge record is already gone"
            ),
            Some(listed) if listed.record.name == challenge && listed.record.data.kind() == TXT => {
                self.zone.delete(&record.id).await?;
            }
            Some(_) => {
                return Err(DnsError::NotChallenge {
                    id: record.id.clone(),
                    name: record.name.clone(),
                });
            }
        }
        self.unpin_warning(&label, &record.name).await;
        Ok(())
    }

    async fn remove_strays(&self) -> Result<(), DnsError> {
        self.unpin(None).await
    }

    async fn find_txt(&self, name: &str, value: &str) -> Result<Vec<TxtRecord>, DnsError> {
        self.check_name(name)?;
        let wanted = Record::new(name, 0, RecordData::Txt(value.to_owned()));
        Ok(self
            .zone
            .list()
            .await?
            .into_iter()
            .filter(|listed| listed.record.name == wanted.name && listed.record.data == wanted.data)
            .map(|listed| TxtRecord {
                name: name.to_owned(),
                id: listed.id,
            })
            .collect())
    }

    async fn wait_visible(&self, name: &str, value: &str) -> Result<(), DnsError> {
        let deadline = Instant::now() + self.propagation.deadline;
        sleep(self.propagation.floor).await;
        loop {
            match self.resolves(name, value).await {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(error) => debug!(name, %error, "asking the resolver failed"),
            }
            if Instant::now() + self.propagation.poll >= deadline {
                return Err(DnsError::NotVisible(name.to_owned()));
            }
            sleep(self.propagation.poll).await;
        }
    }

    async fn check_caa(&self, account_url: &str) {
        let zone = self.alias.device_zone.as_str();
        let warnings = self.caa_warnings(account_url).await;
        if warnings.is_empty() {
            info!(
                zone,
                "CAA binds device names to this ACME account and DNS-01"
            );
        }
        for warning in warnings {
            match warning {
                CaaWarning::Unbound(records) => warn!(
                    zone,
                    account = account_url,
                    ?records,
                    "CAA on the device zone does not bind issuance to this ACME account and DNS-01, so whoever controls the relay could get certificates for device names"
                ),
                CaaWarning::WildcardsBlocked(records) => warn!(
                    zone,
                    account = account_url,
                    ?records,
                    "CAA issuewild on the device zone does not let this ACME account issue, so every device certificate order fails. Bind issuewild to this account and DNS-01"
                ),
                CaaWarning::AtAliasTarget { name, records } => warn!(
                    name,
                    ?records,
                    "the alias target has CAA records, which a CA uses for a device name during its challenge in place of the device zone's, so orders may fail. Remove them, such as a wildcard CAA record in the device zone"
                ),
                CaaWarning::Unread { name, error } => {
                    warn!(name, error, "could not check CAA");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };

    use async_trait::async_trait;
    use tempfile::TempDir;
    use test_case::test_case;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{header, method, path, query_param},
    };

    use super::{
        CHALLENGE_TTL, CaaWarning, ChallengeAlias, ChallengeDns, DNS_JSON, Propagation,
        RELAY_ALIAS_LABEL, caa_binds, wildcards_blocked,
    };
    use crate::{
        Challenges, Registry,
        dns::{
            CAA, CNAME, Change, CloudflareDns, Record, RecordData, TXT, ZoneApi, ZoneRecord,
            fake::{FAKE_MIN_TTL, FakeZone},
        },
        issuer::{DnsError, DnsProvider, TxtRecord},
    };

    const NAME: &str = "_acme-challenge.quiet-otter-7f3k.d.caudra.net";
    const MIXED_CASE_NAME: &str = "_ACME-Challenge.Quiet-Otter-7F3K.D.Caudra.Net.";
    const LABEL: &str = "quiet-otter-7f3k";
    const DEVICE: &str = "quiet-otter-7f3k.d.caudra.net";
    const OTHER_NAME: &str = "_acme-challenge.swift-owl-9xyz.d.caudra.net";
    const OTHER_DEVICE: &str = "swift-owl-9xyz.d.caudra.net";
    const WILD_DEVICE: &str = "*.quiet-otter-7f3k.d.caudra.net";
    const WILD_OTHER_DEVICE: &str = "*.swift-owl-9xyz.d.caudra.net";
    const ALIAS_TARGET: &str = "_relay.d.caudra.net";
    const EU: &str = "eu";
    const US: &str = "us";
    const EU_NAME: &str = "_acme-challenge.quiet-otter-7f3k.eu.d.caudra.net";
    const EU_LABEL: &str = "quiet-otter-7f3k.eu";
    const EU_DEVICE: &str = "quiet-otter-7f3k.eu.d.caudra.net";
    const WILD_EU_DEVICE: &str = "*.quiet-otter-7f3k.eu.d.caudra.net";
    const EU_TARGET: &str = "_relay.eu.d.caudra.net";
    const US_TARGET: &str = "_relay.us.d.caudra.net";
    /// The ids [`FakeZone`] gives the first and second records it holds.
    const FIRST_ID: &str = "0";
    const SECOND_ID: &str = "1";
    const MISSING_ID: &str = "7";
    const CREATE_REFUSED: &str = "the host refused the alias";
    const LISTING_FAILED: &str = "the host did not list the zone";
    const VALUE: &str = "challenge-digest";
    const OTHER_VALUE: &str = "another value";
    const RESOLVER_PATH: &str = "/dns-query";
    const LONG_DEADLINE: Duration = Duration::from_secs(60 * 60);
    const HTTP_OK: u16 = 200;
    const CLOUDFLARE_TOKEN: &str = "zone-token";
    const CLOUDFLARE_ZONE: &str = "zone-id";
    const LEFT_OVER_ID: &str = "left-over";
    const DB_FILE: &str = "relay.db";
    const NOW: u64 = 1;
    const RELAY_HOST: &str = "relay.caudra.net";
    const DEVICE_ZONE: &str = "d.caudra.net";
    const ACCOUNT: &str = "https://acme-v02.api.letsencrypt.org/acme/acct/1";
    const BOUND: &str = r#"0 issue "letsencrypt.org; accounturi=https://acme-v02.api.letsencrypt.org/acme/acct/1; validationmethods=dns-01""#;
    const OTHER_ACCOUNT: &str = r#"0 issue "letsencrypt.org; accounturi=https://acme-v02.api.letsencrypt.org/acme/acct/2; validationmethods=dns-01""#;
    const ANY_METHOD: &str =
        r#"0 issue "letsencrypt.org; accounturi=https://acme-v02.api.letsencrypt.org/acme/acct/1""#;
    const ALPN_TOO: &str = r#"0 issue "letsencrypt.org; accounturi=https://acme-v02.api.letsencrypt.org/acme/acct/1; validationmethods=dns-01,tls-alpn-01""#;
    const ANY_ACCOUNT: &str = r#"0 issue "letsencrypt.org""#;
    const CAA_ISSUE_TAG: &str = "issue";
    const CAA_WILD_TAG: &str = "issuewild";
    const CAA_ISSUE_VALUE: &str = "letsencrypt.org; accounturi=https://acme-v02.api.letsencrypt.org/acme/acct/1; validationmethods=dns-01";
    const ANY_ACCOUNT_VALUE: &str = "letsencrypt.org";
    const NO_WILDCARDS: &str = r#"0 issuewild ";""#;
    const NO_WILDCARDS_EMPTY: &str = r#"0 issuewild """#;
    const BOUND_WILDCARDS: &str = r#"0 issuewild "letsencrypt.org; accounturi=https://acme-v02.api.letsencrypt.org/acme/acct/1; validationmethods=dns-01""#;
    const ANY_WILDCARDS: &str = r#"0 issuewild "letsencrypt.org""#;
    const OTHER_ACCOUNT_WILDCARDS: &str = r#"0 issuewild "letsencrypt.org; accounturi=https://acme-v02.api.letsencrypt.org/acme/acct/2""#;
    const ALPN_WILDCARDS: &str = r#"0 issuewild "letsencrypt.org; validationmethods=tls-alpn-01""#;

    /// A zone that refuses every alias it is asked to create, after creating it when `lands`,
    /// and fails every listing after that when `then_unlistable`.
    #[derive(Default)]
    struct RefusesAliases {
        zone: FakeZone,
        lands: bool,
        then_unlistable: bool,
        refused: AtomicBool,
    }

    #[async_trait]
    impl ZoneApi for RefusesAliases {
        fn min_ttl(&self) -> u32 {
            self.zone.min_ttl()
        }

        fn propagation_deadline(&self) -> Duration {
            self.zone.propagation_deadline()
        }

        async fn list(&self) -> Result<Vec<ZoneRecord>, DnsError> {
            match self.then_unlistable && self.refused.load(Ordering::Relaxed) {
                true => Err(DnsError::Api(LISTING_FAILED.into())),
                false => self.zone.list().await,
            }
        }

        async fn create(&self, record: &Record) -> Result<String, DnsError> {
            if record.data.kind() != CNAME {
                return self.zone.create(record).await;
            }
            if self.lands {
                self.zone.create(record).await?;
            }
            self.refused.store(true, Ordering::Relaxed);
            Err(DnsError::Api(CREATE_REFUSED.into()))
        }

        async fn update(&self, id: &str, record: &Record) -> Result<(), DnsError> {
            self.zone.update(id, record).await
        }

        async fn delete(&self, id: &str) -> Result<(), DnsError> {
            self.zone.delete(id).await
        }
    }

    fn challenges(zone: Arc<dyn ZoneApi>, resolver: String) -> ChallengeDns {
        ChallengeDns {
            resolver,
            propagation: Propagation {
                floor: Duration::ZERO,
                poll: Duration::ZERO,
                deadline: Duration::ZERO,
            },
            ..ChallengeDns::new(zone, reqwest::Client::new(), DEVICE_ZONE, &no_location())
        }
    }

    fn no_location() -> Vec<String> {
        vec![String::new()]
    }

    fn regions() -> Vec<String> {
        vec![EU.into(), US.into()]
    }

    fn regional(zone: Arc<dyn ZoneApi>, resolver: String) -> ChallengeDns {
        ChallengeDns {
            alias: ChallengeAlias::new(DEVICE_ZONE, &regions()),
            ..challenges(zone, resolver)
        }
    }

    fn offline() -> ChallengeDns {
        challenges(Arc::new(FakeZone::default()), RESOLVER_PATH.into())
    }

    fn ttl() -> u32 {
        CHALLENGE_TTL.max(FAKE_MIN_TTL)
    }

    fn txt(name: &str, value: &str) -> Record {
        Record::new(name, ttl(), RecordData::Txt(value.into()))
    }

    fn cname(name: &str, target: &str) -> Record {
        Record::new(name, ttl(), RecordData::Cname(target.into()))
    }

    fn alias(name: &str) -> Record {
        cname(name, ALIAS_TARGET)
    }

    #[test_case("_acme-challenge.relay.caudra.net", None ; "relay_host")]
    #[test_case(NAME, Some(LABEL) ; "device")]
    #[test_case(MIXED_CASE_NAME, Some(LABEL) ; "mixed_case_and_final_dot")]
    #[test_case("_acme-challenge.quiet-otter-7f3k.d.caudra.net.", Some(LABEL) ; "final_dot")]
    #[test_case("_acme-challenge.a.b.d.caudra.net", None ; "nested_device")]
    #[test_case("_acme-challenge.d.caudra.net", None ; "zone_apex")]
    #[test_case("_acme-challenge._relay.d.caudra.net", None ; "alias_target")]
    #[test_case("_acme-challenge._RELAY.d.caudra.net", None ; "alias_target_upper_case")]
    #[test_case("_acme-challenge.*.d.caudra.net", None ; "wildcard")]
    #[test_case("_acme-challenge._acme-challenge.d.caudra.net", None ; "challenge_label")]
    #[test_case("_acme-challenge.quiet_otter.d.caudra.net", None ; "underscore_label")]
    #[test_case("_acme-challenge._acme-challenge.quiet-otter-7f3k.d.caudra.net", None ; "nested_challenge")]
    #[test_case("quiet-otter-7f3k.d.caudra.net", None ; "not_a_challenge")]
    #[test_case("_acme-challenge.caudra.net", None ; "parent_zone")]
    fn only_device_challenge_records_may_change(name: &str, label: Option<&str>) {
        assert_eq!(offline().check_name(name).ok().as_deref(), label);
    }

    #[test_case(DEVICE, ALIAS_TARGET, true ; "device_to_target")]
    #[test_case(WILD_DEVICE, ALIAS_TARGET, true ; "wildcard_below_the_device_to_target")]
    #[test_case("*.Quiet-Otter-7F3K.D.Caudra.Net.", "_Relay.D.Caudra.Net.", true ; "wildcard_in_mixed_case")]
    #[test_case(WILD_DEVICE, RELAY_HOST, false ; "wildcard_to_relay_host")]
    #[test_case("*.*.d.caudra.net", ALIAS_TARGET, false ; "double_wildcard")]
    #[test_case("x.quiet-otter-7f3k.d.caudra.net", ALIAS_TARGET, false ; "address_below_the_device")]
    #[test_case(DEVICE, RELAY_HOST, false ; "device_to_relay_host")]
    #[test_case(DEVICE, "elsewhere.example.net", false ; "device_elsewhere")]
    #[test_case("www.caudra.net", ALIAS_TARGET, false ; "outside_the_device_zone")]
    #[test_case("a.b.d.caudra.net", ALIAS_TARGET, false ; "nested_device")]
    #[test_case(DEVICE_ZONE, ALIAS_TARGET, false ; "zone_apex")]
    #[test_case(ALIAS_TARGET, ALIAS_TARGET, false ; "the_target_itself")]
    #[test_case("*.d.caudra.net", ALIAS_TARGET, false ; "wildcard")]
    #[test_case("_RELAY.d.caudra.net", ALIAS_TARGET, false ; "the_target_in_upper_case")]
    #[test_case("Quiet-Otter-7F3K.D.Caudra.Net.", "_Relay.D.Caudra.Net.", true ; "mixed_case_and_final_dot")]
    fn only_device_names_pointing_at_the_target_are_aliases(
        name: &str,
        target: &str,
        pinned: bool,
    ) {
        assert_eq!(
            ChallengeAlias::new(DEVICE_ZONE, &no_location())
                .pinned(&cname(name, target))
                .is_some(),
            pinned
        );
    }

    #[test]
    fn the_alias_target_is_the_reserved_label_in_the_device_zone() {
        let aliases = ChallengeAlias::new("D.Caudra.Net.", &no_location());
        assert_eq!(
            aliases.targets(),
            [format!("{RELAY_ALIAS_LABEL}.{DEVICE_ZONE}")]
        );
        assert_eq!(
            aliases.pinned(&aliases.record(LABEL, ttl())).as_deref(),
            Some(LABEL)
        );
    }

    #[test_case(EU_NAME, Some(EU_LABEL) ; "device_in_a_location")]
    #[test_case("_ACME-Challenge.Quiet-Otter-7F3K.EU.D.Caudra.Net.", Some(EU_LABEL) ; "mixed_case")]
    #[test_case(NAME, None ; "no_location")]
    #[test_case("_acme-challenge.quiet-otter-7f3k.ap.d.caudra.net", None ; "unknown_location")]
    #[test_case("_acme-challenge.a.b.eu.d.caudra.net", None ; "nested_device")]
    #[test_case("_acme-challenge._relay.eu.d.caudra.net", None ; "alias_target")]
    #[test_case("_acme-challenge.*.eu.d.caudra.net", None ; "wildcard")]
    #[test_case("_acme-challenge.eu.d.caudra.net", None ; "location_itself")]
    fn only_device_challenge_records_in_a_location_may_change(name: &str, label: Option<&str>) {
        let dns = regional(Arc::new(FakeZone::default()), RESOLVER_PATH.into());
        assert_eq!(dns.check_name(name).ok().as_deref(), label);
    }

    #[test_case(EU_DEVICE, EU_TARGET, true ; "device_to_its_locations_target")]
    #[test_case(WILD_EU_DEVICE, EU_TARGET, true ; "wildcard_to_its_locations_target")]
    #[test_case(WILD_EU_DEVICE, US_TARGET, false ; "wildcard_to_another_locations_target")]
    #[test_case("Quiet-Otter-7F3K.EU.D.Caudra.Net.", "_Relay.EU.D.Caudra.Net.", true ; "mixed_case_and_final_dot")]
    #[test_case("swift-owl-9xyz.us.d.caudra.net", US_TARGET, true ; "another_location")]
    #[test_case(EU_DEVICE, US_TARGET, false ; "device_to_another_locations_target")]
    #[test_case(EU_DEVICE, ALIAS_TARGET, false ; "device_to_the_zone_target")]
    #[test_case(DEVICE, ALIAS_TARGET, false ; "no_location")]
    #[test_case("quiet-otter-7f3k.ap.d.caudra.net", "_relay.ap.d.caudra.net", false ; "unknown_location")]
    #[test_case("a.b.eu.d.caudra.net", EU_TARGET, false ; "nested_device")]
    #[test_case("*.eu.d.caudra.net", EU_TARGET, false ; "wildcard")]
    #[test_case(EU_TARGET, EU_TARGET, false ; "the_target_itself")]
    #[test_case("_RELAY.eu.d.caudra.net", EU_TARGET, false ; "the_target_in_upper_case")]
    #[test_case("eu.d.caudra.net", EU_TARGET, false ; "the_location_itself")]
    #[test_case("quiet_otter.eu.d.caudra.net", EU_TARGET, false ; "underscore_label")]
    fn only_device_names_pointing_at_their_locations_target_are_aliases(
        name: &str,
        target: &str,
        pinned: bool,
    ) {
        assert_eq!(
            ChallengeAlias::new(DEVICE_ZONE, &regions())
                .pinned(&cname(name, target))
                .is_some(),
            pinned
        );
    }

    #[tokio::test]
    async fn a_device_in_a_location_points_at_its_locations_target() {
        let zone = Arc::new(FakeZone::default());
        let dns = regional(zone.clone(), RESOLVER_PATH.into());
        let record = dns.set_txt(EU_NAME, VALUE).await.unwrap();
        assert_eq!(
            zone.snapshot(),
            vec![cname(WILD_EU_DEVICE, EU_TARGET), txt(EU_NAME, VALUE)]
        );
        dns.remove_txt(&record).await.unwrap();
        assert!(zone.snapshot().is_empty());
    }

    #[tokio::test]
    async fn publishes_the_alias_then_the_challenge_record_and_removes_them_in_reverse() {
        let zone = Arc::new(FakeZone::default());
        let dns = challenges(zone.clone(), RESOLVER_PATH.into());
        let record = dns.set_txt(NAME, VALUE).await.unwrap();
        assert_eq!(
            dns.find_txt(NAME, VALUE).await.unwrap(),
            vec![record.clone()]
        );
        dns.remove_txt(&record).await.unwrap();
        let listed = |id: &str, record: Record| ZoneRecord {
            id: id.into(),
            record,
        };
        assert_eq!(
            zone.changes(),
            vec![
                Change::Create(alias(WILD_DEVICE)),
                Change::Create(txt(NAME, VALUE)),
                Change::Delete(listed(SECOND_ID, txt(NAME, VALUE))),
                Change::Delete(listed(FIRST_ID, alias(WILD_DEVICE))),
            ]
        );
        assert!(zone.snapshot().is_empty());
    }

    #[tokio::test]
    async fn a_mixed_case_name_leaves_no_alias_behind() {
        let zone = Arc::new(FakeZone::default());
        let dns = challenges(zone.clone(), RESOLVER_PATH.into());
        let record = dns.set_txt(MIXED_CASE_NAME, VALUE).await.unwrap();
        assert_eq!(zone.snapshot(), vec![alias(WILD_DEVICE), txt(NAME, VALUE)]);
        dns.remove_txt(&TxtRecord {
            name: MIXED_CASE_NAME.into(),
            id: record.id,
        })
        .await
        .unwrap();
        assert!(zone.snapshot().is_empty());
    }

    #[tokio::test]
    async fn removing_one_device_leaves_another_devices_records() {
        let zone = Arc::new(FakeZone::default());
        let dns = challenges(zone.clone(), RESOLVER_PATH.into());
        let record = dns.set_txt(NAME, VALUE).await.unwrap();
        dns.set_txt(OTHER_NAME, VALUE).await.unwrap();
        dns.remove_txt(&record).await.unwrap();
        assert_eq!(
            zone.snapshot(),
            vec![alias(WILD_OTHER_DEVICE), txt(OTHER_NAME, VALUE)]
        );
    }

    #[tokio::test]
    async fn a_refused_challenge_record_takes_its_fresh_alias_with_it() {
        let zone = Arc::new(FakeZone::default().refusing(NAME));
        let dns = challenges(zone.clone(), RESOLVER_PATH.into());
        assert!(matches!(
            dns.set_txt(NAME, VALUE).await,
            Err(DnsError::Api(refused)) if refused == NAME
        ));
        assert!(zone.snapshot().is_empty());
    }

    #[tokio::test]
    async fn a_refused_alias_create_counts_once_the_alias_is_listed() {
        let zone = Arc::new(RefusesAliases {
            lands: true,
            ..RefusesAliases::default()
        });
        let dns = challenges(zone.clone(), RESOLVER_PATH.into());
        dns.set_txt(NAME, VALUE).await.unwrap();
        assert_eq!(
            zone.zone.snapshot(),
            vec![alias(WILD_DEVICE), txt(NAME, VALUE)]
        );
    }

    #[tokio::test]
    async fn a_refused_alias_keeps_its_error_when_the_zone_cannot_be_listed_again() {
        let zone = Arc::new(RefusesAliases {
            then_unlistable: true,
            ..RefusesAliases::default()
        });
        let dns = challenges(zone.clone(), RESOLVER_PATH.into());
        assert!(matches!(
            dns.set_txt(NAME, VALUE).await,
            Err(DnsError::Api(refused)) if refused == CREATE_REFUSED
        ));
        assert!(zone.zone.snapshot().is_empty());
    }

    #[tokio::test]
    async fn a_challenge_record_already_gone_counts_as_removed() {
        let zone = Arc::new(FakeZone::with(vec![alias(DEVICE), alias(WILD_DEVICE)]));
        let dns = challenges(zone.clone(), RESOLVER_PATH.into());
        let gone = TxtRecord {
            name: NAME.into(),
            id: MISSING_ID.into(),
        };
        dns.remove_txt(&gone).await.unwrap();
        assert!(zone.snapshot().is_empty());
    }

    #[test_case(vec![alias(DEVICE), txt(NAME, VALUE)] ; "the_alias")]
    #[test_case(vec![txt(OTHER_NAME, VALUE)] ; "another_devices_challenge")]
    #[test_case(vec![cname(NAME, ALIAS_TARGET)] ; "another_type")]
    #[tokio::test]
    async fn refuses_to_remove_an_id_that_is_another_record(records: Vec<Record>) {
        let zone = Arc::new(FakeZone::with(records.clone()));
        let dns = challenges(zone.clone(), RESOLVER_PATH.into());
        let wrong = TxtRecord {
            name: NAME.into(),
            id: FIRST_ID.into(),
        };
        assert!(matches!(
            dns.remove_txt(&wrong).await,
            Err(DnsError::NotChallenge { id, .. }) if id == FIRST_ID
        ));
        assert_eq!(zone.snapshot(), records);
    }

    #[tokio::test]
    async fn the_alias_stays_while_another_challenge_record_for_the_name_remains() {
        let other = txt(NAME, OTHER_VALUE);
        let zone = Arc::new(FakeZone::with(vec![other.clone()]));
        let dns = challenges(zone.clone(), RESOLVER_PATH.into());
        let record = dns.set_txt(NAME, VALUE).await.unwrap();
        dns.remove_txt(&record).await.unwrap();
        assert_eq!(zone.snapshot(), vec![other, alias(WILD_DEVICE)]);
        let other = TxtRecord {
            name: NAME.into(),
            id: FIRST_ID.into(),
        };
        dns.remove_txt(&other).await.unwrap();
        assert!(zone.snapshot().is_empty());
    }

    #[tokio::test]
    async fn an_existing_alias_is_reused() {
        let zone = Arc::new(FakeZone::with(vec![alias(WILD_DEVICE)]));
        let dns = challenges(zone.clone(), RESOLVER_PATH.into());
        dns.set_txt(NAME, VALUE).await.unwrap();
        assert_eq!(zone.snapshot(), vec![alias(WILD_DEVICE), txt(NAME, VALUE)]);
    }

    #[test_case(FakeZone::default().refusing(WILD_DEVICE) ; "refused")]
    #[test_case(FakeZone::with(vec![cname(WILD_DEVICE, RELAY_HOST)]) ; "name_taken")]
    #[tokio::test]
    async fn no_challenge_record_without_its_alias(zone: FakeZone) {
        let zone = Arc::new(zone);
        let before = zone.snapshot();
        let dns = challenges(zone.clone(), RESOLVER_PATH.into());
        assert!(matches!(
            dns.set_txt(NAME, VALUE).await,
            Err(DnsError::Api(_))
        ));
        assert_eq!(zone.snapshot(), before);
    }

    #[tokio::test]
    async fn the_alias_outlives_a_challenge_record_whose_removal_fails() {
        let zone = Arc::new(FakeZone::default().refusing(SECOND_ID));
        let dns = challenges(zone.clone(), RESOLVER_PATH.into());
        let record = dns.set_txt(NAME, VALUE).await.unwrap();
        assert_eq!(record.id, SECOND_ID);
        assert!(dns.remove_txt(&record).await.is_err());
        assert_eq!(zone.snapshot(), vec![alias(WILD_DEVICE), txt(NAME, VALUE)]);
    }

    /// A run stopped between the alias and its challenge record leaves an alias that the next
    /// start removes, along with every bare alias an older relay left, and only such aliases.
    #[tokio::test]
    async fn reconcile_removes_only_aliases_no_challenge_record_needs() {
        let kept = vec![
            alias(WILD_OTHER_DEVICE),
            txt(OTHER_NAME, VALUE),
            cname("brave-fox-2abc.d.caudra.net", RELAY_HOST),
            cname("www.caudra.net", ALIAS_TARGET),
            cname("a.b.d.caudra.net", ALIAS_TARGET),
        ];
        let zone = Arc::new(FakeZone::with(
            [alias(DEVICE), alias(WILD_DEVICE), alias(OTHER_DEVICE)]
                .into_iter()
                .chain(kept.clone())
                .collect(),
        ));
        let dns = Arc::new(challenges(zone.clone(), RESOLVER_PATH.into()));
        let directory = TempDir::new().unwrap();
        let registry = Registry::open(&directory.path().join(DB_FILE)).unwrap();
        registry
            .add_challenge_intent(NAME.into(), VALUE.into(), NOW)
            .await
            .unwrap();

        Challenges::new(dns, registry.clone()).reconcile().await;

        assert_eq!(zone.snapshot(), kept);
        assert!(registry.challenge_intents().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn refuses_records_outside_the_challenge_names() {
        let outside = TxtRecord {
            name: RELAY_HOST.into(),
            id: RELAY_HOST.into(),
        };
        assert!(matches!(
            offline().remove_txt(&outside).await,
            Err(DnsError::OutsideZone(name)) if name == RELAY_HOST
        ));
    }

    fn resolution(answers: &[String]) -> ResponseTemplate {
        let answers: Vec<_> = answers
            .iter()
            .map(|data| serde_json::json!({ "name": NAME, "data": data }))
            .collect();
        ResponseTemplate::new(HTTP_OK)
            .set_body_json(serde_json::json!({ "Status": 0, "Answer": answers }))
    }

    #[tokio::test]
    async fn waits_until_the_resolver_answers_the_challenge() {
        let server = MockServer::start().await;
        let asked = || {
            Mock::given(method("GET"))
                .and(path(RESOLVER_PATH))
                .and(query_param("name", NAME))
                .and(query_param("type", TXT))
                .and(header("accept", DNS_JSON))
        };
        asked()
            .respond_with(resolution(&[]))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        asked()
            .respond_with(resolution(&[format!("\"{VALUE}\"")]))
            .expect(1)
            .mount(&server)
            .await;
        let dns = challenges(
            Arc::new(FakeZone::default()),
            format!("{}{RESOLVER_PATH}", server.uri()),
        );
        let dns = ChallengeDns {
            propagation: Propagation {
                floor: Duration::ZERO,
                poll: Duration::ZERO,
                deadline: LONG_DEADLINE,
            },
            ..dns
        };
        dns.wait_visible(NAME, VALUE).await.unwrap();
    }

    #[tokio::test]
    async fn gives_up_at_the_deadline() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(resolution(&[format!("\"{OTHER_VALUE}\"")]))
            .expect(1)
            .mount(&server)
            .await;
        let dns = challenges(
            Arc::new(FakeZone::default()),
            format!("{}{RESOLVER_PATH}", server.uri()),
        );
        match dns.wait_visible(NAME, VALUE).await {
            Err(DnsError::NotVisible(name)) => assert_eq!(name, NAME),
            other => panic!("expected the record to stay invisible, got {other:?}"),
        }
    }

    #[test_case(&[BOUND, NO_WILDCARDS], true ; "issuewild_forbids_wildcards")]
    #[test_case(&[BOUND], true ; "bound_without_issuewild")]
    #[test_case(&[BOUND, NO_WILDCARDS_EMPTY], true ; "empty_issuewild")]
    #[test_case(&[BOUND, BOUND_WILDCARDS], true ; "bound_issuewild")]
    #[test_case(&[BOUND, ANY_WILDCARDS], false ; "issuewild_lets_any_account_issue")]
    #[test_case(&[NO_WILDCARDS], false ; "no_issue_record")]
    #[test_case(&[], false ; "no_record")]
    #[test_case(&[OTHER_ACCOUNT], false ; "another_account")]
    #[test_case(&[ANY_METHOD], false ; "any_method")]
    #[test_case(&[ALPN_TOO], false ; "tls_alpn_too")]
    #[test_case(&[BOUND, ANY_ACCOUNT], false ; "another_record_lets_any_account_issue")]
    fn caa_binds_only_the_account_and_dns_01(records: &[&str], bound: bool) {
        let records: Vec<String> = records.iter().map(ToString::to_string).collect();
        assert_eq!(caa_binds(&records, ACCOUNT), bound);
    }

    #[test_case(&[BOUND], false ; "no_issuewild")]
    #[test_case(&[BOUND, BOUND_WILDCARDS], false ; "bound_issuewild")]
    #[test_case(&[BOUND, ANY_WILDCARDS], false ; "any_account")]
    #[test_case(&[BOUND, NO_WILDCARDS], true ; "forbidden")]
    #[test_case(&[BOUND, NO_WILDCARDS_EMPTY], true ; "empty")]
    #[test_case(&[BOUND, OTHER_ACCOUNT_WILDCARDS], true ; "another_account")]
    #[test_case(&[BOUND, ALPN_WILDCARDS], true ; "another_method")]
    #[test_case(&[BOUND, NO_WILDCARDS, BOUND_WILDCARDS], false ; "one_record_permits")]
    fn wildcards_are_blocked_when_no_issuewild_record_permits_the_account(
        records: &[&str],
        blocked: bool,
    ) {
        let records: Vec<String> = records.iter().map(ToString::to_string).collect();
        assert_eq!(wildcards_blocked(&records, ACCOUNT), blocked);
    }

    #[test_case(&[BOUND], &[], &[] ; "bound")]
    #[test_case(&[BOUND, BOUND_WILDCARDS], &[], &[] ; "bound_with_issuewild")]
    #[test_case(&[BOUND, NO_WILDCARDS], &[], &[CaaWarning::WildcardsBlocked(vec![BOUND.into(), NO_WILDCARDS.into()])] ; "wildcards_blocked")]
    #[test_case(&[BOUND, ANY_WILDCARDS], &[], &[CaaWarning::Unbound(vec![BOUND.into(), ANY_WILDCARDS.into()])] ; "wildcards_unbound")]
    #[test_case(&[ANY_ACCOUNT], &[], &[CaaWarning::Unbound(vec![ANY_ACCOUNT.into()])] ; "unbound")]
    #[test_case(&[ANY_ACCOUNT, NO_WILDCARDS], &[], &[CaaWarning::Unbound(vec![ANY_ACCOUNT.into(), NO_WILDCARDS.into()]), CaaWarning::WildcardsBlocked(vec![ANY_ACCOUNT.into(), NO_WILDCARDS.into()])] ; "unbound_and_wildcards_blocked")]
    #[test_case(&[BOUND], &[ANY_ACCOUNT], &[CaaWarning::AtAliasTarget { name: ALIAS_TARGET.into(), records: vec![ANY_ACCOUNT.into()] }] ; "caa_at_the_alias_target")]
    #[tokio::test]
    async fn checks_caa_on_the_device_zone_and_the_alias_target(
        device_zone: &[&str],
        target: &[&str],
        warnings: &[CaaWarning],
    ) {
        let server = MockServer::start().await;
        for (name, records) in [(DEVICE_ZONE, device_zone), (ALIAS_TARGET, target)] {
            let records: Vec<String> = records.iter().map(ToString::to_string).collect();
            Mock::given(method("GET"))
                .and(path(RESOLVER_PATH))
                .and(query_param("name", name))
                .and(query_param("type", CAA))
                .respond_with(resolution(&records))
                .expect(1)
                .mount(&server)
                .await;
        }
        let dns = challenges(
            Arc::new(FakeZone::default()),
            format!("{}{RESOLVER_PATH}", server.uri()),
        );
        assert_eq!(dns.caa_warnings(ACCOUNT).await, warnings);
    }

    #[tokio::test]
    async fn checks_caa_at_every_locations_alias_target() {
        let server = MockServer::start().await;
        for (name, records) in [
            (DEVICE_ZONE, vec![BOUND.to_owned()]),
            (EU_TARGET, Vec::new()),
            (US_TARGET, vec![ANY_ACCOUNT.to_owned()]),
        ] {
            Mock::given(method("GET"))
                .and(path(RESOLVER_PATH))
                .and(query_param("name", name))
                .and(query_param("type", CAA))
                .respond_with(resolution(&records))
                .expect(1)
                .mount(&server)
                .await;
        }
        let dns = regional(
            Arc::new(FakeZone::default()),
            format!("{}{RESOLVER_PATH}", server.uri()),
        );
        assert_eq!(
            dns.caa_warnings(ACCOUNT).await,
            [CaaWarning::AtAliasTarget {
                name: US_TARGET.into(),
                records: vec![ANY_ACCOUNT.into()],
            }]
        );
    }

    /// The CAA data `0 <tag> "<value>"` in RFC 3597's generic form.
    fn generic_caa(tag: &str, value: &str) -> String {
        let bytes: Vec<u8> = [0, u8::try_from(tag.len()).unwrap()]
            .into_iter()
            .chain(tag.bytes())
            .chain(value.bytes())
            .collect();
        let hex: Vec<String> = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("\\# {} {}", bytes.len(), hex.join(" "))
    }

    #[test_case(CAA_ISSUE_VALUE, true ; "bound")]
    #[test_case(ANY_ACCOUNT_VALUE, false ; "any_account")]
    fn caa_binds_reads_the_generic_form(issue: &str, bound: bool) {
        let records = [
            generic_caa(CAA_ISSUE_TAG, issue),
            generic_caa(CAA_WILD_TAG, issue),
        ];
        assert_eq!(caa_binds(&records, ACCOUNT), bound);
    }

    fn cloudflare_page(page: u32, records: serde_json::Value) -> ResponseTemplate {
        ResponseTemplate::new(HTTP_OK).set_body_json(serde_json::json!({
            "success": true, "errors": [], "result": records,
            "result_info": { "page": page, "total_pages": 2 }
        }))
    }

    /// A challenge record an interrupted order left on the second page of a Cloudflare listing
    /// is found by its name and value, and removed.
    #[tokio::test]
    async fn reconcile_finds_a_left_over_record_on_any_cloudflare_page() {
        let server = MockServer::start().await;
        let records = format!("/zones/{CLOUDFLARE_ZONE}/dns_records");
        let page = |number: &str| {
            Mock::given(method("GET"))
                .and(path(records.as_str()))
                .and(query_param("page", number))
        };
        page("1")
            .respond_with(cloudflare_page(1, serde_json::json!([
                { "id": "other", "name": NAME, "type": TXT, "content": format!("\"{OTHER_VALUE}\""), "ttl": CHALLENGE_TTL },
            ])))
            .mount(&server)
            .await;
        page("2")
            .respond_with(cloudflare_page(2, serde_json::json!([
                { "id": LEFT_OVER_ID, "name": NAME, "type": TXT, "content": format!("\"{VALUE}\""), "ttl": CHALLENGE_TTL },
            ])))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path(format!("{records}/{LEFT_OVER_ID}").as_str()))
            .respond_with(
                ResponseTemplate::new(HTTP_OK).set_body_json(serde_json::json!({
                    "success": true, "errors": [], "result": { "id": LEFT_OVER_ID }
                })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let zone = Arc::new(CloudflareDns::with_api_base(
            reqwest::Client::new(),
            CLOUDFLARE_TOKEN.into(),
            CLOUDFLARE_ZONE.into(),
            server.uri(),
        ));
        let dns = Arc::new(ChallengeDns::new(
            zone,
            reqwest::Client::new(),
            DEVICE_ZONE,
            &no_location(),
        ));
        assert_eq!(
            dns.find_txt(NAME, VALUE).await.unwrap(),
            vec![TxtRecord {
                name: NAME.into(),
                id: LEFT_OVER_ID.into(),
            }]
        );
        let directory = TempDir::new().unwrap();
        let registry = Registry::open(&directory.path().join(DB_FILE)).unwrap();
        registry
            .add_challenge_intent(NAME.into(), VALUE.into(), NOW)
            .await
            .unwrap();

        Challenges::new(dns, registry.clone()).reconcile().await;

        assert!(registry.challenge_intents().await.unwrap().is_empty());
    }
}
