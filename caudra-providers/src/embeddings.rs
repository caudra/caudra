//! Text to vectors over an embedding endpoint, and the connection test the
//! login flows and the manage API run before trusting one.

use std::borrow::Cow;
use std::io;
use std::time::{Duration, Instant};

use caudra_config::client::{self, HttpClient, RequestTimeoutExt, Response};
use caudra_config::embeddings::{EmbeddingEndpoint, EmbeddingProtocol, EmbeddingRole};
use caudra_config::{proxy_route, user_agent};
use caudra_proxy::detail::{error_body, error_detail};
use futures_lite::AsyncReadExt;
use http::{HeaderValue, Request, header};
use serde::Deserialize;
use serde_json::{Value, json};
use thiserror::Error;
use tracing::debug;

use crate::estimate_tokens;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a connection test waits for its one vector.
pub const TEST_TIMEOUT: Duration = Duration::from_secs(30);
const TEST_INPUT: &str = "ping";
const MAX_REPLY_BYTES: u64 = 64 * 1024 * 1024;
const NOT_VECTORS: &str = "is not a list of float vectors";
const WRONG_COUNT: &str = "holds a different number of vectors than inputs sent";
const EMPTY_VECTOR: &str = "holds an empty vector";
pub const UNEVEN_WIDTHS: &str = "holds vectors of different widths";
const ZERO_VECTOR: &str = "holds a vector of zeros, which has no direction to compare";
const TOO_LARGE: &str = "is larger than 64 MiB";
const BAD_CREDENTIAL: &str = "the API key is not a valid HTTP header value";

/// Models trained for Matryoshka vectors, whose first values are a shorter
/// vector of their own, whichever server runs them. Any other model's vectors
/// lose their meaning when cut.
struct ModelFamily {
    /// What the model's name starts with, after any organization.
    prefix: &'static str,
    /// What its makers put before a text of each role, when no server does.
    prompts: Option<Prompts>,
}

struct Prompts {
    query: &'static str,
    document: &'static str,
}

const GEMMA_PROMPTS: Option<Prompts> = Some(Prompts {
    query: "task: search result | query: ",
    document: "title: none | text: ",
});

/// The first family a model's name starts with counts.
const MODEL_FAMILIES: &[ModelFamily] = &[
    ModelFamily::new("gemini-embedding-2", GEMMA_PROMPTS),
    ModelFamily::new("gemini-embedding", None),
    ModelFamily::new("embeddinggemma", GEMMA_PROMPTS),
    ModelFamily::new("text-embedding-3", None),
    ModelFamily::new("voyage-4", None),
    ModelFamily::new("jina-embeddings-v3", None),
    ModelFamily::new("jina-embeddings-v4", None),
    ModelFamily::new("jina-embeddings-v5", None),
    ModelFamily::new("codestral-embed", None),
    ModelFamily::new("qwen3-embedding", None),
    ModelFamily::new("nomic-embed-text-v1.5", None),
    ModelFamily::new("mxbai-embed-large", None),
];

impl ModelFamily {
    const fn new(prefix: &'static str, prompts: Option<Prompts>) -> Self {
        Self { prefix, prompts }
    }

    fn of(model: &str) -> Option<&'static Self> {
        let name = model.rsplit('/').next()?.to_ascii_lowercase();
        MODEL_FAMILIES
            .iter()
            .find(|family| name.starts_with(family.prefix))
    }
}

#[derive(Debug, Error)]
pub enum EmbeddingError {
    #[error("could not reach the embedding endpoint: {0}")]
    Unreachable(String),
    #[error("the embedding endpoint did not answer within {} seconds", .0.as_secs())]
    Timeout(Duration),
    #[error("the embedding endpoint answered HTTP {status}{}", message.as_ref().map(|message| format!(": {message}")).unwrap_or_default())]
    Http {
        status: u16,
        /// The provider's own message, bounded, on one line, with the key
        /// redacted.
        message: Option<String>,
    },
    #[error("the embedding endpoint's answer {0}")]
    Invalid(&'static str),
    #[error("the embedding endpoint returned {actual}-wide vectors, not the {expected} asked for")]
    Width { expected: u32, actual: usize },
    #[error("embedding request: {0}")]
    Rejected(&'static str),
}

/// How one request embeds its inputs.
#[derive(Debug, Clone, Copy)]
pub struct EmbedOptions {
    /// What the inputs are for; `None` embeds them all alike, as comparing
    /// them with each other needs.
    pub role: Option<EmbeddingRole>,
    /// The vector width to ask for in place of the endpoint's.
    pub dimensions: Option<u32>,
    pub timeout: Duration,
}

impl EmbedOptions {
    pub fn within(timeout: Duration) -> Self {
        Self {
            role: None,
            dimensions: None,
            timeout,
        }
    }
}

/// Vectors of length 1 in the order of the inputs, all of one width.
#[derive(Debug, Clone, PartialEq)]
pub struct Embeddings {
    pub vectors: Vec<Vec<f32>>,
    /// The input tokens the server counted, or an estimate when it named none.
    pub tokens: u64,
}

/// What a successful connection test saw, for the model the endpoint is
/// configured with. The model a reply names is never repeated: a server can
/// put anything there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddingProbe {
    pub width: usize,
    pub latency: Duration,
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
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Usage {
    #[serde(default)]
    prompt_tokens: Option<u64>,
    #[serde(default)]
    total_tokens: Option<u64>,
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

    /// Embeds `inputs` in one request.
    pub async fn embed(
        &self,
        inputs: &[&str],
        options: EmbedOptions,
    ) -> Result<Embeddings, EmbeddingError> {
        let timeout = options.timeout;
        let width = options.dimensions.or(self.endpoint.dimensions);
        let url = self.endpoint.endpoint();
        let inputs = self.prompted(inputs, options.role);
        let body = match self.endpoint.protocol {
            EmbeddingProtocol::OpenAI => openai_body(&self.endpoint, &inputs, width, options.role),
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
            let secrets: Vec<&str> = self.api_key.as_deref().into_iter().collect();
            return Err(EmbeddingError::Http {
                status: status.as_u16(),
                message: error_body(response)
                    .await
                    .and_then(|body| error_detail(&body, &secrets)),
            });
        }
        let body = read_body(response, timeout).await?;
        let reply: Reply =
            serde_json::from_slice(&body).map_err(|_| EmbeddingError::Invalid(NOT_VECTORS))?;
        let mut vectors = in_input_order(reply.data, inputs.len())?;
        self.fit_width(&mut vectors, width)?;
        for vector in &mut vectors {
            normalize(vector)?;
        }
        let tokens = reply
            .usage
            .and_then(|usage| usage.prompt_tokens.or(usage.total_tokens))
            .unwrap_or_else(|| {
                inputs
                    .iter()
                    .map(|input| u64::from(estimate_tokens(input)))
                    .sum()
            });
        Ok(Embeddings { vectors, tokens })
    }

    /// Embeds one fixed word and checks the vector that comes back.
    pub async fn test(&self, timeout: Duration) -> Result<EmbeddingProbe, EmbeddingError> {
        let started = Instant::now();
        let embeddings = self
            .embed(&[TEST_INPUT], EmbedOptions::within(timeout))
            .await?;
        Ok(EmbeddingProbe {
            width: embeddings.vectors[0].len(),
            latency: started.elapsed(),
        })
    }

    /// `inputs` as the model wants a text of `role` written, unless the server
    /// is told the role in a field.
    fn prompted<'a>(&self, inputs: &[&'a str], role: Option<EmbeddingRole>) -> Vec<Cow<'a, str>> {
        let told = self
            .endpoint
            .preset()
            .is_some_and(|preset| preset.role_field.is_some());
        let prompt = role.filter(|_| !told).and_then(|role| {
            let prompts = ModelFamily::of(&self.endpoint.model)?.prompts.as_ref()?;
            Some(match role {
                EmbeddingRole::Query => prompts.query,
                EmbeddingRole::Document => prompts.document,
            })
        });
        inputs
            .iter()
            .map(|input| match prompt {
                Some(prompt) => Cow::Owned(format!("{prompt}{input}")),
                None => Cow::Borrowed(*input),
            })
            .collect()
    }

    /// Checks that `vectors` have one width, `wanted` when it is given. Some
    /// servers ignore the width asked for, so wider vectors are cut to it when
    /// the model is trained for that.
    fn fit_width(
        &self,
        vectors: &mut [Vec<f32>],
        wanted: Option<u32>,
    ) -> Result<(), EmbeddingError> {
        let actual = vectors[0].len();
        if vectors.iter().any(Vec::is_empty) {
            return Err(EmbeddingError::Invalid(EMPTY_VECTOR));
        }
        if vectors.iter().any(|vector| vector.len() != actual) {
            return Err(EmbeddingError::Invalid(UNEVEN_WIDTHS));
        }
        let Some(expected) = wanted.filter(|wanted| *wanted as usize != actual) else {
            return Ok(());
        };
        let width = expected as usize;
        if actual < width || ModelFamily::of(&self.endpoint.model).is_none() {
            return Err(EmbeddingError::Width { expected, actual });
        }
        for vector in vectors {
            vector.truncate(width);
        }
        Ok(())
    }
}

/// Scales `vector` to length 1. A model's shortened vectors need not come back
/// at that length.
fn normalize(vector: &mut [f32]) -> Result<(), EmbeddingError> {
    let length = vector
        .iter()
        .map(|value| f64::from(*value).powi(2))
        .sum::<f64>()
        .sqrt();
    if length == 0.0 {
        return Err(EmbeddingError::Invalid(ZERO_VECTOR));
    }
    for value in vector {
        *value = (f64::from(*value) / length) as f32;
    }
    Ok(())
}

/// `encoding_format` stays out, since some compatible servers refuse
/// `"float"`, and a width or a role goes only when one is wanted.
fn openai_body(
    endpoint: &EmbeddingEndpoint,
    inputs: &[Cow<'_, str>],
    width: Option<u32>,
    role: Option<EmbeddingRole>,
) -> Value {
    let mut body = json!({"model": endpoint.model, "input": inputs});
    if let Some(width) = width {
        body[endpoint.width_field()] = width.into();
    }
    let field = endpoint.preset().and_then(|preset| preset.role_field);
    if let Some((field, role)) = field.zip(role) {
        body[field.name] = field.value(role).into();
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

async fn read_body(response: Response, timeout: Duration) -> Result<Vec<u8>, EmbeddingError> {
    let mut bytes = Vec::new();
    response
        .into_body()
        .take(MAX_REPLY_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| match error.kind() {
            io::ErrorKind::TimedOut => EmbeddingError::Timeout(timeout),
            _ => EmbeddingError::Unreachable(error.to_string()),
        })?;
    if bytes.len() as u64 > MAX_REPLY_BYTES {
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

    use caudra_config::embeddings::{
        EmbeddingEndpointDef, EmbeddingPreset, EmbeddingProtocol, EmbeddingRole,
    };
    use caudra_proxy::detail::MAX_ERROR_BYTES;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        EMPTY_VECTOR, EmbedOptions, EmbeddingClient, EmbeddingError, NOT_VECTORS, UNEVEN_WIDTHS,
        WRONG_COUNT, ZERO_VECTOR, openai_body,
    };

    const MODEL: &str = "embed-small";
    const KEY: &str = "test-embedding-key-not-a-secret";
    const WAIT: Duration = Duration::from_secs(5);
    const STATUS_OK: u16 = 200;
    const STATUS_UNAUTHORIZED: u16 = 401;
    const DIMENSIONS: u32 = 3;
    const REDACTED: &str = "[redacted]";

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
        client_of(MODEL, base_url, dimensions)
    }

    fn client_of(model: &str, base_url: &str, dimensions: Option<u32>) -> EmbeddingClient {
        let endpoint = EmbeddingEndpointDef {
            protocol: EmbeddingProtocol::OpenAI,
            base_url: base_url.into(),
            model: model.into(),
            dimensions,
            api_key: None,
            allow_http: None,
            usage_provider: None,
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
            &vectors(
                json!([{"index": 1, "embedding": [0.0, 2.0]}, {"index": 0, "embedding": [3.0, 0.0]}]),
            ),
        );
        let embeddings =
            smol::block_on(client(&base_url, None).embed(&["a", "b"], EmbedOptions::within(WAIT)))
                .unwrap();
        assert_eq!(embeddings.vectors, vec![vec![1.0, 0.0], vec![0.0, 1.0]]);
    }

    #[test_case(json!({"data": [{"embedding": "AAAA"}]}).to_string(), NOT_VECTORS; "base64_vector")]
    #[test_case("not json".into(), NOT_VECTORS; "not_json")]
    #[test_case(vectors(json!([])), WRONG_COUNT; "no_vectors")]
    #[test_case(vectors(json!([{"embedding": [1.0]}, {"embedding": [1.0]}])), WRONG_COUNT; "too_many_vectors")]
    #[test_case(vectors(json!([{"index": 3, "embedding": [1.0]}])), WRONG_COUNT; "index_out_of_range")]
    #[test_case(vectors(json!([{"embedding": []}])), EMPTY_VECTOR; "empty_vector")]
    #[test_case(vectors(json!([{"embedding": [1e300]}])), NOT_VECTORS; "overflowing_value")]
    #[test_case(vectors(json!([{"embedding": [0.0, 0.0]}])), ZERO_VECTOR; "zero_vector")]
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
        let error =
            smol::block_on(client(&base_url, None).embed(&["a", "b"], EmbedOptions::within(WAIT)))
                .unwrap_err();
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

    #[test_case("embeddinggemma:300m", None; "the_endpoints_width")]
    #[test_case("google/EmbeddingGemma-300m", Some(2); "the_calls_width")]
    fn a_matryoshka_model_is_cut_when_its_server_ignores_the_width(
        model: &str,
        asked: Option<u32>,
    ) {
        let (base_url, requests) = serve(
            STATUS_OK,
            &vectors(json!([{"embedding": [3.0, 4.0, 12.0, 84.0]}])),
        );
        let options = EmbedOptions {
            dimensions: asked,
            ..EmbedOptions::within(WAIT)
        };
        let configured = asked.map_or(2, |_| DIMENSIONS);
        let embeddings =
            smol::block_on(client_of(model, &base_url, Some(configured)).embed(&["a"], options))
                .unwrap();
        assert_eq!(embeddings.vectors, vec![vec![0.6, 0.8]]);
        let body = sent_body(&requests.recv_timeout(WAIT).unwrap());
        assert_eq!(body["dimensions"], 2);
    }

    #[test]
    fn a_narrower_answer_is_refused_for_a_matryoshka_model_too() {
        let (base_url, _requests) = serve(STATUS_OK, &vectors(json!([{"embedding": [1.0, 2.0]}])));
        let client = client_of("embeddinggemma", &base_url, Some(DIMENSIONS));
        let error = smol::block_on(client.test(WAIT)).unwrap_err();
        assert!(
            matches!(error, EmbeddingError::Width { actual: 2, .. }),
            "{error}"
        );
    }

    #[test_case("voyage", EmbeddingRole::Query, json!({"input": ["a"], "output_dimension": 256, "input_type": "query"}); "voyage_query")]
    #[test_case("voyage", EmbeddingRole::Document, json!({"input": ["a"], "output_dimension": 256, "input_type": "document"}); "voyage_document")]
    #[test_case("jina", EmbeddingRole::Query, json!({"input": ["a"], "dimensions": 256, "task": "retrieval.query"}); "jina_query")]
    #[test_case("jina", EmbeddingRole::Document, json!({"input": ["a"], "dimensions": 256, "task": "retrieval.passage"}); "jina_document")]
    #[test_case("mistral", EmbeddingRole::Query, json!({"input": ["a"], "output_dimension": 256}); "mistral_takes_no_role")]
    #[test_case("openai", EmbeddingRole::Query, json!({"input": ["a"], "dimensions": 256}); "openai_takes_no_role")]
    #[test_case("gemini", EmbeddingRole::Query, json!({"input": ["task: search result | query: a"], "dimensions": 256}); "gemini_query")]
    #[test_case("ollama", EmbeddingRole::Document, json!({"input": ["title: none | text: a"], "dimensions": 256}); "ollama_document")]
    fn each_preset_gets_width_and_role_its_own_way(
        preset: &str,
        role: EmbeddingRole,
        mut expected: Value,
    ) {
        let endpoint = EmbeddingPreset::find(preset)
            .unwrap()
            .def()
            .resolve(preset)
            .unwrap();
        expected["model"] = endpoint.model.as_str().into();
        let client = EmbeddingClient::new(endpoint, None).unwrap();
        let inputs = client.prompted(&["a"], Some(role));
        assert_eq!(
            openai_body(&client.endpoint, &inputs, Some(256), Some(role)),
            expected
        );
    }

    #[test_case(json!({"prompt_tokens": 7, "total_tokens": 9}), 7; "prompt_tokens")]
    #[test_case(json!({"total_tokens": 9}), 9; "total_tokens_only")]
    #[test_case(Value::Null, 1; "estimated")]
    fn the_answer_counts_its_input_tokens(usage: Value, expected: u64) {
        let body = json!({"data": [{"embedding": [1.0]}], "usage": usage}).to_string();
        let (base_url, _requests) = serve(STATUS_OK, &body);
        let answer =
            smol::block_on(client(&base_url, None).embed(&["hello"], EmbedOptions::within(WAIT)))
                .unwrap();
        assert_eq!(answer.tokens, expected);
    }

    #[test_case(json!({"error": {"message": format!("Incorrect API key provided: {KEY}"), "type": "invalid_request_error"}}).to_string(), Some(format!("Incorrect API key provided: {REDACTED}")); "openai_shape")]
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
    fn an_oversized_error_body_keeps_the_status() {
        let body = "x".repeat(MAX_ERROR_BYTES as usize + 1);
        let (base_url, _requests) = serve(STATUS_UNAUTHORIZED, &body);
        let error = smol::block_on(client(&base_url, None).test(WAIT)).unwrap_err();
        assert!(
            matches!(
                error,
                EmbeddingError::Http {
                    status: STATUS_UNAUTHORIZED,
                    message: None
                }
            ),
            "{error}"
        );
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
