//! `serve/hub-accounts.json`: which of the hub's stored accounts each node
//! it manages may use. It names accounts and never holds a secret: the
//! credentials stay in the hub's account store, and a node only ever holds
//! a lease in memory. `GET` and `PUT /api/nodes/{id}/hub-accounts` read and
//! replace one node's list, against the revision it was read at.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Display;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use caudra_config::providers::{ProvidersConfig, ProvidersFileError};
use caudra_link::LinkError;
use caudra_link::control::{
    HubAccount, HubAccountKind as WireKind, HubProvider, LeaseGrant, LeaseOutcome, LeasedSecret,
    MAX_CONTROL_MESSAGE, MAX_HUB_PROVIDERS, Message, QuotaWindowReading, RefusedProvider,
};
use caudra_link::identity::{Encoded, Locator};
use caudra_providers::accounts::hub::{
    HubAccountKind, Lease, VaultAccount, lend as lend_from_vault, stored_leasable, vault,
};
use caudra_providers::accounts::login_flow::{LoginRequest, Subscription};
use caudra_providers::copilot_auth::CopilotIdentity;
use caudra_storage::accounts::AccountName;
use caudra_storage::auth::now_millis;
use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::watch;
use tokio::task;

use super::hub_providers::{self, Exports, HUB_PROVIDERS_PATH};
use super::lease_work::Lent;
use super::vault_quota::HubReading;
use super::{LinkHub, blocking};
use crate::auth::Principal;
use crate::precondition::{STALE_KIND, if_match_counter, refused, with_etag};
use crate::routes::AppState;

pub(crate) const HUB_ACCOUNTS_PATH: &str = "/api/nodes/{id}/hub-accounts";
pub(crate) const FLEET_ACCOUNTS_PATH: &str = "/api/hub-accounts";
pub(crate) const FLEET_REFRESH_PATH: &str = "/api/hub-accounts/refresh";
/// The first version of the file.
pub(crate) const HUB_ACCOUNTS_VERSION: u32 = 1;
const HUB_ACCOUNTS_FILE: &str = "hub-accounts.json";
const HUB_ACCOUNTS_FILE_NAME: &str = "serve/hub-accounts.json";
const HUB_ACCOUNTS_LIMIT: usize = 1024 * 1024;
/// The provider whose consumer subscription a hub warns about sharing.
const SHARED_WARNING_PROVIDER: &str = "anthropic";
const WARNING_SEPARATOR: &str = "\n\n";
const COPILOT_SHARED_WARNING: &str = "This Copilot account is lent to more than one node, so every one of them uses the same GitHub Copilot subscription. GitHub may count that as account sharing.";
const NO_NODE: &str = "No node with this id is paired with this server";
const NO_NODE_KIND: &str = "unknown_node";
const REVISION_REQUIRED: &str = "Send the ETag the list was read with in If-Match";
const STALE: &str = "The node's hub accounts changed since they were read. Read them again";
const INVALID_BODY: &str = "Send {\"assigned\": [{\"provider\": ..., \"account\": ...}]}";
const INVALID_BODY_KIND: &str = "invalid_body";
const UNKNOWN_ACCOUNT: &str = "The hub stores no account by that name";
const UNKNOWN_ACCOUNT_KIND: &str = "unknown_account";
const UNREADABLE: &str = "The hub could not read its accounts; see the server's log";
const UNREADABLE_KIND: &str = "unreadable";
const NOT_MANAGING: &str = "This hub does not manage the node, so it lends it no accounts";
const NOT_MANAGING_KIND: &str = "not_managing";
const NOT_LEASABLE: &str = "This server lends a Copilot account only when its own GitHub sign-in got the token. Sign in to GitHub again on this server to lend this one";
const NOT_LEASABLE_KIND: &str = "not_leasable";
const NOT_EXPORTABLE: &str = "This server keeps this custom provider's definition to itself, as its name, base URL, or models read a variable or a file, or its base URL is not one a node takes. Change it in providers.toml to lend its accounts";
/// What [`unlendable`] says of a Copilot token the hub's own GitHub
/// sign-in did not get.
const UNLENDABLE_TOKEN: &str = "token_origin";
const TOO_MANY: &str = "The list must fit in one link message. Assign fewer accounts";
const TOO_MANY_KIND: &str = "too_many_accounts";
const LIMIT_FIELD: &str = "limit_bytes";
pub(crate) const LEASE_NOT_ASSIGNED: &str = "not_assigned";
pub(crate) const LEASE_NOT_MANAGING: &str = "not_managing";
pub(crate) const LEASE_NOT_LEASABLE: &str = "not_leasable";
pub(crate) const LEASE_SIGNED_OUT: &str = "signed_out";
pub(crate) const LEASE_FAILED: &str = "failed";
/// The hub works on as many lease requests as it takes now: ask again.
pub(crate) const LEASE_BUSY: &str = "busy";
/// A tenure, each as long as any other, which measures a list's message.
const MEASURED_TENURE: Locator = Encoded([0; 16]);

/// One account a node may use, by the hub's provider and account name.
/// `keyless` names a custom provider's definition alone, which lends no
/// credential, so a key stored under the same name later never takes its
/// place.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct Assignment {
    pub provider: String,
    pub account: AccountName,
    #[serde(default, skip_serializing_if = "is_false")]
    pub keyless: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

impl Assignment {
    /// What assigning `account` names.
    pub(crate) fn of(account: &VaultAccount) -> Self {
        Self {
            provider: account.provider.clone(),
            account: account.account.clone(),
            keyless: account.kind == HubAccountKind::Keyless,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    revision: u64,
    nodes: BTreeMap<String, Given>,
}

/// The accounts a node was given while it let this hub manage it in the
/// tenure `tenure`, which hold only while that tenure lasts.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Given {
    tenure: Locator,
    assigned: Vec<Assignment>,
}

/// The tenure in which each node lets this hub manage it, by node id.
pub(super) type Tenures = BTreeMap<String, Locator>;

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
    /// Moves each time a node's accounts change or are taken off it, so a
    /// lease authorized before the change is checked again before it goes.
    generations: Mutex<HashMap<String, u64>>,
    /// The hub's custom providers each node last refused.
    refusals: Mutex<HashMap<String, Vec<RefusedProvider>>>,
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
            generations: Mutex::default(),
            refusals: Mutex::default(),
        })
    }

    /// Keeps which of the hub's custom providers node `id` refused last,
    /// in memory only.
    pub(crate) fn note_refused(&self, id: &str, mut refused: Vec<RefusedProvider>) {
        refused.truncate(MAX_HUB_PROVIDERS);
        let mut refusals = self.refusals.lock().unwrap_or_else(PoisonError::into_inner);
        if refused.is_empty() {
            refusals.remove(id);
        } else {
            refusals.insert(id.to_owned(), refused);
        }
    }

    fn refused(&self, id: &str) -> Vec<RefusedProvider> {
        self.refusals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned()
            .unwrap_or_default()
    }

    /// Where node `id`'s accounts stand: moves with each change to them.
    pub(crate) fn generation(&self, id: &str) -> u64 {
        self.generations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .copied()
            .unwrap_or_default()
    }

    fn moved_on(&self, id: &str) {
        *self
            .generations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(id.to_owned())
            .or_default() += 1;
    }

    /// Wakes each link to read the hub's accounts again, as a change to a
    /// stored key does.
    #[cfg(test)]
    pub(crate) fn vault_changed(&self) {
        self.changed.send_modify(|_| {});
    }

    pub(crate) fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// Whether node `id` may be lent `provider`'s `account` in `tenure`,
    /// which no keyless assignment allows.
    pub(crate) fn allows(&self, id: &str, tenure: &Locator, provider: &str, account: &str) -> bool {
        self.assigned(id, Some(tenure)).is_ok_and(|(_, assigned)| {
            assigned.iter().any(|held| {
                !held.keyless && held.provider == provider && held.account.as_str() == account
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

    /// The store's revision and node `id`'s accounts, those it was given in
    /// `tenure` only, none without one.
    pub(crate) fn assigned(
        &self,
        id: &str,
        tenure: Option<&Locator>,
    ) -> Result<(u64, Vec<Assignment>), StoreError> {
        let stored = self.read()?;
        let assigned = stored
            .nodes
            .get(id)
            .filter(|given| Some(&given.tenure) == tenure)
            .map(|given| given.assigned.clone())
            .unwrap_or_default();
        Ok((stored.revision, assigned))
    }

    /// Each node's accounts, of those given in the tenure `tenures` names.
    fn current(&self, tenures: &Tenures) -> Result<BTreeMap<String, Vec<Assignment>>, StoreError> {
        Ok(self
            .read()?
            .nodes
            .into_iter()
            .filter(|(node, given)| tenures.get(node) == Some(&given.tenure))
            .map(|(node, given)| (node, given.assigned))
            .collect())
    }

    /// How many nodes besides `id` may use each account now.
    fn shared(
        &self,
        id: &str,
        tenures: &Tenures,
    ) -> Result<BTreeMap<Assignment, usize>, StoreError> {
        let mut shared = BTreeMap::new();
        for assignment in self
            .current(tenures)?
            .into_iter()
            .filter(|(node, _)| node != id)
            .flat_map(|(_, assigned)| assigned)
        {
            *shared.entry(assignment).or_default() += 1;
        }
        Ok(shared)
    }

    /// Replaces node `id`'s accounts with `assigned`, given in `tenure`,
    /// when the store is still at `expected`, answering the new revision,
    /// `None` when it moved on. No accounts need no tenure.
    pub(crate) fn replace(
        &self,
        id: &str,
        expected: u64,
        tenure: Option<&Locator>,
        mut assigned: Vec<Assignment>,
    ) -> Result<Option<u64>, StoreError> {
        assigned.sort();
        assigned.dedup();
        let saved = self.update(|stored| {
            if stored.revision != expected {
                return None;
            }
            match tenure.filter(|_| !assigned.is_empty()) {
                Some(tenure) => {
                    stored.nodes.insert(
                        id.to_owned(),
                        Given {
                            tenure: tenure.clone(),
                            assigned: assigned.clone(),
                        },
                    );
                }
                None => {
                    stored.nodes.remove(id);
                }
            }
            Some(())
        })?;
        if saved.is_some() {
            self.moved_on(id);
            self.readings
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|(node, held), _| node != id || assigned.contains(held));
        }
        Ok(saved)
    }

    /// Takes every account off node `id`, as a revoke does.
    pub(crate) fn forget(&self, id: &str) -> Result<(), StoreError> {
        self.forget_unless(id, None)
    }

    /// Takes every account off node `id` unless it was given them in
    /// `tenure`, as the end of this hub's management or a hand-over and
    /// back does.
    pub(crate) fn forget_unless(
        &self,
        id: &str,
        tenure: Option<&Locator>,
    ) -> Result<(), StoreError> {
        let stale = |stored: &Stored| {
            stored
                .nodes
                .get(id)
                .is_some_and(|given| Some(&given.tenure) != tenure)
        };
        if tenure.is_some() && !stale(&self.read()?) {
            return Ok(());
        }
        self.moved_on(id);
        self.readings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(node, _), _| node != id);
        self.update(|stored| stale(stored).then(|| drop(stored.nodes.remove(id))))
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

/// What the hub lends node `id`: the accounts it may use that the hub
/// still stores and may lend, with how each signs in, and a digest of each
/// key, which moves when the key is replaced, in the tenure of this hub's
/// management of the node.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Lending {
    pub tenure: Option<Locator>,
    pub accounts: Vec<HubAccount>,
    pub keys: BTreeMap<(String, String), String>,
    /// The hub's own custom providers `accounts` belong to.
    pub providers: Vec<HubProvider>,
}

/// What node `id` may use now, as its links tell it: nothing while this
/// hub does not manage it.
pub(super) fn lent_to(links: &LinkHub, id: &str) -> Result<Lending, Failure> {
    let Some(tenure) = managed_in(links, id)? else {
        return Ok(Lending::default());
    };
    let (_, assigned) = links.hub_accounts.assigned(id, Some(&tenure))?;
    let stored = vault(&links.store)?;
    let exports = Exports::read()?;
    let mut lending = Lending {
        tenure: Some(tenure),
        ..Lending::default()
    };
    for held in assigned {
        let Some(account) = stored.iter().find(|account| {
            unlendable(account, &exports).is_none() && Assignment::of(account) == held
        }) else {
            continue;
        };
        if let Some(digest) = &account.key_digest {
            lending.keys.insert(
                (held.provider.clone(), held.account.to_string()),
                digest.clone(),
            );
        }
        lending.accounts.push(HubAccount {
            provider: held.provider,
            account: held.account.to_string(),
            kind: wire_kind(account.kind),
        });
    }
    lending.providers = definitions(&lending.accounts, &exports);
    Ok(lending)
}

/// Why the hub may not lend `account`: a Copilot token its own GitHub
/// sign-in did not get, or a custom provider whose definition may not
/// leave the hub. `None` when it may.
fn unlendable(account: &VaultAccount, exports: &Exports) -> Option<&'static str> {
    if account.leasable {
        exports.refusal(&account.provider)
    } else {
        Some(UNLENDABLE_TOKEN)
    }
}

fn wire_kind(kind: HubAccountKind) -> WireKind {
    match kind {
        HubAccountKind::Subscription => WireKind::Subscription,
        HubAccountKind::ApiKey => WireKind::ApiKey,
        HubAccountKind::Keyless => WireKind::Keyless,
    }
}

/// The definition of each of the hub's own custom providers that one of
/// `accounts` belongs to, which a node needs to use it.
fn definitions(accounts: &[HubAccount], exports: &Exports) -> Vec<HubProvider> {
    let slugs: BTreeSet<&str> = accounts
        .iter()
        .map(|account| account.provider.as_str())
        .collect();
    slugs
        .into_iter()
        .filter_map(|slug| exports.definition(slug).cloned())
        .collect()
}

/// The tenure in which each paired node lets this hub manage it, as it
/// last told.
fn tenures(links: &LinkHub) -> Result<Tenures, LinkError> {
    Ok(links
        .pairing
        .registry
        .list()?
        .into_iter()
        .filter_map(|node| Some((node.id.clone(), node.managed_in()?.clone())))
        .collect())
}

/// The tenure in which node `id` lets this hub manage it, as it last told,
/// `None` while it does not or once it was revoked.
pub(super) fn managed_in(links: &LinkHub, id: &str) -> Result<Option<Locator>, LinkError> {
    Ok(tenures(links)?.remove(id))
}

/// Whether node `id`'s list of `assigned` fits in one control message, with
/// each account told as the kind that takes the most room, so a change of
/// kind never pushes it over.
pub(super) fn fits(assigned: &[Assignment], exports: &Exports) -> bool {
    let accounts: Vec<HubAccount> = assigned
        .iter()
        .map(|held| HubAccount {
            provider: held.provider.clone(),
            account: held.account.to_string(),
            kind: WireKind::Subscription,
        })
        .collect();
    let providers = definitions(&accounts, exports);
    providers.len() <= MAX_HUB_PROVIDERS
        && Message::HubAccounts {
            tenure: Some(MEASURED_TENURE),
            accounts,
            providers,
        }
        .encode()
        .is_ok()
}

/// The name of an account node `id` may be lent now, with the tenure of
/// this hub's management it is lent in, or the code that refuses it.
fn may_lend(
    links: &LinkHub,
    id: &str,
    provider: &str,
    account: &str,
) -> Result<(AccountName, Locator), &'static str> {
    let Some(tenure) = managed_in(links, id).ok().flatten() else {
        return Err(LEASE_NOT_MANAGING);
    };
    let name = match AccountName::new(account) {
        Ok(name) if links.hub_accounts.allows(id, &tenure, provider, account) => name,
        _ => return Err(LEASE_NOT_ASSIGNED),
    };
    let exported = Exports::read().map(|exports| exports.refusal(provider).is_none());
    match (stored_leasable(&links.store, provider, &name), exported) {
        (Ok(true), Ok(true)) => Ok((name, tenure)),
        (Ok(false), _) | (_, Ok(false)) => Err(LEASE_NOT_LEASABLE),
        (Err(_), _) | (_, Err(_)) => Err(LEASE_FAILED),
    }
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
    let generation = links.hub_accounts.generation(id);
    let (name, tenure) = match may_lend(links, id, provider, account) {
        Ok(lendable) => lendable,
        Err(code) => {
            tracing::warn!(node = %id, %provider, %account, code, "refused a lease");
            return refused(code);
        }
    };
    let rejected = rejected.map(LeasedSecret::expose);
    let lent = links
        .lease_work
        .lend(provider, name.as_str(), rejected, || match lend_from_vault(
            &links.store,
            provider,
            &name,
            rejected,
        ) {
            Ok(Some(lease)) => Lent::Lease(lease),
            Ok(None) => Lent::SignedOut,
            Err(error) => {
                tracing::warn!(
                    %provider,
                    %account,
                    kind = error.kind(),
                    status = error.status(),
                    "could not lend a hub account"
                );
                Lent::Failed
            }
        });
    if links.hub_accounts.generation(id) != generation {
        let code = match may_lend(links, id, provider, account) {
            Ok((_, still)) if still == tenure => None,
            Ok(_) => Some(LEASE_NOT_MANAGING),
            Err(code) => Some(code),
        };
        if let Some(code) = code {
            tracing::info!(node = %id, %provider, %account, code, "withheld a lease the node lost while it was made");
            return refused(code);
        }
    }
    match lent {
        Lent::Lease(Lease::Access(tokens)) => LeaseOutcome::Granted {
            grant: LeaseGrant::Access {
                access: LeasedSecret::new(tokens.access),
                expires_ms: tokens.expires,
                account_id: tokens.account_id,
            },
            tenure,
        },
        Lent::Lease(Lease::ApiKey { key, host }) => LeaseOutcome::Granted {
            grant: LeaseGrant::ApiKey {
                key: LeasedSecret::new(key),
                host,
            },
            tenure,
        },
        Lent::SignedOut => refused(LEASE_SIGNED_OUT),
        Lent::Failed => refused(LEASE_FAILED),
    }
}

/// One of the hub's accounts, as a node's page lists it.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize, PartialEq))]
pub(crate) struct ListedAccount {
    pub provider: String,
    pub account: String,
    pub kind: HubAccountKind,
    /// Whether the hub may lend it at all: a Copilot account only once
    /// Caudra's own GitHub sign-in got its token, and a custom provider's
    /// only while its definition may leave the hub.
    pub leasable: bool,
    /// Why the hub may not lend it, when it may not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unlendable: Option<String>,
    /// The node may use it.
    pub assigned: bool,
    /// How many other nodes may use it.
    pub shared_with: usize,
    /// What this node last read of its quota.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<NodeReading>,
    #[serde(flatten)]
    pub thresholds: Thresholds,
    /// Where a custom provider of the hub's sends its requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct HubAccountsReply {
    pub revision: String,
    /// Whether this hub manages the node, without which it lends it nothing.
    pub managed: bool,
    /// Every account the hub stores, and accounts the node was given that
    /// the hub no longer stores, which it cannot lease.
    pub accounts: Vec<ListedAccount>,
    /// What the user must know before a consumer subscription signs in on
    /// more than one machine, while one of the node's does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// The hub's custom providers the node last refused, with why.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<RefusedProvider>,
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
        .route(FLEET_REFRESH_PATH, post(refresh_fleet))
        .route(HUB_PROVIDERS_PATH, post(hub_providers::add))
}

/// The share of quota left below which the hub's switching prefers another
/// account of the provider, and below which it leaves one.
#[derive(Debug, Clone, Copy, Serialize)]
#[cfg_attr(test, derive(Deserialize, PartialEq))]
pub(crate) struct Thresholds {
    pub switch_below: u8,
    pub prefer_below: u8,
}

fn thresholds(config: &ProvidersConfig, provider: &str) -> Thresholds {
    let switching = config
        .get(provider)
        .and_then(|definition| definition.switching.clone())
        .unwrap_or_default();
    Thresholds {
        switch_below: switching.switch_below,
        prefer_below: switching.prefer_below,
    }
}

/// One of the hub's accounts across the fleet: the nodes that may use it,
/// and each one's latest quota reading, never added together.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct FleetAccount {
    pub provider: String,
    pub account: String,
    pub kind: HubAccountKind,
    pub leasable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unlendable: Option<String>,
    pub nodes: Vec<String>,
    pub readings: Vec<NodeReading>,
    /// What the hub itself last read of a subscription's quota.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hub_reading: Option<HubReading>,
    #[serde(flatten)]
    pub thresholds: Thresholds,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct FleetReply {
    pub accounts: Vec<FleetAccount>,
    /// The hub is reading its subscriptions' quota, from before it lists
    /// them until the last provider answers.
    pub refreshing: bool,
}

/// `GET /api/hub-accounts`: every account the hub stores, which nodes may
/// use it, what each of them last read of its quota, and what the hub read
/// of a subscription's itself.
async fn fleet(State(state): State<Arc<AppState>>) -> Response {
    let links = match super::api::links(&state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    let quota = Arc::clone(&state.vault_quota);
    let answered = blocking(move || -> Result<FleetReply, Failure> {
        let mut readings = links.hub_accounts.readings();
        let assigned = links.hub_accounts.current(&tenures(&links)?)?;
        let config = ProvidersConfig::load();
        let exports = Exports::read()?;
        let now_ms = now_millis();
        let accounts = vault(&links.store)?
            .into_iter()
            .map(|account| {
                let key = Assignment::of(&account);
                let unlendable = unlendable(&account, &exports);
                FleetAccount {
                    nodes: assigned
                        .iter()
                        .filter(|(_, held)| held.contains(&key))
                        .map(|(node, _)| node.clone())
                        .collect(),
                    readings: readings.remove(&key).unwrap_or_default(),
                    hub_reading: (account.kind == HubAccountKind::Subscription)
                        .then(|| quota.reading(&key, now_ms)),
                    thresholds: thresholds(&config, &account.provider),
                    base_url: base_url(&exports, &account.provider),
                    leasable: unlendable.is_none(),
                    unlendable: unlendable.map(str::to_owned),
                    provider: account.provider,
                    account: account.account.to_string(),
                    kind: account.kind,
                }
            })
            .collect();
        Ok(FleetReply {
            accounts,
            refreshing: quota.refreshing(),
        })
    })
    .await;
    match answered {
        Ok(Ok(reply)) => Json(reply).into_response(),
        Ok(Err(failure)) => failure.into_response(),
        Err(error) => unreadable(&error),
    }
}

/// `POST /api/hub-accounts/refresh`: asks the provider of every
/// subscription the hub stores for its quota, and answers before they do.
/// A request while a refresh runs joins it.
async fn refresh_fleet(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
) -> Response {
    let links = match super::api::links(&state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    let Some(refresh) = state.vault_quota.claim() else {
        return StatusCode::ACCEPTED.into_response();
    };
    let store = links.store.clone();
    let subscriptions = match blocking(move || vault(&links.store)).await {
        Ok(Ok(stored)) => stored
            .into_iter()
            .filter(|account| account.kind == HubAccountKind::Subscription)
            .map(|account| Assignment::of(&account))
            .collect::<Vec<_>>(),
        Ok(Err(error)) => return Failure::from(error).into_response(),
        Err(error) => return unreadable(&error),
    };
    tracing::info!(
        acting = ?principal.acting(),
        accounts = subscriptions.len(),
        "asked for the hub's own quota readings"
    );
    task::spawn_blocking(move || refresh.run(&store, subscriptions));
    StatusCode::ACCEPTED.into_response()
}

fn unreadable(error: &dyn Display) -> Response {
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
    NotManaging,
    /// Why, as [`unlendable`] says it.
    NotLeasable(&'static str),
    TooMany,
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
            Self::NotManaging => refused(StatusCode::CONFLICT, NOT_MANAGING, NOT_MANAGING_KIND),
            Self::NotLeasable(reason) => refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                if reason == UNLENDABLE_TOKEN {
                    NOT_LEASABLE
                } else {
                    NOT_EXPORTABLE
                },
                NOT_LEASABLE_KIND,
            ),
            Self::TooMany => (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({
                    "error": TOO_MANY,
                    "kind": TOO_MANY_KIND,
                    LIMIT_FIELD: MAX_CONTROL_MESSAGE,
                })),
            )
                .into_response(),
            Self::Unreadable(error) => unreadable(&error),
        }
    }
}

impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        Self::Unreadable(error.to_string())
    }
}

impl From<ProvidersFileError> for Failure {
    fn from(error: ProvidersFileError) -> Self {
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
    Extension(principal): Extension<Principal>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let links = match super::api::links(&state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    let expected = match if_match_counter(&headers) {
        Ok(expected) => expected,
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let Ok(Replace { assigned }) = serde_json::from_slice::<Replace>(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND);
    };
    answer(
        blocking(move || {
            known_node(&links, &id)?;
            let tenure = managed_in(&links, &id)?;
            if !assigned.is_empty() && tenure.is_none() {
                return Err(Failure::NotManaging);
            }
            let stored = vault(&links.store)?;
            let exports = Exports::read()?;
            for wanted in &assigned {
                let account = stored
                    .iter()
                    .find(|account| Assignment::of(account) == *wanted)
                    .ok_or(Failure::UnknownAccount)?;
                if let Some(reason) = unlendable(account, &exports) {
                    return Err(Failure::NotLeasable(reason));
                }
            }
            if !fits(&assigned, &exports) {
                return Err(Failure::TooMany);
            }
            let count = assigned.len();
            links
                .hub_accounts
                .replace(&id, expected, tenure.as_ref(), assigned)?
                .ok_or(Failure::Stale)?;
            tracing::info!(
                acting = ?principal.acting(),
                node = %id,
                accounts = count,
                "changed which hub accounts a node may use"
            );
            listing(&links, &id)
        })
        .await,
    )
}

fn answer(answered: Result<Result<HubAccountsReply, Failure>, LinkError>) -> Response {
    match answered {
        Ok(Ok(reply)) => with_etag(&reply.revision.clone(), Json(reply)),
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
    let tenures = tenures(links)?;
    let (revision, assigned) = links.hub_accounts.assigned(id, tenures.get(id))?;
    let shared = links.hub_accounts.shared(id, &tenures)?;
    let stored = vault(&links.store)?;
    let readings = links.hub_accounts.readings();
    let config = ProvidersConfig::load();
    let exports = Exports::read()?;
    let usage = |key: &Assignment| {
        readings
            .get(key)
            .and_then(|readings| readings.iter().find(|reading| reading.node == id))
            .cloned()
    };
    let mut accounts: Vec<ListedAccount> = stored
        .iter()
        .map(|account| listed(account, &assigned, &shared, usage, &config, &exports))
        .collect();
    accounts.extend(
        assigned
            .iter()
            .filter(|held| {
                !stored
                    .iter()
                    .any(|account| Assignment::of(account) == **held)
            })
            .map(|held| ListedAccount {
                provider: held.provider.clone(),
                account: held.account.to_string(),
                kind: if held.keyless {
                    HubAccountKind::Keyless
                } else {
                    HubAccountKind::ApiKey
                },
                leasable: true,
                unlendable: None,
                assigned: true,
                shared_with: shared.get(held).copied().unwrap_or_default(),
                usage: usage(held),
                thresholds: thresholds(&config, &held.provider),
                base_url: base_url(&exports, &held.provider),
            }),
    );
    let shared_subscription = |shared: fn(&str) -> bool| {
        accounts.iter().any(|account| {
            account.assigned
                && account.shared_with > 0
                && account.kind == HubAccountKind::Subscription
                && shared(&account.provider)
        })
    };
    let warnings: Vec<&str> = [
        shared_subscription(|provider| provider == SHARED_WARNING_PROVIDER)
            .then(|| LoginRequest::Subscription(Subscription::Anthropic).notice())
            .flatten(),
        shared_subscription(|provider| CopilotIdentity::from_slug(provider).is_some())
            .then_some(COPILOT_SHARED_WARNING),
    ]
    .into_iter()
    .flatten()
    .collect();
    let warning = (!warnings.is_empty()).then(|| warnings.join(WARNING_SEPARATOR));
    Ok(HubAccountsReply {
        revision: revision.to_string(),
        managed: tenures.contains_key(id),
        accounts,
        warning,
        refused: links.hub_accounts.refused(id),
    })
}

fn listed(
    account: &VaultAccount,
    assigned: &[Assignment],
    shared: &BTreeMap<Assignment, usize>,
    usage: impl Fn(&Assignment) -> Option<NodeReading>,
    config: &ProvidersConfig,
    exports: &Exports,
) -> ListedAccount {
    let key = Assignment::of(account);
    let unlendable = unlendable(account, exports);
    ListedAccount {
        provider: account.provider.clone(),
        account: account.account.to_string(),
        kind: account.kind,
        leasable: unlendable.is_none(),
        unlendable: unlendable.map(str::to_owned),
        assigned: assigned.contains(&key),
        shared_with: shared.get(&key).copied().unwrap_or_default(),
        usage: usage(&key),
        thresholds: thresholds(config, &account.provider),
        base_url: base_url(exports, &account.provider),
    }
}

/// Where requests to `provider` go when it is one of the hub's own custom
/// providers whose definition may leave the hub.
fn base_url(exports: &Exports, provider: &str) -> Option<String> {
    exports
        .definition(provider)
        .map(|defined| defined.base_url.clone())
}
