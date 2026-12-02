//! Text to vectors over an embedding endpoint, and the connection test the
//! login flows and the manage API run before trusting one.

use std::io;
use std::time::{Duration, Instant};

use caudra_config::client::{self, HttpClient, RequestTimeoutExt, Response};
use caudra_config::embeddings::{EmbeddingEndpoint, EmbeddingProtocol};
use caudra_config::{proxy_route, user_agent};
use futures_lite::AsyncReadExt;
use http::{HeaderValue, Request, header};
use serde::Deserialize;
use serde_json::{Value, json};
use thiserror::Error;
use tracing::debug;

use crate::error::{DETAIL_CAP, json_detail, truncate};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a connection test waits for its one vector.
pub const TEST_TIMEOUT: Duration = Duration::from_secs(30);
const TEST_INPUT: &str = "ping";
const MAX_REPLY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ERROR_BYTES: u64 = 64 * 1024;
const REDACTED: &str = "[redacted]";
const NOT_VECTORS: &str = "is not a list of float vectors";
const WRONG_COUNT: &str = "holds a different number of vectors than inputs sent";
const EMPTY_VECTOR: &str = "holds an empty vector";
const UNEVEN_WIDTHS: &str = "holds vectors of different widths";
const TOO_LARGE: &str = "is larger than 64 MiB";
const BAD_CREDENTIAL: &str = "the API key is not a valid HTTP header value";

#[derive(Debug, Error)]
pub enum EmbeddingError {
    #[error("could not reach the embedding endpoint: {0}")]
    Unreachable(String),
    #[error("the embedding endpoint did not answer within {} seconds", .0.as_secs())]
    Timeout(Duration),
    #[error("the embedding endpoint answered HTTP {status}{}", message.as_ref().map(|message| format!(": {message}")).unwrap_or_default())]
    Http {
        status: u16,
        /// The provider's own error message, with the key redacted.
        message: Option<String>,
    },
    #[error("the embedding endpoint's answer {0}")]
    Invalid(&'static str),
    #[error("the embedding endpoint returned {actual}-wide vectors, not the {expected} configured")]
    Width { expected: u32, actual: usize },
    #[error("embedding request: {0}")]
    Rejected(&'static str),
}

/// Vectors in the order of the inputs, all of one width.
#[derive(Debug, Clone, PartialEq)]
pub struct Embeddings {
    /// The model the endpoint said answered, when it said.
    pub model: Option<String>,
    pub vectors: Vec<Vec<f32>>,
}

/// What a successful connection test saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddingProbe {
    pub width: usize,
    pub latency: Duration,
    pub model: Option<String>,
}

pub struct EmbeddingClient {
    client: HttpClient,
    endpoint: EmbeddingEndpoint,
    api_key: Option<String>,
}

#[derive(Deserialize)]
struct Reply {
    data: Vec<Item>,
    #[serde(default)]
    model: Option<String>,
}

/// JSON has no infinities, and `f32` refuses a number it cannot hold, so
/// every value that parses is finite.
#[derive(Deserialize)]
struct Item {
    embedding: Vec<f32>,
    #[serde(default)]
    index: Option<usize>,
}

impl EmbeddingClient {
    pub fn new(endpoint: EmbeddingEndpoint, api_key: Option<&str>) -> Result<Self, EmbeddingError> {
        let builder = client::builder(&proxy_route(&endpoint.endpoint()))
            .map_err(|error| EmbeddingError::Unreachable(error.to_string()))?
            .connect_timeout(CONNECT_TIMEOUT);
        let client = HttpClient::build(builder)
            .map_err(|error| EmbeddingError::Unreachable(error.to_string()))?;
        Ok(Self {
            client,
            endpoint,
            api_key: api_key.map(str::to_owned),
        })
    }

    /// Embeds `inputs` in one request that must finish within `timeout`.
    pub async fn embed(
        &self,
        inputs: &[&str],
        timeout: Duration,
    ) -> Result<Embeddings, EmbeddingError> {
        let url = self.endpoint.endpoint();
        let body = match self.endpoint.protocol {
            EmbeddingProtocol::OpenAI => openai_body(&self.endpoint, inputs),
        };
        let mut builder = Request::post(url.as_str())
            .timeout(timeout)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json")
            .header(header::USER_AGENT, user_agent());
        if let Some(key) = &self.api_key {
            let mut value = HeaderValue::from_str(&format!("Bearer {key}"))
                .map_err(|_| EmbeddingError::Rejected(BAD_CREDENTIAL))?;
            value.set_sensitive(true);
            builder = builder.header(header::AUTHORIZATION, value);
        }
        let request = builder
            .body(body.to_string())
            .map_err(|_| EmbeddingError::Rejected("the request cannot be built"))?;
        debug!(endpoint = %self.endpoint.name, url = %url, inputs = inputs.len(), "sending embedding request");
        let response = self.client.send(request).await.map_err(|error| {
            if error.is_timeout() {
                EmbeddingError::Timeout(timeout)
            } else {
                EmbeddingError::Unreachable(error.to_string())
            }
        })?;
        let status = response.status();
        if !status.is_success() {
            let body = read_body(response, MAX_ERROR_BYTES, timeout).await?;
            return Err(EmbeddingError::Http {
                status: status.as_u16(),
                message: self.provider_message(&body),
            });
        }
        let body = read_body(response, MAX_REPLY_BYTES, timeout).await?;
        let reply: Reply =
            serde_json::from_slice(&body).map_err(|_| EmbeddingError::Invalid(NOT_VECTORS))?;
        let vectors = in_input_order(reply.data, inputs.len())?;
        self.check_widths(&vectors)?;
        Ok(Embeddings {
            model: reply.model,
            vectors,
        })
    }

    /// Embeds one fixed word and checks the vector that comes back.
    pub async fn test(&self, timeout: Duration) -> Result<EmbeddingProbe, EmbeddingError> {
        let started = Instant::now();
        let embeddings = self.embed(&[TEST_INPUT], timeout).await?;
        Ok(EmbeddingProbe {
            width: embeddings.vectors[0].len(),
            latency: started.elapsed(),
            model: embeddings.model,
        })
    }

    fn check_widths(&self, vectors: &[Vec<f32>]) -> Result<(), EmbeddingError> {
        let width = vectors[0].len();
        if vectors.iter().any(Vec::is_empty) {
            return Err(EmbeddingError::Invalid(EMPTY_VECTOR));
        }
        if vectors.iter().any(|vector| vector.len() != width) {
            return Err(EmbeddingError::Invalid(UNEVEN_WIDTHS));
        }
        match self.endpoint.dimensions {
            Some(expected) if expected as usize != width => Err(EmbeddingError::Width {
                expected,
                actual: width,
            }),
            _ => Ok(()),
        }
    }

    /// Only the message a JSON error body carries, never the body itself,
    /// and never the key even when the provider echoes it.
    fn provider_message(&self, body: &[u8]) -> Option<String> {
        let value: Value = serde_json::from_slice(body).ok()?;
        let value = value
            .as_array()
            .and_then(|items| items.first())
            .unwrap_or(&value);
        let message = truncate(&json_detail(value)?, DETAIL_CAP);
        Some(
            match self.api_key.as_deref().filter(|key| !key.is_empty()) {
                Some(key) => message.replace(key, REDACTED),
                None => message,
            },
        )
    }
}

/// `encoding_format` stays out, since some compatible servers refuse
/// `"float"`, and `dimensions` goes only when configured.
fn openai_body(endpoint: &EmbeddingEndpoint, inputs: &[&str]) -> Value {
    let mut body = json!({"model": endpoint.model, "input": inputs});
    if let Some(dimensions) = endpoint.dimensions {
        body["dimensions"] = dimensions.into();
    }
    body
}

fn in_input_order(items: Vec<Item>, inputs: usize) -> Result<Vec<Vec<f32>>, EmbeddingError> {
    let mut slots = vec![None; inputs];
    for (position, item) in items.into_iter().enumerate() {
        let slot = slots
            .get_mut(item.index.unwrap_or(position))
            .filter(|slot| slot.is_none())
            .ok_or(EmbeddingError::Invalid(WRONG_COUNT))?;
        *slot = Some(item.embedding);
    }
    slots
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .filter(|vectors| !vectors.is_empty())
        .ok_or(EmbeddingError::Invalid(WRONG_COUNT))
}

async fn read_body(
    response: Response,
    limit: u64,
    timeout: Duration,
) -> Result<Vec<u8>, EmbeddingError> {
    let mut bytes = Vec::new();
    response
        .into_body()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| match error.kind() {
            io::ErrorKind::TimedOut => EmbeddingError::Timeout(timeout),
            _ => EmbeddingError::Unreachable(error.to_string()),
        })?;
    if bytes.len() as u64 > limit {
        return Err(EmbeddingError::Invalid(TOO_LARGE));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{self, Receiver};
    use std::thread;
    use std::time::Duration;

    use caudra_config::embeddings::{EmbeddingEndpointDef, EmbeddingProtocol};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        EMPTY_VECTOR, EmbeddingClient, EmbeddingError, NOT_VECTORS, REDACTED,
        UNEVEN_WIDTHS, WRONG_COUNT,
    };

    const MODEL: &str = "embed-small";
    const KEY: &str = "test-embedding-key-not-a-secret";
    const WAIT: Duration = Duration::from_secs(5);
    const STATUS_OK: u16 = 200;
    const STATUS_UNAUTHORIZED: u16 = 401;
    const DIMENSIONS: u32 = 3;

    fn serve(status: u16, body: &str) -> (String, Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let reply = format!(
            "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let (sent, received) = mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(WAIT)).unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap();
                }
                request.push_str(&line);
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            request.push_str(&String::from_utf8(body).unwrap());
            stream.write_all(reply.as_bytes()).unwrap();
            sent.send(request).unwrap();
        });
        (base_url, received)
    }

    fn client(base_url: &str, dimensions: Option<u32>) -> EmbeddingClient {
        let endpoint = EmbeddingEndpointDef {
            protocol: EmbeddingProtocol::OpenAI,
            base_url: base_url.into(),
            model: MODEL.into(),
            dimensions,
            api_key_env: None,
            allow_http: None,
        }
        .resolve("local")
        .unwrap();
        EmbeddingClient::new(endpoint, Some(KEY)).unwrap()
    }

    fn vectors(vectors: Value) -> String {
        json!({"object": "list", "model": MODEL, "data": vectors}).to_string()
    }

    fn sent_body(request: &str) -> Value {
        serde_json::from_str(&request[request.find('{').unwrap()..]).unwrap()
    }

    #[test]
    fn a_test_sends_one_input_and_reports_the_width() {
        let (base_url, requests) = serve(
            STATUS_OK,
            &vectors(json!([{"object": "embedding", "index": 0, "embedding": [0.1, -0.2, 0.3]}])),
        );
        let probe = smol::block_on(client(&base_url, Some(DIMENSIONS)).test(WAIT)).unwrap();
        assert_eq!(probe.width, DIMENSIONS as usize);
        assert_eq!(probe.model.as_deref(), Some(MODEL));
        let request = requests.recv_timeout(WAIT).unwrap();
        assert!(request.starts_with("POST /v1/embeddings HTTP/1.1"));
        assert!(
            request
                .to_ascii_lowercase()
                .contains(&format!("authorization: bearer {KEY}"))
        );
        assert_eq!(
            sent_body(&request),
            json!({"model": MODEL, "input": ["ping"], "dimensions": DIMENSIONS})
        );
    }

    #[test]
    fn dimensions_and_encoding_format_stay_out_unless_configured() {
        let (base_url, requests) = serve(STATUS_OK, &vectors(json!([{"embedding": [1.0, 2.0]}])));
        smol::block_on(client(&base_url, None).test(WAIT)).unwrap();
        assert_eq!(
            sent_body(&requests.recv_timeout(WAIT).unwrap()),
            json!({"model": MODEL, "input": ["ping"]})
        );
    }

    #[test]
    fn vectors_come_back_in_input_order() {
        let (base_url, _requests) = serve(
            STATUS_OK,
            &vectors(json!([{"index": 1, "embedding": [2.0]}, {"index": 0, "embedding": [1.0]}])),
        );
        let embeddings = smol::block_on(client(&base_url, None).embed(&["a", "b"], WAIT)).unwrap();
        assert_eq!(embeddings.vectors, vec![vec![1.0], vec![2.0]]);
    }

    #[test_case(json!({"data": [{"embedding": "AAAA"}]}).to_string(), NOT_VECTORS; "base64_vector")]
    #[test_case("not json".into(), NOT_VECTORS; "not_json")]
    #[test_case(vectors(json!([])), WRONG_COUNT; "no_vectors")]
    #[test_case(vectors(json!([{"embedding": [1.0]}, {"embedding": [1.0]}])), WRONG_COUNT; "too_many_vectors")]
    #[test_case(vectors(json!([{"index": 3, "embedding": [1.0]}])), WRONG_COUNT; "index_out_of_range")]
    #[test_case(vectors(json!([{"embedding": []}])), EMPTY_VECTOR; "empty_vector")]
    #[test_case(vectors(json!([{"embedding": [1e300]}])), NOT_VECTORS; "overflowing_value")]
    fn malformed_answers_are_refused(body: String, expected: &str) {
        let (base_url, _requests) = serve(STATUS_OK, &body);
        let error = smol::block_on(client(&base_url, None).test(WAIT)).unwrap_err();
        assert!(
            matches!(error, EmbeddingError::Invalid(message) if message == expected),
            "{error}"
        );
    }

    #[test]
    fn vectors_of_different_widths_are_refused() {
        let (base_url, _requests) = serve(
            STATUS_OK,
            &vectors(json!([{"embedding": [1.0]}, {"embedding": [1.0, 2.0]}])),
        );
        let error = smol::block_on(client(&base_url, None).embed(&["a", "b"], WAIT)).unwrap_err();
        assert!(
            matches!(error, EmbeddingError::Invalid(UNEVEN_WIDTHS)),
            "{error}"
        );
    }

    #[test]
    fn a_width_other_than_the_configured_one_is_refused() {
        let (base_url, _requests) = serve(STATUS_OK, &vectors(json!([{"embedding": [1.0, 2.0]}])));
        let error = smol::block_on(client(&base_url, Some(DIMENSIONS)).test(WAIT)).unwrap_err();
        assert!(matches!(
            error,
            EmbeddingError::Width {
                expected: DIMENSIONS,
                actual: 2
            }
        ));
    }

    #[test_case(json!({"error": {"message": format!("Incorrect API key provided: {KEY}"), "type": "invalid_request_error"}}).to_string(), Some(format!("invalid_request_error: Incorrect API key provided: {REDACTED}")); "openai_shape")]
    #[test_case(json!([{"error": {"code": 401, "message": "API key not valid"}}]).to_string(), Some("API key not valid".into()); "gemini_array")]
    #[test_case(json!({"detail": "Provided API key is invalid."}).to_string(), Some("Provided API key is invalid.".into()); "detail")]
    #[test_case("<html>secret page</html>".into(), None; "markup_is_not_echoed")]
    fn errors_keep_the_status_and_only_the_providers_message(
        body: String,
        expected: Option<String>,
    ) {
        let (base_url, _requests) = serve(STATUS_UNAUTHORIZED, &body);
        let error = smol::block_on(client(&base_url, None).test(WAIT)).unwrap_err();
        let EmbeddingError::Http { status, message } = error else {
            panic!("{error}");
        };
        assert_eq!(status, STATUS_UNAUTHORIZED);
        assert_eq!(message, expected);
    }

    #[test]
    fn a_closed_port_is_unreachable() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        drop(listener);
        let error = smol::block_on(client(&base_url, None).test(WAIT)).unwrap_err();
        assert!(matches!(error, EmbeddingError::Unreachable(_)), "{error}");
    }
}
