//! The records of one Cloudflare zone through the Cloudflare API v4.

use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use url::Url;

use super::{
    A, AAAA, CAA, CNAME, HTTPS, QUOTE, Record, RecordData, TXT, ZoneApi, ZoneRecord, quoted,
};
use crate::issuer::DnsError;

const API_BASE: &str = "https://api.cloudflare.com/client/v4";
/// Cloudflare serves a new record within seconds.
const PROPAGATION_DEADLINE: Duration = Duration::from_secs(120);
/// The lowest TTL Cloudflare takes besides 1, which means automatic.
const MIN_TTL: u32 = 60;
const NO_MESSAGE: &str = "no error message";
/// One page of DNS records.
const PER_PAGE: &str = "100";
const FIRST_PAGE: u32 = 1;
/// Marks a proxied record, so it differs from the DNS-only record a plan wants.
const PROXIED: &str = "proxied";
const CAA_FLAGS: &str = "flags";
const CAA_TAG: &str = "tag";
const DATA_VALUE: &str = "value";
const HTTPS_PRIORITY: &str = "priority";
const HTTPS_TARGET: &str = "target";
const UNIVERSAL_SSL_ON: &str = "Cloudflare Universal SSL is on for this zone, so Cloudflare serves CAA records for its own certificate authorities beside the listed ones, and those let more CAs issue for the device zone. Turn Universal SSL off, since no name in the zone uses the Cloudflare proxy";

pub struct CloudflareDns {
    http: reqwest::Client,
    api_base: String,
    token: String,
    zone_id: String,
}

#[derive(Serialize)]
struct RecordBody<'a> {
    r#type: &'a str,
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<StructuredData<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    priority: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    proxied: Option<bool>,
    ttl: u32,
}

/// The types Cloudflare takes as fields in `data` rather than as `content`.
#[derive(Serialize)]
#[serde(untagged)]
enum StructuredData<'a> {
    Caa {
        flags: u8,
        tag: &'a str,
        value: &'a str,
    },
    /// `value` holds the SvcParams in presentation format.
    Https {
        priority: u16,
        target: &'a str,
        value: String,
    },
}

#[derive(Deserialize)]
struct Envelope<T> {
    success: bool,
    #[serde(default)]
    errors: Vec<ApiMessage>,
    result: Option<T>,
    result_info: Option<ResultInfo>,
}

#[derive(Deserialize)]
struct ApiMessage {
    message: String,
}

#[derive(Deserialize)]
struct ResultInfo {
    total_pages: u32,
}

#[derive(Deserialize)]
struct RecordId {
    id: String,
}

#[derive(Deserialize)]
struct ListedRecord {
    id: String,
    name: String,
    r#type: String,
    #[serde(default)]
    content: String,
    ttl: u32,
    priority: Option<u16>,
    #[serde(default)]
    proxied: bool,
    data: Option<Value>,
}

#[derive(Deserialize)]
struct UniversalSsl {
    enabled: bool,
}

impl CloudflareDns {
    pub fn new(http: reqwest::Client, token: String, zone_id: String) -> Self {
        Self {
            http,
            api_base: API_BASE.to_owned(),
            token,
            zone_id,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_api_base(
        http: reqwest::Client,
        token: String,
        zone_id: String,
        api_base: String,
    ) -> Self {
        Self {
            api_base,
            ..Self::new(http, token, zone_id)
        }
    }

    fn records_url(&self) -> String {
        format!("{}/zones/{}/dns_records", self.api_base, self.zone_id)
    }

    async fn envelope<T: DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<(T, Option<ResultInfo>), DnsError> {
        let envelope: Envelope<T> = request
            .bearer_auth(&self.token)
            .send()
            .await?
            .json()
            .await?;
        match envelope.result {
            Some(result) if envelope.success => Ok((result, envelope.result_info)),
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

    async fn send<T: DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, DnsError> {
        Ok(self.envelope(request).await?.0)
    }

    async fn universal_ssl(&self) -> Result<bool, DnsError> {
        let url = format!(
            "{}/zones/{}/ssl/universal/settings",
            self.api_base, self.zone_id
        );
        let settings: UniversalSsl = self.send(self.http.get(url)).await?;
        Ok(settings.enabled)
    }
}

impl<'a> RecordBody<'a> {
    fn new(record: &'a Record) -> Self {
        let (content, data) = match &record.data {
            RecordData::Caa { flags, tag, value } => (
                None,
                Some(StructuredData::Caa {
                    flags: *flags,
                    tag,
                    value,
                }),
            ),
            RecordData::Https {
                priority,
                target,
                params,
            } => (
                None,
                Some(StructuredData::Https {
                    priority: *priority,
                    target,
                    value: params.to_string(),
                }),
            ),
            RecordData::Txt(text) => (Some(quoted(text)), None),
            data => (Some(data.content()), None),
        };
        let kind = record.data.kind();
        Self {
            r#type: kind,
            name: &record.name,
            content,
            data,
            priority: record.data.priority(),
            proxied: [A, AAAA, CNAME].contains(&kind).then_some(false),
            ttl: record.ttl,
        }
    }
}

impl ListedRecord {
    fn into_zone_record(self) -> ZoneRecord {
        let content = match self.r#type.as_str() {
            TXT => unquoted(&self.content),
            CAA => self
                .data
                .as_ref()
                .and_then(caa_content)
                .unwrap_or(self.content),
            HTTPS => self
                .data
                .as_ref()
                .and_then(https_content)
                .unwrap_or(self.content),
            _ => self.content,
        };
        let data = match self.proxied {
            true => RecordData::Other {
                kind: self.r#type,
                content: format!("{content} {PROXIED}"),
            },
            false => RecordData::parse(&self.r#type, &content, self.priority),
        };
        ZoneRecord {
            id: self.id,
            record: Record::new(&self.name, self.ttl, data),
        }
    }
}

/// CAA presentation format from Cloudflare's structured `data`.
fn caa_content(data: &Value) -> Option<String> {
    let flags = data.get(CAA_FLAGS)?.as_u64()?;
    let tag = data.get(CAA_TAG)?.as_str()?;
    let value = data.get(DATA_VALUE)?.as_str()?;
    Some(format!("{flags} {tag} {}", quoted(value)))
}

/// HTTPS presentation format from Cloudflare's structured `data`, whose `value` holds the
/// SvcParams. A target that is not one field is quoted, so it reads as unknown rather than
/// lending its words to the params.
fn https_content(data: &Value) -> Option<String> {
    let priority = data.get(HTTPS_PRIORITY)?.as_u64()?;
    let target = data.get(HTTPS_TARGET)?.as_str()?;
    let params = data.get(DATA_VALUE)?.as_str()?;
    if target.is_empty() || target.contains(char::is_whitespace) {
        return Some(format!("{priority} {} {params}", quoted(target)));
    }
    Some(format!("{priority} {target} {params}"))
}

/// TXT content as one string, from Cloudflare's quoted character strings.
fn unquoted(content: &str) -> String {
    match content
        .strip_prefix(QUOTE)
        .and_then(|inner| inner.strip_suffix(QUOTE))
    {
        Some(inner) => inner.replace("\" \"", ""),
        None => content.to_owned(),
    }
}

#[async_trait]
impl ZoneApi for CloudflareDns {
    fn min_ttl(&self) -> u32 {
        MIN_TTL
    }

    fn propagation_deadline(&self) -> Duration {
        PROPAGATION_DEADLINE
    }

    async fn list(&self) -> Result<Vec<ZoneRecord>, DnsError> {
        let mut records = Vec::new();
        let mut page = FIRST_PAGE;
        loop {
            let page_text = page.to_string();
            let url = Url::parse_with_params(
                &self.records_url(),
                [("per_page", PER_PAGE), ("page", page_text.as_str())],
            )
            .map_err(|error| DnsError::Api(error.to_string()))?;
            let (listed, info): (Vec<ListedRecord>, _) = self.envelope(self.http.get(url)).await?;
            records.extend(listed.into_iter().map(ListedRecord::into_zone_record));
            if info.is_none_or(|info| page >= info.total_pages) {
                return Ok(records);
            }
            page += 1;
        }
    }

    async fn create(&self, record: &Record) -> Result<String, DnsError> {
        let request = self
            .http
            .post(self.records_url())
            .json(&RecordBody::new(record));
        let created: RecordId = self.send(request).await?;
        Ok(created.id)
    }

    async fn update(&self, id: &str, record: &Record) -> Result<(), DnsError> {
        let url = format!("{}/{id}", self.records_url());
        let _: RecordId = self
            .send(self.http.put(url).json(&RecordBody::new(record)))
            .await?;
        Ok(())
    }

    async fn delete(&self, id: &str) -> Result<(), DnsError> {
        let url = format!("{}/{id}", self.records_url());
        let _: RecordId = self.send(self.http.delete(url)).await?;
        Ok(())
    }

    async fn notices(&self) -> Vec<String> {
        match self.universal_ssl().await {
            Ok(true) => vec![UNIVERSAL_SSL_ON.to_owned()],
            Ok(false) => Vec::new(),
            Err(error) => vec![format!(
                "could not read the zone's Universal SSL setting ({error}), so Cloudflare may serve CAA records for its own certificate authorities that this plan does not show. Give the token SSL and Certificates Read to check"
            )],
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use serde_json::Value;
    use test_case::test_case;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, header, method, path, query_param},
    };

    use super::{CloudflareDns, PER_PAGE, PROXIED, UNIVERSAL_SSL_ON};
    use crate::{
        dns::{
            AAAA, CAA, CNAME, HTTPS, MX, Record, RecordData, SvcParams, TXT, ZoneApi, ZoneRecord,
        },
        issuer::DnsError,
    };

    const DEVICES: &str = "*.eu.d.caudra.net";
    const H3_H2: [&str; 2] = ["h3", "h2"];
    const TOKEN: &str = "zone-token";
    const ZONE_ID: &str = "zone-id";
    const RECORD_ID: &str = "record-id";
    const NAME: &str = "_acme-challenge.quiet-otter-7f3k.d.caudra.net";
    const RELAY_HOST: &str = "relay.caudra.net";
    const DEVICE_ZONE: &str = "d.caudra.net";
    const DEVICE: &str = "quiet-otter-7f3k.d.caudra.net";
    const ALIAS_TARGET: &str = "_relay.d.caudra.net";
    const VALUE: &str = "challenge-digest";
    const REFUSAL: &str = "record already exists";
    const TTL: u32 = 300;
    const IPV4: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
    const IPV6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);
    const ISSUE: &str = "issue";
    const LETS_ENCRYPT: &str = "letsencrypt.org";
    const SUCCESS: u16 = 200;
    const BAD_REQUEST: u16 = 400;

    fn records_path() -> String {
        format!("/zones/{ZONE_ID}/dns_records")
    }

    fn dns(api_base: String) -> CloudflareDns {
        CloudflareDns {
            api_base,
            ..CloudflareDns::new(reqwest::Client::new(), TOKEN.into(), ZONE_ID.into())
        }
    }

    fn ok(result: Value) -> ResponseTemplate {
        ResponseTemplate::new(SUCCESS).set_body_json(serde_json::json!({
            "success": true, "errors": [], "result": result
        }))
    }

    fn txt() -> Record {
        Record::new(NAME, TTL, RecordData::Txt(VALUE.into()))
    }

    fn caa() -> Record {
        Record::new(
            DEVICE_ZONE,
            TTL,
            RecordData::Caa {
                flags: 0,
                tag: ISSUE.into(),
                value: LETS_ENCRYPT.into(),
            },
        )
    }

    fn a() -> Record {
        Record::new(RELAY_HOST, TTL, RecordData::A(IPV4))
    }

    fn cname() -> Record {
        Record::new(DEVICE, TTL, RecordData::Cname(ALIAS_TARGET.into()))
    }

    fn null_mx() -> Record {
        Record::new(
            DEVICE_ZONE,
            TTL,
            RecordData::Mx {
                priority: 0,
                exchange: ".".into(),
            },
        )
    }

    fn https() -> Record {
        Record::new(
            DEVICES,
            TTL,
            RecordData::Https {
                priority: 1,
                target: ".".into(),
                params: SvcParams::default().with_alpn(&H3_H2),
            },
        )
    }

    #[test_case(serde_json::json!({ "priority": 1, "target": ".", "value": "alpn=\"h3,h2\"" }), "" ; "data")]
    #[test_case(serde_json::json!({ "priority": 1, "target": ".", "value": "alpn=h3,h2" }), "" ; "data_unquoted")]
    #[test_case(Value::Null, "1 . alpn=\"h3,h2\"" ; "content_only")]
    #[tokio::test]
    async fn lists_https_records_as_the_plan_writes_them(data: Value, content: &str) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(records_path().as_str()))
            .respond_with(ok(serde_json::json!([
                { "id": RECORD_ID, "name": DEVICES, "type": HTTPS, "content": content, "ttl": TTL, "data": data },
            ])))
            .expect(1)
            .mount(&server)
            .await;
        let listed = dns(server.uri()).list().await.unwrap();
        assert_eq!(
            listed,
            [ZoneRecord {
                id: RECORD_ID.into(),
                record: https(),
            }]
        );
    }

    #[test_case(serde_json::json!({ "priority": 1, "target": ". alpn=h3,h2", "value": "" }) ; "params_in_the_target")]
    #[test_case(serde_json::json!({ "priority": 1, "target": "", "value": "alpn=h3,h2" }) ; "empty_target")]
    #[tokio::test]
    async fn https_data_with_a_target_of_many_fields_reads_as_unknown(data: Value) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(records_path().as_str()))
            .respond_with(ok(serde_json::json!([
                { "id": RECORD_ID, "name": DEVICES, "type": HTTPS, "content": "", "ttl": TTL, "data": data },
            ])))
            .expect(1)
            .mount(&server)
            .await;
        let listed = dns(server.uri()).list().await.unwrap();
        assert!(matches!(
            &listed[..],
            [ZoneRecord { record, .. }] if matches!(record.data, RecordData::Other { .. })
        ));
    }

    #[test_case(txt(), serde_json::json!({ "type": TXT, "name": NAME, "content": format!("\"{VALUE}\""), "ttl": TTL }) ; "txt_quoted")]
    #[test_case(https(), serde_json::json!({ "type": HTTPS, "name": DEVICES, "data": { "priority": 1, "target": ".", "value": "alpn=\"h3,h2\"" }, "ttl": TTL }) ; "https_as_data")]
    #[test_case(caa(), serde_json::json!({ "type": CAA, "name": DEVICE_ZONE, "data": { "flags": 0, "tag": ISSUE, "value": LETS_ENCRYPT }, "ttl": TTL }) ; "caa_as_data")]
    #[test_case(a(), serde_json::json!({ "type": "A", "name": RELAY_HOST, "content": IPV4.to_string(), "proxied": false, "ttl": TTL }) ; "a_dns_only")]
    #[test_case(null_mx(), serde_json::json!({ "type": MX, "name": DEVICE_ZONE, "content": ".", "priority": 0, "ttl": TTL }) ; "mx_with_priority")]
    #[test_case(cname(), serde_json::json!({ "type": CNAME, "name": DEVICE, "content": ALIAS_TARGET, "proxied": false, "ttl": TTL }) ; "cname_dns_only")]
    #[tokio::test]
    async fn creates_updates_and_deletes_records(record: Record, body: Value) {
        let server = MockServer::start().await;
        let records = records_path();
        let one = format!("{records}/{RECORD_ID}");
        Mock::given(method("POST"))
            .and(path(records.as_str()))
            .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
            .and(body_json(&body))
            .respond_with(ok(serde_json::json!({ "id": RECORD_ID })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path(one.as_str()))
            .and(body_json(&body))
            .respond_with(ok(serde_json::json!({ "id": RECORD_ID })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path(one.as_str()))
            .respond_with(ok(serde_json::json!({ "id": RECORD_ID })))
            .expect(1)
            .mount(&server)
            .await;
        let dns = dns(server.uri());
        assert_eq!(dns.create(&record).await.unwrap(), RECORD_ID);
        dns.update(RECORD_ID, &record).await.unwrap();
        dns.delete(RECORD_ID).await.unwrap();
    }

    #[tokio::test]
    async fn lists_every_page_in_the_shared_model() {
        let server = MockServer::start().await;
        let page = |number: &str| {
            Mock::given(method("GET"))
                .and(path(records_path().as_str()))
                .and(query_param("per_page", PER_PAGE))
                .and(query_param("page", number))
        };
        let info = serde_json::json!({ "page": 1, "total_pages": 2 });
        page("1")
            .respond_with(ResponseTemplate::new(SUCCESS).set_body_json(serde_json::json!({
                "success": true, "errors": [], "result_info": info, "result": [
                    { "id": "1", "name": NAME, "type": TXT, "content": format!("\"{VALUE}\""), "ttl": TTL },
                    { "id": "2", "name": DEVICE_ZONE, "type": CAA, "content": "0 issue letsencrypt.org", "ttl": TTL,
                      "data": { "flags": 0, "tag": ISSUE, "value": LETS_ENCRYPT } },
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;
        page("2")
            .respond_with(ResponseTemplate::new(SUCCESS).set_body_json(serde_json::json!({
                "success": true, "errors": [], "result_info": { "page": 2, "total_pages": 2 }, "result": [
                    { "id": "3", "name": DEVICE_ZONE, "type": MX, "content": ".", "priority": 0, "ttl": TTL },
                    { "id": "4", "name": RELAY_HOST, "type": AAAA, "content": IPV6.to_string(), "ttl": TTL, "proxied": true },
                    { "id": "5", "name": DEVICE, "type": CNAME, "content": format!("{ALIAS_TARGET}."), "ttl": TTL, "proxied": false },
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let listed = dns(server.uri()).list().await.unwrap();
        let proxied = Record::new(
            RELAY_HOST,
            TTL,
            RecordData::Other {
                kind: AAAA.into(),
                content: format!("{IPV6} {PROXIED}"),
            },
        );
        let expected: Vec<ZoneRecord> = [txt(), caa(), null_mx(), proxied, cname()]
            .into_iter()
            .zip(1..)
            .map(|(record, id)| ZoneRecord {
                id: id.to_string(),
                record,
            })
            .collect();
        assert_eq!(listed, expected);
    }

    #[tokio::test]
    async fn reports_api_errors() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(BAD_REQUEST).set_body_json(serde_json::json!({
                "success": false, "errors": [{ "code": 81057, "message": REFUSAL }], "result": null
            })))
            .mount(&server)
            .await;
        match dns(server.uri()).create(&txt()).await {
            Err(DnsError::Api(message)) => assert_eq!(message, REFUSAL),
            other => panic!("expected an API error, got {other:?}"),
        }
    }

    #[test_case(true, &[UNIVERSAL_SSL_ON] ; "enabled")]
    #[test_case(false, &[] ; "disabled")]
    #[tokio::test]
    async fn warns_while_universal_ssl_is_on(enabled: bool, notices: &[&str]) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(
                format!("/zones/{ZONE_ID}/ssl/universal/settings").as_str(),
            ))
            .respond_with(ok(serde_json::json!({ "enabled": enabled })))
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(dns(server.uri()).notices().await, notices);
    }

    #[tokio::test]
    async fn says_so_when_the_token_cannot_read_universal_ssl() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(BAD_REQUEST).set_body_json(serde_json::json!({
                "success": false, "errors": [{ "code": 10000, "message": REFUSAL }], "result": null
            })))
            .mount(&server)
            .await;
        let notices = dns(server.uri()).notices().await;
        assert!(matches!(notices.as_slice(), [notice] if notice.contains(REFUSAL)));
    }
}
