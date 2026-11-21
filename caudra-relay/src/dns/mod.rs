//! DNS records through a DNS host's API: the record model every host maps to and from, the
//! [`ZoneApi`] each host implements, the DNS-01 challenge layer the issuer uses, and the
//! declarative zone `caudra-relay dns` keeps.

mod challenges;
mod cloudflare;
mod porkbun;
mod svcb;
mod zone;

use std::{
    fmt,
    net::{Ipv4Addr, Ipv6Addr},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;

pub use challenges::{ChallengeAlias, ChallengeDns, RELAY_ALIAS_LABEL};
pub use cloudflare::CloudflareDns;
pub use porkbun::PorkbunDns;
pub use svcb::SvcParams;
use svcb::parse_https;
pub use zone::{
    Change, Location, RelayAddresses, Relays, ZoneSpec, diff, digest, is_lets_encrypt_account, plan,
};

use crate::issuer::DnsError;

pub const A: &str = "A";
pub const AAAA: &str = "AAAA";
pub const CAA: &str = "CAA";
pub const MX: &str = "MX";
pub const TXT: &str = "TXT";
pub const NS: &str = "NS";
pub const SOA: &str = "SOA";
pub const CNAME: &str = "CNAME";
/// A service binding for HTTPS (RFC 9460).
pub const HTTPS: &str = "HTTPS";
/// Porkbun's apex alias, which no address record may sit beside.
pub const ALIAS: &str = "ALIAS";
/// The exchange of a null MX record (RFC 7505), which says the name takes no mail.
pub const NULL_MX: &str = ".";
const QUOTE: char = '"';
/// Flags, tag and value.
const CAA_FIELDS: usize = 3;
/// Marks RFC 3597's generic form of record data, `\# <length> <hex>`.
const GENERIC_DATA: &str = "\\#";
const HEX_RADIX: u32 = 16;
const HEX_DIGITS_PER_BYTE: usize = 2;
const MAX_DNS_LABEL: usize = 63;

/// What a record holds, by type. Hosts store content differently, so each maps its own format
/// to and from this one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordData {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    Caa {
        flags: u8,
        tag: String,
        value: String,
    },
    Mx {
        priority: u16,
        exchange: String,
    },
    Txt(String),
    /// The target, lower case and without the final dot.
    Cname(String),
    /// The target is `.`, the owner name itself, since the parser reads no other.
    Https {
        priority: u16,
        target: String,
        params: SvcParams,
    },
    /// A type this crate does not manage, or content it cannot read, kept as the host shows it.
    Other {
        kind: String,
        content: String,
    },
}

impl RecordData {
    /// Reads a record from its type, its content in presentation format with TXT unquoted, and
    /// the MX priority a host keeps beside the content.
    pub fn parse(kind: &str, content: &str, priority: Option<u16>) -> Self {
        let other = || Self::Other {
            kind: kind.to_ascii_uppercase(),
            content: content.to_owned(),
        };
        match kind.to_ascii_uppercase().as_str() {
            A => content.parse().map_or_else(|_| other(), Self::A),
            AAAA => content.parse().map_or_else(|_| other(), Self::Aaaa),
            CAA => parse_caa(content).unwrap_or_else(other),
            MX => match priority {
                Some(priority) => Self::Mx {
                    priority,
                    exchange: host_name(content),
                },
                None => other(),
            },
            TXT => Self::Txt(content.to_owned()),
            CNAME => Self::Cname(host_name(content)),
            HTTPS => parse_https(content).unwrap_or_else(other),
            _ => other(),
        }
    }

    pub fn kind(&self) -> &str {
        match self {
            Self::A(_) => A,
            Self::Aaaa(_) => AAAA,
            Self::Caa { .. } => CAA,
            Self::Mx { .. } => MX,
            Self::Txt(_) => TXT,
            Self::Cname(_) => CNAME,
            Self::Https { .. } => HTTPS,
            Self::Other { kind, .. } => kind,
        }
    }

    /// The MX priority, the one field hosts keep outside the content.
    pub fn priority(&self) -> Option<u16> {
        match self {
            Self::Mx { priority, .. } => Some(*priority),
            _ => None,
        }
    }

    /// The content without the MX priority, and TXT unquoted, as most host APIs take it.
    pub fn content(&self) -> String {
        match self {
            Self::A(address) => address.to_string(),
            Self::Aaaa(address) => address.to_string(),
            Self::Caa { flags, tag, value } => format!("{flags} {tag} {}", quoted(value)),
            Self::Mx { exchange, .. } => exchange.clone(),
            Self::Cname(target) => target.clone(),
            Self::Txt(text) => text.clone(),
            Self::Https {
                priority,
                target,
                params,
            } if params.is_empty() => format!("{priority} {target}"),
            Self::Https {
                priority,
                target,
                params,
            } => format!("{priority} {target} {params}"),
            Self::Other { content, .. } => content.clone(),
        }
    }
}

/// Presentation format, as a zone file shows the record's data.
impl fmt::Display for RecordData {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mx { priority, exchange } => write!(formatter, "{priority} {exchange}"),
            Self::Txt(text) => formatter.write_str(&quoted(text)),
            data => formatter.write_str(&data.content()),
        }
    }
}

/// A record by name, lower case and without the final dot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub name: String,
    pub ttl: u32,
    pub data: RecordData,
}

impl Record {
    pub fn new(name: &str, ttl: u32, data: RecordData) -> Self {
        Self {
            name: host_name(name),
            ttl,
            data,
        }
    }
}

impl fmt::Display for Record {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} {} {} (ttl {})",
            self.data.kind(),
            self.name,
            self.data,
            self.ttl
        )
    }
}

/// A record as the host lists it, with the id that changes or removes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoneRecord {
    pub id: String,
    pub record: Record,
}

/// The records of one zone at one DNS host.
#[async_trait]
pub trait ZoneApi: Send + Sync + 'static {
    /// The lowest TTL the host accepts.
    fn min_ttl(&self) -> u32;

    /// How long a new record may take to reach public resolvers.
    fn propagation_deadline(&self) -> Duration;

    async fn list(&self) -> Result<Vec<ZoneRecord>, DnsError>;

    /// Creates the record and returns its id.
    async fn create(&self, record: &Record) -> Result<String, DnsError>;

    async fn update(&self, id: &str, record: &Record) -> Result<(), DnsError>;

    async fn delete(&self, id: &str) -> Result<(), DnsError>;

    /// Host settings that change what the zone serves beyond its listed records.
    async fn notices(&self) -> Vec<String> {
        Vec::new()
    }
}

/// Which DNS host holds the zone, and the credentials it takes.
pub enum ZoneAccess {
    Cloudflare {
        token: String,
        zone_id: String,
    },
    Porkbun {
        api_key: String,
        secret_api_key: String,
        /// The registered domain, such as `caudra.net`.
        domain: String,
    },
}

impl ZoneAccess {
    pub fn connect(self, http: reqwest::Client) -> Arc<dyn ZoneApi> {
        match self {
            Self::Cloudflare { token, zone_id } => {
                Arc::new(CloudflareDns::new(http, token, zone_id))
            }
            Self::Porkbun {
                api_key,
                secret_api_key,
                domain,
            } => Arc::new(PorkbunDns::new(http, api_key, secret_api_key, domain)),
        }
    }
}

/// Whether `name` lies strictly below `zone`, both compared lower case without a final dot.
pub fn below(name: &str, zone: &str) -> bool {
    let (name, zone) = (host_name(name), host_name(zone));
    name.strip_suffix(zone.as_str())
        .and_then(|label| label.strip_suffix('.'))
        .is_some_and(|label| !label.is_empty())
}

/// Whether `name` is `zone` or lies below it.
pub fn at_or_below(name: &str, zone: &str) -> bool {
    host_name(name) == host_name(zone) || below(name, zone)
}

/// Whether one name is the other or lies below it, so their records would share a namespace.
pub fn overlap(first: &str, second: &str) -> bool {
    at_or_below(first, second) || below(second, first)
}

/// Whether `label` is one lower-case DNS label of letters, digits and hyphens, neither starting
/// nor ending with a hyphen, as a location or a name below a zone.
pub fn is_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= MAX_DNS_LABEL
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// A host name lower case and without the final dot. The root stays `.`.
fn host_name(name: &str) -> String {
    match name.trim() {
        "" | NULL_MX => NULL_MX.to_owned(),
        name => name.trim_end_matches('.').to_ascii_lowercase(),
    }
}

fn quoted(value: &str) -> String {
    format!("{QUOTE}{value}{QUOTE}")
}

/// Reads `0 issue "letsencrypt.org"`, quotes optional, or the same data in RFC 3597's generic
/// form, which some resolvers answer with.
fn parse_caa(content: &str) -> Option<RecordData> {
    if content.trim_start().starts_with(GENERIC_DATA) {
        return parse_generic_caa(content);
    }
    let mut fields = content.trim().splitn(CAA_FIELDS, ' ');
    let (flags, tag, value) = (fields.next()?, fields.next()?, fields.next()?);
    Some(RecordData::Caa {
        flags: flags.parse().ok()?,
        tag: tag.to_ascii_lowercase(),
        value: value.trim().trim_matches(QUOTE).to_owned(),
    })
}

/// Reads `\# <length> <hex>`: one flags byte, the tag's length, the tag, then the value.
fn parse_generic_caa(content: &str) -> Option<RecordData> {
    let mut fields = content.split_whitespace();
    if fields.next()? != GENERIC_DATA {
        return None;
    }
    let length: usize = fields.next()?.parse().ok()?;
    let hex: String = fields.collect();
    let bytes = hex
        .as_bytes()
        .chunks(HEX_DIGITS_PER_BYTE)
        .map(|digits| u8::from_str_radix(str::from_utf8(digits).ok()?, HEX_RADIX).ok())
        .collect::<Option<Vec<u8>>>()?;
    if bytes.len() != length {
        return None;
    }
    let (&flags, rest) = bytes.split_first()?;
    let (&tag_length, rest) = rest.split_first()?;
    let (tag, value) = rest.split_at_checked(usize::from(tag_length))?;
    Some(RecordData::Caa {
        flags,
        tag: str::from_utf8(tag).ok()?.to_ascii_lowercase(),
        value: str::from_utf8(value).ok()?.to_owned(),
    })
}

#[cfg(debug_assertions)]
pub mod fake {
    use std::{
        sync::{Mutex, MutexGuard, PoisonError},
        time::Duration,
    };

    use async_trait::async_trait;

    use super::{ALIAS, CNAME, Change, Record, ZoneApi, ZoneRecord};
    use crate::issuer::DnsError;

    pub const FAKE_MIN_TTL: u32 = 60;
    pub const NAME_TAKEN: &str = "the name holds a CNAME or ALIAS";
    const FAKE_DEADLINE: Duration = Duration::ZERO;

    /// A zone in memory, which refuses a record beside a CNAME or ALIAS as DNS hosts do. Ids
    /// count up from the records it starts with.
    #[derive(Default)]
    pub struct FakeZone {
        records: Mutex<Vec<ZoneRecord>>,
        /// Every change made since it started, in order.
        changes: Mutex<Vec<Change>>,
        /// Ids whose changes, and names whose creations, fail, to stand in for a host that
        /// refuses a write.
        refused: Vec<String>,
    }

    impl FakeZone {
        pub fn refusing(mut self, id_or_name: &str) -> Self {
            self.refused.push(id_or_name.to_owned());
            self
        }

        pub fn with(records: Vec<Record>) -> Self {
            let zone = Self::default();
            for record in records {
                zone.insert(record);
            }
            zone
        }

        fn records(&self) -> MutexGuard<'_, Vec<ZoneRecord>> {
            self.records.lock().unwrap_or_else(PoisonError::into_inner)
        }

        fn log(&self, change: Change) {
            self.changes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(change);
        }

        pub fn changes(&self) -> Vec<Change> {
            self.changes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }

        fn insert(&self, record: Record) -> String {
            let mut records = self.records();
            let id = records
                .iter()
                .filter_map(|kept| kept.id.parse::<u64>().ok())
                .max()
                .map_or(0, |last| last + 1)
                .to_string();
            records.push(ZoneRecord {
                id: id.clone(),
                record,
            });
            id
        }

        pub fn snapshot(&self) -> Vec<Record> {
            self.records()
                .iter()
                .map(|kept| kept.record.clone())
                .collect()
        }

        fn check(&self, id: &str) -> Result<(), DnsError> {
            match self.refused.iter().any(|refused| refused == id) {
                true => Err(DnsError::Api(id.to_owned())),
                false => Ok(()),
            }
        }
    }

    #[async_trait]
    impl ZoneApi for FakeZone {
        fn min_ttl(&self) -> u32 {
            FAKE_MIN_TTL
        }

        fn propagation_deadline(&self) -> Duration {
            FAKE_DEADLINE
        }

        async fn list(&self) -> Result<Vec<ZoneRecord>, DnsError> {
            Ok(self.records().clone())
        }

        async fn create(&self, record: &Record) -> Result<String, DnsError> {
            self.check(&record.name)?;
            let taken = self.records().iter().any(|kept| {
                kept.record.name == record.name && [CNAME, ALIAS].contains(&kept.record.data.kind())
            });
            if taken {
                return Err(DnsError::Api(NAME_TAKEN.to_owned()));
            }
            let id = self.insert(record.clone());
            self.log(Change::Create(record.clone()));
            Ok(id)
        }

        async fn update(&self, id: &str, record: &Record) -> Result<(), DnsError> {
            self.check(id)?;
            let mut updated = Vec::new();
            for kept in self.records().iter_mut().filter(|kept| kept.id == id) {
                updated.push(Change::Update {
                    id: id.to_owned(),
                    from: kept.record.clone(),
                    to: record.clone(),
                });
                kept.record = record.clone();
            }
            updated.into_iter().for_each(|change| self.log(change));
            Ok(())
        }

        async fn delete(&self, id: &str) -> Result<(), DnsError> {
            self.check(id)?;
            let mut deleted = Vec::new();
            self.records().retain(|kept| match kept.id == id {
                true => {
                    deleted.push(Change::Delete(kept.clone()));
                    false
                }
                false => true,
            });
            deleted.into_iter().for_each(|change| self.log(change));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{Record, RecordData, at_or_below, below, overlap};

    const TTL: u32 = 600;
    const ZONE: &str = "caudra.net";

    #[test_case("relay.caudra.net", true, true ; "below")]
    #[test_case("Relay.Caudra.NET.", true, true ; "case_and_final_dot")]
    #[test_case("caudra.net", false, true ; "the_zone")]
    #[test_case("notcaudra.net", false, false ; "shared_suffix")]
    #[test_case("caudra.org", false, false ; "elsewhere")]
    fn names_compare_by_labels(name: &str, strictly_below: bool, at_or_under: bool) {
        assert_eq!(below(name, ZONE), strictly_below);
        assert_eq!(at_or_below(name, ZONE), at_or_under);
    }

    #[test_case("d.caudra.net", "relay.caudra.net", false ; "siblings")]
    #[test_case("d.caudra.net", "d.caudra.net", true ; "equal")]
    #[test_case("relay.d.caudra.net", "d.caudra.net", true ; "first_below")]
    #[test_case("d.caudra.net", "x.d.caudra.net", true ; "second_below")]
    fn overlapping_names_share_a_namespace(first: &str, second: &str, overlapping: bool) {
        assert_eq!(overlap(first, second), overlapping);
    }

    #[test_case("A", "192.0.2.1", None, "A relay.caudra.net 192.0.2.1 (ttl 600)" ; "a")]
    #[test_case("aaaa", "2001:db8::1", None, "AAAA relay.caudra.net 2001:db8::1 (ttl 600)" ; "aaaa")]
    #[test_case("CAA", "0 ISSUE letsencrypt.org", None, r#"CAA relay.caudra.net 0 issue "letsencrypt.org" (ttl 600)"# ; "caa_unquoted")]
    #[test_case("MX", "Fwd1.Porkbun.com.", Some(10), "MX relay.caudra.net 10 fwd1.porkbun.com (ttl 600)" ; "mx")]
    #[test_case("MX", ".", Some(0), "MX relay.caudra.net 0 . (ttl 600)" ; "null_mx")]
    #[test_case("TXT", "v=spf1 -all", None, r#"TXT relay.caudra.net "v=spf1 -all" (ttl 600)"# ; "txt")]
    #[test_case("A", "not an address", None, "A relay.caudra.net not an address (ttl 600)" ; "unreadable")]
    #[test_case("CNAME", "_Relay.D.Caudra.net.", None, "CNAME relay.caudra.net _relay.d.caudra.net (ttl 600)" ; "cname_final_dot")]
    #[test_case("https", "1  .  alpn=h3,h2", None, r#"HTTPS relay.caudra.net 1 . alpn="h3,h2" (ttl 600)"# ; "https")]
    #[test_case("SRV", "10 5 443 example.com.", None, "SRV relay.caudra.net 10 5 443 example.com. (ttl 600)" ; "other_type")]
    #[test_case("CAA", r"\# 22 00 05 69 73 73 75 65 6c 65 74 73 65 6e 63 72 79 70 74 2e 6f 72 67", None, r#"CAA relay.caudra.net 0 issue "letsencrypt.org" (ttl 600)"# ; "caa_generic")]
    #[test_case("CAA", r"\# 22 000569737375656c657473656e63727970742e6f7267", None, r#"CAA relay.caudra.net 0 issue "letsencrypt.org" (ttl 600)"# ; "caa_generic_unspaced")]
    #[test_case("CAA", r"\# 23 00 05 69 73 73 75 65 6c 65 74 73 65 6e 63 72 79 70 74 2e 6f 72 67", None, r"CAA relay.caudra.net \# 23 00 05 69 73 73 75 65 6c 65 74 73 65 6e 63 72 79 70 74 2e 6f 72 67 (ttl 600)" ; "caa_generic_wrong_length")]
    fn records_read_and_print_in_presentation_format(
        kind: &str,
        content: &str,
        priority: Option<u16>,
        shown: &str,
    ) {
        let record = Record::new(
            "Relay.Caudra.net.",
            TTL,
            RecordData::parse(kind, content, priority),
        );
        assert_eq!(record.to_string(), shown);
    }
}
