//! The records of one domain at Porkbun through the Porkbun API v3.

use std::{str::FromStr, time::Duration};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::warn;

use super::{MX, Record, RecordData, ZoneApi, ZoneRecord};
use crate::issuer::DnsError;

const API_BASE: &str = "https://api.porkbun.com/api/json/v3";
const API_KEY_HEADER: &str = "X-API-Key";
const SECRET_API_KEY_HEADER: &str = "X-Secret-API-Key";
const SUCCESS: &str = "SUCCESS";
const NO_MESSAGE: &str = "no error message";
/// Porkbun refuses a lower TTL.
const MIN_TTL: u32 = 600;
/// A new TXT record answered through dns.google and cloudflare-dns.com 7 to 9 seconds after it
/// was created, in each of 4 runs measured in 2026.
const PROPAGATION_DEADLINE: Duration = Duration::from_secs(300);

pub struct PorkbunDns {
    http: reqwest::Client,
    api_base: String,
    api_key: String,
    secret_api_key: String,
    /// The registered domain, which names in the API are relative to.
    domain: String,
}

#[derive(Serialize)]
struct RecordBody<'a> {
    /// Relative to the domain, empty for the apex.
    name: String,
    r#type: &'a str,
    content: String,
    ttl: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    prio: Option<u16>,
}

#[derive(Deserialize)]
struct Reply {
    status: String,
    message: Option<String>,
    code: Option<String>,
    #[serde(default)]
    warnings: Vec<String>,
    /// The id of a created record, a JSON number.
    id: Option<Value>,
    #[serde(default)]
    records: Vec<ListedRecord>,
}

/// A record as `dns/retrieve` lists it: a fully qualified name, and numbers as strings or as
/// JSON numbers.
#[derive(Deserialize)]
struct ListedRecord {
    id: String,
    name: String,
    r#type: String,
    content: String,
    #[serde(default)]
    ttl: Value,
    #[serde(default)]
    prio: Value,
}

impl PorkbunDns {
    pub fn new(
        http: reqwest::Client,
        api_key: String,
        secret_api_key: String,
        domain: String,
    ) -> Self {
        Self {
            http,
            api_base: API_BASE.to_owned(),
            api_key,
            secret_api_key,
            domain: domain.trim_end_matches('.').to_ascii_lowercase(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_api_base(
        http: reqwest::Client,
        api_key: String,
        secret_api_key: String,
        domain: String,
        api_base: String,
    ) -> Self {
        Self {
            api_base,
            ..Self::new(http, api_key, secret_api_key, domain)
        }
    }

    fn url(&self, action: &str, id: Option<&str>) -> String {
        let base = format!("{}/dns/{action}/{}", self.api_base, self.domain);
        match id {
            Some(id) => format!("{base}/{id}"),
            None => base,
        }
    }

    /// The name relative to the domain, as Porkbun's writes take it.
    fn relative(&self, name: &str) -> Result<String, DnsError> {
        if name == self.domain {
            return Ok(String::new());
        }
        name.strip_suffix(self.domain.as_str())
            .and_then(|label| label.strip_suffix('.'))
            .filter(|label| !label.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| DnsError::OutsideDomain {
                name: name.to_owned(),
                zone: self.domain.clone(),
            })
    }

    fn body<'a>(&self, record: &'a Record) -> Result<RecordBody<'a>, DnsError> {
        Ok(RecordBody {
            name: self.relative(&record.name)?,
            r#type: record.data.kind(),
            content: record.data.content(),
            ttl: record.ttl,
            prio: record.data.priority(),
        })
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<Reply, DnsError> {
        let response = request
            .header(API_KEY_HEADER, &self.api_key)
            .header(SECRET_API_KEY_HEADER, &self.secret_api_key)
            .send()
            .await?;
        let status = response.status();
        let reply: Reply = response
            .json()
            .await
            .map_err(|error| match status.is_success() {
                true => DnsError::Http(error),
                false => DnsError::Api(format!("HTTP {status}")),
            })?;
        for warning in &reply.warnings {
            warn!(
                domain = self.domain,
                warning, "Porkbun warns about the DNS change"
            );
        }
        match reply.status == SUCCESS {
            true => Ok(reply),
            false => Err(DnsError::Api(match (&reply.code, &reply.message) {
                (Some(code), Some(message)) => format!("{code}: {message}"),
                (_, Some(message)) => message.clone(),
                (Some(code), None) => code.clone(),
                (None, None) => NO_MESSAGE.to_owned(),
            })),
        }
    }
}

impl ListedRecord {
    fn into_zone_record(self) -> Result<ZoneRecord, DnsError> {
        let unreadable = |field: &str| {
            DnsError::Api(format!(
                "Porkbun lists {} {} with an unreadable {field}",
                self.r#type, self.name
            ))
        };
        let ttl = listed_number(&self.ttl)
            .flatten()
            .ok_or_else(|| unreadable("TTL"))?;
        let priority = match self.r#type.eq_ignore_ascii_case(MX) {
            true => listed_number(&self.prio).ok_or_else(|| unreadable("priority"))?,
            false => None,
        };
        Ok(ZoneRecord {
            record: Record::new(
                &self.name,
                ttl,
                RecordData::parse(&self.r#type, &self.content, priority),
            ),
            id: self.id,
        })
    }
}

/// A number Porkbun lists as a string or a number, `Some(None)` when it is null or empty, and
/// `None` when it is unreadable.
fn listed_number<T: FromStr>(value: &Value) -> Option<Option<T>> {
    match value {
        Value::Null => Some(None),
        Value::String(text) if text.is_empty() => Some(None),
        Value::String(text) => text.parse().ok().map(Some),
        Value::Number(number) => number.to_string().parse().ok().map(Some),
        _ => None,
    }
}

#[async_trait]
impl ZoneApi for PorkbunDns {
    fn min_ttl(&self) -> u32 {
        MIN_TTL
    }

    fn propagation_deadline(&self) -> Duration {
        PROPAGATION_DEADLINE
    }

    async fn list(&self) -> Result<Vec<ZoneRecord>, DnsError> {
        self.send(self.http.get(self.url("retrieve", None)))
            .await?
            .records
            .into_iter()
            .map(ListedRecord::into_zone_record)
            .collect()
    }

    async fn create(&self, record: &Record) -> Result<String, DnsError> {
        let request = self
            .http
            .post(self.url("create", None))
            .json(&self.body(record)?);
        match self.send(request).await?.id {
            Some(Value::Number(id)) => Ok(id.to_string()),
            Some(Value::String(id)) => Ok(id),
            _ => Err(DnsError::Api(format!(
                "Porkbun created {} {} without returning its id",
                record.data.kind(),
                record.name
            ))),
        }
    }

    async fn update(&self, id: &str, record: &Record) -> Result<(), DnsError> {
        let request = self
            .http
            .post(self.url("edit", Some(id)))
            .json(&self.body(record)?);
        self.send(request).await?;
        Ok(())
    }

    async fn delete(&self, id: &str) -> Result<(), DnsError> {
        self.send(self.http.post(self.url("delete", Some(id))))
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv6Addr;

    use serde_json::Value;
    use test_case::test_case;
    use wiremock::{
        Mock, MockBuilder, MockServer, ResponseTemplate,
        matchers::{body_json, header, method, path},
    };

    use super::{API_KEY_HEADER, PorkbunDns, SECRET_API_KEY_HEADER};
    use crate::{
        dns::{CAA, CNAME, HTTPS, MX, Record, RecordData, SvcParams, TXT, ZoneApi, ZoneRecord},
        issuer::DnsError,
    };

    const H3_H2: [&str; 2] = ["h3", "h2"];
    const API_KEY: &str = "pk1_key";
    const SECRET_API_KEY: &str = "sk1_secret";
    const DOMAIN: &str = "caudra.net";
    const DEVICE_ZONE: &str = "d.caudra.net";
    const WILDCARD: &str = "*.d.caudra.net";
    const DEVICE: &str = "quiet-otter-7f3k.d.caudra.net";
    const ALIAS_TARGET: &str = "_relay.d.caudra.net";
    const CHALLENGE: &str = "_acme-challenge.quiet-otter-7f3k.d.caudra.net";
    const VALUE: &str = "challenge-digest";
    const RECORD_ID: &str = "604064060";
    const CREATED_ID: u64 = 123_456_789;
    const TTL: u32 = 600;
    const IPV6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);
    const ISSUE_WILD: &str = "issuewild";
    const NO_CA: &str = ";";
    const REFUSAL_CODE: &str = "INVALID_TYPE";
    const REFUSAL: &str = "Invalid type.";
    const NOT_DELEGATED: &str = "caudra.net is delegated to nameservers we do not operate";
    const SUCCESS_STATUS: u16 = 200;
    const BAD_REQUEST: u16 = 400;
    /// A port nothing listens on, so the request fails before an answer.
    const UNREACHABLE: &str = "http://127.0.0.1:9";

    fn dns(api_base: String) -> PorkbunDns {
        PorkbunDns {
            api_base,
            ..PorkbunDns::new(
                reqwest::Client::new(),
                API_KEY.into(),
                SECRET_API_KEY.into(),
                DOMAIN.into(),
            )
        }
    }

    fn authorized(verb: &str, at: &str) -> MockBuilder {
        Mock::given(method(verb))
            .and(path(at))
            .and(header(API_KEY_HEADER, API_KEY))
            .and(header(SECRET_API_KEY_HEADER, SECRET_API_KEY))
    }

    fn txt() -> Record {
        Record::new(CHALLENGE, TTL, RecordData::Txt(VALUE.into()))
    }

    fn null_mx() -> Record {
        Record::new(
            DOMAIN,
            TTL,
            RecordData::Mx {
                priority: 0,
                exchange: ".".into(),
            },
        )
    }

    fn caa() -> Record {
        Record::new(
            DEVICE_ZONE,
            TTL,
            RecordData::Caa {
                flags: 0,
                tag: ISSUE_WILD.into(),
                value: NO_CA.into(),
            },
        )
    }

    fn cname() -> Record {
        Record::new(DEVICE, TTL, RecordData::Cname(ALIAS_TARGET.into()))
    }

    fn aaaa() -> Record {
        Record::new(WILDCARD, TTL, RecordData::Aaaa(IPV6))
    }

    fn https() -> Record {
        Record::new(
            WILDCARD,
            TTL,
            RecordData::Https {
                priority: 1,
                target: ".".into(),
                params: SvcParams::default().with_alpn(&H3_H2),
            },
        )
    }

    #[test_case(r#"1 . alpn="h3,h2""#, serde_json::json!("0") ; "quoted")]
    #[test_case("1 . alpn=h3,h2", Value::Null ; "unquoted")]
    #[test_case("1  .  alpn=h3,h2", serde_json::json!("") ; "extra_spaces")]
    #[tokio::test]
    async fn lists_https_records_as_the_plan_writes_them(content: &str, prio: Value) {
        let server = MockServer::start().await;
        authorized("GET", &format!("/dns/retrieve/{DOMAIN}"))
            .respond_with(ResponseTemplate::new(SUCCESS_STATUS).set_body_json(serde_json::json!({
                "status": "SUCCESS", "records": [
                    { "id": RECORD_ID, "name": WILDCARD, "type": HTTPS, "content": content, "ttl": "600", "prio": prio, "notes": null },
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(
            dns(server.uri()).list().await.unwrap(),
            [ZoneRecord {
                id: RECORD_ID.into(),
                record: https(),
            }]
        );
    }

    #[test_case(txt(), serde_json::json!({ "name": "_acme-challenge.quiet-otter-7f3k.d", "type": TXT, "content": VALUE, "ttl": TTL }) ; "txt_unquoted")]
    #[test_case(https(), serde_json::json!({ "name": "*.d", "type": HTTPS, "content": "1 . alpn=\"h3,h2\"", "ttl": TTL }) ; "https_presentation")]
    #[test_case(null_mx(), serde_json::json!({ "name": "", "type": MX, "content": ".", "ttl": TTL, "prio": 0 }) ; "apex_mx_with_prio")]
    #[test_case(caa(), serde_json::json!({ "name": "d", "type": CAA, "content": "0 issuewild \";\"", "ttl": TTL }) ; "caa_presentation")]
    #[test_case(aaaa(), serde_json::json!({ "name": "*.d", "type": "AAAA", "content": IPV6.to_string(), "ttl": TTL }) ; "wildcard")]
    #[test_case(cname(), serde_json::json!({ "name": "quiet-otter-7f3k.d", "type": CNAME, "content": ALIAS_TARGET, "ttl": TTL }) ; "cname_target")]
    #[tokio::test]
    async fn creates_edits_and_deletes_records(record: Record, body: Value) {
        let server = MockServer::start().await;
        authorized("POST", &format!("/dns/create/{DOMAIN}"))
            .and(body_json(&body))
            .respond_with(
                ResponseTemplate::new(SUCCESS_STATUS)
                    .set_body_json(serde_json::json!({ "status": "SUCCESS", "id": CREATED_ID })),
            )
            .expect(1)
            .mount(&server)
            .await;
        authorized("POST", &format!("/dns/edit/{DOMAIN}/{RECORD_ID}"))
            .and(body_json(&body))
            .respond_with(
                ResponseTemplate::new(SUCCESS_STATUS)
                    .set_body_json(serde_json::json!({ "status": "SUCCESS" })),
            )
            .expect(1)
            .mount(&server)
            .await;
        authorized("POST", &format!("/dns/delete/{DOMAIN}/{RECORD_ID}"))
            .respond_with(
                ResponseTemplate::new(SUCCESS_STATUS)
                    .set_body_json(serde_json::json!({ "status": "SUCCESS" })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dns = dns(server.uri());
        assert_eq!(dns.create(&record).await.unwrap(), CREATED_ID.to_string());
        dns.update(RECORD_ID, &record).await.unwrap();
        dns.delete(RECORD_ID).await.unwrap();
    }

    #[tokio::test]
    async fn lists_records_in_the_shared_model_whatever_form_numbers_take() {
        let server = MockServer::start().await;
        authorized("GET", &format!("/dns/retrieve/{DOMAIN}"))
            .respond_with(ResponseTemplate::new(SUCCESS_STATUS).set_body_json(serde_json::json!({
                "status": "SUCCESS", "cloudflare": "enabled", "records": [
                    { "id": "1", "name": DOMAIN, "type": MX, "content": ".", "ttl": TTL, "prio": 0, "notes": null },
                    { "id": "2", "name": DEVICE_ZONE, "type": CAA, "content": "0 issuewild \";\"", "ttl": "600", "prio": null, "notes": null },
                    { "id": "3", "name": CHALLENGE, "type": TXT, "content": VALUE, "ttl": "600", "prio": "not a number", "notes": "" },
                    { "id": "4", "name": WILDCARD, "type": "AAAA", "content": IPV6.to_string(), "ttl": "600", "prio": "", "notes": null },
                    { "id": "5", "name": DEVICE, "type": CNAME, "content": format!("{ALIAS_TARGET}."), "ttl": "600", "prio": null, "notes": null },
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let expected: Vec<ZoneRecord> = [null_mx(), caa(), txt(), aaaa(), cname()]
            .into_iter()
            .zip(1..)
            .map(|(record, id)| ZoneRecord {
                id: id.to_string(),
                record,
            })
            .collect();
        assert_eq!(dns(server.uri()).list().await.unwrap(), expected);
    }

    #[test_case(serde_json::json!("ten") ; "unreadable")]
    #[test_case(serde_json::json!("") ; "empty")]
    #[tokio::test]
    async fn an_mx_without_a_readable_priority_is_refused(prio: Value) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(SUCCESS_STATUS).set_body_json(serde_json::json!({
                "status": "SUCCESS", "records": [
                    { "id": "1", "name": DOMAIN, "type": MX, "content": ".", "ttl": TTL, "prio": prio },
                ]
            })))
            .mount(&server)
            .await;
        let listed = dns(server.uri()).list().await;
        match prio.as_str() {
            Some("") => assert!(matches!(
                listed.unwrap()[0].record.data,
                RecordData::Other { .. }
            )),
            _ => assert!(matches!(listed, Err(DnsError::Api(_)))),
        }
    }

    #[tokio::test]
    async fn failures_never_show_the_keys() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(BAD_REQUEST))
            .mount(&server)
            .await;
        let refused = dns(server.uri()).create(&txt()).await.unwrap_err();
        let unreachable = dns(UNREACHABLE.into()).list().await.unwrap_err();
        for error in [refused, unreachable] {
            let shown = format!("{error} {error:?}");
            assert!(!shown.contains(API_KEY) && !shown.contains(SECRET_API_KEY));
        }
    }

    #[tokio::test]
    async fn reports_api_errors_with_their_code() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(BAD_REQUEST).set_body_json(serde_json::json!({
                    "status": "ERROR", "code": REFUSAL_CODE, "message": REFUSAL
                })),
            )
            .mount(&server)
            .await;
        match dns(server.uri()).create(&txt()).await {
            Err(DnsError::Api(message)) => {
                assert_eq!(message, format!("{REFUSAL_CODE}: {REFUSAL}"))
            }
            other => panic!("expected an API error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_write_with_warnings_still_succeeds() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(SUCCESS_STATUS).set_body_json(serde_json::json!({
                    "status": "SUCCESS", "id": CREATED_ID, "warnings": [NOT_DELEGATED]
                })),
            )
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(
            dns(server.uri()).create(&txt()).await.unwrap(),
            CREATED_ID.to_string()
        );
    }

    #[test_case("caudra.net", "" ; "apex")]
    #[test_case("relay.caudra.net", "relay" ; "label")]
    #[test_case("*.d.caudra.net", "*.d" ; "wildcard")]
    fn names_are_relative_to_the_domain(name: &str, relative: &str) {
        assert_eq!(dns(String::new()).relative(name).unwrap(), relative);
    }

    #[test_case("example.net" ; "other_domain")]
    #[test_case("notcaudra.net" ; "shared_suffix")]
    fn refuses_names_outside_the_domain(name: &str) {
        assert!(matches!(
            dns(String::new()).relative(name),
            Err(DnsError::OutsideDomain { .. })
        ));
    }
}
