use std::{
    collections::HashMap,
    fmt::Write,
    sync::{Mutex, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

use http::{HeaderMap, HeaderValue};
use ring::digest;
use thiserror::Error;

use crate::{
    ConnectError, Result,
    key::{DeviceKey, PublicKey, decode, random_token},
};

pub const HEADER_DEVICE: &str = "caudra-device";
pub const HEADER_TIMESTAMP: &str = "caudra-timestamp";
pub const HEADER_NONCE: &str = "caudra-nonce";
pub const HEADER_SIGNATURE: &str = "caudra-signature";
pub const MAX_SKEW_SECS: u64 = 300;
pub const MAX_NONCES_PER_DEVICE: usize = 1024;
const MAX_TRACKED_DEVICES: usize = 65_536;
const REQUEST_DOMAIN: &str = "caudra-connect-request-v1";
const NONCE_BYTES: usize = 16;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum VerifyError {
    #[error("missing or malformed {0} header")]
    Header(&'static str),
    #[error("request was signed by another device")]
    Device,
    #[error("request timestamp is more than {MAX_SKEW_SECS} seconds off")]
    Skew,
    #[error("request signature does not verify")]
    Signature,
    #[error("request nonce was already used")]
    Replay,
    #[error("device sent more than {MAX_NONCES_PER_DEVICE} requests within the skew window")]
    Saturated,
}

/// What a request signature covers besides the timestamp and nonce.
pub struct RequestParts<'a> {
    pub method: &'a str,
    pub path_and_query: &'a str,
    pub body: &'a [u8],
}

impl RequestParts<'_> {
    pub fn message(&self, timestamp: u64, nonce: &str) -> String {
        let body = digest::digest(&digest::SHA256, self.body);
        let mut message = format!(
            "{REQUEST_DOMAIN}\n{}\n{}\n",
            self.method, self.path_and_query
        );
        for byte in body.as_ref() {
            let _ = write!(message, "{byte:02x}");
        }
        let _ = write!(message, "\n{timestamp}\n{nonce}");
        message
    }

    pub fn sign(&self, key: &DeviceKey) -> Result<SignedHeaders> {
        Ok(self.sign_at(key, unix_now(), &random_token::<NONCE_BYTES>()?))
    }

    pub fn sign_at(&self, key: &DeviceKey, timestamp: u64, nonce: &str) -> SignedHeaders {
        SignedHeaders {
            device: key.device_id(),
            timestamp,
            nonce: nonce.to_owned(),
            signature: key.sign(self.message(timestamp, nonce).as_bytes()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedHeaders {
    pub device: String,
    pub timestamp: u64,
    pub nonce: String,
    pub signature: String,
}

impl SignedHeaders {
    pub fn apply(&self, headers: &mut HeaderMap) -> Result<()> {
        for (name, value) in [
            (HEADER_DEVICE, self.device.clone()),
            (HEADER_TIMESTAMP, self.timestamp.to_string()),
            (HEADER_NONCE, self.nonce.clone()),
            (HEADER_SIGNATURE, self.signature.clone()),
        ] {
            let value = HeaderValue::try_from(value)
                .map_err(|_| ConnectError::Protocol("signed header is not a valid header value"))?;
            headers.insert(name, value);
        }
        Ok(())
    }

    pub fn from_headers(headers: &HeaderMap) -> Result<Self, VerifyError> {
        let text = |name: &'static str| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
                .ok_or(VerifyError::Header(name))
        };
        Ok(Self {
            device: text(HEADER_DEVICE)?,
            timestamp: text(HEADER_TIMESTAMP)?
                .parse()
                .map_err(|_| VerifyError::Header(HEADER_TIMESTAMP))?,
            nonce: text(HEADER_NONCE)?,
            signature: text(HEADER_SIGNATURE)?,
        })
    }
}

/// Checks signed requests on the relay: clock skew, signature, then a per-device nonce cache
/// that remembers every nonce for as long as its timestamp stays acceptable.
#[derive(Default)]
pub struct Verifier {
    seen: Mutex<HashMap<String, HashMap<String, u64>>>,
}

impl Verifier {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn verify(
        &self,
        key: &PublicKey,
        request: &RequestParts<'_>,
        headers: &SignedHeaders,
    ) -> Result<(), VerifyError> {
        self.verify_at(key, request, headers, unix_now())
    }

    pub fn verify_at(
        &self,
        key: &PublicKey,
        request: &RequestParts<'_>,
        headers: &SignedHeaders,
        now: u64,
    ) -> Result<(), VerifyError> {
        if headers.device != key.device_id() {
            return Err(VerifyError::Device);
        }
        if headers.timestamp.abs_diff(now) > MAX_SKEW_SECS {
            return Err(VerifyError::Skew);
        }
        if decode::<NONCE_BYTES>(&headers.nonce).is_none() {
            return Err(VerifyError::Header(HEADER_NONCE));
        }
        key.verify(
            request
                .message(headers.timestamp, &headers.nonce)
                .as_bytes(),
            &headers.signature,
        )
        .map_err(|_| VerifyError::Signature)?;
        self.remember(&headers.device, &headers.nonce, headers.timestamp, now)
    }

    fn remember(
        &self,
        device: &str,
        nonce: &str,
        timestamp: u64,
        now: u64,
    ) -> Result<(), VerifyError> {
        let live = |used: &u64| used.saturating_add(MAX_SKEW_SECS) >= now;
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        if seen.len() >= MAX_TRACKED_DEVICES {
            seen.retain(|_, nonces| {
                nonces.retain(|_, used| live(used));
                !nonces.is_empty()
            });
        }
        let nonces = seen.entry(device.to_owned()).or_default();
        nonces.retain(|_, used| live(used));
        if nonces.contains_key(nonce) {
            return Err(VerifyError::Replay);
        }
        if nonces.len() >= MAX_NONCES_PER_DEVICE {
            return Err(VerifyError::Saturated);
        }
        nonces.insert(nonce.to_owned(), timestamp);
        Ok(())
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::key::tests::{GOLDEN_DEVICE_ID, golden_key};

    const TIMESTAMP: u64 = 1_700_000_000;
    const NONCE: &str = "EREREREREREREREREREREQ";
    const BODY: &[u8] = br#"{"csr":"MIIB","replaces":null}"#;
    const PATH: &str = "/v1/devices/Vkdap1RjR0wChd9dvyvKtz/certificate";
    const GOLDEN_MESSAGE: &str = "caudra-connect-request-v1\nPOST\n/v1/devices/Vkdap1RjR0wChd9dvyvKtz/certificate\n0b9bbd42a53f29e07a704df429816de5a59f6675857eef4d7bc2c80709194d30\n1700000000\nEREREREREREREREREREREQ";
    const GOLDEN_SIGNATURE: &str =
        "j2Qt0Exy3hqF98npVadzW9n-AeU6aj7VdMQzbLTRRGi-yt7Job02rW1MAl8rVWCnsmF8AT6hLrC8Nrs72rduDA";

    fn golden_request() -> RequestParts<'static> {
        RequestParts {
            method: "POST",
            path_and_query: PATH,
            body: BODY,
        }
    }

    fn golden_headers() -> SignedHeaders {
        golden_request().sign_at(&golden_key(), TIMESTAMP, NONCE)
    }

    #[test]
    fn signed_request_matches_golden_vector() {
        assert_eq!(golden_request().message(TIMESTAMP, NONCE), GOLDEN_MESSAGE);
        assert_eq!(
            golden_headers(),
            SignedHeaders {
                device: GOLDEN_DEVICE_ID.to_owned(),
                timestamp: TIMESTAMP,
                nonce: NONCE.to_owned(),
                signature: GOLDEN_SIGNATURE.to_owned(),
            }
        );
    }

    #[test]
    fn signed_headers_round_trip_through_header_map() {
        let mut headers = HeaderMap::new();
        golden_headers().apply(&mut headers).unwrap();
        assert_eq!(SignedHeaders::from_headers(&headers), Ok(golden_headers()));
    }

    #[test_case(HEADER_DEVICE ; "device")]
    #[test_case(HEADER_TIMESTAMP ; "timestamp")]
    #[test_case(HEADER_NONCE ; "nonce")]
    #[test_case(HEADER_SIGNATURE ; "signature")]
    fn from_headers_names_the_missing_header(missing: &'static str) {
        let mut headers = HeaderMap::new();
        golden_headers().apply(&mut headers).unwrap();
        headers.remove(missing);
        assert_eq!(
            SignedHeaders::from_headers(&headers),
            Err(VerifyError::Header(missing))
        );
    }

    #[test_case(TIMESTAMP - MAX_SKEW_SECS ; "oldest_accepted")]
    #[test_case(TIMESTAMP ; "exact")]
    #[test_case(TIMESTAMP + MAX_SKEW_SECS ; "newest_accepted")]
    fn verifier_accepts_requests_within_skew(now: u64) {
        let key = golden_key().public_key();
        assert_eq!(
            Verifier::new().verify_at(&key, &golden_request(), &golden_headers(), now),
            Ok(())
        );
    }

    #[test_case(TIMESTAMP - MAX_SKEW_SECS - 1 ; "from_the_future")]
    #[test_case(TIMESTAMP + MAX_SKEW_SECS + 1 ; "stale")]
    fn verifier_rejects_requests_outside_skew(now: u64) {
        let key = golden_key().public_key();
        assert_eq!(
            Verifier::new().verify_at(&key, &golden_request(), &golden_headers(), now),
            Err(VerifyError::Skew)
        );
    }

    #[test]
    fn verifier_rejects_replayed_nonce() {
        let key = golden_key().public_key();
        let verifier = Verifier::new();
        let headers = golden_headers();
        verifier
            .verify_at(&key, &golden_request(), &headers, TIMESTAMP)
            .unwrap();
        assert_eq!(
            verifier.verify_at(&key, &golden_request(), &headers, TIMESTAMP + MAX_SKEW_SECS),
            Err(VerifyError::Replay)
        );
    }

    #[test_case("GET", PATH, BODY ; "method")]
    #[test_case("POST", "/v1/devices/other/certificate", BODY ; "path")]
    #[test_case("POST", PATH, b"{}" ; "body")]
    fn verifier_rejects_tampered_request(method: &str, path_and_query: &str, body: &[u8]) {
        let tampered = RequestParts {
            method,
            path_and_query,
            body,
        };
        assert_eq!(
            Verifier::new().verify_at(
                &golden_key().public_key(),
                &tampered,
                &golden_headers(),
                TIMESTAMP
            ),
            Err(VerifyError::Signature)
        );
    }

    #[test]
    fn verifier_rejects_headers_of_another_device() {
        let other = DeviceKey::generate().unwrap().public_key();
        assert_eq!(
            Verifier::new().verify_at(&other, &golden_request(), &golden_headers(), TIMESTAMP),
            Err(VerifyError::Device)
        );
    }

    #[test]
    fn verifier_bounds_nonces_per_device_until_they_expire() {
        let key = golden_key();
        let public = key.public_key();
        let verifier = Verifier::new();
        let request = golden_request();
        for _ in 0..MAX_NONCES_PER_DEVICE {
            let headers = request.sign_at(&key, TIMESTAMP, &random_token::<NONCE_BYTES>().unwrap());
            verifier
                .verify_at(&public, &request, &headers, TIMESTAMP)
                .unwrap();
        }
        let next = request.sign_at(&key, TIMESTAMP, &random_token::<NONCE_BYTES>().unwrap());
        assert_eq!(
            verifier.verify_at(&public, &request, &next, TIMESTAMP),
            Err(VerifyError::Saturated)
        );
        let later = TIMESTAMP + MAX_SKEW_SECS + 1;
        let fresh = request.sign_at(&key, later, &random_token::<NONCE_BYTES>().unwrap());
        assert_eq!(verifier.verify_at(&public, &request, &fresh, later), Ok(()));
    }
}
