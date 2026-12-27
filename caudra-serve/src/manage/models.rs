//! `manage/models`: the decision and embedding endpoints of the node's
//! `providers.toml`, which `/login` and `/model` in its TUI edit, and the
//! one of each class in use. `GET manage/models` lists them with presets to
//! add from, `PUT` and `DELETE manage/models/{class}/{name}` save and remove
//! one, `PUT manage/models/{class}` picks one or none, `POST
//! manage/models/{class}/{name}/test` sends it one fixed request, and `POST
//! manage/models/{class}/{name}/available` asks its server for its models.
//! Each write names the revision it read in `If-Match`. A key goes one way:
//! a write takes it, and no answer or log carries it back.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use caudra_agent::decisions::{preset_def, test_decision_endpoint};
use caudra_agent::embeddings::test_embedding_endpoint;
use caudra_agent::named_endpoints::{
    self, Committed, DecisionEndpoints, EmbeddingEndpoints, EndpointClass, EndpointsError,
    KeyInput, Lapse, Snapshot,
};
use caudra_config::api_key::ApiKeySetting;
use caudra_config::atomic_file::{AtomicFileError, Locking};
use caudra_config::decisions::{
    DECISION_PRESETS, DecisionEndpointDef, DecisionPreset, DecisionProtocol,
};
use caudra_config::embeddings::{
    EMBEDDING_PRESETS, EmbeddingEndpointDef, EmbeddingPreset, EmbeddingProtocol,
};
use caudra_config::migration::MigrationError;
use caudra_config::named_endpoint::{Destination, KeyOrigin};
use caudra_config::providers::{
    ApiKeyState, EndpointTable, ProvidersConfig, ProvidersFile, ProvidersFileError, all_builtins,
    hub_defined,
};
use caudra_config::settings::Applies;
use caudra_link::control::ModelClass;
use caudra_providers::endpoint_models::ListedModel;
use caudra_providers::endpoint_usage::EndpointOwnership;
use caudra_providers::provider::{provider_known, usage_provider_name};
use caudra_providers::provider_accounts::hub::lent_endpoints;
use caudra_storage::StateDir;
use caudra_storage::active_endpoint::EndpointSelection;
use caudra_storage::endpoint_usage::UsageClass;
use caudra_storage::provider_accounts::list_provider_accounts;
use futures_lite::future;
use http::{HeaderMap, StatusCode};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use tokio::task;
use url::Url;

use super::providers::hub_links;
use super::{LOCK_UNAVAILABLE_KIND, ManageGuard, ManageRefusal};
use crate::link::LinkHub;
use crate::node::NodeState;
use crate::precondition::{STALE_KIND, if_match, refused, with_etag};

pub(crate) const MODELS_PATH: &str = "/manage/models";
pub(crate) const CLASS_PATH: &str = "/manage/models/{class}";
pub(crate) const ENDPOINT_PATH: &str = "/manage/models/{class}/{name}";
pub(crate) const TEST_PATH: &str = "/manage/models/{class}/{name}/test";
pub(crate) const RENAME_PATH: &str = "/manage/models/{class}/{name}/rename";
pub(crate) const AVAILABLE_PATH: &str = "/manage/models/{class}/{name}/available";
/// The operations [`super::Capabilities`] lists for these routes.
pub(super) const READ_OPERATION: &str = "models.read";
pub(super) const WRITE_OPERATION: &str = "models.write";
pub(super) const TEST_OPERATION: &str = "models.test";
pub(super) const AVAILABLE_OPERATION: &str = "models.available";
const DECISIONS_CLASS: &str = "decisions";
const EMBEDDINGS_CLASS: &str = "embeddings";
/// What starts an `{env:}` or `{file:}` reference in a written value.
const REFERENCE_START: char = '{';
/// What a base URL shown to a browser never holds: a user name or password,
/// a query, or a fragment.
const HIDDEN_URL_PARTS: [char; 3] = ['@', '?', '#'];
const REVISION_REQUIRED: &str = "Send the revision the models were read at in If-Match";
const STALE: &str =
    "The models changed since they were read. Read them again and make the change again";
const UNKNOWN_CLASS: &str = "Models come in two classes: decisions and embeddings";
const UNKNOWN_CLASS_KIND: &str = "unknown_class";
const UNKNOWN_ENDPOINT: &str = "This node has no endpoint of that name";
const UNKNOWN_ENDPOINT_KIND: &str = "unknown_endpoint";
const INVALID_BODY: &str = "Send the endpoint's protocol, base URL and model";
const INVALID_ACTIVE: &str = "Send {\"active\": name}, or {\"active\": null} to use none";
const INVALID_BODY_KIND: &str = "invalid_body";
const INVALID_KIND: &str = "invalid";
const KEY_AND_KEYLESS: &str = "Send a key or keyless, not both";
const PLAIN_HTTP: &str = "This address sends text and the key without encryption. Allow plain HTTP to save it, and only over a network you trust";
const PLAIN_HTTP_KIND: &str = "plain_http";
const KEY_REQUIRED: &str = "Enter the key for the changed address, or save it without a key. The saved key only goes to the address it was saved for";
const KEY_REQUIRED_KIND: &str = "key_required";
const TEST_RUNNING: &str = "A test of this endpoint is still running";
const TEST_RUNNING_KIND: &str = "test_running";
const UNREADABLE: &str = "This node's providers.toml does not load, so its models cannot be changed here. Fix it on the node";
const UNREADABLE_KIND: &str = "providers_unreadable";
const PENDING: &str = "This node's providers.toml waits for a format upgrade. Run caudra once on the node, then try again";
const PENDING_KIND: &str = "migration_pending";
const REFERENCE: &str =
    "An {env:} or {file:} reference in this endpoint does not expand on the node. Fix it there";
const REFERENCE_KIND: &str = "reference";
const LOCK_UNAVAILABLE: &str =
    "This node could not lock its models against other editors, so nothing was saved. Try again";
const WRITE_FAILED: &str = "The node could not save the change";
const WRITE_FAILED_KIND: &str = "write_failed";
const NOT_SAVED: &str = "model change not saved";
const UNKNOWN_PROTOCOL: &str = "This class of endpoint does not speak that protocol";
const LENT_NAME: &str = "The hub lends an endpoint by this name. Choose another name";
const LEASE_ENDED: &str = "The hub lends this endpoint, but its key lease ended. It is used again once the hub lends the key";
const NAME_TAKEN: &str = "This node has an endpoint of its own by this name, so the hub's is not used. Rename or remove the node's own to use the hub's";
const NAME_TAKEN_KIND: &str = "name_taken";
const LENT_ENDPOINT: &str = "The hub lends this endpoint, so it cannot be removed here. Uncheck it under Hub models instead";
const LENT_ENDPOINT_KIND: &str = "lent_endpoint";
const INVALID_RENAME: &str = "Send {\"to\": name}";
const NAME_IN_USE: &str =
    "This node has an endpoint of this kind by that name. Choose another name";
const NAME_IN_USE_KIND: &str = "name_in_use";
const LENT_RENAME: &str = "The hub lends this endpoint, so only the hub can rename it";
const PARTLY_RENAMED: &str =
    "The node stopped partway through the rename. Rename it again to finish";
const PARTLY_RENAMED_KIND: &str = "partly_renamed";
const MISSING_REASON: &str = "missing";
const LEASE_ENDED_REASON: &str = "lease_ended";
const NAME_TAKEN_REASON: &str = "name_taken";
const HIDDEN_BASE_URL: &str = "Its base URL holds a user name, password, query or fragment, or does not parse, so it is not shown here. Enter it again.";
const UNKNOWN_USAGE_PROVIDER: &str =
    "This node has no provider by that name. Choose one from the list, or Automatic";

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

    const fn wire(self) -> ModelClass {
        match self {
            Self::Decisions => ModelClass::Decisions,
            Self::Embeddings => ModelClass::Embeddings,
        }
    }

    const fn usage(self) -> UsageClass {
        match self {
            Self::Decisions => UsageClass::Decisions,
            Self::Embeddings => UsageClass::Embeddings,
        }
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
    /// The providers an endpoint's spend can count under.
    usage_providers: Vec<UsageProvider>,
}

#[derive(Serialize)]
struct UsageProvider {
    slug: String,
    name: String,
}

#[derive(Serialize)]
struct ClassReply {
    active: Option<String>,
    /// Whether `active` is the node's own or the hub's, which never stands
    /// in for the other.
    #[serde(skip_serializing_if = "Option::is_none")]
    active_source: Option<EndpointSource>,
    /// Why the endpoint `active` names is not used, so the class is off.
    #[serde(skip_serializing_if = "Option::is_none")]
    lapsed: Option<Lapsed>,
    applies: Applies,
    protocols: Vec<String>,
    endpoints: Vec<Listed>,
    presets: Vec<Preset>,
    /// Whether a typed key that is an `{env:NAME}` or `{file:PATH}`
    /// reference is written as one, which older nodes save as the key.
    key_references: bool,
}

/// An endpoint as `providers.toml` writes it, its references unexpanded.
#[derive(Serialize)]
struct Listed {
    name: String,
    protocol: String,
    /// `None` when it could carry a secret, which [`HIDDEN_BASE_URL`] says.
    base_url: Option<String>,
    model: String,
    dimensions: Option<u32>,
    key: KeyState,
    /// The `api_key` as written when it holds no key to hide: one whole
    /// reference, or `""` for no key.
    api_key_text: Option<String>,
    allow_http: bool,
    /// The preset whose server it calls, `None` for one of its own.
    preset: Option<String>,
    source: EndpointSource,
    /// Why the table does not resolve, so nothing can use it.
    problem: Option<String>,
    /// The provider its `usage_provider` names, as written.
    usage_provider: Option<String>,
    /// The provider its spend counts under without a `usage_provider`.
    default_usage_provider: Option<String>,
    /// On a hub, the nodes it lends one of its own endpoints to.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    lent_to: Vec<String>,
}

/// An active endpoint nothing can call now: where it was chosen from no
/// longer defines it, [`MISSING_REASON`], the hub lends it with no key now,
/// [`LEASE_ENDED_REASON`], or the hub's took a name the node now defines,
/// [`NAME_TAKEN_REASON`].
#[derive(Serialize)]
struct Lapsed {
    name: String,
    reason: &'static str,
}

/// What every listed endpoint shares, whatever its class.
struct Common {
    base_url: Option<String>,
    key: KeyState,
    api_key_text: Option<String>,
    preset: Option<String>,
    problem: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum KeyState {
    Stored,
    Env,
    /// Leased by the hub, in memory only.
    Hub,
    /// The hub lends it with a key, but holds no lease of it now.
    LeaseEnded,
    None,
}

/// Where an endpoint is defined: the node's own `providers.toml`, or one
/// the hub lends.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum EndpointSource {
    #[default]
    Own,
    Hub,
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
    /// The provider an endpoint from it counts its spend under.
    usage_provider: Option<&'static str>,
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
    /// Blank keeps the stored key while the address stays, and text holding
    /// an `{env:}` or `{file:}` reference is written as `api_key`.
    #[serde(default)]
    api_key: Option<String>,
    /// Drops the stored key and writes `api_key = ""`, for a server that
    /// takes none.
    #[serde(default)]
    keyless: bool,
    /// The preset a new endpoint starts from. A preset's variable applies at
    /// its own server unwritten, so only older clients' requests name it.
    #[serde(default)]
    #[expect(dead_code, reason = "accepted from clients that still send it")]
    preset: Option<IgnoredAny>,
    /// The provider its spend counts under, `null` or blank to infer it.
    /// Absent keeps the saved one, as a client that predates the field sends.
    #[serde(default, deserialize_with = "sent")]
    usage_provider: Option<Option<String>>,
}

impl Draft {
    fn key(&self) -> Result<KeyInput<'_>, Refusal> {
        match (KeyInput::typed(self.api_key.as_deref()), self.keyless) {
            (KeyInput::Given(_) | KeyInput::Reference(_), true) => {
                Err(Refusal::Invalid(KEY_AND_KEYLESS.to_owned()))
            }
            (_, true) => Ok(KeyInput::Keyless),
            (key, false) => Ok(key),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Activate {
    #[serde(deserialize_with = "present")]
    active: Option<String>,
    /// Whether `active` names the node's own or the hub's.
    #[serde(default)]
    source: EndpointSource,
}

/// An `Option` that must be sent, as `null` when it is `None`.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Option::deserialize(deserializer)
}

/// A field that was sent, as `null` when it is `None`.
fn sent<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Option<String>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rename {
    to: String,
}

/// The models after a rename, with whether the renamed endpoint is the one
/// in use.
#[derive(Serialize)]
struct Renamed {
    #[serde(flatten)]
    models: ModelsReply,
    active: bool,
    applies: Applies,
}

#[derive(Serialize)]
struct Activated {
    revision: String,
    active: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    active_source: Option<EndpointSource>,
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

/// The models an endpoint's server lists for its class, the suggested ones
/// first.
#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum Available {
    Listed { models: Vec<ListedModel> },
    Failed { reason: String },
}

/// Why a request changed nothing.
enum Refusal {
    Stale,
    Unknown,
    Invalid(String),
    PlainHttp,
    KeyRequired,
    TestRunning,
    NameTaken,
    LentEndpoint,
    NameInUse,
    LentRename,
    PartlyRenamed,
    LockUnavailable,
    File(Box<ProvidersFileError>),
    Managing(Box<ManageRefusal>),
    Failed(String),
}

impl Refusal {
    fn file(error: ProvidersFileError) -> Self {
        Self::File(Box::new(error))
    }
}

impl From<EndpointsError> for Refusal {
    fn from(error: EndpointsError) -> Self {
        match error {
            EndpointsError::Stale => Self::Stale,
            EndpointsError::KeyRequired => Self::KeyRequired,
            EndpointsError::Unknown { .. } => Self::Unknown,
            EndpointsError::LeaseEnded { .. } => Self::Invalid(LEASE_ENDED.to_owned()),
            EndpointsError::NameTaken { .. } => Self::NameTaken,
            EndpointsError::Lent { .. } => Self::LentEndpoint,
            EndpointsError::Exists { .. } => Self::NameInUse,
            EndpointsError::LentName { .. } => Self::Invalid(LENT_NAME.to_owned()),
            EndpointsError::LentRename { .. } => Self::LentRename,
            error @ EndpointsError::PartlyRenamed { .. } => {
                tracing::error!(%error, "a model endpoint rename stopped partway");
                Self::PartlyRenamed
            }
            EndpointsError::Invalid(message) => Self::Invalid(message),
            EndpointsError::Providers(error) => Self::file(error),
            EndpointsError::Lock(error) => {
                tracing::warn!(%error, "{NOT_SAVED}: the model endpoints could not be locked");
                Self::LockUnavailable
            }
            error @ (EndpointsError::Credential { .. }
            | EndpointsError::ActiveRow { .. }
            | EndpointsError::Lending(_)
            | EndpointsError::Usage { .. }
            | EndpointsError::Pending(_)) => Self::Failed(error.to_string()),
        }
    }
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(MODELS_PATH, get(read))
        .route(CLASS_PATH, put(activate))
        .route(ENDPOINT_PATH, put(upsert).delete(remove))
        .route(RENAME_PATH, post(rename))
        .route(TEST_PATH, post(test))
        .route(AVAILABLE_PATH, post(available))
}

async fn read(State(state): State<Arc<NodeState>>) -> Response {
    let state_dir = state.state_dir.clone();
    let links = hub_links(&state);
    blocking(move || {
        let reply = models_reply(&state_dir, links.as_deref())?;
        Ok(with_etag(&reply.revision.clone(), Json(reply)))
    })
    .await
}

fn models_reply(state_dir: &StateDir, links: Option<&LinkHub>) -> Result<ModelsReply, Refusal> {
    let snapshot = named_endpoints::snapshot(state_dir)?;
    let config = usage_config(&snapshot.file);
    let resolved = resolved_usage_config(&snapshot.file, &config);
    let configs = UsageConfigs {
        written: &config,
        resolved: &resolved,
    };
    let decisions = class_reply(Class::Decisions, &snapshot, configs, state_dir, links);
    let embeddings = class_reply(Class::Embeddings, &snapshot, configs, state_dir, links);
    let named = [&decisions, &embeddings]
        .into_iter()
        .flat_map(|reply| &reply.endpoints)
        .flat_map(|listed| [&listed.usage_provider, &listed.default_usage_provider])
        .flatten()
        .cloned();
    Ok(ModelsReply {
        usage_providers: usage_providers(&config, state_dir, named),
        decisions,
        embeddings,
        revision: snapshot.revision,
    })
}

/// The providers `file` writes and the managing hub defines, which a
/// `usage_provider` may name besides the built-ins.
fn usage_config(file: &ProvidersFile) -> ProvidersConfig {
    let mut config = file.written().clone();
    for (slug, def) in hub_defined() {
        config.providers.entry(slug).or_insert(def);
    }
    config
}

/// [`usage_config`] with every reference expanded, as usage reports read
/// it, else `written` while one does not resolve.
fn resolved_usage_config(file: &ProvidersFile, written: &ProvidersConfig) -> ProvidersConfig {
    match file.resolved() {
        Ok(mut config) => {
            for (slug, def) in hub_defined() {
                config.providers.entry(slug).or_insert(def);
            }
            config
        }
        Err(error) => {
            tracing::debug!(%error, "a providers.toml reference does not resolve, so usage providers are inferred from the file as written");
            written.clone()
        }
    }
}

/// The providers config as the file writes it, which a listing shows, and
/// with its references expanded, which says where an address leads.
#[derive(Clone, Copy)]
struct UsageConfigs<'a> {
    written: &'a ProvidersConfig,
    resolved: &'a ProvidersConfig,
}

/// The providers `config` defines, each built-in with a saved account, and
/// the `named` ones, by name.
fn usage_providers(
    config: &ProvidersConfig,
    state_dir: &StateDir,
    named: impl Iterator<Item = String>,
) -> Vec<UsageProvider> {
    let signed_in = all_builtins()
        .into_iter()
        .map(|builtin| builtin.slug)
        .filter(|slug| list_provider_accounts(state_dir, slug).is_ok_and(|saved| !saved.is_empty()))
        .map(str::to_owned);
    let slugs: HashSet<String> = config
        .providers
        .keys()
        .cloned()
        .chain(signed_in)
        .chain(named)
        .collect();
    let mut providers: Vec<UsageProvider> = slugs
        .into_iter()
        .map(|slug| UsageProvider {
            name: usage_provider_name(&slug, config),
            slug,
        })
        .collect();
    providers.sort_by_cached_key(|provider| (provider.name.to_lowercase(), provider.slug.clone()));
    providers
}

/// `listed` with the provider its spend counts under, as written, and as
/// usage reports infer it from the expanded address.
fn counted(listed: Listed, class: Class, configs: UsageConfigs) -> Listed {
    let Some(ownership) = EndpointOwnership::of(configs.written, class.usage(), &listed.name)
    else {
        return listed;
    };
    Listed {
        default_usage_provider: EndpointOwnership::of(
            configs.resolved,
            class.usage(),
            &listed.name,
        )
        .and_then(|resolved| resolved.inferred(configs.resolved)),
        usage_provider: ownership
            .explicit
            .filter(|_| listed.source == EndpointSource::Own),
        ..listed
    }
}

/// The nodes the hub this node is, when it is one, lends its own endpoint
/// `name` of `class` to.
fn lent_to(links: Option<&LinkHub>, class: Class, name: &str) -> Vec<String> {
    let Some(links) = links else {
        return Vec::new();
    };
    links
        .hub_provider_accounts()
        .endpoint_holders(class.wire(), name)
        .unwrap_or_else(|error| {
            tracing::warn!(class = class.as_str(), endpoint = %name, %error, "could not tell which nodes the hub lends a model endpoint to");
            Vec::new()
        })
}

/// Renames the node's own endpoint `name` to the body's `to`, with its key
/// and its choice in use, and what a hub lends of it to the nodes it
/// manages, and answers the models after.
async fn rename(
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
    let Ok(Rename { to }) = serde_json::from_slice(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_RENAME, INVALID_BODY_KIND);
    };
    let state_dir = state.state_dir.clone();
    let links = hub_links(&state);
    blocking(move || {
        let to = to.trim();
        let _turn = links.as_deref().map(LinkHub::granting);
        let Committed { value, .. } = guarded(&guard, || {
            let expected = Some(expected.as_str());
            Ok(match class {
                Class::Decisions => named_endpoints::rename::<DecisionEndpoints>(
                    &state_dir,
                    expected,
                    Locking::Required,
                    &name,
                    to,
                ),
                Class::Embeddings => named_endpoints::rename::<EmbeddingEndpoints>(
                    &state_dir,
                    expected,
                    Locking::Required,
                    &name,
                    to,
                ),
            }?)
        })?;
        tracing::info!(class = class.as_str(), from = %name, %to, active = value.active, "renamed a model endpoint for the hub");
        let models = models_reply(&state_dir, links.as_deref())?;
        Ok(with_etag(
            &models.revision.clone(),
            Json(Renamed {
                models,
                active: value.active,
                applies: Applies::Now,
            }),
        ))
    })
    .await
}

fn class_reply(
    class: Class,
    snapshot: &Snapshot,
    configs: UsageConfigs,
    state_dir: &StateDir,
    links: Option<&LinkHub>,
) -> ClassReply {
    let file = &snapshot.file;
    match class {
        Class::Decisions => ClassReply {
            active: snapshot
                .active::<DecisionEndpoints>()
                .map(|active| active.name().to_owned()),
            active_source: snapshot.active::<DecisionEndpoints>().map(source_of),
            lapsed: lapsed::<DecisionEndpoints>(snapshot),
            applies: Applies::Now,
            protocols: DecisionProtocol::ALL
                .iter()
                .map(|protocol| protocol.as_str().to_owned())
                .collect(),
            endpoints: file
                .endpoints::<DecisionEndpointDef>()
                .iter()
                .map(|(name, def)| {
                    let common = common::<DecisionEndpoints>(
                        file,
                        state_dir,
                        name,
                        def,
                        DECISION_PRESETS
                            .iter()
                            .map(|preset| (preset.name, preset.protocol.as_str(), preset.base_url)),
                    );
                    Listed {
                        name: name.clone(),
                        protocol: def.protocol.as_str().to_owned(),
                        base_url: common.base_url,
                        model: def
                            .model
                            .clone()
                            .unwrap_or_else(|| def.protocol.default_model().to_owned()),
                        dimensions: None,
                        key: common.key,
                        api_key_text: common.api_key_text,
                        allow_http: def.allow_http.unwrap_or(false),
                        preset: common.preset,
                        source: EndpointSource::Own,
                        problem: common.problem,
                        usage_provider: None,
                        default_usage_provider: None,
                        lent_to: lent_to(links, class, name),
                    }
                })
                .chain(lent_endpoints().decisions.into_iter().map(|lent| {
                    let endpoint = lent.endpoint;
                    lent_row::<DecisionEndpoints>(
                        endpoint.name,
                        endpoint.protocol.as_str(),
                        endpoint.base_url.as_str(),
                        endpoint.model,
                        None,
                        endpoint.allow_http,
                        lent.keyed,
                    )
                }))
                .map(|listed| counted(listed, class, configs))
                .collect(),
            presets: DECISION_PRESETS
                .iter()
                .filter_map(|preset| {
                    Some(decision_preset(preset, preset_def(preset).ok()?.base_url))
                })
                .collect(),
            key_references: true,
        },
        Class::Embeddings => ClassReply {
            active: snapshot
                .active::<EmbeddingEndpoints>()
                .map(|active| active.name().to_owned()),
            active_source: snapshot.active::<EmbeddingEndpoints>().map(source_of),
            lapsed: lapsed::<EmbeddingEndpoints>(snapshot),
            applies: Applies::Now,
            protocols: EmbeddingProtocol::ALL
                .iter()
                .map(|protocol| protocol.as_str().to_owned())
                .collect(),
            endpoints: file
                .endpoints::<EmbeddingEndpointDef>()
                .iter()
                .map(|(name, def)| {
                    let common = common::<EmbeddingEndpoints>(
                        file,
                        state_dir,
                        name,
                        def,
                        EMBEDDING_PRESETS
                            .iter()
                            .map(|preset| (preset.name, preset.protocol.as_str(), preset.base_url)),
                    );
                    Listed {
                        name: name.clone(),
                        protocol: def.protocol.as_str().to_owned(),
                        base_url: common.base_url,
                        model: def.model.clone(),
                        dimensions: def.dimensions,
                        key: common.key,
                        api_key_text: common.api_key_text,
                        allow_http: def.allow_http.unwrap_or(false),
                        preset: common.preset,
                        source: EndpointSource::Own,
                        problem: common.problem,
                        usage_provider: None,
                        default_usage_provider: None,
                        lent_to: lent_to(links, class, name),
                    }
                })
                .chain(lent_endpoints().embeddings.into_iter().map(|lent| {
                    let endpoint = lent.endpoint;
                    lent_row::<EmbeddingEndpoints>(
                        endpoint.name,
                        endpoint.protocol.as_str(),
                        endpoint.base_url.as_str(),
                        endpoint.model,
                        endpoint.dimensions,
                        endpoint.allow_http,
                        lent.keyed,
                    )
                }))
                .map(|listed| counted(listed, class, configs))
                .collect(),
            presets: EMBEDDING_PRESETS.iter().map(embedding_preset).collect(),
            key_references: true,
        },
    }
}

const fn source_of(selection: &EndpointSelection) -> EndpointSource {
    match selection {
        EndpointSelection::Own(_) => EndpointSource::Own,
        EndpointSelection::Hub { .. } => EndpointSource::Hub,
    }
}

/// Why the endpoint active in `C` is not used now, if it is not.
fn lapsed<C: EndpointClass>(snapshot: &Snapshot) -> Option<Lapsed> {
    let selection = snapshot.active::<C>()?;
    let defined_here = snapshot
        .file
        .endpoints::<C::Def>()
        .contains_key(selection.name());
    let reason = match selection {
        EndpointSelection::Own(_) if defined_here => return None,
        EndpointSelection::Own(_) => MISSING_REASON,
        EndpointSelection::Hub { hub, name } => {
            match named_endpoints::hub_selection::<C>(hub, name, defined_here) {
                Ok(_) => return None,
                Err(Lapse::Missing) => MISSING_REASON,
                Err(Lapse::LeaseEnded) => LEASE_ENDED_REASON,
                Err(Lapse::NameTaken) => NAME_TAKEN_REASON,
            }
        }
    };
    Some(Lapsed {
        name: selection.name().to_owned(),
        reason,
    })
}

/// An endpoint the hub lends, as the hub's definition gives it: its key
/// only ever the hub's lease, gone once the lease ends.
fn lent_row<C: EndpointClass>(
    name: String,
    protocol: &str,
    base_url: &str,
    model: String,
    dimensions: Option<u32>,
    allow_http: bool,
    keyed: bool,
) -> Listed {
    let leased = !keyed || named_endpoints::lent_in_use::<C>(&name).is_some();
    Listed {
        protocol: protocol.to_owned(),
        base_url: Some(base_url.to_owned()),
        model,
        dimensions,
        key: match (keyed, leased) {
            (false, _) => KeyState::None,
            (true, true) => KeyState::Hub,
            (true, false) => KeyState::LeaseEnded,
        },
        api_key_text: None,
        allow_http,
        preset: None,
        source: EndpointSource::Hub,
        problem: (!leased).then(|| LEASE_ENDED.to_owned()),
        usage_provider: None,
        default_usage_provider: None,
        lent_to: Vec::new(),
        name,
    }
}

/// Where `def`'s key comes from, the preset whose server it calls, its base
/// URL as written when that is safe to show, and why it does not resolve.
/// It resolves from a copy with its references expanded, and nothing
/// expanded is answered.
fn common<C: EndpointClass>(
    file: &ProvidersFile,
    state_dir: &StateDir,
    name: &str,
    def: &C::Def,
    mut presets: impl Iterator<Item = (&'static str, &'static str, &'static str)>,
) -> Common {
    let destination = def.destination();
    let expanded = file.expanded::<C::Def>(name).ok().flatten();
    let base_url = shown_base_url(
        destination.base_url,
        expanded.as_ref().map(|def| def.destination().base_url),
    );
    let problem = match (&base_url, &expanded) {
        (None, _) => Some(HIDDEN_BASE_URL.to_owned()),
        (Some(_), None) => Some(REFERENCE.to_owned()),
        (Some(_), Some(expanded)) => C::resolve(expanded, name).err(),
    };
    let key = if C::load_key(state_dir, name).ok().flatten().is_some() {
        KeyState::Stored
    } else {
        configured_key(def)
    };
    Common {
        preset: presets
            .find(|&(_, protocol, base_url)| {
                Destination { protocol, base_url }.same_as(&destination)
            })
            .map(|(preset, ..)| preset.to_owned()),
        base_url,
        key,
        api_key_text: ApiKeyState::shown(def.api_key().map(ApiKeySetting::as_written))
            .map(str::to_owned),
        problem,
    }
}

/// Where `def` takes its key from when none is saved: a key `api_key`
/// writes out or reads from a file shows as saved, one a variable holds as
/// the environment's.
fn configured_key(def: &impl EndpointTable) -> KeyState {
    match def.key_origin() {
        Some(KeyOrigin::Written) => KeyState::Stored,
        Some(KeyOrigin::Variable(_)) => KeyState::Env,
        None => KeyState::None,
    }
}

/// `written` when neither it nor `expanded`, the URL its references expand
/// to, can carry a user name, password, query or fragment, and the one
/// without references parses.
fn shown_base_url(written: &str, expanded: Option<&str>) -> Option<String> {
    let clean = |url: &str| {
        !url.contains(HIDDEN_URL_PARTS)
            && Url::parse(url.trim()).is_ok_and(|url| {
                url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
    };
    let referenced = written.contains(REFERENCE_START);
    let safe = !written.contains(HIDDEN_URL_PARTS)
        && (referenced || clean(written))
        && expanded.is_none_or(clean);
    safe.then(|| written.to_owned())
}

/// `preset` at `base_url`, which the Copilot Enterprise preset takes from
/// the signed-in account.
fn decision_preset(preset: &DecisionPreset, base_url: String) -> Preset {
    Preset {
        name: preset.name.to_owned(),
        label: preset.display_name.to_owned(),
        protocol: preset.protocol.as_str().to_owned(),
        base_url,
        model: preset.model.to_owned(),
        key_url: preset.key_url.map(str::to_owned),
        keyless: false,
        dimensions: false,
        usage_provider: preset.usage_provider,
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
        keyless: preset.fallback_env.is_none(),
        dimensions: preset.takes_dimensions,
        usage_provider: preset.usage_provider,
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
        let key = draft.key()?;
        let lent = match class {
            Class::Decisions => named_endpoints::lent::<DecisionEndpoints>(&name).is_some(),
            Class::Embeddings => named_endpoints::lent::<EmbeddingEndpoints>(&name).is_some(),
        };
        if lent {
            return Err(Refusal::Invalid(LENT_NAME.to_owned()));
        }
        let Snapshot { file, revision, .. } = named_endpoints::snapshot(&state_dir)?;
        if revision != expected {
            return Err(Refusal::Stale);
        }
        let saved = guarded(&guard, || {
            let saved = match class {
                Class::Decisions => named_endpoints::save::<DecisionEndpoints>(
                    &state_dir,
                    Some(&expected),
                    Locking::Required,
                    &name,
                    decision_def(&file, &name, &draft)?,
                    key,
                )
                .map(|saved| saved.map(|saved| (saved.added, saved.active))),
                Class::Embeddings => named_endpoints::save::<EmbeddingEndpoints>(
                    &state_dir,
                    Some(&expected),
                    Locking::Required,
                    &name,
                    embedding_def(&file, &name, &draft)?,
                    key,
                )
                .map(|saved| saved.map(|saved| (saved.added, saved.active))),
            };
            Ok(saved?)
        })?;
        let Committed {
            revision,
            value: (added, active),
        } = saved;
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
                    applies: Applies::Now,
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
        let Committed { revision, value } = guarded(&guard, || {
            let expected = Some(expected.as_str());
            Ok(match class {
                Class::Decisions => named_endpoints::remove::<DecisionEndpoints>(
                    &state_dir,
                    expected,
                    Locking::Required,
                    &name,
                ),
                Class::Embeddings => named_endpoints::remove::<EmbeddingEndpoints>(
                    &state_dir,
                    expected,
                    Locking::Required,
                    &name,
                ),
            }?)
        })?;
        if !value.removed {
            return Err(Refusal::Unknown);
        }
        tracing::info!(class = class.as_str(), endpoint = %name, deactivated = value.deactivated, "removed a model endpoint for the hub");
        Ok(with_etag(
            &revision.clone(),
            Json(Removed {
                revision,
                deactivated: value.deactivated,
                applies: Applies::Now,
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
    let Ok(Activate { active, source }) = serde_json::from_slice(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_ACTIVE, INVALID_BODY_KIND);
    };
    let state_dir = state.state_dir.clone();
    blocking(move || {
        let revision = guarded(&guard, || {
            let expected = Some(expected.as_str());
            Ok(match (class, active.as_deref(), source) {
                (Class::Decisions, Some(name), EndpointSource::Hub) => {
                    named_endpoints::activate_lent::<DecisionEndpoints>(
                        &state_dir,
                        expected,
                        Locking::Required,
                        name,
                    )
                    .map(|activated| activated.revision)
                }
                (Class::Embeddings, Some(name), EndpointSource::Hub) => {
                    named_endpoints::activate_lent::<EmbeddingEndpoints>(
                        &state_dir,
                        expected,
                        Locking::Required,
                        name,
                    )
                    .map(|activated| activated.revision)
                }
                (Class::Decisions, name, _) => named_endpoints::activate::<DecisionEndpoints>(
                    &state_dir,
                    expected,
                    Locking::Required,
                    name,
                )
                .map(|activated| activated.revision),
                (Class::Embeddings, name, _) => named_endpoints::activate::<EmbeddingEndpoints>(
                    &state_dir,
                    expected,
                    Locking::Required,
                    name,
                )
                .map(|activated| activated.revision),
            }?)
        })?;
        let active_source = active.is_some().then_some(source);
        tracing::info!(
            class = class.as_str(),
            endpoint = active.as_deref(),
            source = ?active_source,
            "chose the model endpoint in use for the hub"
        );
        Ok(with_etag(
            &revision.clone(),
            Json(Activated {
                revision,
                active,
                active_source,
                applies: Applies::Now,
            }),
        ))
    })
    .await
}

/// Tests the saved endpoint `name`, or the draft the body holds, with the
/// key a save of it would keep: the one it carries, else the saved one only
/// while it keeps the address the key was saved for.
async fn test(
    State(state): State<Arc<NodeState>>,
    Path((class, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(class) = Class::of(&class) else {
        return unknown_class();
    };
    let Ok(draft) = optional_draft(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND);
    };
    let tests = Arc::clone(&state.model_tests);
    let state_dir = state.state_dir.clone();
    blocking(move || {
        let Some(_testing) = tests.start(class, &name) else {
            return Err(Refusal::TestRunning);
        };
        let file = ProvidersFile::load().map_err(Refusal::file)?;
        let draft = draft.as_ref();
        let tested = match class {
            Class::Decisions => {
                let (endpoint, key) =
                    probe::<DecisionEndpoints>(&file, &state_dir, &name, draft, decision_def)?;
                let model = endpoint.model.clone();
                match future::block_on(test_decision_endpoint(&endpoint, key.as_deref())) {
                    Ok(probe) => Tested::Passed {
                        latency_ms: millis(probe.latency),
                        model,
                        width: None,
                        probability: Some(probe.probability),
                    },
                    Err(error) => Tested::Failed {
                        reason: error.to_string(),
                    },
                }
            }
            Class::Embeddings => {
                let (endpoint, key) =
                    probe::<EmbeddingEndpoints>(&file, &state_dir, &name, draft, embedding_def)?;
                let model = endpoint.model.clone();
                match future::block_on(test_embedding_endpoint(endpoint, key.as_deref())) {
                    Ok(probe) => Tested::Passed {
                        latency_ms: millis(probe.latency),
                        model,
                        width: Some(probe.width),
                        probability: None,
                    },
                    Err(error) => Tested::Failed {
                        reason: error.to_string(),
                    },
                }
            }
        };
        Ok(Json(tested).into_response())
    })
    .await
}

/// The endpoint a test calls and the key it sends, for the saved `name` or
/// for `draft`, which `def` turns into a table.
fn probe<C: EndpointClass>(
    file: &ProvidersFile,
    state_dir: &StateDir,
    name: &str,
    draft: Option<&Draft>,
    def: impl FnOnce(&ProvidersFile, &str, &Draft) -> Result<C::Def, Refusal>,
) -> Result<(C::Endpoint, Option<String>), Refusal> {
    Ok(match draft {
        None => named_endpoints::saved_probe::<C>(file, state_dir, name)?,
        Some(draft) => named_endpoints::draft_probe::<C>(
            file,
            state_dir,
            name,
            def(file, name, draft)?,
            draft.key()?,
        )?,
    })
}

/// The models the server of the saved endpoint `name`, or of the draft the
/// body holds, lists for its class. The key follows the rule a test does,
/// and the draft's model may be blank.
async fn available(
    State(state): State<Arc<NodeState>>,
    Path((class, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(class) = Class::of(&class) else {
        return unknown_class();
    };
    let Ok(draft) = optional_draft(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND);
    };
    let state_dir = state.state_dir.clone();
    blocking(move || {
        let file = ProvidersFile::load().map_err(Refusal::file)?;
        let draft = draft.as_ref();
        let listed = match class {
            Class::Decisions => {
                listed::<DecisionEndpoints>(&file, &state_dir, &name, draft, decision_def)
            }
            Class::Embeddings => {
                listed::<EmbeddingEndpoints>(&file, &state_dir, &name, draft, embedding_def)
            }
        }?;
        Ok(Json(listed).into_response())
    })
    .await
}

fn listed<C: EndpointClass>(
    file: &ProvidersFile,
    state_dir: &StateDir,
    name: &str,
    draft: Option<&Draft>,
    def: impl FnOnce(&ProvidersFile, &str, &Draft) -> Result<C::Def, Refusal>,
) -> Result<Available, Refusal> {
    let draft = draft
        .map(|draft| Ok::<_, Refusal>((def(file, name, draft)?, draft.key()?)))
        .transpose()?;
    Ok(
        match named_endpoints::available_models::<C>(file, state_dir, name, draft)? {
            Ok(models) => Available::Listed { models },
            Err(error) => Available::Failed {
                reason: error.to_string(),
            },
        },
    )
}

/// The draft `body` holds, `None` when it is empty.
fn optional_draft(body: &[u8]) -> serde_json::Result<Option<Draft>> {
    (!body.is_empty())
        .then(|| serde_json::from_slice(body))
        .transpose()
}

fn millis(latency: Duration) -> u64 {
    u64::try_from(latency.as_millis()).unwrap_or(u64::MAX)
}

/// The decision table `draft` asks for under `name`: the image setting it
/// held before stays, and so may its `api_key`, which the save binds to its
/// address. A preset's variable applies at its own server unwritten.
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
        api_key: existing.and_then(|existing| existing.api_key.clone()),
        allow_http: None,
        images: existing.and_then(|existing| existing.images),
        usage_provider: chosen_usage_provider(
            file,
            draft,
            existing.and_then(|existing| existing.usage_provider.as_deref()),
        )?,
    };
    def.allow_http = consent(def.needs_allow_http(), &def.base_url, draft.allow_http)?;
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
        api_key: existing.and_then(|existing| existing.api_key.clone()),
        allow_http: None,
        usage_provider: chosen_usage_provider(
            file,
            draft,
            existing.and_then(|existing| existing.usage_provider.as_deref()),
        )?,
    };
    def.allow_http = consent(def.needs_allow_http(), &def.base_url, draft.allow_http)?;
    Ok(def)
}

/// The provider `draft` counts its spend under, `None` to infer it, and
/// `kept`, the endpoint's saved one, when the draft sends none. One that
/// names no provider is refused, unless it is `kept`.
fn chosen_usage_provider(
    file: &ProvidersFile,
    draft: &Draft,
    kept: Option<&str>,
) -> Result<Option<String>, Refusal> {
    let Some(chosen) = &draft.usage_provider else {
        return Ok(kept.map(str::to_owned));
    };
    let Some(slug) = chosen
        .as_deref()
        .map(str::trim)
        .filter(|slug| !slug.is_empty())
    else {
        return Ok(None);
    };
    if kept == Some(slug) || provider_known(slug, &usage_config(file)) {
        Ok(Some(slug.to_owned()))
    } else {
        Err(Refusal::Invalid(UNKNOWN_USAGE_PROVIDER.to_owned()))
    }
}

fn protocol<T: DeserializeOwned>(name: &str) -> Result<T, Refusal> {
    serde_json::from_value(Value::String(name.to_owned()))
        .map_err(|_| Refusal::Invalid(UNKNOWN_PROTOCOL.to_owned()))
}

/// `allow_http` as a table writes it: set where the address needs it, and
/// refused where it needs it and the form did not give it. An address
/// behind a reference keeps the consent the form gives, since only the node
/// sees where it leads.
fn consent(needed: bool, base_url: &str, given: bool) -> Result<Option<bool>, Refusal> {
    match (needed, given) {
        (true, true) => Ok(Some(true)),
        (true, false) => Err(Refusal::PlainHttp),
        (false, true) if base_url.contains(REFERENCE_START) => Ok(Some(true)),
        (false, _) => Ok(None),
    }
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

fn unknown_class() -> Response {
    refused(StatusCode::NOT_FOUND, UNKNOWN_CLASS, UNKNOWN_CLASS_KIND)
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
            Refusal::NameTaken => refused(StatusCode::CONFLICT, NAME_TAKEN, NAME_TAKEN_KIND),
            Refusal::LentEndpoint => {
                refused(StatusCode::CONFLICT, LENT_ENDPOINT, LENT_ENDPOINT_KIND)
            }
            Refusal::NameInUse => refused(StatusCode::CONFLICT, NAME_IN_USE, NAME_IN_USE_KIND),
            Refusal::LentRename => refused(StatusCode::CONFLICT, LENT_RENAME, LENT_ENDPOINT_KIND),
            Refusal::PartlyRenamed => refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                PARTLY_RENAMED,
                PARTLY_RENAMED_KIND,
            ),
            Refusal::LockUnavailable => refused(
                StatusCode::SERVICE_UNAVAILABLE,
                LOCK_UNAVAILABLE,
                LOCK_UNAVAILABLE_KIND,
            ),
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

/// Why `providers.toml` was not read or written. Its parse errors and the
/// values its references expand to are never repeated: either can quote a
/// key.
fn file_refusal(error: &ProvidersFileError) -> Response {
    match error {
        ProvidersFileError::File(AtomicFileError::Conflict { .. }) => Refusal::Stale.into(),
        ProvidersFileError::File(AtomicFileError::LockUnavailable { .. }) => {
            tracing::warn!("{NOT_SAVED}: providers.toml could not be locked");
            Refusal::LockUnavailable.into()
        }
        ProvidersFileError::Format(MigrationError::Pending { .. }) => {
            refused(StatusCode::CONFLICT, PENDING, PENDING_KIND)
        }
        ProvidersFileError::Invalid { .. } | ProvidersFileError::Format(_) => {
            tracing::warn!("providers.toml does not load for the models routes");
            refused(StatusCode::CONFLICT, UNREADABLE, UNREADABLE_KIND)
        }
        ProvidersFileError::Reference { table, name, .. } => {
            tracing::warn!(table = *table, endpoint = %name, "a model endpoint's reference does not expand");
            refused(StatusCode::UNPROCESSABLE_ENTITY, REFERENCE, REFERENCE_KIND)
        }
        ProvidersFileError::Read { .. }
        | ProvidersFileError::File(_)
        | ProvidersFileError::Render(_)
        | ProvidersFileError::ProviderAccounts(_) => {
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
pub(super) mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::{env, fs, thread};

    use caudra_agent::embeddings::resolve_active_embedding_endpoint;
    use caudra_config::decisions::COPILOT_ENTERPRISE_PRESET;
    use caudra_config::providers::{PROVIDERS_FILE, PROVIDERS_FORMAT, ProvidersConfig};
    use caudra_storage::paths::config_dir_path;
    use http::Method;
    use http::header::{ETAG, IF_MATCH};
    use reqwest::RequestBuilder;
    use serde_json::{Value, json};
    use test_case::test_case;

    use caudra_config::embeddings::EmbeddingEndpoint;
    use caudra_config::named_endpoint::ModelClass;
    use caudra_link::identity::{Encoded, Locator};
    use caudra_providers::AgentError;
    use caudra_providers::provider_accounts::hub::{
        HubAssignment, HubLeases, Lease, Lent, LentEndpoints, install_hub_leases,
    };
    use caudra_storage::provider_accounts::{ProviderAccountName, StoredProviderAccountHealth};

    use super::*;
    use crate::follow_provider_account_renames;
    use crate::precondition::REVISION_REQUIRED_KIND;
    use crate::test_server::{
        OWN_CONFIG_DONE, OWN_CONFIG_ENV, Reply, TestServer, in_own_config, self_path,
    };

    const MODULE: &str = "manage::models::tests::";
    const LOCAL: &str = "local";
    const OTHER: &str = "other";
    const MODEL: &str = "nomic-embed-text";
    const CANARY: &str = "sk-canary-models-7f3a";
    const DEFINITION: &str = "lent-definition";
    const MOVED_DEFINITION: &str = "moved-definition";
    const OTHER_KEY: &str = "sk-other-models-key";
    const REMOTE_HTTP: &str = "http://192.0.2.1/v1";
    const VECTOR: &str = r#"{"data": [{"embedding": [0.1, 0.2, 0.3]}]}"#;
    /// A vector from a server that names the canary as its model.
    const ECHOING_VECTOR: &str =
        r#"{"model": "sk-canary-models-7f3a", "data": [{"embedding": [0.1, 0.2, 0.3]}]}"#;
    const VECTOR_WIDTH: u64 = 3;
    const MODEL_LIST: &str = r#"{"data": [
        {"id": "unlabelled"},
        {"id": "chat", "supported_endpoints": ["/v1/chat/completions"]},
        {"id": "nomic-embed-text", "supported_endpoints": ["/v1/embeddings"], "embedding_dimensions": 3}
    ]}"#;
    const UNAUTHORIZED: &str = r#"{"error": {"message": "the key was refused"}}"#;
    const REFUSED_STATUS: u16 = 401;
    const REVISION_FIELD: &str = "revision";
    const KIND_FIELD: &str = "kind";
    const STALE_REVISION: &str = "0000";
    const AUTHORIZATION: &str = "authorization: bearer ";
    const UNKNOWN_CLASS_SEGMENT: &str = "images";
    const KEYLESS_FIELD: &str = "keyless";
    const ACTIVE_NAME: &str = "active";
    const OPENAI_PRESET: &str = "openai";
    const LENT: &str = "tunnel";
    const LENDER: &str = "hub-fingerprint";
    const HUB_SOURCE: &str = "hub";
    const RENAMED: &str = "renamed";
    const ABSENT: &str = "absent";
    const INVALID_NAME: &str = "Not a name";
    const BORROWER: &str = "node-a";
    const STALE_BORROWER: &str = "node-b";
    const BORROWED_IN: Locator = Encoded([1; 16]);
    const LENT_TO_FIELD: &str = "lent_to";

    /// An embedding server on loopback that answers every request with
    /// `status` and `body`, and hands over each request's authorization.
    pub(in crate::manage) fn embedding_server(
        status: u16,
        body: &'static str,
    ) -> (String, Receiver<Option<String>>) {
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

    pub(in crate::manage) struct Node {
        server: TestServer,
        token: String,
    }

    impl Node {
        pub(in crate::manage) fn start() -> Self {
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

        pub(in crate::manage) fn write(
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
            self.choose(json!({ "active": name }))
        }

        fn activate_lent(&self, name: &str) -> (Reply, Value) {
            self.choose(json!({ "active": name, "source": HUB_SOURCE }))
        }

        fn choose(&self, body: Value) -> (Reply, Value) {
            let revision = self.revision();
            self.write(
                Method::PUT,
                &class_path(EMBEDDINGS_CLASS),
                Some(&revision),
                Some(body),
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

        fn available(&self, name: &str, draft: Option<Value>) -> (Reply, Value) {
            self.write(
                Method::POST,
                &format!("{}/available", endpoint_path(EMBEDDINGS_CLASS, name)),
                None,
                draft,
            )
        }

        fn rename(&self, from: &str, to: &str) -> (Reply, Value) {
            let revision = self.revision();
            self.rename_at(Some(&revision), from, Some(json!({ "to": to })))
        }

        fn rename_at(
            &self,
            revision: Option<&str>,
            from: &str,
            body: Option<Value>,
        ) -> (Reply, Value) {
            let path = format!("{}/rename", endpoint_path(EMBEDDINGS_CLASS, from));
            self.write(Method::POST, &path, revision, body)
        }
    }

    fn endpoint_path(class: &str, name: &str) -> String {
        format!("{MODELS_PATH}/{class}/{name}")
    }

    fn class_path(class: &str) -> String {
        CLASS_PATH.replace("{class}", class)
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
        let presets: Vec<&str> = before[DECISIONS_CLASS]["presets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|preset| preset["name"].as_str().unwrap())
            .collect();
        let signed_out: Vec<&str> = DECISION_PRESETS
            .iter()
            .map(|preset| preset.name)
            .filter(|name| *name != COPILOT_ENTERPRISE_PRESET)
            .collect();
        assert_eq!(presets, signed_out);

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
                "api_key_text": null,
                "allow_http": false,
                "preset": null,
                "source": "own",
                "problem": null,
                "usage_provider": null,
                "default_usage_provider": null,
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
        assert!(ECHOING_VECTOR.contains(CANARY));
        let node = Node::start();
        let (passing, requests) = embedding_server(200, ECHOING_VECTOR);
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
    fn an_endpoint_offers_the_models_its_server_lists() {
        if !own_config("an_endpoint_offers_the_models_its_server_lists") {
            return;
        }
        let node = Node::start();
        let (listing, requests) = embedding_server(200, MODEL_LIST);
        let (failing, _refusals) = embedding_server(REFUSED_STATUS, UNAUTHORIZED);
        node.save(LOCAL, draft(&listing, Some(CANARY)));
        let blank = json!({ "protocol": "openai", "base_url": failing });

        let (saved, body) = node.available(LOCAL, None);
        let (moved, refusal) = node.available(LOCAL, Some(blank.clone()));
        let (unsaved, failed) = node.available(OTHER, Some(blank));

        assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
        assert_eq!(
            body,
            json!({ "outcome": "listed", "models": [
                { "id": MODEL, "suggested": true, "widths": [VECTOR_WIDTH] },
                { "id": "unlabelled", "suggested": false, "widths": [] },
            ]})
        );
        assert_eq!(requests.recv().unwrap().as_deref(), Some(CANARY));
        assert_eq!(moved.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(refusal[KIND_FIELD], KEY_REQUIRED_KIND);
        assert_eq!(unsaved.status, StatusCode::OK, "{}", unsaved.body);
        assert_eq!(failed["outcome"], "failed");
        assert!(
            failed["reason"]
                .as_str()
                .unwrap()
                .contains(&REFUSED_STATUS.to_string()),
            "{failed}"
        );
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

    #[test]
    fn a_save_at_a_changed_address_needs_a_key_or_keyless() {
        if !own_config("a_save_at_a_changed_address_needs_a_key_or_keyless") {
            return;
        }
        let node = Node::start();
        let (saved_at, _saved_requests) = embedding_server(200, VECTOR);
        let (moved_to, moved_requests) = embedding_server(200, VECTOR);
        node.save(LOCAL, draft(&saved_at, Some(CANARY)));

        let (refused, refusal) = node.save(LOCAL, draft(&moved_to, None));
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(refusal[KIND_FIELD], KEY_REQUIRED_KIND);
        assert_eq!(listed(&node.list(), LOCAL)["base_url"], saved_at.as_str());

        let mut keyless = draft(&moved_to, None);
        keyless[KEYLESS_FIELD] = json!(true);
        let (saved, _) = node.save(LOCAL, keyless);
        assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
        assert_eq!(listed(&node.list(), LOCAL)["key"], "none");
        let (tested, body) = node.test(LOCAL, None);
        assert_eq!(tested.status, StatusCode::OK, "{}", tested.body);
        assert_eq!(body["outcome"], "passed");
        assert_eq!(moved_requests.recv().unwrap(), None);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_presets_variable_never_follows_a_new_endpoint_to_another_server() {
        let preset = EmbeddingPreset::find(OPENAI_PRESET).unwrap();
        let variable = preset.fallback_env.unwrap();
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            in_own_config(
                &format!(
                    "{MODULE}a_presets_variable_never_follows_a_new_endpoint_to_another_server"
                ),
                &[(variable, CANARY)],
            );
            return;
        }
        let node = Node::start();
        let (elsewhere, requests) = embedding_server(200, VECTOR);
        let mut from_preset = draft(&elsewhere, None);
        from_preset["preset"] = json!(preset.name);

        let (saved, _) = node.save(LOCAL, from_preset.clone());
        let (draft_test, _) = node.test(OTHER, Some(from_preset));
        let (saved_test, _) = node.test(LOCAL, None);

        assert_eq!(saved.status, StatusCode::CREATED, "{}", saved.body);
        assert_eq!(listed(&node.list(), LOCAL)["key"], "none");
        assert_eq!(draft_test.status, StatusCode::OK, "{}", draft_test.body);
        assert_eq!(saved_test.status, StatusCode::OK, "{}", saved_test.body);
        assert_eq!(requests.recv().unwrap(), None);
        assert_eq!(requests.recv().unwrap(), None);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_key_change_alone_moves_the_revision() {
        if !own_config("a_key_change_alone_moves_the_revision") {
            return;
        }
        let node = Node::start();
        let (base_url, _requests) = embedding_server(200, VECTOR);
        node.save(LOCAL, draft(&base_url, Some(CANARY)));
        let before = node.revision();
        let path = endpoint_path(EMBEDDINGS_CLASS, LOCAL);

        let (rekeyed, body) = node.write(
            Method::PUT,
            &path,
            Some(&before),
            Some(draft(&base_url, Some(OTHER_KEY))),
        );
        let (stale, refusal) = node.write(
            Method::PUT,
            &path,
            Some(&before),
            Some(draft(&base_url, Some(CANARY))),
        );

        assert_eq!(rekeyed.status, StatusCode::OK, "{}", rekeyed.body);
        assert_ne!(body[REVISION_FIELD], before.as_str());
        assert_eq!(node.revision(), body[REVISION_FIELD].as_str().unwrap());
        assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
        assert_eq!(refusal[KIND_FIELD], STALE_KIND);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn an_endpoint_named_active_is_managed_like_any_other() {
        if !own_config("an_endpoint_named_active_is_managed_like_any_other") {
            return;
        }
        let node = Node::start();
        let (base_url, _requests) = embedding_server(200, VECTOR);
        node.save(OTHER, draft(&base_url, None));

        let (saved, _) = node.save(ACTIVE_NAME, draft(&base_url, None));
        let (chosen, _) = node.activate(Some(ACTIVE_NAME));
        let revision = node.revision();
        let (unnamed, refusal) = node.write(
            Method::PUT,
            &class_path(EMBEDDINGS_CLASS),
            Some(&revision),
            Some(json!({})),
        );

        assert_eq!(saved.status, StatusCode::CREATED, "{}", saved.body);
        assert_eq!(chosen.status, StatusCode::OK, "{}", chosen.body);
        assert_eq!(unnamed.status, StatusCode::BAD_REQUEST);
        assert_eq!(refusal[KIND_FIELD], INVALID_BODY_KIND);
        assert_eq!(node.list()[EMBEDDINGS_CLASS]["active"], ACTIVE_NAME);
        let (removed, body) = node.write(
            Method::DELETE,
            &endpoint_path(EMBEDDINGS_CLASS, ACTIVE_NAME),
            Some(&revision),
            None,
        );
        assert_eq!(removed.status, StatusCode::OK, "{}", removed.body);
        assert_eq!(body["deactivated"], true);
        assert!(listed(&node.list(), ACTIVE_NAME).is_null());
        println!("{OWN_CONFIG_DONE}");
    }

    fn write_providers(text: &str) {
        let path = config_dir_path().unwrap().join(PROVIDERS_FILE);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let version = PROVIDERS_FORMAT.latest;
        fs::write(path, format!("version = {version}\n{text}")).unwrap();
    }

    #[test]
    fn a_saved_base_url_that_could_carry_a_secret_is_never_shown() {
        if !own_config("a_saved_base_url_that_could_carry_a_secret_is_never_shown") {
            return;
        }
        write_providers(&format!(
            "[embeddings.{LOCAL}]\nprotocol = \"openai\"\nbase_url = \"https://user:{CANARY}@embeddings.example.test/v1\"\nmodel = \"{MODEL}\"\n\n[embeddings.{OTHER}]\nprotocol = \"openai\"\nbase_url = \"https://embeddings.example.test/v1?token={CANARY}\"\nmodel = \"{MODEL}\"\n"
        ));
        let node = Node::start();

        let list = node.list();

        for name in [LOCAL, OTHER] {
            assert_eq!(listed(&list, name)["base_url"], Value::Null);
            assert_eq!(listed(&list, name)["problem"], HIDDEN_BASE_URL);
        }
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn an_endpoint_counts_its_usage_under_the_provider_it_names_or_shares_an_address_with() {
        const PROVIDER: &str = "ninfer-4090";
        const USAGE_PROVIDER: &str = "usage_provider";
        const ABSENT_KEEPS: &str = "a save without usage_provider must keep the saved one";
        const NULL_CLEARS: &str = "a save with a null usage_provider must infer it again";
        if !own_config(
            "an_endpoint_counts_its_usage_under_the_provider_it_names_or_shares_an_address_with",
        ) {
            return;
        }
        let (base_url, _requests) = embedding_server(200, VECTOR);
        write_providers(&format!(
            "[{PROVIDER}]\nprotocol = \"openai\"\nbase_url = \"{base_url}\"\n\n[embeddings.{LOCAL}]\nprotocol = \"openai\"\nbase_url = \"{base_url}\"\nmodel = \"{MODEL}\"\n"
        ));
        let node = Node::start();
        let inferred = node.list();
        let named = |usage_provider: &str| json!({ "protocol": "openai", "base_url": base_url, "model": MODEL, "keyless": true, USAGE_PROVIDER: usage_provider });

        let (unknown, unknown_body) = node.save(LOCAL, named("nowhere"));
        let (saved, _) = node.save(LOCAL, named(PROVIDER));
        let after_named = node.list();
        let mut without = named(PROVIDER);
        without.as_object_mut().unwrap().remove(USAGE_PROVIDER);
        let (resaved, _) = node.save(LOCAL, without);
        let after_absent = node.list();
        let mut cleared = named(PROVIDER);
        cleared[USAGE_PROVIDER] = Value::Null;
        node.save(LOCAL, cleared);
        let after_null = node.list();

        assert_eq!(listed(&inferred, LOCAL)[USAGE_PROVIDER], Value::Null);
        assert_eq!(listed(&inferred, LOCAL)["default_usage_provider"], PROVIDER);
        assert!(
            inferred["usage_providers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|provider| provider["slug"] == PROVIDER),
            "{inferred}"
        );
        assert_eq!(
            unknown.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            unknown.body
        );
        assert_eq!(unknown_body["error"], UNKNOWN_USAGE_PROVIDER);
        assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
        assert_eq!(listed(&after_named, LOCAL)[USAGE_PROVIDER], PROVIDER);
        assert_eq!(resaved.status, StatusCode::OK, "{}", resaved.body);
        assert_eq!(
            listed(&after_absent, LOCAL)[USAGE_PROVIDER],
            PROVIDER,
            "{ABSENT_KEEPS}"
        );
        assert_eq!(
            listed(&after_null, LOCAL)[USAGE_PROVIDER],
            Value::Null,
            "{NULL_CLEARS}"
        );
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_referenced_endpoint_lists_and_saves_as_written() {
        const VARIABLE: &str = "CAUDRA_TEST_MODELS_BASE_URL";
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            let (base_url, _requests) = embedding_server(200, VECTOR);
            in_own_config(
                &format!("{MODULE}a_referenced_endpoint_lists_and_saves_as_written"),
                &[(VARIABLE, &base_url)],
            );
            return;
        }
        let base_url = env::var(VARIABLE).unwrap();
        let reference = format!("{{env:{VARIABLE}}}");
        write_providers(&format!(
            "[embeddings.{LOCAL}]\nprotocol = \"openai\"\nbase_url = \"{reference}\"\nmodel = \"{MODEL}\"\n"
        ));
        let node = Node::start();
        let listed_before = listed(&node.list(), LOCAL).clone();
        let (tested, body) = node.test(LOCAL, None);
        let (saved, _) = node.save(LOCAL, draft(&reference, Some(CANARY)));

        assert_eq!(listed_before["base_url"], reference.as_str());
        assert_eq!(listed_before["problem"], Value::Null);
        assert_eq!(tested.status, StatusCode::OK, "{}", tested.body);
        assert_eq!(body["outcome"], "passed", "{body}");
        assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
        let written = fs::read_to_string(config_dir_path().unwrap().join(PROVIDERS_FILE)).unwrap();
        assert!(written.contains(&reference), "{written}");
        assert!(!written.contains(&base_url), "{written}");
        assert!(!written.contains(CANARY), "{written}");
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_referenced_address_counts_under_the_provider_it_expands_to() {
        const VARIABLE: &str = "CAUDRA_TEST_MODELS_USAGE_BASE_URL";
        const PROVIDER: &str = "ninfer-4090";
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            let (base_url, _requests) = embedding_server(200, VECTOR);
            in_own_config(
                &format!("{MODULE}a_referenced_address_counts_under_the_provider_it_expands_to"),
                &[(VARIABLE, &base_url)],
            );
            return;
        }
        let base_url = env::var(VARIABLE).unwrap();
        let reference = format!("{{env:{VARIABLE}}}");
        write_providers(&format!(
            "[{PROVIDER}]\nprotocol = \"openai\"\nbase_url = \"{base_url}\"\n\n[embeddings.{LOCAL}]\nprotocol = \"openai\"\nbase_url = \"{reference}\"\nmodel = \"{MODEL}\"\n"
        ));

        let list = Node::start().list();

        assert_eq!(
            listed(&list, LOCAL)["default_usage_provider"],
            PROVIDER,
            "{list}"
        );
        assert_eq!(listed(&list, LOCAL)["base_url"], reference.as_str());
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

    /// A hub that lends this node one embedding endpoint, keyed, as
    /// `definition` defines it, while `lending` holds, and its key, leased
    /// for [`DEFINITION`], while `key` does.
    struct LendingHub {
        endpoint: Mutex<EmbeddingEndpoint>,
        definition: Mutex<&'static str>,
        lending: Mutex<bool>,
        key: Mutex<Option<String>>,
    }

    impl LendingHub {
        fn lending(endpoint: EmbeddingEndpoint) -> Self {
            Self {
                endpoint: Mutex::new(endpoint),
                definition: Mutex::new(DEFINITION),
                lending: Mutex::new(true),
                key: Mutex::new(Some(CANARY.to_owned())),
            }
        }
    }

    impl HubLeases for LendingHub {
        fn assigned(&self) -> Vec<HubAssignment> {
            Vec::new()
        }

        fn held(&self, _: &str, _: &str, _: &ProviderAccountName) -> Option<Lease> {
            None
        }

        fn lease(
            &self,
            hub: &str,
            _: &str,
            _: &ProviderAccountName,
            _: Option<&str>,
        ) -> Result<Lease, AgentError> {
            Err(AgentError::Config {
                message: hub.to_owned(),
            })
        }

        fn report_quota(
            &self,
            _: &str,
            _: &str,
            _: &ProviderAccountName,
            _: &StoredProviderAccountHealth,
        ) {
        }

        fn lent_endpoints(&self) -> LentEndpoints {
            let lending = *self.lending.lock().unwrap_or_else(PoisonError::into_inner);
            LentEndpoints {
                hub: LENDER.to_owned(),
                tenure: String::new(),
                decisions: Vec::new(),
                embeddings: lending
                    .then(|| Lent {
                        endpoint: self
                            .endpoint
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .clone(),
                        keyed: true,
                        definition: self
                            .definition
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .to_string(),
                        origin: None,
                    })
                    .into_iter()
                    .collect(),
            }
        }

        fn lent_key(&self, _: ModelClass, _: &str, definition: &str) -> Option<String> {
            self.key
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
                .filter(|_| definition == DEFINITION)
        }
    }

    fn lapsed_reason(list: &Value) -> &Value {
        &list[EMBEDDINGS_CLASS]["lapsed"]["reason"]
    }

    /// An endpoint the hub lends lists as the hub's, is chosen and tested
    /// with the hub's key alone, keeps its name from the node's own, and
    /// once its lease ends, or the hub stops lending it, leaves its class
    /// off and says why.
    #[test]
    fn a_lent_endpoint_is_used_with_the_hubs_lease_and_its_class_turns_off_without_it() {
        if !own_config(
            "a_lent_endpoint_is_used_with_the_hubs_lease_and_its_class_turns_off_without_it",
        ) {
            return;
        }
        let node = Node::start();
        let (base_url, requests) = embedding_server(200, VECTOR);
        let def = EmbeddingEndpointDef {
            protocol: EmbeddingProtocol::OpenAI,
            base_url: base_url.clone(),
            model: MODEL.to_owned(),
            dimensions: None,
            api_key: None,
            allow_http: None,
            usage_provider: None,
        };
        let mut endpoint = def.resolve(LENT).unwrap();
        endpoint.lent = true;
        let hub = Arc::new(LendingHub::lending(endpoint));
        install_hub_leases(Arc::clone(&hub) as Arc<dyn HubLeases>);

        let (chosen, _) = node.activate_lent(LENT);
        let (tested, result) = node.test(LENT, None);
        let (renamed, refusal) = node.save(LENT, draft(&base_url, None));

        let list = node.list();
        let row = listed(&list, LENT);
        assert_eq!(row["source"], "hub");
        assert_eq!(row["key"], "hub");
        assert_eq!(row["base_url"], base_url);
        assert_eq!(row["problem"], Value::Null);
        assert_eq!(chosen.status, StatusCode::OK, "{}", chosen.body);
        assert_eq!(list[EMBEDDINGS_CLASS]["active"], LENT);
        assert_eq!(list[EMBEDDINGS_CLASS]["active_source"], HUB_SOURCE);
        assert_eq!(list[EMBEDDINGS_CLASS].get("lapsed"), None);
        assert_eq!(tested.status, StatusCode::OK, "{}", tested.body);
        assert_eq!(result["outcome"], "passed");
        assert_eq!(requests.recv().unwrap().as_deref(), Some(CANARY));
        assert_eq!(renamed.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(refusal["error"], LENT_NAME);
        *hub.key.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let ended = node.list();
        assert_eq!(lapsed_reason(&ended), LEASE_ENDED_REASON);
        assert_eq!(listed(&ended, LENT)["problem"], LEASE_ENDED);
        assert_eq!(listed(&ended, LENT)["key"], "lease_ended");
        *hub.lending.lock().unwrap_or_else(PoisonError::into_inner) = false;
        let gone = node.list();
        assert_eq!(lapsed_reason(&gone), MISSING_REASON);
        assert!(listed(&gone, LENT).is_null());
        println!("{OWN_CONFIG_DONE}");
    }

    /// The hub moved its endpoint to another address with another key
    /// while the node still holds the old key: a test of the endpoint as
    /// saved calls the new address with no key of the old definition, and
    /// is refused before it sends anything.
    #[test]
    fn a_saved_test_never_sends_a_key_to_an_endpoints_new_address() {
        if !own_config("a_saved_test_never_sends_a_key_to_an_endpoints_new_address") {
            return;
        }
        let node = Node::start();
        let (before, _) = embedding_server(200, VECTOR);
        let (after, reached) = embedding_server(200, VECTOR);
        let resolved = |base_url: &str| {
            let mut endpoint = EmbeddingEndpointDef {
                protocol: EmbeddingProtocol::OpenAI,
                base_url: base_url.to_owned(),
                model: MODEL.to_owned(),
                dimensions: None,
                api_key: None,
                allow_http: None,
                usage_provider: None,
            }
            .resolve(LENT)
            .unwrap();
            endpoint.lent = true;
            endpoint
        };
        let hub = Arc::new(LendingHub::lending(resolved(&before)));
        install_hub_leases(Arc::clone(&hub) as Arc<dyn HubLeases>);

        *hub.endpoint.lock().unwrap_or_else(PoisonError::into_inner) = resolved(&after);
        *hub.definition
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = MOVED_DEFINITION;
        let (tested, result) = node.test(LENT, None);

        assert_ne!(result["outcome"], "passed", "{}", tested.body);
        assert!(reached.try_recv().is_err());
        assert!(!tested.body.contains(CANARY), "{}", tested.body);
        println!("{OWN_CONFIG_DONE}");
    }

    /// The hub's endpoint stays the hub's once chosen: an endpoint of the
    /// node's own that takes its name later turns the class off with
    /// `name_taken` rather than send the node's traffic to it, and the hub's
    /// can no longer be chosen while the node's own holds the name.
    #[test]
    fn a_hub_endpoint_whose_name_the_node_takes_later_turns_its_class_off() {
        if !own_config("a_hub_endpoint_whose_name_the_node_takes_later_turns_its_class_off") {
            return;
        }
        let node = Node::start();
        let (lent_url, lent_requests) = embedding_server(200, VECTOR);
        let (own_url, _) = embedding_server(200, VECTOR);
        let mut endpoint = EmbeddingEndpointDef {
            protocol: EmbeddingProtocol::OpenAI,
            base_url: lent_url,
            model: MODEL.to_owned(),
            dimensions: None,
            api_key: None,
            allow_http: None,
            usage_provider: None,
        }
        .resolve(LENT)
        .unwrap();
        endpoint.lent = true;
        install_hub_leases(Arc::new(LendingHub::lending(endpoint)) as Arc<dyn HubLeases>);
        let (chosen, _) = node.activate_lent(LENT);
        assert_eq!(chosen.status, StatusCode::OK, "{}", chosen.body);

        write_providers(&format!(
            "[embeddings.{LENT}]\nprotocol = \"openai\"\nbase_url = \"{own_url}\"\nmodel = \"{MODEL}\"\n"
        ));
        let list = node.list();
        let (again, refusal) = node.activate_lent(LENT);
        let resolved =
            resolve_active_embedding_endpoint(&node.server.state_dir, ProvidersConfig::load)
                .unwrap();

        assert_eq!(list[EMBEDDINGS_CLASS]["active"], LENT);
        assert_eq!(list[EMBEDDINGS_CLASS]["active_source"], HUB_SOURCE);
        assert_eq!(lapsed_reason(&list), NAME_TAKEN_REASON);
        assert_eq!(again.status, StatusCode::CONFLICT, "{}", again.body);
        assert_eq!(refusal[KIND_FIELD], NAME_TAKEN_KIND);
        assert_eq!(resolved, None);
        assert!(lent_requests.try_recv().is_err());
        println!("{OWN_CONFIG_DONE}");
    }

    /// A choice made against the models as they were read is refused once
    /// what the hub lends changed since, as when a key lease ended, so the
    /// page never picks an endpoint it did not see as it is.
    #[test]
    fn a_lending_change_moves_the_models_revision() {
        if !own_config("a_lending_change_moves_the_models_revision") {
            return;
        }
        let node = Node::start();
        let mut endpoint = EmbeddingEndpointDef {
            protocol: EmbeddingProtocol::OpenAI,
            base_url: REMOTE_HTTP.to_owned(),
            model: MODEL.to_owned(),
            dimensions: None,
            api_key: None,
            allow_http: Some(true),
            usage_provider: None,
        }
        .resolve(LENT)
        .unwrap();
        endpoint.lent = true;
        let hub = Arc::new(LendingHub::lending(endpoint));
        install_hub_leases(Arc::clone(&hub) as Arc<dyn HubLeases>);
        let leased = node.revision();

        *hub.key.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let ended = node.revision();
        let (stale, refusal) = node.write(
            Method::PUT,
            &class_path(EMBEDDINGS_CLASS),
            Some(&leased),
            Some(json!({ "active": LENT, "source": HUB_SOURCE })),
        );
        *hub.lending.lock().unwrap_or_else(PoisonError::into_inner) = false;
        let withdrawn = node.revision();

        assert_ne!(leased, ended);
        assert_ne!(ended, withdrawn);
        assert_eq!(
            stale.status,
            StatusCode::PRECONDITION_FAILED,
            "{}",
            stale.body
        );
        assert_eq!(refusal[KIND_FIELD], STALE_KIND);
        println!("{OWN_CONFIG_DONE}");
    }

    /// Removing an endpoint the hub lends is refused before anything
    /// changes: the choice of it and the revision stay as they were.
    #[test]
    fn removing_a_lent_endpoint_is_refused_and_changes_nothing() {
        if !own_config("removing_a_lent_endpoint_is_refused_and_changes_nothing") {
            return;
        }
        let node = Node::start();
        let mut endpoint = EmbeddingEndpointDef {
            protocol: EmbeddingProtocol::OpenAI,
            base_url: REMOTE_HTTP.to_owned(),
            model: MODEL.to_owned(),
            dimensions: None,
            api_key: None,
            allow_http: Some(true),
            usage_provider: None,
        }
        .resolve(LENT)
        .unwrap();
        endpoint.lent = true;
        install_hub_leases(Arc::new(LendingHub::lending(endpoint)) as Arc<dyn HubLeases>);
        let (chosen, _) = node.activate_lent(LENT);
        assert_eq!(chosen.status, StatusCode::OK, "{}", chosen.body);
        let before = node.list();

        let revision = node.revision();
        let (removed, refusal) = node.write(
            Method::DELETE,
            &endpoint_path(EMBEDDINGS_CLASS, LENT),
            Some(&revision),
            None,
        );

        let after = node.list();
        assert_eq!(removed.status, StatusCode::CONFLICT, "{}", removed.body);
        assert_eq!(refusal[KIND_FIELD], LENT_ENDPOINT_KIND);
        assert_eq!(after[REVISION_FIELD], before[REVISION_FIELD]);
        assert_eq!(after[EMBEDDINGS_CLASS]["active"], LENT);
        assert_eq!(after[EMBEDDINGS_CLASS]["active_source"], HUB_SOURCE);
        println!("{OWN_CONFIG_DONE}");
    }

    /// A rename moves the endpoint, its key and the choice of it to the new
    /// name, and answers the models as they are after it.
    #[test]
    fn a_rename_moves_the_endpoint_its_key_and_the_choice_of_it() {
        if !own_config("a_rename_moves_the_endpoint_its_key_and_the_choice_of_it") {
            return;
        }
        let node = Node::start();
        let (base_url, requests) = embedding_server(200, VECTOR);
        node.save(LOCAL, draft(&base_url, Some(CANARY)));

        let (renamed, models) = node.rename(LOCAL, OTHER);
        let (tested, result) = node.test(OTHER, None);

        assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
        assert_eq!(models["active"], true);
        assert_eq!(
            renamed.headers[ETAG],
            format!("\"{}\"", models[REVISION_FIELD].as_str().unwrap())
        );
        assert_eq!(models[EMBEDDINGS_CLASS]["active"], OTHER);
        assert!(listed(&models, LOCAL).is_null());
        assert_eq!(listed(&models, OTHER)["key"], "stored");
        assert_eq!(node.list()[REVISION_FIELD], models[REVISION_FIELD]);
        assert_eq!(result["outcome"], "passed", "{}", tested.body);
        assert_eq!(requests.recv().unwrap().as_deref(), Some(CANARY));
        println!("{OWN_CONFIG_DONE}");
    }

    /// A rename the node cannot make changes nothing and says why.
    #[test]
    fn a_refused_rename_changes_nothing() {
        if !own_config("a_refused_rename_changes_nothing") {
            return;
        }
        let node = Node::start();
        let (base_url, _requests) = embedding_server(200, VECTOR);
        node.save(LOCAL, draft(&base_url, None));
        node.save(OTHER, draft(&base_url, None));
        let before = node.list();
        let revision = node.revision();
        let to = |name: &str| Some(json!({ "to": name }));

        let refusals = [
            (
                node.rename_at(None, LOCAL, to(RENAMED)),
                StatusCode::PRECONDITION_REQUIRED,
                REVISION_REQUIRED_KIND,
            ),
            (
                node.rename_at(Some(STALE_REVISION), LOCAL, to(RENAMED)),
                StatusCode::PRECONDITION_FAILED,
                STALE_KIND,
            ),
            (
                node.rename_at(Some(&revision), LOCAL, None),
                StatusCode::BAD_REQUEST,
                INVALID_BODY_KIND,
            ),
            (
                node.rename_at(Some(&revision), LOCAL, to(OTHER)),
                StatusCode::CONFLICT,
                NAME_IN_USE_KIND,
            ),
            (
                node.rename_at(Some(&revision), LOCAL, to(INVALID_NAME)),
                StatusCode::UNPROCESSABLE_ENTITY,
                INVALID_KIND,
            ),
            (
                node.rename_at(Some(&revision), ABSENT, to(RENAMED)),
                StatusCode::NOT_FOUND,
                UNKNOWN_ENDPOINT_KIND,
            ),
        ];

        for ((reply, refusal), status, kind) in refusals {
            assert_eq!(reply.status, status, "{}", reply.body);
            assert_eq!(refusal[KIND_FIELD], kind, "{}", reply.body);
        }
        assert_eq!(node.list(), before);
        println!("{OWN_CONFIG_DONE}");
    }

    /// On a hub, a rename of an endpoint it lends moves what its nodes
    /// hold, and the list names those nodes under the new name.
    #[test]
    fn a_rename_on_a_hub_moves_what_its_nodes_hold() {
        if !own_config("a_rename_on_a_hub_moves_what_its_nodes_hold") {
            return;
        }
        follow_provider_account_renames();
        let node = Node::start();
        let (base_url, _requests) = embedding_server(200, VECTOR);
        node.save(LOCAL, draft(&base_url, Some(CANARY)));
        let lending = node.server.server.links().unwrap().hub_provider_accounts();
        let class = Class::Embeddings.wire();
        lending.give_endpoint(BORROWER, &BORROWED_IN, class, LOCAL);
        let lent = listed(&node.list(), LOCAL)[LENT_TO_FIELD].clone();

        let (renamed, models) = node.rename(LOCAL, OTHER);

        assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
        assert_eq!(lent, json!([BORROWER]));
        assert_eq!(listed(&models, OTHER)[LENT_TO_FIELD], json!([BORROWER]));
        assert!(lending.endpoint_holders(class, LOCAL).unwrap().is_empty());
        assert_eq!(lending.endpoint_holders(class, OTHER).unwrap(), [BORROWER]);
        println!("{OWN_CONFIG_DONE}");
    }

    /// A node still given an endpoint the hub removed never gets the key
    /// of the one a rename gives that name, nor does a removal leave the
    /// node holding the removed one.
    #[test]
    fn a_rename_onto_a_removed_lent_endpoint_never_lends_its_old_borrower_the_key() {
        if !own_config("a_rename_onto_a_removed_lent_endpoint_never_lends_its_old_borrower_the_key")
        {
            return;
        }
        follow_provider_account_renames();
        let node = Node::start();
        let (base_url, _requests) = embedding_server(200, VECTOR);
        node.save(LOCAL, draft(&base_url, Some(CANARY)));
        node.save(OTHER, draft(&base_url, Some(OTHER_KEY)));
        let lending = node.server.server.links().unwrap().hub_provider_accounts();
        let class = Class::Embeddings.wire();
        lending.give_endpoint(BORROWER, &BORROWED_IN, class, LOCAL);
        lending.give_endpoint(STALE_BORROWER, &BORROWED_IN, class, OTHER);
        let revision = node.revision();
        let (removed, _) = node.write(
            Method::DELETE,
            &endpoint_path(EMBEDDINGS_CLASS, OTHER),
            Some(&revision),
            None,
        );
        let left = lending.endpoint_holders(class, OTHER).unwrap();
        lending.give_endpoint(STALE_BORROWER, &BORROWED_IN, class, OTHER);

        let (renamed, _) = node.rename(LOCAL, OTHER);

        assert_eq!(removed.status, StatusCode::OK, "{}", removed.body);
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
        assert_eq!(lending.endpoint_holders(class, OTHER).unwrap(), [BORROWER]);
        assert!(lending.allows_endpoint(BORROWER, &BORROWED_IN, class, OTHER));
        assert!(!lending.allows_endpoint(STALE_BORROWER, &BORROWED_IN, class, OTHER));
        println!("{OWN_CONFIG_DONE}");
    }

    /// The hub's endpoints keep their names here: the node's own cannot
    /// take one, and one the hub lends is renamed on the hub alone.
    #[test]
    fn a_rename_onto_or_of_a_lent_endpoint_is_refused() {
        if !own_config("a_rename_onto_or_of_a_lent_endpoint_is_refused") {
            return;
        }
        let node = Node::start();
        let (base_url, _requests) = embedding_server(200, VECTOR);
        let mut endpoint = EmbeddingEndpointDef {
            protocol: EmbeddingProtocol::OpenAI,
            base_url: base_url.clone(),
            model: MODEL.to_owned(),
            dimensions: None,
            api_key: None,
            allow_http: None,
            usage_provider: None,
        }
        .resolve(LENT)
        .unwrap();
        endpoint.lent = true;
        install_hub_leases(Arc::new(LendingHub::lending(endpoint)) as Arc<dyn HubLeases>);
        node.save(LOCAL, draft(&base_url, None));
        let before = node.list();

        let (onto, onto_refusal) = node.rename(LOCAL, LENT);
        let (of, of_refusal) = node.rename(LENT, RENAMED);

        assert_eq!(
            onto.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            onto.body
        );
        assert_eq!(onto_refusal["error"], LENT_NAME);
        assert_eq!(of.status, StatusCode::CONFLICT, "{}", of.body);
        assert_eq!(of_refusal["error"], LENT_RENAME);
        assert_eq!(node.list(), before);
        println!("{OWN_CONFIG_DONE}");
    }
}
