//! `manage/providers`: the provider tables of the node's `providers.toml`.
//! `GET manage/providers` lists each provider the file writes, each one the
//! managing hub defines, and each built-in the file leaves alone, `GET
//! manage/provider-schema` the keys the form edits, `PUT
//! manage/providers/{slug}` saves one from the form, `PUT
//! manage/providers/{slug}/toml` from its text, `DELETE
//! manage/providers/{slug}` removes a custom one, and `POST
//! manage/providers/{slug}/rename` gives one a new slug. Each write names the
//! revision it read in `If-Match`. A key goes one way: a write takes it, and
//! no answer or log carries it back.

use std::collections::BTreeSet;
use std::sync::{Arc, Weak};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use caudra_config::api_key::ApiKeySetting;
use caudra_config::atomic_file::{AtomicFileError, Locking};
use caudra_config::interpolation::holds_reference;
use caudra_config::migration::MigrationError;
use caudra_config::providers::{
    ApiKeyState, BUILTIN_IGNORED_FIELDS, BUILTIN_MODEL_FIELDS, KeyEdit, ProviderDef, ProviderForm,
    ProviderSchema, ProviderTextError, ProvidersCheckError, ProvidersFile, ProvidersFileError,
    SetAside, all_builtins, custom_provider_slug, hub_defined, ignored_builtin_fields,
    moves_origin, provider_fallback_env, provider_schema, resolve_display_name,
};
use caudra_link::control::{
    MAX_HUB_PROVIDER_SLUG_CHARS, MAX_HUB_PROVIDER_URL_CHARS, REFUSED_SLUG, base_url_takes,
};
use caudra_providers::provider_accounts::hub::{built_in, hub_assignments, rescreen_lent};
use caudra_providers::provider_accounts::{invalidate, sign_out};
use caudra_providers::provider_rename::{
    ProviderRenameError, ProviderRenameWarning, rename_provider,
};
use caudra_storage::StateDir;
use caudra_storage::provider_accounts::list_provider_accounts;
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use thiserror::Error;
use tokio::task;

use super::settings::etag;
use super::{LOCK_UNAVAILABLE_KIND, ManageGuard, ManageRefusal};
use crate::link::{LendingBreak, LinkHub, lending_break, rename_lending_break};
use crate::node::NodeState;
use crate::precondition::{STALE_KIND, if_match, refused, with_etag};

pub(crate) const PROVIDERS_PATH: &str = "/manage/providers";
/// Beside the providers rather than below them, so no provider's slug is
/// taken by it.
pub(crate) const SCHEMA_PATH: &str = "/manage/provider-schema";
pub(crate) const PROVIDER_PATH: &str = "/manage/providers/{slug}";
pub(crate) const TEXT_PATH: &str = "/manage/providers/{slug}/toml";
pub(crate) const RENAME_PATH: &str = "/manage/providers/{slug}/rename";
/// The operations [`super::Capabilities`] lists for these routes.
pub(super) const READ_OPERATION: &str = "providers.read";
pub(super) const WRITE_OPERATION: &str = "providers.write";
/// How many times a save without a revision reads the file again after
/// another edit changed it.
const SAVE_ATTEMPTS: usize = 3;
/// The largest body a save takes, far above any provider's table.
const MAX_BODY_BYTES: usize = 256 * 1024;
const DISPLAY_NAME_FIELD: &str = "display_name";
const BASE_URL_FIELD: &str = "base_url";
const DEFAULT_MODEL_FIELD: &str = "default_model";
const MODEL_DEFAULTS_FIELD: &str = "model_defaults";
const MODELS_FIELD: &str = "models";
const MODEL_ID_FIELD: &str = "id";
const ERROR_FIELD: &str = "error";
const KIND_FIELD: &str = "kind";
const NODES_FIELD: &str = "nodes";
const CODE_FIELD: &str = "code";
const REVISION_FIELD: &str = "revision";
const WRITTEN_KEY_FIELD: &str = "written_key";
const KEYS_ELSEWHERE_FIELD: &str = "keys_elsewhere";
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
const SHADOWS_HUB: &str = "The managing hub defines this provider too, so neither its definition nor its accounts are used here";
const INCOMPLETE: &str = "A custom provider needs a protocol and a base URL";
const INCOMPLETE_KIND: &str = "incomplete";
const BASE_URL: &str =
    "The base URL must be an http or https address with no user name, password, query, or fragment";
const BASE_URL_KIND: &str = "base_url";
const REFERENCE_KIND: &str = "reference";
const SYNTAX_KIND: &str = "syntax";
const MISSING_TABLE_KIND: &str = "missing_table";
const FOREIGN_TABLE_KIND: &str = "foreign_table";
const ELSEWHERE_KIND: &str = "accounts_elsewhere";
const UNKNOWN_KEY_KIND: &str = "unknown_key";
const HIDDEN_KEY_KIND: &str = "hidden_key";
const HIDDEN_KEY: &str = "The form kept the hidden API key, but this provider has no API key written. Enter the key or leave it out";
const TOO_DEEP_KIND: &str = "too_deep";
const CONFLICTING_KIND: &str = "conflicting";
const KEY_FOR_OLD_ORIGIN: &str = "The new base URL is at another origin, and the provider would send it a key meant for the old one. Enter a new key or remove the written one, and allow the keys saved on this node or read from its environment to go to the new origin";
const KEY_FOR_OLD_ORIGIN_KIND: &str = "key_for_old_origin";
const UNLENDABLE_KIND: &str = "unlendable";
const TOO_LARGE_KIND: &str = "too_large";
const UNLENT: &str =
    "Nodes hold this provider, but the hub does not lend it, as they refuse its definition";
const WITHHELD: &str = "What the hub lends these nodes does not fit in one link message, so it withholds its largest providers from them";
const PROVIDER_ACCOUNTS_KEPT: &str = "The provider was removed, but not every account saved for it was deleted. Try again to delete them";
const PROVIDER_ACCOUNTS_KEPT_KIND: &str = "provider_accounts_not_deleted";
const UNREADABLE: &str = "This node's providers.toml does not load, so its providers cannot be changed here. Fix it on the node";
const PENDING: &str = "This node's providers.toml waits for a format upgrade. Run caudra once on the node, then try again";
const PENDING_KIND: &str = "migration_pending";
const LOCK_UNAVAILABLE: &str =
    "This node could not lock its providers against other editors, so nothing was saved. Try again";
const WRITE_FAILED: &str = "The node could not save the change";
const WRITE_FAILED_KIND: &str = "write_failed";
const NOT_SAVED: &str = "provider change not saved";
const BUILTIN_PROVIDER_KIND: &str = "builtin_provider";
const HUB_PROVIDER_KIND: &str = "hub_provider";
const PROVIDER_EXISTS_KIND: &str = "provider_exists";
const LENT_PROVIDER_KIND: &str = "lent_provider";
const PARTLY_RENAMED_KIND: &str = "partly_renamed";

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
    /// The `api_key` as written when it holds no key to hide: one whole
    /// reference, or `""` for no key.
    api_key_text: Option<String>,
    /// The table as written, comments included, its key hidden.
    toml: Option<String>,
    problems: Vec<String>,
    saved_provider_accounts: bool,
    /// On a hub, the nodes given the provider or an account of it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    lent_to: Vec<String>,
}

impl Listed {
    fn of(slug: &str, kind: Kind, def: Option<&ProviderDef>) -> Self {
        let api_key = def
            .and_then(|def| def.api_key.as_ref())
            .map(ApiKeySetting::as_written);
        Self {
            slug: slug.to_owned(),
            kind,
            hub: None,
            display_name: resolve_display_name(slug, def),
            written: false,
            definition: def.map(ProviderForm::of),
            references: def.map(references).unwrap_or_default(),
            api_key: ApiKeyState::of(api_key),
            api_key_text: ApiKeyState::shown(api_key).map(str::to_owned),
            toml: None,
            problems: Vec::new(),
            saved_provider_accounts: false,
            lent_to: Vec::new(),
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
    provider_accounts_deleted: usize,
}

/// A save from the form: the form's keys, and whether the keys saved on the
/// node for the provider, or read from its environment, may follow its base
/// URL to another origin.
#[derive(Deserialize)]
struct FormSave {
    #[serde(default)]
    keep_credentials_for_new_origin: bool,
    #[serde(flatten)]
    form: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Text {
    toml: String,
    #[serde(default)]
    keep_credentials_for_new_origin: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rename {
    to: String,
}

#[derive(Serialize)]
struct Renamed {
    revision: String,
    slug: String,
    warnings: Vec<ProviderRenameWarning>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Removal {
    #[serde(default)]
    delete_provider_accounts: bool,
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
    BuiltinKey(String),
    #[error("{BASE_URL}")]
    BaseUrl,
    #[error("{HIDDEN_KEY}")]
    HiddenKey,
    /// The base URL moves to another origin and a key meant for the old one
    /// would follow it: the key written, or one saved on the node or read
    /// from its environment.
    #[error("{KEY_FOR_OLD_ORIGIN}")]
    KeyForOldOrigin {
        written_key: bool,
        keys_elsewhere: bool,
    },
    /// The nodes that hold the provider would refuse it as edited, for this
    /// code.
    #[error(
        "The hub lends this provider to nodes, and they would refuse it as edited ({0}). Change the edit, or take the provider off those nodes first"
    )]
    Unlendable(&'static str),
    #[error("What the hub lends these nodes would no longer fit in one link message: {}. Make the provider smaller, or take it off them first", .0.join(", "))]
    TooLarge(Vec<String>),
    /// The provider was removed at this revision, but a provider account saved
    /// for it was not deleted.
    #[error("{PROVIDER_ACCOUNTS_KEPT}")]
    ProviderAccountsKept(String),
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
    #[error(transparent)]
    Rename(ProviderRenameError),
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
            Self::Rename(error) => rename_status(error),
            Self::Slug(_)
            | Self::Incomplete
            | Self::BuiltinKey(_)
            | Self::BaseUrl
            | Self::HiddenKey
            | Self::KeyForOldOrigin { .. }
            | Self::Unlendable(_)
            | Self::TooLarge(_)
            | Self::Invalid(_)
            | Self::Text(_)
            | Self::Check(_) => StatusCode::UNPROCESSABLE_ENTITY,
            Self::ProviderAccountsKept(_) | Self::File(_) | Self::Failed(_) | Self::Managing(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        }
    }

    /// The fields the answer adds beside the error and its kind.
    fn details(&self) -> Vec<(&'static str, Value)> {
        match self {
            Self::Lent(nodes) | Self::TooLarge(nodes) => {
                vec![(NODES_FIELD, json!(nodes))]
            }
            Self::Unlendable(code) => vec![(CODE_FIELD, json!(code))],
            Self::KeyForOldOrigin {
                written_key,
                keys_elsewhere,
            } => vec![
                (WRITTEN_KEY_FIELD, json!(written_key)),
                (KEYS_ELSEWHERE_FIELD, json!(keys_elsewhere)),
            ],
            Self::ProviderAccountsKept(revision) => vec![(REVISION_FIELD, json!(revision))],
            _ => Vec::new(),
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
            Self::HiddenKey => HIDDEN_KEY_KIND,
            Self::KeyForOldOrigin { .. } => KEY_FOR_OLD_ORIGIN_KIND,
            Self::Unlendable(_) => UNLENDABLE_KIND,
            Self::TooLarge(_) => TOO_LARGE_KIND,
            Self::ProviderAccountsKept(_) => PROVIDER_ACCOUNTS_KEPT_KIND,
            Self::Invalid(_) | Self::Check(ProvidersCheckError::Invalid(_)) => INVALID_KIND,
            Self::Check(ProvidersCheckError::Reference) => REFERENCE_KIND,
            Self::Text(error) => text_kind(error),
            Self::File(_) | Self::Failed(_) | Self::Managing(_) => WRITE_FAILED_KIND,
            Self::Rename(error) => rename_kind(error),
        }
    }
}

fn rename_status(error: &ProviderRenameError) -> StatusCode {
    match error {
        ProviderRenameError::Invalid(..) | ProviderRenameError::StopsLending { .. } => {
            StatusCode::UNPROCESSABLE_ENTITY
        }
        ProviderRenameError::UnknownProvider(_) => StatusCode::NOT_FOUND,
        ProviderRenameError::Stale => StatusCode::PRECONDITION_FAILED,
        ProviderRenameError::BuiltinProvider(_)
        | ProviderRenameError::HubProvider(_)
        | ProviderRenameError::ProviderExists(_)
        | ProviderRenameError::NameInUse(_)
        | ProviderRenameError::Lent(_)
        | ProviderRenameError::HubRenameCollides { .. }
        | ProviderRenameError::Busy(_) => StatusCode::CONFLICT,
        ProviderRenameError::PartlyRenamed { .. }
        | ProviderRenameError::Lending(_)
        | ProviderRenameError::File(_)
        | ProviderRenameError::GlobalConfig(_)
        | ProviderRenameError::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn rename_kind(error: &ProviderRenameError) -> &'static str {
    match error {
        ProviderRenameError::Invalid(..) => INVALID_KIND,
        ProviderRenameError::UnknownProvider(_) => UNKNOWN_KIND,
        ProviderRenameError::BuiltinProvider(_) => BUILTIN_PROVIDER_KIND,
        ProviderRenameError::HubProvider(_) => HUB_PROVIDER_KIND,
        ProviderRenameError::ProviderExists(_)
        | ProviderRenameError::NameInUse(_)
        | ProviderRenameError::HubRenameCollides { .. } => PROVIDER_EXISTS_KIND,
        ProviderRenameError::Lent(_) => LENT_PROVIDER_KIND,
        ProviderRenameError::StopsLending { .. } => UNLENDABLE_KIND,
        ProviderRenameError::Stale => STALE_KIND,
        ProviderRenameError::Busy(_) => BUSY_KIND,
        ProviderRenameError::PartlyRenamed { .. } => PARTLY_RENAMED_KIND,
        ProviderRenameError::Lending(_)
        | ProviderRenameError::File(_)
        | ProviderRenameError::GlobalConfig(_)
        | ProviderRenameError::Storage(_) => WRITE_FAILED_KIND,
    }
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(PROVIDERS_PATH, get(list))
        .route(SCHEMA_PATH, get(schema))
        .route(PROVIDER_PATH, put(save_form).delete(remove))
        .route(TEXT_PATH, put(save_text))
        .route(RENAME_PATH, post(rename))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

/// The links of the hub this node is, which lends its custom providers.
pub(super) fn hub_links(state: &NodeState) -> Option<Arc<LinkHub>> {
    state.hub_links.as_ref().and_then(Weak::upgrade)
}

async fn list(State(state): State<Arc<NodeState>>) -> Response {
    let state_dir = state.state_dir.clone();
    let links = hub_links(&state);
    blocking(move || {
        let (file, broken) = ProvidersFile::load_for_editing().map_err(Refusal::File)?;
        let revision = revision_of(&file);
        let providers = listed(&file, &broken, &state_dir, links.as_deref());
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
/// defines in its place, then each built-in left alone. On a hub, a custom
/// provider nodes hold lists why the hub does not lend it as written.
fn listed(
    file: &ProvidersFile,
    broken: &SetAside,
    state_dir: &StateDir,
    links: Option<&LinkHub>,
) -> Vec<Listed> {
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
                    .map(|key| Refusal::BuiltinKey(key.to_owned()).to_string()),
            );
        }
        if defined.contains_key(slug) {
            problems.push(SHADOWS_HUB.to_owned());
        }
        let mut lent_to = Vec::new();
        if kind == Kind::Custom
            && let Some(links) = links
        {
            match links.hub_provider_accounts().holders_of(slug) {
                Ok(holders) => lent_to = holders,
                Err(error) => {
                    tracing::warn!(provider = %slug, %error, "could not tell which nodes the hub lends a provider to");
                }
            }
            match lending_break(links, slug, file) {
                Ok(Some(LendingBreak::Refused(code))) => problems.push(format!("{UNLENT} ({code})")),
                Ok(Some(LendingBreak::TooLarge(nodes))) => {
                    problems.push(format!("{WITHHELD}: {}", nodes.join(", ")));
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(provider = %slug, %error, "could not tell whether the hub lends a provider");
                }
            }
        }
        Listed {
            written: true,
            api_key: file.api_key_state(slug),
            api_key_text: file.shown_api_key(slug).map(str::to_owned),
            toml: file.provider_text(slug),
            problems,
            lent_to,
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
            saved_provider_accounts: list_provider_accounts(state_dir, &listed.slug)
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
        (DEFAULT_MODEL_FIELD, &def.default_model),
    ]
    .into_iter()
    .filter(|(_, value)| value.as_deref().is_some_and(holds_reference))
    .map(|(field, _)| field)
    .collect()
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
    let (
        FormSave {
            keep_credentials_for_new_origin: keep_elsewhere,
            form: sent,
        },
        form,
    ) = match serde_json::from_value::<FormSave>(sent).and_then(|save| {
        let form = serde_json::from_value::<ProviderForm>(Value::Object(save.form.clone()))?;
        Ok((save, form))
    }) {
        Ok(parsed) => parsed,
        Err(error) => return Refusal::Invalid(error.to_string()).into(),
    };
    let links = hub_links(&state);
    let state_dir = state.state_dir.clone();
    blocking(move || {
        let _turn = links.as_deref().map(LinkHub::granting);
        let (created, revision) = save_provider(&slug, Some(&expected), &guard, |file, broken| {
            if broken.contains_key(&slug) {
                return Err(Refusal::Broken);
            }
            others_load(broken, &slug)?;
            let (previous, created) = target(file, &slug)?;
            let form = if built_in(&slug) {
                builtin_form(&sent, previous.as_ref())?
            } else {
                form.clone()
            };
            if form.sends_hidden_key()
                && previous
                    .as_ref()
                    .is_none_or(|previous| previous.api_key.is_none())
            {
                return Err(Refusal::HiddenKey);
            }
            let key_edit = form.key_edit();
            let def = form.apply(previous.as_ref());
            screen(&slug, previous.as_ref(), &def)?;
            keys_stay(
                &slug,
                previous.as_ref(),
                &def,
                key_edit,
                &state_dir,
                keep_elsewhere,
            )?;
            file.upsert(slug.clone(), def).map_err(Refusal::File)?;
            keeps_lending(links.as_deref(), &slug, file)?;
            Ok(created)
        })?;
        tracing::info!(provider = %slug, created, "saved a provider from the form");
        Ok(saved(links.as_deref(), revision, created))
    })
    .await
}

/// The form `sent` for a built-in written as `previous`: each key a
/// built-in does not read keeps its written value where the form leaves it
/// out or blank, and one the form changes is refused. A `models` entry
/// keeps the keys of the written entry with its id.
fn builtin_form(
    sent: &Map<String, Value>,
    previous: Option<&ProviderDef>,
) -> Result<ProviderForm, Refusal> {
    let before = previous
        .map(|previous| serde_json::to_value(ProviderForm::of(previous)))
        .transpose()
        .map_err(|error| Refusal::Invalid(error.to_string()))?
        .unwrap_or_default();
    let before = before.as_object();
    let mut merged = sent.clone();
    for key in BUILTIN_IGNORED_FIELDS {
        keep_unread(&mut merged, before, key)?;
    }
    let defaults_before = before.and_then(|before| before.get(MODEL_DEFAULTS_FIELD));
    let defaults = merged.entry(MODEL_DEFAULTS_FIELD).or_insert(Value::Null);
    keep_unread_model(defaults, defaults_before)?;
    let models_before = before
        .and_then(|before| before.get(MODELS_FIELD))
        .and_then(Value::as_array);
    if let Some(models) = merged.get_mut(MODELS_FIELD).and_then(Value::as_array_mut) {
        for model in models {
            let model_before = models_before.and_then(|models_before| {
                models_before
                    .iter()
                    .find(|entry| entry.get(MODEL_ID_FIELD) == model.get(MODEL_ID_FIELD))
            });
            keep_unread_model(model, model_before)?;
        }
    }
    serde_json::from_value(Value::Object(merged))
        .map_err(|error| Refusal::Invalid(error.to_string()))
}

/// [`builtin_form`] for the model keys of `sent`, a `model_defaults` table
/// or a `models` entry, against `before`.
fn keep_unread_model(sent: &mut Value, before: Option<&Value>) -> Result<(), Refusal> {
    let before = before.and_then(Value::as_object);
    let unread: BTreeSet<String> = sent
        .as_object()
        .into_iter()
        .chain(before)
        .flat_map(Map::keys)
        .filter(|key| *key != MODEL_ID_FIELD && !BUILTIN_MODEL_FIELDS.contains(&key.as_str()))
        .cloned()
        .collect();
    if unread.is_empty() {
        return Ok(());
    }
    let mut fields = sent.as_object().cloned().unwrap_or_default();
    for key in &unread {
        keep_unread(&mut fields, before, key)?;
    }
    if !fields.is_empty() {
        *sent = Value::Object(fields);
    }
    Ok(())
}

/// Keeps `before`'s value of `key`, a key a built-in does not read, where
/// `sent` leaves it out or blank, and refuses another value.
fn keep_unread(
    sent: &mut Map<String, Value>,
    before: Option<&Map<String, Value>>,
    key: &str,
) -> Result<(), Refusal> {
    let blank = |value: &&Value| matches!(value, Value::Null | Value::Bool(false));
    let written = before
        .and_then(|before| before.get(key))
        .filter(|value| !blank(value));
    match sent.get(key).filter(|value| !blank(value)) {
        None => {
            if let Some(written) = written {
                sent.insert(key.to_owned(), written.clone());
            }
            Ok(())
        }
        Some(value) if Some(value) == written => Ok(()),
        Some(_) => Err(Refusal::BuiltinKey(key.to_owned())),
    }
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
    let Ok(Text {
        toml,
        keep_credentials_for_new_origin: keep_elsewhere,
    }) = serde_json::from_slice::<Text>(&body)
    else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND);
    };
    let links = hub_links(&state);
    let state_dir = state.state_dir.clone();
    blocking(move || {
        let _turn = links.as_deref().map(LinkHub::granting);
        let (created, revision) = save_provider(&slug, Some(&expected), &guard, |file, broken| {
            others_load(broken, &slug)?;
            let (previous, created) = target(file, &slug)?;
            let key_edit = file
                .replace_provider_text(&slug, &toml)
                .map_err(Refusal::Text)?;
            let def = file.get(&slug).cloned().unwrap_or_default();
            screen(&slug, previous.as_ref(), &def)?;
            keys_stay(
                &slug,
                previous.as_ref(),
                &def,
                key_edit,
                &state_dir,
                keep_elsewhere,
            )?;
            keeps_lending(links.as_deref(), &slug, file)?;
            Ok(created)
        })?;
        tracing::info!(provider = %slug, created, "saved a provider from its text");
        Ok(saved(links.as_deref(), revision, created))
    })
    .await
}

/// Refuses moving `slug`'s base URL from `previous`'s to another origin
/// while a key meant for the old one would follow it: the key written,
/// which the save kept, or, unless `keep_elsewhere` lets them follow, a
/// provider account saved for `slug`, an account's `api_key`, the variable
/// a kept `{env:NAME}` reads, or the fallback variable wherever it still
/// applies.
fn keys_stay(
    slug: &str,
    previous: Option<&ProviderDef>,
    def: &ProviderDef,
    key_edit: KeyEdit,
    state_dir: &StateDir,
    keep_elsewhere: bool,
) -> Result<(), Refusal> {
    let before = previous.and_then(|previous| previous.base_url.as_deref());
    if !moves_origin(before, def.base_url.as_deref()) {
        return Ok(());
    }
    let written_key = key_edit == KeyEdit::Kept
        && def
            .api_key
            .as_ref()
            .is_some_and(|api_key| !api_key.is_disabled() && api_key.env_name().is_none());
    let named_before = previous
        .and_then(|previous| previous.api_key.as_ref())
        .and_then(ApiKeySetting::env_name);
    let kept_variable = def
        .api_key
        .as_ref()
        .and_then(ApiKeySetting::env_name)
        .is_some_and(|variable| named_before == Some(variable));
    let fallback =
        (previous.is_some() || built_in(slug)) && provider_fallback_env(slug, Some(def)).is_some();
    let account_keys = def.accounts.iter().any(|account| {
        account
            .api_key
            .as_ref()
            .is_some_and(|api_key| !api_key.is_disabled())
    });
    let keys_elsewhere = !keep_elsewhere
        && (kept_variable || fallback || account_keys || has_saved(state_dir, slug)?);
    if written_key || keys_elsewhere {
        Err(Refusal::KeyForOldOrigin {
            written_key,
            keys_elsewhere,
        })
    } else {
        Ok(())
    }
}

fn has_saved(state_dir: &StateDir, slug: &str) -> Result<bool, Refusal> {
    list_provider_accounts(state_dir, slug)
        .map(|saved| !saved.is_empty())
        .map_err(|error| Refusal::Failed(error.to_string()))
}

/// Refuses an edit of `slug`, made in `file`, that would stop the hub this
/// node is lending it to a node that holds it.
fn keeps_lending(links: Option<&LinkHub>, slug: &str, file: &ProvidersFile) -> Result<(), Refusal> {
    let Some(links) = links else {
        return Ok(());
    };
    match lending_break(links, slug, file).map_err(Refusal::Failed)? {
        None => Ok(()),
        Some(LendingBreak::Refused(code)) => Err(Refusal::Unlendable(code)),
        Some(LendingBreak::TooLarge(nodes)) => Err(Refusal::TooLarge(nodes)),
    }
}

/// Refuses renaming `from` to `to` in `file` when the hub this node is
/// lends `from` to nodes that would refuse it, or could no longer hold
/// what they are lent, under the new slug.
fn keeps_lending_renamed(
    links: Option<&LinkHub>,
    from: &str,
    to: &str,
    file: &ProvidersFile,
) -> Result<(), ProviderRenameError> {
    let Some(links) = links else {
        return Ok(());
    };
    let reason = match rename_lending_break(links, from, to, file) {
        Ok(None) => return Ok(()),
        Ok(Some(LendingBreak::Refused(REFUSED_SLUG))) => {
            format!("a node takes a slug of up to {MAX_HUB_PROVIDER_SLUG_CHARS} characters")
        }
        Ok(Some(LendingBreak::Refused(code))) => format!("they refuse its definition ({code})"),
        Ok(Some(LendingBreak::TooLarge(nodes))) => format!(
            "what it lends {} would no longer fit in one link message",
            nodes.join(", ")
        ),
        Err(error) => return Err(ProviderRenameError::Lending(error)),
    };
    Err(ProviderRenameError::StopsLending {
        from: from.to_owned(),
        to: to.to_owned(),
        reason,
    })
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
    let links = hub_links(&state);
    let state_dir = state.state_dir.clone();
    blocking(move || {
        if built_in(&slug) {
            return Err(Refusal::Builtin);
        }
        let _turn = links.as_deref().map(LinkHub::granting);
        if let Some(links) = &links {
            let holders = links
                .hub_provider_accounts()
                .holders_of(&slug)
                .map_err(|error| Refusal::Failed(error.to_string()))?;
            if !holders.is_empty() {
                return Err(Refusal::Lent(holders));
            }
        }
        let removed = save_provider(&slug, Some(&expected), &guard, |file, broken| {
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
        });
        let revision = match removed {
            Ok(((), revision)) => {
                told(links.as_deref());
                revision
            }
            Err(Refusal::Unknown)
                if removal.delete_provider_accounts && has_saved(&state_dir, &slug)? =>
            {
                ProvidersFile::load_for_editing()
                    .map(|(file, _)| revision_of(&file))
                    .map_err(Refusal::File)?
            }
            Err(refusal) => return Err(refusal),
        };
        let provider_accounts_deleted = if removal.delete_provider_accounts {
            guarded(&guard, || sign_out_all(&state_dir, &slug)).map_err(|refusal| {
                tracing::error!(provider = %slug, error = %refusal, "removed a provider but not every account saved for it");
                Refusal::ProviderAccountsKept(revision.clone())
            })?
        } else {
            0
        };
        tracing::info!(provider = %slug, provider_accounts_deleted, "removed a provider");
        Ok(with_etag(
            &revision.clone(),
            Json(Removed {
                revision,
                provider_accounts_deleted,
            }),
        ))
    })
    .await
}

/// Renames the custom provider `slug` everywhere the node names it, as
/// [`rename_provider`] does, at the revision `If-Match` names. On a hub, the
/// nodes it lends the provider to follow. A rename that stopped finishes at
/// any revision when asked for again.
async fn rename(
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
    let Ok(Rename { to }) = serde_json::from_slice(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND);
    };
    let links = hub_links(&state);
    let state_dir = state.state_dir.clone();
    blocking(move || {
        let _turn = links.as_deref().map(LinkHub::granting);
        let renamed = guarded(&guard, || {
            rename_provider(&state_dir, &slug, &to, Locking::Required, |file| {
                if revision_of(file) != expected {
                    return Err(ProviderRenameError::Stale);
                }
                keeps_lending_renamed(links.as_deref(), &slug, &to, file)
            })
            .map_err(Refusal::Rename)
        })?;
        let revision = ProvidersFile::load()
            .map(|file| revision_of(&file))
            .map_err(Refusal::File)?;
        rescreen_lent();
        told(links.as_deref());
        Ok(with_etag(
            &revision.clone(),
            Json(Renamed {
                revision,
                slug: to,
                warnings: renamed.warnings,
            }),
        ))
    })
    .await
}

/// Signs out of every provider account saved for `slug`, as `caudra auth logout
/// --all` does, answering how many there were.
fn sign_out_all(state_dir: &StateDir, slug: &str) -> Result<usize, Refusal> {
    let saved = list_provider_accounts(state_dir, slug)
        .map_err(|error| Refusal::Failed(error.to_string()))?;
    for (name, _) in &saved {
        sign_out(state_dir, slug, name).map_err(|error| Refusal::Failed(error.to_string()))?;
    }
    Ok(saved.len())
}

/// `slug`'s provider as the file defines it, as far as it loads when it
/// was set aside, and whether a save creates it, which only a free slug a
/// custom provider may take allows.
fn target(file: &ProvidersFile, slug: &str) -> Result<(Option<ProviderDef>, bool), Refusal> {
    if file.provider_slugs().iter().any(|written| written == slug) {
        let previous = file
            .get(slug)
            .cloned()
            .or_else(|| file.lenient_provider(slug));
        return Ok((previous, false));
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
            return Err(Refusal::BuiltinKey(key.to_owned()));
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
/// then has `slug`'s provider accounts read again. With `expected`, only at that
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
        file.declare_latest_version();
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
fn told(links: Option<&LinkHub>) {
    if let Some(links) = links {
        links.hub_provider_accounts().lending_changed();
    }
}

fn saved(links: Option<&LinkHub>, revision: String, created: bool) -> Response {
    told(links);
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
            Refusal::File(error) | Refusal::Rename(ProviderRenameError::File(error)) => {
                file_refusal(&error)
            }
            Refusal::Managing(refusal) => refusal.into_response(),
            Refusal::Rename(
                error @ (ProviderRenameError::GlobalConfig(_) | ProviderRenameError::Storage(_)),
            ) => Refusal::Failed(error.to_string()).into(),
            Refusal::Failed(error) => {
                tracing::error!(%error, "{NOT_SAVED}");
                refused(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    WRITE_FAILED,
                    WRITE_FAILED_KIND,
                )
            }
            refusal => {
                let details = refusal.details();
                if details.is_empty() {
                    return refused(refusal.status(), &refusal.to_string(), refusal.kind());
                }
                let mut body = Map::from_iter([
                    (ERROR_FIELD.to_owned(), json!(refusal.to_string())),
                    (KIND_FIELD.to_owned(), json!(refusal.kind())),
                ]);
                body.extend(
                    details
                        .into_iter()
                        .map(|(field, value)| (field.to_owned(), value)),
                );
                let answer = (refusal.status(), Json(body));
                match &refusal {
                    Refusal::ProviderAccountsKept(revision) => with_etag(revision, answer),
                    _ => answer.into_response(),
                }
            }
        }
    }
}

fn text_kind(error: &ProviderTextError) -> &'static str {
    match error {
        ProviderTextError::Syntax { .. } => SYNTAX_KIND,
        ProviderTextError::Missing => MISSING_TABLE_KIND,
        ProviderTextError::Foreign { .. } => FOREIGN_TABLE_KIND,
        ProviderTextError::Elsewhere { .. } => ELSEWHERE_KIND,
        ProviderTextError::Unknown { .. } => UNKNOWN_KEY_KIND,
        ProviderTextError::Placeholder | ProviderTextError::HiddenElsewhere { .. } => {
            HIDDEN_KEY_KIND
        }
        ProviderTextError::TooDeep => TOO_DEEP_KIND,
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
        | ProvidersFileError::ProviderAccounts(_)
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

    use caudra_config::config_file::CONFIG_FILE;
    use caudra_config::providers::{
        HIDDEN_API_KEY, PROVIDERS_FILE, PROVIDERS_FORMAT, RESERVED_KEYS, custom_api_key_env,
    };
    use caudra_link::control::{
        MAX_HUB_EFFORT_VALUE_CHARS, MAX_HUB_EFFORT_VALUES, MAX_HUB_MODEL_ID_CHARS,
        MAX_HUB_PROVIDER_MODELS, REFUSED_DEFAULT_MODEL,
    };
    use caudra_link::identity::{Encoded, Locator};
    use caudra_providers::provider_accounts::hub::{CustomProvider, define_hub_providers};
    use caudra_storage::auth::ProviderCredentials;
    use caudra_storage::paths::config_dir_path;
    use caudra_storage::provider_accounts::{
        AccountIdentity, ProviderAccountId, ProviderAccountName, StoredProviderAccount,
        StoredSecret, save_provider_account,
    };
    use http::Method;
    use http::header::{ETAG, IF_MATCH};
    use reqwest::RequestBuilder;
    use test_case::test_case;

    use super::*;
    use crate::follow_provider_account_renames;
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

[[ninfer-4090.accounts]]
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
    const STALE_NODE: &str = "node-b";
    const PROVIDER_ACCOUNT: &str = "work";
    const RESERVED_SLUGS: &str = include_str!("../../web/client/src/providers/reserved-slugs.ts");
    const TENURE: Locator = Encoded([1; 16]);
    const STALE_REVISION: &str = "0000";
    const NINFER_OUTPUT: u64 = 32_768;
    const NINFER_EFFORTS: [&str; 4] = ["none", "low", "medium", "xhigh"];
    const KEEP_CREDENTIALS_FIELD: &str = "keep_credentials_for_new_origin";
    const API_KEY_FIELD: &str = "api_key";
    const KEYLESS_LINE: &str = "api_key = \"\"\n";
    const NEW_KEY: &str = "sk-new-key";
    const OLD_VARIABLE: &str = "CAUDRA_TEST_OLD_ORIGIN_KEY";
    const NEW_VARIABLE: &str = "CAUDRA_TEST_NEW_ORIGIN_KEY";
    const URL: &str = "http://127.0.0.1:8080/v1";
    const SAME_ORIGIN_URL: &str = "http://127.0.0.1:8080/v2";
    const MOVED_URL: &str = "http://127.0.0.1:9090/v1";
    const MIXED_KEY_SUFFIX: &str = "{env:HOME}";
    const FILE_REFERENCE: &str = "{file:~/ninfer.key}";
    const OTHER_DEFAULT_MODEL: &str = "other-provider/model";
    const SCHEMA_SLUG: &str = "schema";
    const BUILTIN_TABLE: &str = "[anthropic]\nprotocol = \"anthropic\"\n\n[anthropic.model_defaults]\nsupports_thinking = true\ncontext_window = 100000\n";
    const BUILTIN_PROTOCOL: &str = "protocol = \"anthropic\"";
    const BUILTIN_THINKING: &str = "supports_thinking = true";
    const BUILTIN_CHANGED_WINDOW: &str = "context_window = 200000";
    const EFFORT_TYPE: &str = "effort";
    const TO_FIELD: &str = "to";
    const RENAMED_SLUG: &str = "ninfer";
    const LENT_TO_FIELD: &str = "lent_to";
    const HUB_SLUG: &str = "hubbed";
    const BROKEN_TOML: &str = "[[[";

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

    fn rename_path(slug: &str) -> String {
        RENAME_PATH.replace("{slug}", slug)
    }

    fn rename_to(node: &Node, from: &str, to: &str) -> (Reply, Value) {
        let revision = node.revision();
        node.write(
            Method::POST,
            &rename_path(from),
            Some(&revision),
            Some(json!({ (TO_FIELD): to })),
        )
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
        with_key(KEY)
    }

    fn with_key(key: &str) -> String {
        NINFER.replace(DISCOVER, &format!("{DISCOVER}api_key = \"{key}\"\n"))
    }

    /// `form` with each key of `changes` in place of its own.
    fn changed(mut form: Value, changes: &str) -> Value {
        let changes: Map<String, Value> = serde_json::from_str(changes).unwrap();
        for (key, value) in changes {
            form[key] = value;
        }
        form
    }

    /// Lends `provider`'s provider account [`PROVIDER_ACCOUNT`] to [`NODE`].
    fn lend(node: &Node, provider: &str) {
        lend_to(node, NODE, provider);
    }

    /// Lends `provider`'s provider account [`PROVIDER_ACCOUNT`] to `id`.
    fn lend_to(node: &Node, id: &str, provider: &str) {
        let links = node.server.server.links().unwrap();
        let lending = links.hub_provider_accounts();
        let held = Assignment {
            provider: provider.to_owned(),
            provider_account: ProviderAccountName::new(PROVIDER_ACCOUNT).unwrap(),
            keyless: false,
        };
        lending
            .replace(id, lending.revision().unwrap(), Some(&TENURE), vec![held])
            .unwrap()
            .unwrap();
    }

    fn assert_refused(reply: &Reply, body: &Value, kind: &str) {
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        assert_eq!(body[KIND_FIELD], kind);
    }

    fn save_key(state_dir: &StateDir) {
        let provider_account = StoredProviderAccount {
            secret: StoredSecret::ApiKey(ProviderCredentials {
                api_key: KEY.to_owned(),
                host: None,
                origin: None,
            }),
            identity: AccountIdentity::default(),
            created_at: 0,
        };
        let name = ProviderAccountName::new(PROVIDER_ACCOUNT).unwrap();
        save_provider_account(
            state_dir,
            &ProviderAccountId::new(SLUG, name),
            &provider_account,
        )
        .unwrap();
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
        assert_eq!(ninfer["saved_provider_accounts"], true);
        assert_eq!(
            ninfer["definition"]["model_defaults"]["max_output_tokens"],
            32768
        );
        assert!(
            text.contains(&format!("api_key = \"{HIDDEN_API_KEY}\"")),
            "{text}"
        );
        assert!(text.contains(OUTPUT), "{text}");
        assert!(!text.contains(PROVIDER_ACCOUNT), "{text}");
        let untouched = listed(&list, UNTOUCHED_BUILTIN);
        assert_eq!(untouched["kind"], "builtin");
        assert_eq!(untouched["written"], false);
        assert_eq!(untouched["api_key"], "unset");
        assert!(untouched["definition"].is_null());
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_form_edit_keeps_every_comment_and_the_provider_accounts() {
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
    #[test_case("[[ninfer-4090.accounts]]\nname = \"home\"\n", ELSEWHERE_KIND ; "accounts")]
    #[test_case("[ninfer-4090]\napi_key = \"sk-canary-providers-5e1b\" stray\n", SYNTAX_KIND ; "a_syntax_error_on_the_key_line")]
    #[test_case("[ninfer-4090]\nprotocol = \"openai\"\nbase_url = \"<hidden>\"\n", HIDDEN_KEY_KIND ; "the_hidden_key_as_the_base_url")]
    #[test_case("[ninfer-4090]\napi_key = \"<hidden>\"\nprotocol = \"openai\"\nbase_url = \"http://127.0.0.1:8080/v1\"\n", HIDDEN_KEY_KIND ; "the_hidden_key_without_one_written")]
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
            Refusal::BuiltinKey(PROTOCOL_KEY.to_owned()).to_string()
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
        let (renamed, renamed_body) = node.write(
            Method::POST,
            &rename_path(SLUG),
            revision,
            Some(json!({ (TO_FIELD): RENAMED_SLUG })),
        );

        for (reply, body) in [
            (saved, saved_body),
            (removed, removed_body),
            (renamed, renamed_body),
        ] {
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
        lend(&node, SLUG);
        let lending = node.server.server.links().unwrap().hub_provider_accounts();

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
            Some(json!({ "delete_provider_accounts": true })),
        );

        assert_eq!(lent.status, StatusCode::CONFLICT, "{}", lent.body);
        assert_eq!(lent_body[KIND_FIELD], LENT_KIND);
        assert_eq!(lent_body[NODES_FIELD], json!([NODE]));
        assert_eq!(unchanged, before);
        assert_eq!(removed.status, StatusCode::OK, "{}", removed.body);
        assert_eq!(removed_body["provider_accounts_deleted"], 1);
        assert!(ProvidersFile::load().unwrap().get(SLUG).is_none());
        assert!(
            list_provider_accounts(&node.server.state_dir, SLUG)
                .unwrap()
                .is_empty()
        );
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_rename_lists_the_provider_and_its_accounts_by_the_new_slug() {
        if !own_config() {
            return;
        }
        write_providers(NINFER);
        let node = Node::start();
        save_key(&node.server.state_dir);

        let (reply, body) = rename_to(&node, SLUG, RENAMED_SLUG);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(body["slug"], RENAMED_SLUG);
        assert_eq!(
            body["warnings"],
            json!([{
                "kind": "env_name",
                "from": custom_api_key_env(SLUG),
                "to": custom_api_key_env(RENAMED_SLUG),
                "set": false,
            }])
        );
        assert_eq!(
            reply.headers[ETAG],
            format!("\"{}\"", body[REVISION_FIELD].as_str().unwrap())
        );
        let list = node.list();
        assert!(listed(&list, SLUG).is_null());
        let renamed = listed(&list, RENAMED_SLUG);
        assert_eq!(renamed["kind"], "custom");
        assert_eq!(renamed["saved_provider_accounts"], true);
        assert!(written().contains(&format!("[[{RENAMED_SLUG}.accounts]]")));
        println!("{OWN_CONFIG_DONE}");
    }

    #[test_case(SLUG, "Ninfer", StatusCode::UNPROCESSABLE_ENTITY, INVALID_KIND ; "invalid")]
    #[test_case("absent", RENAMED_SLUG, StatusCode::NOT_FOUND, UNKNOWN_KIND ; "unknown")]
    #[test_case(BUILTIN_SLUG, RENAMED_SLUG, StatusCode::CONFLICT, BUILTIN_PROVIDER_KIND ; "builtin")]
    #[test_case(SLUG, UNTOUCHED_BUILTIN, StatusCode::CONFLICT, PROVIDER_EXISTS_KIND ; "onto_a_builtin")]
    #[test_case(HUB_SLUG, RENAMED_SLUG, StatusCode::CONFLICT, HUB_PROVIDER_KIND ; "hub_defined")]
    fn a_refused_rename_changes_nothing(from: &str, to: &str, status: StatusCode, kind: &str) {
        if !own_config() {
            return;
        }
        write_providers(NINFER);
        let hubbed = ProvidersFile::load().unwrap().get(SLUG).cloned().unwrap();
        define_hub_providers(vec![CustomProvider::of(HUB_SLUG, &hubbed).unwrap()]);
        let before = written();
        let node = Node::start();

        let (reply, body) = rename_to(&node, from, to);

        assert_eq!(reply.status, status, "{}", reply.body);
        assert_eq!(body[KIND_FIELD], kind);
        assert_eq!(written(), before);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_provider_the_hub_lends_is_renamed_with_what_nodes_hold() {
        if !own_config() {
            return;
        }
        follow_provider_account_renames();
        write_providers(NINFER);
        let node = Node::start();
        save_key(&node.server.state_dir);
        lend(&node, SLUG);
        let lending = node.server.server.links().unwrap().hub_provider_accounts();
        let lent = listed(&node.list(), SLUG)[LENT_TO_FIELD].clone();

        let (reply, _) = rename_to(&node, SLUG, RENAMED_SLUG);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(lent, json!([NODE]));
        assert_eq!(
            listed(&node.list(), RENAMED_SLUG)[LENT_TO_FIELD],
            json!([NODE])
        );
        assert!(lending.holders_of(SLUG).unwrap().is_empty());
        assert_eq!(lending.holders_of(RENAMED_SLUG).unwrap(), [NODE]);
        println!("{OWN_CONFIG_DONE}");
    }

    /// A node still given an account of a provider the hub no longer
    /// defines is never lent the key of the one a rename gives that slug.
    #[test]
    fn a_provider_rename_onto_a_slug_a_node_still_holds_never_lends_it_the_key() {
        if !own_config() {
            return;
        }
        follow_provider_account_renames();
        write_providers(NINFER);
        let node = Node::start();
        save_key(&node.server.state_dir);
        lend(&node, SLUG);
        lend_to(&node, STALE_NODE, RENAMED_SLUG);
        let lending = node.server.server.links().unwrap().hub_provider_accounts();

        let (reply, _) = rename_to(&node, SLUG, RENAMED_SLUG);

        let allowed = |id: &str| lending.allows(id, &TENURE, RENAMED_SLUG, PROVIDER_ACCOUNT);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert!(allowed(NODE));
        assert!(!allowed(STALE_NODE));
        assert_eq!(lending.holders_of(RENAMED_SLUG).unwrap(), [NODE]);
        println!("{OWN_CONFIG_DONE}");
    }

    /// A lent provider keeps a slug its nodes take: one longer than they
    /// take is refused before anything changes.
    #[test]
    fn a_rename_of_a_lent_provider_to_a_slug_its_nodes_refuse_changes_nothing() {
        if !own_config() {
            return;
        }
        follow_provider_account_renames();
        write_providers(NINFER);
        let node = Node::start();
        lend(&node, SLUG);
        let lending = node.server.server.links().unwrap().hub_provider_accounts();
        let before = written();
        let long = "n".repeat(MAX_HUB_PROVIDER_SLUG_CHARS + 1);

        let (reply, body) = rename_to(&node, SLUG, &long);

        assert_refused(&reply, &body, UNLENDABLE_KIND);
        assert_eq!(written(), before);
        assert_eq!(lending.holders_of(SLUG).unwrap(), [NODE]);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn the_web_refuses_the_slugs_providers_toml_reserves() {
        let start = RESERVED_SLUGS.find('[').unwrap();
        let end = RESERVED_SLUGS.rfind(']').unwrap();
        let reserved: Vec<String> = serde_json::from_str(&RESERVED_SLUGS[start..=end]).unwrap();

        assert_eq!(reserved, RESERVED_KEYS);
    }

    /// A global `caudra.toml` that does not load stops the rename after
    /// `providers.toml` took it, and the same rename finishes it once the
    /// file loads, whatever revision it names.
    #[test]
    fn a_rename_that_stopped_finishes_when_asked_again() {
        if !own_config() {
            return;
        }
        write_providers(NINFER);
        let node = Node::start();
        let global = config_dir_path().unwrap().join(CONFIG_FILE);
        fs::write(&global, BROKEN_TOML).unwrap();

        let (stopped, stopped_body) = rename_to(&node, SLUG, RENAMED_SLUG);
        fs::remove_file(&global).unwrap();
        let (finished, finished_body) = node.write(
            Method::POST,
            &rename_path(SLUG),
            Some(STALE_REVISION),
            Some(json!({ (TO_FIELD): RENAMED_SLUG })),
        );

        assert_eq!(
            stopped.status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{}",
            stopped.body
        );
        assert_eq!(stopped_body[KIND_FIELD], PARTLY_RENAMED_KIND);
        assert_eq!(finished.status, StatusCode::OK, "{}", finished.body);
        assert_eq!(finished_body["slug"], RENAMED_SLUG);
        assert!(ProvidersFile::load().unwrap().get(RENAMED_SLUG).is_some());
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
        write_providers(&keyed());
        let node = Node::start();
        node.list();
        write_providers(&keyed().replace(EFFORT, LOUD));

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
        assert!(written().contains(KEY));
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn the_schema_says_which_providers_read_each_key() {
        let node = Node::start();

        let (reply, body) = node.send(Method::GET, SCHEMA_PATH, |request| request);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let fields = body["provider"].as_array().unwrap();
        let protocol = fields
            .iter()
            .find(|field| field["name"] == PROTOCOL_KEY)
            .unwrap();
        let secret: Vec<&Value> = fields
            .iter()
            .filter(|field| field["secret"] == true)
            .map(|field| &field["name"])
            .collect();
        assert_eq!(protocol["applies_to"], "custom");
        assert_eq!(secret, [API_KEY_FIELD]);
        assert!(!reply.body.contains("\"accounts\""), "{}", reply.body);
    }

    #[test_case(&format!("{KEY}{MIXED_KEY_SUFFIX}"), "set", None ; "a_key_beside_a_reference")]
    #[test_case(FILE_REFERENCE, "reference", Some(FILE_REFERENCE) ; "a_whole_reference")]
    #[test_case("", "unset", Some("") ; "no_key")]
    fn the_list_shows_the_key_as_written_only_when_it_holds_none(
        key: &str,
        state: &str,
        text: Option<&str>,
    ) {
        if !own_config() {
            return;
        }
        write_providers(&with_key(key));
        let node = Node::start();

        let list = node.list();

        let ninfer = listed(&list, SLUG);
        let toml = ninfer["toml"].as_str().unwrap();
        assert_eq!(ninfer["api_key"], state);
        assert_eq!(ninfer["api_key_text"], json!(text));
        assert_eq!(toml.contains(HIDDEN_API_KEY), text.is_none(), "{toml}");
        assert!(!toml.contains(KEY), "{toml}");
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_blank_key_from_the_form_writes_no_key() {
        if !own_config() {
            return;
        }
        write_providers(&keyed());
        let node = Node::start();
        let form = changed(
            listed(&node.list(), SLUG)["definition"].clone(),
            r#"{"api_key": ""}"#,
        );

        let (reply, _) = node.save(SLUG, form);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let text = written();
        assert!(text.contains(KEYLESS_LINE), "{text}");
        assert!(!text.contains(KEY), "{text}");
        println!("{OWN_CONFIG_DONE}");
    }

    #[test_case(MOVED_URL, "{}", Some((true, false)) ; "keeping_every_key")]
    #[test_case(MOVED_URL, r#"{"keep_credentials_for_new_origin": true}"#, Some((true, false)) ; "keeping_the_written_key")]
    #[test_case(MOVED_URL, r#"{"api_key": "sk-new-key"}"#, None ; "a_new_key_reads_no_variable")]
    #[test_case(MOVED_URL, r#"{"api_key": "sk-new-key", "keep_credentials_for_new_origin": true}"#, None ; "a_new_key_and_the_variable_allowed")]
    #[test_case(MOVED_URL, r#"{"api_key": null, "api_key_env": null}"#, Some((false, true)) ; "no_key_written_but_the_variable_kept")]
    #[test_case(MOVED_URL, r#"{"api_key": ""}"#, None ; "no_key")]
    #[test_case(SAME_ORIGIN_URL, "{}", None ; "another_path_at_the_same_origin")]
    fn a_base_url_at_another_origin_takes_a_key_only_when_told(
        base_url: &str,
        changes: &str,
        refused: Option<(bool, bool)>,
    ) {
        if !own_config() {
            return;
        }
        write_providers(&keyed());
        let before = written();
        let node = Node::start();
        let mut form = listed(&node.list(), SLUG)["definition"].clone();
        form[BASE_URL_FIELD] = json!(base_url);

        let (reply, body) = node.save(SLUG, changed(form, changes));

        match refused {
            Some((written_key, keys_elsewhere)) => {
                assert_refused(&reply, &body, KEY_FOR_OLD_ORIGIN_KIND);
                assert_eq!(body[WRITTEN_KEY_FIELD], written_key);
                assert_eq!(body[KEYS_ELSEWHERE_FIELD], keys_elsewhere);
                assert_eq!(written(), before);
            }
            None => assert_eq!(reply.status, StatusCode::OK, "{}", reply.body),
        }
        println!("{OWN_CONFIG_DONE}");
    }

    fn keyless_with_an_account_key() -> String {
        NINFER
            .replace(DISCOVER, &format!("{DISCOVER}{KEYLESS_LINE}"))
            .replace(
                &format!("name = \"{PROVIDER_ACCOUNT}\"\n"),
                &format!("name = \"{PROVIDER_ACCOUNT}\"\napi_key = \"{{env:{NEW_VARIABLE}}}\"\n"),
            )
    }

    #[test_case(BUILTIN_SLUG, &format!("[{BUILTIN_SLUG}]\napi_key = \"{{env:{OLD_VARIABLE}}}\"\n"), &format!(r#"{{"api_key": "{{env:{NEW_VARIABLE}}}"}}"#), true ; "a_builtin_still_reads_its_fallback")]
    #[test_case(SLUG, &keyless_with_an_account_key(), "{}", true ; "an_account_key")]
    #[test_case(SLUG, &with_key(&format!("{{env:{OLD_VARIABLE}}}")), &format!(r#"{{"api_key": "{{env:{NEW_VARIABLE}}}"}}"#), false ; "a_custom_provider_naming_another_variable")]
    fn a_moved_base_url_counts_every_key_it_would_still_send(
        slug: &str,
        table: &str,
        changes: &str,
        keys_elsewhere: bool,
    ) {
        if !own_config() {
            return;
        }
        write_providers(table);
        let before = written();
        let node = Node::start();
        let mut form = listed(&node.list(), slug)["definition"].clone();
        form[BASE_URL_FIELD] = json!(MOVED_URL);

        let (reply, body) = node.save(slug, changed(form, changes));

        if keys_elsewhere {
            assert_refused(&reply, &body, KEY_FOR_OLD_ORIGIN_KIND);
            assert_eq!(body[WRITTEN_KEY_FIELD], false);
            assert_eq!(body[KEYS_ELSEWHERE_FIELD], true);
            assert_eq!(written(), before);
        } else {
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        }
        println!("{OWN_CONFIG_DONE}");
    }

    #[test_case(false, StatusCode::UNPROCESSABLE_ENTITY ; "refused_unless_allowed")]
    #[test_case(true, StatusCode::OK ; "allowed")]
    fn saved_credentials_follow_the_base_url_only_when_allowed(keep: bool, status: StatusCode) {
        if !own_config() {
            return;
        }
        write_providers(&NINFER.replace(DISCOVER, &format!("{DISCOVER}{KEYLESS_LINE}")));
        let node = Node::start();
        save_key(&node.server.state_dir);
        let text = listed(&node.list(), SLUG)["toml"]
            .as_str()
            .unwrap()
            .replace(URL, MOVED_URL);

        let (reply, body) = node.write(
            Method::PUT,
            &TEXT_PATH.replace("{slug}", SLUG),
            Some(&node.revision()),
            Some(json!({ "toml": text, KEEP_CREDENTIALS_FIELD: keep })),
        );

        assert_eq!(reply.status, status, "{}", reply.body);
        if !keep {
            assert_eq!(body[KIND_FIELD], KEY_FOR_OLD_ORIGIN_KIND);
            assert_eq!(body[WRITTEN_KEY_FIELD], false);
            assert_eq!(body[KEYS_ELSEWHERE_FIELD], true);
        }
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_text_at_another_origin_refuses_the_hidden_key() {
        if !own_config() {
            return;
        }
        write_providers(&keyed());
        let before = written();
        let node = Node::start();
        let text = listed(&node.list(), SLUG)["toml"]
            .as_str()
            .unwrap()
            .replace(URL, MOVED_URL);

        let (kept, kept_body) = node.save_text(SLUG, &text);
        let (given, _) = node.write(
            Method::PUT,
            &TEXT_PATH.replace("{slug}", SLUG),
            Some(&node.revision()),
            Some(json!({
                "toml": text.replace(HIDDEN_API_KEY, NEW_KEY),
                KEEP_CREDENTIALS_FIELD: true,
            })),
        );

        assert_refused(&kept, &kept_body, KEY_FOR_OLD_ORIGIN_KIND);
        assert_eq!(kept_body[WRITTEN_KEY_FIELD], true);
        assert_eq!(kept_body[KEYS_ELSEWHERE_FIELD], false);
        assert_eq!(given.status, StatusCode::OK, "{}", given.body);
        assert_ne!(written(), before);
        assert!(!written().contains(KEY));
        println!("{OWN_CONFIG_DONE}");
    }

    #[test_case(false, StatusCode::UNPROCESSABLE_ENTITY ; "without_a_key_written")]
    #[test_case(true, StatusCode::OK ; "with_a_key_written")]
    fn the_hidden_key_in_the_form_keeps_the_key_written(written_key: bool, status: StatusCode) {
        if !own_config() {
            return;
        }
        write_providers(&if written_key {
            keyed()
        } else {
            NINFER.to_owned()
        });
        let node = Node::start();
        let mut form = listed(&node.list(), SLUG)["definition"].clone();
        form[API_KEY_FIELD] = json!(HIDDEN_API_KEY);
        form["model_defaults"]["max_output_tokens"] = json!(CHANGED_TOKENS);

        let (reply, body) = node.save(SLUG, form);

        assert_eq!(reply.status, status, "{}", reply.body);
        if written_key {
            assert_eq!(written(), keyed_header().replace(OUTPUT, CHANGED_OUTPUT));
        } else {
            assert_eq!(body[KIND_FIELD], HIDDEN_KEY_KIND);
        }
        println!("{OWN_CONFIG_DONE}");
    }

    fn keyed_header() -> String {
        format!("version = {}\n\n{}", PROVIDERS_FORMAT.latest, keyed())
    }

    #[test_case(r#"{"model_defaults": {"context_window": 200000}}"#, None ; "a_key_it_reads")]
    #[test_case(r#"{"protocol": "anthropic", "model_defaults": {"context_window": 200000, "supports_thinking": true}}"#, None ; "the_unread_keys_as_written")]
    #[test_case(r#"{"protocol": "openai"}"#, Some(PROTOCOL_KEY) ; "another_protocol")]
    #[test_case(r#"{"model_defaults": {"supports_vision": true}}"#, Some("supports_vision") ; "a_new_unread_model_key")]
    fn a_builtin_form_keeps_the_keys_it_does_not_read(form: &str, refused: Option<&str>) {
        if !own_config() {
            return;
        }
        write_providers(BUILTIN_TABLE);
        let before = written();
        let node = Node::start();

        let (reply, body) = node.save(BUILTIN_SLUG, serde_json::from_str(form).unwrap());

        match refused {
            Some(key) => {
                assert_refused(&reply, &body, BUILTIN_KEY_KIND);
                assert_eq!(
                    body[ERROR_FIELD],
                    Refusal::BuiltinKey(key.to_owned()).to_string()
                );
                assert_eq!(written(), before);
            }
            None => {
                assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
                let after = written();
                assert!(after.contains(BUILTIN_PROTOCOL), "{after}");
                assert!(after.contains(BUILTIN_THINKING), "{after}");
                assert!(after.contains(BUILTIN_CHANGED_WINDOW), "{after}");
            }
        }
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_provider_named_schema_is_saved_and_removed() {
        if !own_config() {
            return;
        }
        write_providers(NINFER);
        let node = Node::start();

        let (created, _) = node.save(
            SCHEMA_SLUG,
            json!({ PROTOCOL_KEY: "openai", BASE_URL_FIELD: URL }),
        );
        let (removed, _) = node.write(
            Method::DELETE,
            &provider_path(SCHEMA_SLUG),
            Some(&node.revision()),
            None,
        );

        assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
        assert_eq!(removed.status, StatusCode::OK, "{}", removed.body);
        assert!(ProvidersFile::load().unwrap().get(SCHEMA_SLUG).is_none());
        println!("{OWN_CONFIG_DONE}");
    }

    /// A removal whose provider accounts were left behind deletes them when sent
    /// again, though the provider is gone.
    #[test]
    fn removing_again_deletes_the_provider_accounts_left_behind() {
        if !own_config() {
            return;
        }
        write_providers(NINFER);
        let node = Node::start();
        save_key(&node.server.state_dir);
        let delete_provider_accounts = json!({ "delete_provider_accounts": true });

        let (removed, _) = node.write(
            Method::DELETE,
            &provider_path(SLUG),
            Some(&node.revision()),
            None,
        );
        let (again, again_body) = node.write(
            Method::DELETE,
            &provider_path(SLUG),
            Some(&node.revision()),
            Some(delete_provider_accounts.clone()),
        );
        let (gone, gone_body) = node.write(
            Method::DELETE,
            &provider_path(SLUG),
            Some(&node.revision()),
            Some(delete_provider_accounts),
        );

        assert_eq!(removed.status, StatusCode::OK, "{}", removed.body);
        assert_eq!(again.status, StatusCode::OK, "{}", again.body);
        assert_eq!(again_body["provider_accounts_deleted"], 1);
        assert_eq!(gone.status, StatusCode::NOT_FOUND, "{}", gone.body);
        assert_eq!(gone_body[KIND_FIELD], UNKNOWN_KIND);
        println!("{OWN_CONFIG_DONE}");
    }

    fn big_models() -> Value {
        let values: Vec<String> = (0..MAX_HUB_EFFORT_VALUES)
            .map(|value| format!("{value:0>MAX_HUB_EFFORT_VALUE_CHARS$}"))
            .collect();
        (0..MAX_HUB_PROVIDER_MODELS)
            .map(|model| {
                json!({
                    MODEL_ID_FIELD: format!("{model:0>MAX_HUB_MODEL_ID_CHARS$}"),
                    "reasoning_options": [{ "type": EFFORT_TYPE, "values": values }],
                })
            })
            .collect()
    }

    #[test_case(DEFAULT_MODEL_FIELD, json!(OTHER_DEFAULT_MODEL), UNLENDABLE_KIND ; "a_definition_nodes_refuse")]
    #[test_case(MODELS_FIELD, big_models(), TOO_LARGE_KIND ; "one_too_large_to_lend")]
    fn an_edit_that_stops_the_hub_lending_a_provider_is_refused(
        key: &str,
        value: Value,
        kind: &str,
    ) {
        if !own_config() {
            return;
        }
        write_providers(NINFER);
        let before = written();
        let node = Node::start();
        lend(&node, SLUG);
        let mut form = listed(&node.list(), SLUG)["definition"].clone();
        form[key] = value;

        let (reply, body) = node.save(SLUG, form);

        assert_refused(&reply, &body, kind);
        if kind == UNLENDABLE_KIND {
            assert_eq!(body[CODE_FIELD], REFUSED_DEFAULT_MODEL);
        } else {
            assert_eq!(body[NODES_FIELD], json!([NODE]));
        }
        assert_eq!(written(), before);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_lent_provider_nodes_refuse_lists_why() {
        if !own_config() {
            return;
        }
        let default_model = format!("{DEFAULT_MODEL_FIELD} = \"{OTHER_DEFAULT_MODEL}\"\n");
        write_providers(&NINFER.replace(DISCOVER, &format!("{DISCOVER}{default_model}")));
        let node = Node::start();
        lend(&node, SLUG);

        let list = node.list();

        let problems = listed(&list, SLUG)["problems"].clone();
        assert_eq!(
            problems,
            json!([format!("{UNLENT} ({REFUSED_DEFAULT_MODEL})")])
        );
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_body_past_the_bound_is_refused_unread() {
        let node = Node::start();

        let (reply, _) = node.write(
            Method::PUT,
            &provider_path(SLUG),
            Some(STALE_REVISION),
            Some(json!({ DISPLAY_NAME_FIELD: "x".repeat(MAX_BODY_BYTES) })),
        );

        assert_eq!(
            reply.status,
            StatusCode::PAYLOAD_TOO_LARGE,
            "{}",
            reply.body
        );
    }
}
