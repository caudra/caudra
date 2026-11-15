//! DNS-01 answers through the Cloudflare API, limited to the relay's own challenge records.

use std::time::Duration;

use async_trait::async_trait;
use http::header::ACCEPT;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::time::{Instant, sleep};
use tracing::debug;
use url::Url;

use crate::issuer::{DnsError, DnsProvider, TxtRecord};

const API_BASE: &str = "https://api.cloudflare.com/client/v4";
/// Cloudflare's public resolver, asked over DNS-over-HTTPS whether a new record is visible.
const RESOLVER: &str = "https://cloudflare-dns.com/dns-query";
const DNS_JSON: &str = "application/dns-json";
const QUOTE: char = '"';
/// Cloudflare serves a new record within seconds, so the first look waits a little.
const PROPAGATION_FLOOR: Duration = Duration::from_secs(2);
const PROPAGATION_POLL: Duration = Duration::from_secs(2);
const PROPAGATION_DEADLINE: Duration = Duration::from_secs(120);
const CHALLENGE_PREFIX: &str = "_acme-challenge.";
const TXT: &str = "TXT";
const TXT_TTL: u32 = 60;
const NO_MESSAGE: &str = "no error message";
/// One page of DNS records, far more than the challenge records one name ever holds.
const PER_PAGE: &str = "100";

/// Changes TXT records in one Cloudflare zone, and only `_acme-challenge.<relay host>` or
/// `_acme-challenge.<name>.<device zone>`.
pub struct CloudflareDns {
    http: reqwest::Client,
    api_base: String,
    resolver: String,
    propagation: Propagation,
    token: String,
    zone_id: String,
    relay_host: String,
    device_zone: String,
}

/// How [`CloudflareDns::wait_visible`] polls the resolver.
struct Propagation {
    floor: Duration,
    poll: Duration,
    deadline: Duration,
}

#[derive(Serialize)]
struct NewRecord<'a> {
    r#type: &'a str,
    name: &'a str,
    content: String,
    ttl: u32,
}

#[derive(Deserialize)]
struct Envelope<T> {
    success: bool,
    #[serde(default)]
    errors: Vec<ApiMessage>,
    result: Option<T>,
}

#[derive(Deserialize)]
struct ApiMessage {
    message: String,
}

#[derive(Deserialize)]
struct RecordId {
    id: String,
}

#[derive(Deserialize)]
struct DeletedRecord {}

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

impl CloudflareDns {
    pub fn new(
        http: reqwest::Client,
        token: String,
        zone_id: String,
        relay_host: String,
        device_zone: String,
    ) -> Self {
        Self {
            http,
            api_base: API_BASE.to_owned(),
            resolver: RESOLVER.to_owned(),
            propagation: Propagation {
                floor: PROPAGATION_FLOOR,
                poll: PROPAGATION_POLL,
                deadline: PROPAGATION_DEADLINE,
            },
            token,
            zone_id,
            relay_host,
            device_zone,
        }
    }

    fn check_name(&self, name: &str) -> Result<(), DnsError> {
        let target = name.strip_prefix(CHALLENGE_PREFIX);
        let allowed = target.is_some_and(|target| {
            target == self.relay_host
                || target
                    .strip_suffix(self.device_zone.as_str())
                    .and_then(|label| label.strip_suffix('.'))
                    .is_some_and(|label| !label.is_empty() && !label.contains('.'))
        });
        match allowed {
            true => Ok(()),
            false => Err(DnsError::OutsideZone(name.to_owned())),
        }
    }

    fn records_url(&self) -> String {
        format!("{}/zones/{}/dns_records", self.api_base, self.zone_id)
    }

    async fn resolves(&self, name: &str, value: &str) -> Result<bool, DnsError> {
        let url = Url::parse_with_params(&self.resolver, [("name", name), ("type", TXT)])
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
            .iter()
            .any(|answer| answer.data.trim_matches(QUOTE) == value))
    }

    async fn send<T: DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, DnsError> {
        let envelope: Envelope<T> = request
            .bearer_auth(&self.token)
            .send()
            .await?
            .json()
            .await?;
        match envelope.result {
            Some(result) if envelope.success => Ok(result),
            _ => Err(DnsError::Api(
                envelope
                    .errors
                    .into_iter()
                    .map(|error| error.message)
                    .reduce(|all, message| format!("{all}; {message}"))
                    .unwrap_or_else(|| NO_MESSAGE.to_owned()),
            )),
        }
    }
}

/// TXT content as Cloudflare stores it.
fn quoted(value: &str) -> String {
    format!("{QUOTE}{value}{QUOTE}")
}

#[async_trait]
impl DnsProvider for CloudflareDns {
    async fn set_txt(&self, name: &str, value: &str) -> Result<TxtRecord, DnsError> {
        self.check_name(name)?;
        let record = NewRecord {
            r#type: TXT,
            name,
            content: quoted(value),
            ttl: TXT_TTL,
        };
        let created: RecordId = self
            .send(self.http.post(self.records_url()).json(&record))
            .await?;
        Ok(TxtRecord {
            name: name.to_owned(),
            id: created.id,
        })
    }

    async fn remove_txt(&self, record: &TxtRecord) -> Result<(), DnsError> {
        self.check_name(&record.name)?;
        let url = format!("{}/{}", self.records_url(), record.id);
        let _: DeletedRecord = self.send(self.http.delete(url)).await?;
        Ok(())
    }

    async fn find_txt(&self, name: &str, value: &str) -> Result<Vec<TxtRecord>, DnsError> {
        self.check_name(name)?;
        let content = quoted(value);
        let url = Url::parse_with_params(
            &self.records_url(),
            [
                ("type", TXT),
                ("name", name),
                ("content", content.as_str()),
                ("per_page", PER_PAGE),
            ],
        )
        .map_err(|error| DnsError::Api(error.to_string()))?;
        let found: Vec<RecordId> = self.send(self.http.get(url)).await?;
        Ok(found
            .into_iter()
            .map(|record| TxtRecord {
                name: name.to_owned(),
                id: record.id,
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
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use test_case::test_case;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, header, method, path, query_param},
    };

    use super::{API_BASE, CloudflareDns, DNS_JSON, PER_PAGE, Propagation, TXT, TXT_TTL};
    use crate::issuer::{DnsError, DnsProvider, TxtRecord};

    const TOKEN: &str = "zone-token";
    const ZONE_ID: &str = "zone-id";
    const RECORD_ID: &str = "record-id";
    const NAME: &str = "_acme-challenge.quiet-otter-7f3k.d.caudra.net";
    const VALUE: &str = "challenge-digest";
    const REFUSAL: &str = "record already exists";
    const RESOLVER_PATH: &str = "/dns-query";
    const LONG_DEADLINE: Duration = Duration::from_secs(60 * 60);

    fn dns(api_base: String) -> CloudflareDns {
        CloudflareDns {
            resolver: format!("{api_base}{RESOLVER_PATH}"),
            propagation: Propagation {
                floor: Duration::ZERO,
                poll: Duration::ZERO,
                deadline: Duration::ZERO,
            },
            api_base,
            ..CloudflareDns::new(
                reqwest::Client::new(),
                TOKEN.into(),
                ZONE_ID.into(),
                "relay.caudra.net".into(),
                "d.caudra.net".into(),
            )
        }
    }

    #[test_case("_acme-challenge.relay.caudra.net", true ; "relay_host")]
    #[test_case(NAME, true ; "device")]
    #[test_case("_acme-challenge.a.b.d.caudra.net", false ; "nested_device")]
    #[test_case("_acme-challenge.d.caudra.net", false ; "zone_apex")]
    #[test_case("quiet-otter-7f3k.d.caudra.net", false ; "not_a_challenge")]
    #[test_case("_acme-challenge.caudra.net", false ; "parent_zone")]
    fn only_challenge_records_of_the_relay_may_change(name: &str, allowed: bool) {
        assert_eq!(dns(API_BASE.into()).check_name(name).is_ok(), allowed);
    }

    #[tokio::test]
    async fn sets_and_removes_a_txt_record() {
        let server = MockServer::start().await;
        let records = format!("/zones/{ZONE_ID}/dns_records");
        Mock::given(method("POST"))
            .and(path(records.as_str()))
            .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
            .and(body_json(serde_json::json!({
                "type": TXT, "name": NAME, "content": format!("\"{VALUE}\""), "ttl": TXT_TTL
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "success": true, "errors": [], "result": { "id": RECORD_ID }
            })))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path(format!("{records}/{RECORD_ID}").as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "success": true, "errors": [], "result": { "id": RECORD_ID }
            })))
            .expect(1)
            .mount(&server)
            .await;
        let dns = dns(server.uri());
        let record = dns.set_txt(NAME, VALUE).await.unwrap();
        assert_eq!(
            record,
            TxtRecord {
                name: NAME.into(),
                id: RECORD_ID.into()
            }
        );
        dns.remove_txt(&record).await.unwrap();
    }

    #[tokio::test]
    async fn finds_records_by_name_and_value() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/zones/{ZONE_ID}/dns_records").as_str()))
            .and(query_param("type", TXT))
            .and(query_param("name", NAME))
            .and(query_param("content", format!("\"{VALUE}\"").as_str()))
            .and(query_param("per_page", PER_PAGE))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "success": true, "errors": [], "result": [{ "id": RECORD_ID }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(
            dns(server.uri()).find_txt(NAME, VALUE).await.unwrap(),
            vec![TxtRecord {
                name: NAME.into(),
                id: RECORD_ID.into()
            }]
        );
    }

    #[tokio::test]
    async fn reports_api_errors() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "success": false, "errors": [{ "code": 81057, "message": REFUSAL }], "result": null
            })))
            .mount(&server)
            .await;
        match dns(server.uri()).set_txt(NAME, VALUE).await {
            Err(DnsError::Api(message)) => assert_eq!(message, REFUSAL),
            other => panic!("expected an API error, got {other:?}"),
        }
    }

    fn resolution(answers: &[String]) -> ResponseTemplate {
        let answers: Vec<_> = answers
            .iter()
            .map(|data| serde_json::json!({ "name": NAME, "data": data }))
            .collect();
        ResponseTemplate::new(200)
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
        let dns = CloudflareDns {
            propagation: Propagation {
                floor: Duration::ZERO,
                poll: Duration::ZERO,
                deadline: LONG_DEADLINE,
            },
            ..dns(server.uri())
        };
        dns.wait_visible(NAME, VALUE).await.unwrap();
    }

    #[tokio::test]
    async fn gives_up_at_the_deadline() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(resolution(&["\"another value\"".to_owned()]))
            .expect(1)
            .mount(&server)
            .await;
        match dns(server.uri()).wait_visible(NAME, VALUE).await {
            Err(DnsError::NotVisible(name)) => assert_eq!(name, NAME),
            other => panic!("expected the record to stay invisible, got {other:?}"),
        }
    }
}
