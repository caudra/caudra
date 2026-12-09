//! Web Push to the mobile apps: messages encrypted for one subscription
//! (RFC 8291), signed for the push service with the server's VAPID key
//! (RFC 8292), and sent only to endpoints the policy in [`endpoint`] admits.

mod answers;
pub use answers::MobileSession;
mod api;
mod encryption;
mod endpoint;
mod follows;
mod ledger;
mod live;
mod notices;
mod quiet;
mod reviews;
#[cfg(test)]
mod service_tests;
mod triggers;
mod vapid;

use std::io;
use std::net::IpAddr;
use std::ops::Not;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::alphabet::URL_SAFE;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, URL_SAFE_NO_PAD};
use caudra_storage::private_file::PrivateFileError;
use http::StatusCode;
use http::header::{AUTHORIZATION, CONTENT_ENCODING, CONTENT_TYPE, RETRY_AFTER};
use jiff::Timestamp;
use jiff::fmt::rfc2822::DateTimeParser;
use reqwest::{Client, RequestBuilder};
use ring::digest::{SHA256, digest};
use ring::error::{KeyRejected, Unspecified};
use rustls::ClientConfig;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

use crate::connect::{ConnectFailure, RelayNetwork, client_tls};
use crate::{Access, WARNING, print_warning};
use api::TestDeliveries;
use encryption::{AUTH_BYTES, MAX_PAYLOAD_BYTES, PUBLIC_KEY_BYTES, check_public_key, encrypt};
use endpoint::Endpoint;
use ledger::Ledger;
use vapid::Vapid;

#[cfg(test)]
pub(crate) use api::{
    ANSWER_PATH, FOLLOW_PATH, FOLLOWS_PATH, SELF_PUSH_PATH, TEST_PUSH_PATH, VAPID_PATH,
};
pub(crate) use api::{PushOff, routes};
pub(crate) use follows::Timing;
pub(crate) use live::{Live, LiveNotifier};
pub(crate) use notices::{AppNotice, AppNotices, NoticeTitle, NoticesBusy};
use triggers::Alert;
pub(crate) use triggers::Notifier;

const HTTPS: &str = "https";
/// Far past what push services hand out, and short enough that every device
/// of a full list subscribed keeps the device list under its size limit.
const MAX_ENDPOINT_BYTES: usize = 1024;
const TTL: &str = "ttl";
const URGENCY: &str = "urgency";
const URGENCY_HIGH: &str = "high";
const URGENCY_NORMAL: &str = "normal";
/// The live payload schema this server sends, which an app names as the
/// newest it renders when it registers.
const LIVE_VERSION: u32 = 1;
const TOPIC: &str = "topic";
/// FCM holds collapsible messages, which a `Topic` makes a web push, to a
/// burst of 20 per app and device and then one every 3 minutes. Pushes to it
/// go without one: the app drops a stale live snapshot itself, and a newer
/// alert replaces an older one in the shade.
const FCM_HOST: &str = "fcm.googleapis.com";
const AES128GCM: &str = "aes128gcm";
const OCTET_STREAM: &str = "application/octet-stream";
/// 24 digest bytes make the 32 base64url characters RFC 8030 §5.4 allows.
const TOPIC_BYTES: usize = 24;
/// The longest a push service's `Retry-After` holds a message back.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60 * 60);
/// Subscription keys arrive base64url, padded or not.
const LENIENT_URL_SAFE: GeneralPurpose = GeneralPurpose::new(
    &URL_SAFE,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

#[derive(Debug, Error)]
pub(crate) enum PushError {
    #[error("a push endpoint must use https")]
    NotHttps,
    #[error("a push endpoint must not carry a user name or password")]
    Credentials,
    #[error("the push endpoint has no host")]
    NoHost,
    #[error("a push endpoint holds at most {MAX_ENDPOINT_BYTES} bytes")]
    EndpointTooLong,
    #[error("the push endpoint is not a URL: {0}")]
    EndpointUrl(#[from] url::ParseError),
    #[error("the push endpoint's address {address} is not public, so no push is sent there")]
    Forbidden { address: IpAddr },
    #[error("could not resolve the push endpoint {host}: {source}")]
    Resolve { host: String, source: io::Error },
    #[error("the push endpoint {host} resolves to no address")]
    Unresolved { host: String },
    #[error("the subscription's p256dh key is not an uncompressed P-256 point")]
    SubscriptionKey,
    #[error("the subscription's auth secret is not 16 bytes of base64url")]
    AuthSecret,
    #[error("a push payload holds at most {MAX_PAYLOAD_BYTES} bytes, not {bytes}")]
    PayloadTooLarge { bytes: usize },
    #[error("web push cryptography failed")]
    Crypto(#[from] Unspecified),
    #[error("the web push signing key {} does not parse ({source}); remove it to make a new one, and subscribe again", .path.display())]
    StoredKey { path: PathBuf, source: KeyRejected },
    #[error("web push key storage failed: {0}")]
    Storage(#[from] PrivateFileError),
    #[error("the push sequence file {} does not read ({source}); remove it to start from the clock", .path.display())]
    StoredSeq {
        path: PathBuf,
        source: PrivateFileError,
    },
    #[error("could not encode the VAPID claims: {0}")]
    Claims(#[from] serde_json::Error),
    #[error("could not build the push client: {0}")]
    Client(#[from] ConnectFailure),
    #[error("the push request failed: {0}")]
    Http(reqwest::Error),
}

/// The endpoint URL is a capability to push to the device, so no error
/// carries it.
impl From<reqwest::Error> for PushError {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error.without_url())
    }
}

/// What a browser's or app's `PushSubscription` hands the server, checked
/// when it arrives rather than at every send.
pub(crate) struct Subscription {
    endpoint: Url,
    p256dh: [u8; PUBLIC_KEY_BYTES],
    auth: [u8; AUTH_BYTES],
}

impl Subscription {
    pub(crate) fn new(endpoint: &str, p256dh: &str, auth: &str) -> Result<Self, PushError> {
        let endpoint = Url::parse(endpoint)?;
        if endpoint.scheme() != HTTPS {
            return Err(PushError::NotHttps);
        }
        if !endpoint.username().is_empty() || endpoint.password().is_some() {
            return Err(PushError::Credentials);
        }
        let p256dh = LENIENT_URL_SAFE
            .decode(p256dh)
            .ok()
            .and_then(|key| key.try_into().ok())
            .ok_or(PushError::SubscriptionKey)?;
        check_public_key(&p256dh)?;
        let auth = LENIENT_URL_SAFE
            .decode(auth)
            .ok()
            .and_then(|secret| secret.try_into().ok())
            .ok_or(PushError::AuthSecret)?;
        Ok(Self {
            endpoint,
            p256dh,
            auth,
        })
    }
}

/// The push service a device registered through, as its app names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PushKind {
    UnifiedPush,
    Fcm,
    Apns,
}

/// A device's push subscription, as its app registers it and the device
/// list keeps it. The endpoint is a capability to push to the device, so
/// nothing logs it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Registration {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    pub kind: PushKind,
    /// Browser tabs can hold sockets open while none is focused.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub browser: bool,
    /// The newest live payload schema the app renders. An app that sends
    /// none gets no live pushes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<u32>,
    /// Tells this subscription of the device apart from an earlier or a
    /// later one. Never stored, so a restart numbers them anew.
    #[serde(skip)]
    pub generation: u64,
}

impl Registration {
    /// Whether `other` is this subscription, whatever their generations.
    pub(crate) fn same_subscription(&self, other: &Self) -> bool {
        Self {
            generation: other.generation,
            ..self.clone()
        } == *other
    }

    pub(crate) fn renders_live(&self) -> bool {
        !self.browser && self.live.is_some_and(|version| version >= LIVE_VERSION)
    }

    fn receives_alert(
        &self,
        socket_open: bool,
        alert: Alert,
        follows: impl FnOnce() -> bool,
    ) -> bool {
        self.browser
            || !socket_open
            || self.renders_live() && matches!(alert, Alert::Finished | Alert::Failed) && follows()
    }

    pub(crate) fn subscription(&self) -> Result<Subscription, PushError> {
        if self.endpoint.len() > MAX_ENDPOINT_BYTES {
            return Err(PushError::EndpointTooLong);
        }
        Subscription::new(&self.endpoint, &self.p256dh, &self.auth)
    }

    /// The push service's host, such as `ntfy.sh`, which names the service
    /// without the rest of the endpoint.
    pub(crate) fn service(&self) -> Option<String> {
        Url::parse(&self.endpoint)
            .ok()?
            .host_str()
            .map(str::to_owned)
    }
}

/// The `Topic` a newer push replaces an undelivered older one under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Topic(String);

impl Topic {
    /// The topic for `key`, such as a session id, which it never reveals.
    pub(crate) fn of(key: &str) -> Self {
        Self(URL_SAFE_NO_PAD.encode(&digest(&SHA256, key.as_bytes()).as_ref()[..TOPIC_BYTES]))
    }
}

/// How soon the push service should wake the device for a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Urgency {
    Normal,
    High,
}

impl Urgency {
    fn header(self) -> &'static str {
        match self {
            Self::Normal => URGENCY_NORMAL,
            Self::High => URGENCY_HIGH,
        }
    }
}

pub(crate) struct Message<'a> {
    pub payload: &'a [u8],
    /// How long the push service keeps the message for an offline device.
    pub ttl: Duration,
    pub topic: Option<Topic>,
    pub urgency: Urgency,
}

/// What the push service did with a message.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Delivery {
    Delivered,
    /// The subscription expired or was withdrawn, so the caller forgets it.
    Gone,
    TooLarge,
    /// Throttled, failing, or out of reach, so the caller tries again, after
    /// `after` when the service said.
    Retry {
        after: Option<Duration>,
    },
    Rejected {
        status: StatusCode,
    },
}

/// Sends Web Push messages as this server.
pub(crate) struct WebPush {
    tests: TestDeliveries,
    ledger: Ledger,
    vapid: Vapid,
    tls: ClientConfig,
    allow_private: bool,
    /// Sends to a push service a test runs on loopback, which no policy
    /// admits otherwise.
    #[cfg(test)]
    local: bool,
}

impl WebPush {
    /// Opens the VAPID key in `state_dir`, making it on first use, and loads
    /// the system's certificate authorities, so call it off the async
    /// runtime. `allow_private` admits LAN and tailnet endpoints, such as a
    /// self-hosted UnifiedPush distributor.
    pub(crate) fn open(state_dir: &Path, allow_private: bool) -> Result<Self, PushError> {
        Ok(Self {
            vapid: Vapid::open(state_dir)?,
            tests: TestDeliveries::default(),
            ledger: Ledger::open(state_dir)?,
            tls: Arc::unwrap_or_clone(client_tls(&RelayNetwork::default())?),
            allow_private,
            #[cfg(test)]
            local: false,
        })
    }

    /// Sends only to a push service on loopback whose certificate one of
    /// the authorities in `roots_pem` issued.
    #[cfg(test)]
    pub(crate) fn local(state_dir: &Path, roots_pem: String) -> Result<Self, PushError> {
        let network = RelayNetwork {
            roots_pem: Some(roots_pem),
            ..RelayNetwork::default()
        };
        Ok(Self {
            vapid: Vapid::open(state_dir)?,
            tls: Arc::unwrap_or_clone(client_tls(&network)?),
            tests: TestDeliveries::default(),
            ledger: Ledger::open(state_dir)?,
            allow_private: false,
            local: true,
        })
    }

    /// The `applicationServerKey` subscribers pass to their push service.
    pub(crate) fn public_key(&self) -> String {
        self.vapid.public_key()
    }

    /// Whether the policy admits `subscription`'s endpoint where it
    /// resolves now.
    pub(crate) async fn admits(&self, subscription: &Subscription) -> Result<(), PushError> {
        self.vet(&subscription.endpoint).await.map(drop)
    }

    async fn vet(&self, url: &Url) -> Result<Endpoint, PushError> {
        #[cfg(test)]
        if self.local {
            return Ok(Endpoint::local(url));
        }
        Endpoint::vet(url, self.allow_private).await
    }

    pub(crate) async fn send(
        &self,
        subscription: &Subscription,
        message: &Message<'_>,
    ) -> Result<Delivery, PushError> {
        let body = encrypt(message.payload, &subscription.p256dh, &subscription.auth)?;
        let endpoint = match self.vet(&subscription.endpoint).await {
            Ok(endpoint) => endpoint,
            Err(error @ PushError::Resolve { .. }) => {
                tracing::debug!(%error, "a web push's service did not resolve");
                return Ok(Delivery::Retry { after: None });
            }
            Err(error) => return Err(error),
        };
        let authorization = self
            .vapid
            .authorization(&subscription.endpoint, Timestamp::now())?;
        let client = endpoint.client(self.tls.clone())?;
        let sent = request(
            &client,
            &subscription.endpoint,
            message,
            authorization,
            body,
        )
        .send()
        .await;
        let response = match sent {
            Ok(response) => response,
            Err(error) => return undelivered(error),
        };
        let retry_after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok());
        let delivery = delivery(response.status(), retry_after, Timestamp::now());
        tracing::debug!(
            host = subscription.endpoint.host_str(),
            status = %response.status(),
            ?delivery,
            "sent a web push"
        );
        Ok(delivery)
    }
}

/// The sender `access` asks for, its VAPID key kept in `serve_dir`, or why
/// there is none. One that cannot start is a warning on the server's output,
/// and the server runs on without push. Reads and may write a file, and
/// loads the system's certificate authorities.
pub(crate) fn sender(serve_dir: &Path, access: &Access) -> Result<Arc<WebPush>, PushOff> {
    let config = access.push.ok_or(PushOff::Disabled)?;
    #[cfg(test)]
    let opened = match &access.push_roots {
        Some(roots) => WebPush::local(serve_dir, roots.clone()),
        None => WebPush::open(serve_dir, config.allow_private_endpoints),
    };
    #[cfg(not(test))]
    let opened = WebPush::open(serve_dir, config.allow_private_endpoints);
    opened.map(Arc::new).map_err(|error| {
        tracing::error!(%error, "push notifications could not start");
        print_warning(format_args!("{WARNING}{error}"));
        PushOff::Unavailable
    })
}

fn request(
    client: &Client,
    endpoint: &Url,
    message: &Message<'_>,
    authorization: String,
    body: Vec<u8>,
) -> RequestBuilder {
    let request = client
        .post(endpoint.clone())
        .header(TTL, message.ttl.as_secs())
        .header(URGENCY, message.urgency.header())
        .header(CONTENT_ENCODING, AES128GCM)
        .header(CONTENT_TYPE, OCTET_STREAM)
        .header(AUTHORIZATION, authorization)
        .body(body);
    match &message.topic {
        Some(Topic(topic)) if endpoint.host_str() != Some(FCM_HOST) => request.header(TOPIC, topic),
        _ => request,
    }
}

/// A push the network did not carry to the service is tried again, as a
/// throttled one is.
fn undelivered(error: reqwest::Error) -> Result<Delivery, PushError> {
    let error = PushError::from(error);
    match &error {
        PushError::Http(failure) if failure.is_timeout() || failure.is_connect() => {
            tracing::debug!(%error, "a web push did not reach its push service");
            Ok(Delivery::Retry { after: None })
        }
        _ => Err(error),
    }
}

fn delivery(status: StatusCode, retry_after: Option<&str>, now: Timestamp) -> Delivery {
    match status {
        StatusCode::OK | StatusCode::CREATED | StatusCode::ACCEPTED => Delivery::Delivered,
        StatusCode::NOT_FOUND | StatusCode::GONE => Delivery::Gone,
        StatusCode::PAYLOAD_TOO_LARGE => Delivery::TooLarge,
        status if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() => {
            Delivery::Retry {
                after: retry_after.and_then(|value| wait(value, now)),
            }
        }
        status => Delivery::Rejected { status },
    }
}

/// A `Retry-After` of seconds or an HTTP date, as the wait from `now`, at
/// most [`MAX_RETRY_AFTER`].
fn wait(retry_after: &str, now: Timestamp) -> Option<Duration> {
    let retry_after = retry_after.trim();
    let wait = match retry_after.parse() {
        Ok(seconds) => Duration::from_secs(seconds),
        Err(_) => {
            let at = DateTimeParser::new().parse_timestamp(retry_after).ok()?;
            Duration::try_from(at.duration_since(now)).ok()?
        }
    };
    Some(wait.min(MAX_RETRY_AFTER))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use base64::Engine;
    use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
    use http::header::{AUTHORIZATION, CONTENT_ENCODING, CONTENT_TYPE};
    use http::{Method, StatusCode};
    use jiff::Timestamp;
    use reqwest::Client;
    use serde_json::json;
    use test_case::test_case;
    use url::Url;

    use super::Alert;
    use super::encryption::tests::{UA_PUBLIC, UNCOMPRESSED_POINT};
    use super::{
        AES128GCM, AUTH_BYTES, Delivery, LIVE_VERSION, MAX_RETRY_AFTER, Message, OCTET_STREAM,
        PUBLIC_KEY_BYTES, PushError, Registration, Subscription, TOPIC, TTL, Topic, URGENCY,
        URGENCY_HIGH, URGENCY_NORMAL, Urgency, delivery, request, undelivered,
    };

    const ENDPOINT: &str = "https://updates.push.services.mozilla.com/wpush/v2/gAAAA";
    const FCM_ENDPOINT: &str = "https://fcm.googleapis.com/fcm/send/capability";
    const PLAIN_ENDPOINT: &str = "http://updates.push.services.mozilla.com/wpush/v2/gAAAA";
    const CREDENTIALS_ENDPOINT: &str =
        "https://user:secret@updates.push.services.mozilla.com/wpush/v2/gAAAA";
    const USER_ENDPOINT: &str = "https://user@updates.push.services.mozilla.com/wpush/v2/gAAAA";
    /// Nothing listens on port 0, so a request there fails to connect.
    const UNREACHABLE: &str = "http://127.0.0.1:0/wpush/v2/capability";
    const CAPABILITY: &str = "capability";
    const NOW: i64 = 1_700_000_000;
    const HTTP_DATE: &str = "Tue, 14 Nov 2023 22:14:20 GMT";
    const DATE_WAIT: Duration = Duration::from_secs(60);
    const LATE_HTTP_DATE: &str = "Wed, 15 Nov 2023 22:13:20 GMT";
    const SECONDS_WAIT_TEXT: &str = " 30 ";
    const SECONDS_WAIT: Duration = Duration::from_secs(30);
    const DAY_WAIT_TEXT: &str = "86400";
    const VAPID_HEADER: &str = "vapid t=a.b.c, k=key";
    const SESSION: &str = "session-01HZ";
    const TTL_SECONDS: u64 = 60;
    const BASE64URL_TOPIC_CHARS: usize = 32;
    const PAYLOAD: &[u8] = b"hi";
    const AUTH: [u8; AUTH_BYTES] = [2; AUTH_BYTES];
    const SHORT_AUTH_BYTES: usize = 8;
    const COMPRESSED_POINT_BYTES: usize = 33;
    const COMPRESSED_POINT_TAG: u8 = 0x03;
    const COORDINATE_FILL: u8 = 1;
    const GARBLED: &str = "not base64!";
    const ENDPOINT_FIELD: &str = "endpoint";
    const P256DH_FIELD: &str = "p256dh";
    const AUTH_FIELD: &str = "auth";
    const KIND_FIELD: &str = "kind";
    const LIVE_FIELD: &str = "live";
    const UNIFIED_PUSH: &str = "unifiedpush";

    fn point() -> Vec<u8> {
        URL_SAFE_NO_PAD.decode(UA_PUBLIC).unwrap()
    }

    fn off_curve() -> [u8; PUBLIC_KEY_BYTES] {
        let mut point = [COORDINATE_FILL; PUBLIC_KEY_BYTES];
        point[0] = UNCOMPRESSED_POINT;
        point
    }

    async fn unreachable() -> reqwest::Error {
        Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(UNREACHABLE)
            .send()
            .await
            .unwrap_err()
    }

    #[test_case(StatusCode::CREATED, None, Delivery::Delivered ; "created")]
    #[test_case(StatusCode::OK, None, Delivery::Delivered ; "ok")]
    #[test_case(StatusCode::ACCEPTED, None, Delivery::Delivered ; "accepted")]
    #[test_case(StatusCode::NOT_FOUND, None, Delivery::Gone ; "not_found")]
    #[test_case(StatusCode::GONE, None, Delivery::Gone ; "gone")]
    #[test_case(StatusCode::PAYLOAD_TOO_LARGE, None, Delivery::TooLarge ; "too_large")]
    #[test_case(StatusCode::TOO_MANY_REQUESTS, Some(SECONDS_WAIT_TEXT), Delivery::Retry { after: Some(SECONDS_WAIT) } ; "rate_limited_seconds")]
    #[test_case(StatusCode::TOO_MANY_REQUESTS, Some(HTTP_DATE), Delivery::Retry { after: Some(DATE_WAIT) } ; "rate_limited_date")]
    #[test_case(StatusCode::TOO_MANY_REQUESTS, Some(DAY_WAIT_TEXT), Delivery::Retry { after: Some(MAX_RETRY_AFTER) } ; "rate_limited_seconds_past_the_cap")]
    #[test_case(StatusCode::TOO_MANY_REQUESTS, Some(LATE_HTTP_DATE), Delivery::Retry { after: Some(MAX_RETRY_AFTER) } ; "rate_limited_date_past_the_cap")]
    #[test_case(StatusCode::TOO_MANY_REQUESTS, Some(GARBLED), Delivery::Retry { after: None } ; "rate_limited_unreadable")]
    #[test_case(StatusCode::SERVICE_UNAVAILABLE, None, Delivery::Retry { after: None } ; "unavailable")]
    #[test_case(StatusCode::INTERNAL_SERVER_ERROR, Some(SECONDS_WAIT_TEXT), Delivery::Retry { after: Some(SECONDS_WAIT) } ; "server_error")]
    #[test_case(StatusCode::BAD_REQUEST, None, Delivery::Rejected { status: StatusCode::BAD_REQUEST } ; "bad_request")]
    #[test_case(StatusCode::FORBIDDEN, None, Delivery::Rejected { status: StatusCode::FORBIDDEN } ; "forbidden")]
    #[test_case(StatusCode::MOVED_PERMANENTLY, None, Delivery::Rejected { status: StatusCode::MOVED_PERMANENTLY } ; "redirect")]
    fn push_response_maps_to_delivery(
        status: StatusCode,
        retry_after: Option<&str>,
        expected: Delivery,
    ) {
        let now = Timestamp::from_second(NOW).unwrap();

        assert_eq!(delivery(status, retry_after, now), expected);
    }

    #[tokio::test]
    async fn push_unreachable_service_is_retried() {
        assert_eq!(
            undelivered(unreachable().await).unwrap(),
            Delivery::Retry { after: None }
        );
    }

    #[tokio::test]
    async fn push_request_error_never_shows_the_endpoint() {
        let shown = PushError::from(unreachable().await).to_string();

        assert!(!shown.contains(CAPABILITY), "{shown}");
    }

    #[test_case(Urgency::High, URGENCY_HIGH ; "high")]
    #[test_case(Urgency::Normal, URGENCY_NORMAL ; "normal")]
    fn push_request_carries_the_web_push_headers(urgency: Urgency, header: &str) {
        let message = Message {
            payload: PAYLOAD,
            ttl: Duration::from_secs(TTL_SECONDS),
            topic: Some(Topic::of(SESSION)),
            urgency,
        };
        let endpoint = Url::parse(ENDPOINT).unwrap();

        let built = request(
            &Client::new(),
            &endpoint,
            &message,
            VAPID_HEADER.to_owned(),
            Vec::new(),
        )
        .build()
        .unwrap();

        let headers = built.headers();
        let topic = headers[TOPIC].to_str().unwrap();
        assert_eq!(built.method(), Method::POST);
        assert_eq!(built.url(), &endpoint);
        assert_eq!(headers[TTL], TTL_SECONDS.to_string().as_str());
        assert_eq!(headers[URGENCY], header);
        assert_eq!(headers[CONTENT_ENCODING], AES128GCM);
        assert_eq!(headers[CONTENT_TYPE], OCTET_STREAM);
        assert_eq!(headers[AUTHORIZATION], VAPID_HEADER);
        assert_eq!(topic.len(), BASE64URL_TOPIC_CHARS);
        assert!(URL_SAFE_NO_PAD.decode(topic).is_ok());
    }

    #[test_case(ENDPOINT, true ; "autopush_collapses")]
    #[test_case(FCM_ENDPOINT, false ; "fcm_throttles_collapsible_pushes")]
    fn push_request_names_its_topic_only_where_collapsing_is_free(endpoint: &str, named: bool) {
        let message = Message {
            payload: PAYLOAD,
            ttl: Duration::from_secs(TTL_SECONDS),
            topic: Some(Topic::of(SESSION)),
            urgency: Urgency::High,
        };

        let built = request(
            &Client::new(),
            &Url::parse(endpoint).unwrap(),
            &message,
            VAPID_HEADER.to_owned(),
            Vec::new(),
        )
        .build()
        .unwrap();

        assert_eq!(built.headers().contains_key(TOPIC), named);
    }

    #[test_case(true, true, false, Alert::Permission, true ; "background_browser")]
    #[test_case(false, true, false, Alert::Finished, false ; "open_app")]
    #[test_case(false, false, false, Alert::Finished, true ; "closed_app")]
    #[test_case(false, true, true, Alert::Finished, true ; "follower_finish_with_socket")]
    #[test_case(false, true, true, Alert::Failed, true ; "follower_failure_with_socket")]
    #[test_case(false, true, true, Alert::Permission, false ; "follower_permission_with_socket")]
    #[test_case(false, true, false, Alert::Review, false ; "review_with_open_app")]
    #[test_case(false, false, false, Alert::Review, true ; "review_with_closed_app")]
    #[test_case(true, true, false, Alert::Review, true ; "review_to_background_browser")]
    fn registration_selects_alerts(
        browser: bool,
        socket: bool,
        follows: bool,
        alert: Alert,
        expected: bool,
    ) {
        let sent = json!({
            ENDPOINT_FIELD: ENDPOINT, P256DH_FIELD: URL_SAFE_NO_PAD.encode(point()),
            AUTH_FIELD: URL_SAFE_NO_PAD.encode(AUTH), KIND_FIELD: UNIFIED_PUSH,
            "browser": browser, LIVE_FIELD: LIVE_VERSION,
        });
        let registration: Registration = serde_json::from_value(sent).unwrap();
        assert_eq!(
            registration.receives_alert(socket, alert, || follows),
            expected
        );
        assert_eq!(registration.renders_live(), !browser);
    }

    #[test_case(None, false ; "older_app")]
    #[test_case(Some(0), false ; "no_live_schema")]
    #[test_case(Some(LIVE_VERSION), true ; "current_schema")]
    #[test_case(Some(LIVE_VERSION + 1), true ; "newer_app")]
    fn registration_names_the_live_schema_it_renders(live: Option<u32>, renders: bool) {
        let mut sent = json!({
            ENDPOINT_FIELD: ENDPOINT,
            P256DH_FIELD: URL_SAFE_NO_PAD.encode(point()),
            AUTH_FIELD: URL_SAFE_NO_PAD.encode(AUTH),
            KIND_FIELD: UNIFIED_PUSH,
        });
        if let Some(live) = live {
            sent[LIVE_FIELD] = json!(live);
        }

        let registration: Registration = serde_json::from_value(sent.clone()).unwrap();

        assert_eq!(registration.renders_live(), renders);
        assert_eq!(serde_json::to_value(&registration).unwrap(), sent);
    }

    #[test_case(URL_SAFE_NO_PAD.encode(point()), URL_SAFE_NO_PAD.encode(AUTH) ; "unpadded")]
    #[test_case(URL_SAFE.encode(point()), URL_SAFE.encode(AUTH) ; "padded")]
    fn push_subscription_accepts_base64url_keys(p256dh: String, auth: String) {
        let subscription = Subscription::new(ENDPOINT, &p256dh, &auth).unwrap();

        assert_eq!(subscription.p256dh.to_vec(), point());
        assert_eq!(subscription.auth, AUTH);
    }

    #[test_case(ENDPOINT, URL_SAFE_NO_PAD.encode(&point()[..COMPRESSED_POINT_BYTES]), URL_SAFE_NO_PAD.encode(AUTH), PushError::SubscriptionKey ; "compressed_point")]
    #[test_case(ENDPOINT, URL_SAFE_NO_PAD.encode([COMPRESSED_POINT_TAG; PUBLIC_KEY_BYTES]), URL_SAFE_NO_PAD.encode(AUTH), PushError::SubscriptionKey ; "not_uncompressed")]
    #[test_case(ENDPOINT, URL_SAFE_NO_PAD.encode(off_curve()), URL_SAFE_NO_PAD.encode(AUTH), PushError::SubscriptionKey ; "off_the_curve")]
    #[test_case(ENDPOINT, URL_SAFE_NO_PAD.encode(point()), URL_SAFE_NO_PAD.encode(&AUTH[..SHORT_AUTH_BYTES]), PushError::AuthSecret ; "short_auth")]
    #[test_case(ENDPOINT, URL_SAFE_NO_PAD.encode(point()), GARBLED.to_owned(), PushError::AuthSecret ; "garbled_auth")]
    #[test_case(PLAIN_ENDPOINT, URL_SAFE_NO_PAD.encode(point()), URL_SAFE_NO_PAD.encode(AUTH), PushError::NotHttps ; "plain_http")]
    #[test_case(CREDENTIALS_ENDPOINT, URL_SAFE_NO_PAD.encode(point()), URL_SAFE_NO_PAD.encode(AUTH), PushError::Credentials ; "credentials")]
    #[test_case(USER_ENDPOINT, URL_SAFE_NO_PAD.encode(point()), URL_SAFE_NO_PAD.encode(AUTH), PushError::Credentials ; "user_only")]
    fn push_subscription_refused(
        endpoint: &str,
        p256dh: String,
        auth: String,
        expected: PushError,
    ) {
        let refused = Subscription::new(endpoint, &p256dh, &auth);

        assert_eq!(refused.err().unwrap().to_string(), expected.to_string());
    }
}
