use std::io::ErrorKind;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime};

use async_io::Timer;
use async_trait::async_trait;
use caudra_proxy::ProxyRoute;
use caudra_proxy::client::{self, HttpClient, RequestTimeoutExt, Response};
use caudra_proxy::detail::{error_body, error_detail};
use futures_lite::{future, io::AsyncReadExt};
use http::{HeaderMap, HeaderName, HeaderValue, Request, StatusCode, Uri, header};
use jiff::fmt::rfc2822::DateTimeParser;
use serde::Deserialize;
use url::Url;

use crate::engine::{
    Billed, Capabilities, Deadlines, DecisionEngine, DecisionError, Meter, ReplyLatency, Unmetered,
    check_deadline,
};
use crate::question_set::bounded_json;
use crate::wire::{
    DecisionRequest, DecisionResponse, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES, TEXT_ONLY, Usage,
};
use crate::{gemini, openai};

const MAX_RETRIES: u32 = 2;
const BACKOFF_INITIAL: Duration = Duration::from_millis(500);
const BACKOFF_MAX: Duration = Duration::from_secs(5);
const BACKOFF_MULTIPLIER: u32 = 2;
const BACKOFF_JITTER: f64 = 0.25;
const RETRY_AFTER_MS: &str = "retry-after-ms";
const MILLIS_PER_SECOND: f64 = 1_000.0;
static HTTP_DATE: DateTimeParser = DateTimeParser::new();
const GOOGLE_API_KEY: HeaderName = HeaderName::from_static("x-goog-api-key");
const BEARER: &str = "Bearer ";

pub struct HttpDecisionClient {
    client: HttpClient,
    endpoint: Uri,
    credential: Option<(HeaderName, HeaderValue)>,
    headers: HeaderMap,
    protocol: Protocol,
    images: bool,
    in_flight: AtomicU32,
}

/// One request counted in flight until it drops.
struct InFlight<'a>(&'a AtomicU32);

impl<'a> InFlight<'a> {
    /// The guard and the requests in flight with it, itself included.
    fn enter(counter: &'a AtomicU32) -> (Self, u32) {
        let count = counter.fetch_add(1, Ordering::AcqRel).saturating_add(1);
        (Self(counter), count)
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

enum Protocol {
    TypeSafe,
    OpenAi,
    Gemini,
}

impl Protocol {
    const fn takes_images(&self) -> bool {
        matches!(self, Self::OpenAi | Self::Gemini)
    }

    /// Google takes its key in `x-goog-api-key`; the others take a bearer token.
    fn credential(&self, key: &str) -> Result<(HeaderName, HeaderValue), DecisionError> {
        if key.trim().is_empty() {
            return Err(DecisionError::Rejected("credential must not be empty"));
        }
        let (name, value) = match self {
            Self::TypeSafe | Self::OpenAi => (header::AUTHORIZATION, format!("{BEARER}{key}")),
            Self::Gemini => (GOOGLE_API_KEY, key.to_owned()),
        };
        let mut value = HeaderValue::from_str(&value)
            .map_err(|_| DecisionError::Rejected("credential is not a valid HTTP header"))?;
        value.set_sensitive(true);
        Ok((name, value))
    }
}

impl HttpDecisionClient {
    pub fn new(
        endpoint: &str,
        api_key: Option<&str>,
        proxy: &ProxyRoute,
    ) -> Result<Self, DecisionError> {
        Self::with_protocol(endpoint, api_key, proxy, Protocol::TypeSafe)
    }

    pub fn openai(
        endpoint: &str,
        api_key: Option<&str>,
        proxy: &ProxyRoute,
    ) -> Result<Self, DecisionError> {
        Self::with_protocol(endpoint, api_key, proxy, Protocol::OpenAi)
    }

    pub fn gemini(
        endpoint: &str,
        api_key: Option<&str>,
        proxy: &ProxyRoute,
    ) -> Result<Self, DecisionError> {
        Self::with_protocol(endpoint, api_key, proxy, Protocol::Gemini)
    }

    fn with_protocol(
        endpoint: &str,
        api_key: Option<&str>,
        proxy: &ProxyRoute,
        protocol: Protocol,
    ) -> Result<Self, DecisionError> {
        let url = Url::parse(endpoint).map_err(|_| {
            DecisionError::Rejected("endpoint must be an absolute HTTP or HTTPS URL")
        })?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(DecisionError::Rejected(
                "endpoint must use HTTP or HTTPS without userinfo or a fragment",
            ));
        }
        let endpoint = url
            .as_str()
            .parse()
            .map_err(|_| DecisionError::Rejected("endpoint is not a valid HTTP URI"))?;
        let credential = api_key.map(|key| protocol.credential(key)).transpose()?;
        let client = client::builder(proxy)
            .map_err(|_| DecisionError::Unreachable)
            .and_then(|builder| {
                HttpClient::build(builder).map_err(|_| DecisionError::Unreachable)
            })?;
        Ok(Self {
            client,
            endpoint,
            credential,
            headers: HeaderMap::new(),
            images: protocol.takes_images(),
            protocol,
            in_flight: AtomicU32::new(0),
        })
    }

    /// Sends images only when `images` allows it and the protocol takes them.
    #[must_use]
    pub fn with_images(mut self, images: bool) -> Self {
        self.images = images && self.protocol.takes_images();
        self
    }

    /// Sends `headers` with every request, as a gateway such as Copilot
    /// expects them beside its credential.
    #[must_use]
    pub fn with_headers(mut self, headers: HeaderMap) -> Self {
        self.headers = headers;
        self
    }

    /// Reads a reply until `deadlines.linger` and meters it before checking
    /// it, but never starts an attempt after `deadlines.answer`, so a caller
    /// that stopped waiting pays for nothing new.
    async fn send(
        &self,
        request: &DecisionRequest,
        deadlines: &Deadlines,
        meter: &dyn Meter,
    ) -> Result<DecisionResponse, DecisionError> {
        let deadline = deadlines.answer;
        let body = match self.protocol {
            Protocol::TypeSafe => bounded_json(request, MAX_REQUEST_BYTES)?,
            Protocol::OpenAi => openai::encode(request)?,
            Protocol::Gemini => gemini::encode(request)?,
        };
        let mut retries = 0;
        loop {
            check_deadline(deadline)?;
            if deadlines.is_abandoned() {
                return Err(DecisionError::Timeout);
            }
            let mut builder = Request::post(self.endpoint.clone())
                .timeout(deadlines.linger.saturating_duration_since(Instant::now()))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "application/json");
            for (name, value) in &self.headers {
                builder = builder.header(name, value);
            }
            if let Some((name, value)) = &self.credential {
                builder = builder.header(name, value);
            }
            let http_request = builder
                .body(body.clone())
                .map_err(|_| DecisionError::Rejected("request cannot be constructed"))?;
            let (attempt, in_flight) = InFlight::enter(&self.in_flight);
            let sent = Instant::now();
            let response = self.client.send(http_request).await.map_err(|error| {
                if error.is_timeout() {
                    DecisionError::Timeout
                } else {
                    DecisionError::Unreachable
                }
            })?;
            let head = sent.elapsed();
            let status = response.status();
            if !status.is_success() {
                let asked = server_delay(response.headers(), SystemTime::now());
                let failure = |body: Option<Vec<u8>>| DecisionError::Http {
                    status: status.as_u16(),
                    retry_after: asked.flatten(),
                    detail: body.and_then(|body| error_detail(&body, &self.secrets())),
                };
                if matches!(self.protocol, Protocol::Gemini) && status == StatusCode::BAD_REQUEST {
                    let body = failed_body(response, deadline).await;
                    if body.as_deref().is_some_and(gemini::is_refusal) {
                        return Err(DecisionError::Refused);
                    }
                    return Err(failure(body));
                }
                if retries == MAX_RETRIES || !is_retryable(status) {
                    return Err(failure(failed_body(response, deadline).await));
                }
                let retry_at = retry_delay(asked, retries, fastrand::f64())
                    .and_then(|delay| Instant::now().checked_add(delay))
                    .filter(|at| *at < deadline)
                    .ok_or_else(|| failure(None))?;
                drop(response);
                drop(attempt);
                Timer::at(retry_at).await;
                retries += 1;
                continue;
            }
            let bytes = read_body(response, deadline).await?;
            let latency = ReplyLatency {
                head,
                done: sent.elapsed(),
                in_flight,
            };
            if let Some((model, usage)) = self.billed(&bytes, request) {
                meter.billed(Billed {
                    model,
                    usage,
                    latency,
                });
            }
            check_deadline(deadline)?;
            let response = match self.protocol {
                Protocol::TypeSafe => serde_json::from_slice(&bytes).map_err(|_| {
                    DecisionError::Invalid("response does not match the decision JSON schema")
                })?,
                Protocol::OpenAi => openai::decode(&bytes, request)?,
                Protocol::Gemini => gemini::decode(&bytes, request)?,
            };
            response.validate_for(request)?;
            check_deadline(deadline)?;
            return Ok(response);
        }
    }

    /// What a server's message never repeats: the credential header's value
    /// and the key in it.
    fn secrets(&self) -> Vec<&str> {
        self.credential
            .iter()
            .filter_map(|(_, value)| value.to_str().ok())
            .flat_map(|value| [Some(value), value.strip_prefix(BEARER)])
            .flatten()
            .collect()
    }

    /// Only the model and usage of a reply, whatever its answers say.
    fn billed(&self, bytes: &[u8], request: &DecisionRequest) -> Option<(String, Usage)> {
        match self.protocol {
            Protocol::TypeSafe => serde_json::from_slice::<BilledReply>(bytes)
                .ok()
                .map(|reply| (reply.model, reply.usage)),
            Protocol::OpenAi => openai::billed(bytes),
            Protocol::Gemini => gemini::billed(bytes, &request.model),
        }
    }
}

/// A failed response's body for its message, none once `deadline` passes.
async fn failed_body(response: Response, deadline: Instant) -> Option<Vec<u8>> {
    future::or(error_body(response), async {
        Timer::at(deadline).await;
        None
    })
    .await
}

async fn read_body(response: Response, deadline: Instant) -> Result<Vec<u8>, DecisionError> {
    if response
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(DecisionError::Invalid("response exceeds the byte limit"));
    }
    let mut bytes = Vec::new();
    response
        .into_body()
        .take(MAX_RESPONSE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| {
            if error.kind() == ErrorKind::TimedOut || Instant::now() >= deadline {
                DecisionError::Timeout
            } else {
                DecisionError::Unreachable
            }
        })?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(DecisionError::Invalid("response exceeds the byte limit"));
    }
    Ok(bytes)
}

#[derive(Deserialize)]
struct BilledReply {
    model: String,
    usage: Usage,
}

fn is_retryable(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
    ) || status.is_server_error()
}

/// Server retry headers win over backoff. One that cannot be read ends the
/// retries rather than risk retrying sooner than the server asked.
fn retry_delay(asked: Option<Option<Duration>>, retries: u32, jitter: f64) -> Option<Duration> {
    asked.unwrap_or_else(|| Some(backoff(retries, jitter)))
}

/// The wait the server's retry headers ask for: `None` without one, and
/// `Some(None)` for one that cannot be read.
fn server_delay(headers: &HeaderMap, now: SystemTime) -> Option<Option<Duration>> {
    if let Some(value) = headers.get(RETRY_AFTER_MS) {
        let millis = value
            .to_str()
            .ok()
            .and_then(|value| value.trim().parse::<f64>().ok());
        return Some(
            millis.and_then(|millis| Duration::try_from_secs_f64(millis / MILLIS_PER_SECOND).ok()),
        );
    }
    let value = headers.get(header::RETRY_AFTER)?;
    Some(
        value
            .to_str()
            .ok()
            .map(str::trim)
            .and_then(|value| match value.parse() {
                Ok(seconds) => Duration::try_from_secs_f64(seconds).ok(),
                Err(_) => {
                    let retry_at =
                        SystemTime::try_from(HTTP_DATE.parse_timestamp(value).ok()?).ok()?;
                    Some(retry_at.duration_since(now).unwrap_or_default())
                }
            }),
    )
}

fn backoff(retries: u32, jitter: f64) -> Duration {
    BACKOFF_INITIAL
        .saturating_mul(BACKOFF_MULTIPLIER.saturating_pow(retries))
        .min(BACKOFF_MAX)
        .mul_f64(1.0 - BACKOFF_JITTER * jitter)
}

#[async_trait]
impl DecisionEngine for HttpDecisionClient {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            images: self.images,
        }
    }

    async fn decide(
        &self,
        request: &DecisionRequest,
        deadline: Instant,
    ) -> Result<DecisionResponse, DecisionError> {
        self.decide_metered(request, Deadlines::at(deadline), &Unmetered)
            .await
    }

    async fn decide_metered(
        &self,
        request: &DecisionRequest,
        deadlines: Deadlines,
        meter: &dyn Meter,
    ) -> Result<DecisionResponse, DecisionError> {
        check_deadline(deadlines.answer)?;
        request.validate()?;
        if !self.images && !request.images.is_empty() {
            return Err(DecisionError::Rejected(TEXT_ONLY));
        }
        future::race(self.send(request, &deadlines, meter), async {
            Timer::at(deadlines.linger).await;
            Err(DecisionError::Timeout)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::process::Command;
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant, UNIX_EPOCH};

    use async_io::{Async, Timer};
    use caudra_proxy::ProxyRoute;
    use futures_lite::future;
    use http::{HeaderMap, HeaderName, HeaderValue};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        BACKOFF_INITIAL, BACKOFF_MAX, HttpDecisionClient, RETRY_AFTER_MS, backoff, retry_delay,
        server_delay,
    };
    use crate::engine::{
        Billed, CachedDecisionEngine, Capabilities, Deadlines, DecisionEngine, DecisionError, Meter,
    };
    use crate::gemini::tests as gemini_fixture;
    use crate::openai::{INVALID_NAMES, tests as openai_fixture};
    use crate::wire::{
        DecisionRequest, DecisionResponse, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES, TEXT_ONLY,
        tests::{IMAGE_BASE64, PAGE, image, request, response},
    };

    type Build = fn(&str, Option<&str>, &ProxyRoute) -> Result<HttpDecisionClient, DecisionError>;

    const TEST_TIMEOUT: Duration = Duration::from_secs(5);
    const LOCAL_ENDPOINT: &str = "http://127.0.0.1:9/v1/decisions";
    const STREAM_DEADLINE: Duration = Duration::from_millis(200);
    const TEST_TOKEN: &str = "test-bearer-not-a-secret";
    const STATUS_OK: u16 = 200;
    const STATUS_REDIRECT: u16 = 307;
    const STATUS_UNAUTHORIZED: u16 = 401;
    const STATUS_UNAVAILABLE: u16 = 503;
    const STATUS_TOO_MANY: u16 = 429;
    const BACKOFF_MS: u64 = 500;
    const RETRY_NOW: &str = "Retry-After: 0\r\n";
    const NOW_UNIX_SECS: u64 = 1_445_412_477;
    const LATER_HTTP_DATE: &str = "Wed, 21 Oct 2015 07:28:00 GMT";
    const EARLIER_HTTP_DATE: &str = "Wed, 21 Oct 2015 07:27:00 GMT";
    const DIRECT_REQUEST_TEST: &str = "client::tests::sends_full_endpoint_bearer_and_wire_body";
    const OPENAI_DIRECT_REQUEST_TEST: &str =
        "client::tests::sends_openai_full_endpoint_bearer_and_text_fixture";
    const GEMINI_DIRECT_REQUEST_TEST: &str =
        "client::tests::sends_gemini_key_header_and_positional_fixture";
    const STATUS_BAD_REQUEST: u16 = 400;
    const SAFETY_MESSAGE: &str = "Request blocked due to safety violations.";
    const SAFETY_BLOCK: &str =
        r#"{"error":{"code":"safety","message":"Request blocked due to safety violations."}}"#;
    const IMAGES_MESSAGE: &str = "images are not supported";
    const UNREADABLE_BODY: &str = "not json";
    const IGNORED_BODY: &str = "ignored";
    const REDACTED: &str = "[redacted]";
    const EDITOR: HeaderName = HeaderName::from_static("editor-version");
    const EDITOR_VALUE: &str = "Caudra/test";

    struct Server {
        endpoint: String,
        requests: Arc<Mutex<Vec<String>>>,
        task: JoinHandle<()>,
    }

    fn read_request(stream: &mut TcpStream) -> String {
        stream.set_read_timeout(Some(TEST_TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(TEST_TIMEOUT)).unwrap();
        let mut reader = BufReader::new(stream);
        let mut headers = String::new();
        let mut length = 0;
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap();
            }
            headers.push_str(&line);
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        headers.push_str(&String::from_utf8(body).unwrap());
        headers
    }

    fn server(responses: Vec<String>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/v1/systemone", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let task = thread::spawn(move || {
            for response in responses {
                let mut stream = accept(&listener);
                recorded.lock().unwrap().push(read_request(&mut stream));
                let _ = stream.write_all(response.as_bytes());
            }
        });
        Server {
            endpoint,
            requests,
            task,
        }
    }

    fn accept(listener: &TcpListener) -> TcpStream {
        let listener = Async::new(listener.try_clone().unwrap()).unwrap();
        let (stream, _) = future::block_on(future::race(listener.accept(), async {
            Timer::after(TEST_TIMEOUT).await;
            Err(io::Error::other("test server did not receive a connection"))
        }))
        .unwrap();
        let stream = stream.into_inner().unwrap();
        stream.set_nonblocking(false).unwrap();
        stream
    }

    fn http_response(status: u16, body: &str, headers: &str) -> String {
        format!(
            "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
            body.len()
        )
    }

    fn success() -> String {
        http_response(STATUS_OK, &serde_json::to_string(&response()).unwrap(), "")
    }

    fn client(endpoint: &str) -> HttpDecisionClient {
        HttpDecisionClient::new(endpoint, Some(TEST_TOKEN), &ProxyRoute::direct()).unwrap()
    }

    fn client_for(endpoint: &str, openai: bool) -> HttpDecisionClient {
        if openai {
            HttpDecisionClient::openai(endpoint, Some(TEST_TOKEN), &ProxyRoute::direct()).unwrap()
        } else {
            client(endpoint)
        }
    }

    fn gemini_client(endpoint: &str) -> HttpDecisionClient {
        HttpDecisionClient::gemini(endpoint, Some(TEST_TOKEN), &ProxyRoute::direct()).unwrap()
    }

    fn gemini_decide(
        replies: Vec<String>,
    ) -> (Result<DecisionResponse, DecisionError>, Vec<String>) {
        let server = server(replies);
        let result = future::block_on(
            gemini_client(&server.endpoint)
                .decide(&gemini_fixture::request(), Instant::now() + TEST_TIMEOUT),
        );
        server.task.join().unwrap();
        let requests = server.requests.lock().unwrap().clone();
        (result, requests)
    }

    #[test_case(DIRECT_REQUEST_TEST; "typesafe")]
    #[test_case(OPENAI_DIRECT_REQUEST_TEST; "openai")]
    #[test_case(GEMINI_DIRECT_REQUEST_TEST; "gemini")]
    fn ambient_proxies_cannot_redirect_decision_requests(test: &str) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let mut command = Command::new(env::current_exe().unwrap());
        command.args(["--exact", test, "--nocapture"]);
        for name in [
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
        ] {
            command.env(name, &proxy);
        }
        command.env("no_proxy", "").env("NO_PROXY", "");
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        listener.set_nonblocking(true).unwrap();
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock)
        );
    }

    #[test]
    fn sends_full_endpoint_bearer_and_wire_body() {
        let server = server(vec![success()]);
        let result = future::block_on(
            client(&server.endpoint).decide(&request(), Instant::now() + TEST_TIMEOUT),
        );
        server.task.join().unwrap();
        assert_eq!(result.unwrap(), response());
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let sent = &requests[0];
        assert!(sent.starts_with("POST /v1/systemone HTTP/1.1"));
        assert!(
            sent.to_ascii_lowercase()
                .contains(&format!("authorization: bearer {TEST_TOKEN}"))
        );
        assert!(sent.contains(&serde_json::to_string(&request()).unwrap()));
    }

    #[test]
    fn sends_openai_full_endpoint_bearer_and_text_fixture() {
        let server = server(vec![http_response(
            STATUS_OK,
            &openai_fixture::response().to_string(),
            "",
        )]);
        let endpoint = server
            .endpoint
            .replace("/v1/systemone", "/v1/decisions?version=test");
        let result = future::block_on(
            client_for(&endpoint, true)
                .decide(&openai_fixture::request(), Instant::now() + TEST_TIMEOUT),
        );
        server.task.join().unwrap();
        assert_eq!(result.unwrap(), openai_fixture::normalized());
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let sent = &requests[0];
        assert!(sent.starts_with("POST /v1/decisions?version=test HTTP/1.1"));
        assert!(
            sent.to_ascii_lowercase()
                .contains(&format!("authorization: bearer {TEST_TOKEN}"))
        );
        let body: Value = serde_json::from_str(sent.rsplit_once("\r\n").unwrap().1).unwrap();
        assert_eq!(body, openai_fixture::encoded());
    }

    #[test]
    fn sends_gemini_key_header_and_positional_fixture() {
        let (result, requests) = gemini_decide(vec![http_response(
            STATUS_OK,
            &gemini_fixture::response().to_string(),
            "",
        )]);
        assert_eq!(result.unwrap(), gemini_fixture::normalized());
        assert_eq!(requests.len(), 1);
        let sent = requests[0].to_ascii_lowercase();
        assert!(sent.contains(&format!("x-goog-api-key: {TEST_TOKEN}")));
        assert!(!sent.contains("authorization:"));
        let body: Value = serde_json::from_str(requests[0].rsplit_once("\r\n").unwrap().1).unwrap();
        assert_eq!(body, gemini_fixture::encoded());
    }

    #[test_case(SAFETY_BLOCK, DecisionError::Refused; "safety_block")]
    #[test_case(r#"{"error":{"code":400,"status":"INVALID_ARGUMENT"}}"#, DecisionError::Http { status: STATUS_BAD_REQUEST, retry_after: Some(Duration::ZERO), detail: None }; "invalid_argument")]
    #[test_case(UNREADABLE_BODY, DecisionError::Http { status: STATUS_BAD_REQUEST, retry_after: Some(Duration::ZERO), detail: Some(UNREADABLE_BODY.into()) }; "unreadable")]
    fn gemini_bad_request_is_a_refusal_only_when_blocked(body: &str, expected: DecisionError) {
        let (result, requests) =
            gemini_decide(vec![http_response(STATUS_BAD_REQUEST, body, RETRY_NOW)]);
        assert_eq!(result, Err(expected));
        assert_eq!(requests.len(), 1);
    }

    #[test]
    fn a_safety_block_from_another_protocol_stays_an_http_failure() {
        let server = server(vec![http_response(STATUS_BAD_REQUEST, SAFETY_BLOCK, "")]);
        let result = future::block_on(
            client_for(&server.endpoint, true)
                .decide(&openai_fixture::request(), Instant::now() + TEST_TIMEOUT),
        );
        server.task.join().unwrap();
        assert_eq!(
            result,
            Err(DecisionError::Http {
                status: STATUS_BAD_REQUEST,
                retry_after: None,
                detail: Some(SAFETY_MESSAGE.into()),
            })
        );
    }

    #[test_case(429; "rate_limit")]
    #[test_case(503; "unavailable")]
    fn gemini_retries_with_the_same_encoded_request(status: u16) {
        let (result, requests) = gemini_decide(vec![
            http_response(status, "ignored", RETRY_NOW),
            http_response(STATUS_OK, &gemini_fixture::response().to_string(), ""),
        ]);
        assert_eq!(result.unwrap(), gemini_fixture::normalized());
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0], requests[1]);
    }

    #[test_case(408; "request_timeout")]
    #[test_case(429; "rate_limit")]
    #[test_case(500; "internal_error")]
    #[test_case(503; "unavailable")]
    #[test_case(529; "overloaded")]
    fn openai_retries_with_the_same_encoded_request(status: u16) {
        let server = server(vec![
            http_response(status, "ignored", RETRY_NOW),
            http_response(STATUS_OK, &openai_fixture::response().to_string(), ""),
        ]);
        let result = future::block_on(
            client_for(&server.endpoint, true)
                .decide(&openai_fixture::request(), Instant::now() + TEST_TIMEOUT),
        );
        server.task.join().unwrap();
        assert_eq!(result.unwrap(), openai_fixture::normalized());
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0], requests[1]);
    }

    #[test]
    fn extra_headers_go_with_every_attempt() {
        let server = server(vec![
            http_response(STATUS_UNAVAILABLE, IGNORED_BODY, RETRY_NOW),
            http_response(STATUS_OK, &openai_fixture::response().to_string(), ""),
        ]);
        let headers = HeaderMap::from_iter([(EDITOR, HeaderValue::from_static(EDITOR_VALUE))]);
        let result = future::block_on(
            client_for(&server.endpoint, true)
                .with_headers(headers)
                .decide(&openai_fixture::request(), Instant::now() + TEST_TIMEOUT),
        );
        server.task.join().unwrap();
        assert_eq!(result.unwrap(), openai_fixture::normalized());
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let sent = format!("{EDITOR}: {EDITOR_VALUE}");
        assert!(
            requests.iter().all(|request| request.contains(&sent)),
            "{requests:?}"
        );
    }

    #[test_case(400, 1; "bad_request")]
    #[test_case(401, 1; "unauthorized")]
    #[test_case(404, 1; "not_found")]
    #[test_case(422, 1; "unprocessable")]
    #[test_case(503, 3; "retry_limit")]
    fn openai_http_failures_respect_retry_limits(status: u16, attempts: usize) {
        let server = server(vec![http_response(status, TEST_TOKEN, RETRY_NOW); attempts]);
        let result = future::block_on(
            client_for(&server.endpoint, true)
                .decide(&openai_fixture::request(), Instant::now() + TEST_TIMEOUT),
        );
        server.task.join().unwrap();
        assert_eq!(
            result,
            Err(DecisionError::Http {
                status,
                retry_after: Some(Duration::ZERO),
                detail: Some(REDACTED.into()),
            })
        );
        assert_eq!(server.requests.lock().unwrap().len(), attempts);
    }

    #[test]
    fn openai_cache_hit_is_only_local_and_usage_is_preserved() {
        let server = server(vec![http_response(
            STATUS_OK,
            &openai_fixture::response().to_string(),
            "",
        )]);
        let engine = CachedDecisionEngine::new(client_for(&server.endpoint, true), 1);
        let first = future::block_on(
            engine.decide(&openai_fixture::request(), Instant::now() + TEST_TIMEOUT),
        )
        .unwrap();
        assert_eq!(first, openai_fixture::normalized());
        let second = future::block_on(
            engine.decide(&openai_fixture::request(), Instant::now() + TEST_TIMEOUT),
        )
        .unwrap();
        let mut expected = first;
        expected.cache_hit = true;
        assert_eq!(second, expected);
        server.task.join().unwrap();
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    }

    #[test_case("/questions/queue/criteria"; "choice_option_order")]
    #[test_case("/questions/damaged/instructions"; "instruction_order")]
    #[test_case("/questions/damaged/criteria"; "predicate_criteria_order")]
    #[test_case("/state"; "state_order")]
    #[test_case("/state/metadata"; "nested_state_order")]
    fn cache_distinguishes_request_object_order(pointer: &str) {
        let first = openai_fixture::request();
        let mut reordered = serde_json::to_value(&first).unwrap();
        let map = reordered
            .pointer_mut(pointer)
            .unwrap()
            .as_object_mut()
            .unwrap();
        *map = map
            .iter()
            .rev()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let second: DecisionRequest = serde_json::from_value(reordered).unwrap();
        let server = server(vec![
            http_response(
                STATUS_OK,
                &openai_fixture::response().to_string(),
                ""
            );
            2
        ]);
        let engine = CachedDecisionEngine::new(client_for(&server.endpoint, true), 2);
        for request in [&first, &second] {
            let result =
                future::block_on(engine.decide(request, Instant::now() + TEST_TIMEOUT)).unwrap();
            assert!(!result.cache_hit);
            let cached =
                future::block_on(engine.decide(request, Instant::now() + TEST_TIMEOUT)).unwrap();
            assert!(cached.cache_hit);
            assert_eq!(cached.answers, result.answers);
            assert_eq!(cached.usage, result.usage);
        }
        server.task.join().unwrap();
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_ne!(requests[0], requests[1]);
    }

    #[test_case(false; "refusal")]
    #[test_case(true; "invalid_response")]
    fn openai_failures_are_not_retried_or_cached(invalid: bool) {
        let mut response = openai_fixture::response();
        if invalid {
            response["answers"][0]["probability"] = json!(-1);
        } else {
            response["answers"][0] = json!({"type": "refusal", "name": "damaged"});
        }
        let server = server(vec![http_response(STATUS_OK, &response.to_string(), ""); 2]);
        let engine = CachedDecisionEngine::new(client_for(&server.endpoint, true), 1);
        for _ in 0..2 {
            let result = future::block_on(
                engine.decide(&openai_fixture::request(), Instant::now() + TEST_TIMEOUT),
            );
            if invalid {
                assert!(matches!(result, Err(DecisionError::Invalid(_))));
            } else {
                assert_eq!(result, Err(DecisionError::Refused));
            }
        }
        server.task.join().unwrap();
        assert_eq!(server.requests.lock().unwrap().len(), 2);
    }

    #[test_case(false; "singleton_choice")]
    #[test_case(true; "oversized_rendered_request")]
    fn rejects_openai_request_before_connecting(oversized: bool) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/v1/decisions", listener.local_addr().unwrap());
        let mut request = openai_fixture::request();
        if oversized {
            request.questions.get_mut("damaged").unwrap().instructions =
                json!(["\\".repeat(MAX_REQUEST_BYTES / 3)]);
        } else {
            request.questions.get_mut("queue").unwrap().criteria = Some(json!({"only": null}));
        }
        request.validate().unwrap();
        let result = future::block_on(
            client_for(&endpoint, true).decide(&request, Instant::now() + TEST_TIMEOUT),
        );
        assert!(matches!(result, Err(DecisionError::Rejected(_))));
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock)
        );
    }

    #[test_case(HttpDecisionClient::new, true, false; "typesafe")]
    #[test_case(HttpDecisionClient::openai, true, true; "openai")]
    #[test_case(HttpDecisionClient::openai, false, false; "openai_switched_off")]
    #[test_case(HttpDecisionClient::gemini, true, true; "gemini")]
    #[test_case(HttpDecisionClient::gemini, false, false; "gemini_switched_off")]
    fn capabilities_follow_the_protocol_and_the_switch(build: Build, switch: bool, images: bool) {
        let client = build(LOCAL_ENDPOINT, None, &ProxyRoute::direct())
            .unwrap()
            .with_images(switch);
        assert_eq!(client.capabilities(), Capabilities { images });
    }

    #[test_case(HttpDecisionClient::new, true; "typesafe")]
    #[test_case(HttpDecisionClient::openai, false; "openai_switched_off")]
    fn a_text_only_client_refuses_images_before_connecting(build: Build, switch: bool) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/v1/decisions", listener.local_addr().unwrap());
        let client = build(&endpoint, Some(TEST_TOKEN), &ProxyRoute::direct())
            .unwrap()
            .with_images(switch);
        let mut request = request();
        request.images = vec![image(PAGE)];
        let result = future::block_on(client.decide(&request, Instant::now() + TEST_TIMEOUT));
        assert_eq!(result, Err(DecisionError::Rejected(TEXT_ONLY)));
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock)
        );
    }

    #[test_case(true; "openai")]
    #[test_case(false; "gemini")]
    fn an_endpoint_refusing_images_answers_bad_request(openai: bool) {
        let server = server(vec![http_response(
            STATUS_BAD_REQUEST,
            &json!({"error": {"message": IMAGES_MESSAGE}}).to_string(),
            "",
        )]);
        let (client, mut request) = if openai {
            (
                client_for(&server.endpoint, true),
                openai_fixture::request(),
            )
        } else {
            (gemini_client(&server.endpoint), gemini_fixture::request())
        };
        request.images = vec![image(PAGE)];
        let result = future::block_on(client.decide(&request, Instant::now() + TEST_TIMEOUT));
        server.task.join().unwrap();
        assert!(server.requests.lock().unwrap()[0].contains(IMAGE_BASE64));
        assert_eq!(
            result,
            Err(DecisionError::Http {
                status: STATUS_BAD_REQUEST,
                retry_after: None,
                detail: Some(IMAGES_MESSAGE.into()),
            })
        );
    }

    fn decide_with(replies: Vec<String>) -> (Result<DecisionResponse, DecisionError>, usize) {
        let server = server(replies);
        let result = future::block_on(
            client(&server.endpoint).decide(&request(), Instant::now() + TEST_TIMEOUT),
        );
        server.task.join().unwrap();
        let attempts = server.requests.lock().unwrap().len();
        (result, attempts)
    }

    #[test_case(408; "request_timeout")]
    #[test_case(429; "rate_limited")]
    #[test_case(500; "internal_error")]
    #[test_case(503; "unavailable")]
    #[test_case(529; "overloaded")]
    fn retries_sdk_statuses(status: u16) {
        let (result, attempts) =
            decide_with(vec![http_response(status, "ignored", RETRY_NOW), success()]);
        assert_eq!(result, Ok(response()));
        assert_eq!(attempts, 2);
    }

    #[test_case(400; "bad_request")]
    #[test_case(401; "unauthorized")]
    #[test_case(404; "not_found")]
    #[test_case(422; "unprocessable")]
    fn client_errors_are_not_retried(status: u16) {
        let (result, attempts) = decide_with(vec![http_response(status, "", RETRY_NOW)]);
        assert_eq!(
            result,
            Err(DecisionError::Http {
                status,
                retry_after: Some(Duration::ZERO),
                detail: None,
            })
        );
        assert_eq!(attempts, 1);
    }

    #[test]
    fn stops_after_two_retries() {
        let unavailable = http_response(STATUS_UNAVAILABLE, IGNORED_BODY, RETRY_NOW);
        let (result, attempts) = decide_with(vec![unavailable; 3]);
        assert_eq!(
            result,
            Err(DecisionError::Http {
                status: STATUS_UNAVAILABLE,
                retry_after: Some(Duration::ZERO),
                detail: Some(IGNORED_BODY.into()),
            })
        );
        assert_eq!(attempts, 3);
    }

    #[test_case("Retry-After: 3600\r\n", Some(Duration::from_secs(3600)); "beyond_deadline")]
    #[test_case("Retry-After: soon\r\n", None; "unreadable_delay")]
    fn retry_the_server_does_not_allow_returns_its_status_and_delay(
        headers: &str,
        retry_after: Option<Duration>,
    ) {
        let (result, attempts) = decide_with(vec![http_response(STATUS_UNAVAILABLE, "", headers)]);
        assert_eq!(
            result,
            Err(DecisionError::Http {
                status: STATUS_UNAVAILABLE,
                retry_after,
                detail: None,
            })
        );
        assert_eq!(attempts, 1);
    }

    #[test]
    fn retry_after_ms_takes_precedence() {
        let throttled = http_response(
            STATUS_UNAVAILABLE,
            "",
            "retry-after-ms: 0\r\nRetry-After: 3600\r\n",
        );
        let (result, attempts) = decide_with(vec![throttled, success()]);
        assert_eq!(result, Ok(response()));
        assert_eq!(attempts, 2);
    }

    #[test_case(&[], Some(BACKOFF_INITIAL); "backoff_without_headers")]
    #[test_case(&[("retry-after-ms", "250")], Some(Duration::from_millis(250)); "milliseconds")]
    #[test_case(&[("retry-after-ms", "1.5")], Some(Duration::from_micros(1_500)); "fractional_milliseconds")]
    #[test_case(&[("retry-after-ms", "-1")], None; "negative_milliseconds")]
    #[test_case(&[("retry-after-ms", "0"), ("retry-after", "3600")], Some(Duration::ZERO); "milliseconds_first")]
    #[test_case(&[("retry-after", "2")], Some(Duration::from_secs(2)); "seconds")]
    #[test_case(&[("retry-after", "0.25")], Some(Duration::from_millis(250)); "decimal_seconds")]
    #[test_case(&[("retry-after", LATER_HTTP_DATE)], Some(Duration::from_secs(3)); "future_http_date")]
    #[test_case(&[("retry-after", EARLIER_HTTP_DATE)], Some(Duration::ZERO); "past_http_date")]
    #[test_case(&[("retry-after", "soon")], None; "unreadable")]
    fn retry_delay_honors_server_headers(pairs: &[(&str, &str)], expected: Option<Duration>) {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        let now = UNIX_EPOCH + Duration::from_secs(NOW_UNIX_SECS);
        assert_eq!(retry_delay(server_delay(&headers, now), 0, 0.0), expected);
    }

    #[test_case(0, 0.0, Duration::from_millis(500); "initial")]
    #[test_case(1, 0.0, Duration::from_secs(1); "doubled")]
    #[test_case(2, 0.0, Duration::from_secs(2); "doubled_twice")]
    #[test_case(4, 0.0, BACKOFF_MAX; "capped")]
    #[test_case(0, 0.5, Duration::from_micros(437_500); "half_jitter")]
    #[test_case(1, 1.0, Duration::from_millis(750); "full_jitter")]
    fn backoff_doubles_to_its_cap_less_jitter(retries: u32, jitter: f64, expected: Duration) {
        assert_eq!(backoff(retries, jitter), expected);
    }

    #[test_case(false; "typesafe")]
    #[test_case(true; "openai")]
    fn does_not_follow_redirects_with_credentials(openai: bool) {
        let target = TcpListener::bind("127.0.0.1:0").unwrap();
        target.set_nonblocking(true).unwrap();
        let location = format!(
            "Location: http://{}/stolen\r\n",
            target.local_addr().unwrap()
        );
        let server = server(vec![http_response(STATUS_REDIRECT, "", &location)]);
        let result = future::block_on(
            client_for(&server.endpoint, openai).decide(&request(), Instant::now() + TEST_TIMEOUT),
        );
        server.task.join().unwrap();
        assert_eq!(
            result,
            Err(DecisionError::Http {
                status: STATUS_REDIRECT,
                retry_after: None,
                detail: None,
            })
        );
        assert!(target.accept().is_err());
    }

    #[test]
    fn http_errors_never_repeat_the_key_a_body_echoes() {
        let server = server(vec![http_response(STATUS_UNAUTHORIZED, TEST_TOKEN, "")]);
        let error = future::block_on(
            client(&server.endpoint).decide(&request(), Instant::now() + TEST_TIMEOUT),
        )
        .unwrap_err();
        server.task.join().unwrap();
        assert_eq!(
            error,
            DecisionError::Http {
                status: STATUS_UNAUTHORIZED,
                retry_after: None,
                detail: Some(REDACTED.into()),
            }
        );
        assert!(!format!("{error:?} {error}").contains(TEST_TOKEN));
    }

    #[test_case(false, false; "typesafe_declared_length")]
    #[test_case(true, false; "typesafe_streamed_without_length")]
    #[test_case(false, true; "openai_declared_length")]
    #[test_case(true, true; "openai_streamed_without_length")]
    fn bounds_response_bytes(streamed: bool, openai: bool) {
        let body = " ".repeat(MAX_RESPONSE_BYTES + 1);
        let reply = if streamed {
            format!("HTTP/1.1 {STATUS_OK} Test\r\nConnection: close\r\n\r\n{body}")
        } else {
            http_response(STATUS_OK, &body, "")
        };
        let server = server(vec![reply]);
        let result = future::block_on(
            client_for(&server.endpoint, openai).decide(&request(), Instant::now() + TEST_TIMEOUT),
        );
        server.task.join().unwrap();
        assert!(matches!(result, Err(DecisionError::Invalid(_))));
    }

    #[test_case("not json"; "invalid_json")]
    #[test_case(r#"{"model":"m","answers":{},"usage":{"input_tokens":0,"output_tokens":0}}"#; "missing_answers")]
    fn rejects_malformed_success(body: &str) {
        let server = server(vec![http_response(STATUS_OK, body, "")]);
        let result = future::block_on(
            client(&server.endpoint).decide(&request(), Instant::now() + TEST_TIMEOUT),
        );
        server.task.join().unwrap();
        assert!(matches!(result, Err(DecisionError::Invalid(_))));
    }

    #[test_case(false, false; "typesafe_waiting_for_headers")]
    #[test_case(true, false; "typesafe_waiting_for_body")]
    #[test_case(false, true; "openai_waiting_for_headers")]
    #[test_case(true, true; "openai_waiting_for_body")]
    fn deadline_includes_response_streaming(headers: bool, openai: bool) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/v1/systemone", listener.local_addr().unwrap());
        let (release, hold) = mpsc::channel();
        let task = thread::spawn(move || {
            let mut stream = accept(&listener);
            read_request(&mut stream);
            if headers {
                let _ = stream.write_all(b"HTTP/1.1 200 Test\r\nContent-Length: 100\r\n\r\n");
            }
            hold.recv_timeout(TEST_TIMEOUT).unwrap();
        });
        let client = client_for(&endpoint, openai);
        let deadline = Instant::now() + STREAM_DEADLINE;
        let result = future::block_on(client.decide(&request(), deadline));
        release.send(()).unwrap();
        task.join().unwrap();
        assert_eq!(result, Err(DecisionError::Timeout));
    }

    #[derive(Default)]
    struct Recorded(Mutex<Vec<Billed>>);

    impl Meter for Recorded {
        fn billed(&self, billed: Billed) {
            self.0.lock().unwrap().push(billed);
        }
    }

    enum Reply {
        Refused,
        WrongNames,
        Late,
    }

    #[test_case(Reply::Refused, DecisionError::Refused; "refusal")]
    #[test_case(Reply::WrongNames, DecisionError::Invalid(INVALID_NAMES); "invalid_answers")]
    #[test_case(Reply::Late, DecisionError::Timeout; "after_the_answer_deadline")]
    fn billed_replies_are_metered_whatever_the_caller_gets(reply: Reply, expected: DecisionError) {
        let mut body = openai_fixture::response();
        match reply {
            Reply::Refused => body["answers"][0] = json!({"type": "refusal", "name": "damaged"}),
            Reply::WrongNames => body["answers"][0]["name"] = json!("unasked"),
            Reply::Late => {}
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/v1/decisions", listener.local_addr().unwrap());
        let now = Instant::now();
        let deadlines = Deadlines::new(now + STREAM_DEADLINE, now + TEST_TIMEOUT);
        let answer = deadlines.answer;
        let late = matches!(reply, Reply::Late);
        let task = thread::spawn(move || {
            let mut stream = accept(&listener);
            read_request(&mut stream);
            if late {
                thread::sleep(answer.saturating_duration_since(Instant::now()));
            }
            let _ = stream.write_all(http_response(STATUS_OK, &body.to_string(), "").as_bytes());
        });
        let meter = Recorded::default();
        let result = future::block_on(client_for(&endpoint, true).decide_metered(
            &openai_fixture::request(),
            deadlines,
            &meter,
        ));
        task.join().unwrap();
        assert_eq!(result, Err(expected));
        let normalized = openai_fixture::normalized();
        let billed = meter.0.lock().unwrap();
        let [
            Billed {
                model,
                usage,
                latency,
            },
        ] = billed.as_slice()
        else {
            panic!("expected one billed reply, got {billed:?}");
        };
        assert_eq!((model, usage), (&normalized.model, &normalized.usage));
        assert!(latency.head <= latency.done);
        assert_eq!(latency.in_flight, 1);
    }

    #[test]
    fn latency_times_the_answering_attempt_without_the_backoff() {
        let backoff = Duration::from_millis(BACKOFF_MS);
        let server = server(vec![
            http_response(
                STATUS_TOO_MANY,
                "",
                &format!("{RETRY_AFTER_MS}: {BACKOFF_MS}\r\n"),
            ),
            success(),
        ]);
        let meter = Recorded::default();
        let started = Instant::now();
        let result = future::block_on(client(&server.endpoint).decide_metered(
            &request(),
            Deadlines::at(started + TEST_TIMEOUT),
            &meter,
        ));
        let elapsed = started.elapsed();
        server.task.join().unwrap();
        assert_eq!(result, Ok(response()));
        assert_eq!(server.requests.lock().unwrap().len(), 2);
        let billed = meter.0.lock().unwrap();
        let [Billed { latency, .. }] = billed.as_slice() else {
            panic!("expected one billed reply, got {billed:?}");
        };
        assert!(elapsed >= backoff);
        assert!(latency.head <= latency.done);
        assert!(latency.done < elapsed - backoff, "{latency:?} {elapsed:?}");
        assert_eq!(latency.in_flight, 1);
    }

    #[test]
    fn in_flight_counts_concurrent_requests_to_one_client() {
        let server = server(vec![success(); 3]);
        let client = client(&server.endpoint);
        let meter = Recorded::default();
        let request = request();
        let decide = || {
            client.decide_metered(
                &request,
                Deadlines::at(Instant::now() + TEST_TIMEOUT),
                &meter,
            )
        };
        let (first, second) = future::block_on(future::zip(decide(), decide()));
        let third = future::block_on(decide());
        server.task.join().unwrap();
        assert!(first.is_ok() && second.is_ok() && third.is_ok());
        let mut in_flight: Vec<u32> = meter
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|billed| billed.latency.in_flight)
            .collect();
        let last = in_flight.pop();
        in_flight.sort_unstable();
        assert_eq!((in_flight, last), (vec![1, 2], Some(1)));
    }

    #[test]
    fn no_attempt_starts_after_the_answer_deadline() {
        let server = server(vec![http_response(
            STATUS_UNAVAILABLE,
            "",
            "Retry-After: 1\r\n",
        )]);
        let now = Instant::now();
        let meter = Recorded::default();
        let result = future::block_on(client(&server.endpoint).decide_metered(
            &request(),
            Deadlines::new(now + STREAM_DEADLINE, now + TEST_TIMEOUT),
            &meter,
        ));
        server.task.join().unwrap();
        assert_eq!(
            result,
            Err(DecisionError::Http {
                status: STATUS_UNAVAILABLE,
                retry_after: Some(Duration::from_secs(1)),
                detail: None,
            })
        );
        assert_eq!(server.requests.lock().unwrap().len(), 1);
        assert!(meter.0.lock().unwrap().is_empty());
    }

    #[test_case(false; "typesafe")]
    #[test_case(true; "openai")]
    fn expired_deadline_does_not_connect(openai: bool) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/v1/systemone", listener.local_addr().unwrap());
        let result =
            future::block_on(client_for(&endpoint, openai).decide(&request(), Instant::now()));
        assert_eq!(result, Err(DecisionError::Timeout));
        assert!(listener.accept().is_err());
    }

    #[test]
    fn an_abandoned_call_starts_no_attempt() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/v1/systemone", listener.local_addr().unwrap());
        let now = Instant::now();
        let deadlines = Deadlines::new(now + TEST_TIMEOUT, now + TEST_TIMEOUT);
        deadlines.clone().abandon();

        let result = future::block_on(client(&endpoint).decide_metered(
            &request(),
            deadlines,
            &Recorded::default(),
        ));

        assert_eq!(result, Err(DecisionError::Timeout));
        assert!(listener.accept().is_err());
    }

    #[test_case("file:///tmp/not-http"; "scheme")]
    #[test_case("https://username:password@example.test/v1/systemone"; "userinfo")]
    #[test_case("https://example.test/v1/systemone#fragment"; "fragment")]
    fn rejects_unsafe_endpoint(endpoint: &str) {
        assert!(matches!(
            HttpDecisionClient::new(endpoint, None, &ProxyRoute::direct()),
            Err(DecisionError::Rejected(_))
        ));
        assert!(matches!(
            HttpDecisionClient::openai(endpoint, None, &ProxyRoute::direct()),
            Err(DecisionError::Rejected(_))
        ));
        assert!(matches!(
            HttpDecisionClient::gemini(endpoint, None, &ProxyRoute::direct()),
            Err(DecisionError::Rejected(_))
        ));
    }
}
