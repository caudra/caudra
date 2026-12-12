//! `/api/hub-env`: the shell variables and secrets the hub lends the nodes
//! it manages, kept by [`LentEnvStore`], and which of them its own shell
//! commands use. `GET` lists every entry by name with the nodes that hold
//! it, never a value. `POST /api/hub-env/entries` adds one, lends it, and
//! has the hub use it in one call. `PATCH` and `DELETE
//! /api/hub-env/entries/{id}` change or remove one of the hub's own,
//! withdrawing it from its holders. `POST /api/hub-env/reveal` answers a
//! literal variable's value, and `PUT /api/hub-env/hub-uses/{name}` picks the
//! entry the hub's own shell commands use. Every write names the revision it
//! read in `If-Match`. A node leases each value it holds through [`lend`],
//! in memory only.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use axum::{Extension, Json, Router};
use caudra_agent::secrets::{SecretError, check_name};
use caudra_link::LinkError;
use caudra_link::control::{
    LeaseGrant, LeaseOutcome, LeasedSecret, NodeLabel, REFUSED_STALE_DEFINITION,
};
use caudra_link::identity::Locator;
use caudra_storage::auth::now_millis;
use caudra_storage::id::LentVariableId;
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use workcell_tool_contract::shell_env::MAX_SET_VALUE_BYTES;

use super::hub_assignments::{
    NodeOutcome, Outcome, Resource, change_variable, give_variable_in_turn,
};
use super::hub_leases::LEASE_TERM;
use super::hub_provider_accounts::{
    Failure, Granted, LEASE_FAILED, LEASE_NOT_ASSIGNED, LEASE_NOT_LEASABLE, LEASE_NOT_MANAGING,
    LEASE_TOO_LARGE, StoreError, managed_in, tenures, unreadable,
};
use super::lent_env::{
    Entry, EntryKind, INVALID_VALUE_KIND, LentEnv, LentEnvError, MAX_ENTRIES, Stored, StoredEntry,
    is_config_id,
};
use super::{LinkHub, blocking};
use crate::auth::Principal;
use crate::precondition::{STALE_KIND, if_match_counter, refused, with_etag};
use crate::routes::AppState;

pub(crate) const HUB_ENV_PATH: &str = "/api/hub-env";
pub(crate) const HUB_ENV_ENTRIES_PATH: &str = "/api/hub-env/entries";
pub(crate) const HUB_ENV_ENTRY_PATH: &str = "/api/hub-env/entries/{id}";
pub(crate) const HUB_ENV_REVEAL_PATH: &str = "/api/hub-env/reveal";
pub(crate) const HUB_ENV_HUB_USES_PATH: &str = "/api/hub-env/hub-uses/{name}";
pub(crate) const HUB_ENV_KEEP_PATH: &str = "/api/hub-env/keep";
/// Why a change names no entry the hub keeps.
pub(crate) const UNKNOWN_VARIABLE_KIND: &str = "unknown_variable";
pub(crate) const INVALID_NAME_KIND: &str = "invalid_name";
/// Why a node may not hold an entry: it holds another of the same name.
pub(crate) const CONFLICT_KIND: &str = "conflict";
pub(crate) const RESERVED_NAME_KIND: &str = "reserved_name";
pub(crate) const INVALID_BODY_KIND: &str = "invalid_body";
pub(crate) const INVALID_LABEL_KIND: &str = "invalid_label";
pub(crate) const LABEL_TAKEN_KIND: &str = "label_taken";
pub(crate) const NAME_CONFLICT_KIND: &str = "name_conflict";
pub(crate) const NAME_MISMATCH_KIND: &str = "name_mismatch";
pub(crate) const CONFIG_BACKED_KIND: &str = "config_backed";
pub(crate) const TOO_LARGE_KIND: &str = "too_large";
pub(crate) const EMPTY_VALUE_KIND: &str = "empty_value";
pub(crate) const TOO_MANY_KIND: &str = "too_many_entries";
pub(crate) const KIND_MISMATCH_KIND: &str = "kind_mismatch";
pub(crate) const HOLDERS_CHANGED_KIND: &str = "holders_changed";
pub(crate) const NOT_KEPT_KIND: &str = "not_kept";
pub(crate) const SECRET_KIND: &str = "secret";
pub(crate) const REFERENCE_KIND: &str = "reference";
/// Why a `pass` row lends nothing: it forwards the hub's own host variables.
pub(crate) const HOST_VARIABLE_KIND: &str = "host_variable";
const REVISION_REQUIRED: &str = "Send the ETag the hub's environment was read with in If-Match";
const STALE: &str =
    "The hub's environment changed since it was read, so nothing was saved. Read it again";
const INVALID_BODY: &str = "Send the fields this route takes, as JSON";
const INVALID_NAME: &str =
    "A variable name uses letters, digits and _, and starts with a letter or _";
const RESERVED_NAME: &str =
    "Shell commands get this variable from Caudra itself, so no entry can set it";
const INVALID_LABEL: &str = "A label is 1 to 64 characters, with no control characters";
const LABEL_TAKEN: &str = "Another entry of this name has this label";
const NAME_CONFLICT: &str =
    "A node that holds this entry holds another of the new name. Take one off it first";
const NAME_MISMATCH: &str = "That entry is of another name";
const CONFIG_BACKED: &str = "This entry is the hub's own [agent.shell_env] set entry. Change it with the hub's own environment, at /manage/env";
const TOO_LARGE: &str = "A value holds at most 4096 bytes";
const INVALID_VALUE: &str = "A value cannot hold a NUL character";
const EMPTY_VALUE: &str = "A secret needs a value";
const TOO_MANY: &str = "The hub keeps at most 256 entries of its own";
const UNKNOWN_VARIABLE: &str = "The hub keeps no entry by that id";
const KIND_MISMATCH: &str = "An entry's kind never changes. Add an entry of the other kind instead";
const SECRET: &str = "A secret is never shown. Replace it to change it";
const HOLDERS_CHANGED: &str =
    "Which nodes hold this entry changed since it was read, so nothing was kept. Read it again";
const NOT_KEPT: &str = "The node was not given the secret, so the hub kept nothing";
const REFERENCE: &str =
    "This variable reads an {env:} or {file:} reference, which shows only as its text";

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(HUB_ENV_PATH, get(read))
        .route(HUB_ENV_ENTRIES_PATH, post(create))
        .route(HUB_ENV_ENTRY_PATH, patch(change).delete(remove))
        .route(HUB_ENV_REVEAL_PATH, post(reveal))
        .route(HUB_ENV_HUB_USES_PATH, put(use_on_hub))
        .route(HUB_ENV_KEEP_PATH, post(keep))
}

/// One node's refusal of an entry, by the node's own code.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct NodeRefusal {
    pub node: String,
    pub code: String,
}

/// One entry, never with its value: a reference shows as its text, any
/// other value as `masked`.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct ListedEntry {
    pub id: String,
    pub name: String,
    pub label: String,
    pub kind: EntryKind,
    pub masked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// Whether it is the hub's own config's, which only its env API changes.
    pub config_backed: bool,
    /// Unix milliseconds, for an entry of the hub's own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
    /// The nodes that hold it.
    pub holders: Vec<String>,
    /// Whether the hub's own shell commands use it.
    pub used_on_hub: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refusals: Vec<NodeRefusal>,
}

/// Every entry of one name, and whether the hub's own shell commands get
/// none for it.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct ListedName {
    pub name: String,
    pub entries: Vec<ListedEntry>,
    /// The hub uses no entry for the name, so its config's value is skipped.
    pub skipped_on_hub: bool,
}

/// A `pass` pattern of the hub's, which forwards its own host variables
/// and lends nothing.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct PassRow {
    pub pattern: String,
    pub unlendable: String,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct HubEnvReply {
    pub revision: String,
    pub names: Vec<ListedName>,
    pub pass: Vec<PassRow>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct EntryReply {
    pub revision: String,
    pub entry: ListedEntry,
    /// What lending it did for each node `lend_to` named.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lent: Vec<NodeOutcome>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct RemovedReply {
    pub revision: String,
    /// What taking it off each holder did.
    pub withdrawn: Vec<NodeOutcome>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct RevisionReply {
    pub revision: String,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct RevealReply {
    pub id: String,
    pub name: String,
    pub value: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewEntry {
    name: String,
    label: String,
    kind: EntryKind,
    value: String,
    #[serde(default)]
    lend_to: Vec<String>,
    #[serde(default)]
    use_on_hub: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EntryChange {
    name: Option<String>,
    label: Option<String>,
    value: Option<String>,
    /// The kind the client takes the entry for, refused unless it is the
    /// entry's own, so a value meant as a secret never lands in a variable.
    kind: Option<EntryKind>,
}

/// A secret a node's session asked for, kept on the hub for that node.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Kept {
    node: String,
    name: String,
    value: String,
    /// The label of the entry a new secret becomes.
    label: Option<String>,
    /// The entry of `name` the node holds, with every holder the user
    /// confirmed, absent when the node holds none.
    replace: Option<Replaced>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Replaced {
    id: String,
    holders: Vec<String>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct KeptReply {
    pub revision: String,
    pub entry: ListedEntry,
    /// The digest the node holds the kept value by once it reaches it.
    pub digest: String,
    /// What giving the node a new secret did, with the switch off the
    /// entry it replaces.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lent: Vec<NodeOutcome>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revealed {
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HubUse {
    entry: Option<String>,
}

enum EnvFailure {
    Refused(StatusCode, &'static str, &'static str),
    NameConflict(Vec<String>),
    /// The node's entry of the name, or its holders, are not what the
    /// keep confirmed: the node's entry now, and its holders.
    HoldersChanged(Option<String>, Vec<String>),
    /// The node was not given the kept secret, so the hub kept nothing.
    NotKept(Vec<NodeOutcome>),
    Stale,
    Assignments(Failure),
    Unreadable(String),
}

impl IntoResponse for EnvFailure {
    fn into_response(self) -> Response {
        match self {
            Self::Refused(status, kind, message) => refused(status, message, kind),
            Self::NameConflict(nodes) => (
                StatusCode::CONFLICT,
                Json(json!({ "error": NAME_CONFLICT, "kind": NAME_CONFLICT_KIND, "nodes": nodes })),
            )
                .into_response(),
            Self::HoldersChanged(held, holders) => (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": HOLDERS_CHANGED,
                    "kind": HOLDERS_CHANGED_KIND,
                    "held": held,
                    "holders": holders,
                })),
            )
                .into_response(),
            Self::NotKept(lent) => (
                StatusCode::CONFLICT,
                Json(json!({ "error": NOT_KEPT, "kind": NOT_KEPT_KIND, "lent": lent })),
            )
                .into_response(),
            Self::Stale => refused(StatusCode::PRECONDITION_FAILED, STALE, STALE_KIND),
            Self::Assignments(failure) => failure.into_response(),
            Self::Unreadable(error) => unreadable(&error),
        }
    }
}

impl From<LentEnvError> for EnvFailure {
    fn from(error: LentEnvError) -> Self {
        match error {
            LentEnvError::Stale => Self::Stale,
            error => Self::Unreadable(error.to_string()),
        }
    }
}

impl From<Failure> for EnvFailure {
    fn from(failure: Failure) -> Self {
        Self::Assignments(failure)
    }
}

impl From<LinkError> for EnvFailure {
    fn from(error: LinkError) -> Self {
        Self::Unreadable(error.to_string())
    }
}

impl From<StoreError> for EnvFailure {
    fn from(error: StoreError) -> Self {
        Self::Unreadable(error.to_string())
    }
}

fn invalid(kind: &'static str, message: &'static str) -> EnvFailure {
    EnvFailure::Refused(StatusCode::BAD_REQUEST, kind, message)
}

fn unknown() -> EnvFailure {
    EnvFailure::Refused(
        StatusCode::NOT_FOUND,
        UNKNOWN_VARIABLE_KIND,
        UNKNOWN_VARIABLE,
    )
}

fn config_backed() -> EnvFailure {
    EnvFailure::Refused(StatusCode::CONFLICT, CONFIG_BACKED_KIND, CONFIG_BACKED)
}

/// Runs `answer` off the runtime's workers with the hub's links.
async fn answered(
    state: &AppState,
    answer: impl FnOnce(&LinkHub) -> Result<Response, EnvFailure> + Send + 'static,
) -> Response {
    let links = match super::api::links(state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    match blocking(move || answer(&links)).await {
        Ok(Ok(response)) => response,
        Ok(Err(failure)) => failure.into_response(),
        Err(error) => unreadable(&error),
    }
}

fn expected(headers: &HeaderMap) -> Result<u64, Box<Response>> {
    if_match_counter(headers).map_err(|unmet| Box::new(unmet.refusal(REVISION_REQUIRED, STALE)))
}

/// `GET /api/hub-env`.
async fn read(State(state): State<Arc<AppState>>) -> Response {
    answered(&state, |links| {
        let reply = listing(links)?;
        Ok(with_etag(&reply.revision.clone(), Json(reply)))
    })
    .await
}

/// `POST /api/hub-env/entries` with `If-Match`: adds an entry, has the hub
/// use it when `use_on_hub` asks, in one save, then lends it to each node
/// `lend_to` names, each with its own outcome.
async fn create(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let expected = match expected(&headers) {
        Ok(expected) => expected,
        Err(refusal) => return *refusal,
    };
    let Ok(new) = serde_json::from_slice::<NewEntry>(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND);
    };
    answered(&state, move |links| {
        checked_name(&new.name)?;
        checked_label(&new.label)?;
        checked_value(new.kind, &new.value)?;
        let (id, revision) = add_entry(links, expected, &new)?;
        tracing::info!(acting = ?principal.acting(), %id, name = %new.name, use_on_hub = new.use_on_hub, "added a shell variable the hub lends");
        let lent = change_variable(links, &principal, &id, &new.lend_to, &[])?;
        let entry = listed_one(links, &id)?;
        let reply = EntryReply {
            revision: revision.to_string(),
            entry,
            lent,
        };
        Ok(with_etag(&reply.revision.clone(), (StatusCode::CREATED, Json(reply))))
    })
    .await
}

/// Adds `new` to the store read at `expected`, a secret's value in a file
/// of its own that no entry names until the save, and answers its id and
/// the store's revision.
fn add_entry(links: &LinkHub, expected: u64, new: &NewEntry) -> Result<(String, u64), EnvFailure> {
    let id = LentVariableId::generate().to_string();
    let file = match new.kind {
        EntryKind::Secret => Some(links.lent_env.new_secret(&new.value)?),
        EntryKind::Variable => None,
    };
    let stored = StoredEntry {
        id: id.clone(),
        label: new.label.clone(),
        name: new.name.clone(),
        kind: new.kind,
        value: file.is_none().then(|| new.value.clone()),
        file: file.clone(),
        updated_at: now_millis(),
    };
    let env = links.lent_env.read()?;
    let saved = links.lent_env.save(expected, |stored_file: &mut Stored| {
        if stored_file.entries.len() >= MAX_ENTRIES {
            return Err(EnvFailure::Refused(
                StatusCode::CONFLICT,
                TOO_MANY_KIND,
                TOO_MANY,
            ));
        }
        label_free(&env, &new.name, &new.label, None)?;
        stored_file.entries.push(stored.clone());
        if new.use_on_hub {
            stored_file
                .hub_uses
                .insert(new.name.clone(), Some(id.clone()));
        }
        Ok(())
    });
    match saved {
        Ok(revision) => {
            links.hub_provider_accounts.lending_changed();
            Ok((id, revision))
        }
        Err(failure) => {
            if let Some(file) = &file {
                links.lent_env.drop_secret(file);
            }
            Err(failure)
        }
    }
}

/// Replaces the value of the secret entry `id`: the new value in a file of
/// its own, the store pointed at it, then the old file deleted.
fn replace_secret(
    links: &LinkHub,
    expected: u64,
    id: &str,
    value: &str,
) -> Result<u64, EnvFailure> {
    let new_file = links.lent_env.new_secret(value)?;
    let mut old_file = None;
    let saved = links.lent_env.save(expected, |file: &mut Stored| {
        let stored = file
            .entries
            .iter_mut()
            .find(|stored| stored.id == id)
            .ok_or_else(unknown)?;
        old_file = stored.file.replace(new_file.clone());
        stored.updated_at = now_millis();
        Ok::<(), EnvFailure>(())
    });
    let revision = match saved {
        Ok(revision) => revision,
        Err(failure) => {
            links.lent_env.drop_secret(&new_file);
            return Err(failure);
        }
    };
    if let Some(old_file) = &old_file {
        links.lent_env.drop_secret(old_file);
    }
    links.hub_provider_accounts.lending_changed();
    Ok(revision)
}

/// `POST /api/hub-env/keep`: keeps a secret a session on `node` asked for
/// on the hub, for that node. It replaces the value of the secret entry of
/// the name the node holds, which every holder `replace` confirmed then
/// gets. A node that holds a variable or a config entry of the name is
/// switched to a new secret entry instead, as is a node that holds none,
/// so a secret never lands in a variable. The node's entry of the name and
/// its holders are checked in the hub's granting turn, and refused with
/// `holders_changed` once they differ from what `replace` names.
async fn keep(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    body: Bytes,
) -> Response {
    let Ok(kept) = serde_json::from_slice::<Kept>(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND);
    };
    answered(&state, move |links| {
        checked_name(&kept.name)?;
        checked_value(EntryKind::Secret, &kept.value)?;
        let _turn = links.granting();
        let env = links.lent_env.read()?;
        let holders = holders_of(links)?;
        let held = holders
            .iter()
            .filter(|(_, holding)| holding.contains(&kept.node))
            .filter_map(|(id, _)| env.entry(id))
            .find(|entry| entry.name == kept.name);
        let mut holding_now = held
            .and_then(|entry| holders.get(&entry.id))
            .cloned()
            .unwrap_or_default();
        holding_now.sort();
        let confirmed = match (&kept.replace, held) {
            (None, None) => true,
            (Some(replace), Some(held)) => {
                let mut named = replace.holders.clone();
                named.sort();
                replace.id == held.id && named == holding_now
            }
            _ => false,
        };
        if !confirmed {
            let held_id = held.map(|entry| entry.id.clone());
            return Err(EnvFailure::HoldersChanged(held_id, holding_now));
        }
        let in_place = held.filter(|entry| entry.kind() == EntryKind::Secret && !entry.config_backed());
        let (id, revision, lent) = match in_place {
            Some(entry) => {
                let revision = replace_secret(links, env.revision, &entry.id, &kept.value)?;
                (entry.id.clone(), revision, Vec::new())
            }
            None => {
                let label = kept.label.clone().unwrap_or_default();
                checked_label(&label)?;
                let new = NewEntry {
                    name: kept.name.clone(),
                    label,
                    kind: EntryKind::Secret,
                    value: kept.value.clone(),
                    lend_to: Vec::new(),
                    use_on_hub: false,
                };
                let (id, revision) = add_entry(links, env.revision, &new)?;
                let from = held.map(|entry| entry.id.as_str());
                let lent = give_variable_in_turn(links, &principal, &id, &kept.node, from)?;
                let given = lent.iter().any(|outcome| {
                    outcome.outcome == Outcome::Assigned
                        && matches!(&outcome.resource, Resource::Variable(given) if given.id == id)
                });
                if !given {
                    forget_entry(links, &id);
                    return Err(EnvFailure::NotKept(lent));
                }
                (id, revision, lent)
            }
        };
        tracing::info!(acting = ?principal.acting(), %id, node = %kept.node, name = %kept.name, replaced = lent.is_empty(), "kept a secret on the hub for a node");
        let env = links.lent_env.read()?;
        let entry = env.entry(&id).ok_or_else(unknown)?;
        let reply = KeptReply {
            revision: revision.to_string(),
            digest: env.digest(&links.auth, entry),
            entry: listed_one(links, &id)?,
            lent,
        };
        Ok(with_etag(&reply.revision.clone(), Json(reply)))
    })
    .await
}

/// Removes entry `id`, which no node holds, and its secret's file.
fn forget_entry(links: &LinkHub, id: &str) {
    let mut removed_file = None;
    let forgotten = links
        .lent_env
        .read()
        .map_err(EnvFailure::from)
        .and_then(|env| {
            links.lent_env.save(env.revision, |file: &mut Stored| {
                removed_file = file
                    .entries
                    .iter()
                    .find(|stored| stored.id == id)
                    .and_then(|stored| stored.file.clone());
                file.entries.retain(|stored| stored.id != id);
                Ok::<(), EnvFailure>(())
            })
        });
    match forgotten {
        Ok(_) => {
            if let Some(removed_file) = &removed_file {
                links.lent_env.drop_secret(removed_file);
            }
            links.hub_provider_accounts.lending_changed();
        }
        Err(_) => tracing::warn!(%id, "kept an entry no node was given, which a delete removes"),
    }
}

/// `PATCH /api/hub-env/entries/{id}` with `If-Match`: renames, relabels, or
/// replaces the value of an entry of the hub's own. A new name no node that
/// holds the entry holds another entry of.
async fn change(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let expected = match expected(&headers) {
        Ok(expected) => expected,
        Err(refusal) => return *refusal,
    };
    let Ok(edit) = serde_json::from_slice::<EntryChange>(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND);
    };
    answered(&state, move |links| {
        let _turn = links.granting();
        let env = links.lent_env.read()?;
        let entry = env.entry(&id).ok_or_else(unknown)?;
        if entry.config_backed() {
            return Err(config_backed());
        }
        let name = edit.name.clone().unwrap_or_else(|| entry.name.clone());
        let label = edit.label.clone().unwrap_or_else(|| entry.label.clone());
        checked_name(&name)?;
        checked_label(&label)?;
        if edit.kind.is_some_and(|kind| kind != entry.kind()) {
            return Err(EnvFailure::Refused(
                StatusCode::CONFLICT,
                KIND_MISMATCH_KIND,
                KIND_MISMATCH,
            ));
        }
        if let Some(value) = &edit.value {
            checked_value(entry.kind(), value)?;
        }
        if name != entry.name {
            let holding = holding_other(links, &env, &id, &name)?;
            if !holding.is_empty() {
                return Err(EnvFailure::NameConflict(holding));
            }
        }
        let renamed = (name != entry.name).then(|| entry.name.clone());
        let secret = entry.kind() == EntryKind::Secret;
        let new_file = match edit.value.as_deref().filter(|_| secret) {
            Some(value) => Some(links.lent_env.new_secret(value)?),
            None => None,
        };
        let mut old_file = None;
        let saved = links.lent_env.save(expected, |file: &mut Stored| {
            label_free(&env, &name, &label, Some(&id))?;
            let stored = file
                .entries
                .iter_mut()
                .find(|stored| stored.id == id)
                .ok_or_else(unknown)?;
            stored.name.clone_from(&name);
            stored.label.clone_from(&label);
            if let Some(value) = edit.value.as_ref().filter(|_| !secret) {
                stored.value = Some(value.clone());
            }
            if let Some(new_file) = &new_file {
                old_file = stored.file.replace(new_file.clone());
            }
            stored.updated_at = now_millis();
            if let Some(old) = &renamed
                && file.hub_uses.get(old) == Some(&Some(id.clone()))
            {
                file.hub_uses.remove(old);
            }
            Ok::<(), EnvFailure>(())
        });
        let revision = match saved {
            Ok(revision) => revision,
            Err(failure) => {
                if let Some(new_file) = &new_file {
                    links.lent_env.drop_secret(new_file);
                }
                return Err(failure);
            }
        };
        if let Some(old_file) = &old_file {
            links.lent_env.drop_secret(old_file);
        }
        links.hub_provider_accounts.lending_changed();
        tracing::info!(acting = ?principal.acting(), %id, %name, renamed = renamed.is_some(), replaced = edit.value.is_some(), "changed a shell variable the hub lends");
        let reply = EntryReply {
            revision: revision.to_string(),
            entry: listed_one(links, &id)?,
            lent: Vec::new(),
        };
        Ok(with_etag(&reply.revision.clone(), Json(reply)))
    })
    .await
}

/// `DELETE /api/hub-env/entries/{id}` with `If-Match`: removes an entry of
/// the hub's own and takes it off every node that holds it.
async fn remove(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
) -> Response {
    let expected = match expected(&headers) {
        Ok(expected) => expected,
        Err(refusal) => return *refusal,
    };
    answered(&state, move |links| {
        let env = links.lent_env.read()?;
        let entry = env.entry(&id).ok_or_else(unknown)?;
        if entry.config_backed() {
            return Err(config_backed());
        }
        let mut removed_file = None;
        let revision = links.lent_env.save(expected, |file: &mut Stored| {
            removed_file = file
                .entries
                .iter()
                .find(|stored| stored.id == id)
                .and_then(|stored| stored.file.clone());
            file.entries.retain(|stored| stored.id != id);
            file.hub_uses
                .retain(|_, chosen| chosen.as_deref() != Some(id.as_str()));
            Ok::<(), EnvFailure>(())
        })?;
        if let Some(removed_file) = &removed_file {
            links.lent_env.drop_secret(removed_file);
        }
        links.hub_provider_accounts.lending_changed();
        tracing::info!(acting = ?principal.acting(), %id, "removed a shell variable the hub lends");
        let holders = holders_of(links)?.remove(&id).unwrap_or_default();
        let withdrawn = change_variable(links, &principal, &id, &[], &holders)?;
        Ok(Json(RemovedReply {
            revision: revision.to_string(),
            withdrawn,
        })
        .into_response())
    })
    .await
}

/// `POST /api/hub-env/reveal`: the value of a literal variable, never a
/// secret's or one a reference reads.
async fn reveal(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    body: Bytes,
) -> Response {
    let Ok(Revealed { id }) = serde_json::from_slice::<Revealed>(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND);
    };
    answered(&state, move |links| {
        let env = links.lent_env.read()?;
        let entry = env.entry(&id).ok_or_else(unknown)?;
        let unprocessable =
            |kind, message| EnvFailure::Refused(StatusCode::UNPROCESSABLE_ENTITY, kind, message);
        let value = match (entry.literal(), entry.kind()) {
            (Some(value), _) => value.to_owned(),
            (None, EntryKind::Secret) => return Err(unprocessable(SECRET_KIND, SECRET)),
            (None, EntryKind::Variable) => return Err(unprocessable(REFERENCE_KIND, REFERENCE)),
        };
        tracing::info!(acting = ?principal.acting(), %id, name = %entry.name, "revealed a shell variable the hub lends");
        Ok(Json(RevealReply {
            id: entry.id.clone(),
            name: entry.name.clone(),
            value,
        })
        .into_response())
    })
    .await
}

/// `PUT /api/hub-env/hub-uses/{name}` with `If-Match`: the entry the hub's
/// own shell commands use for `name`, its config's own for one of its
/// config's, or none for `null`, which skips the config's value.
async fn use_on_hub(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    UrlPath(name): UrlPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let expected = match expected(&headers) {
        Ok(expected) => expected,
        Err(refusal) => return *refusal,
    };
    let Ok(HubUse { entry }) = serde_json::from_slice::<HubUse>(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND);
    };
    answered(&state, move |links| {
        checked_name(&name)?;
        let env = links.lent_env.read()?;
        if let Some(id) = &entry {
            let chosen = env.entry(id).ok_or_else(unknown)?;
            if chosen.name != name {
                return Err(invalid(NAME_MISMATCH_KIND, NAME_MISMATCH));
            }
        }
        let revision = links.lent_env.save(expected, |file: &mut Stored| {
            match &entry {
                Some(id) if is_config_id(id) => file.hub_uses.remove(&name),
                chosen => file.hub_uses.insert(name.clone(), chosen.clone()),
            };
            Ok::<(), EnvFailure>(())
        })?;
        tracing::info!(acting = ?principal.acting(), %name, entry = ?entry, "chose the entry the hub's shell commands use");
        let revision = revision.to_string();
        Ok(with_etag(&revision.clone(), Json(RevisionReply { revision })))
    })
    .await
}

fn checked_name(name: &str) -> Result<(), EnvFailure> {
    check_name(name).map_err(|error| match error {
        SecretError::InvalidName(_) => invalid(INVALID_NAME_KIND, INVALID_NAME),
        _ => invalid(RESERVED_NAME_KIND, RESERVED_NAME),
    })
}

fn checked_label(label: &str) -> Result<(), EnvFailure> {
    label
        .parse::<NodeLabel>()
        .map(drop)
        .map_err(|_| invalid(INVALID_LABEL_KIND, INVALID_LABEL))
}

fn checked_value(kind: EntryKind, value: &str) -> Result<(), EnvFailure> {
    if value.len() > MAX_SET_VALUE_BYTES {
        return Err(invalid(TOO_LARGE_KIND, TOO_LARGE));
    }
    if value.contains('\0') {
        return Err(invalid(INVALID_VALUE_KIND, INVALID_VALUE));
    }
    if kind == EntryKind::Secret && value.is_empty() {
        return Err(invalid(EMPTY_VALUE_KIND, EMPTY_VALUE));
    }
    Ok(())
}

/// Refuses `label` when another entry of `name` than `except` has it.
fn label_free(
    env: &LentEnv,
    name: &str,
    label: &str,
    except: Option<&str>,
) -> Result<(), EnvFailure> {
    let taken = env.entries.iter().any(|entry| {
        entry.name == name && entry.label == label && Some(entry.id.as_str()) != except
    });
    match taken {
        true => Err(EnvFailure::Refused(
            StatusCode::CONFLICT,
            LABEL_TAKEN_KIND,
            LABEL_TAKEN,
        )),
        false => Ok(()),
    }
}

/// The ids of the entries each node holds, by node.
fn held_by_node(links: &LinkHub) -> Result<BTreeMap<String, Vec<String>>, EnvFailure> {
    let (_, held) = links.hub_provider_accounts.held(&tenures(links)?)?;
    Ok(held
        .into_iter()
        .map(|(node, held)| (node, held.variables))
        .collect())
}

/// The nodes that hold each entry, by entry id.
fn holders_of(links: &LinkHub) -> Result<BTreeMap<String, Vec<String>>, EnvFailure> {
    let mut holders: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (node, variables) in held_by_node(links)? {
        for id in variables {
            holders.entry(id).or_default().push(node.clone());
        }
    }
    Ok(holders)
}

/// The nodes that hold entry `id` and another entry named `name`.
fn holding_other(
    links: &LinkHub,
    env: &LentEnv,
    id: &str,
    name: &str,
) -> Result<Vec<String>, EnvFailure> {
    Ok(held_by_node(links)?
        .into_iter()
        .filter(|(_, held)| {
            held.iter().any(|held| held == id)
                && held.iter().any(|other| {
                    other != id && env.entry(other).is_some_and(|entry| entry.name == name)
                })
        })
        .map(|(node, _)| node)
        .collect())
}

fn listing(links: &LinkHub) -> Result<HubEnvReply, EnvFailure> {
    let env = links.lent_env.read()?;
    let holders = holders_of(links)?;
    let refusals = refusals_of(links)?;
    let mut names: BTreeMap<&str, Vec<ListedEntry>> = BTreeMap::new();
    for entry in &env.entries {
        names
            .entry(&entry.name)
            .or_default()
            .push(listed(&env, entry, &holders, &refusals));
    }
    for name in env.hub_uses.keys() {
        names.entry(name).or_default();
    }
    let names = names
        .into_iter()
        .map(|(name, entries)| ListedName {
            name: name.to_owned(),
            skipped_on_hub: entries.iter().all(|entry| !entry.used_on_hub)
                && env.hub_uses.contains_key(name),
            entries,
        })
        .collect();
    Ok(HubEnvReply {
        revision: env.revision.to_string(),
        names,
        pass: env
            .pass
            .iter()
            .map(|pattern| PassRow {
                pattern: pattern.clone(),
                unlendable: HOST_VARIABLE_KIND.to_owned(),
            })
            .collect(),
    })
}

/// What each node last refused, by entry id.
fn refusals_of(links: &LinkHub) -> Result<BTreeMap<String, Vec<NodeRefusal>>, EnvFailure> {
    let mut refusals: BTreeMap<String, Vec<NodeRefusal>> = BTreeMap::new();
    for node in links.pairing.registry.list()? {
        for refused in links.hub_provider_accounts.refused(&node.id).variables {
            refusals.entry(refused.id).or_default().push(NodeRefusal {
                node: node.id.clone(),
                code: refused.code,
            });
        }
    }
    Ok(refusals)
}

fn listed_one(links: &LinkHub, id: &str) -> Result<ListedEntry, EnvFailure> {
    let env = links.lent_env.read()?;
    let entry = env.entry(id).ok_or_else(unknown)?;
    Ok(listed(
        &env,
        entry,
        &holders_of(links)?,
        &refusals_of(links)?,
    ))
}

fn listed(
    env: &LentEnv,
    entry: &Entry,
    holders: &BTreeMap<String, Vec<String>>,
    refusals: &BTreeMap<String, Vec<NodeRefusal>>,
) -> ListedEntry {
    let used_on_hub = match env.hub_uses.get(&entry.name) {
        Some(chosen) => chosen.as_deref() == Some(entry.id.as_str()),
        None => entry.config_backed(),
    };
    ListedEntry {
        id: entry.id.clone(),
        name: entry.name.clone(),
        label: entry.label.clone(),
        kind: entry.kind(),
        masked: entry.reference().is_none(),
        reference: entry.reference().map(str::to_owned),
        config_backed: entry.config_backed(),
        updated_at: entry.updated_at,
        holders: holders.get(&entry.id).cloned().unwrap_or_default(),
        used_on_hub,
        refusals: refusals.get(&entry.id).cloned().unwrap_or_default(),
    }
}

/// What the hub lends node `id` for its shell variable `entry`, whose
/// digest the node holds as `definition`: the value as it stands now, each
/// reference read again and each secret from its file. Refused unless the
/// node may use the entry now, of a name a shell command may receive, with
/// that digest, both when asked and once the value is ready.
pub(super) fn lend(
    links: &LinkHub,
    id: &str,
    entry: &str,
    definition: Option<&str>,
) -> LeaseOutcome {
    let refused = |code: &str| {
        tracing::warn!(node = %id, variable = %entry, code, "refused a shell variable lease");
        LeaseOutcome::Refused {
            code: code.to_owned(),
        }
    };
    let mut generation = links.hub_provider_accounts.generation(id);
    let (tenure, value) = match may_lend(links, id, entry, definition) {
        Ok(lending) => lending,
        Err(code) => return refused(code),
    };
    let grant = LeaseGrant::Value {
        value: LeasedSecret::new(value),
    };
    if !grant.fits() {
        return refused(LEASE_TOO_LARGE);
    }
    let until_ms = now_millis().saturating_add(LEASE_TERM.as_millis() as u64);
    loop {
        match may_lend(links, id, entry, definition) {
            Ok((still, _)) if still != tenure => return refused(LEASE_NOT_MANAGING),
            Ok(_) => {}
            Err(code) => return refused(code),
        }
        if links.hub_provider_accounts.note_grant(
            id,
            generation,
            Granted::Variable(entry.to_owned()),
            tenure.clone(),
            until_ms,
        ) {
            return LeaseOutcome::Granted { grant, tenure };
        }
        generation = links.hub_provider_accounts.generation(id);
    }
}

/// The tenure node `id` may be lent entry `entry` in now and its value, or
/// the code that refuses it.
fn may_lend(
    links: &LinkHub,
    id: &str,
    entry: &str,
    definition: Option<&str>,
) -> Result<(Locator, String), &'static str> {
    let tenure = managed_in(links, id)
        .ok()
        .flatten()
        .ok_or(LEASE_NOT_MANAGING)?;
    if !links
        .hub_provider_accounts
        .allows_variable(id, &tenure, entry)
    {
        return Err(LEASE_NOT_ASSIGNED);
    }
    let env = links.lent_env.read().map_err(|_| LEASE_FAILED)?;
    let found = env.entry(entry).ok_or(LEASE_NOT_LEASABLE)?;
    if check_name(&found.name).is_err() {
        return Err(LEASE_NOT_LEASABLE);
    }
    if definition != Some(env.digest(&links.auth, found).as_str()) {
        return Err(REFUSED_STALE_DEFINITION);
    }
    let value = env.resolve(found).map_err(|_| LEASE_NOT_LEASABLE)?;
    Ok((tenure, value))
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{MAX_ENTRIES, MAX_SET_VALUE_BYTES, TOO_LARGE, TOO_MANY};

    #[test_case(TOO_LARGE, MAX_SET_VALUE_BYTES ; "too_large")]
    #[test_case(TOO_MANY, MAX_ENTRIES ; "too_many")]
    fn a_limit_message_names_its_limit(message: &str, limit: usize) {
        assert!(message.contains(&limit.to_string()), "{message}");
    }
}
