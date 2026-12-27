//! The models a decision, embedding or image server lists, for pickers to
//! offer. Servers agree on neither the shape of the list nor how it says
//! what a model does, so one reader takes every shape in use: OpenAI's,
//! Google's, TypeSafe's, Together's bare array and OpenRouter's.

use std::io;
use std::time::Duration;

use caudra_config::client::{self, HttpClient, RequestTimeoutExt};
use caudra_config::decisions::{DECISIONS_PATH, DecisionEndpoint, DecisionProtocol};
use caudra_config::embeddings::{EMBEDDINGS_PATH, EmbeddingEndpoint};
use caudra_config::images::ImageWire;
use caudra_config::{proxy_route, user_agent};
use caudra_proxy::detail::{error_body, error_detail};
use futures_lite::AsyncReadExt;
use http::{HeaderValue, Request, header};
use serde::Serialize;
use serde_json::Value;
use thiserror::Error;
use tracing::debug;
use url::Url;

use crate::copilot_decisions::decision_headers;
use crate::images::ImageEndpoint;
use crate::providers::serves_endpoint;

const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REPLY_BYTES: u64 = 8 * 1024 * 1024;
const MAX_ID_CHARS: usize = 256;
const MODELS_PATH: &str = "/models";
const TYPESAFE_MODELS_PATH: &str = "/v1/models";
const XAI_IMAGE_MODELS_PATH: &str = "/image-generation-models";
const SYSTEM_ONE_SUFFIX: &str = "/systemone";
const IMAGES_PATH: &str = "/images/generations";
const GOOGLE_HOST: &str = "generativelanguage.googleapis.com";
const GOOGLE_ID_PREFIX: &str = "models/";
const GOOGLE_GENERATES: &str = "generateContent";
const OPENROUTER_HOST: &str = "openrouter.ai";
const XAI_HOST: &str = "api.x.ai";
/// Google pages its list, 50 models at a time unless asked for its most.
const GOOGLE_PAGE: (&str, &str) = ("pageSize", "1000");
/// OpenRouter lists only models that write text unless asked for others.
const OPENROUTER_OUTPUT: &str = "output_modalities";
const BEARER: &str = "Bearer ";
const GOOGLE_KEY_HEADER: &str = "x-goog-api-key";
const POLICY_ENABLED: &str = "enabled";
const BAD_CREDENTIAL: &str = "the API key is not a valid HTTP header value";
const NOT_BUILT: &str = "the request for its models cannot be built";
const NOT_A_LIST: &str = "is not a list of models";
const TOO_LARGE: &str = "is larger than 8 MiB";
const NO_LIST: &str = "this service has no list of its models";

#[derive(Debug, Error)]
pub enum ModelListError {
    #[error("could not reach the server: {0}")]
    Unreachable(String),
    #[error("the server did not list its models within {} seconds", TIMEOUT.as_secs())]
    Timeout,
    #[error("the server answered HTTP {status} when asked for its models{}", message.as_ref().map(|message| format!(": {message}")).unwrap_or_default())]
    Http {
        status: u16,
        /// The server's own message, bounded, on one line, with the key
        /// redacted.
        message: Option<String>,
    },
    #[error("the server's answer {0}")]
    Invalid(&'static str),
    #[error("{0}")]
    Rejected(&'static str),
}

/// One model a server lists that may do what was asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedModel {
    pub id: String,
    /// Whether the server says it does, or its name does. The rest are
    /// models the server says nothing of.
    pub suggested: bool,
    /// The vector widths an embedding model reports, in ascending order,
    /// empty when it reports none.
    pub widths: Vec<u32>,
}

impl ListedModel {
    /// Whether it may answer `width`-wide vectors: a model that reports no
    /// widths may.
    pub fn takes_width(&self, width: u32) -> bool {
        self.widths.is_empty() || self.widths.contains(&width)
    }
}

/// What a listed model must do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Job {
    Decisions,
    Embeddings,
    Images,
}

impl Job {
    /// The ends of the paths a model of the job is served at.
    const fn paths(self) -> &'static [&'static str] {
        match self {
            Self::Decisions => &[DECISIONS_PATH, SYSTEM_ONE_SUFFIX],
            Self::Embeddings => &[EMBEDDINGS_PATH],
            Self::Images => &[IMAGES_PATH],
        }
    }

    /// What the name of a model of the job holds, as every vendor's does.
    const fn word(self) -> &'static str {
        match self {
            Self::Decisions => "decision",
            Self::Embeddings => "embed",
            Self::Images => "image",
        }
    }

    fn named(self, text: &str) -> bool {
        text.to_ascii_lowercase().contains(self.word())
    }

    /// The label Together's `type`, Copilot's `capabilities.type` and
    /// OpenRouter's `output_modalities` give a model of the job.
    fn of_kind(kind: &str) -> Option<Kind> {
        Some(match kind {
            "decision" | "decisions" => Kind::Job(Self::Decisions),
            "embedding" | "embeddings" => Kind::Job(Self::Embeddings),
            "image" => Kind::Job(Self::Images),
            "chat" | "language" | "code" | "text" | "completion" => Kind::Text,
            "audio" | "moderation" | "rerank" | "speech" | "transcribe" | "transcription"
            | "video" => Kind::Other,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Job(Job),
    /// Writes text. It may answer decisions too, which no label says.
    Text,
    Other,
}

/// What becomes of a model the server says nothing of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unlabelled {
    /// The whole list is of models that do the job.
    Suggested,
    /// Its name decides whether it is suggested, or for images listed.
    ByName,
    Hidden,
}

/// One request for a server's models and how to read the answer.
#[derive(Debug)]
struct Listing {
    url: Url,
    /// The request's headers, whose values never reach a log.
    headers: Vec<(&'static str, String)>,
    /// What an error may not repeat.
    secrets: Vec<String>,
    job: Job,
    unlabelled: Unlabelled,
}

/// The models `endpoint`'s server lists for decisions, signed with exactly
/// `api_key`: the caller decides which key may go there.
pub async fn decision_models(
    endpoint: &DecisionEndpoint,
    api_key: Option<&str>,
) -> Result<Vec<ListedModel>, ModelListError> {
    let mut headers = match (&endpoint.protocol, api_key) {
        (_, None) => Vec::new(),
        (DecisionProtocol::Google, Some(key)) => vec![(GOOGLE_KEY_HEADER, key.to_owned())],
        (_, Some(key)) => vec![bearer(key)],
    };
    if endpoint.protocol == DecisionProtocol::Copilot {
        headers.extend(decision_headers().map(|(name, value)| (name, value.to_owned())));
    }
    let (path, unlabelled) = match endpoint.protocol {
        DecisionProtocol::TypeSafe => (TYPESAFE_MODELS_PATH, Unlabelled::Suggested),
        _ => (MODELS_PATH, Unlabelled::ByName),
    };
    Listing {
        url: list_url(&endpoint.base_url, path, Job::Decisions),
        headers,
        secrets: api_key.map(str::to_owned).into_iter().collect(),
        job: Job::Decisions,
        unlabelled,
    }
    .fetch()
    .await
}

/// The models `endpoint`'s server lists for embeddings, signed as
/// [`decision_models`] is.
pub async fn embedding_models(
    endpoint: &EmbeddingEndpoint,
    api_key: Option<&str>,
) -> Result<Vec<ListedModel>, ModelListError> {
    Listing {
        url: list_url(&endpoint.base_url, MODELS_PATH, Job::Embeddings),
        headers: api_key.map(bearer).into_iter().collect(),
        secrets: api_key.map(str::to_owned).into_iter().collect(),
        job: Job::Embeddings,
        unlabelled: Unlabelled::ByName,
    }
    .fetch()
    .await
}

/// Whether a server speaking `wire` has a list of its models to ask for.
pub(crate) const fn lists_image_models(wire: ImageWire) -> bool {
    match wire {
        ImageWire::Openai | ImageWire::Openrouter | ImageWire::Gemini => true,
        ImageWire::Responses | ImageWire::Bfl | ImageWire::Fal => false,
    }
}

/// The models `endpoint` lists for images. A built-in service's names say
/// which of its models make images. A `custom` server's may not, so there
/// only a label counts.
pub(crate) async fn image_models(
    endpoint: &ImageEndpoint,
    custom: bool,
) -> Result<Vec<ListedModel>, ModelListError> {
    if !lists_image_models(endpoint.wire) {
        return Err(ModelListError::Rejected(NO_LIST));
    }
    let base_url =
        Url::parse(&endpoint.base_url).map_err(|_| ModelListError::Rejected(NOT_BUILT))?;
    let (path, unlabelled) = if base_url.host_str() == Some(XAI_HOST) {
        (XAI_IMAGE_MODELS_PATH, Unlabelled::Suggested)
    } else if custom {
        (MODELS_PATH, Unlabelled::Hidden)
    } else {
        (MODELS_PATH, Unlabelled::ByName)
    };
    let headers = endpoint
        .headers
        .iter()
        .filter_map(|(name, value)| {
            [header::AUTHORIZATION.as_str(), GOOGLE_KEY_HEADER]
                .into_iter()
                .find(|known| name.eq_ignore_ascii_case(known))
                .map(|name| (name, value.clone()))
        })
        .collect::<Vec<_>>();
    Listing {
        url: list_url(&base_url, path, Job::Images),
        secrets: headers
            .iter()
            .map(|(_, value)| value.strip_prefix(BEARER).unwrap_or(value).to_owned())
            .collect(),
        headers,
        job: Job::Images,
        unlabelled,
    }
    .fetch()
    .await
}

fn bearer(key: &str) -> (&'static str, String) {
    (header::AUTHORIZATION.as_str(), format!("{BEARER}{key}"))
}

fn is_google(url: &Url) -> bool {
    url.host_str() == Some(GOOGLE_HOST)
}

fn list_url(base_url: &Url, path: &str, job: Job) -> Url {
    let mut url = base_url.clone();
    url.set_path(&format!("{}{path}", base_url.path().trim_end_matches('/')));
    let query = match (url.host_str(), job) {
        (Some(GOOGLE_HOST), _) => Some(GOOGLE_PAGE),
        (Some(OPENROUTER_HOST), Job::Images) => Some((OPENROUTER_OUTPUT, "image")),
        (Some(OPENROUTER_HOST), Job::Embeddings) => Some((OPENROUTER_OUTPUT, "embeddings")),
        _ => None,
    };
    if let Some((name, value)) = query {
        url.query_pairs_mut().append_pair(name, value);
    }
    url
}

impl Listing {
    async fn fetch(&self) -> Result<Vec<ListedModel>, ModelListError> {
        let unreachable = |error: String| ModelListError::Unreachable(error);
        let builder = client::builder(&proxy_route(&self.url))
            .map_err(|error| unreachable(error.to_string()))?
            .connect_timeout(TIMEOUT);
        let client = HttpClient::build(builder).map_err(|error| unreachable(error.to_string()))?;
        let mut request = Request::get(self.url.as_str())
            .timeout(TIMEOUT)
            .header(header::ACCEPT, "application/json")
            .header(header::USER_AGENT, user_agent());
        for (name, value) in &self.headers {
            let mut value = HeaderValue::from_str(value)
                .map_err(|_| ModelListError::Rejected(BAD_CREDENTIAL))?;
            value.set_sensitive(true);
            request = request.header(*name, value);
        }
        let request = request
            .body(Vec::new())
            .map_err(|_| ModelListError::Rejected(NOT_BUILT))?;
        debug!(host = self.url.host_str(), job = ?self.job, "asking a server for its models");
        let response = client.send(request).await.map_err(|error| {
            if error.is_timeout() {
                ModelListError::Timeout
            } else {
                unreachable(error.to_string())
            }
        })?;
        let status = response.status();
        if !status.is_success() {
            let secrets: Vec<&str> = self.secrets.iter().map(String::as_str).collect();
            return Err(ModelListError::Http {
                status: status.as_u16(),
                message: error_body(response)
                    .await
                    .and_then(|body| error_detail(&body, &secrets)),
            });
        }
        let mut body = Vec::new();
        response
            .into_body()
            .take(MAX_REPLY_BYTES + 1)
            .read_to_end(&mut body)
            .await
            .map_err(|error| match error.kind() {
                io::ErrorKind::TimedOut => ModelListError::Timeout,
                _ => unreachable(error.to_string()),
            })?;
        if body.len() as u64 > MAX_REPLY_BYTES {
            return Err(ModelListError::Invalid(TOO_LARGE));
        }
        self.read(&body)
    }

    /// The models of `body` that may do the job, the suggested ones first,
    /// each group by name.
    fn read(&self, body: &[u8]) -> Result<Vec<ListedModel>, ModelListError> {
        let reply: Value =
            serde_json::from_slice(body).map_err(|_| ModelListError::Invalid(NOT_A_LIST))?;
        let rows = [&reply["data"], &reply["models"], &reply]
            .into_iter()
            .find_map(Value::as_array)
            .ok_or(ModelListError::Invalid(NOT_A_LIST))?;
        let mut models: Vec<ListedModel> = rows.iter().filter_map(|row| self.model(row)).collect();
        models.sort_by(|a, b| b.suggested.cmp(&a.suggested).then_with(|| a.id.cmp(&b.id)));
        models.dedup_by(|a, b| a.id == b.id);
        Ok(models)
    }

    fn model(&self, row: &Value) -> Option<ListedModel> {
        let id = row["id"].as_str().or_else(|| row["name"].as_str())?;
        let id = if is_google(&self.url) {
            id.strip_prefix(GOOGLE_ID_PREFIX).unwrap_or(id)
        } else {
            id
        };
        if id.trim().is_empty()
            || id.chars().any(char::is_control)
            || id.chars().count() > MAX_ID_CHARS
            || row["policy"]["state"]
                .as_str()
                .is_some_and(|state| state != POLICY_ENABLED)
        {
            return None;
        }
        let suggested = match (self.labelled(row, id), self.unlabelled) {
            (Some(true), _) | (None, Unlabelled::Suggested) => true,
            (Some(false), _) | (None, Unlabelled::Hidden) => return None,
            (None, Unlabelled::ByName) => self.job.named(id),
        };
        if self.job == Job::Images && !suggested {
            return None;
        }
        Some(ListedModel {
            id: id.to_owned(),
            suggested,
            widths: widths(row),
        })
    }

    /// Whether the server says the model of `row` does the job, `None` when
    /// it does not say.
    fn labelled(&self, row: &Value, id: &str) -> Option<bool> {
        let endpoints = &row["supported_endpoints"];
        if endpoints.is_array() {
            return Some(
                self.job
                    .paths()
                    .iter()
                    .any(|path| serves_endpoint(endpoints, path)),
            );
        }
        if let Some(methods) = row["supportedGenerationMethods"].as_array() {
            let mut methods = methods.iter().filter_map(Value::as_str);
            let generates = methods.clone().any(|method| method == GOOGLE_GENERATES);
            return match self.job {
                Job::Images => Some(generates && self.job.named(id)),
                job if methods.any(|method| job.named(method)) => Some(true),
                Job::Decisions if generates => None,
                Job::Decisions | Job::Embeddings => Some(false),
            };
        }
        let kinds: Vec<Kind> = [&row["type"], &row["capabilities"]["type"]]
            .into_iter()
            .chain(
                row["architecture"]["output_modalities"]
                    .as_array()
                    .into_iter()
                    .flatten(),
            )
            .filter_map(Value::as_str)
            .filter_map(Job::of_kind)
            .collect();
        if kinds.is_empty() {
            return None;
        }
        let does = kinds.contains(&Kind::Job(self.job));
        let may = self.job == Job::Decisions && kinds.contains(&Kind::Text);
        (does || !may).then_some(does)
    }
}

/// The widths an embedding model reports: those it can be cut to and its
/// own.
fn widths(row: &Value) -> Vec<u32> {
    let mut widths: Vec<u32> = row["matryoshka_dimensions"]
        .as_array()
        .into_iter()
        .flatten()
        .chain([&row["embedding_dimensions"]])
        .filter_map(Value::as_u64)
        .filter_map(|width| u32::try_from(width).ok())
        .filter(|width| *width > 0)
        .collect();
    widths.sort_unstable();
    widths.dedup();
    widths
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use caudra_config::decisions::{DecisionEndpoint, DecisionProtocol};
    use caudra_config::embeddings::{EmbeddingEndpointDef, EmbeddingProtocol};
    use caudra_config::images::ImageWire;
    use serde_json::{Value, json};
    use test_case::test_case;
    use url::Url;

    use super::{
        Job, ListedModel, Listing, MAX_ID_CHARS, ModelListError, NOT_A_LIST, Unlabelled,
        decision_models, embedding_models, image_models, list_url,
    };
    use crate::images::ImageEndpoint;
    use crate::model::Billing;
    use crate::providers::test_support::serve;

    const KEY: &str = "test-list-key-not-a-secret";
    const WAIT: Duration = Duration::from_secs(5);
    const STATUS_OK: u16 = 200;
    const STATUS_UNAUTHORIZED: u16 = 401;
    const LOCAL: &str = "http://127.0.0.1:8080/v1";
    const GOOGLE: &str = "https://generativelanguage.googleapis.com/v1beta";
    const GOOGLE_OPENAI: &str = "https://generativelanguage.googleapis.com/v1beta/openai";
    const OPENROUTER: &str = "https://openrouter.ai/api/v1";

    fn listing(base_url: &str, job: Job, unlabelled: Unlabelled) -> Listing {
        Listing {
            url: list_url(&Url::parse(base_url).unwrap(), super::MODELS_PATH, job),
            headers: Vec::new(),
            secrets: Vec::new(),
            job,
            unlabelled,
        }
    }

    fn ninfer() -> Value {
        json!({"object": "list", "data": [
            {"id": "chat", "supported_endpoints": ["/v1/chat/completions", "/v1/responses"]},
            {"id": "judge", "supported_endpoints": ["/v1/decisions"]},
            {"id": "vectors", "supported_endpoints": ["/v1/embeddings"],
             "embedding_dimensions": 4096, "matryoshka_dimensions": [256, 64]},
            {"id": "painter", "supported_endpoints": ["/v1/images/generations"]},
            {"id": "silent"}
        ]})
    }

    fn openai() -> Value {
        json!({"data": [
            {"id": "text-embedding-3-small", "object": "model"},
            {"id": "gpt-6-luna", "object": "model"},
            {"id": "gpt-image-2.5-flare", "object": "model"}
        ]})
    }

    fn google() -> Value {
        json!({"models": [
            {"name": "models/gemini-decision-1", "supportedGenerationMethods": ["generateContent"]},
            {"name": "models/gemini-4-pro", "supportedGenerationMethods": ["generateContent"]},
            {"name": "models/gemini-4-image", "supportedGenerationMethods": ["generateContent"]},
            {"name": "models/gemini-embedding-2", "supportedGenerationMethods": ["embedContent"]},
            {"name": "models/imagen-5", "supportedGenerationMethods": ["predict"]}
        ]})
    }

    fn together() -> Value {
        json!([
            {"id": "acme/chat", "type": "chat"},
            {"id": "acme/vectors", "type": "embedding"},
            {"id": "acme/flux", "type": "image"},
            {"id": "acme/order", "type": "rerank"}
        ])
    }

    fn openrouter() -> Value {
        json!({"data": [
            {"id": "acme/writer", "architecture": {"output_modalities": ["text"]}},
            {"id": "acme/painter", "architecture": {"output_modalities": ["image", "text"]}},
            {"id": "acme/vectors", "architecture": {"output_modalities": ["embeddings"]}}
        ]})
    }

    #[test_case(LOCAL, Job::Decisions, Unlabelled::ByName, ninfer(), &["judge"], &["silent"]; "endpoints_decisions")]
    #[test_case(LOCAL, Job::Embeddings, Unlabelled::ByName, ninfer(), &["vectors"], &["silent"]; "endpoints_embeddings")]
    #[test_case(LOCAL, Job::Images, Unlabelled::Hidden, ninfer(), &["painter"], &[]; "endpoints_images")]
    #[test_case(LOCAL, Job::Decisions, Unlabelled::ByName, openai(), &[], &["gpt-6-luna", "gpt-image-2.5-flare", "text-embedding-3-small"]; "openai_decisions")]
    #[test_case(LOCAL, Job::Embeddings, Unlabelled::ByName, openai(), &["text-embedding-3-small"], &["gpt-6-luna", "gpt-image-2.5-flare"]; "openai_embeddings")]
    #[test_case(LOCAL, Job::Images, Unlabelled::ByName, openai(), &["gpt-image-2.5-flare"], &[]; "openai_images")]
    #[test_case(LOCAL, Job::Images, Unlabelled::Hidden, openai(), &[], &[]; "custom_images_need_a_label")]
    #[test_case(GOOGLE, Job::Decisions, Unlabelled::ByName, google(), &["gemini-decision-1"], &["gemini-4-image", "gemini-4-pro"]; "google_decisions")]
    #[test_case(GOOGLE, Job::Embeddings, Unlabelled::ByName, google(), &["gemini-embedding-2"], &[]; "google_embeddings")]
    #[test_case(GOOGLE, Job::Images, Unlabelled::ByName, google(), &["gemini-4-image"], &[]; "google_images")]
    #[test_case(LOCAL, Job::Decisions, Unlabelled::ByName, together(), &[], &["acme/chat"]; "together_decisions")]
    #[test_case(LOCAL, Job::Embeddings, Unlabelled::ByName, together(), &["acme/vectors"], &[]; "together_embeddings")]
    #[test_case(LOCAL, Job::Images, Unlabelled::Hidden, together(), &["acme/flux"], &[]; "together_images")]
    #[test_case(OPENROUTER, Job::Images, Unlabelled::ByName, openrouter(), &["acme/painter"], &[]; "openrouter_images")]
    #[test_case(OPENROUTER, Job::Embeddings, Unlabelled::ByName, openrouter(), &["acme/vectors"], &[]; "openrouter_embeddings")]
    fn each_shape_of_list_offers_only_what_may_do_the_job(
        base_url: &str,
        job: Job,
        unlabelled: Unlabelled,
        reply: Value,
        suggested: &[&str],
        others: &[&str],
    ) {
        let models = listing(base_url, job, unlabelled)
            .read(reply.to_string().as_bytes())
            .unwrap();
        let ids = |wanted: bool| -> Vec<&str> {
            models
                .iter()
                .filter(|model| model.suggested == wanted)
                .map(|model| model.id.as_str())
                .collect()
        };
        assert_eq!(ids(true), suggested);
        assert_eq!(ids(false), others);
        assert!(models.is_sorted_by_key(|model| !model.suggested));
    }

    #[test_case(json!({"id": "gpt\u{1b}[31m"}); "control_characters")]
    #[test_case(json!({"id": " "}); "blank")]
    #[test_case(json!({"object": "model"}); "no_name")]
    #[test_case(json!({"id": "off-decision", "policy": {"state": "disabled"}}); "turned_off_by_policy")]
    #[test_case(json!({"id": "x".repeat(MAX_ID_CHARS + 1)}); "endless_name")]
    fn a_row_no_picker_can_offer_is_left_out(row: Value) {
        let models = listing(LOCAL, Job::Decisions, Unlabelled::ByName)
            .read(json!({"data": [row]}).to_string().as_bytes())
            .unwrap();
        assert_eq!(models, []);
    }

    #[test_case("not json"; "not_json")]
    #[test_case("{\"error\": \"no\"}"; "no_list")]
    fn an_answer_without_a_list_is_refused(body: &str) {
        let error = listing(LOCAL, Job::Decisions, Unlabelled::ByName)
            .read(body.as_bytes())
            .unwrap_err();
        assert!(
            matches!(error, ModelListError::Invalid(NOT_A_LIST)),
            "{error}"
        );
    }

    #[test]
    fn an_embedding_model_reports_the_widths_it_takes() {
        let models = listing(LOCAL, Job::Embeddings, Unlabelled::ByName)
            .read(ninfer().to_string().as_bytes())
            .unwrap();
        assert_eq!(models[0].widths, [64, 256, 4096]);
        assert!(models[0].takes_width(256));
        assert!(!models[0].takes_width(300));
        assert!(models[1].takes_width(300));
    }

    #[test_case(LOCAL, Job::Images, "http://127.0.0.1:8080/v1/models"; "plain")]
    #[test_case(GOOGLE, Job::Decisions, "https://generativelanguage.googleapis.com/v1beta/models?pageSize=1000"; "google")]
    #[test_case(GOOGLE_OPENAI, Job::Embeddings, "https://generativelanguage.googleapis.com/v1beta/openai/models?pageSize=1000"; "google_openai")]
    #[test_case(OPENROUTER, Job::Images, "https://openrouter.ai/api/v1/models?output_modalities=image"; "openrouter_images")]
    #[test_case(OPENROUTER, Job::Embeddings, "https://openrouter.ai/api/v1/models?output_modalities=embeddings"; "openrouter_embeddings")]
    fn each_service_is_asked_for_its_whole_list(base_url: &str, job: Job, expected: &str) {
        let url = list_url(&Url::parse(base_url).unwrap(), super::MODELS_PATH, job);
        assert_eq!(url.as_str(), expected);
    }

    fn decision_endpoint(protocol: DecisionProtocol, base_url: &str) -> DecisionEndpoint {
        DecisionEndpoint::new("local", protocol, base_url.parse().unwrap())
    }

    #[test_case(DecisionProtocol::OpenAI, "GET /v1/models HTTP/1.1", "authorization: bearer "; "openai")]
    #[test_case(DecisionProtocol::TypeSafe, "GET /v1/v1/models HTTP/1.1", "authorization: bearer "; "typesafe")]
    #[test_case(DecisionProtocol::Google, "GET /v1/models HTTP/1.1", "x-goog-api-key: "; "google")]
    #[test_case(DecisionProtocol::Copilot, "GET /v1/models HTTP/1.1", "authorization: bearer "; "copilot")]
    fn each_decision_protocol_asks_its_own_path_with_its_own_key_header(
        protocol: DecisionProtocol,
        line: &str,
        header: &str,
    ) {
        let copilot = protocol == DecisionProtocol::Copilot;
        let (base_url, requests) = serve(STATUS_OK, &json!({"data": []}).to_string());
        let models = smol::block_on(decision_models(
            &decision_endpoint(protocol, &base_url),
            Some(KEY),
        ))
        .unwrap();
        assert_eq!(models, []);
        let request = requests.recv_timeout(WAIT).unwrap();
        assert!(request.starts_with(line), "{request}");
        let headers = request.to_ascii_lowercase();
        assert!(headers.contains(&format!("{header}{KEY}")), "{request}");
        assert_eq!(headers.contains("editor-version: "), copilot, "{request}");
    }

    #[test]
    fn every_model_typesafe_lists_answers_decisions() {
        let reply = json!({"models": [
            {"name": "jev-latest", "description": "General purpose", "release_date": "2026-09-15"}
        ]});
        let (base_url, _requests) = serve(STATUS_OK, &reply.to_string());
        let endpoint = decision_endpoint(DecisionProtocol::TypeSafe, &base_url);
        let models = smol::block_on(decision_models(&endpoint, None)).unwrap();
        assert_eq!(
            models,
            [ListedModel {
                id: "jev-latest".into(),
                suggested: true,
                widths: Vec::new(),
            }]
        );
    }

    #[test]
    fn a_refused_list_keeps_the_status_and_hides_the_key() {
        let body = json!({"error": {"message": format!("bad key {KEY}")}}).to_string();
        let (base_url, _requests) = serve(STATUS_UNAUTHORIZED, &body);
        let endpoint = EmbeddingEndpointDef {
            protocol: EmbeddingProtocol::OpenAI,
            base_url,
            model: "any".into(),
            dimensions: None,
            api_key: None,
            allow_http: None,
            usage_provider: None,
        }
        .resolve("local")
        .unwrap();
        let error = smol::block_on(embedding_models(&endpoint, Some(KEY)))
            .unwrap_err()
            .to_string();
        assert!(error.contains(&STATUS_UNAUTHORIZED.to_string()), "{error}");
        assert!(!error.contains(KEY), "{error}");
    }

    fn image_endpoint(wire: ImageWire, base_url: String) -> ImageEndpoint {
        ImageEndpoint {
            backend: "local".into(),
            wire,
            base_url,
            headers: vec![("authorization".into(), format!("Bearer {KEY}"))],
            billing: Billing::Api,
            provider_account: String::new(),
        }
    }

    #[test]
    fn an_image_server_is_asked_with_the_key_it_generates_with() {
        let (base_url, requests) = serve(STATUS_OK, &together().to_string());
        let endpoint = image_endpoint(ImageWire::Openai, base_url);
        let models = smol::block_on(image_models(&endpoint, true)).unwrap();
        assert_eq!(models[0].id, "acme/flux");
        let request = requests.recv_timeout(WAIT).unwrap().to_ascii_lowercase();
        assert!(request.contains(&format!("authorization: bearer {KEY}")));
    }

    #[test]
    fn a_service_without_a_list_is_not_asked() {
        let endpoint = image_endpoint(ImageWire::Bfl, LOCAL.into());
        let error = smol::block_on(image_models(&endpoint, false)).unwrap_err();
        assert!(matches!(error, ModelListError::Rejected(super::NO_LIST)));
    }
}
