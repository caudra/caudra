//! HAR 1.2 entries of a tab's hops, as DevTools and other tools import them, with every secret
//! masked as the agent sees it.

use jiff::Timestamp;
use serde_json::{Value, json};
use url::form_urlencoded;

use super::record::{Headers, NetworkRecord, rounded};
use super::redact;

pub(crate) const HAR_VERSION: &str = "1.2";
const CREATOR: &str = "Caudra";
const MILLIS_PER_SECOND: f64 = 1000.0;
/// What HAR writes for a size or phase nobody knows.
const UNKNOWN: i64 = -1;
const LOCATION: &str = "location";
const BASE64: &str = "base64";
const HTTP_1_1: &str = "HTTP/1.1";
/// Chromium's protocol names and what HAR calls them.
const PROTOCOLS: &[(&str, &str)] = &[
    ("http/1.0", "HTTP/1.0"),
    ("http/1.1", HTTP_1_1),
    ("h2", "HTTP/2"),
    ("h3", "HTTP/3"),
];

/// A response body a HAR entry carries.
pub(crate) enum Content {
    Text(String),
    Base64(String),
}

/// What a HAR file starts with, up to its first entry.
pub(crate) fn opening() -> String {
    let creator = json!({ "name": CREATOR, "version": env!("CARGO_PKG_VERSION") });
    format!(r#"{{"log":{{"version":"{HAR_VERSION}","creator":{creator},"entries":["#)
}

/// What a HAR file ends with, after its last entry.
pub(crate) const CLOSING: &str = "]}}";

/// `when`, in seconds since the Unix epoch, as HAR writes a time.
pub(super) fn iso(when: f64) -> String {
    Timestamp::from_millisecond((when * MILLIS_PER_SECOND) as i64)
        .unwrap_or_default()
        .to_string()
}

fn http_version(protocol: Option<&str>) -> &str {
    let protocol = protocol.unwrap_or_default();
    PROTOCOLS
        .iter()
        .find(|(chromium, _)| chromium.eq_ignore_ascii_case(protocol))
        .map_or(protocol, |(_, har)| har)
}

fn har_headers(headers: &Headers) -> Vec<Value> {
    headers
        .iter()
        .flat_map(|(name, values)| {
            values.split('\n').map(move |value| {
                let value = match redact::secret_header(name) {
                    true => redact::mask(value),
                    false => value.to_owned(),
                };
                json!({ "name": name, "value": value })
            })
        })
        .collect()
}

fn query(url: &str) -> Vec<Value> {
    let query = url
        .split_once('?')
        .map(|(_, query)| query.split_once('#').map_or(query, |(query, _)| query))
        .unwrap_or_default();
    form_urlencoded::parse(query.as_bytes())
        .map(|(name, value)| json!({ "name": name, "value": value }))
        .collect()
}

fn phase(millis: Option<f64>) -> Value {
    millis.map_or(json!(UNKNOWN), |millis| json!(millis))
}

/// The HAR entry of `record`, with `content` as its response body.
pub(crate) fn entry(record: &NetworkRecord, content: Option<Content>) -> Value {
    let (url, _) = redact::url(&record.url);
    let response = record.response.as_ref();
    let version = http_version(response.and_then(|response| response.protocol.as_deref()));
    let mut request = json!({
        "method": record.method,
        "url": url,
        "httpVersion": version,
        "cookies": [],
        "headers": har_headers(record.request_headers()),
        "queryString": query(&url),
        "headersSize": UNKNOWN,
        "bodySize": record.post_data.as_ref().map_or(0, String::len),
    });
    if let Some(text) = &record.post_data {
        let mime = header(record.request_headers(), "content-type");
        let (text, _) = redact::body(&record.url, mime, text);
        request["postData"] = json!({ "mimeType": mime.unwrap_or_default(), "text": text });
    }
    let mut body = json!({ "size": record.decoded, "mimeType": record.mime().unwrap_or_default() });
    match content {
        Some(Content::Text(text)) => body["text"] = json!(text),
        Some(Content::Base64(text)) => {
            body["text"] = json!(text);
            body["encoding"] = json!(BASE64);
        }
        None => {}
    }
    let location = record
        .response_headers()
        .and_then(|headers| header(headers, LOCATION))
        .map(|location| redact::url(location).0)
        .unwrap_or_default();
    let phases = record.phases().unwrap_or_default();
    let mut entry = json!({
        "startedDateTime": iso(record.wall_time),
        "time": record.duration().unwrap_or_default(),
        "request": request,
        "response": {
            "status": record.status().unwrap_or_default(),
            "statusText": response.map(|response| response.status_text.as_str()).unwrap_or_default(),
            "httpVersion": version,
            "cookies": [],
            "headers": record.response_headers().map(har_headers).unwrap_or_default(),
            "content": body,
            "redirectURL": location,
            "headersSize": UNKNOWN,
            "bodySize": record.transfer.map_or(UNKNOWN, |bytes| bytes as i64),
        },
        "cache": {},
        "timings": {
            "blocked": phase(phases.blocked),
            "dns": phase(phases.dns),
            "connect": phase(phases.connect),
            "ssl": phase(phases.ssl),
            "send": phases.send.unwrap_or_default(),
            "wait": phases.wait.unwrap_or_default(),
            "receive": phases.receive.map_or(0.0, rounded),
        },
        "_id": record.seq,
        "_resourceType": record.resource,
    });
    if let Some(ip) = response.and_then(|response| response.remote_ip.as_ref()) {
        entry["serverIPAddress"] = json!(ip);
    }
    if let Some(failed) = &record.failed {
        entry["_error"] = json!(failed);
    }
    if let Some(blocked) = &record.blocked {
        entry["_blocked"] = json!(blocked);
    }
    if let Some(routed) = &record.routed {
        entry["_routed"] = json!(routed);
    }
    entry
}

/// The value of header `name`, whatever its case.
pub(crate) fn header<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(named, _)| named.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

#[cfg(test)]
mod tests {
    use super::super::record::{Response, Stamp};
    use super::*;

    const CANARY: &str = "c4n4ry";

    fn record() -> NetworkRecord {
        let mut record = NetworkRecord::sent(
            7,
            &json!({
                "requestId": "r7", "type": "XHR", "timestamp": 1.0, "wallTime": 1_700_000_000.5,
                "request": {
                    "method": "POST", "url": format!("https://h/login?token={CANARY}&page=1"),
                    "headers": { "Content-Type": "application/x-www-form-urlencoded", "Cookie": format!("sid={CANARY}") },
                    "postData": format!("user=ada&password={CANARY}"),
                },
            }),
            Stamp::default(),
            None,
        );
        record.response = Some(Response {
            status: 302,
            status_text: "Found".to_owned(),
            protocol: Some("h2".to_owned()),
            headers: vec![
                ("Set-Cookie".to_owned(), format!("a={CANARY}\nb={CANARY}")),
                ("Location".to_owned(), "/home".to_owned()),
            ],
            ..Response::default()
        });
        record.ended = Some(1.25);
        record.finished = true;
        record
    }

    #[test]
    fn an_entry_has_the_fields_har_requires_and_no_secret() {
        let entry = entry(&record(), Some(Content::Text("ok".to_owned())));

        for field in [
            "startedDateTime",
            "time",
            "request",
            "response",
            "cache",
            "timings",
        ] {
            assert!(entry.get(field).is_some(), "{field} in {entry}");
        }
        for field in [
            "method",
            "url",
            "httpVersion",
            "cookies",
            "headers",
            "queryString",
            "headersSize",
            "bodySize",
        ] {
            assert!(entry["request"].get(field).is_some(), "{field} in {entry}");
        }
        for field in [
            "status",
            "statusText",
            "httpVersion",
            "cookies",
            "headers",
            "content",
            "redirectURL",
            "headersSize",
            "bodySize",
        ] {
            assert!(entry["response"].get(field).is_some(), "{field} in {entry}");
        }
        assert_eq!(entry["startedDateTime"], "2023-11-14T22:13:20.5Z");
        assert_eq!(entry["time"], 250.0);
        assert_eq!(entry["response"]["httpVersion"], "HTTP/2");
        assert_eq!(entry["response"]["redirectURL"], "/home");
        assert_eq!(entry["response"]["headers"].as_array().unwrap().len(), 3);
        assert_eq!(entry["response"]["content"]["text"], "ok");
        assert!(!entry.to_string().contains(CANARY), "{entry}");
    }

    #[test]
    fn a_har_file_opens_and_closes_as_json() {
        let file = format!(
            "{}{},{}{CLOSING}",
            opening(),
            entry(&record(), None),
            entry(&record(), None)
        );

        let parsed: Value = serde_json::from_str(&file).unwrap();
        assert_eq!(parsed["log"]["version"], HAR_VERSION);
        assert_eq!(parsed["log"]["creator"]["name"], CREATOR);
        assert_eq!(parsed["log"]["entries"].as_array().unwrap().len(), 2);
    }
}
