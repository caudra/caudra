//! DNS-01 answers through any [`ZoneApi`], limited to the relay's own challenge records, and the
//! public-resolver checks around them.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use http::header::ACCEPT;
use serde::Deserialize;
use tokio::time::{Instant, sleep};
use tracing::{debug, info, warn};
use url::Url;

use super::{CAA, QUOTE, Record, RecordData, TXT, ZoneApi, parse_caa};
use crate::issuer::{DnsError, DnsProvider, TxtRecord};

/// Cloudflare's public resolver, asked over DNS-over-HTTPS whether a new record is visible.
const RESOLVER: &str = "https://cloudflare-dns.com/dns-query";
const DNS_JSON: &str = "application/dns-json";
/// Hosts serve a new record within seconds, so the first look waits a little.
const PROPAGATION_FLOOR: Duration = Duration::from_secs(2);
const PROPAGATION_POLL: Duration = Duration::from_secs(2);
const CHALLENGE_PREFIX: &str = "_acme-challenge.";
/// The TTL challenge records ask for, raised to the host's minimum.
const TXT_TTL: u32 = 60;
const CAA_ISSUE: &str = "issue";
const CAA_ISSUE_WILD: &str = "issuewild";
const CAA_SEPARATOR: char = ';';
const CAA_ACCOUNT: &str = "accounturi";
const CAA_METHODS: &str = "validationmethods";
const DNS_01: &str = "dns-01";

/// Changes TXT records through a [`ZoneApi`], and only `_acme-challenge.<name>.<device zone>`.
pub struct ChallengeDns {
    zone: Arc<dyn ZoneApi>,
    http: reqwest::Client,
    resolver: String,
    propagation: Propagation,
    device_zone: String,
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
    pub fn new(zone: Arc<dyn ZoneApi>, http: reqwest::Client, device_zone: String) -> Self {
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
            device_zone,
        }
    }

    fn check_name(&self, name: &str) -> Result<(), DnsError> {
        let target = name.strip_prefix(CHALLENGE_PREFIX);
        let allowed = target.is_some_and(|target| {
            target
                .strip_suffix(self.device_zone.as_str())
                .and_then(|label| label.strip_suffix('.'))
                .is_some_and(|label| !label.is_empty() && !label.contains('.'))
        });
        match allowed {
            true => Ok(()),
            false => Err(DnsError::OutsideZone(name.to_owned())),
        }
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

    async fn resolves(&self, name: &str, value: &str) -> Result<bool, DnsError> {
        Ok(self
            .resolve(name, TXT)
            .await?
            .iter()
            .any(|data| data.trim_matches(QUOTE) == value))
    }
}

/// Whether the CAA records `records`, in presentation format, let only the ACME account at
/// `account_url` issue, and only through DNS-01. With no `issue` record any CA may issue, and
/// an `issuewild` record must forbid wildcards or be bound the same way.
fn caa_binds(records: &[String], account_url: &str) -> bool {
    let tagged: Vec<(String, String)> = records
        .iter()
        .filter_map(|record| match parse_caa(record) {
            Some(RecordData::Caa { tag, value, .. }) => Some((tag, value)),
            _ => None,
        })
        .collect();
    let bound = |value: &str| {
        caa_parameter(value, CAA_ACCOUNT) == Some(account_url)
            && caa_parameter(value, CAA_METHODS)
                .is_some_and(|methods| methods.split(',').all(|method| method == DNS_01))
    };
    let mut issuing = tagged.iter().filter(|(tag, _)| tag == CAA_ISSUE).peekable();
    issuing.peek().is_some()
        && issuing.all(|(_, value)| bound(value))
        && tagged
            .iter()
            .filter(|(tag, _)| tag == CAA_ISSUE_WILD)
            .all(|(_, value)| forbids(value) || bound(value))
}

/// Whether a CAA value names no CA, so none may issue.
fn forbids(value: &str) -> bool {
    value
        .split(CAA_SEPARATOR)
        .next()
        .is_none_or(|issuer| issuer.trim().is_empty())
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
    async fn set_txt(&self, name: &str, value: &str) -> Result<TxtRecord, DnsError> {
        self.check_name(name)?;
        let record = Record::new(
            name,
            TXT_TTL.max(self.zone.min_ttl()),
            RecordData::Txt(value.to_owned()),
        );
        Ok(TxtRecord {
            name: name.to_owned(),
            id: self.zone.create(&record).await?,
        })
    }

    async fn remove_txt(&self, record: &TxtRecord) -> Result<(), DnsError> {
        self.check_name(&record.name)?;
        self.zone.delete(&record.id).await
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
        let zone = self.device_zone.as_str();
        match self.resolve(zone, CAA).await {
            Ok(records) if caa_binds(&records, account_url) => {
                info!(
                    zone,
                    "CAA binds device names to this ACME account and DNS-01"
                );
            }
            Ok(records) => warn!(
                zone,
                account = account_url,
                ?records,
                "CAA on the device zone does not bind issuance to this ACME account and DNS-01, so whoever controls the relay could get certificates for device names"
            ),
            Err(error) => warn!(zone, %error, "could not check CAA on the device zone"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use tempfile::TempDir;
    use test_case::test_case;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{header, method, path, query_param},
    };

    use super::{ChallengeDns, DNS_JSON, Propagation, TXT_TTL, caa_binds};
    use crate::{
        Challenges, Registry,
        dns::{
            CAA, CloudflareDns, Record, RecordData, TXT,
            fake::{FAKE_MIN_TTL, FakeZone},
        },
        issuer::{DnsError, DnsProvider, TxtRecord},
    };

    const NAME: &str = "_acme-challenge.quiet-otter-7f3k.d.caudra.net";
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
    const CAA_NO_CA: &str = ";";
    const NO_WILDCARDS: &str = r#"0 issuewild ";""#;
    const NO_WILDCARDS_EMPTY: &str = r#"0 issuewild """#;
    const BOUND_WILDCARDS: &str = r#"0 issuewild "letsencrypt.org; accounturi=https://acme-v02.api.letsencrypt.org/acme/acct/1; validationmethods=dns-01""#;
    const ANY_WILDCARDS: &str = r#"0 issuewild "letsencrypt.org""#;

    fn challenges(zone: Arc<FakeZone>, resolver: String) -> ChallengeDns {
        ChallengeDns {
            resolver,
            propagation: Propagation {
                floor: Duration::ZERO,
                poll: Duration::ZERO,
                deadline: Duration::ZERO,
            },
            ..ChallengeDns::new(zone, reqwest::Client::new(), DEVICE_ZONE.into())
        }
    }

    fn offline() -> ChallengeDns {
        challenges(Arc::default(), RESOLVER_PATH.into())
    }

    #[test_case("_acme-challenge.relay.caudra.net", false ; "relay_host")]
    #[test_case(NAME, true ; "device")]
    #[test_case("_acme-challenge.a.b.d.caudra.net", false ; "nested_device")]
    #[test_case("_acme-challenge.d.caudra.net", false ; "zone_apex")]
    #[test_case("quiet-otter-7f3k.d.caudra.net", false ; "not_a_challenge")]
    #[test_case("_acme-challenge.caudra.net", false ; "parent_zone")]
    fn only_device_challenge_records_may_change(name: &str, allowed: bool) {
        assert_eq!(offline().check_name(name).is_ok(), allowed);
    }

    #[tokio::test]
    async fn sets_finds_and_removes_challenge_records_through_the_zone() {
        let unrelated = Record::new(NAME, TXT_TTL, RecordData::Txt(OTHER_VALUE.into()));
        let zone = Arc::new(FakeZone::with(vec![unrelated.clone()]));
        let dns = challenges(Arc::clone(&zone), RESOLVER_PATH.into());
        let record = dns.set_txt(NAME, VALUE).await.unwrap();
        assert_eq!(
            zone.snapshot()[1],
            Record::new(
                NAME,
                TXT_TTL.max(FAKE_MIN_TTL),
                RecordData::Txt(VALUE.into())
            )
        );
        assert_eq!(
            dns.find_txt(NAME, VALUE).await.unwrap(),
            vec![record.clone()]
        );
        dns.remove_txt(&record).await.unwrap();
        assert_eq!(zone.snapshot(), vec![unrelated]);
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
        let dns = challenges(Arc::default(), format!("{}{RESOLVER_PATH}", server.uri()));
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
        let dns = challenges(Arc::default(), format!("{}{RESOLVER_PATH}", server.uri()));
        match dns.wait_visible(NAME, VALUE).await {
            Err(DnsError::NotVisible(name)) => assert_eq!(name, NAME),
            other => panic!("expected the record to stay invisible, got {other:?}"),
        }
    }

    #[test_case(&[BOUND, NO_WILDCARDS], true ; "bound")]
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

    #[tokio::test]
    async fn checks_caa_on_the_device_zone() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(RESOLVER_PATH))
            .and(query_param("name", DEVICE_ZONE))
            .and(query_param("type", CAA))
            .respond_with(resolution(&[BOUND.to_owned()]))
            .expect(1)
            .mount(&server)
            .await;
        challenges(Arc::default(), format!("{}{RESOLVER_PATH}", server.uri()))
            .check_caa(ACCOUNT)
            .await;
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
            generic_caa(CAA_WILD_TAG, CAA_NO_CA),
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
                { "id": "other", "name": NAME, "type": TXT, "content": format!("\"{OTHER_VALUE}\""), "ttl": TXT_TTL },
            ])))
            .mount(&server)
            .await;
        page("2")
            .respond_with(cloudflare_page(2, serde_json::json!([
                { "id": LEFT_OVER_ID, "name": NAME, "type": TXT, "content": format!("\"{VALUE}\""), "ttl": TXT_TTL },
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
            DEVICE_ZONE.into(),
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
