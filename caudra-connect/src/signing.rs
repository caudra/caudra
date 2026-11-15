use std::{
    collections::{BTreeMap, HashMap, HashSet},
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
/// How old a request's timestamp may be. Its nonce is remembered at least this long.
pub const MAX_PAST_SKEW_SECS: u64 = 300;
/// How far ahead a request's timestamp may be, kept small so a nonce is never remembered for
/// much more than [`MAX_PAST_SKEW_SECS`].
pub const MAX_FUTURE_SKEW_SECS: u64 = 60;
/// Live nonces one device may hold, far above what a device polling its certificate sends.
pub const MAX_NONCES_PER_DEVICE: usize = 256;
/// Nonces the verifier remembers across all devices, a few dozen MiB at most.
pub const MAX_TRACKED_NONCES: usize = 128 * 1024;
/// Past this many parts in eight of the cache, the rest is a reserve: a device the verifier
/// does not track yet is refused, and one it tracks may hold at most
/// [`MAX_RESERVED_NONCES_PER_DEVICE`], so neither a crowd of new keys nor a few busy devices
/// lock out the devices already in it.
const NEW_DEVICE_EIGHTHS: usize = 7;
/// Live nonces a device may hold once the cache is into its reserve, a few times what a
/// device sends in the skew window.
pub const MAX_RESERVED_NONCES_PER_DEVICE: usize = 32;
const EIGHTHS: usize = 8;
/// Nonces expire a bucket of timestamps at a time, never one by one.
const BUCKET_SECS: u64 = 30;
const REQUEST_DOMAIN: &str = "caudra-connect-request-v1";
const NONCE_BYTES: usize = 16;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum VerifyError {
    #[error("missing or malformed {0} header")]
    Header(&'static str),
    #[error("request was signed by another device")]
    Device,
    #[error(
        "request timestamp is more than {MAX_PAST_SKEW_SECS} seconds old or {MAX_FUTURE_SKEW_SECS} seconds ahead"
    )]
    Skew,
    #[error("request signature does not verify")]
    Signature,
    #[error("request nonce was already used")]
    Replay,
    #[error("device sent more than {MAX_NONCES_PER_DEVICE} requests within the skew window")]
    Saturated,
    #[error("relay is tracking as many requests as it can; try again later")]
    Busy,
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

/// Checks signed requests on the relay: clock skew, signature, then a nonce cache that
/// remembers every nonce for as long as its timestamp stays acceptable. The cache holds at most
/// its capacity and refuses requests beyond it rather than forget a live nonce. Each device
/// holds at most [`MAX_NONCES_PER_DEVICE`], and fewer once the cache is into its reserve.
pub struct Verifier {
    capacity: usize,
    /// Timestamps before this are refused, whatever the skew allows.
    not_before: u64,
    seen: Mutex<Seen>,
}

type NonceKey = (String, [u8; NONCE_BYTES]);

#[derive(Default)]
struct Seen {
    nonces: HashSet<NonceKey>,
    per_device: HashMap<String, usize>,
    /// The nonces of each bucket of timestamps, oldest bucket first.
    buckets: BTreeMap<u64, Vec<NonceKey>>,
}

impl Seen {
    /// Forgets the buckets whose every timestamp is too old to be accepted again.
    fn expire(&mut self, now: u64) {
        while let Some(bucket) = self.buckets.first_entry() {
            let after = bucket.key().saturating_add(1).saturating_mul(BUCKET_SECS);
            if after.saturating_add(MAX_PAST_SKEW_SECS) > now {
                break;
            }
            for key in bucket.remove() {
                self.nonces.remove(&key);
                if let Some(count) = self.per_device.get_mut(&key.0) {
                    *count -= 1;
                    if *count == 0 {
                        self.per_device.remove(&key.0);
                    }
                }
            }
        }
    }
}

impl Default for Verifier {
    fn default() -> Self {
        Self::with_capacity(MAX_TRACKED_NONCES)
    }
}

impl Verifier {
    pub fn new() -> Self {
        Self::default()
    }

    /// A verifier that remembers at most `capacity` nonces.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity,
            not_before: 0,
            seen: Mutex::default(),
        }
    }

    /// Also refuses requests signed before `not_before`, such as those a verifier that ran
    /// before this one may have accepted, whose nonces this one never saw.
    pub fn refusing_before(self, not_before: u64) -> Self {
        Self { not_before, ..self }
    }

    /// How many nonces the verifier remembers right now.
    pub fn tracked(&self) -> usize {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .nonces
            .len()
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
        let oldest = now.saturating_sub(MAX_PAST_SKEW_SECS).max(self.not_before);
        let newest = now.saturating_add(MAX_FUTURE_SKEW_SECS);
        if !(oldest..=newest).contains(&headers.timestamp) {
            return Err(VerifyError::Skew);
        }
        let nonce =
            decode::<NONCE_BYTES>(&headers.nonce).ok_or(VerifyError::Header(HEADER_NONCE))?;
        key.verify(
            request
                .message(headers.timestamp, &headers.nonce)
                .as_bytes(),
            &headers.signature,
        )
        .map_err(|_| VerifyError::Signature)?;
        self.remember((headers.device.clone(), nonce), headers.timestamp, now)
    }

    fn remember(&self, key: NonceKey, timestamp: u64, now: u64) -> Result<(), VerifyError> {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        seen.expire(now);
        if seen.nonces.contains(&key) {
            return Err(VerifyError::Replay);
        }
        let tracked = seen.per_device.get(&key.0).copied().unwrap_or_default();
        if tracked >= MAX_NONCES_PER_DEVICE {
            return Err(VerifyError::Saturated);
        }
        let in_reserve = seen.nonces.len() >= self.capacity / EIGHTHS * NEW_DEVICE_EIGHTHS;
        let reserve_refuses = tracked == 0 || tracked >= MAX_RESERVED_NONCES_PER_DEVICE;
        if (in_reserve && reserve_refuses) || seen.nonces.len() >= self.capacity {
            return Err(VerifyError::Busy);
        }
        *seen.per_device.entry(key.0.clone()).or_default() += 1;
        seen.buckets
            .entry(timestamp / BUCKET_SECS)
            .or_default()
            .push(key.clone());
        seen.nonces.insert(key);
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
    use http::HeaderMap;
    use test_case::test_case;

    use super::{
        BUCKET_SECS, EIGHTHS, HEADER_DEVICE, HEADER_NONCE, HEADER_SIGNATURE, HEADER_TIMESTAMP,
        MAX_FUTURE_SKEW_SECS, MAX_NONCES_PER_DEVICE, MAX_PAST_SKEW_SECS,
        MAX_RESERVED_NONCES_PER_DEVICE, NEW_DEVICE_EIGHTHS, NONCE_BYTES, RequestParts,
        SignedHeaders, Verifier, VerifyError,
    };
    use crate::key::{
        DeviceKey, random_token,
        tests::{GOLDEN_DEVICE_ID, golden_key},
    };

    const TIMESTAMP: u64 = 1_700_000_000;
    const CAPACITY: usize = 16;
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

    #[test_case(TIMESTAMP - MAX_FUTURE_SKEW_SECS ; "furthest_ahead_accepted")]
    #[test_case(TIMESTAMP ; "exact")]
    #[test_case(TIMESTAMP + MAX_PAST_SKEW_SECS ; "oldest_accepted")]
    fn verifier_accepts_requests_within_skew(now: u64) {
        let key = golden_key().public_key();
        assert_eq!(
            Verifier::new().verify_at(&key, &golden_request(), &golden_headers(), now),
            Ok(())
        );
    }

    #[test_case(TIMESTAMP - MAX_FUTURE_SKEW_SECS - 1 ; "from_the_future")]
    #[test_case(TIMESTAMP + MAX_PAST_SKEW_SECS + 1 ; "stale")]
    fn verifier_rejects_requests_outside_skew(now: u64) {
        let key = golden_key().public_key();
        assert_eq!(
            Verifier::new().verify_at(&key, &golden_request(), &golden_headers(), now),
            Err(VerifyError::Skew)
        );
    }

    #[test_case(TIMESTAMP, Ok(()) ; "signed_at_start")]
    #[test_case(TIMESTAMP + 1, Err(VerifyError::Skew) ; "signed_before_start")]
    fn verifier_refuses_requests_signed_before_it_started(
        not_before: u64,
        expected: Result<(), VerifyError>,
    ) {
        let key = golden_key().public_key();
        let verifier = Verifier::new().refusing_before(not_before);
        assert_eq!(
            verifier.verify_at(&key, &golden_request(), &golden_headers(), TIMESTAMP + 1),
            expected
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
            verifier.verify_at(
                &key,
                &golden_request(),
                &headers,
                TIMESTAMP + MAX_PAST_SKEW_SECS
            ),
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
        let fresh = request.sign_at(&key, expired(), &random_token::<NONCE_BYTES>().unwrap());
        assert_eq!(
            verifier.verify_at(&public, &request, &fresh, expired()),
            Ok(())
        );
    }

    /// The first second at which nothing signed at [`TIMESTAMP`] is remembered any more.
    fn expired() -> u64 {
        (TIMESTAMP / BUCKET_SECS + 1) * BUCKET_SECS + MAX_PAST_SKEW_SECS
    }

    fn signed_by(key: &DeviceKey, timestamp: u64) -> SignedHeaders {
        golden_request().sign_at(key, timestamp, &random_token::<NONCE_BYTES>().unwrap())
    }

    fn verify(
        verifier: &Verifier,
        key: &DeviceKey,
        headers: &SignedHeaders,
        now: u64,
    ) -> Result<(), VerifyError> {
        verifier.verify_at(&key.public_key(), &golden_request(), headers, now)
    }

    /// Adds nonces from `key` until the cache holds `until`.
    fn fill(verifier: &Verifier, key: &DeviceKey, until: usize) {
        while verifier.tracked() < until {
            verify(verifier, key, &signed_by(key, TIMESTAMP), TIMESTAMP).unwrap();
        }
    }

    #[test]
    fn a_crowd_in_the_reserve_refuses_only_itself() {
        let capacity = EIGHTHS * MAX_NONCES_PER_DEVICE;
        let reserve_starts = capacity / EIGHTHS * NEW_DEVICE_EIGHTHS;
        let verifier = Verifier::with_capacity(capacity);
        let established = DeviceKey::generate().unwrap();
        verify(
            &verifier,
            &established,
            &signed_by(&established, TIMESTAMP),
            TIMESTAMP,
        )
        .unwrap();
        let busy = DeviceKey::generate().unwrap();
        fill(&verifier, &busy, MAX_NONCES_PER_DEVICE + 1);
        assert_eq!(
            verify(&verifier, &busy, &signed_by(&busy, TIMESTAMP), TIMESTAMP),
            Err(VerifyError::Saturated)
        );
        while verifier.tracked() < reserve_starts {
            let fresh = DeviceKey::generate().unwrap();
            let until = (verifier.tracked() + MAX_NONCES_PER_DEVICE).min(reserve_starts);
            fill(&verifier, &fresh, until);
        }

        let newcomer = DeviceKey::generate().unwrap();
        assert_eq!(
            verify(
                &verifier,
                &newcomer,
                &signed_by(&newcomer, TIMESTAMP),
                TIMESTAMP
            ),
            Err(VerifyError::Busy)
        );
        for _ in 1..MAX_RESERVED_NONCES_PER_DEVICE {
            verify(
                &verifier,
                &established,
                &signed_by(&established, TIMESTAMP),
                TIMESTAMP,
            )
            .unwrap();
        }
        assert_eq!(
            verify(
                &verifier,
                &established,
                &signed_by(&established, TIMESTAMP),
                TIMESTAMP
            ),
            Err(VerifyError::Busy)
        );
    }

    #[test]
    fn verifier_keeps_live_nonces_and_refuses_new_devices_at_capacity() {
        let verifier = Verifier::with_capacity(CAPACITY);
        let tracked = golden_key();
        let first = signed_by(&tracked, TIMESTAMP);
        verify(&verifier, &tracked, &first, TIMESTAMP).unwrap();
        for _ in 1..CAPACITY / EIGHTHS * NEW_DEVICE_EIGHTHS {
            verify(
                &verifier,
                &tracked,
                &signed_by(&tracked, TIMESTAMP),
                TIMESTAMP,
            )
            .unwrap();
        }
        let newcomer = DeviceKey::generate().unwrap();
        assert_eq!(
            verify(
                &verifier,
                &newcomer,
                &signed_by(&newcomer, TIMESTAMP),
                TIMESTAMP
            ),
            Err(VerifyError::Busy)
        );
        while verifier.tracked() < CAPACITY {
            verify(
                &verifier,
                &tracked,
                &signed_by(&tracked, TIMESTAMP),
                TIMESTAMP,
            )
            .unwrap();
        }
        assert_eq!(
            verify(
                &verifier,
                &tracked,
                &signed_by(&tracked, TIMESTAMP),
                TIMESTAMP
            ),
            Err(VerifyError::Busy)
        );
        assert_eq!(
            verify(&verifier, &tracked, &first, TIMESTAMP + MAX_PAST_SKEW_SECS),
            Err(VerifyError::Replay)
        );
        assert_eq!(
            verify(
                &verifier,
                &newcomer,
                &signed_by(&newcomer, expired()),
                expired()
            ),
            Ok(())
        );
        assert_eq!(verifier.tracked(), 1);
    }
}
