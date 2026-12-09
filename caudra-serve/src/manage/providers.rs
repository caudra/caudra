//! `manage/providers`: the provider tables of the node's `providers.toml`.
//! `GET manage/providers` lists each provider the file writes, each one the
//! managing hub defines, and each built-in the file leaves alone, `GET
//! manage/providers/schema` the keys the form edits, `PUT
//! manage/providers/{slug}` saves one from the form, `PUT
//! manage/providers/{slug}/toml` from its text, and `DELETE
//! manage/providers/{slug}` removes a custom one. Each write names the
//! revision it read in `If-Match`. A key goes one way: a write takes it, and
//! no answer or log carries it back.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Extension, Json, Router};
use caudra_config::atomic_file::{AtomicFileError, Locking};
use caudra_config::interpolation::holds_reference;
use caudra_config::migration::MigrationError;
use caudra_config::providers::{
    ApiKeyState, ProviderDef, ProviderForm, ProviderSchema, ProviderTextError, ProvidersCheckError,
    ProvidersFile, ProvidersFileError, SetAside, all_builtins, custom_provider_slug, hub_defined,
    ignored_builtin_fields, provider_schema, resolve_display_name,
};
use caudra_link::control::{MAX_HUB_PROVIDER_URL_CHARS, base_url_takes};
use caudra_providers::credentials::hub::{built_in, hub_assignments, rescreen_lent};
use caudra_providers::credentials::{invalidate, sign_out};
use caudra_storage::StateDir;
use caudra_storage::credentials::list_credentials;
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::task;

use super::settings::etag;
use super::{LOCK_UNAVAILABLE_KIND, ManageGuard, ManageRefusal};
use crate::link::HubCredentialsStore;
use crate::node::NodeState;
use crate::precondition::{STALE_KIND, if_match, refused, with_etag};

pub(crate) const PROVIDERS_PATH: &str = "/manage/providers";
pub(crate) const SCHEMA_PATH: &str = "/manage/providers/schema";
pub(crate) const PROVIDER_PATH: &str = "/manage/providers/{slug}";
pub(crate) const TEXT_PATH: &str = "/manage/providers/{slug}/toml";
/// The operations [`super::Capabilities`] lists for these routes.
pub(super) const READ_OPERATION: &str = "providers.read";
pub(super) const WRITE_OPERATION: &str = "providers.write";
/// How many times a save without a revision reads the file again after
/// another edit changed it.
const SAVE_ATTEMPTS: usize = 3;
const DISPLAY_NAME_FIELD: &str = "display_name";
const BASE_URL_FIELD: &str = "base_url";
const API_KEY_ENV_FIELD: &str = "api_key_env";
const DEFAULT_MODEL_FIELD: &str = "default_model";
const ERROR_FIELD: &str = "error";
const KIND_FIELD: &str = "kind";
const NODES_FIELD: &str = "nodes";
const REVISION_REQUIRED: &str = "Send the revision the providers were read at in If-Match";
const STALE: &str =
    "The providers changed since they were read. Read them again and make the change again";
const BUSY: &str = "providers.toml kept changing while the provider was saved. Try again";
const BUSY_KIND: &str = "busy";
const TAKEN: &str = "A provider already answers to this name";
const TAKEN_KIND: &str = "taken";
const INVALID_BODY: &str = "Send the provider as JSON";
const INVALID_BODY_KIND: &str = "invalid_body";
const INVALID_KIND: &str = "invalid";
const UNKNOWN: &str = "This node's providers.toml has no provider of that name";
const UNKNOWN_KIND: &str = "unknown_provider";
const BUILTIN: &str =
    "A built-in provider cannot be removed. Remove the keys its table sets instead";
const BUILTIN_KIND: &str = "builtin";
const BUILTIN_KEY_KIND: &str = "builtin_key";
const HUB_DEFINED: &str = "The managing hub defines a provider by this name, so the node cannot define one. Choose another name";
const HUB_DEFINED_KIND: &str = "hub_defined";
const LENT: &str =
    "The hub lends this provider to nodes, so it cannot be removed. Take it off those nodes first";
const LENT_KIND: &str = "lent";
const BROKEN: &str =
    "This provider does not load, so the form cannot change it. Fix it in its text";
const BROKEN_KIND: &str = "broken";
const UNREADABLE_KIND: &str = "providers_unreadable";
const SLUG_KIND: &str = "invalid_slug";
const SHADOWS_HUB: &str = "The managing hub defines this provider too, so neither its definition nor its credentials are used here";
const INCOMPLETE: &str = "A custom provider needs a protocol and a base URL";
const INCOMPLETE_KIND: &str = "incomplete";
const BASE_URL: &str =
    "The base URL must be an http or https address with no user name, password, query, or fragment";
const BASE_URL_KIND: &str = "base_url";
const REFERENCE_KIND: &str = "reference";
const SYNTAX_KIND: &str = "syntax";
const MISSING_TABLE_KIND: &str = "missing_table";
const FOREIGN_TABLE_KIND: &str = "foreign_table";
const ELSEWHERE_KIND: &str = "credentials_elsewhere";
const UNKNOWN_KEY_KIND: &str = "unknown_key";
const HIDDEN_KEY_KIND: &str = "hidden_key";
const CONFLICTING_KIND: &str = "conflicting";
const UNREADABLE: &str = "This node's providers.toml does not load, so its providers cannot be changed here. Fix it on the node";
const PENDING: &str = "This node's providers.toml waits for a format upgrade. Run caudra once on the node, then try again";
const PENDING_KIND: &str = "migration_pending";
const LOCK_UNAVAILABLE: &str =
    "This node could not lock its providers against other editors, so nothing was saved. Try again";
const WRITE_FAILED: &str = "The node could not save the change";
const WRITE_FAILED_KIND: &str = "write_failed";
const NOT_SAVED: &str = "provider change not saved";

/// Which providers read a provider table, and who may change it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Custom,
    Builtin,
    /// Defined by the managing hub, in this process only, so read only.
    HubDefined,
}

#[derive(Serialize)]
struct ProvidersReply {
    revision: String,
    providers: Vec<Listed>,
}

#[derive(Serialize)]
struct Listed {
    slug: String,
    kind: Kind,
    /// The hub that defines it, for a hub-defined provider.
    hub: Option<String>,
    display_name: String,
    /// Whether `providers.toml` has a table for it.
    written: bool,
    /// What the form shows, `None` for a table that does not load and a
    /// built-in the file leaves alone.
    definition: Option<ProviderForm>,
    /// The form's keys whose written value reads a variable or a file.
    references: Vec<&'static str>,
    api_key: ApiKeyState,
    /// The table as written, comments included, its key hidden.
    toml: Option<String>,
    problems: Vec<String>,
    saved_credentials: bool,
}

impl Listed {
    fn of(slug: &str, kind: Kind, def: Option<&ProviderDef>) -> Self {
        Self {
            slug: slug.to_owned(),
            kind,
            hub: None,
            display_name: resolve_display_name(slug, def),
            written: false,
            definition: def.map(ProviderForm::of),
            references: def.map(references).unwrap_or_default(),
            api_key: def.map_or(ApiKeyState::Unset, key_state),
            toml: None,
            problems: Vec::new(),
            saved_credentials: false,
        }
    }
}

#[derive(Serialize)]
struct Saved {
    revision: String,
    created: bool,
}

#[derive(Serialize)]
struct Removed {
    revision: String,
    credentials_deleted: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Text {
    toml: String,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Removal {
    #[serde(default)]
    delete_credentials: bool,
}

/// Why a provider change was refused or not saved.
#[derive(Debug, Error)]
pub(crate) enum Refusal {
    #[error("{STALE}")]
    Stale,
    /// Other edits kept changing the file between each read and its save.
    #[error("{BUSY}")]
    Busy,
    /// A provider already answers to the slug a new one asked for.
    #[error("{TAKEN}")]
    Taken,
    #[error("{UNKNOWN}")]
    Unknown,
    #[error("{BUILTIN}")]
    Builtin,
    #[error("{HUB_DEFINED}")]
    HubDefined,
    #[error("{LENT}")]
    Lent(Vec<String>),
    #[error("{BROKEN}")]
    Broken,
    #[error("These providers in providers.toml do not load: {}. Fix them first", .0.join(", "))]
    OthersBroken(Vec<String>),
    #[error("A custom provider's name is lowercase letters, digits, and dashes, such as `{0}`")]
    Slug(String),
    #[error("{INCOMPLETE}")]
    Incomplete,
    #[error("`{0}` is a key a built-in provider does not read")]
    BuiltinKey(&'static str),
    #[error("{BASE_URL}")]
    BaseUrl,
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Text(ProviderTextError),
    #[error(transparent)]
    Check(ProvidersCheckError),
    #[error("{}", .0.redacted())]
    File(ProvidersFileError),
    #[error("{0}")]
    Failed(String),
    #[error(transparent)]
    Managing(Box<ManageRefusal>),
}

impl Refusal {
    fn status(&self) -> StatusCode {
        match self {
            Self::Stale => StatusCode::PRECONDITION_FAILED,
            Self::Unknown => StatusCode::NOT_FOUND,
            Self::Busy
            | Self::Taken
            | Self::Builtin
            | Self::HubDefined
            | Self::Lent(_)
            | Self::Broken
            | Self::OthersBroken(_) => StatusCode::CONFLICT,
            Self::Slug(_)
            | Self::Incomplete
            | Self::BuiltinKey(_)
            | Self::BaseUrl
            | Self::Invalid(_)
            | Self::Text(_)
            | Self::Check(_) => StatusCode::UNPROCESSABLE_ENTITY,
            Self::File(_) | Self::Failed(_) | Self::Managing(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::Stale => STALE_KIND,
            Self::Busy => BUSY_KIND,
            Self::Taken => TAKEN_KIND,
            Self::Unknown => UNKNOWN_KIND,
            Self::Builtin => BUILTIN_KIND,
            Self::HubDefined => HUB_DEFINED_KIND,
            Self::Lent(_) => LENT_KIND,
            Self::Broken => BROKEN_KIND,
            Self::OthersBroken(_) => UNREADABLE_KIND,
            Self::Slug(_) => SLUG_KIND,
            Self::Incomplete => INCOMPLETE_KIND,
            Self::BuiltinKey(_) => BUILTIN_KEY_KIND,
            Self::BaseUrl => BASE_URL_KIND,
            Self::Invalid(_) | Self::Check(ProvidersCheckError::Invalid(_)) => INVALID_KIND,
            Self::Check(ProvidersCheckError::Reference) => REFERENCE_KIND,
            Self::Text(error) => text_kind(error),
            Self::File(_) | Self::Failed(_) | Self::Managing(_) => WRITE_FAILED_KIND,
        }
    }
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(PROVIDERS_PATH, get(list))
        .route(SCHEMA_PATH, get(schema))
        .route(PROVIDER_PATH, put(save_form).delete(remove))
        .route(TEXT_PATH, put(save_text))
}

async fn list(State(state): State<Arc<NodeState>>) -> Response {
    let state_dir = state.state_dir.clone();
    blocking(move || {
        let (file, broken) = ProvidersFile::load_for_editing().map_err(Refusal::File)?;
        let revision = revision_of(&file);
        let providers = listed(&file, &broken, &state_dir);
        Ok(with_etag(
            &revision.clone(),
            Json(ProvidersReply {
                revision,
                providers,
            }),
        ))
    })
    .await
}

async fn schema() -> Json<ProviderSchema> {
    Json(provider_schema())
}

/// Each provider the file writes in its order, then each the managing hub
/// defines in its place, then each built-in left alone.
fn listed(file: &ProvidersFile, broken: &SetAside, state_dir: &StateDir) -> Vec<Listed> {
    let defined = hub_defined();
    let assignments = hub_assignments();
    let written = file.provider_slugs();
    let own = written.iter().map(|slug| {
        let def = file.get(slug);
        let kind = if built_in(slug) {
            Kind::Builtin
        } else {
            Kind::Custom
        };
        let mut problems: Vec<String> = broken.get(slug).cloned().into_iter().collect();
        problems.extend(
            file.unknown_provider_keys(slug)
                .into_iter()
                .map(|key| ProviderTextError::Unknown { key }.to_string()),
        );
        if kind == Kind::Builtin
            && let Some(def) = def
        {
            problems.extend(
                ignored_builtin_fields(slug, def)
                    .into_iter()
                    .map(|key| Refusal::BuiltinKey(key).to_string()),
            );
        }
        if defined.contains_key(slug) {
            problems.push(SHADOWS_HUB.to_owned());
        }
        Listed {
            written: true,
            api_key: file.api_key_state(slug),
            toml: file.provider_text(slug),
            problems,
            ..Listed::of(slug, kind, def)
        }
    });
    let lent = defined
        .iter()
        .filter(|(slug, _)| !written.contains(slug))
        .map(|(slug, def)| Listed {
            hub: assignments
                .iter()
                .find(|assignment| assignment.provider == *slug)
                .map(|assignment| assignment.hub.clone()),
            ..Listed::of(slug, Kind::HubDefined, Some(def))
        });
    let builtins = all_builtins()
        .into_iter()
        .filter(|builtin| {
            !written.iter().any(|slug| slug == builtin.slug) && !defined.contains_key(builtin.slug)
        })
        .map(|builtin| Listed::of(builtin.slug, Kind::Builtin, None));
    own.chain(lent)
        .chain(builtins)
        .map(|listed| Listed {
            saved_credentials: list_credentials(state_dir, &listed.slug)
                .is_ok_and(|saved| !saved.is_empty()),
            ..listed
        })
        .collect()
}

/// The form's keys whose written value reads a variable or a file.
fn references(def: &ProviderDef) -> Vec<&'static str> {
    [
        (DISPLAY_NAME_FIELD, &def.display_name),
        (BASE_URL_FIELD, &def.base_url),
        (API_KEY_ENV_FIELD, &def.api_key_env),
        (DEFAULT_MODEL_FIELD, &def.default_model),
    ]
    .into_iter()
    .filter(|(_, value)| value.as_deref().is_some_and(holds_reference))
    .map(|(field, _)| field)
    .collect()
}

fn key_state(def: &ProviderDef) -> ApiKeyState {
    match def.api_key.as_deref() {
        None => ApiKeyState::Unset,
        Some(key) if holds_reference(key) => ApiKeyState::Reference,
        Some(_) => ApiKeyState::Set,
    }
}

async fn save_form(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let expected = match if_match(&headers) {
        Ok(expected) => expected.to_owned(),
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let Ok(sent) = serde_json::from_slice::<Value>(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND);
    };
    let form = match serde_json::from_value::<ProviderForm>(sent) {
        Ok(form) => form,
        Err(error) => return Refusal::Invalid(error.to_string()).into(),
    };
    let lending = state.hub_lending.clone();
    blocking(move || {
        let (created, revision) = save_provider(&slug, Some(&expected), &guard, |file, broken| {
            if broken.contains_key(&slug) {
                return Err(Refusal::Broken);
            }
            others_load(broken, &slug)?;
            let (previous, created) = target(file, &slug)?;
            let def = form.clone().apply(previous.as_ref());
            screen(&slug, previous.as_ref(), &def)?;
            file.upsert(slug.clone(), def).map_err(Refusal::File)?;
            Ok(created)
        })?;
        tracing::info!(provider = %slug, created, "saved a provider from the form");
        Ok(saved(lending.as_deref(), revision, created))
    })
    .await
}

async fn save_text(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let expected = match if_match(&headers) {
        Ok(expected) => expected.to_owned(),
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let Ok(Text { toml }) = serde_json::from_slice::<Text>(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND);
    };
    let lending = state.hub_lending.clone();
    blocking(move || {
        let (created, revision) = save_provider(&slug, Some(&expected), &guard, |file, broken| {
            others_load(broken, &slug)?;
            let (previous, created) = target(file, &slug)?;
            file.replace_provider_text(&slug, &toml)
                .map_err(Refusal::Text)?;
            let def = file.get(&slug).cloned().unwrap_or_default();
            screen(&slug, previous.as_ref(), &def)?;
            Ok(created)
        })?;
        tracing::info!(provider = %slug, created, "saved a provider from its text");
        Ok(saved(lending.as_deref(), revision, created))
    })
    .await
}

async fn remove(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let expected = match if_match(&headers) {
        Ok(expected) => expected.to_owned(),
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let removal = if body.is_empty() {
        Removal::default()
    } else {
        match serde_json::from_slice::<Removal>(&body) {
            Ok(removal) => removal,
            Err(_) => return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND),
        }
    };
    let lending = state.hub_lending.clone();
    let state_dir = state.state_dir.clone();
    blocking(move || {
        if built_in(&slug) {
            return Err(Refusal::Builtin);
        }
        if let Some(lending) = &lending {
            let holders = lending
                .holders_of(&slug)
                .map_err(|error| Refusal::Failed(error.to_string()))?;
            if !holders.is_empty() {
                return Err(Refusal::Lent(holders));
            }
        }
        let ((), revision) = save_provider(&slug, Some(&expected), &guard, |file, broken| {
            if !file.provider_slugs().contains(&slug) {
                return Err(if hub_defined().contains_key(&slug) {
                    Refusal::HubDefined
                } else {
                    Refusal::Unknown
                });
            }
            others_load(broken, &slug)?;
            file.remove(&slug);
            Ok(())
        })?;
        let credentials_deleted = if removal.delete_credentials {
            guarded(&guard, || sign_out_all(&state_dir, &slug))?
        } else {
            0
        };
        tracing::info!(provider = %slug, credentials_deleted, "removed a provider");
        told(lending.as_deref());
        Ok(with_etag(
            &revision.clone(),
            Json(Removed {
                revision,
                credentials_deleted,
            }),
        ))
    })
    .await
}

/// Signs out of every credential saved for `slug`, as `caudra auth logout
/// --all` does, answering how many there were.
fn sign_out_all(state_dir: &StateDir, slug: &str) -> Result<usize, Refusal> {
    let saved =
        list_credentials(state_dir, slug).map_err(|error| Refusal::Failed(error.to_string()))?;
    for (name, _) in &saved {
        sign_out(state_dir, slug, name).map_err(|error| Refusal::Failed(error.to_string()))?;
    }
    Ok(saved.len())
}

/// `slug`'s provider as the file defines it, and whether a save creates
/// it, which only a free slug a custom provider may take allows.
fn target(file: &ProvidersFile, slug: &str) -> Result<(Option<ProviderDef>, bool), Refusal> {
    if file.provider_slugs().iter().any(|written| written == slug) {
        return Ok((file.get(slug).cloned(), false));
    }
    if hub_defined().contains_key(slug) {
        return Err(Refusal::HubDefined);
    }
    if !built_in(slug) {
        match custom_provider_slug(slug) {
            Ok(custom) if custom == slug => {}
            Ok(custom) => return Err(Refusal::Slug(custom)),
            Err(error) => return Err(Refusal::Invalid(error.to_string())),
        }
    }
    Ok((None, true))
}

/// Refuses a change while a provider other than `slug` does not load: the
/// file would not load after it either.
fn others_load(broken: &SetAside, slug: &str) -> Result<(), Refusal> {
    let others: Vec<String> = broken
        .keys()
        .filter(|broken| *broken != slug)
        .cloned()
        .collect();
    if others.is_empty() {
        Ok(())
    } else {
        Err(Refusal::OthersBroken(others))
    }
}

/// Whether `slug` may become `def`, written as `previous` before: a
/// built-in takes only keys it reads, a custom provider needs a protocol
/// and a base URL, and a base URL that changed must be one a hub could lend.
fn screen(slug: &str, previous: Option<&ProviderDef>, def: &ProviderDef) -> Result<(), Refusal> {
    if built_in(slug) {
        let ignored_before = previous
            .map(|previous| ignored_builtin_fields(slug, previous))
            .unwrap_or_default();
        if let Some(key) = ignored_builtin_fields(slug, def)
            .into_iter()
            .find(|key| !ignored_before.contains(key))
        {
            return Err(Refusal::BuiltinKey(key));
        }
    } else if def.protocol.is_none() || def.base_url.is_none() {
        return Err(Refusal::Incomplete);
    }
    let previous_url = previous.and_then(|previous| previous.base_url.as_deref());
    match def.base_url.as_deref() {
        Some(base_url)
            if previous_url != Some(base_url)
                && !holds_reference(base_url)
                && (base_url.chars().count() > MAX_HUB_PROVIDER_URL_CHARS
                    || !base_url_takes(base_url)) =>
        {
            Err(Refusal::BaseUrl)
        }
        _ => Ok(()),
    }
}

/// Makes `change` to `providers.toml` as loaded for editing, checks that the
/// file still loads, and saves it under the file lock while `guard` holds,
/// then has `slug`'s credentials read again. With `expected`, only at that
/// revision. Without, it reads the file again up to [`SAVE_ATTEMPTS`] times
/// while other edits change it. Answers what `change` answered and the
/// revision saved.
pub(crate) fn save_provider<T>(
    slug: &str,
    expected: Option<&str>,
    guard: &ManageGuard,
    mut change: impl FnMut(&mut ProvidersFile, &SetAside) -> Result<T, Refusal>,
) -> Result<(T, String), Refusal> {
    for _ in 0..SAVE_ATTEMPTS {
        let (mut file, broken) = ProvidersFile::load_for_editing().map_err(Refusal::File)?;
        if expected.is_some_and(|expected| revision_of(&file) != expected) {
            return Err(Refusal::Stale);
        }
        let changed = change(&mut file, &broken)?;
        file.check_loads().map_err(Refusal::Check)?;
        match guarded(guard, || {
            file.save_with(Locking::Required).map_err(Refusal::File)
        }) {
            Ok(()) => {
                invalidate(Some(slug));
                rescreen_lent();
                return Ok((changed, revision_of(&file)));
            }
            Err(Refusal::File(ProvidersFileError::File(AtomicFileError::Conflict { .. })))
                if expected.is_none() => {}
            Err(refusal) => return Err(refusal),
        }
    }
    Err(Refusal::Busy)
}

fn revision_of(file: &ProvidersFile) -> String {
    file.revision().map(etag).unwrap_or_default()
}

/// Tells the nodes the hub lends to what they may use now, as a provider
/// the hub lends may have changed.
fn told(lending: Option<&HubCredentialsStore>) {
    if let Some(lending) = lending {
        lending.lending_changed();
    }
}

fn saved(lending: Option<&HubCredentialsStore>, revision: String, created: bool) -> Response {
    told(lending);
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    with_etag(
        &revision.clone(),
        (status, Json(Saved { revision, created })),
    )
}

fn guarded<T>(
    guard: &ManageGuard,
    commit: impl FnOnce() -> Result<T, Refusal>,
) -> Result<T, Refusal> {
    guard
        .commit(commit)
        .unwrap_or_else(|refusal| Err(Refusal::Managing(Box::new(refusal))))
}

/// Runs `answer` off the runtime's workers: it reads and writes files.
async fn blocking(answer: impl FnOnce() -> Result<Response, Refusal> + Send + 'static) -> Response {
    match task::spawn_blocking(answer).await {
        Ok(Ok(response)) => response,
        Ok(Err(refusal)) => refusal.into(),
        Err(error) => {
            tracing::error!(%error, "a providers request did not finish");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

impl From<Refusal> for Response {
    fn from(refusal: Refusal) -> Self {
        match refusal {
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
            Refusal::Lent(ref nodes) => (
                refusal.status(),
                Json(json!({
                    ERROR_FIELD: refusal.to_string(),
                    KIND_FIELD: refusal.kind(),
                    NODES_FIELD: nodes,
                })),
            )
                .into_response(),
            refusal => refused(refusal.status(), &refusal.to_string(), refusal.kind()),
        }
    }
}

fn text_kind(error: &ProviderTextError) -> &'static str {
    match error {
        ProviderTextError::Syntax(_) => SYNTAX_KIND,
        ProviderTextError::Missing => MISSING_TABLE_KIND,
        ProviderTextError::Foreign { .. } => FOREIGN_TABLE_KIND,
        ProviderTextError::Elsewhere { .. } => ELSEWHERE_KIND,
        ProviderTextError::Unknown { .. } => UNKNOWN_KEY_KIND,
        ProviderTextError::Placeholder => HIDDEN_KEY_KIND,
        ProviderTextError::Invalid(_) => INVALID_KIND,
        ProviderTextError::Conflicting => CONFLICTING_KIND,
    }
}

/// Why `providers.toml` was not read or written. Its parse errors are never
/// repeated: one can quote a key.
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
            tracing::warn!("providers.toml does not load for the providers routes");
            refused(StatusCode::CONFLICT, UNREADABLE, UNREADABLE_KIND)
        }
        ProvidersFileError::Read { .. }
        | ProvidersFileError::File(_)
        | ProvidersFileError::Render(_)
        | ProvidersFileError::Credentials(_)
        | ProvidersFileError::Reference { .. } => {
            tracing::error!(error = %error.redacted(), "{NOT_SAVED}");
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
    use std::path::PathBuf;
    use std::{env, fs, thread};

    use caudra_config::providers::{HIDDEN_API_KEY, PROVIDERS_FILE, PROVIDERS_FORMAT};
    use caudra_link::identity::{Encoded, Locator};
    use caudra_providers::credentials::hub::{CustomProvider, define_hub_providers};
    use caudra_storage::auth::ProviderCredentials;
    use caudra_storage::credentials::{
        AccountIdentity, CredentialId, CredentialName, StoredCredential, StoredSecret,
        save_credential,
    };
    use caudra_storage::paths::config_dir_path;
    use http::Method;
    use http::header::{ETAG, IF_MATCH};
    use reqwest::RequestBuilder;
    use test_case::test_case;

    use super::*;
    use crate::link::Assignment;
    use crate::precondition::REVISION_REQUIRED_KIND;
    use crate::test_server::{
        OWN_CONFIG_DONE, OWN_CONFIG_ENV, Reply, TestServer, in_own_config, self_path,
    };

    const SLUG: &str = "ninfer-4090";
    const KEY: &str = "sk-canary-providers-5e1b";
    const NINFER: &str = r#"[ninfer-4090]
display_name = "Custom (ninfer-4090)"
protocol = "openai-responses"
base_url = "http://127.0.0.1:8080/v1"
api_key_env = "NINFER_4090_API_KEY"
discover_models = true

# Under model_defaults rather than a per-id entry so these survive the served
# model being renamed.
[ninfer-4090.model_defaults]
supports_thinking = true
# context + output sum to the model's native 262144.
context_window = 262144 #229376
max_output_tokens = 32768
supports_cache_breakpoints = true
# supports_vision = false

# The levels the loaded chat template accepts.
[[ninfer-4090.model_defaults.reasoning_options]]
type = "effort"
values = ["none", "low", "medium", "xhigh"]

[[ninfer-4090.credentials]]
name = "work"

[ninfer-4090.switching]
strategy = "drain"
"#;
    const DISCOVER: &str = "discover_models = true\n";
    const EFFORT: &str = "type = \"effort\"";
    const LOUD: &str = "type = \"loud\"";
    const OUTPUT: &str = "max_output_tokens = 32768";
    const CHANGED_OUTPUT: &str = "max_output_tokens = 16384";
    const CHANGED_TOKENS: u64 = 16384;
    const CONTEXT_WINDOW: u64 = 100_000;
    const BUILTIN_SLUG: &str = "anthropic";
    const UNTOUCHED_BUILTIN: &str = "openai";
    const PROTOCOL_KEY: &str = "protocol";
    const NODE: &str = "node-a";
    const CREDENTIAL: &str = "work";
    const TENURE: Locator = Encoded([1; 16]);
    const STALE_REVISION: &str = "0000";
    const REVISION_FIELD: &str = "revision";
    const NINFER_OUTPUT: u64 = 32_768;
    const NINFER_EFFORTS: [&str; 4] = ["none", "low", "medium", "xhigh"];

    /// Whether this run is the one in a config of its own, else runs `test`
    /// there.
    fn own_config() -> bool {
        if env::var_os(OWN_CONFIG_ENV).is_some() {
            return true;
        }
        in_own_config(thread::current().name().unwrap(), &[]);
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
            assert!(!reply.body.contains(KEY), "{}", reply.body);
            let body = serde_json::from_str(&reply.body).unwrap_or(Value::Null);
            (reply, body)
        }

        fn list(&self) -> Value {
            let (reply, body) = self.send(Method::GET, PROVIDERS_PATH, |request| request);
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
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
            self.send(method, path, |request| {
                let request = match body {
                    Some(body) => request.json(&body),
                    None => request,
                };
                match revision {
                    Some(revision) => request.header(IF_MATCH, format!("\"{revision}\"")),
                    None => request,
                }
            })
        }

        fn save(&self, slug: &str, form: Value) -> (Reply, Value) {
            let revision = self.revision();
            self.write(
                Method::PUT,
                &provider_path(slug),
                Some(&revision),
                Some(form),
            )
        }

        fn save_text(&self, slug: &str, text: &str) -> (Reply, Value) {
            let revision = self.revision();
            self.write(
                Method::PUT,
                &TEXT_PATH.replace("{slug}", slug),
                Some(&revision),
                Some(json!({ "toml": text })),
            )
        }
    }

    fn provider_path(slug: &str) -> String {
        PROVIDER_PATH.replace("{slug}", slug)
    }

    fn listed<'a>(list: &'a Value, slug: &str) -> &'a Value {
        list["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|provider| provider["slug"] == slug)
            .unwrap_or(&Value::Null)
    }

    fn providers_path() -> PathBuf {
        config_dir_path().unwrap().join(PROVIDERS_FILE)
    }

    fn write_providers(text: &str) {
        let path = providers_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let version = PROVIDERS_FORMAT.latest;
        fs::write(path, format!("version = {version}\n\n{text}")).unwrap();
    }

    fn written() -> String {
        fs::read_to_string(providers_path()).unwrap()
    }

    fn keyed() -> String {
        NINFER.replace(DISCOVER, &format!("{DISCOVER}api_key = \"{KEY}\"\n"))
    }

    fn save_key(state_dir: &StateDir) {
        let credential = StoredCredential {
            secret: StoredSecret::ApiKey(ProviderCredentials {
                api_key: KEY.to_owned(),
                host: None,
                origin: None,
            }),
            identity: AccountIdentity::default(),
            created_at: 0,
        };
        let name = CredentialName::new(CREDENTIAL).unwrap();
        save_credential(state_dir, &CredentialId::new(SLUG, name), &credential).unwrap();
    }

    #[test]
    fn the_list_shows_each_provider_and_never_its_key() {
        if !own_config() {
            return;
        }
        write_providers(&keyed());
        let node = Node::start();
        save_key(&node.server.state_dir);

        let list = node.list();

        let ninfer = listed(&list, SLUG);
        let text = ninfer["toml"].as_str().unwrap();
        assert_eq!(ninfer["kind"], "custom");
        assert_eq!(ninfer["written"], true);
        assert_eq!(ninfer["api_key"], "set");
        assert_eq!(ninfer["saved_credentials"], true);
        assert_eq!(
            ninfer["definition"]["model_defaults"]["max_output_tokens"],
            32768
        );
        assert!(
            text.contains(&format!("api_key = \"{HIDDEN_API_KEY}\"")),
            "{text}"
        );
        assert!(text.contains(OUTPUT), "{text}");
        assert!(!text.contains(CREDENTIAL), "{text}");
        let untouched = listed(&list, UNTOUCHED_BUILTIN);
        assert_eq!(untouched["kind"], "builtin");
        assert_eq!(untouched["written"], false);
        assert_eq!(untouched["api_key"], "unset");
        assert!(untouched["definition"].is_null());
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_form_edit_keeps_every_comment_and_the_credentials() {
        if !own_config() {
            return;
        }
        write_providers(NINFER);
        let before = written();
        let node = Node::start();
        let mut form = listed(&node.list(), SLUG)["definition"].clone();
        form["model_defaults"]["max_output_tokens"] = json!(CHANGED_TOKENS);

        let (reply, body) = node.save(SLUG, form);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(body["created"], false);
        assert_eq!(
            reply.headers[ETAG],
            format!("\"{}\"", body[REVISION_FIELD].as_str().unwrap())
        );
        assert_eq!(written(), before.replace(OUTPUT, CHANGED_OUTPUT));
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn the_text_comes_back_with_its_comments_and_keeps_the_key() {
        if !own_config() {
            return;
        }
        write_providers(&keyed());
        let before = written();
        let node = Node::start();
        let text = listed(&node.list(), SLUG)["toml"]
            .as_str()
            .unwrap()
            .replace(OUTPUT, CHANGED_OUTPUT);

        let (reply, _) = node.save_text(SLUG, &text);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(written(), before.replace(OUTPUT, CHANGED_OUTPUT));
        println!("{OWN_CONFIG_DONE}");
    }

    #[test_case("[other]\nprotocol = \"openai\"\nbase_url = \"http://127.0.0.1:9000/v1\"\n", FOREIGN_TABLE_KIND ; "another_table")]
    #[test_case("[ninfer-4090]\nprotocol = \"openai\"\nbase_url = \"http://127.0.0.1:8080/v1\"\n[[ninfer-4090.model_defaults.reasoning_options]]\ntype = \"loud\"\n", INVALID_KIND ; "invalid_reasoning_options")]
    #[test_case("[[ninfer-4090.credentials]]\nname = \"home\"\n", ELSEWHERE_KIND ; "credentials")]
    fn a_refused_text_changes_nothing(text: &str, kind: &str) {
        if !own_config() {
            return;
        }
        write_providers(NINFER);
        let before = written();
        let node = Node::start();

        let (reply, body) = node.save_text(SLUG, text);

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        assert_eq!(body[KIND_FIELD], kind);
        assert_eq!(written(), before);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test_case(BUILTIN_SLUG, r#"{"protocol": "openai"}"#, BUILTIN_KEY_KIND ; "a_builtin_protocol")]
    #[test_case(SLUG, r#"{"protocol": "openai", "base_url": "http://127.0.0.1:8080/v1", "model_defaults": {"reasoning_options": [{"type": "loud"}]}}"#, INVALID_KIND ; "invalid_reasoning_options")]
    #[test_case(SLUG, r#"{"protocol": "openai", "base_url": "https://gateway.example.test/v1?token=1"}"#, BASE_URL_KIND ; "a_base_url_with_a_query")]
    #[test_case("Big_Box", r#"{"protocol": "openai", "base_url": "http://127.0.0.1:8080/v1"}"#, SLUG_KIND ; "a_slug_a_name_never_gives")]
    #[test_case("big-box", r#"{"base_url": "http://127.0.0.1:8080/v1"}"#, INCOMPLETE_KIND ; "a_custom_provider_without_a_protocol")]
    fn a_refused_form_changes_nothing(slug: &str, form: &str, kind: &str) {
        if !own_config() {
            return;
        }
        write_providers(NINFER);
        let before = written();
        let node = Node::start();

        let (reply, body) = node.save(slug, serde_json::from_str(form).unwrap());

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        assert_eq!(body[KIND_FIELD], kind);
        assert_eq!(written(), before);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_builtin_names_the_key_it_does_not_read() {
        if !own_config() {
            return;
        }
        write_providers(NINFER);
        let node = Node::start();

        let (_, body) = node.save(BUILTIN_SLUG, json!({ PROTOCOL_KEY: "openai" }));

        assert_eq!(
            body[ERROR_FIELD],
            Refusal::BuiltinKey(PROTOCOL_KEY).to_string()
        );
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_builtin_takes_a_context_window() {
        if !own_config() {
            return;
        }
        write_providers(NINFER);
        let node = Node::start();

        let (reply, body) = node.save(
            BUILTIN_SLUG,
            json!({ "model_defaults": { "context_window": CONTEXT_WINDOW } }),
        );

        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        assert_eq!(body["created"], true);
        let saved = ProvidersFile::load().unwrap();
        let defaults = saved.get(BUILTIN_SLUG).unwrap().model_defaults.clone();
        assert_eq!(
            defaults.unwrap().context_window,
            Some(CONTEXT_WINDOW.try_into().unwrap())
        );
        assert!(written().starts_with(&format!(
            "version = {}\n\n{NINFER}",
            PROVIDERS_FORMAT.latest
        )));
        println!("{OWN_CONFIG_DONE}");
    }

    #[test_case(None, StatusCode::PRECONDITION_REQUIRED, REVISION_REQUIRED_KIND ; "missing")]
    #[test_case(Some(STALE_REVISION), StatusCode::PRECONDITION_FAILED, STALE_KIND ; "stale")]
    fn a_write_needs_the_revision_it_read(revision: Option<&str>, status: StatusCode, kind: &str) {
        if !own_config() {
            return;
        }
        write_providers(NINFER);
        let before = written();
        let node = Node::start();
        let mut form = listed(&node.list(), SLUG)["definition"].clone();
        form["model_defaults"]["max_output_tokens"] = json!(CHANGED_TOKENS);

        let (saved, saved_body) =
            node.write(Method::PUT, &provider_path(SLUG), revision, Some(form));
        let (removed, removed_body) =
            node.write(Method::DELETE, &provider_path(SLUG), revision, None);

        for (reply, body) in [(saved, saved_body), (removed, removed_body)] {
            assert_eq!(reply.status, status, "{}", reply.body);
            assert_eq!(body[KIND_FIELD], kind);
        }
        assert_eq!(written(), before);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_lent_provider_is_removed_only_once_no_node_holds_it() {
        if !own_config() {
            return;
        }
        write_providers(NINFER);
        let before = written();
        let node = Node::start();
        save_key(&node.server.state_dir);
        let lending = node.server.server.links().unwrap().hub_credentials();
        let held = Assignment {
            provider: SLUG.to_owned(),
            credential: CredentialName::new(CREDENTIAL).unwrap(),
            keyless: false,
        };
        lending
            .replace(NODE, lending.revision().unwrap(), Some(&TENURE), vec![held])
            .unwrap()
            .unwrap();

        let (lent, lent_body) = node.write(
            Method::DELETE,
            &provider_path(SLUG),
            Some(&node.revision()),
            None,
        );
        let unchanged = written();
        lending
            .replace(NODE, lending.revision().unwrap(), None, Vec::new())
            .unwrap()
            .unwrap();
        let (removed, removed_body) = node.write(
            Method::DELETE,
            &provider_path(SLUG),
            Some(&node.revision()),
            Some(json!({ "delete_credentials": true })),
        );

        assert_eq!(lent.status, StatusCode::CONFLICT, "{}", lent.body);
        assert_eq!(lent_body[KIND_FIELD], LENT_KIND);
        assert_eq!(lent_body[NODES_FIELD], json!([NODE]));
        assert_eq!(unchanged, before);
        assert_eq!(removed.status, StatusCode::OK, "{}", removed.body);
        assert_eq!(removed_body["credentials_deleted"], 1);
        assert!(ProvidersFile::load().unwrap().get(SLUG).is_none());
        assert!(
            list_credentials(&node.server.state_dir, SLUG)
                .unwrap()
                .is_empty()
        );
        println!("{OWN_CONFIG_DONE}");
    }

    /// A provider the managing hub defines lists the whole definition the
    /// hub lent, model facts included, and no variable to read a key from.
    #[test]
    fn a_hub_defined_provider_lists_the_whole_definition_it_was_lent() {
        if !own_config() {
            return;
        }
        write_providers(NINFER);
        let lent = ProvidersFile::load().unwrap().get(SLUG).cloned().unwrap();
        write_providers("");
        define_hub_providers(vec![CustomProvider::of(SLUG, &lent).unwrap()]);
        let node = Node::start();

        let list = node.list();

        let ninfer = listed(&list, SLUG);
        let defaults = &ninfer["definition"]["model_defaults"];
        assert_eq!(ninfer["kind"], HUB_DEFINED_KIND);
        assert_eq!(defaults["max_output_tokens"], NINFER_OUTPUT);
        assert_eq!(
            defaults["reasoning_options"][0]["values"],
            json!(NINFER_EFFORTS)
        );
        assert!(ninfer["definition"]["api_key_env"].is_null());
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_builtin_is_never_removed() {
        if !own_config() {
            return;
        }
        write_providers(NINFER);
        let node = Node::start();

        let (reply, body) = node.write(
            Method::DELETE,
            &provider_path(BUILTIN_SLUG),
            Some(&node.revision()),
            None,
        );

        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
        assert_eq!(body[KIND_FIELD], BUILTIN_KIND);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_provider_that_broke_after_loading_is_listed_and_fixed_by_its_text() {
        if !own_config() {
            return;
        }
        write_providers(NINFER);
        let node = Node::start();
        node.list();
        write_providers(&NINFER.replace(EFFORT, LOUD));

        let list = node.list();
        let (form, form_body) = node.save(SLUG, json!({}));
        let text = listed(&list, SLUG)["toml"]
            .as_str()
            .unwrap()
            .replace(LOUD, EFFORT);
        let (fixed, _) = node.save_text(SLUG, &text);

        let broken = listed(&list, SLUG);
        assert!(broken["definition"].is_null());
        assert_eq!(broken["problems"].as_array().unwrap().len(), 1);
        assert_eq!(form.status, StatusCode::CONFLICT, "{}", form.body);
        assert_eq!(form_body[KIND_FIELD], BROKEN_KIND);
        assert_eq!(fixed.status, StatusCode::OK, "{}", fixed.body);
        assert!(ProvidersFile::load().unwrap().get(SLUG).is_some());
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn the_schema_says_which_providers_read_each_key() {
        let node = Node::start();

        let (reply, body) = node.send(Method::GET, SCHEMA_PATH, |request| request);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let protocol = body["provider"]
            .as_array()
            .unwrap()
            .iter()
            .find(|field| field["name"] == PROTOCOL_KEY)
            .unwrap();
        assert_eq!(protocol["applies_to"], "custom");
        assert!(!reply.body.contains("\"credentials\""), "{}", reply.body);
    }
}
