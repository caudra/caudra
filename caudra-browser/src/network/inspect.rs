//! A hop as the agent reads it: a compact row of `network`, or everything `request` knows of
//! it, with its secrets masked unless the user approved showing them.

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::har::{header, iso};
use super::record::{Headers, NetworkRecord};
use super::redact;
use crate::child::ChildKind;
use crate::perform::is_false;

const CONTENT_TYPE: &str = "content-type";

/// `url` as the agent sees it, its secrets masked.
pub(crate) fn shown_url(url: &str) -> String {
    redact::url(url).0
}

/// Whether an answer masks a hop's secrets or shows them as they went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Secrets {
    Masked,
    Revealed,
}

impl Secrets {
    fn url(self, url: &str) -> (String, bool) {
        match self {
            Self::Masked => redact::url(url),
            Self::Revealed => (url.to_owned(), false),
        }
    }

    fn headers(self, headers: &Headers) -> (Map<String, Value>, bool) {
        let mut redacted = false;
        let shown = headers
            .iter()
            .map(|(name, value)| {
                let value = match self {
                    Self::Masked => {
                        let (shown, masked) = redact::header(name, value);
                        redacted |= masked;
                        shown
                    }
                    Self::Revealed => value.clone(),
                };
                (name.clone(), Value::String(value))
            })
            .collect();
        (shown, redacted)
    }

    /// A response body of type `mime`, its secret fields masked.
    pub(crate) fn response_body(self, mime: Option<&str>, text: String) -> (String, bool) {
        match self {
            Self::Masked => redact::fields(mime, &text),
            Self::Revealed => (text, false),
        }
    }
}

/// A hop as a row of `network`: only what it has.
#[derive(Debug, Serialize)]
pub(crate) struct Row<'a> {
    id: u64,
    method: &'a str,
    url: String,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    resource: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mime: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ms: Option<f64>,
    /// Bytes received over the network.
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    protocol: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cached: Option<&'static str>,
    /// Whether a service worker answered it.
    #[serde(skip_serializing_if = "is_false")]
    sw: bool,
    #[serde(skip_serializing_if = "is_false")]
    intercepted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    blocked: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    routed: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failed: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    redirect_of: Option<u64>,
    /// The worker or frame of another site that made it.
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<ChildKind>,
    page: u64,
}

impl<'a> Row<'a> {
    pub(crate) fn of(record: &'a NetworkRecord) -> Self {
        let response = record.response.as_ref();
        Self {
            id: record.seq,
            method: &record.method,
            url: shown_url(&record.url),
            resource: record.resource.as_deref(),
            status: record.status(),
            mime: record.mime(),
            ms: record.duration(),
            bytes: record.transfer,
            protocol: response.and_then(|response| response.protocol.as_deref()),
            cached: record.cached(),
            sw: record.served_by_worker(),
            intercepted: record.stamp.intercepted,
            blocked: record.blocked.as_deref(),
            routed: record.routed.as_deref(),
            failed: record.failed.as_deref(),
            redirect_of: record.redirect_of,
            target: record.target,
            page: record.stamp.page,
        }
    }
}

/// Everything `request` tells of `record` before its body, and whether anything was masked. Its
/// initiator's frames count lines and columns from 1.
pub(crate) fn detail(record: &NetworkRecord, secrets: Secrets) -> (Value, bool) {
    let (url, mut redacted) = secrets.url(&record.url);
    let (request_headers, masked) = secrets.headers(record.request_headers());
    redacted |= masked;
    let (response_headers, masked) = record
        .response_headers()
        .map(|headers| secrets.headers(headers))
        .unwrap_or_default();
    redacted |= masked;
    let mut shown = Map::new();
    let mut put = |name: &str, value: Value| {
        if !value.is_null() {
            shown.insert(name.to_owned(), value);
        }
    };
    put("id", json!(record.seq));
    put("method", json!(record.method));
    put("url", json!(url));
    put("type", json!(record.resource));
    put("page", json!(record.stamp.page));
    put("target", json!(record.target));
    put("redirect_of", json!(record.redirect_of));
    put("redirected_to", json!(record.redirected_to));
    put("started", json!(iso(record.wall_time)));
    put("ms", json!(record.duration()));
    if let Some(response) = &record.response {
        put("status", json!(response.status));
        put("status_text", json!(response.status_text));
        put("mime", json!(record.mime()));
        put("protocol", json!(response.protocol));
        let remote = response
            .remote_ip
            .as_ref()
            .map(|ip| match response.remote_port {
                Some(port) => format!("{ip}:{port}"),
                None => ip.clone(),
            });
        put("remote", json!(remote));
    }
    if let Some(phases) = record.phases() {
        let timing: Map<String, Value> = [
            ("blocked", phases.blocked),
            ("dns", phases.dns),
            ("connect", phases.connect),
            ("ssl", phases.ssl),
            ("send", phases.send),
            ("wait", phases.wait),
            ("receive", phases.receive),
        ]
        .into_iter()
        .filter_map(|(name, millis)| Some((name.to_owned(), json!(millis?))))
        .collect();
        put("timing", Value::Object(timing));
    }
    put("bytes", json!(record.transfer));
    put("decoded", json!(record.decoded));
    put("cached", json!(record.cached()));
    if record.served_by_worker() {
        put("sw", json!(true));
    }
    if record.stamp.intercepted {
        put("intercepted", json!(true));
    }
    put("blocked", json!(record.blocked));
    put("routed", json!(record.routed));
    put("failed", json!(record.failed));
    put("render_blocking", json!(record.render_blocking));
    put("initiator", initiator(record, secrets));
    put("request_headers", Value::Object(request_headers));
    if record.response.is_some() {
        put("response_headers", Value::Object(response_headers));
    }
    match &record.post_data {
        Some(text) => {
            let mime = header(record.request_headers(), CONTENT_TYPE);
            let (text, masked) = match secrets {
                Secrets::Masked => redact::body(&record.url, mime, text),
                Secrets::Revealed => (text.clone(), false),
            };
            redacted |= masked;
            put("post_data", json!(text));
        }
        None if record.has_post_data => put("post_data_omitted", json!(true)),
        None => {}
    }
    (Value::Object(shown), redacted)
}

fn initiator(record: &NetworkRecord, secrets: Secrets) -> Value {
    let initiator = &record.initiator;
    let frames: Vec<Value> = initiator
        .frames
        .iter()
        .map(|frame| {
            json!({
                "function": frame.function,
                "url": secrets.url(&frame.url).0,
                "line": frame.line + 1,
                "column": frame.column + 1,
            })
        })
        .collect();
    let mut shown = json!({ "type": initiator.kind });
    if let Some(url) = &initiator.url {
        shown["url"] = json!(secrets.url(url).0);
    }
    if let Some(line) = initiator.line {
        shown["line"] = json!(line + 1);
    }
    if !frames.is_empty() {
        shown["frames"] = json!(frames);
    }
    shown
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::super::record::{Response, Stamp};
    use super::*;

    const CANARY: &str = "c4n4ry";

    fn record() -> NetworkRecord {
        let mut record = NetworkRecord::sent(
            3,
            &json!({
                "requestId": "r3", "type": "Fetch", "timestamp": 1.0, "wallTime": 1_700_000_000.0,
                "request": {
                    "method": "POST", "url": format!("https://h/api/save?token={CANARY}"),
                    "headers": { "Content-Type": "application/json", "Authorization": format!("Bearer {CANARY}") },
                    "postData": format!(r#"{{"name":"ada","password":"{CANARY}"}}"#),
                },
                "initiator": { "type": "script", "stack": { "callFrames": [
                    { "functionName": "save", "url": "https://h/app.js", "scriptId": "9", "lineNumber": 0, "columnNumber": 4 },
                ] } },
            }),
            Stamp::default(),
            None,
        );
        record.response = Some(Response {
            status: 201,
            mime: "application/json".to_owned(),
            headers: vec![("Set-Cookie".to_owned(), format!("sid={CANARY}"))],
            ..Response::default()
        });
        record.ended = Some(1.02);
        record
    }

    #[test]
    fn a_row_holds_only_what_the_hop_has() {
        let record = record();

        let row = serde_json::to_value(Row::of(&record)).unwrap();

        assert_eq!(
            row,
            json!({
                "id": 3, "method": "POST", "url": "https://h/api/save?token=<redacted, 6 chars>",
                "type": "Fetch", "status": 201, "mime": "application/json", "ms": 20.0, "page": 0,
            })
        );
    }

    #[test_case(Secrets::Masked, false, true ; "masked")]
    #[test_case(Secrets::Revealed, true, false ; "revealed")]
    fn a_detail_masks_every_secret_unless_revealed(
        secrets: Secrets,
        shows_canary: bool,
        redacted: bool,
    ) {
        let (detail, masked) = detail(&record(), secrets);

        assert_eq!(
            detail.to_string().contains(CANARY),
            shows_canary,
            "{detail}"
        );
        assert_eq!(masked, redacted);
        assert_eq!(detail["initiator"]["frames"][0]["line"], 1);
        assert_eq!(detail["status"], 201);
    }

    #[test]
    fn a_response_body_masks_its_secret_fields() {
        let (body, masked) = Secrets::Masked.response_body(
            Some("application/json"),
            format!(r#"{{"access_token":"{CANARY}","user":"ada"}}"#),
        );

        assert!(masked);
        assert!(!body.contains(CANARY), "{body}");
        assert!(body.contains("ada"), "{body}");
    }
}
