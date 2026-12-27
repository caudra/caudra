//! `manage/env`: the node's shell environment, which `/env` and `/secrets` in its TUI edit.
//! `GET manage/env` lists it by name with the global `caudra.toml`'s revision, `PATCH
//! manage/env` changes `[agent.shell_env]` `set` and `pass` in one write, and `POST
//! manage/env/reveal` answers one literal `set` value. `POST`, `DELETE manage/env/secrets` and
//! `POST manage/env/secrets/{move,renew}` save, replace, delete, move to every session and renew
//! secrets, remembered or of one session. A secret's value goes one way: a write takes it, and
//! no answer or log carries it back. A write that changes the file, or saves a secret in a
//! space, names the revision it read in `If-Match`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use caudra_agent::env_report::{
    EnvReport, Forwarding, HostVariable, SpaceSecretRow, forwarding, host_environment,
    space_secrets,
};
use caudra_agent::secrets::scope::{
    ForeignEntry, delete_remembered_against, remember_against, remembered_names,
    save_remembered_against, space_of,
};
use caudra_agent::secrets::{SecretError, SecretValue, SecretVaults};
use caudra_agent::spaces;
use caudra_config::atomic_file::{AtomicFileError, Locking, revision_of};
use caudra_config::global_file::GlobalFileError;
use caudra_config::shell_env::{GlobalShellEnvFile, ShellEnvEdit};
use caudra_storage::StateDir;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::secrets::list_session_secrets;
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::{GENERAL, SpaceError, scoped};
use http::{HeaderMap, HeaderValue, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::task;
use workcell_tool_contract::shell_env::{
    EnvPattern, MAX_SET_VALUE_BYTES, is_shell_startup_variable, is_valid_variable_name,
};

use super::settings::{
    INVALID_BODY_KIND, INVALID_KIND, KEYS_HEADER, KEYS_SEPARATOR, NO_CONFIG_DIRECTORY,
    NO_CONFIG_DIRECTORY_KIND, WRITE_FAILED_KIND, etag, unloaded,
};
use super::{ManageGuard, ManageRefusal};
use crate::link::{HubProviderAccountsStore, config_id};
use crate::node::NodeState;
use crate::precondition::{STALE_KIND, if_match, refused, with_etag};
use crate::spaces::{UNKNOWN_SPACE_KIND, unknown_space};

pub(crate) const ENV_PATH: &str = "/manage/env";
pub(crate) const REVEAL_PATH: &str = "/manage/env/reveal";
pub(crate) const SECRETS_PATH: &str = "/manage/env/secrets";
pub(crate) const MOVE_PATH: &str = "/manage/env/secrets/move";
pub(crate) const RENEW_PATH: &str = "/manage/env/secrets/renew";
/// The operations [`super::Capabilities`] lists for these routes.
pub(super) const READ_OPERATION: &str = "env.read";
pub(super) const WRITE_OPERATION: &str = "env.write";
pub(super) const REVEAL_OPERATION: &str = "env.reveal";
/// The changes one write takes.
const MAX_OPS: usize = 64;
const REVISION_REQUIRED: &str = "Send the revision the environment was read at in If-Match";
const STALE: &str =
    "The environment changed since it was read. Read it again and make the change again";
const INVALID_PATCH: &str = "Send {\"ops\": [...]} with 1 to 64 changes";
const INVALID_REVEAL: &str = "Send {\"name\": ...}";
const INVALID_SECRET: &str = "Send {\"name\": ..., \"value\": ..., \"scope\": \"remembered\", {\"space\": ...} or {\"session\": ...}}";
const INVALID_TARGET: &str =
    "Send {\"name\": ..., \"scope\": \"remembered\", {\"space\": ...} or {\"session\": ...}}";
const INVALID: &str = "Some changes do not fit, so none was saved";
const INVALID_NAME: &str =
    "A variable name uses letters, digits and _, and starts with a letter or _";
const INVALID_NAME_KIND: &str = "invalid_name";
const RESERVED_NAME: &str = "This name decides how Bash starts, so no shell command receives it";
const RESERVED_SECRET_NAME: &str =
    "Shell commands get this variable from Caudra itself, so a secret cannot set it";
const RESERVED_NAME_KIND: &str = "reserved_name";
const INVALID_PATTERN: &str =
    "A pattern is a variable name, or a name prefix that ends in * such as AWS_*";
const INVALID_PATTERN_KIND: &str = "invalid_pattern";
const EVERYTHING: &str = "A bare * would forward every host variable, provider keys included. List names or NAME_* prefixes";
const EVERYTHING_KIND: &str = "everything";
const TOO_LARGE: &str = "A value holds at most 4096 bytes";
const TOO_LARGE_KIND: &str = "too_large";
const NUL_VALUE: &str = "A value cannot hold a NUL character";
const INVALID_VALUE_KIND: &str = "invalid_value";
const EMPTY_VALUE: &str = "A secret needs a value";
const EMPTY_VALUE_KIND: &str = "empty_value";
const SECRET_ENTRY: &str = "This name holds a remembered secret. Change it as a secret";
const SECRET_ENTRY_KIND: &str = "secret_entry";
const NOT_SET: &str = "[agent.shell_env] sets no variable of this name";
const UNKNOWN_VARIABLE: &str = "This node sees no variable of this name";
const UNKNOWN_VARIABLE_KIND: &str = "unknown_variable";
const NOT_LISTED: &str = "pass does not list this entry";
const NOT_LISTED_KIND: &str = "not_listed";
const NOT_FORWARDABLE: &str = "This variable cannot reach shell commands: it decides how Bash starts, or its name is not a variable name";
const NOT_FORWARDABLE_KIND: &str = "not_forwardable";
const CONFIG_REFUSED: &str = "The node's caudra.toml would not load with these changes, so none was saved. A reference must name a variable Caudra sees or a file it can read";
const CONFIG_REFUSED_KIND: &str = "config_refused";
const REFERENCE: &str =
    "This variable reads an {env:} or {file:} reference, which shows only as its text";
const REFERENCE_KIND: &str = "reference";
const SECRET: &str = "A secret is never shown. Replace it to change it";
const SECRET_KIND: &str = "secret";
const HOST_VARIABLE: &str = "A value from this node's environment is never shown";
const HOST_VARIABLE_KIND: &str = "host_variable";
const UNKNOWN_SECRET: &str = "No secret of this name is saved in that scope";
const UNKNOWN_SECRET_KIND: &str = "unknown_secret";
const EXPIRED: &str = "This secret expired, so it needs a new value";
const EXPIRED_KIND: &str = "expired";
const FOREIGN_ENTRY: &str = "[agent.shell_env] already sets this name. Send \"replace\": true to replace that entry with the secret";
const FOREIGN_ENTRY_KIND: &str = "foreign_entry";
const UNDECIDED: &str =
    "The first message decides which space this session works in. Send one, then move the secret";
const UNDECIDED_KIND: &str = "undecided_space";
const NOT_MOVABLE: &str = "Only a session's secret moves to every session";
const NOT_MOVABLE_KIND: &str = "not_movable";
const NEVER_EXPIRES: &str = "A remembered secret never expires, so it needs no renewal";
const NEVER_EXPIRES_KIND: &str = "never_expires";
const SECRET_NOT_SAVED: &str = "The node could not save the secret";
const PANICKED: &str = "an env request did not finish";

#[derive(Serialize)]
struct EnvReply {
    revision: String,
    #[serde(flatten)]
    report: EnvReport,
}

#[derive(Serialize)]
struct Written {
    revision: String,
}

#[derive(Serialize)]
struct Revealed {
    name: String,
    value: String,
}

/// One change of `[agent.shell_env]`. Never printed: `value` may be a credential.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Op {
    /// Adds or replaces a `set` entry: a literal or `{env:}`/`{file:}` reference text.
    Set {
        name: String,
        value: String,
    },
    Unset {
        name: String,
    },
    PassAdd {
        pattern: String,
    },
    PassRemove {
        pattern: String,
    },
    /// Lists the host variable `name` in `pass`.
    Forward {
        name: String,
    },
    /// Drops `name` from `pass`, where it is listed by name.
    Unforward {
        name: String,
    },
}

impl Op {
    /// The name or pattern the change names, for the audit, once it is one.
    fn audited(&self) -> Option<&str> {
        let named = match self {
            Self::Set { name, .. }
            | Self::Unset { name }
            | Self::Forward { name }
            | Self::Unforward { name } => name,
            Self::PassAdd { pattern } | Self::PassRemove { pattern } => pattern,
        };
        is_audited_name(named).then_some(named.as_str())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Patch {
    ops: Vec<Op>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Named {
    name: String,
}

/// Where a secret lives: every session of General, every session of another space, or the session
/// tree of one root session.
#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Scope {
    Remembered,
    Space(SpaceId),
    Session(SessionId),
}

impl Scope {
    /// `remembered` for General named by its ID.
    fn resolved(self) -> Self {
        match self {
            Self::Space(space) if space == GENERAL => Self::Remembered,
            scope => scope,
        }
    }
}

/// A secret to save. Never printed: `value` is the secret.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretSave {
    name: String,
    value: String,
    scope: Scope,
    /// Consent to replace a `set` entry of the same name the user wrote.
    #[serde(default)]
    replace: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretTarget {
    name: String,
    scope: Scope,
    #[serde(default)]
    replace: bool,
}

/// Why one change of a write does not fit, by its place in the list. Never what it carries.
#[derive(Debug, Serialize)]
struct Problem {
    index: usize,
    kind: &'static str,
    message: &'static str,
}

#[derive(Serialize)]
struct Problems {
    error: &'static str,
    kind: &'static str,
    errors: Vec<Problem>,
}

/// Why a request changed or showed nothing.
enum Refusal {
    Stale,
    Invalid(Vec<Problem>),
    Fixed(StatusCode, &'static str, &'static str),
    File(Box<GlobalFileError>),
    Secret(Box<SecretError>),
    Managing(Box<ManageRefusal>),
}

impl From<GlobalFileError> for Refusal {
    fn from(error: GlobalFileError) -> Self {
        Self::File(Box::new(error))
    }
}

impl From<ManageRefusal> for Refusal {
    fn from(refusal: ManageRefusal) -> Self {
        Self::Managing(Box::new(refusal))
    }
}

impl From<SecretError> for Refusal {
    fn from(error: SecretError) -> Self {
        Self::Secret(Box::new(error))
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        match self {
            Self::Stale => refused(StatusCode::PRECONDITION_FAILED, STALE, STALE_KIND),
            Self::Invalid(errors) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(Problems {
                    error: INVALID,
                    kind: INVALID_KIND,
                    errors,
                }),
            )
                .into_response(),
            Self::Fixed(status, error, kind) => refused(status, error, kind),
            Self::File(error) => match *error {
                GlobalFileError::File(AtomicFileError::Conflict { .. }) => {
                    Self::Stale.into_response()
                }
                GlobalFileError::Invalid { .. } => refused(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    CONFIG_REFUSED,
                    CONFIG_REFUSED_KIND,
                ),
                error => unloaded(&error),
            },
            Self::Secret(error) => secret_refusal(*error),
            Self::Managing(refusal) => refusal.into_response(),
        }
    }
}

/// The status, message and kind of `error`. Its own words name what the client sent, so
/// fixed ones stand in for them.
fn secret_refusal(error: SecretError) -> Response {
    let unprocessable = StatusCode::UNPROCESSABLE_ENTITY;
    let (status, message, kind) = match error {
        SecretError::InvalidName(_) => (unprocessable, INVALID_NAME, INVALID_NAME_KIND),
        SecretError::ReservedName(_) => (unprocessable, RESERVED_SECRET_NAME, RESERVED_NAME_KIND),
        SecretError::EmptyValue => (unprocessable, EMPTY_VALUE, EMPTY_VALUE_KIND),
        SecretError::TooLong => (unprocessable, TOO_LARGE, TOO_LARGE_KIND),
        SecretError::Nul => (unprocessable, NUL_VALUE, INVALID_VALUE_KIND),
        SecretError::NotFound(_) => (StatusCode::NOT_FOUND, UNKNOWN_SECRET, UNKNOWN_SECRET_KIND),
        SecretError::Expired(_) => (StatusCode::CONFLICT, EXPIRED, EXPIRED_KIND),
        SecretError::ForeignEntry(_) => (StatusCode::CONFLICT, FOREIGN_ENTRY, FOREIGN_ENTRY_KIND),
        SecretError::Undecided => (StatusCode::CONFLICT, UNDECIDED, UNDECIDED_KIND),
        SecretError::Config(error) => return Refusal::from(error).into_response(),
        SecretError::Space(error) if let Some(refusal) = unknown_space(&error) => {
            return refused(StatusCode::NOT_FOUND, &refusal, UNKNOWN_SPACE_KIND);
        }
        error @ (SecretError::Taken(_)
        | SecretError::UnreferenceablePath(_)
        | SecretError::Storage(_)
        | SecretError::Space(_)
        | SecretError::Refused(_)) => {
            tracing::error!(%error, "a secret for the hub was not saved");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                SECRET_NOT_SAVED,
                WRITE_FAILED_KIND,
            )
        }
    };
    refused(status, message, kind)
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(ENV_PATH, get(read).patch(edit))
        .route(REVEAL_PATH, post(reveal))
        .route(SECRETS_PATH, post(save_secret).delete(delete_secret))
        .route(MOVE_PATH, post(move_secret))
        .route(RENEW_PATH, post(renew_secret))
}

/// Whether the audit may name `key`: a variable name or a `pass` pattern, never other text.
pub(super) fn is_audited_name(key: &str) -> bool {
    EnvPattern::parse(key).is_ok_and(|pattern| pattern != EnvPattern::All)
}

/// The node's global `caudra.toml`, and its state directory.
fn files(state: &NodeState) -> Result<(PathBuf, StateDir), Refusal> {
    match &state.config_path {
        Some(path) => Ok((path.clone(), state.state_dir.clone())),
        None => Err(Refusal::Fixed(
            StatusCode::SERVICE_UNAVAILABLE,
            NO_CONFIG_DIRECTORY,
            NO_CONFIG_DIRECTORY_KIND,
        )),
    }
}

/// The revision of the environment: that of `file`, and the names of the secrets that spaces
/// `hold`, which are not in it.
fn env_revision(file: &GlobalShellEnvFile, hold: &[SpaceSecretRow]) -> String {
    let mut known = etag(file.revision());
    known.extend(hold.iter().map(|secret| scoped(secret.space, &secret.name)));
    etag(&revision_of(Some(known.as_bytes())))
}

/// The file at `path`, while the environment is still at the revision `expected` names.
fn load_at(
    path: &Path,
    state_dir: &StateDir,
    expected: &str,
) -> Result<GlobalShellEnvFile, Refusal> {
    let file = GlobalShellEnvFile::load(path)?;
    match env_revision(&file, &space_secrets(state_dir)) == expected {
        true => Ok(file),
        false => Err(Refusal::Stale),
    }
}

fn written(file: &GlobalShellEnvFile, state_dir: &StateDir) -> Response {
    let revision = env_revision(file, &space_secrets(state_dir));
    with_etag(&revision.clone(), Json(Written { revision }))
}

/// Runs `answer` off the runtime's workers: it reads files and the state directory.
async fn blocking(answer: impl FnOnce() -> Result<Response, Refusal> + Send + 'static) -> Response {
    match task::spawn_blocking(answer).await {
        Ok(Ok(response)) => response,
        Ok(Err(refusal)) => refusal.into_response(),
        Err(error) => {
            tracing::error!(%error, "{PANICKED}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// `response`, naming in [`KEYS_HEADER`] the names a request named.
pub(super) fn with_keys<'a>(
    mut response: Response,
    names: impl IntoIterator<Item = &'a str>,
) -> Response {
    let names: Vec<&str> = names.into_iter().collect();
    if let Ok(keys) = HeaderValue::from_str(&names.join(KEYS_SEPARATOR)) {
        response.headers_mut().insert(KEYS_HEADER, keys);
    }
    response
}

fn audited(name: &str) -> Option<&str> {
    is_audited_name(name).then_some(name)
}

async fn read(State(state): State<Arc<NodeState>>) -> Response {
    let (path, state_dir) = match files(&state) {
        Ok(files) => files,
        Err(refusal) => return refusal.into_response(),
    };
    blocking(move || {
        let file = GlobalShellEnvFile::load(&path)?;
        let report = EnvReport::capture(&file, &state_dir, None);
        let revision = env_revision(&file, &report.space_secrets);
        Ok(with_etag(
            &revision.clone(),
            Json(EnvReply { revision, report }),
        ))
    })
    .await
}

async fn edit(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let expected = match if_match(&headers) {
        Ok(expected) => expected.to_owned(),
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let ops = match serde_json::from_slice::<Patch>(&body) {
        Ok(Patch { ops }) if (1..=MAX_OPS).contains(&ops.len()) => ops,
        _ => return refused(StatusCode::BAD_REQUEST, INVALID_PATCH, INVALID_BODY_KIND),
    };
    let (path, state_dir) = match files(&state) {
        Ok(files) => files,
        Err(refusal) => return refusal.into_response(),
    };
    let named: Vec<String> = ops
        .iter()
        .filter_map(Op::audited)
        .map(str::to_owned)
        .collect();
    let lending = state.hub_lending.clone();
    let response = blocking(move || {
        let file = load_at(&path, &state_dir, &expected)?;
        let edits = checked(&file, &state_dir, ops)?;
        let unset: Vec<String> = edits
            .iter()
            .filter_map(|edit| match edit {
                ShellEnvEdit::RemoveValue(name) => Some(name.clone()),
                _ => None,
            })
            .collect();
        let committed = guard
            .commit(|| file.apply_all(edits, Locking::Required))
            .map_err(Refusal::from)??;
        withdraw(lending.as_deref(), &unset);
        Ok(written(&committed, &state_dir))
    })
    .await;
    with_keys(response, named.iter().map(String::as_str))
}

/// The edits `ops` ask of `file`, or why each that does not fit does not.
fn checked(
    file: &GlobalShellEnvFile,
    state_dir: &StateDir,
    ops: Vec<Op>,
) -> Result<Vec<ShellEnvEdit>, Refusal> {
    let remembered = remembered_names(state_dir, file.set());
    let host = host_environment();
    let mut edits = Vec::with_capacity(ops.len());
    let mut problems = Vec::new();
    for (index, op) in ops.into_iter().enumerate() {
        match edit_of(file, &remembered, &host, op) {
            Ok(edit) => edits.push(edit),
            Err((kind, message)) => problems.push(Problem {
                index,
                kind,
                message,
            }),
        }
    }
    match problems.is_empty() {
        true => Ok(edits),
        false => Err(Refusal::Invalid(problems)),
    }
}

type Unfit = (&'static str, &'static str);

/// The edit `op` asks of `file`, refused as the TUI's `/env` refuses it.
fn edit_of(
    file: &GlobalShellEnvFile,
    remembered: &[String],
    host: &BTreeMap<String, HostVariable>,
    op: Op,
) -> Result<ShellEnvEdit, Unfit> {
    let secret = |name: &str| remembered.iter().any(|remembered| remembered == name);
    match op {
        Op::Set { name, value } => {
            set_name(&name)?;
            if secret(&name) {
                return Err((SECRET_ENTRY_KIND, SECRET_ENTRY));
            }
            if value.len() > MAX_SET_VALUE_BYTES {
                return Err((TOO_LARGE_KIND, TOO_LARGE));
            }
            if value.contains('\0') {
                return Err((INVALID_VALUE_KIND, NUL_VALUE));
            }
            Ok(ShellEnvEdit::SetValue { name, value })
        }
        Op::Unset { name } => {
            if secret(&name) {
                return Err((SECRET_ENTRY_KIND, SECRET_ENTRY));
            }
            match file.set().contains_key(&name) {
                true => Ok(ShellEnvEdit::RemoveValue(name)),
                false => Err((UNKNOWN_VARIABLE_KIND, NOT_SET)),
            }
        }
        Op::PassAdd { pattern } => pass_pattern(&pattern).map(ShellEnvEdit::AddPass),
        Op::PassRemove { pattern } => listed(file, pattern),
        Op::Forward { name } => {
            set_name(&name)?;
            if !host.contains_key(&name) {
                return Err((UNKNOWN_VARIABLE_KIND, UNKNOWN_VARIABLE));
            }
            if let Forwarding::Unforwardable(_) = forwarding(&name, &[]) {
                return Err((NOT_FORWARDABLE_KIND, NOT_FORWARDABLE));
            }
            Ok(ShellEnvEdit::AddPass(EnvPattern::Exact(name)))
        }
        Op::Unforward { name } => listed(file, name),
    }
}

fn set_name(name: &str) -> Result<(), Unfit> {
    if !is_valid_variable_name(name) {
        return Err((INVALID_NAME_KIND, INVALID_NAME));
    }
    if is_shell_startup_variable(name) {
        return Err((RESERVED_NAME_KIND, RESERVED_NAME));
    }
    Ok(())
}

fn pass_pattern(text: &str) -> Result<EnvPattern, Unfit> {
    let pattern = EnvPattern::parse(text).map_err(|_| (INVALID_PATTERN_KIND, INVALID_PATTERN))?;
    if pattern == EnvPattern::All {
        return Err((EVERYTHING_KIND, EVERYTHING));
    }
    if pattern.reserved_capture().is_some() {
        return Err((RESERVED_NAME_KIND, RESERVED_NAME));
    }
    Ok(pattern)
}

fn listed(file: &GlobalShellEnvFile, entry: String) -> Result<ShellEnvEdit, Unfit> {
    match file.pass().contains(&entry) {
        true => Ok(ShellEnvEdit::RemovePass(entry)),
        false => Err((NOT_LISTED_KIND, NOT_LISTED)),
    }
}

async fn reveal(State(state): State<Arc<NodeState>>, body: Bytes) -> Response {
    let Ok(Named { name }) = serde_json::from_slice::<Named>(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_REVEAL, INVALID_BODY_KIND);
    };
    let (path, state_dir) = match files(&state) {
        Ok(files) => files,
        Err(refusal) => return refusal.into_response(),
    };
    let audited_name = audited(&name).map(str::to_owned);
    let response = blocking(move || {
        let file = GlobalShellEnvFile::load(&path)?;
        let value = revealed(&file, &state_dir, &name)?;
        tracing::info!(%name, "revealed a shell variable for the hub");
        Ok(Json(Revealed { name, value }).into_response())
    })
    .await;
    with_keys(response, audited_name.as_deref())
}

/// The literal `set` value of `name`, or why it is not shown.
fn revealed(
    file: &GlobalShellEnvFile,
    state_dir: &StateDir,
    name: &str,
) -> Result<String, Refusal> {
    let unprocessable =
        |message, kind| Refusal::Fixed(StatusCode::UNPROCESSABLE_ENTITY, message, kind);
    if remembered_names(state_dir, file.set())
        .iter()
        .any(|remembered| remembered == name)
    {
        return Err(unprocessable(SECRET, SECRET_KIND));
    }
    if let Some(value) = file.literal(name) {
        return Ok(value.to_owned());
    }
    if file.set().contains_key(name) {
        return Err(unprocessable(REFERENCE, REFERENCE_KIND));
    }
    let session_secret = list_session_secrets(state_dir)
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "session secrets did not list for a reveal");
            Vec::new()
        })
        .iter()
        .any(|secret| secret.name == name);
    if session_secret {
        return Err(unprocessable(SECRET, SECRET_KIND));
    }
    if host_environment().contains_key(name) {
        return Err(unprocessable(HOST_VARIABLE, HOST_VARIABLE_KIND));
    }
    Err(Refusal::Fixed(
        StatusCode::NOT_FOUND,
        UNKNOWN_VARIABLE,
        UNKNOWN_VARIABLE_KIND,
    ))
}

fn foreign(replace: bool) -> ForeignEntry {
    match replace {
        true => ForeignEntry::Replace,
        false => ForeignEntry::Refuse,
    }
}

/// Takes the hub's own config entry of each of `names`, gone from its config, off every node it
/// lent it to, so a value set under the name later never reaches them unasked.
fn withdraw(lending: Option<&HubProviderAccountsStore>, names: &[String]) {
    let Some(lending) = lending else {
        return;
    };
    for name in names {
        match lending.withdraw_variable(&config_id(name)) {
            Ok(nodes) if nodes.is_empty() => {}
            Ok(nodes) => {
                tracing::info!(%name, nodes = nodes.len(), "took a deleted config variable off the nodes it was lent to");
                lending.lending_changed();
            }
            Err(error) => {
                tracing::warn!(%name, %error, "a deleted config variable stays assigned to the nodes it was lent to");
            }
        }
    }
}

/// Runs `change` for the secret `name` under `guard` against the config as checked: at the
/// `If-Match` revision when `revision_required`, so the change commits only while the config
/// still holds it, else as it stands. Answers the revision then.
async fn secret_change(
    state: &NodeState,
    guard: ManageGuard,
    headers: &HeaderMap,
    name: &str,
    revision_required: bool,
    change: impl FnOnce(&GlobalShellEnvFile, &StateDir) -> Result<(), SecretError> + Send + 'static,
) -> Response {
    let expected = match revision_required.then(|| if_match(headers)).transpose() {
        Ok(expected) => expected.map(str::to_owned),
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let (path, state_dir) = match files(state) {
        Ok(files) => files,
        Err(refusal) => return refusal.into_response(),
    };
    let response = blocking(move || {
        let file = match &expected {
            Some(expected) => load_at(&path, &state_dir, expected)?,
            None => GlobalShellEnvFile::load(&path)?,
        };
        guard
            .commit(|| change(&file, &state_dir))
            .map_err(Refusal::from)??;
        Ok(written(&GlobalShellEnvFile::load(&path)?, &state_dir))
    })
    .await;
    with_keys(response, audited(name))
}

async fn save_secret(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Ok(SecretSave {
        name,
        value,
        scope,
        replace,
    }) = serde_json::from_slice::<SecretSave>(&body)
    else {
        return refused(StatusCode::BAD_REQUEST, INVALID_SECRET, INVALID_BODY_KIND);
    };
    let value = SecretValue::new(value);
    let saving = name.clone();
    let scope = scope.resolved();
    let of_a_session = matches!(scope, Scope::Session(_));
    secret_change(
        &state,
        guard,
        &headers,
        &name,
        !of_a_session,
        move |file, state_dir| match scope {
            Scope::Remembered => {
                save_remembered_against(state_dir, file, &saving, &value, foreign(replace))
            }
            Scope::Space(space) => {
                spaces::open(state_dir)
                    .map_err(SpaceError::from)?
                    .spaces()
                    .check_holder(space)?;
                let key = scoped(space, &saving);
                save_remembered_against(state_dir, file, &key, &value, foreign(replace))
            }
            Scope::Session(session) => {
                let secrets = SecretVaults::for_session(state_dir, session);
                match secrets.listing().iter().any(|listed| listed.name == saving) {
                    true => secrets.set(&saving, value),
                    false => Err(SecretError::NotFound(saving)),
                }
            }
        },
    )
    .await
}

async fn delete_secret(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Ok(SecretTarget { name, scope, .. }) = serde_json::from_slice(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_TARGET, INVALID_BODY_KIND);
    };
    let deleting = name.clone();
    let scope = scope.resolved();
    let remembered = matches!(scope, Scope::Remembered);
    let lending = state.hub_lending.clone();
    secret_change(
        &state,
        guard,
        &headers,
        &name,
        remembered,
        move |file, state_dir| match scope {
            Scope::Remembered => {
                delete_remembered_against(state_dir, file, &deleting)?;
                withdraw(lending.as_deref(), &[deleting]);
                Ok(())
            }
            Scope::Space(space) => {
                delete_remembered_against(state_dir, file, &scoped(space, &deleting))
            }
            Scope::Session(session) => {
                match SecretVaults::for_session(state_dir, session).remove(&deleting)? {
                    true => Ok(()),
                    false => Err(SecretError::NotFound(deleting)),
                }
            }
        },
    )
    .await
}

async fn move_secret(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Ok(SecretTarget {
        name,
        scope,
        replace,
    }) = serde_json::from_slice(&body)
    else {
        return refused(StatusCode::BAD_REQUEST, INVALID_TARGET, INVALID_BODY_KIND);
    };
    let Scope::Session(session) = scope else {
        return refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            NOT_MOVABLE,
            NOT_MOVABLE_KIND,
        );
    };
    let moving = name.clone();
    secret_change(
        &state,
        guard,
        &headers,
        &name,
        true,
        move |file, state_dir| {
            // An ephemeral server stores its sessions apart from the spaces.
            let held = SessionDatabase::open_state(state_dir)
                .map_err(SpaceError::from)?
                .spaces()
                .session_space(session)?;
            let space = space_of(state_dir, session, held)?;
            let secrets = SecretVaults::for_session(state_dir, session);
            remember_against(&secrets, file, &scoped(space, &moving), foreign(replace))
        },
    )
    .await
}

async fn renew_secret(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Ok(SecretTarget { name, scope, .. }) = serde_json::from_slice(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_TARGET, INVALID_BODY_KIND);
    };
    let Scope::Session(session) = scope else {
        return refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            NEVER_EXPIRES,
            NEVER_EXPIRES_KIND,
        );
    };
    let renewing = name.clone();
    secret_change(
        &state,
        guard,
        &headers,
        &name,
        false,
        move |_, state_dir| SecretVaults::for_session(state_dir, session).extend(&renewing),
    )
    .await
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::fs;

    use caudra_agent::StoredSession;
    use caudra_agent::secrets::scope::{remembered_reference, save_remembered};
    use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION};
    use caudra_storage::secrets::{is_remembered_secret, load_remembered_secret, remembered_path};
    use caudra_storage::spaces::ALL_SPACES;
    use http::Method;
    use http::header::{ETAG, IF_MATCH};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::Access;
    use crate::precondition::REVISION_REQUIRED_KIND;
    use crate::test_logs::capture_logs;
    use crate::test_server::{
        OWN_CONFIG_DONE, OWN_CONFIG_ENV, Reply, TestServer, in_own_config, self_path,
    };

    const MODULE: &str = "manage::env::tests::";
    const MODEL: &str = "test/model";
    const SPACE: &str = "Client";
    const LITERAL_NAME: &str = "AWS_PROFILE";
    const LITERAL: &str = "literal-canary-6b1e";
    const REFERENCE_NAME: &str = "DOCKER_HOST";
    /// A reference to a variable every test process has, as a reference must name one that is
    /// set.
    const REFERENCE: &str = "{env:HOME}";
    const UNSET_REFERENCE: &str = "{env:CAUDRA_TEST_ENV_NEVER_SET}";
    const REMEMBERED_NAME: &str = "GH_TOKEN";
    const REMEMBERED: &str = "remembered-canary-93d0";
    const SESSION_NAME: &str = "CLOUDFLARE_API_TOKEN";
    const SESSION: &str = "session-canary-2f7a";
    const REPLACED: &str = "replaced-canary-c48e";
    const HOST_NAME: &str = "CAUDRA_TEST_ENV_HOST";
    const HOST: &str = "host-canary-5a19";
    const BUILT_IN_HOST_NAME: &str = "HOME";
    const UNKNOWN_NAME: &str = "CAUDRA_TEST_ENV_UNKNOWN";
    const NEW_NAME: &str = "KUBE_CONTEXT";
    const PREFIX: &str = "KUBE_*";
    const MANAGED_A_NODE: &str = "a request managed a node";
    const REVISION_FIELD: &str = "revision";
    const KIND_FIELD: &str = "kind";
    const STALE_REVISION: &str = "\"stale\"";

    /// Whether this run is the one in a process of its own, with `HOST_NAME` set, else runs
    /// `test` there.
    fn own_process(test: &str) -> bool {
        if env::var_os(OWN_CONFIG_ENV).is_some() {
            return true;
        }
        in_own_config(&format!("{MODULE}{test}"), &[(HOST_NAME, HOST)]);
        false
    }

    /// A node whose global `caudra.toml` sets a literal and a reference, and remembers a secret.
    struct Node {
        server: TestServer,
        _directory: TempDir,
        path: PathBuf,
        token: String,
    }

    impl Node {
        fn serving() -> Self {
            Self::with(&format!(
                "[agent.shell_env]\nset = {{ {LITERAL_NAME} = \"{LITERAL}\", {REFERENCE_NAME} = \"{REFERENCE}\" }}\n"
            ))
        }

        fn with(contents: &str) -> Self {
            Self::on(TestServer::start_with_access, contents)
        }

        /// A node with the config `contents`, on the server `start` makes.
        fn on(start: impl FnOnce(Access) -> TestServer, contents: &str) -> Self {
            let directory = TempDir::new().unwrap();
            let path = directory.path().join(CONFIG_FILE);
            fs::write(&path, format!("version = {CONFIG_VERSION}\n{contents}")).unwrap();
            let server = start(Access {
                config_path: Some(path.clone()),
                ..Access::default()
            });
            let token = server.device_token();
            let node = Self {
                server,
                _directory: directory,
                path,
                token,
            };
            save_remembered(
                node.state(),
                &node.path,
                REMEMBERED_NAME,
                &SecretValue::new(REMEMBERED.to_owned()),
                ForeignEntry::Refuse,
            )
            .unwrap();
            node
        }

        fn state(&self) -> &StateDir {
            &self.server.state_dir
        }

        /// A new session holding the secret `SESSION_NAME`.
        fn session(&self) -> SessionId {
            let session = SessionId::generate();
            self.hold(session);
            session
        }

        /// A session stored in `space`, holding the secret `SESSION_NAME`.
        fn session_in(&self, space: SpaceId) -> SessionId {
            let mut session = StoredSession::new(MODEL, env!("CARGO_MANIFEST_DIR"));
            session.set_space(Some(space));
            session.save(self.state()).unwrap();
            self.hold(session.id);
            session.id
        }

        fn second_space(&self) -> SpaceId {
            let database = spaces::open(self.state()).unwrap();
            database.spaces().made(SPACE)
        }

        /// Gives `session` the secret `SESSION_NAME`.
        fn hold(&self, session: SessionId) {
            SecretVaults::for_session(self.state(), session)
                .set(SESSION_NAME, SecretValue::new(SESSION.to_owned()))
                .unwrap();
        }

        /// Saves `REPLACED` as the secret `name` of `space`.
        fn save_in(&self, space: SpaceId, revision: Option<&str>, name: &str) -> Reply {
            let scope = json!({ "space": space });
            let body = json!({ "name": name, "value": REPLACED, "scope": scope });
            self.send(Method::POST, SECRETS_PATH, revision, body)
        }

        /// Moves the secret of `session` to every session.
        fn remember(&self, session: SessionId) -> Reply {
            self.send(
                Method::POST,
                MOVE_PATH,
                Some(&self.revision()),
                json!({ "name": SESSION_NAME, "scope": { "session": session.to_string() } }),
            )
        }

        fn send(&self, method: Method, path: &str, revision: Option<&str>, body: Value) -> Reply {
            self.server.send(method, &self_path(path), |request| {
                let request = request.bearer_auth(&self.token).json(&body);
                match revision {
                    Some(revision) => request.header(IF_MATCH, revision),
                    None => request,
                }
            })
        }

        fn read(&self) -> Reply {
            self.server
                .send(Method::GET, &self_path(ENV_PATH), |request| {
                    request.bearer_auth(&self.token)
                })
        }

        fn report(&self) -> Value {
            serde_json::from_str(&self.read().body).unwrap()
        }

        fn revision(&self) -> String {
            format!("\"{}\"", self.report()[REVISION_FIELD].as_str().unwrap())
        }

        fn patch(&self, ops: Value) -> Reply {
            let revision = self.revision();
            self.send(
                Method::PATCH,
                ENV_PATH,
                Some(&revision),
                json!({ "ops": ops }),
            )
        }

        fn file(&self) -> String {
            fs::read_to_string(&self.path).unwrap()
        }

        fn set(&self) -> BTreeMap<String, String> {
            GlobalShellEnvFile::load(&self.path).unwrap().set().clone()
        }

        fn session_expiry(&self, session: SessionId) -> Option<u64> {
            self.report()["session_secrets"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["session_id"] == session.to_string())
                .map(|row| row["expires_at_ms"].as_u64().unwrap())
        }
    }

    fn kind(reply: &Reply) -> Value {
        serde_json::from_str::<Value>(&reply.body).unwrap()[KIND_FIELD].clone()
    }

    fn audit_line(logs: &str, operation: &str) -> String {
        logs.lines()
            .find(|line| line.contains(MANAGED_A_NODE) && line.contains(operation))
            .unwrap_or_default()
            .to_owned()
    }

    #[test]
    fn a_read_names_everything_and_shows_no_value() {
        if !own_process("a_read_names_everything_and_shows_no_value") {
            return;
        }
        let node = Node::serving();
        let session = node.session();

        let reply = node.read();

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let report: Value = serde_json::from_str(&reply.body).unwrap();
        let revision = report[REVISION_FIELD].as_str().unwrap();
        assert_eq!(reply.headers[ETAG], format!("\"{revision}\""));
        assert_eq!(
            report["set"],
            json!([
                { "name": LITERAL_NAME, "value": { "kind": "literal" }, "hub": null },
                { "name": REFERENCE_NAME, "value": { "kind": "reference", "reference": REFERENCE }, "hub": null },
            ])
        );
        assert_eq!(
            report["remembered"],
            json!([{ "name": REMEMBERED_NAME, "hub": null }])
        );
        assert_eq!(report["session_secrets"][0]["name"], SESSION_NAME);
        assert_eq!(
            report["session_secrets"][0]["session_id"],
            session.to_string()
        );
        assert!(
            report["host"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["name"] == HOST_NAME),
            "{report}"
        );
        for value in [LITERAL, REMEMBERED, SESSION, HOST] {
            assert!(
                !reply.body.contains(value),
                "{value} leaked: {}",
                reply.body
            );
        }
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_patch_saves_every_change_and_answers_the_next_revision() {
        let node = Node::serving();
        let before = node.revision();

        let reply = node.send(
            Method::PATCH,
            ENV_PATH,
            Some(&before),
            json!({ "ops": [
                { "op": "set", "name": NEW_NAME, "value": "staging" },
                { "op": "set", "name": LITERAL_NAME, "value": "prod" },
                { "op": "unset", "name": REFERENCE_NAME },
                { "op": "pass_add", "pattern": PREFIX },
            ] }),
        );

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let after = serde_json::from_str::<Value>(&reply.body).unwrap()[REVISION_FIELD]
            .as_str()
            .unwrap()
            .to_owned();
        assert_ne!(format!("\"{after}\""), before);
        assert_eq!(reply.headers[ETAG], format!("\"{after}\""));
        assert_eq!(node.revision(), format!("\"{after}\""));
        let file = GlobalShellEnvFile::load(&node.path).unwrap();
        assert_eq!(file.literal(NEW_NAME), Some("staging"));
        assert_eq!(file.literal(LITERAL_NAME), Some("prod"));
        assert!(!file.set().contains_key(REFERENCE_NAME));
        assert_eq!(file.pass(), [PREFIX]);

        let removed = node.patch(json!([{ "op": "pass_remove", "pattern": PREFIX }]));

        assert_eq!(removed.status, StatusCode::OK, "{}", removed.body);
        assert!(!node.file().contains(PREFIX), "{}", node.file());
    }

    #[test]
    fn forwarding_a_host_variable_lists_it_by_name_and_back() {
        if !own_process("forwarding_a_host_variable_lists_it_by_name_and_back") {
            return;
        }
        let node = Node::serving();

        let forwarded = node.patch(json!([{ "op": "forward", "name": HOST_NAME }]));

        assert_eq!(forwarded.status, StatusCode::OK, "{}", forwarded.body);
        let host = node.report()["host"].clone();
        let row = host
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == HOST_NAME)
            .unwrap();
        assert_eq!(row["forwarding"], json!({ "state": "listed" }));
        let unforwarded = node.patch(json!([{ "op": "unforward", "name": HOST_NAME }]));
        assert_eq!(unforwarded.status, StatusCode::OK, "{}", unforwarded.body);
        assert!(!node.file().contains(HOST_NAME), "{}", node.file());
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_patch_after_another_editor_saved_is_stale() {
        let node = Node::serving();
        let read = node.revision();
        GlobalShellEnvFile::load(&node.path)
            .unwrap()
            .apply(ShellEnvEdit::RemoveValue(LITERAL_NAME.to_owned()))
            .unwrap();
        let saved = node.file();

        let reply = node.send(
            Method::PATCH,
            ENV_PATH,
            Some(&read),
            json!({ "ops": [{ "op": "set", "name": NEW_NAME, "value": LITERAL }] }),
        );

        assert_eq!(
            reply.status,
            StatusCode::PRECONDITION_FAILED,
            "{}",
            reply.body
        );
        assert_eq!(kind(&reply), STALE_KIND);
        assert_eq!(node.file(), saved);
    }

    #[test_case(Method::PATCH, ENV_PATH, json!({ "ops": [{ "op": "unset", "name": LITERAL_NAME }] }) ; "patch")]
    #[test_case(Method::POST, SECRETS_PATH, json!({ "name": NEW_NAME, "value": LITERAL, "scope": "remembered" }) ; "remembered_save")]
    #[test_case(Method::DELETE, SECRETS_PATH, json!({ "name": REMEMBERED_NAME, "scope": "remembered" }) ; "remembered_delete")]
    fn a_write_of_the_file_needs_the_revision_it_read(method: Method, path: &str, body: Value) {
        let node = Node::serving();
        let before = node.file();

        let missing = node.send(method.clone(), path, None, body.clone());
        let stale = node.send(method, path, Some(STALE_REVISION), body);

        assert_eq!(
            missing.status,
            StatusCode::PRECONDITION_REQUIRED,
            "{}",
            missing.body
        );
        assert_eq!(kind(&missing), REVISION_REQUIRED_KIND);
        assert_eq!(
            stale.status,
            StatusCode::PRECONDITION_FAILED,
            "{}",
            stale.body
        );
        assert_eq!(kind(&stale), STALE_KIND);
        assert_eq!(node.file(), before);
    }

    #[test]
    fn each_change_that_does_not_fit_is_named_by_its_place_and_none_is_saved() {
        let node = Node::serving();
        let before = node.file();
        let too_large = "x".repeat(MAX_SET_VALUE_BYTES + 1);

        let reply = node.patch(json!([
            { "op": "set", "name": NEW_NAME, "value": "fits" },
            { "op": "set", "name": "1BAD", "value": LITERAL },
            { "op": "set", "name": "BASH_ENV", "value": LITERAL },
            { "op": "set", "name": REMEMBERED_NAME, "value": LITERAL },
            { "op": "set", "name": NEW_NAME, "value": too_large },
            { "op": "unset", "name": UNKNOWN_NAME },
            { "op": "unset", "name": REMEMBERED_NAME },
            { "op": "pass_add", "pattern": "*" },
            { "op": "pass_add", "pattern": "BASH_*" },
            { "op": "pass_add", "pattern": "A*B" },
            { "op": "pass_remove", "pattern": PREFIX },
            { "op": "forward", "name": UNKNOWN_NAME },
            { "op": "unforward", "name": BUILT_IN_HOST_NAME },
        ]));

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        let errors: Vec<(u64, String)> =
            serde_json::from_str::<Value>(&reply.body).unwrap()["errors"]
                .as_array()
                .unwrap()
                .iter()
                .map(|error| {
                    (
                        error["index"].as_u64().unwrap(),
                        error["kind"].as_str().unwrap().to_owned(),
                    )
                })
                .collect();
        let expected = [
            (1, INVALID_NAME_KIND),
            (2, RESERVED_NAME_KIND),
            (3, SECRET_ENTRY_KIND),
            (4, TOO_LARGE_KIND),
            (5, UNKNOWN_VARIABLE_KIND),
            (6, SECRET_ENTRY_KIND),
            (7, EVERYTHING_KIND),
            (8, RESERVED_NAME_KIND),
            (9, INVALID_PATTERN_KIND),
            (10, NOT_LISTED_KIND),
            (11, UNKNOWN_VARIABLE_KIND),
            (12, NOT_LISTED_KIND),
        ]
        .map(|(index, kind)| (index, kind.to_owned()));
        assert_eq!(errors, expected);
        assert!(!reply.body.contains(LITERAL), "{}", reply.body);
        assert_eq!(node.file(), before);
    }

    #[test]
    fn a_reference_the_config_cannot_read_saves_nothing() {
        let node = Node::serving();
        let before = node.file();

        let reply = node.patch(json!([
            { "op": "set", "name": NEW_NAME, "value": LITERAL },
            { "op": "set", "name": UNKNOWN_NAME, "value": UNSET_REFERENCE },
        ]));

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        assert_eq!(kind(&reply), CONFIG_REFUSED_KIND);
        assert!(!reply.body.contains(LITERAL), "{}", reply.body);
        assert_eq!(node.file(), before);
    }

    #[test]
    fn a_reveal_answers_a_literal_and_is_audited_by_name_only() {
        let logs = capture_logs();
        let node = Node::serving();

        let reply = node.send(
            Method::POST,
            REVEAL_PATH,
            None,
            json!({ "name": LITERAL_NAME }),
        );

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(
            serde_json::from_str::<Value>(&reply.body).unwrap(),
            json!({ "name": LITERAL_NAME, "value": LITERAL })
        );
        let logs = logs.text();
        let audited = audit_line(&logs, REVEAL_OPERATION);
        assert!(
            audited.contains(&format!("keys=\"{LITERAL_NAME}\"")),
            "{logs}"
        );
        assert!(!logs.contains(LITERAL), "{logs}");
    }

    #[test_case(REFERENCE_NAME, StatusCode::UNPROCESSABLE_ENTITY, REFERENCE_KIND ; "reference")]
    #[test_case(REMEMBERED_NAME, StatusCode::UNPROCESSABLE_ENTITY, SECRET_KIND ; "remembered_secret")]
    #[test_case(SESSION_NAME, StatusCode::UNPROCESSABLE_ENTITY, SECRET_KIND ; "session_secret")]
    #[test_case(BUILT_IN_HOST_NAME, StatusCode::UNPROCESSABLE_ENTITY, HOST_VARIABLE_KIND ; "host_variable")]
    #[test_case(UNKNOWN_NAME, StatusCode::NOT_FOUND, UNKNOWN_VARIABLE_KIND ; "unknown")]
    fn a_reveal_shows_nothing_but_a_literal(name: &str, status: StatusCode, expected: &str) {
        let node = Node::serving();
        node.session();

        let reply = node.send(Method::POST, REVEAL_PATH, None, json!({ "name": name }));

        assert_eq!(reply.status, status, "{}", reply.body);
        assert_eq!(kind(&reply), expected);
        for value in [REMEMBERED, SESSION, LITERAL] {
            assert!(!reply.body.contains(value), "{}", reply.body);
        }
    }

    #[test]
    fn a_secret_saved_for_every_session_is_replaced_and_deleted() {
        let node = Node::serving();

        let saved = node.send(
            Method::POST,
            SECRETS_PATH,
            Some(&node.revision()),
            json!({ "name": NEW_NAME, "value": SESSION, "scope": "remembered" }),
        );
        assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
        let reference = remembered_reference(node.state(), NEW_NAME).unwrap();
        assert_eq!(node.set().get(NEW_NAME), Some(&reference));
        let replaced = node.send(
            Method::POST,
            SECRETS_PATH,
            Some(&node.revision()),
            json!({ "name": NEW_NAME, "value": REPLACED, "scope": "remembered" }),
        );
        assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.body);
        assert_eq!(
            fs::read_to_string(remembered_path(node.state(), NEW_NAME).unwrap()).unwrap(),
            REPLACED
        );
        let deleted = node.send(
            Method::DELETE,
            SECRETS_PATH,
            Some(&node.revision()),
            json!({ "name": NEW_NAME, "scope": "remembered" }),
        );

        assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
        assert!(!node.set().contains_key(NEW_NAME));
    }

    #[test_case(false, StatusCode::CONFLICT ; "refused")]
    #[test_case(true, StatusCode::OK ; "replaced_when_asked")]
    fn a_secret_over_a_set_entry_the_user_wrote_replaces_it_only_when_asked(
        replace: bool,
        status: StatusCode,
    ) {
        let node = Node::serving();

        let reply = node.send(
            Method::POST,
            SECRETS_PATH,
            Some(&node.revision()),
            json!({ "name": LITERAL_NAME, "value": SESSION, "scope": "remembered", "replace": replace }),
        );

        assert_eq!(reply.status, status, "{}", reply.body);
        let remembered = node.set().get(LITERAL_NAME)
            == Some(&remembered_reference(node.state(), LITERAL_NAME).unwrap());
        assert_eq!(remembered, replace);
        if !replace {
            assert_eq!(kind(&reply), FOREIGN_ENTRY_KIND);
            assert!(node.file().contains(LITERAL), "{}", node.file());
        }
    }

    #[test]
    fn a_session_secret_is_replaced_renewed_and_deleted() {
        let node = Node::serving();
        let session = node.session();
        let scope = json!({ "session": session.to_string() });
        let expiry = node.session_expiry(session).unwrap();

        let replaced = node.send(
            Method::POST,
            SECRETS_PATH,
            None,
            json!({ "name": SESSION_NAME, "value": REPLACED, "scope": scope }),
        );
        let renewed = node.send(
            Method::POST,
            RENEW_PATH,
            None,
            json!({ "name": SESSION_NAME, "scope": scope }),
        );

        assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.body);
        assert_eq!(renewed.status, StatusCode::OK, "{}", renewed.body);
        assert!(node.session_expiry(session).unwrap() > expiry);
        let vault = SecretVaults::for_session(node.state(), session);
        let injected = vault.overlay(GENERAL);
        assert_eq!(injected[0].1, REPLACED);
        let deleted = node.send(
            Method::DELETE,
            SECRETS_PATH,
            None,
            json!({ "name": SESSION_NAME, "scope": scope }),
        );
        assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
        assert_eq!(node.session_expiry(session), None);
        let again = node.send(
            Method::DELETE,
            SECRETS_PATH,
            None,
            json!({ "name": SESSION_NAME, "scope": scope }),
        );
        assert_eq!(again.status, StatusCode::NOT_FOUND, "{}", again.body);
        assert_eq!(kind(&again), UNKNOWN_SECRET_KIND);
    }

    #[test]
    fn a_session_secret_moves_to_every_session() {
        let node = Node::serving();
        let session = node.session();

        let moved = node.remember(session);

        assert_eq!(moved.status, StatusCode::OK, "{}", moved.body);
        assert_eq!(node.session_expiry(session), None);
        assert_eq!(
            node.set().get(SESSION_NAME),
            Some(&remembered_reference(node.state(), SESSION_NAME).unwrap())
        );
    }

    #[test]
    fn the_secret_of_a_space_is_listed_replaced_and_deleted_in_it() {
        let node = Node::serving();
        let space = node.second_space();
        let session = node.session_in(space);

        let moved = node.remember(session);

        assert_eq!(moved.status, StatusCode::OK, "{}", moved.body);
        assert!(!node.set().contains_key(SESSION_NAME));
        assert_eq!(
            node.report()["space_secrets"],
            json!([{ "name": SESSION_NAME, "space": space, "path": SPACE }])
        );

        let key = scoped(space, SESSION_NAME);
        let replaced = node.save_in(space, Some(&node.revision()), SESSION_NAME);
        assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.body);
        assert_eq!(
            load_remembered_secret(node.state(), &key)
                .unwrap()
                .as_deref(),
            Some(REPLACED)
        );

        let body = json!({ "name": SESSION_NAME, "scope": { "space": space } });
        let deleted = node.send(Method::DELETE, SECRETS_PATH, None, body);
        assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
        assert!(!is_remembered_secret(node.state(), &key));
        assert_eq!(node.report().get("space_secrets"), None);
    }

    #[test]
    fn a_new_secret_lands_in_the_space_it_names() {
        let node = Node::serving();
        let space = node.second_space();

        let saved = node.save_in(space, Some(&node.revision()), NEW_NAME);

        assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
        assert_eq!(saved.headers[ETAG], node.revision());
        assert_eq!(
            node.report()["space_secrets"],
            json!([{ "name": NEW_NAME, "space": space, "path": SPACE }])
        );
        assert!(!node.set().contains_key(NEW_NAME));
    }

    #[test_case(SpaceId::generate() ; "nobody_knows")]
    #[test_case(ALL_SPACES ; "that_only_holds_limits")]
    fn no_secret_is_saved_in_a_space(space: SpaceId) {
        let node = Node::serving();

        let refused = node.save_in(space, Some(&node.revision()), NEW_NAME);

        assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.body);
        assert_eq!(kind(&refused), UNKNOWN_SPACE_KIND);
        let key = scoped(space, NEW_NAME);
        assert!(!is_remembered_secret(node.state(), &key));
    }

    #[test]
    fn a_secret_saved_in_a_space_since_the_read_is_not_overwritten() {
        let node = Node::serving();
        let space = node.second_space();
        let read = node.revision();
        node.remember(node.session_in(space));

        let missing = node.save_in(space, None, SESSION_NAME);
        let stale = node.save_in(space, Some(&read), SESSION_NAME);

        assert_eq!(kind(&missing), REVISION_REQUIRED_KIND);
        assert_eq!(kind(&stale), STALE_KIND);
        let kept = load_remembered_secret(node.state(), &scoped(space, SESSION_NAME));
        assert_eq!(kept.unwrap().as_deref(), Some(SESSION));
    }

    #[test]
    fn a_secret_of_general_changes_only_at_its_revision_also_by_the_id_of_general() {
        let node = Node::serving();
        let scope = json!({ "space": GENERAL });
        let saved = json!({ "name": SESSION_NAME, "value": REPLACED, "scope": scope });
        let deleted = json!({ "name": SESSION_NAME, "scope": scope });

        for (method, body) in [(Method::POST, saved), (Method::DELETE, deleted)] {
            let refused = node.send(method, SECRETS_PATH, None, body);
            assert_eq!(kind(&refused), REVISION_REQUIRED_KIND);
        }
    }

    /// An ephemeral server stores its sessions apart from the spaces.
    #[test]
    fn an_ephemeral_server_knows_the_spaces_and_its_own_sessions() {
        let node = Node::on(TestServer::start_ephemeral_with_access, "");
        let space = node.second_space();

        let moved = node.remember(node.session_in(space));
        let refused = node.remember(node.session());

        assert_eq!(moved.status, StatusCode::OK, "{}", moved.body);
        let key = scoped(space, SESSION_NAME);
        assert!(is_remembered_secret(node.state(), &key));
        assert_eq!(kind(&refused), UNDECIDED_KIND);
    }

    #[test]
    fn a_session_without_a_space_keeps_its_secret_once_there_are_two() {
        let node = Node::serving();
        node.second_space();
        let session = node.session();

        let refused = node.remember(session);

        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
        assert_eq!(kind(&refused), UNDECIDED_KIND);
        assert!(node.session_expiry(session).is_some());
        assert!(!node.set().contains_key(SESSION_NAME));
    }

    #[test_case(MOVE_PATH, NOT_MOVABLE_KIND ; "move")]
    #[test_case(RENEW_PATH, NEVER_EXPIRES_KIND ; "renew")]
    fn a_remembered_secret_neither_moves_nor_renews(path: &str, expected: &str) {
        let node = Node::serving();

        let reply = node.send(
            Method::POST,
            path,
            Some(&node.revision()),
            json!({ "name": REMEMBERED_NAME, "scope": "remembered" }),
        );

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        assert_eq!(kind(&reply), expected);
    }

    #[test_case("1BAD", INVALID_NAME_KIND ; "invalid")]
    #[test_case("PATH", RESERVED_NAME_KIND ; "forwarded_by_workcell")]
    #[test_case("BASH_ENV", RESERVED_NAME_KIND ; "bash_startup")]
    fn a_secret_name_shell_commands_cannot_take_is_refused(name: &str, expected: &str) {
        let node = Node::serving();
        let before = node.file();
        let revision = node.revision();

        for scope in [json!("remembered"), json!({ "space": node.second_space() })] {
            let reply = node.send(
                Method::POST,
                SECRETS_PATH,
                Some(&revision),
                json!({ "name": name, "value": SESSION, "scope": scope }),
            );

            assert_eq!(
                reply.status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{}",
                reply.body
            );
            assert_eq!(kind(&reply), expected);
        }
        assert_eq!(node.file(), before);
        assert_eq!(node.revision(), revision);
    }

    #[test]
    fn a_secret_too_large_is_refused() {
        let node = Node::serving();

        let reply = node.send(
            Method::POST,
            SECRETS_PATH,
            Some(&node.revision()),
            json!({ "name": NEW_NAME, "value": "x".repeat(MAX_SET_VALUE_BYTES + 1), "scope": "remembered" }),
        );

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        assert_eq!(kind(&reply), TOO_LARGE_KIND);
    }

    /// A value saved, replaced, revealed or refused shows in no answer but the reveal's and in
    /// no audit line, which names only the variable.
    #[test]
    fn no_answer_or_audit_shows_a_secret() {
        let logs = capture_logs();
        let node = Node::serving();
        let session = node.session();

        let replies = [
            node.send(
                Method::POST,
                SECRETS_PATH,
                Some(&node.revision()),
                json!({ "name": NEW_NAME, "value": REPLACED, "scope": "remembered" }),
            ),
            node.send(
                Method::POST,
                SECRETS_PATH,
                None,
                json!({ "name": SESSION_NAME, "value": REPLACED, "scope": { "session": session.to_string() } }),
            ),
            node.send(
                Method::POST,
                SECRETS_PATH,
                Some(&node.revision()),
                json!({ "name": "1BAD", "value": REPLACED, "scope": "remembered" }),
            ),
            node.patch(json!([{ "op": "set", "name": "1BAD", "value": REPLACED }])),
            node.read(),
        ];

        let logs = logs.text();
        let audited = audit_line(&logs, WRITE_OPERATION);
        assert!(audited.contains(&format!("keys=\"{NEW_NAME}\"")), "{logs}");
        for shown in replies.iter().map(|reply| &reply.body).chain([&logs]) {
            for value in [REPLACED, SESSION, REMEMBERED, LITERAL] {
                assert!(!shown.contains(value), "{value} leaked: {shown}");
            }
        }
    }
}
