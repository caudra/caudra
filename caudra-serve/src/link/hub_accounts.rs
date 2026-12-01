//! `serve/hub-accounts.json`: which of the hub's stored accounts each node
//! it manages may use. It names accounts and never holds a secret: the
//! credentials stay in the hub's account store, and a node only ever holds
//! a lease in memory. `GET` and `PUT /api/nodes/{id}/hub-accounts` read and
//! replace one node's list, against the revision it was read at.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use caudra_link::LinkError;
use caudra_link::control::{
    HubAccount, HubAccountKind as WireKind, LeaseGrant, LeaseOutcome, LeasedSecret,
    QuotaWindowReading,
};
use caudra_providers::accounts::hub::{
    HubAccountKind, Lease, VaultAccount, lend as lend_from_vault, vault,
};
use caudra_providers::accounts::login_flow::{LoginRequest, Subscription};
use caudra_storage::accounts::AccountName;
use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use http::header::{ETAG, IF_MATCH};
use http::{HeaderMap, HeaderValue, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::watch;

use super::{LinkHub, blocking};
use crate::routes::AppState;

pub(crate) const HUB_ACCOUNTS_PATH: &str = "/api/nodes/{id}/hub-accounts";
pub(crate) const FLEET_ACCOUNTS_PATH: &str = "/api/hub-accounts";
/// The first version of the file.
pub(crate) const HUB_ACCOUNTS_VERSION: u32 = 1;
const HUB_ACCOUNTS_FILE: &str = "hub-accounts.json";
const HUB_ACCOUNTS_FILE_NAME: &str = "serve/hub-accounts.json";
const HUB_ACCOUNTS_LIMIT: usize = 1024 * 1024;
/// The provider whose consumer subscription a hub warns about sharing.
const SHARED_WARNING_PROVIDER: &str = "anthropic";
const QUOTE: char = '"';
const NO_NODE: &str = "No node with this id is paired with this server";
const NO_NODE_KIND: &str = "unknown_node";
const REVISION_REQUIRED: &str = "Send the ETag the list was read with in If-Match";
const REVISION_REQUIRED_KIND: &str = "revision_required";
const STALE: &str = "The node's hub accounts changed since they were read. Read them again";
const STALE_KIND: &str = "stale_revision";
const INVALID_BODY: &str = "Send {\"assigned\": [{\"provider\": ..., \"account\": ...}]}";
const INVALID_BODY_KIND: &str = "invalid_body";
const UNKNOWN_ACCOUNT: &str = "The hub stores no account by that name";
const UNKNOWN_ACCOUNT_KIND: &str = "unknown_account";
const UNREADABLE: &str = "The hub could not read its accounts; see the server's log";
const UNREADABLE_KIND: &str = "unreadable";
pub(crate) const LEASE_NOT_ASSIGNED: &str = "not_assigned";
pub(crate) const LEASE_SIGNED_OUT: &str = "signed_out";
pub(crate) const LEASE_FAILED: &str = "failed";

/// One account a node may use, by the hub's provider and account name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct Assignment {
    pub provider: String,
    pub account: AccountName,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    revision: u64,
    nodes: BTreeMap<String, Vec<Assignment>>,
}

/// The hub's assignments. Every call reads or writes the file, so async
/// code calls it off the runtime's workers.
pub(crate) struct HubAccountsStore {
    file: PrivateFile,
    writing: Mutex<()>,
    /// Moves with each saved change, so each link tells its node again.
    changed: watch::Sender<u64>,
    /// What each node last read of each account's quota, in memory only:
    /// one reading per node, never summed across machines.
    readings: Mutex<BTreeMap<(String, Assignment), NodeReading>>,
}

/// One node's latest reading of an account's quota.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct NodeReading {
    pub node: String,
    /// Unix milliseconds.
    pub observed_at_ms: u64,
    pub windows: Vec<QuotaWindowReading>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum StoreError {
    #[error(transparent)]
    File(#[from] PrivateFileError),
    #[error("{HUB_ACCOUNTS_FILE_NAME} is not a hub accounts file this server reads")]
    Corrupt,
    #[error("{HUB_ACCOUNTS_FILE_NAME} is version {0}, which this server does not read")]
    Version(u32),
}

impl HubAccountsStore {
    pub(crate) fn open(serve_directory: &Path) -> Result<Self, LinkError> {
        Ok(Self {
            file: PrivateFile::new(serve_directory.join(HUB_ACCOUNTS_FILE), HUB_ACCOUNTS_LIMIT)?,
            writing: Mutex::default(),
            changed: watch::Sender::new(0),
            readings: Mutex::default(),
        })
    }

    pub(crate) fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// Whether node `id` may use `provider`'s `account`.
    pub(crate) fn allows(&self, id: &str, provider: &str, account: &str) -> bool {
        self.read().is_ok_and(|stored| {
            stored.nodes.get(id).is_some_and(|assigned| {
                assigned
                    .iter()
                    .any(|held| held.provider == provider && held.account.as_str() == account)
            })
        })
    }

    /// Keeps node `id`'s reading of an account it may use, newer than the
    /// one it replaces.
    pub(crate) fn note_reading(&self, id: &str, assignment: Assignment, reading: NodeReading) {
        let mut readings = self.readings.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = readings.entry((id.to_owned(), assignment));
        match entry {
            Entry::Occupied(mut kept) if kept.get().observed_at_ms < reading.observed_at_ms => {
                kept.insert(reading);
            }
            Entry::Occupied(_) => {}
            Entry::Vacant(empty) => {
                empty.insert(reading);
            }
        }
    }

    /// Every node's latest reading of each account.
    fn readings(&self) -> BTreeMap<Assignment, Vec<NodeReading>> {
        let mut by_account: BTreeMap<Assignment, Vec<NodeReading>> = BTreeMap::new();
        for ((_, assignment), reading) in self
            .readings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            by_account
                .entry(assignment.clone())
                .or_default()
                .push(reading.clone());
        }
        by_account
    }

    /// The store's revision and node `id`'s accounts.
    pub(crate) fn assigned(&self, id: &str) -> Result<(u64, Vec<Assignment>), StoreError> {
        let stored = self.read()?;
        Ok((
            stored.revision,
            stored.nodes.get(id).cloned().unwrap_or_default(),
        ))
    }

    /// How many nodes besides `id` may use each account.
    fn shared(&self, id: &str) -> Result<BTreeMap<Assignment, usize>, StoreError> {
        let mut shared = BTreeMap::new();
        for assignment in self
            .read()?
            .nodes
            .into_iter()
            .filter(|(node, _)| node != id)
            .flat_map(|(_, assigned)| assigned)
        {
            *shared.entry(assignment).or_default() += 1;
        }
        Ok(shared)
    }

    /// Replaces node `id`'s accounts with `assigned` when the store is still
    /// at `expected`, answering the new revision, `None` when it moved on.
    pub(crate) fn replace(
        &self,
        id: &str,
        expected: u64,
        mut assigned: Vec<Assignment>,
    ) -> Result<Option<u64>, StoreError> {
        assigned.sort();
        assigned.dedup();
        let saved = self.update(|stored| {
            if stored.revision != expected {
                return None;
            }
            if assigned.is_empty() {
                stored.nodes.remove(id);
            } else {
                stored.nodes.insert(id.to_owned(), assigned.clone());
            }
            Some(())
        })?;
        if saved.is_some() {
            self.readings
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|(node, held), _| node != id || assigned.contains(held));
        }
        Ok(saved)
    }

    /// Takes every account off node `id`, as a revoke does.
    pub(crate) fn forget(&self, id: &str) -> Result<(), StoreError> {
        self.readings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(node, _), _| node != id);
        self.update(|stored| stored.nodes.remove(id).map(drop))
            .map(drop)
    }

    fn read(&self) -> Result<Stored, StoreError> {
        decode(self.file.load()?.data.as_deref())
    }

    /// Saves what `change` made of the store, with the revision moved on,
    /// unless it changed nothing, and answers the revision saved.
    fn update(
        &self,
        mut change: impl FnMut(&mut Stored) -> Option<()>,
    ) -> Result<Option<u64>, StoreError> {
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let snapshot = self.file.load()?;
            let mut stored = decode(snapshot.data.as_deref())?;
            if change(&mut stored).is_none() {
                return Ok(None);
            }
            stored.revision += 1;
            let bytes = serde_json::to_vec(&stored).map_err(|_| StoreError::Corrupt)?;
            match self.file.compare_exchange(&snapshot.revision, Some(&bytes)) {
                Ok(_) => {
                    self.changed.send_replace(stored.revision);
                    return Ok(Some(stored.revision));
                }
                Err(PrivateFileError::Conflict) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
}

fn decode(data: Option<&[u8]>) -> Result<Stored, StoreError> {
    let Some(data) = data else {
        return Ok(Stored {
            version: HUB_ACCOUNTS_VERSION,
            ..Stored::default()
        });
    };
    let stored: Stored = serde_json::from_slice(data).map_err(|_| StoreError::Corrupt)?;
    if stored.version != HUB_ACCOUNTS_VERSION {
        return Err(StoreError::Version(stored.version));
    }
    Ok(stored)
}

/// The accounts node `id` may use that the hub still stores, with how
/// each signs in, as its links tell it.
pub(super) fn lent_to(links: &LinkHub, id: &str) -> Result<Vec<HubAccount>, Failure> {
    let (_, assigned) = links.hub_accounts.assigned(id)?;
    let stored = vault(&links.store)?;
    Ok(assigned
        .into_iter()
        .filter_map(|held| {
            let account = stored.iter().find(|account| {
                account.provider == held.provider && account.account == held.account
            })?;
            Some(HubAccount {
                provider: held.provider,
                account: held.account.to_string(),
                kind: match account.kind {
                    HubAccountKind::Subscription => WireKind::Subscription,
                    HubAccountKind::ApiKey => WireKind::ApiKey,
                },
            })
        })
        .collect())
}

/// What the hub lends node `id` for `provider`'s `account`: refused unless
/// the node may use it now. `rejected` is the token the node saw refused.
pub(super) fn lend(
    links: &LinkHub,
    id: &str,
    provider: &str,
    account: &str,
    rejected: Option<&LeasedSecret>,
) -> LeaseOutcome {
    let refused = |code: &str| LeaseOutcome::Refused {
        code: code.to_owned(),
    };
    let name = match AccountName::new(account) {
        Ok(name) if links.hub_accounts.allows(id, provider, account) => name,
        _ => {
            tracing::warn!(node = %id, %provider, %account, "refused a lease for an account the node may not use");
            return refused(LEASE_NOT_ASSIGNED);
        }
    };
    match lend_from_vault(
        &links.store,
        provider,
        &name,
        rejected.map(LeasedSecret::expose),
    ) {
        Ok(Some(Lease::Access(tokens))) => LeaseOutcome::Granted {
            grant: LeaseGrant::Access {
                access: LeasedSecret::new(tokens.access),
                expires_ms: tokens.expires,
                account_id: tokens.account_id,
            },
        },
        Ok(Some(Lease::ApiKey { key, host })) => LeaseOutcome::Granted {
            grant: LeaseGrant::ApiKey {
                key: LeasedSecret::new(key),
                host,
            },
        },
        Ok(None) => refused(LEASE_SIGNED_OUT),
        Err(error) => {
            tracing::warn!(node = %id, %provider, %account, %error, "could not lend a hub account");
            refused(LEASE_FAILED)
        }
    }
}

/// One of the hub's accounts, as a node's page lists it.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize, PartialEq))]
pub(crate) struct ListedAccount {
    pub provider: String,
    pub account: String,
    pub kind: HubAccountKind,
    /// The node may use it.
    pub assigned: bool,
    /// How many other nodes may use it.
    pub shared_with: usize,
    /// What this node last read of its quota.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<NodeReading>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct HubAccountsReply {
    pub revision: String,
    /// Every account the hub stores, and accounts the node was given that
    /// the hub no longer stores, which it cannot lease.
    pub accounts: Vec<ListedAccount>,
    /// What the user must know before a consumer subscription signs in on
    /// more than one machine, while one of the node's does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Replace {
    assigned: Vec<Assignment>,
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(HUB_ACCOUNTS_PATH, get(read).put(replace))
        .route(FLEET_ACCOUNTS_PATH, get(fleet))
}

/// One of the hub's accounts across the fleet: the nodes that may use it,
/// and each one's latest quota reading, never added together.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct FleetAccount {
    pub provider: String,
    pub account: String,
    pub kind: HubAccountKind,
    pub nodes: Vec<String>,
    pub readings: Vec<NodeReading>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct FleetReply {
    pub accounts: Vec<FleetAccount>,
}

/// `GET /api/hub-accounts`: every account the hub stores, which nodes may
/// use it, and what each of them last read of its quota.
async fn fleet(State(state): State<Arc<AppState>>) -> Response {
    let links = match super::api::links(&state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    let answered = blocking(move || -> Result<FleetReply, Failure> {
        let mut readings = links.hub_accounts.readings();
        let assigned = links.hub_accounts.read()?.nodes;
        let accounts = vault(&links.store)?
            .into_iter()
            .map(|account| {
                let key = Assignment {
                    provider: account.provider.clone(),
                    account: account.account.clone(),
                };
                FleetAccount {
                    nodes: assigned
                        .iter()
                        .filter(|(_, held)| held.contains(&key))
                        .map(|(node, _)| node.clone())
                        .collect(),
                    readings: readings.remove(&key).unwrap_or_default(),
                    provider: account.provider,
                    account: account.account.to_string(),
                    kind: account.kind,
                }
            })
            .collect();
        Ok(FleetReply { accounts })
    })
    .await;
    match answered {
        Ok(Ok(reply)) => Json(reply).into_response(),
        Ok(Err(failure)) => failure.into_response(),
        Err(error) => unreadable(&error),
    }
}

fn refused(status: StatusCode, error: &str, kind: &str) -> Response {
    (status, Json(json!({ "error": error, "kind": kind }))).into_response()
}

fn unreadable(error: &dyn std::fmt::Display) -> Response {
    tracing::error!(%error, "could not read the hub's accounts");
    refused(
        StatusCode::INTERNAL_SERVER_ERROR,
        UNREADABLE,
        UNREADABLE_KIND,
    )
}

/// Why a request got no list.
pub(super) enum Failure {
    NoNode,
    Stale,
    UnknownAccount,
    Unreadable(String),
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        match self {
            Self::NoNode => refused(StatusCode::NOT_FOUND, NO_NODE, NO_NODE_KIND),
            Self::Stale => refused(StatusCode::PRECONDITION_FAILED, STALE, STALE_KIND),
            Self::UnknownAccount => refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                UNKNOWN_ACCOUNT,
                UNKNOWN_ACCOUNT_KIND,
            ),
            Self::Unreadable(error) => unreadable(&error),
        }
    }
}

impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        Self::Unreadable(error.to_string())
    }
}

impl From<LinkError> for Failure {
    fn from(error: LinkError) -> Self {
        Self::Unreadable(error.to_string())
    }
}

impl From<caudra_providers::AgentError> for Failure {
    fn from(error: caudra_providers::AgentError) -> Self {
        Self::Unreadable(error.to_string())
    }
}

/// `GET /api/nodes/{id}/hub-accounts`.
async fn read(State(state): State<Arc<AppState>>, UrlPath(id): UrlPath<String>) -> Response {
    let links = match super::api::links(&state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    answer(blocking(move || listing(&links, &id)).await)
}

/// `PUT /api/nodes/{id}/hub-accounts` with `If-Match`: replaces the
/// accounts node `id` may use. Each link of the node hears of it at once,
/// and an account it lost takes its lease with it.
async fn replace(
    State(state): State<Arc<AppState>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let links = match super::api::links(&state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    let Some(expected) = headers
        .get(IF_MATCH)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().trim_matches(QUOTE).to_owned())
    else {
        return refused(
            StatusCode::PRECONDITION_REQUIRED,
            REVISION_REQUIRED,
            REVISION_REQUIRED_KIND,
        );
    };
    let Ok(expected) = expected.parse::<u64>() else {
        return Failure::Stale.into_response();
    };
    let Ok(Replace { assigned }) = serde_json::from_slice::<Replace>(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND);
    };
    answer(
        blocking(move || {
            known_node(&links, &id)?;
            let stored = vault(&links.store)?;
            if !assigned.iter().all(|wanted| {
                stored.iter().any(|account| {
                    account.provider == wanted.provider && account.account == wanted.account
                })
            }) {
                return Err(Failure::UnknownAccount);
            }
            let count = assigned.len();
            links
                .hub_accounts
                .replace(&id, expected, assigned)?
                .ok_or(Failure::Stale)?;
            tracing::info!(node = %id, accounts = count, "changed which hub accounts a node may use");
            listing(&links, &id)
        })
        .await,
    )
}

fn answer(answered: Result<Result<HubAccountsReply, Failure>, LinkError>) -> Response {
    match answered {
        Ok(Ok(reply)) => {
            let etag = HeaderValue::from_str(&format!("{QUOTE}{}{QUOTE}", reply.revision)).ok();
            let mut response = Json(reply).into_response();
            if let Some(etag) = etag {
                response.headers_mut().insert(ETAG, etag);
            }
            response
        }
        Ok(Err(failure)) => failure.into_response(),
        Err(error) => unreadable(&error),
    }
}

fn known_node(links: &LinkHub, id: &str) -> Result<(), Failure> {
    links
        .pairing
        .registry
        .list()?
        .iter()
        .any(|node| node.id == id && node.revoked_at.is_none())
        .then_some(())
        .ok_or(Failure::NoNode)
}

fn listing(links: &LinkHub, id: &str) -> Result<HubAccountsReply, Failure> {
    known_node(links, id)?;
    let (revision, assigned) = links.hub_accounts.assigned(id)?;
    let shared = links.hub_accounts.shared(id)?;
    let stored = vault(&links.store)?;
    let readings = links.hub_accounts.readings();
    let usage = |key: &Assignment| {
        readings
            .get(key)
            .and_then(|readings| readings.iter().find(|reading| reading.node == id))
            .cloned()
    };
    let mut accounts: Vec<ListedAccount> = stored
        .iter()
        .map(|account| listed(account, &assigned, &shared, usage))
        .collect();
    accounts.extend(
        assigned
            .iter()
            .filter(|held| {
                !stored.iter().any(|account| {
                    account.provider == held.provider && account.account == held.account
                })
            })
            .map(|held| ListedAccount {
                provider: held.provider.clone(),
                account: held.account.to_string(),
                kind: HubAccountKind::ApiKey,
                assigned: true,
                shared_with: shared.get(held).copied().unwrap_or_default(),
                usage: usage(held),
            }),
    );
    let warning = accounts
        .iter()
        .any(|account| {
            account.assigned
                && account.shared_with > 0
                && account.kind == HubAccountKind::Subscription
                && account.provider == SHARED_WARNING_PROVIDER
        })
        .then(|| LoginRequest::Subscription(Subscription::Anthropic).notice())
        .flatten()
        .map(str::to_owned);
    Ok(HubAccountsReply {
        revision: revision.to_string(),
        accounts,
        warning,
    })
}

fn listed(
    account: &VaultAccount,
    assigned: &[Assignment],
    shared: &BTreeMap<Assignment, usize>,
    usage: impl Fn(&Assignment) -> Option<NodeReading>,
) -> ListedAccount {
    let key = Assignment {
        provider: account.provider.clone(),
        account: account.account.clone(),
    };
    ListedAccount {
        provider: account.provider.clone(),
        account: account.account.to_string(),
        kind: account.kind,
        assigned: assigned.contains(&key),
        shared_with: shared.get(&key).copied().unwrap_or_default(),
        usage: usage(&key),
    }
}
