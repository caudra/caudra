//! Webhook deliveries: the signature over the body, the occurrence key that makes a replay a
//! duplicate, and the event the handler receives. Each webhook trigger pins one scheme:
//!
//! - `caudra`: `X-Caudra-Signature-256: sha256=<hex>` of HMAC-SHA256 over
//!   `<timestamp>.<method>.<path>.<body>`, with the unix seconds in `X-Caudra-Timestamp`, refused
//!   outside [`REPLAY_WINDOW_MS`] of now. The path binds the signature to one app's trigger.
//! - `github`: `X-Hub-Signature-256: sha256=<hex>` of HMAC-SHA256 over the body, as GitHub,
//!   Gitea and Forgejo send. Nothing in it is fresh, so its keys are kept for good.
//!
//! The occurrence key is the SHA-256 of what was signed, never a delivery id header, which no
//! signature covers: the same signed delivery sent again is the same occurrence and runs once.

use std::hint;

use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use workcell_js_runtime::sha256_hex;

use crate::meta::WebhookScheme;
use crate::schedule::MS_PER_SECOND;

pub const SIGNATURE_HEADER: &str = "x-caudra-signature-256";
pub const TIMESTAMP_HEADER: &str = "x-caudra-timestamp";
pub const HUB_SIGNATURE_HEADER: &str = "x-hub-signature-256";
pub const SIGNATURE_PREFIX: &str = "sha256=";
/// The largest body a webhook takes.
pub const MAX_BODY_BYTES: usize = 256 * 1024;
/// How far a signed timestamp may be from now, either way.
pub const REPLAY_WINDOW_MS: u64 = 5 * 60_000;
const KEY_PREFIX: &str = "sha256:";
const SEPARATOR: &[u8] = b".";
/// What a delivery to no webhook is checked against, so a miss costs what a hit does.
const MISS_KEY: &[u8] = b"caudra-webhook-miss";
/// The headers the handler sees; every other one stays with the server.
const FORWARDED_HEADERS: [&str; 13] = [
    "content-type",
    "user-agent",
    "x-caudra-event",
    "x-caudra-delivery",
    "x-github-event",
    "x-github-delivery",
    "x-gitea-event",
    "x-gitea-delivery",
    "x-forgejo-event",
    "x-forgejo-delivery",
    "x-gitlab-event",
    "x-gitlab-event-uuid",
    "x-request-id",
];

/// Why a delivery did not verify. The server answers every one as it answers an unknown webhook.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Unverified {
    #[error("the delivery carries no signature header of the trigger's scheme")]
    Unsigned,
    #[error("the signature is not sha256=<hex>")]
    Malformed,
    #[error("the signed timestamp is missing or not unix seconds")]
    NoTimestamp,
    #[error("the signed timestamp is outside the replay window")]
    Stale,
    #[error("the signature does not match the delivery")]
    Mismatch,
}

/// One delivery as the server received it, header names lower-case.
#[derive(Debug, Clone)]
pub struct Delivery<'a> {
    pub method: &'a str,
    /// The request's path, which the `caudra` scheme signs.
    pub path: &'a str,
    pub headers: &'a [(String, String)],
    pub body: &'a [u8],
    /// Unix milliseconds.
    pub received_at: u64,
}

impl Delivery<'_> {
    fn header(&self, name: &str) -> Option<&str> {
        header(self.headers, name)
    }
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(found, _)| found == name)
        .map(|(_, value)| value.trim())
}

/// Whether `headers` carry every header one of the schemes signs with, which the server checks
/// before it reads a body.
pub fn has_envelope(headers: &[(String, String)]) -> bool {
    let present = |name| header(headers, name).is_some();
    (present(SIGNATURE_HEADER) && present(TIMESTAMP_HEADER)) || present(HUB_SIGNATURE_HEADER)
}

/// The delivery's occurrence key when `secret` signed it the way `scheme` signs.
pub(crate) fn verify(
    scheme: WebhookScheme,
    secret: &[u8],
    delivery: &Delivery<'_>,
) -> Result<String, Unverified> {
    let (signature, signed): (&str, Vec<&[u8]>) = match scheme {
        WebhookScheme::Caudra => {
            let signature = delivery
                .header(SIGNATURE_HEADER)
                .ok_or(Unverified::Unsigned)?;
            let timestamp = delivery
                .header(TIMESTAMP_HEADER)
                .ok_or(Unverified::NoTimestamp)?;
            let seconds: u64 = timestamp.parse().map_err(|_| Unverified::NoTimestamp)?;
            let sent_at = seconds.saturating_mul(MS_PER_SECOND);
            if sent_at.abs_diff(delivery.received_at) > REPLAY_WINDOW_MS {
                return Err(Unverified::Stale);
            }
            (
                signature,
                caudra_signed(
                    timestamp.as_bytes(),
                    delivery.method.as_bytes(),
                    delivery.path.as_bytes(),
                    delivery.body,
                ),
            )
        }
        WebhookScheme::Github => (
            delivery
                .header(HUB_SIGNATURE_HEADER)
                .ok_or(Unverified::Unsigned)?,
            vec![delivery.body],
        ),
    };
    let expected = signature
        .strip_prefix(SIGNATURE_PREFIX)
        .and_then(decode_hex)
        .ok_or(Unverified::Malformed)?;
    mac(secret, &signed)
        .ok_or(Unverified::Mismatch)?
        .verify_slice(&expected)
        .map_err(|_| Unverified::Mismatch)?;
    Ok(format!("{KEY_PREFIX}{}", sha256_hex(&signed)))
}

/// Checks a delivery that reached no webhook as a hit would be checked, and throws the result away,
/// so how long an answer takes tells nothing of which hooks exist.
pub(crate) fn check_miss(delivery: &Delivery<'_>) {
    if let Some(mac) = mac(MISS_KEY, &[delivery.body]) {
        hint::black_box(mac.finalize());
    }
}

/// The `X-Caudra-Signature-256` value `secret` signs a delivery of `body` with: sent with
/// `method` to `path` at the unix seconds `timestamp`.
pub fn caudra_signature(
    secret: &[u8],
    timestamp: &str,
    method: &str,
    path: &str,
    body: &[u8],
) -> Option<String> {
    signature(
        secret,
        &caudra_signed(
            timestamp.as_bytes(),
            method.as_bytes(),
            path.as_bytes(),
            body,
        ),
    )
}

/// The `X-Hub-Signature-256` value `secret` signs `body` with.
pub fn hub_signature(secret: &[u8], body: &[u8]) -> Option<String> {
    signature(secret, &[body])
}

fn caudra_signed<'a>(
    timestamp: &'a [u8],
    method: &'a [u8],
    path: &'a [u8],
    body: &'a [u8],
) -> Vec<&'a [u8]> {
    vec![
        timestamp, SEPARATOR, method, SEPARATOR, path, SEPARATOR, body,
    ]
}

fn signature(secret: &[u8], parts: &[&[u8]]) -> Option<String> {
    let hex: String = mac(secret, parts)?
        .finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Some(format!("{SIGNATURE_PREFIX}{hex}"))
}

/// HMAC-SHA256 under `secret` over `parts`. HMAC takes a key of any length, so this is `None`
/// only if the library ever stops taking one.
fn mac(secret: &[u8], parts: &[&[u8]]) -> Option<Hmac<Sha256>> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).ok()?;
    for part in parts {
        mac.update(part);
    }
    Some(mac)
}

/// What the handler receives: the forwarded headers, the body as JSON or else as text, and
/// when it arrived.
pub(crate) fn event(trigger: &str, delivery: &Delivery<'_>) -> Value {
    let headers: Map<String, Value> = delivery
        .headers
        .iter()
        .filter(|(name, _)| FORWARDED_HEADERS.contains(&name.as_str()))
        .map(|(name, value)| (name.clone(), Value::String(value.clone())))
        .collect();
    let body = serde_json::from_slice(delivery.body)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(delivery.body).into_owned()));
    webhook_event(trigger, headers, body, delivery.received_at)
}

pub(crate) fn webhook_event(
    trigger: &str,
    headers: Map<String, Value>,
    body: Value,
    received_at: u64,
) -> Value {
    json!({
        "kind": "webhook",
        "trigger": trigger,
        "headers": headers,
        "body": body,
        "received_at": received_at,
    })
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::{
        Delivery, HUB_SIGNATURE_HEADER, KEY_PREFIX, REPLAY_WINDOW_MS, SIGNATURE_HEADER,
        SIGNATURE_PREFIX, TIMESTAMP_HEADER, Unverified, caudra_signature, event, has_envelope,
        hub_signature, verify,
    };
    use crate::meta::WebhookScheme;

    const SECRET: &[u8] = b"hook-secret";
    const OTHER_SECRET: &[u8] = b"another-secret";
    const BODY: &[u8] = br#"{"action":"completed"}"#;
    const NOW_MS: u64 = 1_767_225_600_000;
    const NOW_S: &str = "1767225600";
    const POST: &str = "POST";
    const PATH: &str = "/apps/webhooks/ci/pushed";
    const OTHER_PATH: &str = "/apps/webhooks/ci/other";
    const TRIGGER: &str = "ci";
    const SAME_KEY: &str = "a replay of one signed delivery must have the same occurrence key";

    fn headers(pairs: &[(&str, String)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone()))
            .collect()
    }

    fn caudra_signed(secret: &[u8], timestamp: &str, path: &str) -> Vec<(String, String)> {
        headers(&[
            (
                SIGNATURE_HEADER,
                caudra_signature(secret, timestamp, POST, path, BODY).unwrap(),
            ),
            (TIMESTAMP_HEADER, timestamp.to_owned()),
        ])
    }

    fn hub_signed(secret: &[u8], body: &[u8]) -> Vec<(String, String)> {
        headers(&[(HUB_SIGNATURE_HEADER, hub_signature(secret, body).unwrap())])
    }

    fn verified(
        scheme: WebhookScheme,
        headers: &[(String, String)],
        received_at: u64,
    ) -> Result<String, Unverified> {
        verify(
            scheme,
            SECRET,
            &Delivery {
                method: POST,
                path: PATH,
                headers,
                body: BODY,
                received_at,
            },
        )
    }

    #[test]
    fn a_hub_signature_over_the_body_verifies_and_a_replay_keeps_its_key() {
        let signed = hub_signed(SECRET, BODY);

        let first = verified(WebhookScheme::Github, &signed, NOW_MS).unwrap();
        let replay = verified(
            WebhookScheme::Github,
            &signed,
            NOW_MS + 10 * REPLAY_WINDOW_MS,
        )
        .unwrap();

        assert_eq!(first, replay, "{SAME_KEY}");
    }

    #[test]
    fn a_timestamped_signature_verifies_inside_the_window() {
        let signed = caudra_signed(SECRET, NOW_S, PATH);

        let key = verified(WebhookScheme::Caudra, &signed, NOW_MS + REPLAY_WINDOW_MS).unwrap();

        assert!(key.starts_with(KEY_PREFIX));
    }

    #[test_case(WebhookScheme::Caudra, caudra_signed(SECRET, NOW_S, PATH), NOW_MS + REPLAY_WINDOW_MS + 1, Unverified::Stale ; "stale")]
    #[test_case(WebhookScheme::Caudra, caudra_signed(SECRET, NOW_S, OTHER_PATH), NOW_MS, Unverified::Mismatch ; "signed_for_another_hook")]
    #[test_case(WebhookScheme::Caudra, caudra_signed(OTHER_SECRET, NOW_S, PATH), NOW_MS, Unverified::Mismatch ; "other_secret")]
    #[test_case(WebhookScheme::Caudra, headers(&[(SIGNATURE_HEADER, hub_signature(SECRET, BODY).unwrap())]), NOW_MS, Unverified::NoTimestamp ; "no_timestamp")]
    #[test_case(WebhookScheme::Caudra, hub_signed(SECRET, BODY), NOW_MS, Unverified::Unsigned ; "hub_signature_on_a_caudra_hook")]
    #[test_case(WebhookScheme::Github, caudra_signed(SECRET, NOW_S, PATH), NOW_MS, Unverified::Unsigned ; "caudra_signature_on_a_github_hook")]
    #[test_case(WebhookScheme::Github, headers(&[(HUB_SIGNATURE_HEADER, format!("{SIGNATURE_PREFIX}zz"))]), NOW_MS, Unverified::Malformed ; "not_hex")]
    #[test_case(WebhookScheme::Github, hub_signed(SECRET, b"{}"), NOW_MS, Unverified::Mismatch ; "another_body")]
    #[test_case(WebhookScheme::Github, Vec::new(), NOW_MS, Unverified::Unsigned ; "unsigned")]
    fn a_delivery_that_does_not_verify_says_why(
        scheme: WebhookScheme,
        headers: Vec<(String, String)>,
        received_at: u64,
        expected: Unverified,
    ) {
        assert_eq!(verified(scheme, &headers, received_at), Err(expected));
    }

    #[test_case(caudra_signed(SECRET, NOW_S, PATH), true ; "caudra")]
    #[test_case(hub_signed(SECRET, BODY), true ; "github")]
    #[test_case(headers(&[(SIGNATURE_HEADER, String::new())]), false ; "caudra_without_timestamp")]
    #[test_case(Vec::new(), false ; "none")]
    fn the_envelope_needs_every_header_of_a_scheme(headers: Vec<(String, String)>, expected: bool) {
        assert_eq!(has_envelope(&headers), expected);
    }

    #[test]
    fn the_event_forwards_only_the_listed_headers_and_parses_json() {
        let delivered = headers(&[
            ("x-github-event", "workflow_run".to_owned()),
            ("authorization", "Bearer leaked".to_owned()),
        ]);

        let event = event(
            TRIGGER,
            &Delivery {
                method: POST,
                path: PATH,
                headers: &delivered,
                body: BODY,
                received_at: NOW_MS,
            },
        );

        assert_eq!(
            event,
            json!({
                "kind": "webhook",
                "trigger": TRIGGER,
                "headers": { "x-github-event": "workflow_run" },
                "body": { "action": "completed" },
                "received_at": NOW_MS,
            })
        );
    }
}
