//! `embed()` and `rank()` as scripts call them: the `code` tool's `embeddings` module and apps'
//! `ctx.embeddings`. Each hands its arguments over as one JSON map, which this reads, sends to
//! the active embedding endpoint in small requests, and answers in one shape.

use std::time::Duration;

use caudra_apps::embeddings::{MAX_EMBED_TEXTS, MAX_RANK_TEXTS};
use caudra_config::embeddings::{EmbeddingEndpoint, EmbeddingRole, MAX_DIMENSIONS};
use caudra_config::limits::{ModelUse, Refusal};
use caudra_config::named_endpoint::ApiKey;
use caudra_config::providers::ProvidersConfig;
use caudra_config::spaces::SpaceContext;
use caudra_providers::embedding_pricing::{EmbeddingModel, embedding_cost, embedding_entry};
use caudra_providers::embeddings::{
    EmbedOptions, EmbeddingClient, EmbeddingError, Embeddings, UNEVEN_WIDTHS,
};
use caudra_providers::spending;
use caudra_storage::StateDir;
use caudra_storage::embeddings::ACTIVE_EMBEDDING_ENDPOINT;
use caudra_storage::endpoint_usage::UsageClass;
use caudra_storage::spaces::SpaceSpend;
use jiff::Timestamp;
use serde_json::{Map, Value, json};
use thiserror::Error;

use super::{EmbeddingsError, embedding_api_key, resolve_active_embedding_endpoint};
use crate::CancelToken;
use crate::decisions::join_answered;
use crate::named_endpoints::endpoint_price;

pub const TEXTS_PARAM: &str = "texts";
pub const QUERY_PARAM: &str = "query";
pub const ROLE_PARAM: &str = "role";
pub const TOP_K_PARAM: &str = "top_k";
pub const DIMENSIONS_PARAM: &str = "dimensions";
pub const TIMEOUT_PARAM: &str = "timeout_ms";
pub const VECTORS_FIELD: &str = "vectors";
pub const MODEL_FIELD: &str = "model";
pub const DIMENSIONS_FIELD: &str = "dimensions";
pub const INDEX_FIELD: &str = "index";
pub const SCORE_FIELD: &str = "score";
const EMBED_CALL: &str = "embeddings.embed";
const RANK_CALL: &str = "embeddings.rank";
const QUERY_ROLE: &str = "query";
const DOCUMENT_ROLE: &str = "document";

const MAX_TEXT_BYTES: usize = 32 * 1024;
/// Also what bounds one call's spend.
const MAX_CALL_BYTES: usize = 2 * 1024 * 1024;
/// Small, since some servers refuse a request whose texts have too many tokens together.
const MAX_REQUEST_TEXTS: usize = 64;
const MAX_REQUEST_BYTES: usize = MAX_TEXT_BYTES;
const MAX_REQUESTS_INFLIGHT: usize = 4;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// Six decimals of a value. Printed whole, the vectors of one call would pass the size of the
/// result a snippet can receive.
const PRECISION: f64 = 1e6;

const TEXTS_TYPE: &str = "texts must be an array of strings";
const TOO_MANY_EMBED_TEXTS: &str =
    "embeddings.embed() takes at most 256 texts per call. Split the list";
const TOO_MANY_RANK_TEXTS: &str =
    "embeddings.rank() takes at most 2048 texts per call. Filter the list first or split it";
const TOO_MANY_BYTES: &str =
    "the texts of one call may hold at most 2 MiB together. Shorten them or split the list";
const BLANK: &str = "is empty";
const TOO_LONG: &str = "is longer than 32 KiB. Shorten it or split it";
const QUERY_TYPE: &str = "query must be a string";
const ROLE_TYPE: &str = "role must be \"query\" or \"document\"";
const TOP_K_TYPE: &str = "top_k must be a positive integer";
const DIMENSIONS_TYPE: &str = "dimensions must be an integer between 1 and 65536";
const TIMEOUT_TYPE: &str = "timeout_ms must be a positive integer";

/// Why a call has no answer.
#[derive(Debug, Error)]
pub enum CallError {
    /// An argument is missing or of the wrong type.
    #[error("{0}")]
    Type(String),
    /// An argument of the right type does not hold.
    #[error("{0}")]
    Value(String),
    #[error(transparent)]
    Setup(#[from] EmbeddingsError),
    #[error(transparent)]
    Failed(#[from] EmbeddingError),
    /// The space the call is made in let no request out.
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("the run was cancelled")]
    Cancelled,
}

#[derive(Debug, PartialEq)]
pub struct EmbedRequest {
    pub texts: Vec<String>,
    role: Option<EmbeddingRole>,
    limits: RequestLimits,
}

#[derive(Debug, PartialEq)]
pub struct RankRequest {
    query: String,
    pub texts: Vec<String>,
    top_k: Option<usize>,
    limits: RequestLimits,
}

/// What each request of a call asks for, whatever it embeds.
#[derive(Debug, Clone, Copy, PartialEq)]
struct RequestLimits {
    dimensions: Option<u32>,
    timeout: Duration,
}

/// What one answered request used, for whoever asked to book.
#[derive(Debug, Clone, PartialEq)]
pub struct Spent {
    /// The endpoint, as usage names it.
    pub provider: String,
    pub model: String,
    pub tokens: u64,
    /// `None` for a model without a known price.
    pub cost: Option<f64>,
}

/// The active endpoint, ready to embed.
pub struct Embedder {
    endpoint: EmbeddingEndpoint,
    client: EmbeddingClient,
    /// The model's catalog entry, `None` without a known price.
    priced: Option<EmbeddingModel>,
    /// Asked before each request, which it pays for.
    space: SpaceContext,
}

/// Texts one request embeds alike.
struct Batch<'a> {
    texts: Vec<&'a str>,
    role: Option<EmbeddingRole>,
}

/// Whether an endpoint is chosen in this process's state directory.
pub async fn is_active_now() -> bool {
    smol::unblock(|| StateDir::resolve().is_ok_and(|state| is_active(&state))).await
}

/// Whether an endpoint is chosen in `state`, without checking that it can be used. Blocks.
pub fn is_active(state: &StateDir) -> bool {
    ACTIVE_EMBEDDING_ENDPOINT.selection(state).is_some()
}

/// The endpoint active in `state` and the key it takes now, or why it cannot be asked. Blocks.
pub fn active_endpoint(
    state: &StateDir,
    providers: impl FnOnce() -> ProvidersConfig,
) -> Result<(EmbeddingEndpoint, Option<ApiKey>), EmbeddingsError> {
    let endpoint = resolve_active_embedding_endpoint(state, providers)?
        .ok_or(EmbeddingsError::NotConfigured)?;
    let key = embedding_api_key(&endpoint, state)?;
    if endpoint.expects_key() && key.is_none() {
        return Err(EmbeddingsError::NoKey);
    }
    Ok((endpoint, key))
}

/// Reads `embed(texts, { role, dimensions, timeout_ms })`.
pub fn embed_request(arguments: &Map<String, Value>) -> Result<EmbedRequest, CallError> {
    let role = match arguments.get(ROLE_PARAM) {
        None | Some(Value::Null) => None,
        Some(role) => Some(match role.as_str() {
            Some(QUERY_ROLE) => EmbeddingRole::Query,
            Some(DOCUMENT_ROLE) => EmbeddingRole::Document,
            _ => return Err(value_error(ROLE_TYPE)),
        }),
    };
    Ok(EmbedRequest {
        texts: texts(EMBED_CALL, arguments, MAX_EMBED_TEXTS, TOO_MANY_EMBED_TEXTS)?,
        role,
        limits: limits(arguments)?,
    })
}

/// Reads `rank(query, texts, { top_k, dimensions, timeout_ms })`.
pub fn rank_request(arguments: &Map<String, Value>) -> Result<RankRequest, CallError> {
    let query = match arguments.get(QUERY_PARAM) {
        None => return Err(missing(RANK_CALL, QUERY_PARAM)),
        Some(Value::String(query)) => query.clone(),
        Some(_) => return Err(CallError::Type(QUERY_TYPE.to_owned())),
    };
    check_text(QUERY_PARAM, &query)?;
    Ok(RankRequest {
        query,
        texts: texts(RANK_CALL, arguments, MAX_RANK_TEXTS, TOO_MANY_RANK_TEXTS)?,
        top_k: positive(arguments, TOP_K_PARAM, TOP_K_TYPE)?
            .map(|top_k| usize::try_from(top_k).unwrap_or(usize::MAX)),
        limits: limits(arguments)?,
    })
}

impl Embedder {
    /// The endpoint active in `state` with the key it takes now, for calls made in `space`. Blocks.
    pub fn active(
        state: &StateDir,
        providers: impl FnOnce() -> ProvidersConfig,
        space: &SpaceContext,
    ) -> Result<Self, EmbeddingsError> {
        let (endpoint, key) = active_endpoint(state, providers)?;
        Ok(Self::new(endpoint, key.as_ref(), space)?)
    }

    /// Reads the model catalog, which its first reader builds. Blocks.
    pub fn new(
        endpoint: EmbeddingEndpoint,
        key: Option<&ApiKey>,
        space: &SpaceContext,
    ) -> Result<Self, EmbeddingError> {
        Ok(Self {
            client: EmbeddingClient::new(endpoint.clone(), key.map(|key| key.value.as_str()))?,
            priced: endpoint
                .preset()
                .and_then(|preset| embedding_entry(preset.name, &endpoint.model)),
            endpoint,
            space: space.clone(),
        })
    }

    /// Answers `{ vectors, model, dimensions }`, with a vector of length 1 for each text.
    pub async fn embed(
        &self,
        request: &EmbedRequest,
        book: &(dyn Fn(Spent) + Send + Sync),
        cancel: &CancelToken,
    ) -> Result<Value, CallError> {
        let vectors = self
            .vectors(
                &batches(&request.texts, request.role),
                request.limits,
                book,
                cancel,
            )
            .await?;
        let width = vectors.first().map(Vec::len);
        let vectors: Vec<Vec<f64>> = vectors
            .into_iter()
            .map(|vector| {
                vector
                    .into_iter()
                    .map(|value| rounded(f64::from(value)))
                    .collect()
            })
            .collect();
        Ok(json!({
            VECTORS_FIELD: vectors,
            MODEL_FIELD: self.endpoint.model,
            DIMENSIONS_FIELD: width,
        }))
    }

    /// Answers `[{ index, score }]`, best first, by the cosine similarity of each text with the
    /// query. Texts that score the same keep their order.
    pub async fn rank(
        &self,
        request: &RankRequest,
        book: &(dyn Fn(Spent) + Send + Sync),
        cancel: &CancelToken,
    ) -> Result<Value, CallError> {
        if request.texts.is_empty() {
            return Ok(json!([]));
        }
        let mut asked = vec![Batch {
            texts: vec![&request.query],
            role: Some(EmbeddingRole::Query),
        }];
        asked.extend(batches(&request.texts, Some(EmbeddingRole::Document)));
        let mut vectors = self
            .vectors(&asked, request.limits, book, cancel)
            .await?
            .into_iter();
        let query = vectors.next().unwrap_or_default();
        let mut scores: Vec<(usize, f64)> = vectors
            .map(|vector| similarity(&query, &vector))
            .enumerate()
            .collect();
        scores.sort_by(|(_, left), (_, right)| right.total_cmp(left));
        scores.truncate(request.top_k.unwrap_or(usize::MAX));
        Ok(scores
            .into_iter()
            .map(|(index, score)| json!({ INDEX_FIELD: index, SCORE_FIELD: rounded(score) }))
            .collect())
    }

    /// The vectors of every batch in order, a few requests at a time. One that fails also fails
    /// the call, once those sent beside it were answered and booked.
    async fn vectors(
        &self,
        batches: &[Batch<'_>],
        limits: RequestLimits,
        book: &(dyn Fn(Spent) + Send + Sync),
        cancel: &CancelToken,
    ) -> Result<Vec<Vec<f32>>, CallError> {
        let mut vectors: Vec<Vec<f32>> = Vec::new();
        for window in batches.chunks(MAX_REQUESTS_INFLIGHT) {
            let answered = join_answered(window.iter().map(|batch| async move {
                Ok::<_, CallError>(self.request(batch, limits, book, cancel).await)
            }))
            .await?;
            for answer in answered {
                vectors.extend(answer?);
            }
        }
        if vectors
            .windows(2)
            .any(|pair| pair[0].len() != pair[1].len())
        {
            return Err(EmbeddingError::Invalid(UNEVEN_WIDTHS).into());
        }
        Ok(vectors)
    }

    async fn request(
        &self,
        batch: &Batch<'_>,
        limits: RequestLimits,
        book: &(dyn Fn(Spent) + Send + Sync),
        cancel: &CancelToken,
    ) -> Result<Vec<Vec<f32>>, CallError> {
        self.let_out().await?;
        let options = EmbedOptions {
            role: batch.role,
            dimensions: limits.dimensions,
            timeout: limits.timeout,
        };
        let Embeddings { vectors, tokens } = cancel
            .race(self.client.embed(&batch.texts, options))
            .await
            .map_err(|_| CallError::Cancelled)??;
        let spent = self.spent(tokens);
        let spend = SpaceSpend::new(spent.cost.unwrap_or_default(), tokens);
        book(spent);
        spending::charge(&self.space, spend).settled().await;
        Ok(vectors?)
    }

    /// Asks the space whether a request may be sent now.
    async fn let_out(&self) -> Result<(), Refusal> {
        let space = self.space.clone();
        let spec = format!("{}/{}", self.endpoint.name, self.endpoint.model);
        let price = endpoint_price(self.cost(1), &self.endpoint.base_url);
        smol::unblock(move || {
            space
                .check_request(ModelUse::Embedding, &spec, price)
                .map(drop)
        })
        .await
    }

    fn cost(&self, tokens: u64) -> Option<f64> {
        self.priced
            .as_ref()
            .map(|entry| embedding_cost(entry, tokens, Timestamp::now()))
    }

    fn spent(&self, tokens: u64) -> Spent {
        Spent {
            provider: UsageClass::Embeddings.usage_provider(&self.endpoint.name),
            model: self.endpoint.model.clone(),
            tokens,
            cost: self.cost(tokens),
        }
    }
}

/// `texts` in requests of at most [`MAX_REQUEST_TEXTS`] texts and [`MAX_REQUEST_BYTES`].
fn batches(texts: &[String], role: Option<EmbeddingRole>) -> Vec<Batch<'_>> {
    let mut batches: Vec<Batch<'_>> = Vec::new();
    let mut bytes = 0;
    for text in texts {
        bytes += text.len();
        match batches.last_mut() {
            Some(batch) if batch.texts.len() < MAX_REQUEST_TEXTS && bytes <= MAX_REQUEST_BYTES => {
                batch.texts.push(text);
            }
            _ => {
                bytes = text.len();
                batches.push(Batch {
                    texts: vec![text],
                    role,
                });
            }
        }
    }
    batches
}

/// The cosine similarity of two vectors of length 1.
fn similarity(left: &[f32], right: &[f32]) -> f64 {
    left.iter()
        .zip(right)
        .map(|(left, right)| f64::from(*left) * f64::from(*right))
        .sum::<f64>()
        .clamp(-1.0, 1.0)
}

fn rounded(value: f64) -> f64 {
    (value * PRECISION).round() / PRECISION
}

fn texts(
    call: &str,
    arguments: &Map<String, Value>,
    max: usize,
    too_many: &str,
) -> Result<Vec<String>, CallError> {
    let texts = arguments
        .get(TEXTS_PARAM)
        .ok_or_else(|| missing(call, TEXTS_PARAM))?
        .as_array()
        .and_then(|texts| {
            texts
                .iter()
                .map(|text| text.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or_else(|| CallError::Type(TEXTS_TYPE.to_owned()))?;
    if texts.len() > max {
        return Err(value_error(too_many));
    }
    for (index, text) in texts.iter().enumerate() {
        check_text(&format!("{TEXTS_PARAM}[{index}]"), text)?;
    }
    if texts.iter().map(String::len).sum::<usize>() > MAX_CALL_BYTES {
        return Err(value_error(TOO_MANY_BYTES));
    }
    Ok(texts)
}

fn check_text(name: &str, text: &str) -> Result<(), CallError> {
    let problem = if text.trim().is_empty() {
        BLANK
    } else if text.len() > MAX_TEXT_BYTES {
        TOO_LONG
    } else {
        return Ok(());
    };
    Err(CallError::Value(format!("{name} {problem}")))
}

fn limits(arguments: &Map<String, Value>) -> Result<RequestLimits, CallError> {
    let dimensions = positive(arguments, DIMENSIONS_PARAM, DIMENSIONS_TYPE)?
        .map(|width| {
            u32::try_from(width)
                .ok()
                .filter(|width| *width <= MAX_DIMENSIONS)
                .ok_or_else(|| value_error(DIMENSIONS_TYPE))
        })
        .transpose()?;
    Ok(RequestLimits {
        dimensions,
        timeout: positive(arguments, TIMEOUT_PARAM, TIMEOUT_TYPE)?
            .map_or(DEFAULT_TIMEOUT, Duration::from_millis),
    })
}

fn positive(
    arguments: &Map<String, Value>,
    param: &str,
    message: &str,
) -> Result<Option<u64>, CallError> {
    match arguments.get(param) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|value| *value > 0)
            .map(Some)
            .ok_or_else(|| value_error(message)),
    }
}

fn missing(call: &str, param: &str) -> CallError {
    CallError::Type(format!("{call}() missing required argument: '{param}'"))
}

fn value_error(message: &str) -> CallError {
    CallError::Value(message.to_owned())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::thread;
    use std::time::Duration;

    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::GENERAL;
    use serde_json::{Map, Value, json};
    use test_case::test_case;

    use super::{
        CallError, DIMENSIONS_FIELD, DIMENSIONS_TYPE, EmbedRequest, Embedder, EmbeddingError,
        EmbeddingRole, MAX_CALL_BYTES, MAX_EMBED_TEXTS, MAX_RANK_TEXTS, MAX_REQUEST_BYTES,
        MAX_REQUEST_TEXTS, MAX_REQUESTS_INFLIGHT, MAX_TEXT_BYTES, MODEL_FIELD, ROLE_TYPE, Refusal,
        SpaceContext, SpaceSpend, Spent, TIMEOUT_TYPE, TOO_MANY_BYTES, TOO_MANY_EMBED_TEXTS,
        TOO_MANY_RANK_TEXTS, TOP_K_TYPE, VECTORS_FIELD, batches, embed_request, embedding_entry,
        rank_request,
    };
    use crate::CancelToken;
    use crate::embeddings::EmbeddingsError;
    use crate::embeddings::testing::{
        ENDPOINT, MODEL, REFUSED_STATUS, REFUSED_TEXT, SPEC, Server, TOKENS_PER_TEXT, active_state,
    };
    use crate::hold::tests::{Hold, limit, spend_dollars};
    use caudra_storage::StateDir;
    use tempfile::TempDir;

    const QUERY: &str = "north";
    /// The server takes [`LATE`] to answer it.
    const LATE_TEXT: &str = "late";
    const LATE: Duration = Duration::from_millis(200);
    const WIDTH: usize = 2;
    const SPACE: &str = "Release";
    /// Nobody answers there.
    const ELSEWHERE: &str = "https://embed.invalid/v1";
    const PRICED_BACKEND: &str = "openai";
    const PRICED_MODEL: &str = "text-embedding-3-small";

    /// `north` and `east` at right angles, and every number at its own angle between them.
    fn compass(text: &str) -> Vec<f32> {
        match text {
            "north" => vec![0.0, 2.0],
            "east" => vec![3.0, 0.0],
            "south" => vec![0.0, -1.0],
            LATE_TEXT => {
                thread::sleep(LATE);
                vec![1.0, 1.0]
            }
            text => vec![1.0, text.parse().unwrap_or(1.0)],
        }
    }

    fn arguments(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn embedder(server: &Server) -> Embedder {
        let (_dir, state) = active_state();
        embedder_in(&SpaceContext::detached(), &state, server)
    }

    fn embedder_in(space: &SpaceContext, state: &StateDir, server: &Server) -> Embedder {
        Embedder::active(state, || server.providers(), space).unwrap()
    }

    /// The server as an agent of General asks it, and the state that holds the limits of General.
    fn in_general(server: &Server) -> (TempDir, StateDir, Embedder) {
        let (dir, state) = active_state();
        let space = SpaceContext::enter(&state, None, GENERAL).unwrap();
        let embedder = embedder_in(&space, &state, server);
        (dir, state, embedder)
    }

    fn rank(server: &Server, value: Value, booked: &Mutex<Vec<Spent>>) -> Result<Value, CallError> {
        rank_with(&embedder(server), value, booked)
    }

    fn rank_with(
        embedder: &Embedder,
        value: Value,
        booked: &Mutex<Vec<Spent>>,
    ) -> Result<Value, CallError> {
        let request = rank_request(&arguments(value))?;
        smol::block_on(embedder.rank(
            &request,
            &|spent| booked.lock().unwrap().push(spent),
            &CancelToken::none(),
        ))
    }

    fn embed(server: &Server, value: Value) -> Result<Value, CallError> {
        embed_with(&embedder(server), value)
    }

    fn embed_with(embedder: &Embedder, value: Value) -> Result<Value, CallError> {
        let request = embed_request(&arguments(value))?;
        smol::block_on(embedder.embed(&request, &|_| (), &CancelToken::none()))
    }

    fn error_of(outcome: Result<impl Sized, CallError>) -> CallError {
        outcome.err().unwrap()
    }

    #[test]
    fn rank_answers_best_first_and_keeps_the_order_of_ties() {
        let server = Server::start(compass);
        let ranked = rank(
            &server,
            json!({"query": QUERY, "texts": ["east", "south", "2", "north", "2"]}),
            &Mutex::default(),
        )
        .unwrap();
        assert_eq!(
            ranked,
            json!([
                {"index": 3, "score": 1.0},
                {"index": 2, "score": 0.894427},
                {"index": 4, "score": 0.894427},
                {"index": 0, "score": 0.0},
                {"index": 1, "score": -1.0},
            ])
        );
    }

    #[test]
    fn rank_keeps_at_most_top_k() {
        let server = Server::start(compass);
        let ranked = rank(
            &server,
            json!({"query": QUERY, "texts": ["east", "north"], "top_k": 1}),
            &Mutex::default(),
        )
        .unwrap();
        assert_eq!(ranked, json!([{"index": 1, "score": 1.0}]));
    }

    #[test]
    fn many_texts_go_in_small_requests_and_keep_their_order() {
        let server = Server::start(compass);
        let texts: Vec<String> = (1..=2 * MAX_REQUEST_TEXTS + 1)
            .map(|number| number.to_string())
            .collect();
        let ranked = rank(
            &server,
            json!({"query": QUERY, "texts": texts}),
            &Mutex::default(),
        );
        let indices: Vec<u64> = ranked
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|rank| rank["index"].as_u64().unwrap())
            .collect();
        assert_eq!(indices, (0..texts.len() as u64).rev().collect::<Vec<_>>());
        let mut sizes: Vec<usize> = server
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(Vec::len)
            .collect();
        sizes.sort_unstable();
        assert_eq!(sizes, [1, 1, MAX_REQUEST_TEXTS, MAX_REQUEST_TEXTS]);
    }

    #[test]
    fn a_request_is_bounded_by_bytes_too() {
        let half = "x".repeat(MAX_REQUEST_BYTES / 2);
        let sizes: Vec<usize> = batches(&[half.clone(), half.clone(), half], None)
            .iter()
            .map(|batch| batch.texts.len())
            .collect();
        assert_eq!(sizes, [2, 1]);
    }

    #[test]
    fn embed_answers_unit_vectors_in_the_order_of_the_texts() {
        let server = Server::start(compass);
        assert_eq!(
            embed(&server, json!({"texts": ["east", "north", "2"]})).unwrap(),
            json!({
                VECTORS_FIELD: [[1.0, 0.0], [0.0, 1.0], [0.447214, 0.894427]],
                MODEL_FIELD: MODEL,
                DIMENSIONS_FIELD: WIDTH,
            })
        );
    }

    #[test]
    fn no_texts_send_no_request() {
        let server = Server::start(compass);
        let ranked = rank(
            &server,
            json!({"query": QUERY, "texts": []}),
            &Mutex::default(),
        );
        assert_eq!(ranked.unwrap(), json!([]));
        assert_eq!(
            embed(&server, json!({"texts": []})).unwrap()[VECTORS_FIELD],
            json!([])
        );
        assert!(server.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn what_answered_is_booked_when_a_later_request_fails() {
        let server = Server::start(compass);
        let mut texts = vec!["1"; MAX_REQUEST_TEXTS * 4];
        texts.push(REFUSED_TEXT);
        let booked = Mutex::default();
        let error = error_of(rank(
            &server,
            json!({"query": QUERY, "texts": texts}),
            &booked,
        ));
        assert!(
            matches!(
                error,
                CallError::Failed(EmbeddingError::Http {
                    status: REFUSED_STATUS,
                    ..
                })
            ),
            "{error}"
        );
        let booked = booked.into_inner().unwrap();
        let first_window = 1 + 3 * MAX_REQUEST_TEXTS as u64;
        let tokens: u64 = booked.iter().map(|spent| spent.tokens).sum();
        assert!(tokens >= first_window * TOKENS_PER_TEXT, "{tokens}");
        assert!(booked.iter().all(|spent| spent.cost.is_none()
            && spent.model == MODEL
            && spent.provider == format!("embeddings:{ENDPOINT}")));
    }

    #[test]
    fn a_request_still_on_its_way_when_another_fails_is_booked() {
        let server = Server::start(compass);
        let mut texts = vec![REFUSED_TEXT; MAX_REQUEST_TEXTS];
        texts.push(LATE_TEXT);
        let booked = Mutex::default();
        let error = error_of(rank(
            &server,
            json!({"query": QUERY, "texts": texts}),
            &booked,
        ));
        assert!(
            matches!(error, CallError::Failed(EmbeddingError::Http { .. })),
            "{error}"
        );
        let tokens: Vec<u64> = booked
            .into_inner()
            .unwrap()
            .iter()
            .map(|one| one.tokens)
            .collect();
        assert_eq!(tokens, [TOKENS_PER_TEXT; 2]);
    }

    #[test]
    fn an_answer_whose_vectors_cannot_be_used_spends_the_budget() {
        let server = Server::start(compass);
        let (_dir, state, embedder) = in_general(&server);
        limit(
            &state,
            GENERAL,
            json!({"budget": {"tokens": 1, "per": "month"}}),
        );
        let texts = json!({"texts": [QUERY], "dimensions": WIDTH + 1});

        let errors = [(); 2].map(|()| error_of(embed_with(&embedder, texts.clone())));

        assert!(
            matches!(
                errors,
                [
                    CallError::Failed(EmbeddingError::Width { .. }),
                    CallError::Refused(Refusal::Spent { .. })
                ]
            ),
            "{errors:?}"
        );
    }

    #[test_case(|state| Hold::Pause.begin(state, GENERAL) ; "a_paused_space")]
    #[test_case(|state| Hold::SpentBudget.begin(state, GENERAL) ; "a_spent_budget")]
    #[test_case(|state| limit(state, GENERAL, json!({"models": {"embeddings": {"except": [SPEC]}}})) ; "a_blocked_model")]
    fn a_space_refuses_a_call_unsent_and_says_why(restrict: fn(&StateDir)) {
        let server = Server::start(compass);
        let (_dir, state, embedder) = in_general(&server);
        restrict(&state);

        let error = error_of(embed_with(&embedder, json!({"texts": [QUERY]})));

        assert!(matches!(error, CallError::Refused(_)), "{error}");
        let noted = embedder.space.refusal_in(&error.to_string());
        assert!(noted.is_some(), "{error}");
        assert!(server.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn a_budget_spent_during_a_call_stops_the_rest_of_it() {
        let server = Server::start(compass);
        let (_dir, state, embedder) = in_general(&server);
        limit(
            &state,
            GENERAL,
            json!({"budget": {"tokens": 1, "per": "month"}}),
        );
        let texts = vec![QUERY; MAX_REQUESTS_INFLIGHT * MAX_REQUEST_TEXTS];

        let error = error_of(rank_with(
            &embedder,
            json!({"query": QUERY, "texts": texts}),
            &Mutex::default(),
        ));

        assert!(
            matches!(error, CallError::Refused(Refusal::Spent { .. })),
            "{error}"
        );
        assert!(server.requests.lock().unwrap().len() <= MAX_REQUESTS_INFLIGHT);
    }

    /// A model without a known price is free only on the user's own network.
    #[test]
    fn a_spent_budget_in_dollars_leaves_the_users_own_server() {
        let server = Server::start(compass);
        let (_dir, state, own) = in_general(&server);
        spend_dollars(&state, GENERAL);
        let mut providers = server.providers();
        let endpoint = providers.embeddings.get_mut(ENDPOINT).unwrap();
        endpoint.base_url = ELSEWHERE.to_owned();
        let elsewhere = Embedder::active(&state, || providers, &own.space).unwrap();
        let texts = json!({"texts": [QUERY]});

        embed_with(&own, texts.clone()).unwrap();
        let error = error_of(embed_with(&elsewhere, texts));

        assert!(
            matches!(error, CallError::Refused(Refusal::Unpriced { .. })),
            "{error}"
        );
    }

    #[test]
    fn a_call_is_paid_by_the_space_it_is_made_in() {
        let server = Server::start(compass);
        let (_dir, state) = active_state();
        let database = SessionDatabase::open_state(&state).unwrap();
        let spaces = database.spaces();
        let payer = spaces.made(SPACE);
        let space = SpaceContext::enter(&state, None, payer).unwrap();
        let mut embedder = embedder_in(&space, &state, &server);
        embedder.priced = embedding_entry(PRICED_BACKEND, PRICED_MODEL);
        let cost = embedder.cost(TOKENS_PER_TEXT).unwrap();

        embed_with(&embedder, json!({"texts": [QUERY]})).unwrap();

        let spent = |space| {
            let every_day = 0..u32::MAX.into();
            spaces.spend(&[space].into(), every_day).unwrap()
        };
        assert_eq!(
            [payer, GENERAL].map(spent),
            [
                SpaceSpend::new(cost, TOKENS_PER_TEXT),
                SpaceSpend::default()
            ]
        );
    }

    #[test]
    fn a_role_is_read_from_its_name() {
        let request = embed_request(&arguments(json!({"texts": ["a"], "role": "document"})));
        assert!(matches!(
            request,
            Ok(EmbedRequest {
                role: Some(EmbeddingRole::Document),
                ..
            })
        ));
    }

    #[test_case(json!({}) ; "missing")]
    #[test_case(json!({"texts": "a"}) ; "one_string")]
    #[test_case(json!({"texts": ["a", 1]}) ; "a_number")]
    fn texts_of_another_shape_are_a_type_error(value: Value) {
        assert!(matches!(
            error_of(embed_request(&arguments(value))),
            CallError::Type(_)
        ));
    }

    #[test_case(json!({"texts": ["a"], "role": "passage"}), ROLE_TYPE ; "role")]
    #[test_case(json!({"texts": ["a"], "dimensions": 0}), DIMENSIONS_TYPE ; "no_width")]
    #[test_case(json!({"texts": ["a"], "dimensions": 65_537}), DIMENSIONS_TYPE ; "too_wide")]
    #[test_case(json!({"texts": ["a"], "timeout_ms": 0}), TIMEOUT_TYPE ; "timeout")]
    #[test_case(json!({"texts": vec!["a"; MAX_EMBED_TEXTS + 1]}), TOO_MANY_EMBED_TEXTS ; "too_many_texts")]
    fn an_embed_out_of_range_is_a_value_error(value: Value, message: &str) {
        let error = error_of(embed_request(&arguments(value)));
        assert!(
            matches!(&error, CallError::Value(said) if said == message),
            "{error}"
        );
    }

    #[test_case(json!({"query": "q", "texts": ["a"], "top_k": 0}), TOP_K_TYPE ; "top_k")]
    #[test_case(json!({"query": "q", "texts": vec!["a"; MAX_RANK_TEXTS + 1]}), TOO_MANY_RANK_TEXTS ; "too_many_texts")]
    #[test_case(json!({"query": "q", "texts": vec!["x".repeat(MAX_TEXT_BYTES); MAX_CALL_BYTES / MAX_TEXT_BYTES + 1]}), TOO_MANY_BYTES ; "too_many_bytes")]
    fn a_rank_out_of_range_is_a_value_error(value: Value, message: &str) {
        let error = error_of(rank_request(&arguments(value)));
        assert!(
            matches!(&error, CallError::Value(said) if said == message),
            "{error}"
        );
    }

    #[test_case(json!({"query": " ", "texts": []}), "query" ; "blank_query")]
    #[test_case(json!({"query": "q", "texts": ["a", ""]}), "texts[1]" ; "blank_text")]
    #[test_case(json!({"query": "q", "texts": ["a", "b", "x".repeat(MAX_TEXT_BYTES + 1)]}), "texts[2]" ; "long_text")]
    fn a_text_that_cannot_be_embedded_is_named(value: Value, name: &str) {
        let error = error_of(rank_request(&arguments(value)));
        assert!(
            matches!(&error, CallError::Value(said) if said.starts_with(name)),
            "{error}"
        );
    }

    #[test]
    fn without_an_active_endpoint_the_setup_is_named() {
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().to_path_buf());
        let server = Server::start(compass);
        assert!(matches!(
            Embedder::active(&state, || server.providers(), &SpaceContext::detached()),
            Err(EmbeddingsError::NotConfigured)
        ));
    }
}
