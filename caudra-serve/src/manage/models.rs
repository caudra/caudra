//! `manage/models`: the decision and embedding endpoints of the node's
//! `providers.toml`, which `/login` and `/model` in its TUI edit, and the
//! one of each class in use. `GET manage/models` lists them with presets to
//! add from, `PUT` and `DELETE manage/models/{class}/{name}` save and remove
//! one, `PUT manage/models/{class}/active` picks one or none, and `POST
//! manage/models/{class}/{name}/test` sends it one fixed request. Each write
//! names the revision it read in `If-Match`. A key goes one way: a write
//! takes it, and no answer or log carries it back.

use std::collections::HashSet;
use std::fmt::Write;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use caudra_agent::decisions::{
    DecisionsError, remove_decision_endpoint_from, save_decision_endpoint_to,
    test_decision_endpoint, use_decision_endpoint,
};
use caudra_agent::embeddings::{
    EmbeddingsError, remove_embedding_endpoint_from, save_embedding_endpoint_to,
    test_embedding_endpoint, use_embedding_endpoint,
};
use caudra_config::atomic_file::AtomicFileError;
use caudra_config::decisions::{
    DECISION_PRESETS, DecisionEndpointDef, DecisionPreset, DecisionProtocol,
};
use caudra_config::embeddings::{
    EMBEDDING_PRESETS, EmbeddingEndpointDef, EmbeddingPreset, EmbeddingProtocol,
};
use caudra_config::global_env_value;
use caudra_config::migration::MigrationError;
use caudra_config::providers::{ProvidersFile, ProvidersFileError};
use caudra_config::settings::Applies;
use caudra_storage::StateDir;
use caudra_storage::auth::{load_decision_credentials, load_embedding_credentials};
use caudra_storage::decisions::ACTIVE_DECISION_ENDPOINT;
use caudra_storage::embeddings::ACTIVE_EMBEDDING_ENDPOINT;
use caudra_storage::private_file::FileRevision;
use futures_lite::future;
use http::{HeaderMap, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::task;
use url::Url;

use super::{LOCK_UNAVAILABLE_KIND, ManageGuard, ManageRefusal};
use crate::node::NodeState;
use crate::precondition::{STALE_KIND, if_match, refused, with_etag};

pub(crate) const MODELS_PATH: &str = "/manage/models";
pub(crate) const ACTIVE_PATH: &str = "/manage/models/{class}/active";
pub(crate) const ENDPOINT_PATH: &str = "/manage/models/{class}/{name}";
pub(crate) const TEST_PATH: &str = "/manage/models/{class}/{name}/test";
/// The operations [`super::Capabilities`] lists for these routes.
pub(super) const READ_OPERATION: &str = "models.read";
pub(super) const WRITE_OPERATION: &str = "models.write";
pub(super) const TEST_OPERATION: &str = "models.test";
const DECISIONS_CLASS: &str = "decisions";
const EMBEDDINGS_CLASS: &str = "embeddings";
/// What the revision hashes for a file that does not exist yet, or an
/// active row that names no endpoint.
const NOTHING: &[u8] = b"";
const SEPARATOR: &[u8] = &[0];
const REVISION_REQUIRED: &str = "Send the revision the models were read at in If-Match";
const STALE: &str =
    "The models changed since they were read. Read them again and make the change again";
const UNKNOWN_CLASS: &str = "Models come in two classes: decisions and embeddings";
const UNKNOWN_CLASS_KIND: &str = "unknown_class";
const UNKNOWN_ENDPOINT: &str = "This node has no endpoint of that name";
const UNKNOWN_ENDPOINT_KIND: &str = "unknown_endpoint";
const INVALID_BODY: &str = "Send the endpoint's protocol, base URL and model";
const INVALID_ACTIVE: &str = "Send {\"name\": ...}, or {\"name\": null} to use none";
const INVALID_BODY_KIND: &str = "invalid_body";
const INVALID_KIND: &str = "invalid";
const PLAIN_HTTP: &str = "This address sends text and the key without encryption. Allow plain HTTP to save it, and only over a network you trust";
const PLAIN_HTTP_KIND: &str = "plain_http";
const KEY_REQUIRED: &str = "Enter the key to test a changed address. The saved key only goes to the address it was saved for";
const KEY_REQUIRED_KIND: &str = "key_required";
const TEST_RUNNING: &str = "A test of this endpoint is still running";
const TEST_RUNNING_KIND: &str = "test_running";
const UNREADABLE: &str = "This node's providers.toml does not load, so its models cannot be changed here. Fix it on the node";
const UNREADABLE_KIND: &str = "providers_unreadable";
const PENDING: &str = "This node's providers.toml waits for a format upgrade. Run caudra once on the node, then try again";
const PENDING_KIND: &str = "migration_pending";
const LOCK_UNAVAILABLE: &str = "This node could not lock providers.toml against other editors, so nothing was saved. Try again";
const WRITE_FAILED: &str = "The node could not save the change";
const WRITE_FAILED_KIND: &str = "write_failed";
const NOT_SAVED: &str = "model change not saved";
const UNKNOWN_PROTOCOL: &str = "This class of endpoint does not speak that protocol";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Class {
    Decisions,
    Embeddings,
}

impl Class {
    fn of(segment: &str) -> Option<Self> {
        match segment {
            DECISIONS_CLASS => Some(Self::Decisions),
            EMBEDDINGS_CLASS => Some(Self::Embeddings),
            _ => None,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Decisions => DECISIONS_CLASS,
            Self::Embeddings => EMBEDDINGS_CLASS,
        }
    }

    /// When a change reaches the processes that use the class: a session
    /// resolves its decision endpoint as it starts, and a running terminal
    /// UI on `/reload`. Nothing holds an embedding endpoint between uses.
    const fn applies(self) -> Applies {
        match self {
            Self::Decisions => Applies::NewSession,
            Self::Embeddings => Applies::Now,
        }
    }

    fn active(self, state_dir: &StateDir) -> Option<String> {
        match self {
            Self::Decisions => ACTIVE_DECISION_ENDPOINT.read(state_dir),
            Self::Embeddings => ACTIVE_EMBEDDING_ENDPOINT.read(state_dir),
        }
    }

    fn has_stored_key(self, state_dir: &StateDir, name: &str) -> bool {
        let stored = match self {
            Self::Decisions => load_decision_credentials(state_dir, name),
            Self::Embeddings => load_embedding_credentials(state_dir, name),
        };
        stored.ok().flatten().is_some()
    }
}

/// The tests running now, by endpoint, so each endpoint runs one at a time.
#[derive(Default)]
pub(crate) struct ModelTests(Mutex<HashSet<(Class, String)>>);

/// One test of an endpoint, which lets the next start once it ends.
struct Testing<'a> {
    tests: &'a ModelTests,
    endpoint: (Class, String),
}

impl ModelTests {
    /// `None` while a test of the endpoint runs. The guard exists only once
    /// the entry is in and the lock is released, since its drop takes the
    /// lock and removes the entry.
    fn start(&self, class: Class, name: &str) -> Option<Testing<'_>> {
        let endpoint = (class, name.to_owned());
        let inserted = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(endpoint.clone());
        inserted.then(|| Testing {
            tests: self,
            endpoint,
        })
    }
}

impl Drop for Testing<'_> {
    fn drop(&mut self) {
        self.tests
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.endpoint);
    }
}

#[derive(Serialize)]
struct ModelsReply {
    revision: String,
    decisions: ClassReply,
    embeddings: ClassReply,
}

#[derive(Serialize)]
struct ClassReply {
    active: Option<String>,
    applies: Applies,
    protocols: Vec<String>,
    endpoints: Vec<Listed>,
    presets: Vec<Preset>,
}

#[derive(Serialize)]
struct Listed {
    name: String,
    protocol: String,
    base_url: String,
    model: String,
    dimensions: Option<u32>,
    key: KeyState,
    allow_http: bool,
    /// The preset whose server it calls, `None` for one of its own.
    preset: Option<String>,
    source: EndpointSource,
    /// Why the table does not resolve, so nothing can use it.
    problem: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum KeyState {
    Stored,
    Env,
    None,
}

/// Where an endpoint is defined: the node's own `providers.toml`, or one
/// the hub lends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum EndpointSource {
    Own,
}

#[derive(Serialize)]
struct Preset {
    name: String,
    label: String,
    protocol: String,
    base_url: String,
    model: String,
    key_url: Option<String>,
    keyless: bool,
    /// Whether the server takes a vector width.
    dimensions: bool,
}

/// An endpoint as a form sends it. Never printed: it may hold a key.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    protocol: String,
    base_url: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    dimensions: Option<u32>,
    /// Consent to plain HTTP to a host that is not loopback.
    #[serde(default)]
    allow_http: bool,
    /// Blank keeps the stored key.
    #[serde(default)]
    api_key: Option<String>,
    /// The preset a new endpoint starts from, which names its key's
    /// environment variable.
    #[serde(default)]
    preset: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Activate {
    name: Option<String>,
}

#[derive(Serialize)]
struct Saved {
    revision: String,
    added: bool,
    active: bool,
    applies: Applies,
}

#[derive(Serialize)]
struct Removed {
    revision: String,
    deactivated: bool,
    applies: Applies,
}

#[derive(Serialize)]
struct Activated {
    revision: String,
    active: Option<String>,
    applies: Applies,
}

/// What a test saw: the latency and, for the model the endpoint is
/// configured with, the width of its vector or the probability it gave.
#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum Tested {
    Passed {
        latency_ms: u64,
        model: String,
        width: Option<usize>,
        probability: Option<f64>,
    },
    Failed {
        reason: String,
    },
}

/// Why a request changed nothing.
enum Refusal {
    Stale,
    Unknown,
    Invalid(String),
    PlainHttp,
    KeyRequired,
    TestRunning,
    File(Box<ProvidersFileError>),
    Managing(Box<ManageRefusal>),
    Failed(String),
}

impl Refusal {
    fn file(error: ProvidersFileError) -> Self {
        Self::File(Box::new(error))
    }
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(MODELS_PATH, get(read))
        .route(ACTIVE_PATH, put(activate))
        .route(ENDPOINT_PATH, put(upsert).delete(remove))
        .route(TEST_PATH, post(test))
}

async fn read(State(state): State<Arc<NodeState>>) -> Response {
    let state_dir = state.state_dir.clone();
    blocking(move || {
        let file = ProvidersFile::load().map_err(Refusal::file)?;
        let revision = revision(&file, &state_dir);
        let reply = ModelsReply {
            decisions: class_reply(Class::Decisions, &file, &state_dir),
            embeddings: class_reply(Class::Embeddings, &file, &state_dir),
            revision: revision.clone(),
        };
        Ok(with_etag(&revision, Json(reply)))
    })
    .await
}

fn class_reply(class: Class, file: &ProvidersFile, state_dir: &StateDir) -> ClassReply {
    let listed = |name: &String, protocol: &str, base_url: &str, model: String| Listed {
        name: name.clone(),
        protocol: protocol.to_owned(),
        base_url: base_url.to_owned(),
        model,
        dimensions: None,
        key: KeyState::None,
        allow_http: false,
        preset: None,
        source: EndpointSource::Own,
        problem: None,
    };
    let key = |name: &str, variable: Option<&str>| {
        if class.has_stored_key(state_dir, name) {
            KeyState::Stored
        } else if variable
            .and_then(|variable| global_env_value(variable).ok().flatten())
            .is_some_and(|value| !value.is_empty())
        {
            KeyState::Env
        } else {
            KeyState::None
        }
    };
    let (protocols, endpoints, presets) = match class {
        Class::Decisions => (
            DecisionProtocol::ALL
                .iter()
                .map(|protocol| protocol.as_str().to_owned())
                .collect(),
            file.endpoints::<DecisionEndpointDef>()
                .iter()
                .map(|(name, def)| Listed {
                    key: key(name, def.api_key_env.as_deref()),
                    allow_http: def.allow_http.unwrap_or(false),
                    preset: DECISION_PRESETS
                        .iter()
                        .find(|preset| {
                            preset.protocol == def.protocol
                                && same_url(preset.base_url, &def.base_url)
                        })
                        .map(|preset| preset.name.to_owned()),
                    problem: def.resolve(name).err().map(|error| error.to_string()),
                    ..listed(
                        name,
                        def.protocol.as_str(),
                        &def.base_url,
                        def.model
                            .clone()
                            .unwrap_or_else(|| def.protocol.default_model().to_owned()),
                    )
                })
                .collect(),
            DECISION_PRESETS.iter().map(decision_preset).collect(),
        ),
        Class::Embeddings => (
            EmbeddingProtocol::ALL
                .iter()
                .map(|protocol| protocol.as_str().to_owned())
                .collect(),
            file.endpoints::<EmbeddingEndpointDef>()
                .iter()
                .map(|(name, def)| Listed {
                    dimensions: def.dimensions,
                    key: key(name, def.api_key_env.as_deref()),
                    allow_http: def.allow_http.unwrap_or(false),
                    preset: EMBEDDING_PRESETS
                        .iter()
                        .find(|preset| {
                            preset.protocol == def.protocol
                                && same_url(preset.base_url, &def.base_url)
                        })
                        .map(|preset| preset.name.to_owned()),
                    problem: def.resolve(name).err().map(|error| error.to_string()),
                    ..listed(
                        name,
                        def.protocol.as_str(),
                        &def.base_url,
                        def.model.clone(),
                    )
                })
                .collect(),
            EMBEDDING_PRESETS.iter().map(embedding_preset).collect(),
        ),
    };
    ClassReply {
        active: class.active(state_dir),
        applies: class.applies(),
        protocols,
        endpoints,
        presets,
    }
}

fn decision_preset(preset: &DecisionPreset) -> Preset {
    Preset {
        name: preset.name.to_owned(),
        label: preset.display_name.to_owned(),
        protocol: preset.protocol.as_str().to_owned(),
        base_url: preset.base_url.to_owned(),
        model: preset.model.to_owned(),
        key_url: Some(preset.key_url.to_owned()),
        keyless: false,
        dimensions: false,
    }
}

fn embedding_preset(preset: &EmbeddingPreset) -> Preset {
    Preset {
        name: preset.name.to_owned(),
        label: preset.display_name.to_owned(),
        protocol: preset.protocol.as_str().to_owned(),
        base_url: preset.base_url.to_owned(),
        model: preset.model.to_owned(),
        key_url: preset.key_url.map(str::to_owned),
        keyless: preset.api_key_env.is_none(),
        dimensions: preset.takes_dimensions,
    }
}

/// Whether two base URLs name one server, a trailing slash aside.
fn same_url(first: &str, second: &str) -> bool {
    match (Url::parse(first), Url::parse(second)) {
        (Ok(first), Ok(second)) => {
            first.origin() == second.origin()
                && first.path().trim_end_matches('/') == second.path().trim_end_matches('/')
        }
        _ => false,
    }
}

async fn upsert(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Path((class, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(class) = Class::of(&class) else {
        return unknown_class();
    };
    let expected = match if_match(&headers) {
        Ok(expected) => expected.to_owned(),
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let Ok(draft) = serde_json::from_slice::<Draft>(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND);
    };
    let state_dir = state.state_dir.clone();
    blocking(move || {
        let saved = guarded(&guard, || {
            committed(&state_dir, &expected, |file| {
                let api_key = draft.api_key.as_deref();
                match class {
                    Class::Decisions => {
                        let def = decision_def(file, &name, &draft)?;
                        save_decision_endpoint_to(file, &state_dir, &name, def, api_key)
                            .map(|saved| (saved.added, saved.active))
                            .map_err(decisions_refusal)
                    }
                    Class::Embeddings => {
                        let def = embedding_def(file, &name, &draft)?;
                        save_embedding_endpoint_to(file, &state_dir, &name, def, api_key)
                            .map(|saved| (saved.added, saved.active))
                            .map_err(embeddings_refusal)
                    }
                }
            })
        })?;
        let (revision, (added, active)) = saved;
        tracing::info!(class = class.as_str(), endpoint = %name, added, active, "saved a model endpoint for the hub");
        let status = if added {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        };
        Ok(with_etag(
            &revision.clone(),
            (
                status,
                Json(Saved {
                    revision,
                    added,
                    active,
                    applies: class.applies(),
                }),
            ),
        ))
    })
    .await
}

async fn remove(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Path((class, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let Some(class) = Class::of(&class) else {
        return unknown_class();
    };
    let expected = match if_match(&headers) {
        Ok(expected) => expected.to_owned(),
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let state_dir = state.state_dir.clone();
    blocking(move || {
        let (revision, deactivated) = guarded(&guard, || {
            committed(&state_dir, &expected, |file| {
                let removed = match class {
                    Class::Decisions => remove_decision_endpoint_from(file, &state_dir, &name)
                        .map(|removed| (removed.removed, removed.deactivated))
                        .map_err(decisions_refusal),
                    Class::Embeddings => remove_embedding_endpoint_from(file, &state_dir, &name)
                        .map(|removed| (removed.removed, removed.deactivated))
                        .map_err(embeddings_refusal),
                }?;
                match removed {
                    (true, deactivated) => Ok(deactivated),
                    (false, _) => Err(Refusal::Unknown),
                }
            })
        })?;
        tracing::info!(class = class.as_str(), endpoint = %name, deactivated, "removed a model endpoint for the hub");
        Ok(with_etag(
            &revision.clone(),
            Json(Removed {
                revision,
                deactivated,
                applies: class.applies(),
            }),
        ))
    })
    .await
}

async fn activate(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Path(class): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(class) = Class::of(&class) else {
        return unknown_class();
    };
    let expected = match if_match(&headers) {
        Ok(expected) => expected.to_owned(),
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let Ok(Activate { name }) = serde_json::from_slice(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_ACTIVE, INVALID_BODY_KIND);
    };
    let state_dir = state.state_dir.clone();
    blocking(move || {
        let (revision, ()) = guarded(&guard, || {
            committed(&state_dir, &expected, |file| {
                let written = || file.written().clone();
                match class {
                    Class::Decisions => use_decision_endpoint(&state_dir, name.as_deref(), written)
                        .map(drop)
                        .map_err(decisions_refusal),
                    Class::Embeddings => {
                        use_embedding_endpoint(&state_dir, name.as_deref(), written)
                            .map(drop)
                            .map_err(embeddings_refusal)
                    }
                }
            })
        })?;
        tracing::info!(
            class = class.as_str(),
            endpoint = name.as_deref(),
            "chose the model endpoint in use for the hub"
        );
        Ok(with_etag(
            &revision.clone(),
            Json(Activated {
                revision,
                active: name,
                applies: class.applies(),
            }),
        ))
    })
    .await
}

/// Tests the saved endpoint `name`, or the draft the body holds. A draft
/// tests with the key it carries, else with the saved one only while it
/// keeps the address the key was saved for.
async fn test(
    State(state): State<Arc<NodeState>>,
    Path((class, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(class) = Class::of(&class) else {
        return unknown_class();
    };
    let draft = if body.is_empty() {
        None
    } else {
        match serde_json::from_slice::<Draft>(&body) {
            Ok(draft) => Some(draft),
            Err(_) => return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND),
        }
    };
    let tests = Arc::clone(&state.model_tests);
    let state_dir = state.state_dir.clone();
    blocking(move || {
        let Some(_testing) = tests.start(class, &name) else {
            return Err(Refusal::TestRunning);
        };
        let file = ProvidersFile::load().map_err(Refusal::file)?;
        let tested = match class {
            Class::Decisions => test_decision(&file, &state_dir, &name, draft.as_ref())?,
            Class::Embeddings => test_embedding(&file, &state_dir, &name, draft.as_ref())?,
        };
        Ok(Json(tested).into_response())
    })
    .await
}

fn test_decision(
    file: &ProvidersFile,
    state_dir: &StateDir,
    name: &str,
    draft: Option<&Draft>,
) -> Result<Tested, Refusal> {
    let saved = file.endpoints::<DecisionEndpointDef>().get(name);
    let def = match draft {
        Some(draft) => decision_def(file, name, draft)?,
        None => saved.cloned().ok_or(Refusal::Unknown)?,
    };
    let endpoint = def
        .resolve(name)
        .map_err(|error| Refusal::Invalid(error.to_string()))?;
    let trusted = saved.map_or_else(
        || {
            draft
                .and_then(|draft| draft.preset.as_deref())
                .and_then(DecisionPreset::find)
                .map(|preset| preset.base_url.to_owned())
        },
        |saved| Some(saved.base_url.clone()),
    );
    let api_key = draft_key(
        Class::Decisions,
        state_dir,
        name,
        draft,
        def.api_key_env.as_deref(),
        trusted.as_deref(),
    )?;
    let model = endpoint.model.clone();
    Ok(
        match future::block_on(test_decision_endpoint(state_dir, &endpoint, api_key)) {
            Ok(probe) => Tested::Passed {
                latency_ms: millis(probe.latency),
                model,
                width: None,
                probability: Some(probe.probability),
            },
            Err(error) => Tested::Failed {
                reason: error.to_string(),
            },
        },
    )
}

fn test_embedding(
    file: &ProvidersFile,
    state_dir: &StateDir,
    name: &str,
    draft: Option<&Draft>,
) -> Result<Tested, Refusal> {
    let saved = file.endpoints::<EmbeddingEndpointDef>().get(name);
    let def = match draft {
        Some(draft) => embedding_def(file, name, draft)?,
        None => saved.cloned().ok_or(Refusal::Unknown)?,
    };
    let endpoint = def
        .resolve(name)
        .map_err(|error| Refusal::Invalid(error.to_string()))?;
    let trusted = saved.map_or_else(
        || {
            draft
                .and_then(|draft| draft.preset.as_deref())
                .and_then(EmbeddingPreset::find)
                .map(|preset| preset.base_url.to_owned())
        },
        |saved| Some(saved.base_url.clone()),
    );
    let api_key = draft_key(
        Class::Embeddings,
        state_dir,
        name,
        draft,
        def.api_key_env.as_deref(),
        trusted.as_deref(),
    )?;
    let model = endpoint.model.clone();
    Ok(
        match future::block_on(test_embedding_endpoint(state_dir, endpoint, api_key)) {
            Ok(probe) => Tested::Passed {
                latency_ms: millis(probe.latency),
                model,
                width: Some(probe.width),
                probability: None,
            },
            Err(error) => Tested::Failed {
                reason: error.to_string(),
            },
        },
    )
}

/// The key a test of `draft` sends: the one it carries, else the saved or
/// environment key, which goes only to the address it was saved for,
/// `trusted`. A test of the saved endpoint sends the saved key.
fn draft_key<'a>(
    class: Class,
    state_dir: &StateDir,
    name: &str,
    draft: Option<&'a Draft>,
    variable: Option<&str>,
    trusted: Option<&str>,
) -> Result<Option<&'a str>, Refusal> {
    let Some(draft) = draft else {
        return Ok(None);
    };
    let given = draft
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty());
    if given.is_some() {
        return Ok(given);
    }
    let keyed = class.has_stored_key(state_dir, name)
        || variable.is_some_and(|variable| global_env_value(variable).ok().flatten().is_some());
    let moved = trusted.is_none_or(|trusted| !same_url(trusted, draft.base_url.trim()));
    if keyed && moved {
        return Err(Refusal::KeyRequired);
    }
    Ok(None)
}

fn millis(latency: Duration) -> u64 {
    u64::try_from(latency.as_millis()).unwrap_or(u64::MAX)
}

/// The decision table `draft` asks for under `name`: the key's variable and
/// image setting it held before stay, and a new one takes its preset's
/// variable.
fn decision_def(
    file: &ProvidersFile,
    name: &str,
    draft: &Draft,
) -> Result<DecisionEndpointDef, Refusal> {
    let existing = file.endpoints::<DecisionEndpointDef>().get(name);
    let model = draft.model.trim();
    let mut def = DecisionEndpointDef {
        protocol: protocol(&draft.protocol)?,
        base_url: draft.base_url.trim().to_owned(),
        model: (!model.is_empty()).then(|| model.to_owned()),
        api_key_env: existing.map_or_else(
            || {
                draft
                    .preset
                    .as_deref()
                    .and_then(DecisionPreset::find)
                    .map(|preset| preset.api_key_env.to_owned())
            },
            |existing| existing.api_key_env.clone(),
        ),
        allow_http: None,
        images: existing.and_then(|existing| existing.images),
    };
    def.allow_http = consent(def.needs_allow_http(), draft.allow_http)?;
    Ok(def)
}

fn embedding_def(
    file: &ProvidersFile,
    name: &str,
    draft: &Draft,
) -> Result<EmbeddingEndpointDef, Refusal> {
    let existing = file.endpoints::<EmbeddingEndpointDef>().get(name);
    let mut def = EmbeddingEndpointDef {
        protocol: protocol(&draft.protocol)?,
        base_url: draft.base_url.trim().to_owned(),
        model: draft.model.trim().to_owned(),
        dimensions: draft.dimensions,
        api_key_env: existing.map_or_else(
            || {
                draft
                    .preset
                    .as_deref()
                    .and_then(EmbeddingPreset::find)
                    .and_then(|preset| preset.api_key_env)
                    .map(str::to_owned)
            },
            |existing| existing.api_key_env.clone(),
        ),
        allow_http: None,
    };
    def.allow_http = consent(def.needs_allow_http(), draft.allow_http)?;
    Ok(def)
}

fn protocol<T: DeserializeOwned>(name: &str) -> Result<T, Refusal> {
    serde_json::from_value(Value::String(name.to_owned()))
        .map_err(|_| Refusal::Invalid(UNKNOWN_PROTOCOL.to_owned()))
}

/// `allow_http` as a table writes it: set only where the address needs it,
/// and refused where it needs it and the form did not give it.
fn consent(needed: bool, given: bool) -> Result<Option<bool>, Refusal> {
    match (needed, given) {
        (true, true) => Ok(Some(true)),
        (true, false) => Err(Refusal::PlainHttp),
        (false, _) => Ok(None),
    }
}

/// Runs `change` on `providers.toml` while it and the active rows are still
/// at `expected`, and answers the revision after it.
fn committed<T>(
    state_dir: &StateDir,
    expected: &str,
    change: impl FnOnce(&mut ProvidersFile) -> Result<T, Refusal>,
) -> Result<(String, T), Refusal> {
    let mut file = ProvidersFile::load().map_err(Refusal::file)?;
    if revision(&file, state_dir) != expected {
        return Err(Refusal::Stale);
    }
    let changed = change(&mut file)?;
    Ok((revision(&file, state_dir), changed))
}

fn guarded<T>(
    guard: &ManageGuard,
    commit: impl FnOnce() -> Result<T, Refusal>,
) -> Result<T, Refusal> {
    guard
        .commit(commit)
        .unwrap_or_else(|refusal| Err(Refusal::Managing(Box::new(refusal))))
}

/// Runs `answer` off the runtime's workers: it reads files and the state
/// database, and a test waits on the endpoint.
async fn blocking(answer: impl FnOnce() -> Result<Response, Refusal> + Send + 'static) -> Response {
    match task::spawn_blocking(answer).await {
        Ok(Ok(response)) => response,
        Ok(Err(refusal)) => refusal.into(),
        Err(error) => {
            tracing::error!(%error, "a models request did not finish");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// The revision a client names `providers.toml` and both active rows at.
fn revision(file: &ProvidersFile, state_dir: &StateDir) -> String {
    let mut hasher = Sha256::new();
    match file.revision() {
        Some(FileRevision::Present(digest)) => hasher.update(digest),
        Some(FileRevision::Missing) | None => hasher.update(NOTHING),
    }
    for class in [Class::Decisions, Class::Embeddings] {
        hasher.update(SEPARATOR);
        hasher.update(class.active(state_dir).unwrap_or_default());
    }
    hasher
        .finalize()
        .iter()
        .fold(String::new(), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

fn unknown_class() -> Response {
    refused(StatusCode::NOT_FOUND, UNKNOWN_CLASS, UNKNOWN_CLASS_KIND)
}

fn decisions_refusal(error: DecisionsError) -> Refusal {
    match error {
        DecisionsError::Providers(error) => Refusal::file(error),
        DecisionsError::UnknownEndpoint(_) => Refusal::Unknown,
        DecisionsError::Config(error) => Refusal::Invalid(error.to_string()),
        error => Refusal::Failed(error.to_string()),
    }
}

fn embeddings_refusal(error: EmbeddingsError) -> Refusal {
    match error {
        EmbeddingsError::Providers(error) => Refusal::file(error),
        EmbeddingsError::UnknownEndpoint(_) => Refusal::Unknown,
        EmbeddingsError::Endpoint(error) => Refusal::Invalid(error.to_string()),
        error => Refusal::Failed(error.to_string()),
    }
}

impl From<Refusal> for Response {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Stale => refused(StatusCode::PRECONDITION_FAILED, STALE, STALE_KIND),
            Refusal::Unknown => refused(
                StatusCode::NOT_FOUND,
                UNKNOWN_ENDPOINT,
                UNKNOWN_ENDPOINT_KIND,
            ),
            Refusal::Invalid(message) => {
                refused(StatusCode::UNPROCESSABLE_ENTITY, &message, INVALID_KIND)
            }
            Refusal::PlainHttp => refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                PLAIN_HTTP,
                PLAIN_HTTP_KIND,
            ),
            Refusal::KeyRequired => refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                KEY_REQUIRED,
                KEY_REQUIRED_KIND,
            ),
            Refusal::TestRunning => refused(StatusCode::CONFLICT, TEST_RUNNING, TEST_RUNNING_KIND),
            Refusal::File(error) => file_refusal(&error),
            Refusal::Managing(refusal) => refusal.into_response(),
            Refusal::Failed(error) => {
                tracing::error!(%error, "{NOT_SAVED}");
                refused(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    WRITE_FAILED,
                    WRITE_FAILED_KIND,
                )
            }
        }
    }
}

/// Why `providers.toml` was not read or written. Its parse errors are never
/// repeated: they can quote a key a provider table holds.
fn file_refusal(error: &ProvidersFileError) -> Response {
    match error {
        ProvidersFileError::File(AtomicFileError::Conflict { .. }) => Refusal::Stale.into(),
        ProvidersFileError::File(AtomicFileError::LockUnavailable { .. }) => {
            tracing::warn!("{NOT_SAVED}: providers.toml could not be locked");
            refused(
                StatusCode::SERVICE_UNAVAILABLE,
                LOCK_UNAVAILABLE,
                LOCK_UNAVAILABLE_KIND,
            )
        }
        ProvidersFileError::Format(MigrationError::Pending { .. }) => {
            refused(StatusCode::CONFLICT, PENDING, PENDING_KIND)
        }
        ProvidersFileError::Invalid { .. } | ProvidersFileError::Format(_) => {
            tracing::warn!("providers.toml does not load for the models routes");
            refused(StatusCode::CONFLICT, UNREADABLE, UNREADABLE_KIND)
        }
        ProvidersFileError::Read { .. }
        | ProvidersFileError::File(_)
        | ProvidersFileError::Render(_)
        | ProvidersFileError::Accounts(_) => {
            tracing::error!(%error, "{NOT_SAVED}");
            refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                WRITE_FAILED,
                WRITE_FAILED_KIND,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::thread;

    use http::Method;
    use http::header::{ETAG, IF_MATCH};
    use reqwest::RequestBuilder;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::*;
    use crate::precondition::REVISION_REQUIRED_KIND;
    use crate::test_server::{
        OWN_CONFIG_DONE, OWN_CONFIG_ENV, Reply, TestServer, in_own_config, self_path,
    };

    const MODULE: &str = "manage::models::tests::";
    const LOCAL: &str = "local";
    const OTHER: &str = "other";
    const MODEL: &str = "nomic-embed-text";
    const CANARY: &str = "sk-canary-models-7f3a";
    const OTHER_KEY: &str = "sk-other-models-key";
    const REMOTE_HTTP: &str = "http://192.0.2.1/v1";
    const VECTOR: &str = r#"{"data": [{"embedding": [0.1, 0.2, 0.3]}]}"#;
    const VECTOR_WIDTH: u64 = 3;
    const UNAUTHORIZED: &str = r#"{"error": {"message": "the key was refused"}}"#;
    const REFUSED_STATUS: u16 = 401;
    const REVISION_FIELD: &str = "revision";
    const KIND_FIELD: &str = "kind";
    const STALE_REVISION: &str = "0000";
    const AUTHORIZATION: &str = "authorization: bearer ";
    const UNKNOWN_CLASS_SEGMENT: &str = "images";

    /// An embedding server on loopback that answers every request with
    /// `status` and `body`, and hands over each request's authorization.
    fn embedding_server(status: u16, body: &'static str) -> (String, Receiver<Option<String>>) {
        let (base_url, received, _release) = held_server(status, body, false);
        (base_url, received)
    }

    /// [`embedding_server`], which hands over each request's authorization
    /// as it arrives and, when `held`, answers it only once `release` sends.
    fn held_server(
        status: u16,
        body: &'static str,
        held: bool,
    ) -> (String, Receiver<Option<String>>, Sender<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (sent, received) = mpsc::channel();
        let (release, released) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut authorization = None;
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let line = line.trim_end().to_ascii_lowercase();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(key) = line.strip_prefix(AUTHORIZATION) {
                        authorization = Some(key.to_owned());
                    }
                    if let Some(value) = line.strip_prefix("content-length: ") {
                        length = value.parse().unwrap();
                    }
                }
                let mut request = vec![0; length];
                reader.read_exact(&mut request).unwrap();
                let listening = sent.send(authorization).is_ok();
                if held {
                    released.recv().ok();
                }
                write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                if !listening {
                    return;
                }
            }
        });
        (base_url, received, release)
    }

    /// Whether this run is the one in a config of its own, else runs `test`
    /// there.
    fn own_config(test: &str) -> bool {
        if env::var_os(OWN_CONFIG_ENV).is_some() {
            return true;
        }
        in_own_config(&format!("{MODULE}{test}"), &[]);
        false
    }

    struct Node {
        server: TestServer,
        token: String,
    }

    impl Node {
        fn start() -> Self {
            let server = TestServer::start();
            let token = server.device_token();
            Self { server, token }
        }

        fn send(
            &self,
            method: Method,
            path: &str,
            build: impl FnOnce(RequestBuilder) -> RequestBuilder,
        ) -> (Reply, Value) {
            let reply = self.server.send(method, &self_path(path), |request| {
                build(request.bearer_auth(&self.token))
            });
            let body = serde_json::from_str(&reply.body).unwrap_or(Value::Null);
            (reply, body)
        }

        fn list(&self) -> Value {
            let (reply, body) = self.send(Method::GET, MODELS_PATH, |request| request);
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            assert!(!reply.body.contains(CANARY), "{}", reply.body);
            assert_eq!(
                reply.headers[ETAG],
                format!("\"{}\"", body[REVISION_FIELD].as_str().unwrap())
            );
            body
        }

        fn revision(&self) -> String {
            self.list()[REVISION_FIELD].as_str().unwrap().to_owned()
        }

        fn write(
            &self,
            method: Method,
            path: &str,
            revision: Option<&str>,
            body: Option<Value>,
        ) -> (Reply, Value) {
            let (reply, value) = self.send(method, path, |request| {
                let request = match body {
                    Some(body) => request.json(&body),
                    None => request,
                };
                match revision {
                    Some(revision) => request.header(IF_MATCH, format!("\"{revision}\"")),
                    None => request,
                }
            });
            assert!(!reply.body.contains(CANARY), "{}", reply.body);
            (reply, value)
        }

        fn save(&self, name: &str, draft: Value) -> (Reply, Value) {
            let revision = self.revision();
            self.write(
                Method::PUT,
                &endpoint_path(EMBEDDINGS_CLASS, name),
                Some(&revision),
                Some(draft),
            )
        }

        fn activate(&self, name: Option<&str>) -> (Reply, Value) {
            let revision = self.revision();
            self.write(
                Method::PUT,
                &active_path(EMBEDDINGS_CLASS),
                Some(&revision),
                Some(json!({ "name": name })),
            )
        }

        fn test(&self, name: &str, draft: Option<Value>) -> (Reply, Value) {
            self.write(
                Method::POST,
                &format!("{}/test", endpoint_path(EMBEDDINGS_CLASS, name)),
                None,
                draft,
            )
        }
    }

    fn endpoint_path(class: &str, name: &str) -> String {
        format!("{MODELS_PATH}/{class}/{name}")
    }

    fn active_path(class: &str) -> String {
        ACTIVE_PATH.replace("{class}", class)
    }

    fn draft(base_url: &str, api_key: Option<&str>) -> Value {
        json!({ "protocol": "openai", "base_url": base_url, "model": MODEL, "api_key": api_key })
    }

    fn listed<'a>(list: &'a Value, name: &str) -> &'a Value {
        list[EMBEDDINGS_CLASS]["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .find(|endpoint| endpoint["name"] == name)
            .unwrap_or(&Value::Null)
    }

    #[test]
    fn a_saved_endpoint_lists_its_key_state_and_never_the_key() {
        if !own_config("a_saved_endpoint_lists_its_key_state_and_never_the_key") {
            return;
        }
        let node = Node::start();
        let (base_url, _requests) = embedding_server(200, VECTOR);
        let before = node.list();
        assert_eq!(
            before[EMBEDDINGS_CLASS]["presets"]
                .as_array()
                .unwrap()
                .len(),
            EMBEDDING_PRESETS.len()
        );
        assert_eq!(
            before[DECISIONS_CLASS]["presets"].as_array().unwrap().len(),
            DECISION_PRESETS.len()
        );

        let (reply, saved) = node.save(LOCAL, draft(&base_url, Some(CANARY)));

        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        assert_eq!(saved["active"], true);
        let after = node.list();
        assert_eq!(after[REVISION_FIELD], saved[REVISION_FIELD]);
        assert_eq!(after[EMBEDDINGS_CLASS]["active"], LOCAL);
        assert_eq!(
            listed(&after, LOCAL),
            &json!({
                "name": LOCAL,
                "protocol": "openai",
                "base_url": base_url,
                "model": MODEL,
                "dimensions": null,
                "key": "stored",
                "allow_http": false,
                "preset": null,
                "source": "own",
                "problem": null,
            })
        );
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_write_needs_the_revision_it_read() {
        if !own_config("a_write_needs_the_revision_it_read") {
            return;
        }
        let node = Node::start();
        let path = endpoint_path(EMBEDDINGS_CLASS, LOCAL);
        let body = Some(draft(REMOTE_HTTP, None));

        let (missing, missing_body) = node.write(Method::PUT, &path, None, body.clone());
        let (stale, stale_body) = node.write(Method::PUT, &path, Some(STALE_REVISION), body);

        assert_eq!(missing.status, StatusCode::PRECONDITION_REQUIRED);
        assert_eq!(missing_body[KIND_FIELD], REVISION_REQUIRED_KIND);
        assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
        assert_eq!(stale_body[KIND_FIELD], STALE_KIND);
        assert!(listed(&node.list(), LOCAL).is_null());
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn plain_http_to_another_host_needs_consent() {
        if !own_config("plain_http_to_another_host_needs_consent") {
            return;
        }
        let node = Node::start();

        let (refused, refusal) = node.save(LOCAL, draft(REMOTE_HTTP, None));
        let mut consented = draft(REMOTE_HTTP, None);
        consented["allow_http"] = json!(true);
        let (saved, _) = node.save(LOCAL, consented);

        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(refusal[KIND_FIELD], PLAIN_HTTP_KIND);
        assert_eq!(saved.status, StatusCode::CREATED, "{}", saved.body);
        assert_eq!(listed(&node.list(), LOCAL)["allow_http"], true);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn choosing_and_removing_endpoints() {
        if !own_config("choosing_and_removing_endpoints") {
            return;
        }
        let node = Node::start();
        let (base_url, _requests) = embedding_server(200, VECTOR);
        node.save(LOCAL, draft(&base_url, None));
        node.save(OTHER, draft(&base_url, None));

        let (chosen, _) = node.activate(Some(OTHER));
        assert_eq!(chosen.status, StatusCode::OK, "{}", chosen.body);
        assert_eq!(node.list()[EMBEDDINGS_CLASS]["active"], OTHER);
        let (unknown, _) = node.activate(Some(CANARY));
        assert_eq!(unknown.status, StatusCode::NOT_FOUND);
        let revision = node.revision();
        let (removed, body) = node.write(
            Method::DELETE,
            &endpoint_path(EMBEDDINGS_CLASS, OTHER),
            Some(&revision),
            None,
        );
        assert_eq!(removed.status, StatusCode::OK, "{}", removed.body);
        assert_eq!(body["deactivated"], true);
        let list = node.list();
        assert_eq!(list[EMBEDDINGS_CLASS]["active"], Value::Null);
        assert!(listed(&list, OTHER).is_null());
        node.activate(Some(LOCAL));
        let (off, _) = node.activate(None);
        assert_eq!(off.status, StatusCode::OK);
        assert_eq!(node.list()[EMBEDDINGS_CLASS]["active"], Value::Null);
        let revision = node.revision();
        let (gone, _) = node.write(
            Method::DELETE,
            &endpoint_path(EMBEDDINGS_CLASS, OTHER),
            Some(&revision),
            None,
        );
        assert_eq!(gone.status, StatusCode::NOT_FOUND);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_test_reports_the_configured_model_and_the_width() {
        if !own_config("a_test_reports_the_configured_model_and_the_width") {
            return;
        }
        let node = Node::start();
        let (passing, requests) = embedding_server(200, VECTOR);
        let (failing, _refusals) = embedding_server(REFUSED_STATUS, UNAUTHORIZED);
        node.save(LOCAL, draft(&passing, Some(CANARY)));
        node.save(OTHER, draft(&failing, None));

        let (passed, body) = node.test(LOCAL, None);
        let (failed, reason) = node.test(OTHER, None);

        assert_eq!(passed.status, StatusCode::OK, "{}", passed.body);
        assert_eq!(body["outcome"], "passed");
        assert_eq!(body["model"], MODEL);
        assert_eq!(body["width"], VECTOR_WIDTH);
        assert_eq!(requests.recv().unwrap().as_deref(), Some(CANARY));
        assert_eq!(failed.status, StatusCode::OK, "{}", failed.body);
        assert_eq!(reason["outcome"], "failed");
        assert!(
            reason["reason"]
                .as_str()
                .unwrap()
                .contains(&REFUSED_STATUS.to_string()),
            "{reason}"
        );
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_changed_address_never_tests_with_the_saved_key() {
        if !own_config("a_changed_address_never_tests_with_the_saved_key") {
            return;
        }
        let node = Node::start();
        let (saved_at, _saved_requests) = embedding_server(200, VECTOR);
        let (moved_to, moved_requests) = embedding_server(200, VECTOR);
        node.save(LOCAL, draft(&saved_at, Some(CANARY)));

        let (refused, refusal) = node.test(LOCAL, Some(draft(&moved_to, None)));
        let (keyed, body) = node.test(LOCAL, Some(draft(&moved_to, Some(OTHER_KEY))));

        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(refusal[KIND_FIELD], KEY_REQUIRED_KIND);
        assert_eq!(keyed.status, StatusCode::OK, "{}", keyed.body);
        assert_eq!(body["outcome"], "passed");
        assert_eq!(moved_requests.recv().unwrap().as_deref(), Some(OTHER_KEY));
        assert!(moved_requests.try_recv().is_err());
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn an_endpoint_runs_one_test_at_a_time() {
        let tests = ModelTests::default();

        let first = tests.start(Class::Embeddings, LOCAL).unwrap();

        assert!(tests.start(Class::Embeddings, LOCAL).is_none());
        assert!(tests.start(Class::Embeddings, OTHER).is_some());
        assert!(tests.start(Class::Decisions, LOCAL).is_some());
        assert!(tests.start(Class::Embeddings, LOCAL).is_none());
        drop(first);
        assert!(tests.start(Class::Embeddings, LOCAL).is_some());
    }

    #[test]
    fn a_second_test_of_a_running_one_is_refused() {
        if !own_config("a_second_test_of_a_running_one_is_refused") {
            return;
        }
        let node = Node::start();
        let (held, arrived, release) = held_server(200, VECTOR, true);
        let (free, _requests) = embedding_server(200, VECTOR);
        node.save(LOCAL, draft(&held, None));
        node.save(OTHER, draft(&free, None));

        thread::scope(|scope| {
            let running = scope.spawn(|| node.test(LOCAL, None));
            arrived.recv().unwrap();
            let (refused, refusal) = node.test(LOCAL, None);
            let (unrelated, _) = node.test(OTHER, None);
            release.send(()).unwrap();
            let (first, _) = running.join().unwrap();

            assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
            assert_eq!(refusal[KIND_FIELD], TEST_RUNNING_KIND);
            assert_eq!(unrelated.status, StatusCode::OK, "{}", unrelated.body);
            assert_eq!(first.status, StatusCode::OK, "{}", first.body);
        });
        release.send(()).unwrap();
        let (again, body) = node.test(LOCAL, None);
        assert_eq!(again.status, StatusCode::OK, "{}", again.body);
        assert_eq!(body["outcome"], "passed");
        println!("{OWN_CONFIG_DONE}");
    }

    #[test_case(Method::PUT ; "a_save")]
    #[test_case(Method::DELETE ; "a_removal")]
    fn a_class_the_node_has_no_models_of_is_refused(method: Method) {
        let node = Node::start();

        let (reply, body) = node.write(
            method,
            &endpoint_path(UNKNOWN_CLASS_SEGMENT, LOCAL),
            Some(STALE_REVISION),
            Some(draft(REMOTE_HTTP, None)),
        );

        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
        assert_eq!(body[KIND_FIELD], UNKNOWN_CLASS_KIND);
    }
}
