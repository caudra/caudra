//! DNS-01 answers through the Cloudflare API, limited to the relay's own challenge records.

use async_trait::async_trait;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::issuer::{DnsError, DnsProvider, TxtRecord};

const API_BASE: &str = "https://api.cloudflare.com/client/v4";
const CHALLENGE_PREFIX: &str = "_acme-challenge.";
const TXT: &str = "TXT";
const TXT_TTL: u32 = 60;
const NO_MESSAGE: &str = "no error message";

/// Changes TXT records in one Cloudflare zone, and only `_acme-challenge.<relay host>` or
/// `_acme-challenge.<name>.<device zone>`.
pub struct CloudflareDns {
    http: reqwest::Client,
    api_base: String,
    token: String,
    zone_id: String,
    relay_host: String,
    device_zone: String,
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
struct CreatedRecord {
    id: String,
}

#[derive(Deserialize)]
struct DeletedRecord {}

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

#[async_trait]
impl DnsProvider for CloudflareDns {
    async fn set_txt(&self, name: &str, value: &str) -> Result<TxtRecord, DnsError> {
        self.check_name(name)?;
        let record = NewRecord {
            r#type: TXT,
            name,
            content: format!("\"{value}\""),
            ttl: TXT_TTL,
        };
        let created: CreatedRecord = self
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
}

#[cfg(test)]
mod tests {
    use test_case::test_case;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, header, method, path},
    };

    use super::*;

    const TOKEN: &str = "zone-token";
    const ZONE_ID: &str = "zone-id";
    const RECORD_ID: &str = "record-id";
    const NAME: &str = "_acme-challenge.quiet-otter-7f3k.d.caudra.net";
    const VALUE: &str = "challenge-digest";
    const REFUSAL: &str = "record already exists";

    fn dns(api_base: String) -> CloudflareDns {
        CloudflareDns {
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
}
