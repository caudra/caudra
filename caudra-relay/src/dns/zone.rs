//! The whole zone as the relay needs it, and the changes that bring a live zone there.
//!
//! CAA at the zone apex lets only Let's Encrypt issue, over TLS-ALPN-01, which the relay
//! answers for the apex host, and forbids wildcards. The relay host and the device zone carry
//! CAA records of their own, so the apex records never apply to them.
//!
//! The device zone gets a null MX but no wildcard TXT: `*.<device zone>` TXT would answer for
//! `_acme-challenge.<name>.<device zone>` until a challenge record propagates, and resolvers
//! would cache that answer past the issuer's deadline. `_dmarc.<zone>` with `sp=reject` already
//! covers mail from device names.
//!
//! A device's certificate is the wildcard below its device name, and its address is a secret
//! label below that name. The device zone's CAA binds `issue` and `issuewild` alike to the
//! issuer's ACME account and DNS-01.
//!
//! While the issuer's challenge record exists for a device name, `*.<device name>` holds a CNAME
//! to `_relay.<device zone>`, which the `*.<device zone>` wildcard answers. Without it the
//! challenge record would hide the addresses below the name from the wildcard. The plan never
//! touches such a CNAME, nor the bare device name CNAME older issuers pinned, even without its
//! challenge record, because the issuer may be about to add one. The issuer removes the ones it
//! left behind. The target is not the relay host, whose CAA allows only TLS-ALPN-01. Nothing is
//! published at `_relay.<device zone>` itself.
//!
//! With a relay per location, each relay is `<location>.<relay host>` and serves the device
//! names `<name>.<location>.<device zone>` and the addresses below them, which
//! `*.<location>.<device zone>` answers, and a device's alias points at
//! `_relay.<location>.<device zone>`. The relay host keeps only its CAA, and no CAA sits at a
//! location's names, so a CA climbs to the relay host's and the device zone's.
//!
//! Beside the device addresses' A and AAAA wildcards sits an HTTPS record (RFC 9460),
//! `1 . alpn="h3,h2"`, so a browser's first visit to a device address can use HTTP/3 rather
//! than wait for `Alt-Svc`. A label below a device name falls to that wildcard, and so does the
//! challenge alias's target `_relay.<location>.<device zone>`, so the label keeps its HTTPS
//! answer while the alias exists. It carries no `ipv4hint` or `ipv6hint`: the wildcard's A and
//! AAAA already answer, and hints would repeat the addresses and could drift from them. The
//! relay hosts and the apex get no HTTPS record, since only device addresses serve browsers.

use std::{
    fmt,
    net::{Ipv4Addr, Ipv6Addr},
};

use ring::digest::{SHA256, digest as sha256};

use super::{
    ALIAS, CNAME, NS, NULL_MX, Record, RecordData, SOA, SvcParams, TXT, ZoneApi, ZoneRecord,
    challenges::ChallengeAlias,
};
use crate::issuer::DnsError;

/// The TTL a zone asks for, raised to the host's minimum.
const TTL: u32 = 300;
const CHALLENGE_PREFIX: &str = "_acme-challenge.";
const LETS_ENCRYPT_ACCOUNT_PREFIX: &str = "https://acme-v02.api.letsencrypt.org/acme/acct/";
const CAA_ISSUE: &str = "issue";
const CAA_ISSUE_WILD: &str = "issuewild";
const CAA_NO_CA: &str = ";";
const RELAY_CAA: &str = "letsencrypt.org; validationmethods=tls-alpn-01";
const NO_MAIL_SPF: &str = "v=spf1 -all";
const DMARC: &str = "v=DMARC1; p=reject; sp=reject; adkim=s; aspf=s";
const DMARC_LABEL: &str = "_dmarc";
const NO_DKIM: &str = "v=DKIM1; p=";
const DKIM_WILDCARD: &str = "*._domainkey";
const WILDCARD: &str = "*";
/// Where the Public Suffix List checks a request to list the device zone.
const PSL_LABEL: &str = "_psl";
const NULL_MX_PRIORITY: u16 = 0;
const CAA_FLAGS: u8 = 0;
/// Types that hold a name alone, so another record there needs this one gone first.
const EXCLUSIVE_TYPES: [&str; 2] = [CNAME, ALIAS];
/// How much of the plan's SHA-256 its digest shows.
const PLAN_DIGEST_BYTES: usize = 16;
/// ServiceMode, which a priority of 0 would not be.
const HTTPS_PRIORITY: u16 = 1;
/// The owner name itself, so the record's own A and AAAA answers give the addresses.
const HTTPS_TARGET: &str = ".";
/// HTTP/3 first, then HTTP/2 over TLS.
const DEVICE_ALPN: [&str; 2] = ["h3", "h2"];

/// Where one relay listens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayAddresses {
    pub ipv4: Ipv4Addr,
    pub ipv6: Ipv6Addr,
}

/// A location with a relay of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    /// A DNS label, as the issuer names the location.
    pub id: String,
    pub addresses: RelayAddresses,
}

/// The relays device names reach.
#[derive(Debug, Clone)]
pub enum Relays {
    /// One relay at the relay host, for device names right below the device zone.
    Single(RelayAddresses),
    /// A relay per location at `<location>.<relay host>`, for device names below
    /// `<location>.<device zone>`.
    Regional(Vec<Location>),
}

/// What the zone holds once `caudra-relay dns apply` ran.
#[derive(Debug, Clone)]
pub struct ZoneSpec {
    pub zone: String,
    pub device_zone: String,
    pub relay_host: String,
    pub relays: Relays,
    /// The issuer's ACME account, the only one CAA lets issue for device names.
    pub acme_account_url: String,
    /// The relay that serves the apex redirect, which the apex points at.
    pub apex: Option<RelayAddresses>,
    /// The Public Suffix List pull request that lists the device zone, which `_psl.<device
    /// zone>` names.
    pub psl_pull: Option<String>,
}

/// One step toward the desired zone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Create(Record),
    Update {
        id: String,
        from: Record,
        to: Record,
    },
    Delete(ZoneRecord),
}

impl ZoneSpec {
    /// Every record the zone should hold, at the host's `min_ttl` when that is above [`TTL`].
    pub fn records(&self, min_ttl: u32) -> Vec<Record> {
        let ttl = TTL.max(min_ttl);
        let record = |name: &str, data: RecordData| Record::new(name, ttl, data);
        let addresses = |name: &str, relay: &RelayAddresses| {
            [
                record(name, RecordData::A(relay.ipv4)),
                record(name, RecordData::Aaaa(relay.ipv6)),
            ]
        };
        let caa = |name: &str, tag: &str, value: &str| {
            record(
                name,
                RecordData::Caa {
                    flags: CAA_FLAGS,
                    tag: tag.to_owned(),
                    value: value.to_owned(),
                },
            )
        };
        let null_mx = |name: &str| {
            record(
                name,
                RecordData::Mx {
                    priority: NULL_MX_PRIORITY,
                    exchange: NULL_MX.to_owned(),
                },
            )
        };
        let txt = |name: &str, text: &str| record(name, RecordData::Txt(text.to_owned()));
        let https = |name: &str| {
            record(
                name,
                RecordData::Https {
                    priority: HTTPS_PRIORITY,
                    target: HTTPS_TARGET.to_owned(),
                    params: SvcParams::default().with_alpn(&DEVICE_ALPN),
                },
            )
        };
        let zone = self.zone.as_str();
        let device_caa = format!(
            "letsencrypt.org; accounturi={}; validationmethods=dns-01",
            self.acme_account_url
        );
        let relays: Vec<(String, String, &RelayAddresses)> = match &self.relays {
            Relays::Single(relay) => vec![(
                self.relay_host.clone(),
                format!("{WILDCARD}.{}", self.device_zone),
                relay,
            )],
            Relays::Regional(locations) => locations
                .iter()
                .map(|location| {
                    (
                        format!("{}.{}", location.id, self.relay_host),
                        format!("{WILDCARD}.{}.{}", location.id, self.device_zone),
                        &location.addresses,
                    )
                })
                .collect(),
        };
        let mut records = Vec::new();
        for (relay_host, devices, relay) in &relays {
            records.extend(addresses(relay_host, relay));
            records.extend(addresses(devices, relay));
            records.push(https(devices));
        }
        records.push(caa(&self.device_zone, CAA_ISSUE, &device_caa));
        records.push(caa(&self.device_zone, CAA_ISSUE_WILD, &device_caa));
        records.push(caa(&self.relay_host, CAA_ISSUE, RELAY_CAA));
        if let Some(apex) = &self.apex {
            records.extend(addresses(zone, apex));
        }
        records.push(caa(zone, CAA_ISSUE, RELAY_CAA));
        records.push(caa(zone, CAA_ISSUE_WILD, CAA_NO_CA));
        records.push(null_mx(zone));
        records.push(txt(zone, NO_MAIL_SPF));
        records.push(txt(&format!("{DMARC_LABEL}.{zone}"), DMARC));
        records.push(txt(&format!("{DKIM_WILDCARD}.{zone}"), NO_DKIM));
        records.extend(relays.iter().map(|(_, devices, _)| null_mx(devices)));
        if let Some(pull) = &self.psl_pull {
            records.push(txt(&format!("{PSL_LABEL}.{}", self.device_zone), pull));
        }
        records
    }

    /// The device name aliases the issuer keeps in this zone, which the plan leaves alone.
    pub fn aliases(&self) -> ChallengeAlias {
        let locations = match &self.relays {
            Relays::Single(_) => vec![String::new()],
            Relays::Regional(locations) => locations
                .iter()
                .map(|location| location.id.clone())
                .collect(),
        };
        ChallengeAlias::new(&self.device_zone, &locations)
    }
}

/// Whether `url` is an account at Let's Encrypt's production directory.
pub fn is_lets_encrypt_account(url: &str) -> bool {
    url.strip_prefix(LETS_ENCRYPT_ACCOUNT_PREFIX)
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Records the zone keeps whatever the plan says: the host's NS and SOA, and the challenge
/// records and device name aliases the issuer creates and removes. An alias is kept even without
/// its challenge record, since the issuer may be about to add one.
fn protected(record: &Record, alias: &ChallengeAlias) -> bool {
    match record.data.kind() {
        NS | SOA => true,
        TXT => record.name.starts_with(CHALLENGE_PREFIX),
        _ => alias.pinned(record).is_some(),
    }
}

/// The changes that turn `live` into `desired`, leaving protected records alone, `aliases`
/// among them. A record that differs is updated in place where the name holds a record of the
/// same type, or a CNAME or ALIAS that no other record may sit beside, so no name goes dark.
/// Updates come first, then creates, then deletes.
pub fn diff(desired: &[Record], live: &[ZoneRecord], aliases: &ChallengeAlias) -> Vec<Change> {
    let mut unmatched: Vec<&ZoneRecord> = live
        .iter()
        .filter(|listed| !protected(&listed.record, aliases))
        .collect();
    let mut missing = Vec::new();
    for wanted in desired {
        match unmatched.iter().position(|listed| listed.record == *wanted) {
            Some(index) => {
                unmatched.remove(index);
            }
            None => missing.push(wanted),
        }
    }
    let mut updates = Vec::new();
    let mut creates = Vec::new();
    for wanted in missing {
        let same_name = |listed: &&ZoneRecord| listed.record.name == wanted.name;
        let slot = unmatched
            .iter()
            .position(|listed| same_name(listed) && listed.record.data.kind() == wanted.data.kind())
            .or_else(|| {
                unmatched.iter().position(|listed| {
                    same_name(listed) && EXCLUSIVE_TYPES.contains(&listed.record.data.kind())
                })
            });
        match slot {
            Some(index) => {
                let listed = unmatched.remove(index);
                updates.push(Change::Update {
                    id: listed.id.clone(),
                    from: listed.record.clone(),
                    to: wanted.clone(),
                });
            }
            None => creates.push(Change::Create(wanted.clone())),
        }
    }
    updates
        .into_iter()
        .chain(creates)
        .chain(unmatched.into_iter().cloned().map(Change::Delete))
        .collect()
}

/// A short SHA-256 of the plan's lines, which `apply` takes to act only on the plan reviewed.
pub fn digest(changes: &[Change]) -> String {
    let lines = changes
        .iter()
        .map(|change| format!("{change}\n"))
        .collect::<String>();
    sha256(&SHA256, lines.as_bytes()).as_ref()[..PLAN_DIGEST_BYTES]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The changes that bring the zone to `desired` now.
pub async fn plan(
    zone: &dyn ZoneApi,
    desired: &[Record],
    aliases: &ChallengeAlias,
) -> Result<Vec<Change>, DnsError> {
    Ok(diff(desired, &zone.list().await?, aliases))
}

impl Change {
    pub async fn apply(&self, zone: &dyn ZoneApi) -> Result<(), DnsError> {
        match self {
            Self::Create(record) => zone.create(record).await.map(drop),
            Self::Update { id, to, .. } => zone.update(id, to).await,
            Self::Delete(listed) => zone.delete(&listed.id).await,
        }
    }
}

impl fmt::Display for Change {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Create(record) => write!(formatter, "+ {record}"),
            Self::Update { from, to, .. } if from.data.kind() != to.data.kind() => {
                write!(formatter, "~ {from} -> {to}")
            }
            Self::Update { from, to, .. } => {
                write!(formatter, "~ {from} -> {} (ttl {})", to.data, to.ttl)
            }
            Self::Delete(listed) => write!(formatter, "- {}", listed.record),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        net::{Ipv4Addr, Ipv6Addr},
        slice,
    };

    use serde_json::Value;
    use test_case::test_case;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, method, path},
    };

    use super::{
        CAA_ISSUE, CAA_ISSUE_WILD, CAA_NO_CA, Change, DMARC, Location, NO_DKIM, NO_MAIL_SPF,
        RELAY_CAA, RelayAddresses, Relays, WILDCARD, ZoneSpec, diff, digest,
        is_lets_encrypt_account, plan,
    };
    use crate::dns::{
        A, AAAA, ALIAS, CNAME, ChallengeAlias, CloudflareDns, HTTPS, MX, NS, PorkbunDns,
        RELAY_ALIAS_LABEL, Record, RecordData, TXT, ZoneApi, ZoneRecord, at_or_below,
        fake::{FAKE_MIN_TTL, FakeZone},
    };

    const ZONE: &str = "caudra.net";
    const DEVICE_ZONE: &str = "d.caudra.net";
    const DEVICES: &str = "*.d.caudra.net";
    const RELAY_HOST: &str = "relay.caudra.net";
    const IPV4: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
    const OLD_IPV4: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 9);
    const IPV6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);
    const ACCOUNT: &str = "https://acme-v02.api.letsencrypt.org/acme/acct/1";
    const DEVICE_CAA: &str = "letsencrypt.org; accounturi=https://acme-v02.api.letsencrypt.org/acme/acct/1; validationmethods=dns-01";
    const PORKBUN_SPF: &str = "v=spf1 include:_spf.porkbun.com ~all";
    const PORKBUN_MX: [&str; 2] = ["fwd1.porkbun.com", "fwd2.porkbun.com"];
    const PORKBUN_NS: &str = "curitiba.porkbun.com";
    const CHALLENGE: &str = "_acme-challenge.quiet-otter-7f3k.d.caudra.net";
    const CHALLENGE_VALUE: &str = "challenge-digest";
    const DEVICE: &str = "quiet-otter-7f3k.d.caudra.net";
    const WILD_DEVICE: &str = "*.quiet-otter-7f3k.d.caudra.net";
    const ALIAS_TARGET: &str = "_relay.d.caudra.net";
    const UNKNOWN: &str = "www.caudra.net";
    const TTL: u32 = 300;
    const PORKBUN_TTL: u32 = 600;
    const PORKBUN_KEYS: [&str; 2] = ["pk1_key", "sk1_secret"];
    const CLOUDFLARE_TOKEN: &str = "token";
    const CLOUDFLARE_ZONE: &str = "zone-id";
    const OK: u16 = 200;
    /// The id [`FakeZone`] gives the stray record of [`porkbun_default`].
    const STRAY_ID: &str = "5";
    const PARKING: &str = "pixie.porkbun.com";
    const EU: &str = "eu";
    const US: &str = "us";
    const US_IPV4: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 1);
    const US_IPV6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 2);
    const EU_DEVICE: &str = "quiet-otter-7f3k.eu.d.caudra.net";
    const EU_ALIAS_TARGET: &str = "_relay.eu.d.caudra.net";
    const PSL_PULL: &str = "https://github.com/publicsuffix/list/pull/1";
    const PSL_NAME: &str = "_psl.d.caudra.net";
    const H3_RECORD: &str = r#"1 . alpn="h3,h2""#;
    const DEVICE_NAME: &str = "quiet-otter-7f3k";
    const DEVICE_LABEL: &str = "secret-label";

    fn spec(apex_redirect: bool) -> ZoneSpec {
        ZoneSpec {
            zone: ZONE.into(),
            device_zone: DEVICE_ZONE.into(),
            relay_host: RELAY_HOST.into(),
            relays: Relays::Single(relay()),
            acme_account_url: ACCOUNT.into(),
            apex: apex_redirect.then(relay),
            psl_pull: None,
        }
    }

    fn relay() -> RelayAddresses {
        RelayAddresses {
            ipv4: IPV4,
            ipv6: IPV6,
        }
    }

    fn aliases() -> ChallengeAlias {
        spec(false).aliases()
    }

    fn regional_spec() -> ZoneSpec {
        ZoneSpec {
            relays: Relays::Regional(vec![
                Location {
                    id: EU.into(),
                    addresses: relay(),
                },
                Location {
                    id: US.into(),
                    addresses: RelayAddresses {
                        ipv4: US_IPV4,
                        ipv6: US_IPV6,
                    },
                },
            ]),
            apex: Some(relay()),
            ..spec(false)
        }
    }

    fn record(name: &str, data: RecordData) -> Record {
        Record::new(name, TTL, data)
    }

    fn txt(name: &str, text: &str) -> Record {
        record(name, RecordData::Txt(text.into()))
    }

    fn mx(name: &str, priority: u16, exchange: &str) -> Record {
        record(
            name,
            RecordData::Mx {
                priority,
                exchange: exchange.into(),
            },
        )
    }

    fn caa(name: &str, tag: &str, value: &str) -> Record {
        record(
            name,
            RecordData::Caa {
                flags: 0,
                tag: tag.into(),
                value: value.into(),
            },
        )
    }

    fn https(name: &str) -> Record {
        record(name, RecordData::parse(HTTPS, H3_RECORD, None))
    }

    fn listed(records: &[Record]) -> Vec<ZoneRecord> {
        records
            .iter()
            .zip(0..)
            .map(|(record, id)| ZoneRecord {
                id: id.to_string(),
                record: record.clone(),
            })
            .collect()
    }

    /// The zone Porkbun starts a domain with, plus an issuer's challenge and a stray record.
    fn porkbun_default() -> Vec<Record> {
        vec![
            mx(ZONE, 10, PORKBUN_MX[0]),
            mx(ZONE, 20, PORKBUN_MX[1]),
            record(
                ZONE,
                RecordData::Other {
                    kind: NS.into(),
                    content: PORKBUN_NS.into(),
                },
            ),
            txt(ZONE, PORKBUN_SPF),
            txt(CHALLENGE, CHALLENGE_VALUE),
            record(UNKNOWN, RecordData::A(OLD_IPV4)),
        ]
    }

    #[test]
    fn the_zone_holds_every_record_the_relay_needs() {
        let a = |name| record(name, RecordData::A(IPV4));
        let aaaa = |name| record(name, RecordData::Aaaa(IPV6));
        assert_eq!(
            spec(false).records(TTL),
            vec![
                a(RELAY_HOST),
                aaaa(RELAY_HOST),
                a(DEVICES),
                aaaa(DEVICES),
                https(DEVICES),
                caa(DEVICE_ZONE, CAA_ISSUE, DEVICE_CAA),
                caa(DEVICE_ZONE, CAA_ISSUE_WILD, DEVICE_CAA),
                caa(RELAY_HOST, CAA_ISSUE, RELAY_CAA),
                caa(ZONE, CAA_ISSUE, RELAY_CAA),
                caa(ZONE, CAA_ISSUE_WILD, CAA_NO_CA),
                mx(ZONE, 0, "."),
                txt(ZONE, NO_MAIL_SPF),
                txt("_dmarc.caudra.net", DMARC),
                txt("*._domainkey.caudra.net", NO_DKIM),
                mx(DEVICES, 0, "."),
            ]
        );
    }

    #[test]
    fn a_psl_pull_request_is_named_below_the_device_zone() {
        let records = ZoneSpec {
            psl_pull: Some(PSL_PULL.into()),
            ..spec(false)
        }
        .records(TTL);
        assert_eq!(records.last(), Some(&txt(PSL_NAME, PSL_PULL)));
        assert_eq!(&records[..records.len() - 1], spec(false).records(TTL));
    }

    #[test]
    fn a_relay_per_location_serves_its_own_device_names() {
        let a = |name, address| record(name, RecordData::A(address));
        let aaaa = |name, address| record(name, RecordData::Aaaa(address));
        assert_eq!(
            regional_spec().records(TTL),
            vec![
                a("eu.relay.caudra.net", IPV4),
                aaaa("eu.relay.caudra.net", IPV6),
                a("*.eu.d.caudra.net", IPV4),
                aaaa("*.eu.d.caudra.net", IPV6),
                https("*.eu.d.caudra.net"),
                a("us.relay.caudra.net", US_IPV4),
                aaaa("us.relay.caudra.net", US_IPV6),
                a("*.us.d.caudra.net", US_IPV4),
                aaaa("*.us.d.caudra.net", US_IPV6),
                https("*.us.d.caudra.net"),
                caa(DEVICE_ZONE, CAA_ISSUE, DEVICE_CAA),
                caa(DEVICE_ZONE, CAA_ISSUE_WILD, DEVICE_CAA),
                caa(RELAY_HOST, CAA_ISSUE, RELAY_CAA),
                a(ZONE, IPV4),
                aaaa(ZONE, IPV6),
                caa(ZONE, CAA_ISSUE, RELAY_CAA),
                caa(ZONE, CAA_ISSUE_WILD, CAA_NO_CA),
                mx(ZONE, 0, "."),
                txt(ZONE, NO_MAIL_SPF),
                txt("_dmarc.caudra.net", DMARC),
                txt("*._domainkey.caudra.net", NO_DKIM),
                mx("*.eu.d.caudra.net", 0, "."),
                mx("*.us.d.caudra.net", 0, "."),
            ]
        );
    }

    #[test_case(EU_DEVICE, EU_ALIAS_TARGET, true ; "alias_in_a_location")]
    #[test_case("*.quiet-otter-7f3k.eu.d.caudra.net", EU_ALIAS_TARGET, true ; "wildcard_alias_in_a_location")]
    #[test_case(EU_DEVICE, "_relay.us.d.caudra.net", false ; "alias_to_another_location")]
    #[test_case(DEVICE, ALIAS_TARGET, false ; "alias_without_a_location")]
    #[test_case("quiet-otter-7f3k.ap.d.caudra.net", "_relay.ap.d.caudra.net", false ; "unknown_location")]
    fn the_regional_plan_leaves_only_its_locations_aliases_alone(
        name: &str,
        target: &str,
        kept: bool,
    ) {
        let live = listed(&[record(name, RecordData::Cname(target.into()))]);
        let deleted = match kept {
            true => Vec::new(),
            false => vec![Change::Delete(live[0].clone())],
        };
        assert_eq!(diff(&[], &live, &regional_spec().aliases()), deleted);
    }

    #[test_case(false, 0 ; "relay_only")]
    #[test_case(true, 2 ; "apex_redirect")]
    fn the_apex_points_at_the_relay_only_when_it_redirects(apex_redirect: bool, addresses: usize) {
        let at_apex = spec(apex_redirect)
            .records(TTL)
            .into_iter()
            .filter(|record| {
                record.name == ZONE && matches!(record.data, RecordData::A(_) | RecordData::Aaaa(_))
            })
            .count();
        assert_eq!(at_apex, addresses);
    }

    #[test]
    fn device_names_get_no_wildcard_txt() {
        assert!(
            !spec(true)
                .records(TTL)
                .iter()
                .any(|record| record.name == DEVICES && record.data.kind() == TXT)
        );
    }

    #[test_case(TTL, TTL ; "cloudflare")]
    #[test_case(PORKBUN_TTL, PORKBUN_TTL ; "porkbun_minimum")]
    #[test_case(FAKE_MIN_TTL, TTL ; "lower_minimum")]
    fn records_take_the_host_minimum_ttl(min_ttl: u32, ttl: u32) {
        assert!(
            spec(true)
                .records(min_ttl)
                .iter()
                .all(|record| record.ttl == ttl)
        );
    }

    #[test_case(ACCOUNT, true ; "production")]
    #[test_case("https://acme-staging-v02.api.letsencrypt.org/acme/acct/1", false ; "staging")]
    #[test_case("https://acme-v02.api.letsencrypt.org/acme/acct/", false ; "no_id")]
    #[test_case("https://acme-v02.api.letsencrypt.org/acme/acct/1/x", false ; "trailing_path")]
    #[test_case("http://acme-v02.api.letsencrypt.org/acme/acct/1", false ; "plain_http")]
    fn only_production_lets_encrypt_accounts_are_taken(url: &str, taken: bool) {
        assert_eq!(is_lets_encrypt_account(url), taken);
    }

    #[test]
    fn a_matching_zone_needs_no_change() {
        let desired = spec(true).records(TTL);
        assert_eq!(diff(&desired, &listed(&desired), &aliases()), Vec::new());
    }

    #[test]
    fn diff_updates_in_place_creates_the_rest_then_deletes_unknown_records() {
        let desired = vec![
            mx(ZONE, 0, "."),
            txt(ZONE, NO_MAIL_SPF),
            txt("_dmarc.caudra.net", DMARC),
        ];
        let live = listed(&porkbun_default());
        let changes = diff(&desired, &live, &aliases());
        assert_eq!(
            changes,
            vec![
                Change::Update {
                    id: live[0].id.clone(),
                    from: live[0].record.clone(),
                    to: desired[0].clone(),
                },
                Change::Update {
                    id: live[3].id.clone(),
                    from: live[3].record.clone(),
                    to: desired[1].clone(),
                },
                Change::Create(desired[2].clone()),
                Change::Delete(live[1].clone()),
                Change::Delete(live[5].clone()),
            ]
        );
    }

    #[test_case(record(ZONE, RecordData::Other { kind: NS.into(), content: PORKBUN_NS.into() }) ; "ns")]
    #[test_case(record(ZONE, RecordData::Other { kind: "SOA".into(), content: PORKBUN_NS.into() }) ; "soa")]
    #[test_case(txt(CHALLENGE, CHALLENGE_VALUE) ; "challenge")]
    fn diff_leaves_protected_records_alone(protected: Record) {
        assert_eq!(diff(&[], &listed(&[protected]), &aliases()), Vec::new());
    }

    #[test_case(DEVICE, ALIAS_TARGET, true, true ; "beside_its_challenge_record")]
    #[test_case(WILD_DEVICE, ALIAS_TARGET, true, true ; "wildcard_beside_its_challenge_record")]
    #[test_case(WILD_DEVICE, ALIAS_TARGET, false, true ; "wildcard_without_its_challenge_record")]
    #[test_case(WILD_DEVICE, RELAY_HOST, false, false ; "wildcard_pointing_elsewhere")]
    #[test_case(DEVICE, ALIAS_TARGET, false, true ; "without_its_challenge_record")]
    #[test_case(DEVICE, RELAY_HOST, true, false ; "pointing_elsewhere")]
    #[test_case(UNKNOWN, ALIAS_TARGET, false, false ; "outside_the_device_zone")]
    #[test_case("_dmarc.d.caudra.net", ALIAS_TARGET, false, false ; "underscore_label")]
    fn the_plan_leaves_every_device_alias_alone(
        name: &str,
        target: &str,
        challenged: bool,
        kept: bool,
    ) {
        let mut records = vec![record(name, RecordData::Cname(target.into()))];
        if challenged {
            records.push(txt(CHALLENGE, CHALLENGE_VALUE));
        }
        let live = listed(&records);
        let deleted = match kept {
            true => Vec::new(),
            false => vec![Change::Delete(live[0].clone())],
        };
        assert_eq!(diff(&[], &live, &aliases()), deleted);
    }

    #[test]
    fn nothing_is_published_at_the_alias_target() {
        let target = format!("{RELAY_ALIAS_LABEL}.{DEVICE_ZONE}");
        assert!(
            !spec(true)
                .records(TTL)
                .iter()
                .any(|record| record.name == target)
        );
    }

    #[test]
    fn only_device_addresses_advertise_http3() {
        let advertised: Vec<String> = regional_spec()
            .records(TTL)
            .into_iter()
            .filter(|record| record.data.kind() == HTTPS)
            .map(|record| record.name)
            .collect();
        assert_eq!(advertised, ["*.eu.d.caudra.net", "*.us.d.caudra.net"]);
    }

    /// Answers a query from `records` as an authoritative server does: from the name's own node
    /// when it exists, even empty, else from the wildcard at its closest encloser (RFC 4592),
    /// following a CNAME there.
    fn resolve(records: &[Record], name: &str, kind: &str) -> Vec<RecordData> {
        let exists = |node: &str| records.iter().any(|record| at_or_below(&record.name, node));
        let mut encloser = name;
        let owner = loop {
            if exists(encloser) {
                break match encloser == name {
                    true => name.to_owned(),
                    false => format!("{WILDCARD}.{encloser}"),
                };
            }
            match encloser.split_once('.') {
                Some((_, parent)) => encloser = parent,
                None => return Vec::new(),
            }
        };
        let at_owner = || records.iter().filter(|record| record.name == owner);
        let alias = at_owner().find_map(|record| match &record.data {
            RecordData::Cname(target) => Some(target.clone()),
            _ => None,
        });
        match alias {
            Some(target) => resolve(records, &target, kind),
            None => at_owner()
                .filter(|record| record.data.kind() == kind)
                .map(|record| record.data.clone())
                .collect(),
        }
    }

    /// The plan's records, and while `challenged` the issuer's challenge record for the device
    /// name and its alias.
    fn served(location: &str, challenged: bool) -> Vec<Record> {
        let mut records = regional_spec().records(TTL);
        if challenged {
            let device = format!("{DEVICE_NAME}.{location}.{DEVICE_ZONE}");
            records.push(record(
                &format!("{WILDCARD}.{device}"),
                RecordData::Cname(format!("{RELAY_ALIAS_LABEL}.{location}.{DEVICE_ZONE}")),
            ));
            records.push(txt(&format!("_acme-challenge.{device}"), CHALLENGE_VALUE));
        }
        records
    }

    #[test_case(EU, IPV4, IPV6, false ; "eu")]
    #[test_case(EU, IPV4, IPV6, true ; "eu_during_a_challenge")]
    #[test_case(US, US_IPV4, US_IPV6, false ; "us")]
    #[test_case(US, US_IPV4, US_IPV6, true ; "us_during_a_challenge")]
    fn a_device_address_resolves_with_http3(
        location: &str,
        ipv4: Ipv4Addr,
        ipv6: Ipv6Addr,
        challenged: bool,
    ) {
        let records = served(location, challenged);
        let address = format!("{DEVICE_LABEL}.{DEVICE_NAME}.{location}.{DEVICE_ZONE}");
        assert_eq!(
            resolve(&records, &address, HTTPS),
            [RecordData::parse(HTTPS, H3_RECORD, None)]
        );
        assert_eq!(resolve(&records, &address, A), [RecordData::A(ipv4)]);
        assert_eq!(resolve(&records, &address, AAAA), [RecordData::Aaaa(ipv6)]);
        let spec = regional_spec();
        let desired = spec.records(TTL);
        assert_eq!(
            diff(&desired, &listed(&records), &spec.aliases()),
            Vec::new()
        );
    }

    #[test_case("1 . alpn=h3,h2 mandatory=port,alpn port=443", false ; "mandatory_in_another_order")]
    #[test_case("1 . alpn=h2,h3 mandatory=alpn,port port=443", true ; "alpn_in_another_order")]
    fn https_params_compare_by_meaning(listed_content: &str, changed: bool) {
        let wanted = record(
            DEVICES,
            RecordData::parse(HTTPS, "1 . alpn=h3,h2 mandatory=alpn,port port=443", None),
        );
        let live = record(DEVICES, RecordData::parse(HTTPS, listed_content, None));
        let changes = diff(slice::from_ref(&wanted), &listed(&[live]), &aliases());
        assert_eq!(!changes.is_empty(), changed);
    }

    #[test_case("1 . alpn=h3,h2" ; "unquoted")]
    #[test_case("1  .  alpn=h3,h2" ; "extra_spaces")]
    fn an_https_record_listed_in_another_form_needs_no_change(content: &str) {
        let desired = spec(false).records(TTL);
        let live: Vec<Record> = desired
            .iter()
            .map(|wanted| match wanted.data.kind() {
                HTTPS => record(&wanted.name, RecordData::parse(HTTPS, content, None)),
                _ => wanted.clone(),
            })
            .collect();
        assert_eq!(diff(&desired, &listed(&live), &aliases()), Vec::new());
    }

    #[test]
    fn https_records_print_as_plan_lines() {
        let older = record(DEVICES, RecordData::parse(HTTPS, "1 . alpn=h2", None));
        let stray = https(RELAY_HOST);
        let lines: Vec<String> = diff(
            &[https(DEVICES), https("*.eu.d.caudra.net")],
            &listed(&[older, stray]),
            &aliases(),
        )
        .iter()
        .map(ToString::to_string)
        .collect();
        assert_eq!(
            lines,
            [
                r#"~ HTTPS *.d.caudra.net 1 . alpn="h2" (ttl 300) -> 1 . alpn="h3,h2" (ttl 300)"#,
                r#"+ HTTPS *.eu.d.caudra.net 1 . alpn="h3,h2" (ttl 300)"#,
                r#"- HTTPS relay.caudra.net 1 . alpn="h3,h2" (ttl 300)"#,
            ]
        );
    }

    #[test]
    fn a_ttl_or_a_proxy_flag_alone_is_a_change() {
        let wanted = record(RELAY_HOST, RecordData::A(IPV4));
        let proxied = record(
            RELAY_HOST,
            RecordData::Other {
                kind: "A".into(),
                content: format!("{IPV4} proxied"),
            },
        );
        let longer = Record::new(RELAY_HOST, PORKBUN_TTL, RecordData::A(IPV4));
        for live in [proxied, longer] {
            let changes = diff(slice::from_ref(&wanted), &listed(&[live]), &aliases());
            assert!(matches!(changes.as_slice(), [Change::Update { .. }]));
        }
    }

    #[test]
    fn changes_print_as_plan_lines() {
        let live = listed(&[mx(ZONE, 20, PORKBUN_MX[1]), txt(ZONE, PORKBUN_SPF)]);
        let lines: Vec<String> = diff(
            &[
                txt(ZONE, NO_MAIL_SPF),
                caa(DEVICE_ZONE, CAA_ISSUE_WILD, CAA_NO_CA),
            ],
            &live,
            &aliases(),
        )
        .iter()
        .map(ToString::to_string)
        .collect();
        assert_eq!(
            lines,
            [
                r#"~ TXT caudra.net "v=spf1 include:_spf.porkbun.com ~all" (ttl 300) -> "v=spf1 -all" (ttl 300)"#,
                r#"+ CAA d.caudra.net 0 issuewild ";" (ttl 300)"#,
                "- MX caudra.net 20 fwd2.porkbun.com (ttl 300)",
            ]
        );
    }

    #[tokio::test]
    async fn apply_brings_the_zone_to_the_plan_and_keeps_protected_records() {
        let zone = FakeZone::with(porkbun_default());
        let desired = spec(true).records(zone.min_ttl());
        for change in plan(&zone, &desired, &aliases()).await.unwrap() {
            change.apply(&zone).await.unwrap();
        }
        assert_eq!(plan(&zone, &desired, &aliases()).await.unwrap(), Vec::new());
        let kept = zone.snapshot();
        assert!(kept.contains(&txt(CHALLENGE, CHALLENGE_VALUE)));
        assert!(kept.iter().any(|record| record.data.kind() == NS));
        assert!(!kept.iter().any(|record| record.name == UNKNOWN));
    }

    #[tokio::test]
    async fn a_refused_change_leaves_the_zone_different() {
        let live = porkbun_default();
        let zone = FakeZone::with(live).refusing(STRAY_ID);
        let desired = spec(false).records(zone.min_ttl());
        let mut failed = 0;
        for change in plan(&zone, &desired, &aliases()).await.unwrap() {
            failed += usize::from(change.apply(&zone).await.is_err());
        }
        assert_eq!(failed, 1);
        assert_eq!(
            plan(&zone, &desired, &aliases()).await.unwrap(),
            vec![Change::Delete(ZoneRecord {
                id: STRAY_ID.into(),
                record: record(UNKNOWN, RecordData::A(OLD_IPV4)),
            })]
        );
    }

    #[test_case(RELAY_HOST, CNAME ; "cname_on_the_relay_host")]
    #[test_case(ZONE, ALIAS ; "porkbun_alias_at_the_apex")]
    fn a_name_held_by_an_alias_changes_type_in_place(name: &str, kind: &str) {
        let wanted = [
            record(name, RecordData::A(IPV4)),
            record(name, RecordData::Aaaa(IPV6)),
        ];
        let alias = record(
            name,
            RecordData::Other {
                kind: kind.into(),
                content: PARKING.into(),
            },
        );
        let live = listed(slice::from_ref(&alias));
        assert_eq!(
            diff(&wanted, &live, &aliases()),
            vec![
                Change::Update {
                    id: live[0].id.clone(),
                    from: alias,
                    to: wanted[0].clone(),
                },
                Change::Create(wanted[1].clone()),
            ]
        );
    }

    #[test]
    fn a_type_change_prints_the_new_type() {
        let alias = record(
            ZONE,
            RecordData::Other {
                kind: ALIAS.into(),
                content: PARKING.into(),
            },
        );
        let line = diff(
            &[record(ZONE, RecordData::A(IPV4))],
            &listed(&[alias]),
            &aliases(),
        )
        .remove(0);
        assert_eq!(
            line.to_string(),
            "~ ALIAS caudra.net pixie.porkbun.com (ttl 300) -> A caudra.net 192.0.2.1 (ttl 300)"
        );
    }

    #[test]
    fn the_digest_follows_the_planned_changes() {
        let desired = spec(true).records(TTL);
        let live = listed(&porkbun_default());
        let planned = diff(&desired, &live, &aliases());
        assert_eq!(digest(&planned), digest(&diff(&desired, &live, &aliases())));
        assert_ne!(digest(&planned), digest(&planned[1..]));
    }

    fn porkbun_listing(records: &[Value]) -> ResponseTemplate {
        ResponseTemplate::new(OK).set_body_json(serde_json::json!({
            "status": "SUCCESS", "records": records
        }))
    }

    #[tokio::test]
    async fn plans_and_applies_against_porkbun() {
        let server = MockServer::start().await;
        let retrieve = format!("/dns/retrieve/{ZONE}");
        let porkbun_ttl = PORKBUN_TTL.to_string();
        let ns = serde_json::json!({ "id": "1", "name": ZONE, "type": NS, "content": PORKBUN_NS, "ttl": "86400", "prio": null });
        let spf = serde_json::json!({ "id": "2", "name": ZONE, "type": TXT, "content": PORKBUN_SPF, "ttl": porkbun_ttl, "prio": null });
        let forward = serde_json::json!({ "id": "3", "name": ZONE, "type": MX, "content": PORKBUN_MX[0], "ttl": porkbun_ttl, "prio": "10" });
        Mock::given(method("GET"))
            .and(path(retrieve.as_str()))
            .respond_with(porkbun_listing(&[ns.clone(), spf, forward]))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        let applied = serde_json::json!({ "id": "2", "name": ZONE, "type": TXT, "content": NO_MAIL_SPF, "ttl": porkbun_ttl, "prio": null });
        Mock::given(method("GET"))
            .and(path(retrieve.as_str()))
            .respond_with(porkbun_listing(&[ns, applied]))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/dns/edit/{ZONE}/2").as_str()))
            .and(body_json(serde_json::json!({
                "name": "", "type": TXT, "content": NO_MAIL_SPF, "ttl": PORKBUN_TTL
            })))
            .respond_with(
                ResponseTemplate::new(OK).set_body_json(serde_json::json!({ "status": "SUCCESS" })),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/dns/delete/{ZONE}/3").as_str()))
            .respond_with(
                ResponseTemplate::new(OK).set_body_json(serde_json::json!({ "status": "SUCCESS" })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let zone = PorkbunDns::with_api_base(
            reqwest::Client::new(),
            PORKBUN_KEYS[0].into(),
            PORKBUN_KEYS[1].into(),
            ZONE.into(),
            server.uri(),
        );
        let desired = [txt(ZONE, NO_MAIL_SPF)]
            .map(|record| Record::new(&record.name, zone.min_ttl(), record.data));
        let changes = plan(&zone, &desired, &aliases()).await.unwrap();
        assert_eq!(changes.len(), 2);
        for change in &changes {
            change.apply(&zone).await.unwrap();
        }
        assert_eq!(plan(&zone, &desired, &aliases()).await.unwrap(), Vec::new());
    }

    fn cloudflare_listing(records: &[Value]) -> ResponseTemplate {
        ResponseTemplate::new(OK).set_body_json(serde_json::json!({
            "success": true, "errors": [], "result": records,
            "result_info": { "page": 1, "total_pages": 1 }
        }))
    }

    #[tokio::test]
    async fn plans_and_applies_against_cloudflare() {
        let server = MockServer::start().await;
        let records = format!("/zones/{CLOUDFLARE_ZONE}/dns_records");
        let ns = serde_json::json!({ "id": "a", "name": ZONE, "type": NS, "content": PORKBUN_NS, "ttl": 86400 });
        let proxied = serde_json::json!({ "id": "b", "name": RELAY_HOST, "type": "A", "content": IPV4.to_string(), "ttl": 1, "proxied": true });
        Mock::given(method("GET"))
            .and(path(records.as_str()))
            .respond_with(cloudflare_listing(&[ns.clone(), proxied]))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        let fixed = serde_json::json!({ "id": "b", "name": RELAY_HOST, "type": "A", "content": IPV4.to_string(), "ttl": TTL, "proxied": false });
        let created = serde_json::json!({ "id": "c", "name": "_dmarc.caudra.net", "type": TXT, "content": format!("\"{DMARC}\""), "ttl": TTL });
        Mock::given(method("GET"))
            .and(path(records.as_str()))
            .respond_with(cloudflare_listing(&[ns, fixed, created]))
            .expect(1)
            .mount(&server)
            .await;
        let id = serde_json::json!({ "success": true, "errors": [], "result": { "id": "b" } });
        Mock::given(method("PUT"))
            .and(path(format!("{records}/b").as_str()))
            .and(body_json(serde_json::json!({
                "type": "A", "name": RELAY_HOST, "content": IPV4.to_string(), "proxied": false, "ttl": TTL
            })))
            .respond_with(ResponseTemplate::new(OK).set_body_json(&id))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(records.as_str()))
            .and(body_json(serde_json::json!({
                "type": TXT, "name": "_dmarc.caudra.net", "content": format!("\"{DMARC}\""), "ttl": TTL
            })))
            .respond_with(ResponseTemplate::new(OK).set_body_json(&id))
            .expect(1)
            .mount(&server)
            .await;
        let zone = CloudflareDns::with_api_base(
            reqwest::Client::new(),
            CLOUDFLARE_TOKEN.into(),
            CLOUDFLARE_ZONE.into(),
            server.uri(),
        );
        let desired = [
            record(RELAY_HOST, RecordData::A(IPV4)),
            txt("_dmarc.caudra.net", DMARC),
        ];
        let changes = plan(&zone, &desired, &aliases()).await.unwrap();
        assert!(matches!(
            changes.as_slice(),
            [Change::Update { .. }, Change::Create(_)]
        ));
        for change in &changes {
            change.apply(&zone).await.unwrap();
        }
        assert_eq!(plan(&zone, &desired, &aliases()).await.unwrap(), Vec::new());
    }
}
