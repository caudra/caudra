//! `serve/hub-provider-accounts.json`: which of the hub's stored provider accounts each node
//! it manages may use. It names provider accounts and never holds a secret: the
//! credentials stay in the hub's provider account store, and a node only ever holds
//! a lease in memory. `GET` and `PUT /api/nodes/{id}/hub-provider-accounts` read and
//! replace one node's list, against the revision it was read at. The same
//! file names the hub's model endpoints each node may use, which
//! [`super::hub_endpoints`] serves.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Error;
use std::fmt::Display;
use std::fs;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use caudra_agent::mcp::file::McpFileError;
use caudra_agent::named_endpoints::{EndpointLending, install_endpoint_lending};
use caudra_config::named_endpoint::ModelClass as EndpointClass;
use caudra_config::providers::{
    ProvidersConfig, ProvidersFile, ProvidersFileError, QuotaWindowName,
};
use caudra_link::LinkError;
use caudra_link::control::{
    HubEndpoint, HubMcpServer, HubProvider, HubProviderAccount, HubProviderAccountKind as WireKind,
    HubVariable, LeaseGrant, LeaseOutcome, LeasedSecret, MAX_CONTROL_MESSAGE, MAX_HUB_ENDPOINTS,
    MAX_HUB_MCP_SERVERS, MAX_HUB_PROVIDERS, MAX_HUB_VARIABLES, Message, ModelClass,
    QuotaWindowReading, RefusedEndpoint, RefusedMcpServer, RefusedProvider, RefusedVariable,
};
use caudra_link::identity::{Encoded, Locator, random_id};
use caudra_providers::copilot_auth::CopilotIdentity;
use caudra_providers::provider::provider_display_name;
use caudra_providers::provider_accounts::hub::{
    HubProviderAccountKind, Lease, VaultProviderAccount, lend as lend_from_vault, stored_leasable,
    vault,
};
use caudra_providers::provider_accounts::login_flow::{LoginRequest, Subscription};
use caudra_providers::provider_accounts::{RenameFollower, install_rename_follower};
use caudra_storage::active_endpoint::share_endpoints;
use caudra_storage::auth::now_millis;
use caudra_storage::id::{Node, canonical_id};
use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use caudra_storage::provider_accounts::{ProviderAccountName, share_provider_account_edits};
use caudra_storage::{StateClass, StateDir};
use futures_util::{StreamExt, stream};
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio::task;

use super::hub_endpoints::{self, EndpointAssignment, EndpointExports};
use super::hub_leases::{LEASE_TERM, wire_class};
use super::hub_mcp::{McpExports, McpHeld};
use super::hub_providers::{self, Exports, HUB_PROVIDERS_PATH};
use super::lease_work::Lent;
use super::lent_env::LentEnvError;
use super::library_store::LibraryStoreError;
use super::vault_quota::HubReading;
use super::{LinkHub, blocking};
use crate::auth::Principal;
use crate::instance::SERVE_DIRECTORY;
use crate::manage::provider_accounts::PROVIDER_ACCOUNTS_REFRESH_PATH;
use crate::node::{Caller, SELF_NODE};
use crate::precondition::{STALE_KIND, if_match_counter, refused, with_etag};
use crate::routes::{AppState, post_to_node};

pub(crate) const HUB_PROVIDER_ACCOUNTS_PATH: &str = "/api/nodes/{id}/hub-provider-accounts";
pub(crate) const FLEET_PROVIDER_ACCOUNTS_PATH: &str = "/api/hub-provider-accounts";
pub(crate) const FLEET_REFRESH_PATH: &str = "/api/hub-provider-accounts/refresh";
/// The version of the file: 2 adds each node's lent shell variables, which
/// a file of version 1 holds none of. 3 keys nodes by `node_` ids, which an
/// older build would not match. 4 adds the library entries each node and the
/// hub itself hold, which a file of version 3 holds none of: a file that holds
/// none is still written as 3, so a build before the library reads it. 5
/// adds the origin of each provider a node holds, which a file of version 4
/// holds none of: each gets one when the file is next opened. 6 adds the
/// origin of each model endpoint a node holds, likewise: a file that holds
/// none is still written as 5. 7 adds the hub firewall profiles each node
/// and the hub itself hold: a file that holds none is still written as an
/// older version.
pub(crate) const HUB_PROVIDER_ACCOUNTS_VERSION: u32 = 7;
const PRE_FIREWALL_HUB_PROVIDER_ACCOUNTS_VERSION: u32 = 6;
const PRE_VARIABLES_HUB_PROVIDER_ACCOUNTS_VERSION: u32 = 1;
const PRE_NODE_ID_HUB_PROVIDER_ACCOUNTS_VERSION: u32 = 2;
const PRE_LIBRARY_HUB_PROVIDER_ACCOUNTS_VERSION: u32 = 3;
const PRE_ORIGIN_HUB_PROVIDER_ACCOUNTS_VERSION: u32 = 4;
const PRE_ENDPOINT_ORIGIN_HUB_PROVIDER_ACCOUNTS_VERSION: u32 = 5;
const ORIGIN_DOMAIN: &[u8] = b"caudra hub provider origin\0";
const ENDPOINT_ORIGIN_DOMAIN: &[u8] = b"caudra hub endpoint origin\0";
const HUB_PROVIDER_ACCOUNTS_FILE: &str = "hub-provider-accounts.json";
const HUB_PROVIDER_ACCOUNTS_FILE_NAME: &str = "serve/hub-provider-accounts.json";
/// What development builds called [`HUB_PROVIDER_ACCOUNTS_FILE`] while provider
/// accounts were named credentials.
const RETIRED_HUB_PROVIDER_ACCOUNTS_FILE: &str = "hub-credentials.json";
const HUB_PROVIDER_ACCOUNTS_LIMIT: usize = 1024 * 1024;
/// The provider whose consumer subscription a hub warns about sharing.
const SHARED_WARNING_PROVIDER: &str = "anthropic";
const COPILOT_SHARED_WARNING: &str = "This Copilot account is lent to more than one node, so every one of them uses the same GitHub Copilot subscription. GitHub may count that as account sharing.";
const NO_NODE: &str = "No node with this id is paired with this server";
pub(super) const NO_NODE_KIND: &str = "unknown_node";
const REVISION_REQUIRED: &str = "Send the ETag the list was read with in If-Match";
const STALE: &str =
    "The node's hub provider accounts changed since they were read. Read them again";
const INVALID_BODY: &str = "Send {\"assigned\": [{\"provider\": ..., \"provider_account\": ...}]}";
const INVALID_BODY_KIND: &str = "invalid_body";
const UNKNOWN_PROVIDER_ACCOUNT: &str = "The hub stores no provider account by that name";
pub(super) const UNKNOWN_PROVIDER_ACCOUNT_KIND: &str = "unknown_provider_account";
const UNREADABLE: &str = "The hub could not read its provider accounts; see the server's log";
const UNREADABLE_KIND: &str = "unreadable";
pub(super) const EDIT_UNDER_WAY: &str =
    "an edit of the hub's provider accounts or model endpoints is still under way";
const NOT_MANAGING: &str = "This hub does not manage the node, so it lends it no provider accounts";
pub(super) const NOT_MANAGING_KIND: &str = "not_managing";
const NOT_LEASABLE: &str = "This server lends a Copilot account only when its own GitHub sign-in got the token. Sign in to GitHub again on this server to lend this one";
pub(super) const NOT_LEASABLE_KIND: &str = "not_leasable";
const NOT_EXPORTABLE: &str = "This server keeps this custom provider's definition to itself, as its name, base URL, or models read a variable or a file, or its base URL is not one a node takes. Change it in providers.toml to lend its provider accounts";
/// What [`unlendable`] says of a Copilot token the hub's own GitHub
/// sign-in did not get.
const UNLENDABLE_TOKEN: &str = "token_origin";
const UNKNOWN_ENDPOINT: &str = "The hub has no model endpoint by that name";
pub(super) const UNKNOWN_ENDPOINT_KIND: &str = "unknown_endpoint";
const TOO_MANY: &str = "The list must fit in one link message. Assign fewer provider accounts";
pub(super) const TOO_MANY_KIND: &str = "too_many_provider_accounts";
const LIMIT_FIELD: &str = "limit_bytes";
pub(crate) const LEASE_NOT_ASSIGNED: &str = "not_assigned";
pub(crate) const LEASE_NOT_MANAGING: &str = "not_managing";
pub(crate) const LEASE_NOT_LEASABLE: &str = "not_leasable";
pub(crate) const LEASE_SIGNED_OUT: &str = "signed_out";
pub(crate) const LEASE_FAILED: &str = "failed";
/// The hub works on as many lease requests as it takes now: ask again.
pub(crate) const LEASE_BUSY: &str = "busy";
/// What the hub would lend does not fit in one link message.
pub(crate) const LEASE_TOO_LARGE: &str = "too_large";
/// How long an origin is, in [`MEASURED_ORIGIN`] digits, which [`fits`]
/// measures each provider account and provider with.
const ORIGIN_LENGTH: usize = 64;
const MEASURED_ORIGIN: &str = "0";
/// A tenure, each as long as any other, which measures a list's message.
const MEASURED_TENURE: Locator = Encoded([0; 16]);
/// How many nodes a refresh asks at once to read their quota again.
pub(super) const NODES_AT_ONCE: usize = 4;

/// The store of each hub this process serves, by the serve directory its
/// file is in, newest last.
static SERVED: Mutex<Vec<(PathBuf, Weak<HubProviderAccountsStore>)>> = Mutex::new(Vec::new());

/// One provider account a node may use, by the hub's provider and provider account name.
/// `keyless` names a custom provider's definition alone, which lends no
/// credential, so a key stored under the same name later never takes its
/// place.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct Assignment {
    pub provider: String,
    #[serde(alias = "credential")]
    pub provider_account: ProviderAccountName,
    #[serde(default, skip_serializing_if = "is_false")]
    pub keyless: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

impl Assignment {
    /// What assigning `provider_account` names.
    pub(crate) fn of(provider_account: &VaultProviderAccount) -> Self {
        Self {
            provider: provider_account.provider.clone(),
            provider_account: provider_account.provider_account.clone(),
            keyless: provider_account.kind == HubProviderAccountKind::Keyless,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    revision: u64,
    nodes: BTreeMap<String, Given>,
    /// The ids of the hub library's entries the hub holds itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    hub_library: Vec<String>,
    /// The ids of the hub firewall profiles the hub holds itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    hub_firewall: Vec<String>,
    /// A random id for each provider any node holds, which stays with it
    /// when the hub renames it, by slug.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    origins: BTreeMap<String, Locator>,
    /// A random id for each model endpoint any node holds, which stays with
    /// it when the hub renames it, by class and name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    endpoint_origins: BTreeMap<ModelClass, BTreeMap<String, Locator>>,
}

impl Stored {
    fn held_providers(&self) -> BTreeSet<String> {
        self.nodes
            .values()
            .flat_map(|given| &given.assigned)
            .map(|held| held.provider.clone())
            .collect()
    }

    fn held_endpoints(&self) -> BTreeSet<(ModelClass, String)> {
        self.nodes
            .values()
            .flat_map(|given| &given.endpoints)
            .map(|held| (held.class, held.name.clone()))
            .collect()
    }

    fn endpoints_with_origins(&self) -> impl Iterator<Item = (ModelClass, String)> + '_ {
        self.endpoint_origins
            .iter()
            .flat_map(|(class, names)| names.keys().map(|name| (*class, name.clone())))
    }

    /// Whether each provider and model endpoint a node holds has an origin,
    /// and no other does.
    fn origins_settled(&self) -> bool {
        self.held_providers()
            .into_iter()
            .eq(self.origins.keys().cloned())
            && self
                .held_endpoints()
                .into_iter()
                .eq(self.endpoints_with_origins())
    }

    /// Gives each provider and model endpoint a node holds an origin, and
    /// drops the origin of each one none holds.
    fn settle_origins(&mut self) -> Result<(), StoreError> {
        let held = self.held_providers();
        self.origins.retain(|slug, _| held.contains(slug));
        for slug in held {
            if let Entry::Vacant(vacant) = self.origins.entry(slug) {
                vacant.insert(random_id().map_err(|_| StoreError::Random)?);
            }
        }
        let held = self.held_endpoints();
        for (class, names) in &mut self.endpoint_origins {
            names.retain(|name, _| held.contains(&(*class, name.clone())));
        }
        self.endpoint_origins.retain(|_, names| !names.is_empty());
        for (class, name) in held {
            if let Entry::Vacant(vacant) =
                self.endpoint_origins.entry(class).or_default().entry(name)
            {
                vacant.insert(random_id().map_err(|_| StoreError::Random)?);
            }
        }
        Ok(())
    }
}

/// The provider accounts, model endpoints, and MCP servers a node was given while it
/// let this hub manage it in the tenure `tenure`, which hold only while
/// that tenure lasts.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Given {
    tenure: Locator,
    assigned: Vec<Assignment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    endpoints: Vec<EndpointAssignment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    mcp: Vec<McpHeld>,
    /// The ids of the hub's lent shell variables, at most one per name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    variables: Vec<String>,
    /// The ids of the hub library's entries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    library: Vec<String>,
    /// The ids of the hub firewall profiles.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    firewall: Vec<String>,
}

impl Given {
    fn new(tenure: Locator) -> Self {
        Self {
            tenure,
            assigned: Vec::new(),
            endpoints: Vec::new(),
            mcp: Vec::new(),
            variables: Vec::new(),
            library: Vec::new(),
            firewall: Vec::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.assigned.is_empty()
            && self.endpoints.is_empty()
            && self.mcp.is_empty()
            && self.variables.is_empty()
            && self.library.is_empty()
            && self.firewall.is_empty()
    }
}

/// Sets what node `id` was given in `tenure` to what `change` makes of it,
/// from nothing when it was given in another, and takes it all off the
/// node once it holds nothing or `tenure` is `None`.
fn give(stored: &mut Stored, id: &str, tenure: Option<&Locator>, change: impl FnOnce(&mut Given)) {
    let kept = stored
        .nodes
        .remove(id)
        .filter(|given| Some(&given.tenure) == tenure);
    let Some(tenure) = tenure else {
        return;
    };
    let mut given = kept.unwrap_or_else(|| Given::new(tenure.clone()));
    change(&mut given);
    if !given.is_empty() {
        stored.nodes.insert(id.to_owned(), given);
    }
}

/// What one node may use of the hub's in the tenure the hub manages it in
/// now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Held {
    pub provider_accounts: Vec<Assignment>,
    pub endpoints: Vec<EndpointAssignment>,
    pub mcp: Vec<McpHeld>,
    /// The ids of the hub's shell variables it holds.
    pub variables: Vec<String>,
    /// The ids of the hub library's entries it holds.
    pub library: Vec<String>,
    /// The ids of the hub firewall profiles it holds.
    pub firewall: Vec<String>,
}

impl Held {
    fn sorted(mut self) -> Self {
        self.firewall.sort();
        self.firewall.dedup();
        self.provider_accounts.sort();
        self.provider_accounts.dedup();
        self.endpoints.sort();
        self.endpoints.dedup();
        self.mcp.sort_by(|held, other| held.name.cmp(&other.name));
        self.mcp.dedup_by(|held, other| held.name == other.name);
        self.variables.sort();
        self.variables.dedup();
        self.library.sort();
        self.library.dedup();
        self
    }
}

/// What each node `tenures` names holds in `stored`, of what it was given
/// in that tenure, nothing for the rest, and the library entries and
/// firewall profiles the hub holds itself under [`SELF_NODE`].
fn held_in(stored: &Stored, tenures: &Tenures) -> BTreeMap<String, Held> {
    let own = Held {
        library: stored.hub_library.clone(),
        firewall: stored.hub_firewall.clone(),
        ..Held::default()
    };
    tenures
        .iter()
        .map(|(id, tenure)| {
            let held = stored
                .nodes
                .get(id)
                .filter(|given| given.tenure == *tenure)
                .map(|given| Held {
                    provider_accounts: given.assigned.clone(),
                    endpoints: given.endpoints.clone(),
                    mcp: given.mcp.clone(),
                    variables: given.variables.clone(),
                    library: given.library.clone(),
                    firewall: given.firewall.clone(),
                })
                .unwrap_or_default();
            (id.clone(), held.sorted())
        })
        .chain([(SELF_NODE.to_owned(), own.sorted())])
        .collect()
}

/// The hub's custom providers, model endpoints, MCP servers, and shell
/// variables a node last refused.
#[derive(Debug, Clone, Default)]
pub(super) struct Refusals {
    pub providers: Vec<RefusedProvider>,
    pub endpoints: Vec<RefusedEndpoint>,
    pub mcp: Vec<RefusedMcpServer>,
    pub variables: Vec<RefusedVariable>,
}

impl Refusals {
    fn is_empty(&self) -> bool {
        self.providers.is_empty()
            && self.endpoints.is_empty()
            && self.mcp.is_empty()
            && self.variables.is_empty()
    }
}

/// The tenure in which each node lets this hub manage it, by node id.
pub(super) type Tenures = BTreeMap<String, Locator>;

/// The hub's assignments. Every call reads or writes the file, so async
/// code calls it off the runtime's workers.
pub(crate) struct HubProviderAccountsStore {
    file: PrivateFile,
    /// Held across each save and what it moves on in memory: the nodes'
    /// generations and the readings and leases they lost. A lease is noted
    /// as granted under it too, so neither sees the other half done.
    writing: Mutex<()>,
    /// Moves with each saved change, so each link tells its node again.
    changed: watch::Sender<u64>,
    /// What each node last read of each provider account's quota, in memory only:
    /// one reading per node, never summed across machines.
    readings: Mutex<BTreeMap<(String, Assignment), NodeReading>>,
    /// Moves each time a node's provider accounts change or are taken off it, so a
    /// lease authorized before the change is checked again before it goes.
    generations: Mutex<HashMap<String, u64>>,
    /// Moves each time the hub's own MCP servers change, which every
    /// node's generation takes in.
    mcp_generation: AtomicU64,
    /// The hub's custom providers and model endpoints each node last
    /// refused.
    refusals: Mutex<HashMap<String, Refusals>>,
    /// The leases the hub granted each node, in memory only.
    grants: Mutex<BTreeMap<(String, Granted), Grant>>,
    /// The nodes the latest refresh asked that have yet to report.
    awaited: Mutex<Awaited>,
    #[cfg(test)]
    pauses: Mutex<Vec<(Pause, Hold)>>,
}

/// Where a test holds a save or a lease once, to race another against it.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pause {
    /// A change is saved and what it moves on in memory is not yet.
    Saved,
    /// A lease is made and not yet noted as granted.
    Granting,
    /// A grant found its node paired and has yet to save.
    Checked,
    /// A removal has yet to take its turn.
    Removing,
}

#[cfg(test)]
type Hold = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Awaited {
    nodes: BTreeSet<String>,
    /// When the refresh stops waiting for them.
    until: Option<Instant>,
}

/// What a lease the hub granted lends: one of its provider accounts, what its MCP
/// server by that name signs in with, or the value of its shell variable by
/// that entry id.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Granted {
    ProviderAccount(Assignment),
    McpServer(String),
    Variable(String),
}

/// A lease the hub granted a node, held while the tenure it was granted in
/// lasts and until its term ends.
struct Grant {
    tenure: Locator,
    /// Unix milliseconds.
    until_ms: u64,
}

/// One node's latest reading of a provider account's quota.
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
    #[error(
        "{HUB_PROVIDER_ACCOUNTS_FILE_NAME} is not a hub provider accounts file this server reads"
    )]
    Corrupt,
    #[error("{HUB_PROVIDER_ACCOUNTS_FILE_NAME} is version {0}, which this server does not read")]
    Version(u32),
    #[error("could not draw a random origin for a provider the hub lends")]
    Random,
}

impl HubProviderAccountsStore {
    /// Opens the file in `serve_directory`, giving each provider a node
    /// holds an origin it has none of yet.
    pub(crate) fn open(serve_directory: &Path) -> Result<Self, LinkError> {
        adopt_retired(
            &serve_directory.join(RETIRED_HUB_PROVIDER_ACCOUNTS_FILE),
            &serve_directory.join(HUB_PROVIDER_ACCOUNTS_FILE),
        );
        let store = Self {
            file: PrivateFile::new(
                serve_directory.join(HUB_PROVIDER_ACCOUNTS_FILE),
                HUB_PROVIDER_ACCOUNTS_LIMIT,
            )?,
            writing: Mutex::default(),
            changed: watch::Sender::new(0),
            readings: Mutex::default(),
            generations: Mutex::default(),
            mcp_generation: AtomicU64::default(),
            refusals: Mutex::default(),
            grants: Mutex::default(),
            awaited: Mutex::default(),
            #[cfg(test)]
            pauses: Mutex::default(),
        };
        let writing = store.writing();
        if let Err(error) = store.save(&writing, |stored| (!stored.origins_settled()).then_some(()))
        {
            tracing::warn!(%error, "could not give the providers nodes hold their origins");
        }
        drop(writing);
        Ok(store)
    }

    /// Runs `hold` the next time a save or a lease reaches `at`.
    #[cfg(test)]
    pub(crate) fn pause_once(&self, at: Pause, hold: impl FnOnce() + Send + 'static) {
        self.pauses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((at, Box::new(hold)));
    }

    #[cfg(test)]
    pub(super) fn paused(&self, at: Pause) {
        let hold = {
            let mut pauses = self.pauses.lock().unwrap_or_else(PoisonError::into_inner);
            pauses
                .iter()
                .position(|(pause, _)| *pause == at)
                .map(|found| pauses.remove(found).1)
        };
        if let Some(hold) = hold {
            hold();
        }
    }

    fn writing(&self) -> MutexGuard<'_, ()> {
        self.writing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn awaited(&self) -> MutexGuard<'_, Awaited> {
        self.awaited.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until `until` for each of `nodes` to report a reading, in
    /// place of what an earlier refresh waited for.
    pub(super) fn await_reports(&self, nodes: &[String], until: Instant) {
        *self.awaited() = Awaited {
            nodes: nodes.iter().cloned().collect(),
            until: Some(until),
        };
    }

    /// Stops waiting for node `id`, which reported or will not.
    pub(super) fn stop_awaiting(&self, id: &str) {
        self.awaited().nodes.remove(id);
    }

    /// Whether a node a refresh asked has yet to report at `now`, before
    /// the refresh stops waiting.
    pub(super) fn awaiting_reports(&self, now: Instant) -> bool {
        let awaited = self.awaited();
        !awaited.nodes.is_empty() && awaited.until.is_some_and(|until| now < until)
    }

    fn grants(&self) -> MutexGuard<'_, BTreeMap<(String, Granted), Grant>> {
        self.grants.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes that node `id` was lent `granted` in `tenure` until `until_ms`,
    /// unless its assignments moved on from `generation`: answers whether
    /// it noted it.
    pub(super) fn note_grant(
        &self,
        id: &str,
        generation: u64,
        granted: Granted,
        tenure: Locator,
        until_ms: u64,
    ) -> bool {
        let _writing = self.writing();
        if self.generation(id) != generation {
            return false;
        }
        self.grants()
            .insert((id.to_owned(), granted), Grant { tenure, until_ms });
        true
    }

    /// The MCP servers node `id` holds a lease of at `now_ms`.
    #[cfg(test)]
    pub(crate) fn lent_mcp_servers(&self, id: &str, now_ms: u64) -> Vec<String> {
        self.grants()
            .iter()
            .filter_map(|((node, granted), grant)| match granted {
                Granted::McpServer(name) if node == id && grant.until_ms > now_ms => {
                    Some(name.clone())
                }
                _ => None,
            })
            .collect()
    }

    /// The provider accounts each node holds a lease of at `now_ms`, of those lent
    /// in the tenure `tenures` names.
    pub(super) fn borrowed(
        &self,
        tenures: &Tenures,
        now_ms: u64,
    ) -> BTreeMap<String, Vec<Assignment>> {
        let mut grants = self.grants();
        grants.retain(|_, grant| grant.until_ms > now_ms);
        let mut borrowed: BTreeMap<String, Vec<Assignment>> = BTreeMap::new();
        for ((node, granted), grant) in grants.iter() {
            if let Granted::ProviderAccount(assignment) = granted
                && tenures.get(node) == Some(&grant.tenure)
            {
                borrowed
                    .entry(node.clone())
                    .or_default()
                    .push(assignment.clone());
            }
        }
        borrowed
    }

    /// Keeps which of the hub's custom providers, model endpoints, and MCP
    /// servers node `id` refused last, in memory only.
    pub(super) fn note_refused(&self, id: &str, mut refused: Refusals) {
        refused.providers.truncate(MAX_HUB_PROVIDERS);
        refused.endpoints.truncate(MAX_HUB_ENDPOINTS);
        refused.mcp.truncate(MAX_HUB_MCP_SERVERS);
        refused.variables.truncate(MAX_HUB_VARIABLES);
        let mut refusals = self.refusals.lock().unwrap_or_else(PoisonError::into_inner);
        if refused.is_empty() {
            refusals.remove(id);
        } else {
            refusals.insert(id.to_owned(), refused);
        }
    }

    pub(super) fn refused(&self, id: &str) -> Refusals {
        self.refusals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned()
            .unwrap_or_default()
    }

    /// Where node `id`'s provider accounts stand: moves with each change to them and
    /// to the hub's own MCP servers.
    pub(crate) fn generation(&self, id: &str) -> u64 {
        self.generations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .copied()
            .unwrap_or_default()
            .wrapping_add(self.mcp_generation.load(Ordering::SeqCst))
    }

    /// Moves every node on after the hub's own MCP servers or the shell
    /// variables it lends changed, so a lease authorized before is checked
    /// again before it goes, and wakes each link to tell its node what it
    /// may use now.
    pub(crate) fn lending_changed(&self) {
        {
            let _writing = self.writing();
            self.mcp_generation.fetch_add(1, Ordering::SeqCst);
        }
        self.changed.send_modify(|_| {});
    }

    /// Takes the hub library's entry `entry` off every node that holds it,
    /// whatever its tenure, and off the hub itself, answering each holder.
    pub(crate) fn withdraw_library(&self, entry: &str) -> Result<Vec<String>, StoreError> {
        let mut withdrawn = Vec::new();
        let writing = self.writing();
        let saved = self.save(&writing, |stored| {
            withdrawn.clear();
            for (node, given) in &mut stored.nodes {
                if given.library.iter().any(|held| held == entry) {
                    given.library.retain(|held| held != entry);
                    withdrawn.push(node.clone());
                }
            }
            if stored.hub_library.iter().any(|held| held == entry) {
                stored.hub_library.retain(|held| held != entry);
                withdrawn.push(SELF_NODE.to_owned());
            }
            stored.nodes.retain(|_, given| !given.is_empty());
            (!withdrawn.is_empty()).then_some(())
        })?;
        for node in &withdrawn {
            self.moved_on(node);
        }
        self.announce(saved);
        Ok(withdrawn)
    }

    /// Takes the hub firewall profile `profile` off every node that holds
    /// it, whatever its tenure, and off the hub itself, answering each
    /// holder.
    #[cfg(caudra_computers)]
    pub(crate) fn withdraw_firewall(&self, profile: &str) -> Result<Vec<String>, StoreError> {
        let mut withdrawn = Vec::new();
        let writing = self.writing();
        let saved = self.save(&writing, |stored| {
            withdrawn.clear();
            for (node, given) in &mut stored.nodes {
                if given.firewall.iter().any(|held| held == profile) {
                    given.firewall.retain(|held| held != profile);
                    withdrawn.push(node.clone());
                }
            }
            if stored.hub_firewall.iter().any(|held| held == profile) {
                stored.hub_firewall.retain(|held| held != profile);
                withdrawn.push(SELF_NODE.to_owned());
            }
            stored.nodes.retain(|_, given| !given.is_empty());
            (!withdrawn.is_empty()).then_some(())
        })?;
        for node in &withdrawn {
            self.moved_on(node);
        }
        self.announce(saved);
        Ok(withdrawn)
    }

    /// Moves the hub library's entry `from` to the id `to` on every node
    /// that holds it, whatever its tenure, answering those nodes.
    pub(crate) fn move_library(&self, from: &str, to: &str) -> Result<Vec<String>, StoreError> {
        let mut moved = Vec::new();
        let writing = self.writing();
        let saved = self.save(&writing, |stored| {
            moved.clear();
            for (node, given) in &mut stored.nodes {
                if given.library.iter().any(|held| held == from) {
                    given.library.retain(|held| held != from && held != to);
                    given.library.push(to.to_owned());
                    moved.push(node.clone());
                }
            }
            (!moved.is_empty()).then_some(())
        })?;
        for node in &moved {
            self.moved_on(node);
        }
        self.announce(saved);
        Ok(moved)
    }

    /// Moves every node's assignment of the hub's `provider` account `from`
    /// to `to`, whatever its tenure, with what each node last read of its
    /// quota, answering those nodes. Their leases of `from` are dropped, as
    /// the link withdraws them once it tells each node what it may use now.
    pub(crate) fn move_provider_account(
        &self,
        provider: &str,
        from: &ProviderAccountName,
        to: &ProviderAccountName,
    ) -> Result<Vec<String>, StoreError> {
        let assignment = |name: &ProviderAccountName| Assignment {
            provider: provider.to_owned(),
            provider_account: name.clone(),
            keyless: false,
        };
        let (old, new) = (assignment(from), assignment(to));
        let mut moved = Vec::new();
        let writing = self.writing();
        let saved = self.save(&writing, |stored| {
            moved.clear();
            for (node, given) in &mut stored.nodes {
                if !given.assigned.contains(&old) {
                    continue;
                }
                match given.assigned.contains(&new) {
                    true => given.assigned.retain(|held| *held != old),
                    false => {
                        for held in given.assigned.iter_mut().filter(|held| **held == old) {
                            *held = new.clone();
                        }
                    }
                }
                moved.push(node.clone());
            }
            (!moved.is_empty()).then_some(())
        })?;
        {
            let mut readings = self.readings.lock().unwrap_or_else(PoisonError::into_inner);
            let read: Vec<String> = readings
                .keys()
                .filter(|(_, assignment)| *assignment == old)
                .map(|(node, _)| node.clone())
                .collect();
            for node in read {
                if let Some(reading) = readings.remove(&(node.clone(), old.clone())) {
                    readings.insert((node, new.clone()), reading);
                }
            }
        }
        let lent = Granted::ProviderAccount(old);
        self.grants().retain(|(_, granted), _| *granted != lent);
        for node in &moved {
            self.moved_on(node);
        }
        self.announce(saved);
        Ok(moved)
    }

    /// Moves what every node was given of the hub's provider `from`, renamed
    /// to `to`, whatever its tenure, with its origin, what each node read of
    /// its accounts' quota, and the leases granted of them, answering those
    /// nodes. A second call moves nothing.
    pub(crate) fn move_provider(&self, from: &str, to: &str) -> Result<Vec<String>, StoreError> {
        let renamed = |held: &Assignment| Assignment {
            provider: to.to_owned(),
            ..held.clone()
        };
        let mut moved = Vec::new();
        let writing = self.writing();
        let saved = self.save(&writing, |stored| {
            moved.clear();
            for (node, given) in &mut stored.nodes {
                if !given.assigned.iter().any(|held| held.provider == from) {
                    continue;
                }
                for held in given
                    .assigned
                    .iter_mut()
                    .filter(|held| held.provider == from)
                {
                    *held = renamed(held);
                }
                given.assigned.sort();
                given.assigned.dedup();
                moved.push(node.clone());
            }
            let origin_moved = stored
                .origins
                .remove(from)
                .map(|origin| stored.origins.insert(to.to_owned(), origin))
                .is_some();
            (!moved.is_empty() || origin_moved).then_some(())
        })?;
        {
            let mut readings = self.readings.lock().unwrap_or_else(PoisonError::into_inner);
            let read: Vec<(String, Assignment)> = readings
                .keys()
                .filter(|(_, held)| held.provider == from)
                .cloned()
                .collect();
            for key in read {
                if let Some(reading) = readings.remove(&key) {
                    readings.insert((key.0, renamed(&key.1)), reading);
                }
            }
        }
        {
            let mut grants = self.grants();
            let granted: Vec<(String, Granted)> = grants
                .keys()
                .filter(|(_, granted)| {
                    matches!(granted, Granted::ProviderAccount(held) if held.provider == from)
                })
                .cloned()
                .collect();
            for (node, granted) in granted {
                if let Some(grant) = grants.remove(&(node.clone(), granted.clone()))
                    && let Granted::ProviderAccount(held) = granted
                {
                    grants.insert((node, Granted::ProviderAccount(renamed(&held))), grant);
                }
            }
        }
        for node in &moved {
            self.moved_on(node);
        }
        self.announce(saved);
        Ok(moved)
    }

    /// The origin each provider a node holds is lent with, by slug: a
    /// digest of its random id.
    pub(super) fn provider_origins(&self) -> Result<BTreeMap<String, String>, StoreError> {
        Ok(self
            .read()?
            .origins
            .iter()
            .map(|(slug, id)| (slug.clone(), wire_origin(ORIGIN_DOMAIN, id)))
            .collect())
    }

    /// Takes the hub's `provider` account `name` off every node given it,
    /// whatever its tenure, with what each read of its quota and its
    /// leases, answering those nodes. No account goes by `name` now, so a
    /// rename may give the name to another account, which none of them was
    /// given.
    pub(crate) fn release_provider_account(
        &self,
        provider: &str,
        name: &ProviderAccountName,
    ) -> Result<Vec<String>, StoreError> {
        let named = |held: &Assignment| held.provider == provider && held.provider_account == *name;
        let mut released = Vec::new();
        let writing = self.writing();
        let saved = self.save(&writing, |stored| {
            released.clear();
            for (node, given) in &mut stored.nodes {
                if given.assigned.iter().any(named) {
                    given.assigned.retain(|held| !named(held));
                    released.push(node.clone());
                }
            }
            stored.nodes.retain(|_, given| !given.is_empty());
            (!released.is_empty()).then_some(())
        })?;
        self.readings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(_, assignment), _| !named(assignment));
        self.grants().retain(|(_, granted), _| {
            !matches!(granted, Granted::ProviderAccount(assignment) if named(assignment))
        });
        for node in &released {
            self.moved_on(node);
        }
        self.announce(saved);
        Ok(released)
    }

    /// Takes every account of the hub's provider `slug` off every node given
    /// one, whatever its tenure, with what each read of their quota, their
    /// leases, and the origin, answering those nodes. The hub defines no
    /// provider by `slug` now, so a rename may give the slug to another,
    /// whose accounts none of them was given.
    pub(crate) fn release_provider(&self, slug: &str) -> Result<Vec<String>, StoreError> {
        let named = |held: &Assignment| held.provider == slug;
        let mut released = Vec::new();
        let writing = self.writing();
        let saved = self.save(&writing, |stored| {
            released.clear();
            for (node, given) in &mut stored.nodes {
                if given.assigned.iter().any(named) {
                    given.assigned.retain(|held| !named(held));
                    released.push(node.clone());
                }
            }
            stored.nodes.retain(|_, given| !given.is_empty());
            (!released.is_empty()).then_some(())
        })?;
        self.readings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(_, assignment), _| !named(assignment));
        self.grants().retain(|(_, granted), _| {
            !matches!(granted, Granted::ProviderAccount(assignment) if named(assignment))
        });
        for node in &released {
            self.moved_on(node);
        }
        self.announce(saved);
        Ok(released)
    }

    /// Takes `class`'s endpoint `name` off every node given it, whatever its
    /// tenure, with its origin, answering those nodes. The hub defines no
    /// endpoint by `name` now, so a rename may give the name to another,
    /// which none of them was given.
    pub(crate) fn release_endpoint(
        &self,
        class: ModelClass,
        name: &str,
    ) -> Result<Vec<String>, StoreError> {
        let named = |held: &EndpointAssignment| held.class == class && held.name == name;
        let mut released = Vec::new();
        let writing = self.writing();
        let saved = self.save(&writing, |stored| {
            released.clear();
            for (node, given) in &mut stored.nodes {
                if given.endpoints.iter().any(named) {
                    given.endpoints.retain(|held| !named(held));
                    released.push(node.clone());
                }
            }
            stored.nodes.retain(|_, given| !given.is_empty());
            (!released.is_empty()).then_some(())
        })?;
        for node in &released {
            self.moved_on(node);
        }
        self.announce(saved);
        Ok(released)
    }

    /// The ids of the hub library's entries any node holds, whatever its
    /// tenure, or the hub itself.
    pub(crate) fn library_held(&self) -> Result<BTreeSet<String>, StoreError> {
        let stored = self.read()?;
        Ok(stored
            .nodes
            .values()
            .flat_map(|given| &given.library)
            .chain(&stored.hub_library)
            .cloned()
            .collect())
    }

    /// The nodes given a provider account of `provider`, or its definition alone,
    /// whatever their tenure.
    pub(crate) fn holders_of(&self, provider: &str) -> Result<Vec<String>, StoreError> {
        Ok(self
            .read()?
            .nodes
            .into_iter()
            .filter(|(_, given)| {
                given
                    .assigned
                    .iter()
                    .any(|assignment| assignment.provider == provider)
            })
            .map(|(node, _)| node)
            .collect())
    }

    /// The nodes given `class`'s endpoint `name`, whatever their tenure.
    pub(crate) fn endpoint_holders(
        &self,
        class: ModelClass,
        name: &str,
    ) -> Result<Vec<String>, StoreError> {
        Ok(self
            .read()?
            .nodes
            .into_iter()
            .filter(|(_, given)| {
                given
                    .endpoints
                    .iter()
                    .any(|held| held.class == class && held.name == name)
            })
            .map(|(node, _)| node)
            .collect())
    }

    /// Gives node `id` `class`'s endpoint `name`, with its key, in `tenure`.
    #[cfg(test)]
    pub(crate) fn give_endpoint(&self, id: &str, tenure: &Locator, class: ModelClass, name: &str) {
        let held = EndpointAssignment {
            class,
            name: name.to_owned(),
            keyless: false,
        };
        let (revision, mut endpoints) = self.endpoints(id, Some(tenure)).unwrap();
        endpoints.push(held);
        self.replace_endpoints(id, revision, Some(tenure), endpoints)
            .unwrap()
            .unwrap();
    }

    /// Moves what every node was given of `class`'s endpoint `from`, renamed
    /// to `to`, whatever its tenure, with its origin, answering those nodes.
    /// A second call moves nothing.
    pub(crate) fn move_endpoint(
        &self,
        class: ModelClass,
        from: &str,
        to: &str,
    ) -> Result<Vec<String>, StoreError> {
        let mut moved = Vec::new();
        let writing = self.writing();
        let saved = self.save(&writing, |stored| {
            moved.clear();
            for (node, given) in &mut stored.nodes {
                let mut held_it = false;
                for held in given
                    .endpoints
                    .iter_mut()
                    .filter(|held| held.class == class && held.name == from)
                {
                    to.clone_into(&mut held.name);
                    held_it = true;
                }
                if held_it {
                    given.endpoints.sort();
                    given.endpoints.dedup();
                    moved.push(node.clone());
                }
            }
            let origin_moved = stored
                .endpoint_origins
                .get_mut(&class)
                .and_then(|names| {
                    let origin = names.remove(from)?;
                    names.insert(to.to_owned(), origin);
                    Some(())
                })
                .is_some();
            (!moved.is_empty() || origin_moved).then_some(())
        })?;
        for node in &moved {
            self.moved_on(node);
        }
        self.announce(saved);
        Ok(moved)
    }

    /// The origin each model endpoint a node holds is lent with, by class
    /// and name: a digest of its random id.
    pub(super) fn endpoint_origins(
        &self,
    ) -> Result<BTreeMap<(ModelClass, String), String>, StoreError> {
        Ok(self
            .read()?
            .endpoint_origins
            .iter()
            .flat_map(|(class, names)| {
                names.iter().map(|(name, id)| {
                    (
                        (*class, name.clone()),
                        wire_origin(ENDPOINT_ORIGIN_DOMAIN, id),
                    )
                })
            })
            .collect())
    }

    /// The store's revision, which moves with each change of who holds what.
    pub(crate) fn revision(&self) -> Result<u64, StoreError> {
        Ok(self.read()?.revision)
    }

    /// The ids of the hub library's entries the hub holds itself.
    pub(crate) fn hub_library(&self) -> Result<Vec<String>, StoreError> {
        Ok(self.read()?.hub_library)
    }

    /// Takes the hub's shell variable `entry` off every node that holds it,
    /// whatever its tenure, answering those nodes.
    pub(crate) fn withdraw_variable(&self, entry: &str) -> Result<Vec<String>, StoreError> {
        let mut withdrawn = Vec::new();
        let writing = self.writing();
        let saved = self.save(&writing, |stored| {
            withdrawn.clear();
            for (node, given) in &mut stored.nodes {
                if given.variables.iter().any(|held| held == entry) {
                    given.variables.retain(|held| held != entry);
                    withdrawn.push(node.clone());
                }
            }
            (!withdrawn.is_empty()).then_some(())
        })?;
        for node in &withdrawn {
            self.moved_on(node);
            self.grants().retain(|(holder, granted), _| {
                holder != node || *granted != Granted::Variable(entry.to_owned())
            });
        }
        self.announce(saved);
        Ok(withdrawn)
    }

    fn moved_on(&self, id: &str) {
        *self
            .generations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(id.to_owned())
            .or_default() += 1;
    }

    /// Wakes each link to read the hub's provider accounts again, as a change to a
    /// stored key does.
    #[cfg(test)]
    pub(crate) fn vault_changed(&self) {
        self.changed.send_modify(|_| {});
    }

    pub(crate) fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// Whether node `id` may be lent the key of `class`'s endpoint `name`
    /// in `tenure`, which no keyless assignment allows.
    pub(crate) fn allows_endpoint(
        &self,
        id: &str,
        tenure: &Locator,
        class: ModelClass,
        name: &str,
    ) -> bool {
        self.endpoints(id, Some(tenure))
            .is_ok_and(|(_, endpoints)| {
                endpoints
                    .iter()
                    .any(|held| !held.keyless && held.class == class && held.name == name)
            })
    }

    /// Whether node `id` may be lent what the hub's MCP server `name` signs
    /// in with in `tenure`, which no keyless assignment allows.
    pub(crate) fn allows_mcp(&self, id: &str, tenure: &Locator, name: &str) -> bool {
        self.mcp(id, Some(tenure))
            .is_ok_and(|held| held.iter().any(|held| !held.keyless && held.name == name))
    }

    /// Whether node `id` may be lent the value of the shell variable `entry`
    /// names in `tenure`.
    pub(crate) fn allows_variable(&self, id: &str, tenure: &Locator, entry: &str) -> bool {
        self.given(id, Some(tenure)).is_ok_and(|(_, given)| {
            given.is_some_and(|given| given.variables.iter().any(|held| held == entry))
        })
    }

    /// The shell variables node `id` was given in `tenure`, none without one.
    pub(super) fn variables(
        &self,
        id: &str,
        tenure: Option<&Locator>,
    ) -> Result<Vec<String>, StoreError> {
        let (_, given) = self.given(id, tenure)?;
        Ok(given.map(|given| given.variables).unwrap_or_default())
    }

    /// The hub firewall profiles node `id` was given in `tenure`, none
    /// without one, or those the hub holds itself under [`SELF_NODE`].
    #[cfg(caudra_computers)]
    pub(super) fn firewall(
        &self,
        id: &str,
        tenure: Option<&Locator>,
    ) -> Result<Vec<String>, StoreError> {
        if id == SELF_NODE {
            return Ok(self.read()?.hub_firewall);
        }
        let (_, given) = self.given(id, tenure)?;
        Ok(given.map(|given| given.firewall).unwrap_or_default())
    }

    /// Whether node `id` may be lent `provider`'s `provider_account` in `tenure`,
    /// which no keyless assignment allows.
    pub(crate) fn allows(
        &self,
        id: &str,
        tenure: &Locator,
        provider: &str,
        provider_account: &str,
    ) -> bool {
        self.assigned(id, Some(tenure)).is_ok_and(|(_, assigned)| {
            assigned.iter().any(|held| {
                !held.keyless
                    && held.provider == provider
                    && held.provider_account.as_str() == provider_account
            })
        })
    }

    /// Keeps node `id`'s reading of a provider account it may use, newer than the
    /// one it replaces.
    pub(crate) fn note_reading(&self, id: &str, assignment: Assignment, reading: NodeReading) {
        self.stop_awaiting(id);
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

    /// Every node's latest reading of each provider account.
    fn readings(&self) -> BTreeMap<Assignment, Vec<NodeReading>> {
        let mut by_provider_account: BTreeMap<Assignment, Vec<NodeReading>> = BTreeMap::new();
        for ((_, assignment), reading) in self
            .readings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            by_provider_account
                .entry(assignment.clone())
                .or_default()
                .push(reading.clone());
        }
        by_provider_account
    }

    /// The store's revision and node `id`'s provider accounts, those it was given in
    /// `tenure` only, none without one.
    pub(crate) fn assigned(
        &self,
        id: &str,
        tenure: Option<&Locator>,
    ) -> Result<(u64, Vec<Assignment>), StoreError> {
        let (revision, given) = self.given(id, tenure)?;
        Ok((
            revision,
            given.map(|given| given.assigned).unwrap_or_default(),
        ))
    }

    /// The store's revision and node `id`'s model endpoints, those it was
    /// given in `tenure` only, none without one.
    pub(super) fn endpoints(
        &self,
        id: &str,
        tenure: Option<&Locator>,
    ) -> Result<(u64, Vec<EndpointAssignment>), StoreError> {
        let (revision, given) = self.given(id, tenure)?;
        Ok((
            revision,
            given.map(|given| given.endpoints).unwrap_or_default(),
        ))
    }

    /// The store's revision and what node `id` was given in `tenure`, from
    /// one read, nothing without a tenure.
    fn given(
        &self,
        id: &str,
        tenure: Option<&Locator>,
    ) -> Result<(u64, Option<Given>), StoreError> {
        let mut stored = self.read()?;
        let given = stored
            .nodes
            .remove(id)
            .filter(|given| Some(&given.tenure) == tenure);
        Ok((stored.revision, given))
    }

    /// Each node's model endpoints, of those given in the tenure `tenures`
    /// names.
    pub(super) fn current_endpoints(
        &self,
        tenures: &Tenures,
    ) -> Result<BTreeMap<String, Vec<EndpointAssignment>>, StoreError> {
        Ok(self
            .read()?
            .nodes
            .into_iter()
            .filter(|(node, given)| {
                tenures.get(node) == Some(&given.tenure) && !given.endpoints.is_empty()
            })
            .map(|(node, given)| (node, given.endpoints))
            .collect())
    }

    /// The MCP servers node `id` was given in `tenure`, none without one.
    pub(super) fn mcp(
        &self,
        id: &str,
        tenure: Option<&Locator>,
    ) -> Result<Vec<McpHeld>, StoreError> {
        let (_, given) = self.given(id, tenure)?;
        Ok(given.map(|given| given.mcp).unwrap_or_default())
    }

    /// Each node's MCP servers, of those given in the tenure `tenures`
    /// names.
    pub(super) fn current_mcp(
        &self,
        tenures: &Tenures,
    ) -> Result<BTreeMap<String, Vec<McpHeld>>, StoreError> {
        Ok(self
            .read()?
            .nodes
            .into_iter()
            .filter(|(node, given)| {
                tenures.get(node) == Some(&given.tenure) && !given.mcp.is_empty()
            })
            .map(|(node, given)| (node, given.mcp))
            .collect())
    }

    /// Each node's provider accounts, of those given in the tenure `tenures` names.
    fn current(&self, tenures: &Tenures) -> Result<BTreeMap<String, Vec<Assignment>>, StoreError> {
        Ok(self
            .read()?
            .nodes
            .into_iter()
            .filter(|(node, given)| tenures.get(node) == Some(&given.tenure))
            .map(|(node, given)| (node, given.assigned))
            .filter(|(_, assigned)| !assigned.is_empty())
            .collect())
    }

    /// How many nodes besides `id` may use each provider account now.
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

    /// Replaces node `id`'s provider accounts with `assigned`, given in `tenure`,
    /// when the store is still at `expected`, answering the new revision,
    /// `None` when it moved on. No provider accounts need no tenure.
    pub(crate) fn replace(
        &self,
        id: &str,
        expected: u64,
        tenure: Option<&Locator>,
        mut assigned: Vec<Assignment>,
    ) -> Result<Option<u64>, StoreError> {
        assigned.sort();
        assigned.dedup();
        let mut mcp = Vec::new();
        let mut variables = Vec::new();
        let writing = self.writing();
        let saved = self.save(&writing, |stored| {
            if stored.revision != expected {
                return None;
            }
            give(stored, id, tenure, |given| {
                given.assigned = assigned.clone();
                mcp.clone_from(&given.mcp);
                variables.clone_from(&given.variables);
            });
            Some(())
        })?;
        if saved.is_some() {
            self.settle(id, &assigned, &mcp, &variables);
        }
        self.announce(saved);
        Ok(saved)
    }

    /// Moves node `id` on after its provider accounts became `assigned`, its MCP
    /// servers `mcp`, and its shell variables `variables`, dropping the
    /// readings and leases of those it lost. Runs under `writing`.
    fn settle(&self, id: &str, assigned: &[Assignment], mcp: &[McpHeld], variables: &[String]) {
        self.moved_on(id);
        self.readings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(node, held), _| node != id || assigned.contains(held));
        self.grants().retain(|(node, granted), _| {
            node != id
                || match granted {
                    Granted::ProviderAccount(held) => assigned.contains(held),
                    Granted::McpServer(name) => {
                        mcp.iter().any(|held| !held.keyless && held.name == *name)
                    }
                    Granted::Variable(entry) => variables.contains(entry),
                }
        });
    }

    /// The store's revision and what each node `tenures` names holds now.
    pub(super) fn held(
        &self,
        tenures: &Tenures,
    ) -> Result<(u64, BTreeMap<String, Held>), StoreError> {
        let stored = self.read()?;
        Ok((stored.revision, held_in(&stored, tenures)))
    }

    /// Changes what the nodes `tenures` names hold, as `change` makes of
    /// it, in one save while the store is still at `expected`. `change`
    /// runs again should another process save first. Answers the revision
    /// saved, `expected` when `change` changed nothing, `None` when the
    /// store moved on.
    pub(super) fn change_held(
        &self,
        expected: u64,
        tenures: &Tenures,
        mut change: impl FnMut(&mut BTreeMap<String, Held>),
    ) -> Result<Option<u64>, StoreError> {
        let mut stale = false;
        let mut moved = BTreeMap::new();
        let writing = self.writing();
        let saved = self.save(&writing, |stored| {
            moved.clear();
            stale = stored.revision != expected;
            if stale {
                return None;
            }
            let before = held_in(stored, tenures);
            let mut after = before.clone();
            change(&mut after);
            for (id, held) in after {
                let held = held.sorted();
                if !before.get(&id).is_some_and(|was| *was != held) {
                    continue;
                }
                match id == SELF_NODE {
                    true => {
                        stored.hub_library.clone_from(&held.library);
                        stored.hub_firewall.clone_from(&held.firewall);
                    }
                    false => give(stored, &id, tenures.get(&id), |given| {
                        given.assigned = held.provider_accounts.clone();
                        given.endpoints = held.endpoints.clone();
                        given.mcp = held.mcp.clone();
                        given.variables = held.variables.clone();
                        given.library = held.library.clone();
                        given.firewall = held.firewall.clone();
                    }),
                }
                moved.insert(id, held);
            }
            (!moved.is_empty()).then_some(())
        })?;
        if stale {
            return Ok(None);
        }
        for (id, held) in &moved {
            self.settle(id, &held.provider_accounts, &held.mcp, &held.variables);
        }
        self.announce(saved);
        Ok(Some(saved.unwrap_or(expected)))
    }

    /// Replaces node `id`'s model endpoints with `endpoints`, given in
    /// `tenure`, when the store is still at `expected`, answering the new
    /// revision, `None` when it moved on. No endpoints need no tenure.
    pub(super) fn replace_endpoints(
        &self,
        id: &str,
        expected: u64,
        tenure: Option<&Locator>,
        mut endpoints: Vec<EndpointAssignment>,
    ) -> Result<Option<u64>, StoreError> {
        endpoints.sort();
        endpoints.dedup();
        let writing = self.writing();
        let saved = self.save(&writing, |stored| {
            if stored.revision != expected {
                return None;
            }
            give(stored, id, tenure, |given| {
                given.endpoints = endpoints.clone()
            });
            Some(())
        })?;
        if saved.is_some() {
            self.moved_on(id);
        }
        self.announce(saved);
        Ok(saved)
    }

    /// Takes every provider account and model endpoint off node `id`, as a revoke
    /// does.
    pub(crate) fn forget(&self, id: &str) -> Result<(), StoreError> {
        self.forget_unless(id, None)
    }

    /// Takes every provider account off node `id` unless it was given them in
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
        let writing = self.writing();
        let saved = self.save(&writing, |stored| {
            stale(stored).then(|| drop(stored.nodes.remove(id)))
        });
        self.moved_on(id);
        self.readings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(node, _), _| node != id);
        self.grants().retain(|(node, _), _| node != id);
        self.announce(saved?);
        Ok(())
    }

    fn read(&self) -> Result<Stored, StoreError> {
        decode(self.file.load()?.data.as_deref())
    }

    /// Saves what `change` made of the store, with the revision moved on,
    /// unless it changed nothing, and answers the revision saved. The
    /// caller holds `writing` until it moved on in memory too, then
    /// announces the revision.
    fn save(
        &self,
        _writing: &MutexGuard<'_, ()>,
        mut change: impl FnMut(&mut Stored) -> Option<()>,
    ) -> Result<Option<u64>, StoreError> {
        loop {
            let snapshot = self.file.load()?;
            let mut stored = decode(snapshot.data.as_deref())?;
            if change(&mut stored).is_none() {
                return Ok(None);
            }
            stored.settle_origins()?;
            stored.revision += 1;
            let bytes = encode(&mut stored)?;
            match self.file.compare_exchange(&snapshot.revision, Some(&bytes)) {
                Ok(_) => {
                    #[cfg(test)]
                    self.paused(Pause::Saved);
                    return Ok(Some(stored.revision));
                }
                Err(PrivateFileError::Conflict) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Wakes each link to tell its node the store at `saved`, when a save
    /// changed it.
    fn announce(&self, saved: Option<u64>) {
        if let Some(revision) = saved {
            self.changed.send_replace(revision);
        }
    }
}

/// `stored` as the file keeps it, at the oldest version that holds all of it.
fn encode(stored: &mut Stored) -> Result<Vec<u8>, StoreError> {
    let holds_library = !stored.hub_library.is_empty()
        || stored.nodes.values().any(|given| !given.library.is_empty());
    let holds_firewall = !stored.hub_firewall.is_empty()
        || stored
            .nodes
            .values()
            .any(|given| !given.firewall.is_empty());
    stored.version = if holds_firewall {
        HUB_PROVIDER_ACCOUNTS_VERSION
    } else if !stored.endpoint_origins.is_empty() {
        PRE_FIREWALL_HUB_PROVIDER_ACCOUNTS_VERSION
    } else if !stored.origins.is_empty() {
        PRE_ENDPOINT_ORIGIN_HUB_PROVIDER_ACCOUNTS_VERSION
    } else if holds_library {
        PRE_ORIGIN_HUB_PROVIDER_ACCOUNTS_VERSION
    } else {
        PRE_LIBRARY_HUB_PROVIDER_ACCOUNTS_VERSION
    };
    serde_json::to_vec(stored).map_err(|_| StoreError::Corrupt)
}

fn decode(data: Option<&[u8]>) -> Result<Stored, StoreError> {
    let Some(data) = data else {
        return Ok(Stored {
            version: HUB_PROVIDER_ACCOUNTS_VERSION,
            ..Stored::default()
        });
    };
    let mut stored: Stored = serde_json::from_slice(data).map_err(|_| StoreError::Corrupt)?;
    match stored.version {
        HUB_PROVIDER_ACCOUNTS_VERSION => Ok(stored),
        PRE_FIREWALL_HUB_PROVIDER_ACCOUNTS_VERSION
        | PRE_ENDPOINT_ORIGIN_HUB_PROVIDER_ACCOUNTS_VERSION
        | PRE_ORIGIN_HUB_PROVIDER_ACCOUNTS_VERSION
        | PRE_LIBRARY_HUB_PROVIDER_ACCOUNTS_VERSION => {
            stored.version = HUB_PROVIDER_ACCOUNTS_VERSION;
            Ok(stored)
        }
        PRE_VARIABLES_HUB_PROVIDER_ACCOUNTS_VERSION | PRE_NODE_ID_HUB_PROVIDER_ACCOUNTS_VERSION => {
            stored.version = HUB_PROVIDER_ACCOUNTS_VERSION;
            stored.nodes = mem::take(&mut stored.nodes)
                .into_iter()
                .map(|(node, given)| (canonical_id::<Node>(&node), given))
                .collect();
            Ok(stored)
        }
        version => Err(StoreError::Version(version)),
    }
}

/// Moves the file a development build kept at `retired` to `current`, once,
/// while nothing is at `current` yet.
pub(super) fn adopt_retired(retired: &Path, current: &Path) {
    if current.symlink_metadata().is_ok() || retired.symlink_metadata().is_err() {
        return;
    }
    if let Err(error) = fs::rename(retired, current) {
        tracing::warn!(
            %error,
            retired = %retired.display(),
            current = %current.display(),
            "could not move the file to its new name"
        );
    }
}

/// What the hub lends node `id`: the provider accounts it may use that the hub
/// still stores and may lend, with how each signs in, and a digest of each
/// key, which moves when the key is replaced, in the tenure of this hub's
/// management of the node.
#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct Lending {
    pub tenure: Option<Locator>,
    pub provider_accounts: Vec<HubProviderAccount>,
    pub keys: BTreeMap<(String, String), String>,
    /// The hub's own custom providers `provider_accounts` belong to.
    pub providers: Vec<HubProvider>,
    /// The hub's model endpoints the node may use, whose key digests
    /// `keys` holds by class and name.
    pub endpoints: Vec<HubEndpoint>,
    /// The hub's remote MCP servers the node may use.
    pub mcp: Vec<HubMcpServer>,
    /// The hub's shell variables the node may use, without their values.
    pub variables: Vec<HubVariable>,
}

impl Lending {
    /// The list as the node hears it.
    pub(super) fn told(&self) -> Message {
        Message::HubLending {
            tenure: self.tenure.clone(),
            provider_accounts: self.provider_accounts.clone(),
            providers: self.providers.clone(),
            endpoints: self.endpoints.clone(),
            mcp: self.mcp.clone(),
            variables: self.variables.clone(),
        }
    }

    /// This list with the custom providers that make it too large for one
    /// control message withheld, the largest first, each with its
    /// provider accounts, so a definition edited on disk past the bound never
    /// ends node `id`'s link. The providers routes refuse such an edit
    /// before they save it.
    fn within_one_message(mut self, id: &str) -> Self {
        while self.told().encode().is_err() {
            let Some(largest) = self
                .providers
                .iter()
                .enumerate()
                .max_by_key(|(_, provider)| {
                    serde_json::to_vec(provider).map_or(usize::MAX, |encoded| encoded.len())
                })
                .map(|(index, _)| index)
            else {
                break;
            };
            let withheld = self.providers.remove(largest);
            self.provider_accounts
                .retain(|held| held.provider != withheld.slug);
            self.keys
                .retain(|(provider, _), _| *provider != withheld.slug);
            tracing::warn!(
                node = %id,
                provider = %withheld.slug,
                "withheld a provider whose definition makes what the hub lends too large for one link message"
            );
        }
        self
    }
}

/// Why an edit would stop the hub lending one of its custom providers to
/// the nodes that hold it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LendingBreak {
    /// Nodes would refuse the definition, for this code.
    Refused(&'static str),
    /// What these nodes are lent would no longer fit in one link message.
    TooLarge(Vec<String>),
}

/// Why the hub could no longer lend `slug` as `file` defines it to each node
/// given one of its provider accounts or its definition, whatever its tenure:
/// a definition nodes refuse, or one that pushes what a holder is lent
/// past one control message. `None` while no node holds it, or for a
/// provider that is not one of the hub's own custom ones.
pub(crate) fn lending_break(
    links: &LinkHub,
    slug: &str,
    file: &ProvidersFile,
) -> Result<Option<LendingBreak>, String> {
    breaks_lending(links, slug, slug, file)
}

/// Why the hub could no longer lend its custom provider `from` once
/// renamed to `to` in `file`, as [`lending_break`] tells for an edit.
pub(crate) fn rename_lending_break(
    links: &LinkHub,
    from: &str,
    to: &str,
    file: &ProvidersFile,
) -> Result<Option<LendingBreak>, String> {
    let mut renamed = file.clone();
    renamed
        .rename_provider(from, to, None)
        .map_err(|error| error.to_string())?;
    breaks_lending(links, from, to, &renamed)
}

/// Why the hub could no longer lend `held`, as `file` defines it under
/// `slug`, to each node given one of its accounts.
fn breaks_lending(
    links: &LinkHub,
    held: &str,
    slug: &str,
    file: &ProvidersFile,
) -> Result<Option<LendingBreak>, String> {
    let holders: Vec<(String, Given)> = links
        .hub_provider_accounts
        .read()
        .map_err(|error| error.to_string())?
        .nodes
        .into_iter()
        .filter(|(_, given)| {
            given
                .assigned
                .iter()
                .any(|assigned| assigned.provider == held)
        })
        .collect();
    if holders.is_empty() {
        return Ok(None);
    }
    let exports = Exports::of(file);
    if let Some(code) = exports.refusal(slug) {
        return Ok(Some(LendingBreak::Refused(code)));
    }
    let endpoints = EndpointExports::read(&links.store).map_err(|error| error.redacted())?;
    let too_large: Vec<String> = holders
        .into_iter()
        .filter(|(id, given)| {
            let assigned: Vec<Assignment> = given
                .assigned
                .iter()
                .map(|assigned| Assignment {
                    provider: if assigned.provider == held {
                        slug.to_owned()
                    } else {
                        assigned.provider.clone()
                    },
                    ..assigned.clone()
                })
                .collect();
            !fits(
                &assigned,
                &exports,
                endpoints.lendable_all(&given.endpoints),
                lendable_mcp(links, id, &given.mcp),
                lendable_variables(links, id, &given.variables),
            )
        })
        .map(|(id, _)| id)
        .collect();
    Ok((!too_large.is_empty()).then_some(LendingBreak::TooLarge(too_large)))
}

/// What node `id` may use now, as its links tell it: nothing while this
/// hub does not manage it. Read while no edit of the provider accounts or
/// endpoints is under way, as a rename renames the definition first and
/// what is lent of it after, so a read between the two would list it under
/// neither name, and its nodes would lose the origin they follow it by.
pub(super) fn lent_to(links: &LinkHub, id: &str) -> Result<Lending, Failure> {
    let Some(tenure) = managed_in(links, id)? else {
        return Ok(Lending::default());
    };
    let editing = || Failure::Unreadable(EDIT_UNDER_WAY.to_owned());
    let _provider_accounts = share_provider_account_edits(&links.store)
        .map_err(|error| Failure::Unreadable(error.to_string()))?
        .ok_or_else(editing)?;
    let _endpoints = share_endpoints(&links.store)
        .map_err(|error| Failure::Unreadable(error.to_string()))?
        .ok_or_else(editing)?;
    let (_, given) = links.hub_provider_accounts.given(id, Some(&tenure))?;
    let (assigned, endpoints, mcp, variables) = given.map_or_else(Default::default, |given| {
        (given.assigned, given.endpoints, given.mcp, given.variables)
    });
    let mut lending = Lending {
        tenure: Some(tenure),
        mcp: lendable_mcp(links, id, &mcp),
        variables: lendable_variables(links, id, &variables),
        ..Lending::default()
    };
    let stored = vault(&links.store)?;
    let exports = Exports::read()?;
    for held in assigned {
        let Some(provider_account) = stored.iter().find(|provider_account| {
            unlendable(provider_account, &exports).is_none()
                && Assignment::of(provider_account) == held
        }) else {
            continue;
        };
        if let Some(digest) = &provider_account.key_digest {
            lending.keys.insert(
                (held.provider.clone(), held.provider_account.to_string()),
                digest.clone(),
            );
        }
        lending.provider_accounts.push(HubProviderAccount {
            provider: held.provider,
            provider_account: held.provider_account.to_string(),
            kind: wire_kind(provider_account.kind),
            origin: provider_account.origin.clone(),
        });
    }
    let origins = links.hub_provider_accounts.provider_origins()?;
    lending.providers = definitions(&lending.provider_accounts, &exports, |slug| {
        origins.get(slug).cloned()
    });
    let endpoint_exports = EndpointExports::read(&links.store)?;
    let mut endpoint_origins = links.hub_provider_accounts.endpoint_origins()?;
    for held in endpoints {
        if let Some((endpoint, digest)) = endpoint_exports.lendable(&held) {
            if let Some(digest) = digest {
                lending.keys.insert(
                    (held.class.as_str().to_owned(), held.name.clone()),
                    digest.to_owned(),
                );
            }
            lending.endpoints.push(HubEndpoint {
                origin: endpoint_origins.remove(&(held.class, held.name)),
                ..endpoint.clone()
            });
        }
    }
    Ok(lending.within_one_message(id))
}

/// What node `id` may use of the hub's MCP servers in `tenure`, read apart
/// from the rest it lends, so a hub whose provider accounts or `providers.toml`
/// cannot be read still withdraws a server it no longer lends.
pub(super) fn lent_mcp_alone(
    links: &LinkHub,
    id: &str,
    tenure: &Locator,
) -> Result<Vec<HubMcpServer>, Failure> {
    let held = links.hub_provider_accounts.mcp(id, Some(tenure))?;
    Ok(lendable_mcp(links, id, &held))
}

/// The definitions of `held` the hub may lend node `id` now, none while its
/// `mcp.toml` does not load.
fn lendable_mcp(links: &LinkHub, id: &str, held: &[McpHeld]) -> Vec<HubMcpServer> {
    if held.is_empty() {
        return Vec::new();
    }
    match McpExports::read(links) {
        Ok(exports) => exports.lendable_all(held),
        Err(error) => {
            tracing::warn!(node = %id, %error, "lent no MCP server: the hub's mcp.toml did not load");
            Vec::new()
        }
    }
}

/// What node `id` is told of `held`, the shell variables it was given that
/// the hub still keeps, none while its lent environment does not load.
fn lendable_variables(links: &LinkHub, id: &str, held: &[String]) -> Vec<HubVariable> {
    if held.is_empty() {
        return Vec::new();
    }
    match links.lent_env.read() {
        Ok(env) => env.wire(&links.auth, held),
        Err(error) => {
            tracing::warn!(node = %id, %error, "lent no shell variable: the hub's lent environment did not load");
            Vec::new()
        }
    }
}

/// What node `id` is told of the shell variables it was given in `tenure`.
pub(super) fn lent_variables(
    links: &LinkHub,
    id: &str,
    tenure: Option<&Locator>,
) -> Result<Vec<HubVariable>, Failure> {
    let held = links.hub_provider_accounts.variables(id, tenure)?;
    Ok(lendable_variables(links, id, &held))
}

/// The definitions of the MCP servers node `id` was given in `tenure`
/// that the hub may lend now.
pub(super) fn lent_mcp(
    links: &LinkHub,
    id: &str,
    tenure: Option<&Locator>,
) -> Result<Vec<HubMcpServer>, Failure> {
    let held = links.hub_provider_accounts.mcp(id, tenure)?;
    if held.is_empty() {
        return Ok(Vec::new());
    }
    Ok(McpExports::read(links)?.lendable_all(&held))
}

/// Why the hub may not lend `provider_account`: a Copilot token its own GitHub
/// sign-in did not get, or a custom provider whose definition may not
/// leave the hub. `None` when it may.
pub(super) fn unlendable(
    provider_account: &VaultProviderAccount,
    exports: &Exports,
) -> Option<&'static str> {
    if provider_account.leasable {
        exports.refusal(&provider_account.provider)
    } else {
        Some(UNLENDABLE_TOKEN)
    }
}

fn wire_kind(kind: HubProviderAccountKind) -> WireKind {
    match kind {
        HubProviderAccountKind::Subscription => WireKind::Subscription,
        HubProviderAccountKind::ApiKey => WireKind::ApiKey,
        HubProviderAccountKind::Keyless => WireKind::Keyless,
    }
}

/// The definition of each of the hub's own custom providers that one of
/// `provider_accounts` belongs to, which a node needs to use it, with the
/// origin `origin` gives it.
fn definitions(
    provider_accounts: &[HubProviderAccount],
    exports: &Exports,
    origin: impl Fn(&str) -> Option<String>,
) -> Vec<HubProvider> {
    let slugs: BTreeSet<&str> = provider_accounts
        .iter()
        .map(|provider_account| provider_account.provider.as_str())
        .collect();
    slugs
        .into_iter()
        .filter_map(|slug| {
            Some(HubProvider {
                origin: origin(slug),
                ..exports.definition(slug)?.clone()
            })
        })
        .collect()
}

/// A digest of `id`, under `domain`, that tells a node nothing more of it.
fn wire_origin(domain: &[u8], id: &Locator) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(id.0);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The tenure in which each paired node lets this hub manage it, as it
/// last told.
pub(super) fn tenures(links: &LinkHub) -> Result<Tenures, LinkError> {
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

/// Whether node `id`'s list of `assigned`, `endpoints`, `mcp`, and
/// `variables` fits in one control message, with each provider account told as the
/// kind that takes the most room, so a change of kind never pushes it over.
pub(super) fn fits(
    assigned: &[Assignment],
    exports: &Exports,
    endpoints: Vec<HubEndpoint>,
    mcp: Vec<HubMcpServer>,
    variables: Vec<HubVariable>,
) -> bool {
    let provider_accounts: Vec<HubProviderAccount> = assigned
        .iter()
        .map(|held| HubProviderAccount {
            provider: held.provider.clone(),
            provider_account: held.provider_account.to_string(),
            kind: WireKind::Subscription,
            origin: Some(MEASURED_ORIGIN.repeat(ORIGIN_LENGTH)),
        })
        .collect();
    let providers = definitions(&provider_accounts, exports, |_| {
        Some(MEASURED_ORIGIN.repeat(ORIGIN_LENGTH))
    });
    let endpoints: Vec<HubEndpoint> = endpoints
        .into_iter()
        .map(|endpoint| HubEndpoint {
            origin: Some(MEASURED_ORIGIN.repeat(ORIGIN_LENGTH)),
            ..endpoint
        })
        .collect();
    providers.len() <= MAX_HUB_PROVIDERS
        && endpoints.len() <= MAX_HUB_ENDPOINTS
        && mcp.len() <= MAX_HUB_MCP_SERVERS
        && variables.len() <= MAX_HUB_VARIABLES
        && Message::HubLending {
            tenure: Some(MEASURED_TENURE),
            provider_accounts,
            providers,
            endpoints,
            mcp,
            variables,
        }
        .encode()
        .is_ok()
}

/// The name of a provider account node `id` may be lent now, with the tenure of
/// this hub's management it is lent in, or the code that refuses it.
fn may_lend(
    links: &LinkHub,
    id: &str,
    provider: &str,
    provider_account: &str,
) -> Result<(ProviderAccountName, Locator), &'static str> {
    let Some(tenure) = managed_in(links, id).ok().flatten() else {
        return Err(LEASE_NOT_MANAGING);
    };
    let name = match ProviderAccountName::new(provider_account) {
        Ok(name)
            if links
                .hub_provider_accounts
                .allows(id, &tenure, provider, provider_account) =>
        {
            name
        }
        _ => return Err(LEASE_NOT_ASSIGNED),
    };
    let exported = Exports::read().map(|exports| exports.refusal(provider).is_none());
    match (stored_leasable(&links.store, provider, &name), exported) {
        (Ok(true), Ok(true)) => Ok((name, tenure)),
        (Ok(false), _) | (_, Ok(false)) => Err(LEASE_NOT_LEASABLE),
        (Err(_), _) | (_, Err(_)) => Err(LEASE_FAILED),
    }
}

/// What the hub lends node `id` for `provider`'s `provider_account`: refused unless
/// the node may use it now. `rejected` is the token the node saw refused,
/// and `definition` the digest of the model endpoint a key lease is for.
pub(super) fn lend(
    links: &LinkHub,
    id: &str,
    provider: &str,
    provider_account: &str,
    rejected: Option<&LeasedSecret>,
    definition: Option<&str>,
) -> LeaseOutcome {
    if let Some(class) = ModelClass::of(provider) {
        return hub_endpoints::lend(links, id, class, provider_account, definition);
    }
    let refused = |code: &str| LeaseOutcome::Refused {
        code: code.to_owned(),
    };
    let mut generation = links.hub_provider_accounts.generation(id);
    let (name, tenure) = match may_lend(links, id, provider, provider_account) {
        Ok(lendable) => lendable,
        Err(code) => {
            tracing::warn!(node = %id, %provider, %provider_account, code, "refused a lease");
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
                    %provider_account,
                    kind = error.kind(),
                    status = error.status(),
                    "could not lend a hub provider account"
                );
                Lent::Failed
            }
        });
    let grant = match lent {
        Lent::Lease(Lease::Access(tokens)) => LeaseGrant::Access {
            access: LeasedSecret::new(tokens.access),
            expires_ms: tokens.expires,
            account_id: tokens.account_id,
        },
        Lent::Lease(Lease::ApiKey { key, host }) => LeaseGrant::ApiKey {
            key: LeasedSecret::new(key),
            host,
        },
        Lent::SignedOut => return refused(LEASE_SIGNED_OUT),
        Lent::Failed => return refused(LEASE_FAILED),
    };
    let lent = Assignment {
        provider: provider.to_owned(),
        provider_account: name,
        keyless: false,
    };
    loop {
        #[cfg(test)]
        links.hub_provider_accounts.paused(Pause::Granting);
        let until_ms = now_millis().saturating_add(LEASE_TERM.as_millis() as u64);
        if links.hub_provider_accounts.note_grant(
            id,
            generation,
            Granted::ProviderAccount(lent.clone()),
            tenure.clone(),
            until_ms,
        ) {
            return LeaseOutcome::Granted { grant, tenure };
        }
        generation = links.hub_provider_accounts.generation(id);
        let code = match may_lend(links, id, provider, provider_account) {
            Ok((_, still)) if still == tenure => continue,
            Ok(_) => LEASE_NOT_MANAGING,
            Err(code) => code,
        };
        tracing::info!(node = %id, %provider, %provider_account, code, "withheld a lease the node lost while it was made");
        return refused(code);
    }
}

/// One of the hub's provider accounts, as a node's page lists it.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize, PartialEq))]
pub(crate) struct ListedProviderAccount {
    pub provider: String,
    /// The name the hub shows the provider by.
    pub provider_name: String,
    pub provider_account: String,
    pub kind: HubProviderAccountKind,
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
    /// What the user must know before a consumer subscription signs in on
    /// more than one machine, while this one is lent to the node and to
    /// another.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct HubProviderAccountsReply {
    pub revision: String,
    /// Whether this hub manages the node, without which it lends it nothing.
    pub managed: bool,
    /// Every provider account the hub stores, and provider accounts the node was given that
    /// the hub no longer stores, which it cannot lease.
    pub provider_accounts: Vec<ListedProviderAccount>,
    /// The hub's custom providers the node last refused, with why.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<RefusedProvider>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Replace {
    assigned: Vec<Assignment>,
}

/// Makes a provider account rename this process makes in the state whose
/// serve directory is `serve_directory` move what `store` lends at once, so
/// its links tell their nodes the new name.
pub(super) fn serve_renames(serve_directory: &Path, store: &Arc<HubProviderAccountsStore>) {
    let mut served = SERVED.lock().unwrap_or_else(PoisonError::into_inner);
    served.retain(|(_, served)| served.strong_count() > 0);
    served.push((serve_directory.to_path_buf(), Arc::downgrade(store)));
}

fn served(serve_directory: &Path) -> Option<Arc<HubProviderAccountsStore>> {
    SERVED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .rev()
        .find(|(directory, _)| directory == serve_directory)
        .and_then(|(_, store)| store.upgrade())
}

/// Moves what a hub lends of a provider account renamed on its machine:
/// through the store this process serves the state with, or else in the
/// file, which the hub serving it reads again before it next tells a node.
struct LendingFollower;

/// The store that keeps what a hub on the state `dir` lends: the one this
/// process serves it with, or else the file, under its name or the one a
/// development build gave it, `None` while neither holds any.
fn lending_store(dir: &StateDir) -> Result<Option<Arc<HubProviderAccountsStore>>, LinkError> {
    let Ok(root) = dir.for_class(StateClass::Persistent).path().canonicalize() else {
        return Ok(None);
    };
    let serve_directory = root.join(SERVE_DIRECTORY);
    if let Some(store) = served(&serve_directory) {
        return Ok(Some(store));
    }
    let kept = [
        HUB_PROVIDER_ACCOUNTS_FILE,
        RETIRED_HUB_PROVIDER_ACCOUNTS_FILE,
    ]
    .iter()
    .any(|file| serve_directory.join(file).symlink_metadata().is_ok());
    kept.then(|| HubProviderAccountsStore::open(&serve_directory).map(Arc::new))
        .transpose()
}

impl RenameFollower for LendingFollower {
    fn release(
        &self,
        dir: &StateDir,
        provider: &str,
        name: &ProviderAccountName,
    ) -> Result<(), Box<dyn Error + Send + Sync>> {
        let Some(store) = lending_store(dir)? else {
            return Ok(());
        };
        let nodes = store.release_provider_account(provider, name)?;
        if !nodes.is_empty() {
            tracing::warn!(
                %provider,
                provider_account = %name,
                nodes = nodes.len(),
                "took a provider account name no account goes by off the nodes given it, before a rename gives it to another"
            );
        }
        Ok(())
    }

    fn follow(
        &self,
        dir: &StateDir,
        provider: &str,
        from: &ProviderAccountName,
        to: &ProviderAccountName,
    ) -> Result<(), Box<dyn Error + Send + Sync>> {
        let Some(store) = lending_store(dir)? else {
            return Ok(());
        };
        let nodes = store.move_provider_account(provider, from, to)?;
        if !nodes.is_empty() {
            tracing::info!(
                %provider,
                %from,
                %to,
                nodes = nodes.len(),
                "moved what the hub lends to a renamed provider account"
            );
        }
        Ok(())
    }

    fn follow_provider(
        &self,
        dir: &StateDir,
        from: &str,
        to: &str,
    ) -> Result<(), Box<dyn Error + Send + Sync>> {
        let Some(store) = lending_store(dir)? else {
            return Ok(());
        };
        let nodes = store.move_provider(from, to)?;
        if !nodes.is_empty() {
            tracing::info!(
                %from,
                %to,
                nodes = nodes.len(),
                "moved what the hub lends to a renamed provider"
            );
        }
        Ok(())
    }

    fn release_provider(
        &self,
        dir: &StateDir,
        slug: &str,
    ) -> Result<(), Box<dyn Error + Send + Sync>> {
        let Some(store) = lending_store(dir)? else {
            return Ok(());
        };
        let nodes = store.release_provider(slug)?;
        if !nodes.is_empty() {
            tracing::warn!(
                provider = %slug,
                nodes = nodes.len(),
                "took a provider slug the hub defines no provider by off the nodes given it, before a rename gives it to another"
            );
        }
        Ok(())
    }
}

impl EndpointLending for LendingFollower {
    fn release_endpoint(
        &self,
        dir: &StateDir,
        class: EndpointClass,
        name: &str,
    ) -> Result<(), Box<dyn Error + Send + Sync>> {
        let Some(store) = lending_store(dir)? else {
            return Ok(());
        };
        let nodes = store.release_endpoint(wire_class(class), name)?;
        if !nodes.is_empty() {
            tracing::warn!(
                class = wire_class(class).as_str(),
                endpoint = %name,
                nodes = nodes.len(),
                "took a model endpoint the hub no longer defines off the nodes given it"
            );
        }
        Ok(())
    }

    fn follow_endpoint(
        &self,
        dir: &StateDir,
        class: EndpointClass,
        from: &str,
        to: &str,
    ) -> Result<(), Box<dyn Error + Send + Sync>> {
        let Some(store) = lending_store(dir)? else {
            return Ok(());
        };
        let nodes = store.move_endpoint(wire_class(class), from, to)?;
        if !nodes.is_empty() {
            tracing::info!(
                class = wire_class(class).as_str(),
                %from,
                %to,
                nodes = nodes.len(),
                "moved what the hub lends to a renamed model endpoint"
            );
        }
        Ok(())
    }
}

/// Makes every provider account, custom provider, and model endpoint
/// rename this process makes move what a hub on this machine lends of it.
pub fn follow_provider_account_renames() {
    install_rename_follower(Arc::new(LendingFollower));
    install_endpoint_lending(Arc::new(LendingFollower));
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(HUB_PROVIDER_ACCOUNTS_PATH, get(read).put(replace))
        .route(FLEET_PROVIDER_ACCOUNTS_PATH, get(fleet))
        .route(FLEET_REFRESH_PATH, post(refresh_fleet))
        .route(HUB_PROVIDERS_PATH, post(hub_providers::add))
}

/// The share of quota left below which the hub's switching prefers another
/// account of the provider, and below which it leaves one.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(Deserialize, PartialEq))]
pub(crate) struct Thresholds {
    pub windows: Option<Vec<QuotaWindowName>>,
    pub switch_below: u8,
    pub prefer_below: u8,
}

fn lend_only(config: &ProvidersConfig, provider_account: &VaultProviderAccount) -> bool {
    config
        .get(&provider_account.provider)
        .is_some_and(|definition| {
            definition.accounts.iter().any(|entry| {
                entry.lend_only && entry.name == provider_account.provider_account.as_str()
            })
        })
}

fn thresholds(config: &ProvidersConfig, provider: &str) -> Thresholds {
    let switching = config
        .get(provider)
        .and_then(|definition| definition.switching.clone())
        .unwrap_or_default();
    Thresholds {
        windows: switching.windows,
        switch_below: switching.switch_below,
        prefer_below: switching.prefer_below,
    }
}

/// One of the hub's provider accounts across the fleet: the nodes that may use it,
/// and each one's latest quota reading, never added together.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct FleetProviderAccount {
    pub provider: String,
    pub provider_name: String,
    pub provider_account: String,
    pub kind: HubProviderAccountKind,
    pub leasable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unlendable: Option<String>,
    /// The hub's own sessions never use it.
    pub lend_only: bool,
    pub nodes: Vec<String>,
    pub readings: Vec<NodeReading>,
    /// What the hub itself last read of a subscription's quota.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hub_reading: Option<HubReading>,
    #[serde(flatten)]
    pub thresholds: Thresholds,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// What the user must know before this consumer subscription is lent
    /// to more than one node.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sharing_warning: Option<String>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct FleetReply {
    pub provider_accounts: Vec<FleetProviderAccount>,
    /// The hub is reading its subscriptions' quota, from before it lists
    /// them until the last provider answers.
    pub refreshing: bool,
}

/// `GET /api/hub-provider-accounts`: every provider account the hub stores, which nodes may
/// use it, what each of them last read of its quota, and what the hub read
/// of a subscription's itself.
async fn fleet(State(state): State<Arc<AppState>>) -> Response {
    let links = match super::api::links(&state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    let quota = Arc::clone(&state.vault_quota);
    let answered = blocking(move || -> Result<FleetReply, Failure> {
        let mut readings = links.hub_provider_accounts.readings();
        let assigned = links.hub_provider_accounts.current(&tenures(&links)?)?;
        let config = ProvidersConfig::load();
        let exports = Exports::read()?;
        let now_ms = now_millis();
        let provider_accounts = vault(&links.store)?
            .into_iter()
            .map(|provider_account| {
                let key = Assignment::of(&provider_account);
                let unlendable = unlendable(&provider_account, &exports);
                FleetProviderAccount {
                    provider_name: provider_display_name(&provider_account.provider, &config),
                    lend_only: lend_only(&config, &provider_account),
                    nodes: assigned
                        .iter()
                        .filter(|(_, held)| held.contains(&key))
                        .map(|(node, _)| node.clone())
                        .collect(),
                    readings: readings.remove(&key).unwrap_or_default(),
                    hub_reading: (provider_account.kind == HubProviderAccountKind::Subscription)
                        .then(|| quota.reading(&key, now_ms)),
                    thresholds: thresholds(&config, &provider_account.provider),
                    base_url: base_url(&exports, &provider_account.provider),
                    sharing_warning: (provider_account.kind
                        == HubProviderAccountKind::Subscription)
                        .then(|| shared_subscription_warning(&provider_account.provider))
                        .flatten()
                        .map(str::to_owned),
                    leasable: unlendable.is_none(),
                    unlendable: unlendable.map(str::to_owned),
                    provider: provider_account.provider,
                    provider_account: provider_account.provider_account.to_string(),
                    kind: provider_account.kind,
                }
            })
            .collect();
        Ok(FleetReply {
            provider_accounts,
            refreshing: quota.refreshing()
                || links.hub_provider_accounts.awaiting_reports(Instant::now()),
        })
    })
    .await;
    match answered {
        Ok(Ok(reply)) => Json(reply).into_response(),
        Ok(Err(failure)) => failure.into_response(),
        Err(error) => unreadable(&error),
    }
}

/// `POST /api/hub-provider-accounts/refresh`: asks the provider of every
/// subscription the hub stores for its quota, and each node it manages that
/// may use one of them to read its own, and answers before they do. A
/// request while a refresh reads or asks joins it.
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
    let listing = Arc::clone(&links);
    let listed = blocking(move || -> Result<_, Failure> {
        let subscriptions: Vec<Assignment> = vault(&listing.store)?
            .into_iter()
            .filter(|provider_account| {
                provider_account.kind == HubProviderAccountKind::Subscription
            })
            .map(|provider_account| Assignment::of(&provider_account))
            .collect();
        let lessees = lessees(
            listing
                .hub_provider_accounts
                .borrowed(&tenures(&listing)?, now_millis()),
            &subscriptions,
        );
        Ok((subscriptions, lessees))
    })
    .await;
    let (subscriptions, lessees) = match listed {
        Ok(Ok(listed)) => listed,
        Ok(Err(failure)) => return failure.into_response(),
        Err(error) => return unreadable(&error),
    };
    tracing::info!(
        acting = ?principal.acting(),
        provider_accounts = subscriptions.len(),
        nodes = lessees.len(),
        "asked for the hub's own quota readings and its nodes'"
    );
    let deadlines = state.vault_quota.deadlines.clone();
    links
        .hub_provider_accounts
        .await_reports(&lessees, Instant::now() + deadlines.report);
    let refresh = Arc::new(refresh);
    let reading = Arc::clone(&refresh);
    task::spawn_blocking(move || reading.run(&store, subscriptions));
    let caller = Caller {
        principal: Some(principal),
        same_origin: true,
        session: None,
    };
    tokio::spawn(async move {
        ask_each(lessees, |node| {
            ask_to_read(&state, &links, caller.clone(), node, deadlines.ask)
        })
        .await;
        drop(refresh);
    });
    StatusCode::ACCEPTED.into_response()
}

/// The nodes `borrowed` says hold a lease of any of `subscriptions`, which
/// read its quota for the hub as they use it.
pub(super) fn lessees(
    borrowed: BTreeMap<String, Vec<Assignment>>,
    subscriptions: &[Assignment],
) -> Vec<String> {
    borrowed
        .into_iter()
        .filter(|(_, held)| {
            held.iter()
                .any(|provider_account| subscriptions.contains(provider_account))
        })
        .map(|(node, _)| node)
        .collect()
}

/// Runs `ask` for each of `nodes`, [`NODES_AT_ONCE`] at a time.
pub(super) async fn ask_each<Asked: Future<Output = ()>>(
    nodes: Vec<String>,
    ask: impl FnMut(String) -> Asked,
) {
    stream::iter(nodes)
        .for_each_concurrent(NODES_AT_ONCE, ask)
        .await;
}

/// Asks `node` to read its subscriptions' quota again `within` its
/// deadline, for `caller`, which it tells the hub as it reads a hub
/// provider account's. A node that does not start is no longer awaited.
async fn ask_to_read(
    state: &AppState,
    links: &LinkHub,
    caller: Caller,
    node: String,
    within: Duration,
) {
    let reply = post_to_node(
        &state.nodes,
        caller,
        &node,
        PROVIDER_ACCOUNTS_REFRESH_PATH,
        within,
    )
    .await;
    if reply.status() != StatusCode::ACCEPTED {
        tracing::info!(%node, status = %reply.status(), "a node did not start reading its quota");
        links.hub_provider_accounts.stop_awaiting(&node);
    }
}

pub(super) fn unreadable(error: &dyn Display) -> Response {
    tracing::error!(%error, "could not read the hub's provider accounts");
    refused(
        StatusCode::INTERNAL_SERVER_ERROR,
        UNREADABLE,
        UNREADABLE_KIND,
    )
}

/// Why a request got no list.
#[derive(Debug)]
pub(super) enum Failure {
    NoNode,
    Stale,
    UnknownProviderAccount,
    NotManaging,
    /// Why, as [`unlendable`] says it.
    NotLeasable(&'static str),
    UnknownEndpoint,
    /// Why, as [`EndpointExports`] says it.
    EndpointNotLendable(&'static str),
    TooMany,
    Unreadable(String),
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        match self {
            Self::NoNode => refused(StatusCode::NOT_FOUND, NO_NODE, NO_NODE_KIND),
            Self::Stale => refused(StatusCode::PRECONDITION_FAILED, STALE, STALE_KIND),
            Self::UnknownProviderAccount => refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                UNKNOWN_PROVIDER_ACCOUNT,
                UNKNOWN_PROVIDER_ACCOUNT_KIND,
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
            Self::UnknownEndpoint => refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                UNKNOWN_ENDPOINT,
                UNKNOWN_ENDPOINT_KIND,
            ),
            Self::EndpointNotLendable(reason) => refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                hub_endpoints::unlendable_message(reason),
                reason,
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

impl From<LibraryStoreError> for Failure {
    fn from(error: LibraryStoreError) -> Self {
        Self::Unreadable(error.to_string())
    }
}

impl From<LentEnvError> for Failure {
    fn from(error: LentEnvError) -> Self {
        Self::Unreadable(error.to_string())
    }
}

impl From<ProvidersFileError> for Failure {
    fn from(error: ProvidersFileError) -> Self {
        Self::Unreadable(error.redacted())
    }
}

impl From<LinkError> for Failure {
    fn from(error: LinkError) -> Self {
        Self::Unreadable(error.to_string())
    }
}

impl From<McpFileError> for Failure {
    fn from(error: McpFileError) -> Self {
        match error {
            McpFileError::Invalid { path, .. } => {
                Self::Unreadable(format!("{} does not parse", path.display()))
            }
            error => Self::Unreadable(error.to_string()),
        }
    }
}

impl From<caudra_providers::AgentError> for Failure {
    fn from(error: caudra_providers::AgentError) -> Self {
        Self::Unreadable(error.to_string())
    }
}

/// `GET /api/nodes/{id}/hub-provider-accounts`.
async fn read(State(state): State<Arc<AppState>>, UrlPath(id): UrlPath<String>) -> Response {
    let id = canonical_id::<Node>(&id);
    let links = match super::api::links(&state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    answer(blocking(move || listing(&links, &id)).await)
}

/// `PUT /api/nodes/{id}/hub-provider-accounts` with `If-Match`: replaces the
/// provider accounts node `id` may use. Each link of the node hears of it at once,
/// and a provider account it lost takes its lease with it.
async fn replace(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let id = canonical_id::<Node>(&id);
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
            let _turn = links.granting();
            known_node(&links, &id)?;
            let tenure = managed_in(&links, &id)?;
            if !assigned.is_empty() && tenure.is_none() {
                return Err(Failure::NotManaging);
            }
            let stored = vault(&links.store)?;
            let exports = Exports::read()?;
            for wanted in &assigned {
                let provider_account = stored
                    .iter()
                    .find(|provider_account| Assignment::of(provider_account) == *wanted)
                    .ok_or(Failure::UnknownProviderAccount)?;
                if let Some(reason) = unlendable(provider_account, &exports) {
                    return Err(Failure::NotLeasable(reason));
                }
            }
            let (_, endpoints) = links
                .hub_provider_accounts
                .endpoints(&id, tenure.as_ref())?;
            let endpoints = EndpointExports::read(&links.store)?.lendable_all(&endpoints);
            let mcp = lent_mcp(&links, &id, tenure.as_ref())?;
            let variables = lent_variables(&links, &id, tenure.as_ref())?;
            if !fits(&assigned, &exports, endpoints, mcp, variables) {
                return Err(Failure::TooMany);
            }
            let count = assigned.len();
            links
                .hub_provider_accounts
                .replace(&id, expected, tenure.as_ref(), assigned)?
                .ok_or(Failure::Stale)?;
            tracing::info!(
                acting = ?principal.acting(),
                node = %id,
                provider_accounts = count,
                "changed which hub provider accounts a node may use"
            );
            listing(&links, &id)
        })
        .await,
    )
}

fn answer(answered: Result<Result<HubProviderAccountsReply, Failure>, LinkError>) -> Response {
    match answered {
        Ok(Ok(reply)) => with_etag(&reply.revision.clone(), Json(reply)),
        Ok(Err(failure)) => failure.into_response(),
        Err(error) => unreadable(&error),
    }
}

pub(super) fn known_node(links: &LinkHub, id: &str) -> Result<(), Failure> {
    links
        .pairing
        .registry
        .list()?
        .iter()
        .any(|node| node.id == id && node.revoked_at.is_none())
        .then_some(())
        .ok_or(Failure::NoNode)
}

fn listing(links: &LinkHub, id: &str) -> Result<HubProviderAccountsReply, Failure> {
    known_node(links, id)?;
    let tenures = tenures(links)?;
    let (revision, assigned) = links.hub_provider_accounts.assigned(id, tenures.get(id))?;
    let shared = links.hub_provider_accounts.shared(id, &tenures)?;
    let stored = vault(&links.store)?;
    let readings = links.hub_provider_accounts.readings();
    let config = ProvidersConfig::load();
    let exports = Exports::read()?;
    let usage = |key: &Assignment| {
        readings
            .get(key)
            .and_then(|readings| readings.iter().find(|reading| reading.node == id))
            .cloned()
    };
    let mut provider_accounts: Vec<ListedProviderAccount> = stored
        .iter()
        .map(|provider_account| {
            listed(
                provider_account,
                &assigned,
                &shared,
                usage,
                &config,
                &exports,
            )
        })
        .collect();
    provider_accounts.extend(
        assigned
            .iter()
            .filter(|held| {
                !stored
                    .iter()
                    .any(|provider_account| Assignment::of(provider_account) == **held)
            })
            .map(|held| ListedProviderAccount {
                provider: held.provider.clone(),
                provider_name: provider_display_name(&held.provider, &config),
                provider_account: held.provider_account.to_string(),
                kind: if held.keyless {
                    HubProviderAccountKind::Keyless
                } else {
                    HubProviderAccountKind::ApiKey
                },
                leasable: true,
                unlendable: None,
                assigned: true,
                shared_with: shared.get(held).copied().unwrap_or_default(),
                usage: usage(held),
                thresholds: thresholds(&config, &held.provider),
                base_url: base_url(&exports, &held.provider),
                warning: None,
            }),
    );
    Ok(HubProviderAccountsReply {
        revision: revision.to_string(),
        managed: tenures.contains_key(id),
        provider_accounts,
        refused: links.hub_provider_accounts.refused(id).providers,
    })
}

fn listed(
    provider_account: &VaultProviderAccount,
    assigned: &[Assignment],
    shared: &BTreeMap<Assignment, usize>,
    usage: impl Fn(&Assignment) -> Option<NodeReading>,
    config: &ProvidersConfig,
    exports: &Exports,
) -> ListedProviderAccount {
    let key = Assignment::of(provider_account);
    let unlendable = unlendable(provider_account, exports);
    let (assigned, shared_with) = (
        assigned.contains(&key),
        shared.get(&key).copied().unwrap_or_default(),
    );
    let warning = (assigned
        && shared_with > 0
        && provider_account.kind == HubProviderAccountKind::Subscription)
        .then(|| shared_subscription_warning(&provider_account.provider))
        .flatten()
        .map(str::to_owned);
    ListedProviderAccount {
        provider: provider_account.provider.clone(),
        provider_name: provider_display_name(&provider_account.provider, config),
        provider_account: provider_account.provider_account.to_string(),
        kind: provider_account.kind,
        leasable: unlendable.is_none(),
        unlendable: unlendable.map(str::to_owned),
        assigned,
        shared_with,
        usage: usage(&key),
        thresholds: thresholds(config, &provider_account.provider),
        base_url: base_url(exports, &provider_account.provider),
        warning,
    }
}

/// What the user must know while a subscription of `provider` signs in on
/// more than one machine.
fn shared_subscription_warning(provider: &str) -> Option<&'static str> {
    if provider == SHARED_WARNING_PROVIDER {
        LoginRequest::Subscription(Subscription::Anthropic).notice()
    } else {
        CopilotIdentity::from_slug(provider).map(|_| COPILOT_SHARED_WARNING)
    }
}

/// Where requests to `provider` go when it is one of the hub's own custom
/// providers whose definition may leave the hub.
fn base_url(exports: &Exports, provider: &str) -> Option<String> {
    exports
        .definition(provider)
        .map(|defined| defined.base_url.clone())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;

    use caudra_agent::named_endpoints::EndpointLending;
    use caudra_link::control::HUB_PROVIDER_VERSION;
    use caudra_providers::provider_accounts::RenameFollower;
    use caudra_storage::provider_accounts::ProviderAccountName;
    use caudra_storage::{StateClass, StateDir};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        Assignment, EndpointClass, Given, Granted, HUB_PROVIDER_ACCOUNTS_FILE,
        HUB_PROVIDER_ACCOUNTS_VERSION, HubProvider, HubProviderAccount, HubProviderAccountsStore,
        Lending, LendingFollower, MAX_CONTROL_MESSAGE, MEASURED_TENURE, ModelClass, NodeReading,
        PRE_ENDPOINT_ORIGIN_HUB_PROVIDER_ACCOUNTS_VERSION,
        PRE_FIREWALL_HUB_PROVIDER_ACCOUNTS_VERSION, PRE_LIBRARY_HUB_PROVIDER_ACCOUNTS_VERSION,
        PRE_NODE_ID_HUB_PROVIDER_ACCOUNTS_VERSION, PRE_ORIGIN_HUB_PROVIDER_ACCOUNTS_VERSION,
        PRE_VARIABLES_HUB_PROVIDER_ACCOUNTS_VERSION, RETIRED_HUB_PROVIDER_ACCOUNTS_FILE, SELF_NODE,
        SERVE_DIRECTORY, Stored, WireKind, decode, encode,
    };

    const ENDPOINT_ORIGINS_FIELD: &str = "endpoint_origins";
    const LEGACY_NODE: &str = "aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo0";
    const NODE: &str = "node_38phrs88j1p40fz73ewyzqpehv";
    const OTHER_NODE: &str = "node_48phrs88j1p40fz73ewyzqpehv";
    const IDLE_NODE: &str = "node_58phrs88j1p40fz73ewyzqpehv";
    const ENTRY: &str = "lib_38phrs88j1p40fz73ewyzqpehv";
    const FIREWALL_PROFILE: &str = "fwp_38phrs88j1p40fz73ewyzqpehv";
    const SPARE: &str = "spare";
    const RENAMED: &str = "team";
    const SMALL: &str = "small";
    const LARGE: &str = "large";
    const MEDIUM: &str = "medium";
    const PROVIDER_ACCOUNT: &str = "work";
    const DIGEST: &str = "digest";
    const PROTOCOL: &str = "openai";
    const BASE_URL: &str = "http://127.0.0.1:8080/v1";

    fn provider(slug: &str, name: String) -> HubProvider {
        HubProvider {
            version: HUB_PROVIDER_VERSION,
            slug: slug.to_owned(),
            name,
            protocol: PROTOCOL.to_owned(),
            base_url: BASE_URL.to_owned(),
            discover_models: true,
            default_model: None,
            purposes: BTreeMap::new(),
            model_defaults: None,
            model_list: Vec::new(),
            origin: None,
            unknown: BTreeMap::new(),
        }
    }

    fn provider_account(provider: &str) -> HubProviderAccount {
        HubProviderAccount {
            provider: provider.to_owned(),
            provider_account: PROVIDER_ACCOUNT.to_owned(),
            kind: WireKind::ApiKey,
            origin: None,
        }
    }

    fn assignment(provider: &str, name: &str) -> Assignment {
        Assignment {
            provider: provider.to_owned(),
            provider_account: ProviderAccountName::new(name).unwrap(),
            keyless: false,
        }
    }

    fn reading() -> NodeReading {
        NodeReading {
            node: NODE.to_owned(),
            observed_at_ms: 0,
            windows: Vec::new(),
        }
    }

    /// Each node that held the renamed provider account holds it by its new
    /// name, where it held it, with what it last read of its quota and
    /// without its lease, and a node that already held the new name holds it
    /// once.
    #[test]
    fn a_rename_moves_every_nodes_assignment_and_reading() {
        let dir = TempDir::new().unwrap();
        let store = HubProviderAccountsStore::open(dir.path()).unwrap();
        let given = [
            (
                NODE,
                vec![
                    assignment(SMALL, PROVIDER_ACCOUNT),
                    assignment(SMALL, SPARE),
                ],
            ),
            (
                OTHER_NODE,
                vec![
                    assignment(SMALL, PROVIDER_ACCOUNT),
                    assignment(SMALL, RENAMED),
                ],
            ),
            (IDLE_NODE, vec![assignment(LARGE, PROVIDER_ACCOUNT)]),
        ];
        for (node, assigned) in &given {
            let revision = store.revision().unwrap();
            store
                .replace(node, revision, Some(&MEASURED_TENURE), assigned.clone())
                .unwrap()
                .unwrap();
        }
        store.note_reading(NODE, assignment(SMALL, PROVIDER_ACCOUNT), reading());
        let lent = Granted::ProviderAccount(assignment(SMALL, PROVIDER_ACCOUNT));
        assert!(store.note_grant(
            NODE,
            store.generation(NODE),
            lent,
            MEASURED_TENURE,
            u64::MAX
        ));
        let from = ProviderAccountName::new(PROVIDER_ACCOUNT).unwrap();
        let to = ProviderAccountName::new(RENAMED).unwrap();

        let moved = store.move_provider_account(SMALL, &from, &to).unwrap();
        let again = store.move_provider_account(SMALL, &from, &to).unwrap();

        let held = |node: &str| store.assigned(node, Some(&MEASURED_TENURE)).unwrap().1;
        assert_eq!(moved, [NODE, OTHER_NODE]);
        assert!(again.is_empty());
        assert_eq!(
            held(NODE),
            [assignment(SMALL, SPARE), assignment(SMALL, RENAMED)]
        );
        assert_eq!(held(OTHER_NODE), [assignment(SMALL, RENAMED)]);
        assert_eq!(held(IDLE_NODE), given[2].1);
        assert_eq!(
            store.readings().into_keys().collect::<Vec<_>>(),
            [assignment(SMALL, RENAMED)]
        );
        assert!(store.grants().is_empty());
    }

    /// Each node that held an account of the renamed provider holds it
    /// under the new slug, with its reading, its lease, and the provider's
    /// origin, which outlasts the store.
    #[test]
    fn a_provider_rename_moves_assignments_readings_leases_and_origin() {
        let dir = TempDir::new().unwrap();
        let store = HubProviderAccountsStore::open(dir.path()).unwrap();
        give(
            &store,
            NODE,
            vec![
                assignment(SMALL, PROVIDER_ACCOUNT),
                assignment(LARGE, PROVIDER_ACCOUNT),
            ],
        );
        give(&store, OTHER_NODE, vec![assignment(SMALL, SPARE)]);
        lend(&store, NODE, assignment(SMALL, PROVIDER_ACCOUNT));
        let origin = store.provider_origins().unwrap()[SMALL].clone();

        let moved = store.move_provider(SMALL, MEDIUM).unwrap();
        let again = store.move_provider(SMALL, MEDIUM).unwrap();

        let held = |node: &str| store.assigned(node, Some(&MEASURED_TENURE)).unwrap().1;
        assert_eq!(moved, [NODE, OTHER_NODE]);
        assert!(again.is_empty());
        assert_eq!(
            held(NODE),
            [
                assignment(LARGE, PROVIDER_ACCOUNT),
                assignment(MEDIUM, PROVIDER_ACCOUNT)
            ]
        );
        assert_eq!(held(OTHER_NODE), [assignment(MEDIUM, SPARE)]);
        assert_eq!(
            store.readings().into_keys().collect::<Vec<_>>(),
            [assignment(MEDIUM, PROVIDER_ACCOUNT)]
        );
        assert_eq!(
            store.grants().keys().cloned().collect::<Vec<_>>(),
            [(
                NODE.to_owned(),
                Granted::ProviderAccount(assignment(MEDIUM, PROVIDER_ACCOUNT))
            )]
        );
        let reopened = HubProviderAccountsStore::open(dir.path()).unwrap();
        let origins = reopened.provider_origins().unwrap();
        assert_eq!(origins.get(MEDIUM), Some(&origin));
        assert!(!origins.contains_key(SMALL));
    }

    /// A store a build from before origins wrote gives each provider a node
    /// holds an origin once, which it keeps.
    #[test]
    fn a_store_from_before_origins_gives_each_held_provider_one() {
        let dir = TempDir::new().unwrap();
        give(
            &HubProviderAccountsStore::open(dir.path()).unwrap(),
            NODE,
            vec![assignment(SMALL, PROVIDER_ACCOUNT)],
        );
        let path = dir.path().join(HUB_PROVIDER_ACCOUNTS_FILE);
        let mut old: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        old["version"] = json!(PRE_ORIGIN_HUB_PROVIDER_ACCOUNTS_VERSION);
        old.as_object_mut().unwrap().remove("origins");
        fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();

        let origins = HubProviderAccountsStore::open(dir.path())
            .unwrap()
            .provider_origins()
            .unwrap();
        let kept = HubProviderAccountsStore::open(dir.path())
            .unwrap()
            .provider_origins()
            .unwrap();

        assert_eq!(origins.keys().collect::<Vec<_>>(), [SMALL]);
        assert_eq!(origins, kept);
    }

    fn give(store: &HubProviderAccountsStore, node: &str, assigned: Vec<Assignment>) {
        let revision = store.revision().unwrap();
        store
            .replace(node, revision, Some(&MEASURED_TENURE), assigned)
            .unwrap()
            .unwrap();
    }

    fn lend(store: &HubProviderAccountsStore, node: &str, assignment: Assignment) {
        store.note_reading(node, assignment.clone(), reading());
        assert!(store.note_grant(
            node,
            store.generation(node),
            Granted::ProviderAccount(assignment),
            MEASURED_TENURE,
            u64::MAX
        ));
    }

    /// A node still given a name no account goes by loses it, with its
    /// reading and its lease, before a rename gives the name to another
    /// node's account, so it never gets the renamed secret.
    #[test]
    fn a_rename_onto_a_stale_assignment_takes_it_off_its_node_first() {
        let dir = TempDir::new().unwrap();
        let store = HubProviderAccountsStore::open(dir.path()).unwrap();
        give(&store, NODE, vec![assignment(SMALL, PROVIDER_ACCOUNT)]);
        give(
            &store,
            OTHER_NODE,
            vec![assignment(SMALL, RENAMED), assignment(SMALL, SPARE)],
        );
        lend(&store, OTHER_NODE, assignment(SMALL, RENAMED));
        let generation = store.generation(OTHER_NODE);
        let from = ProviderAccountName::new(PROVIDER_ACCOUNT).unwrap();
        let to = ProviderAccountName::new(RENAMED).unwrap();

        let released = store.release_provider_account(SMALL, &to).unwrap();
        let moved = store.move_provider_account(SMALL, &from, &to).unwrap();

        let held = |node: &str| store.assigned(node, Some(&MEASURED_TENURE)).unwrap().1;
        assert_eq!(released, [OTHER_NODE]);
        assert_eq!(moved, [NODE]);
        assert_eq!(held(NODE), [assignment(SMALL, RENAMED)]);
        assert_eq!(held(OTHER_NODE), [assignment(SMALL, SPARE)]);
        assert!(store.readings().is_empty());
        assert!(store.grants().is_empty());
        assert_ne!(store.generation(OTHER_NODE), generation);
    }

    /// A node still given an account of a provider the hub defines no more
    /// loses it, with its reading and its lease, before a provider rename
    /// gives that slug to another, so it is never lent the renamed key.
    #[test]
    fn a_provider_rename_onto_a_stale_slug_takes_it_off_its_node_first() {
        let state = TempDir::new().unwrap();
        let dir = StateDir::from_path(state.path().to_path_buf());
        let serve_directory = dir
            .for_class(StateClass::Persistent)
            .path()
            .join(SERVE_DIRECTORY);
        fs::create_dir_all(&serve_directory).unwrap();
        let store = HubProviderAccountsStore::open(&serve_directory).unwrap();
        give(&store, NODE, vec![assignment(SMALL, PROVIDER_ACCOUNT)]);
        give(
            &store,
            OTHER_NODE,
            vec![
                assignment(MEDIUM, PROVIDER_ACCOUNT),
                assignment(LARGE, PROVIDER_ACCOUNT),
            ],
        );
        lend(&store, OTHER_NODE, assignment(MEDIUM, PROVIDER_ACCOUNT));
        drop(store);

        LendingFollower.release_provider(&dir, MEDIUM).unwrap();
        LendingFollower
            .follow_provider(&dir, SMALL, MEDIUM)
            .unwrap();

        let store = HubProviderAccountsStore::open(&serve_directory).unwrap();
        let allowed = |node: &str| store.allows(node, &MEASURED_TENURE, MEDIUM, PROVIDER_ACCOUNT);
        assert!(allowed(NODE));
        assert!(!allowed(OTHER_NODE));
        assert_eq!(
            store
                .assigned(OTHER_NODE, Some(&MEASURED_TENURE))
                .unwrap()
                .1,
            [assignment(LARGE, PROVIDER_ACCOUNT)]
        );
        assert_eq!(store.holders_of(MEDIUM).unwrap(), [NODE]);
    }

    /// A node still given an endpoint the hub defines no more loses it
    /// before a rename gives that name to another, so it is never lent the
    /// renamed endpoint's key.
    #[test]
    fn an_endpoint_rename_onto_a_stale_name_takes_it_off_its_node_first() {
        let dir = TempDir::new().unwrap();
        let store = HubProviderAccountsStore::open(dir.path()).unwrap();
        let class = ModelClass::Embeddings;
        store.give_endpoint(NODE, &MEASURED_TENURE, class, SMALL);
        store.give_endpoint(OTHER_NODE, &MEASURED_TENURE, class, RENAMED);
        store.give_endpoint(OTHER_NODE, &MEASURED_TENURE, ModelClass::Decisions, RENAMED);

        let released = store.release_endpoint(class, RENAMED).unwrap();
        store.move_endpoint(class, SMALL, RENAMED).unwrap();

        assert_eq!(released, [OTHER_NODE]);
        assert!(store.allows_endpoint(NODE, &MEASURED_TENURE, class, RENAMED));
        assert!(!store.allows_endpoint(OTHER_NODE, &MEASURED_TENURE, class, RENAMED));
        assert_eq!(
            store
                .endpoint_holders(ModelClass::Decisions, RENAMED)
                .unwrap(),
            [OTHER_NODE]
        );
    }

    /// A rename made with no server running, after a development build
    /// kept the hub's lending under its old file name, moves what that
    /// file gave.
    #[test]
    fn a_rename_without_a_server_moves_the_lending_of_the_retired_file() {
        let state = TempDir::new().unwrap();
        let dir = StateDir::from_path(state.path().to_path_buf());
        let serve_directory = dir
            .for_class(StateClass::Persistent)
            .path()
            .join(SERVE_DIRECTORY);
        fs::create_dir_all(&serve_directory).unwrap();
        {
            let store = HubProviderAccountsStore::open(&serve_directory).unwrap();
            give(&store, NODE, vec![assignment(SMALL, PROVIDER_ACCOUNT)]);
        }
        fs::rename(
            serve_directory.join(HUB_PROVIDER_ACCOUNTS_FILE),
            serve_directory.join(RETIRED_HUB_PROVIDER_ACCOUNTS_FILE),
        )
        .unwrap();
        let from = ProviderAccountName::new(PROVIDER_ACCOUNT).unwrap();
        let to = ProviderAccountName::new(RENAMED).unwrap();

        LendingFollower.release(&dir, SMALL, &to).unwrap();
        LendingFollower.follow(&dir, SMALL, &from, &to).unwrap();

        let store = HubProviderAccountsStore::open(&serve_directory).unwrap();
        assert_eq!(
            store.assigned(NODE, Some(&MEASURED_TENURE)).unwrap().1,
            [assignment(SMALL, RENAMED)]
        );
        assert!(
            !serve_directory
                .join(RETIRED_HUB_PROVIDER_ACCOUNTS_FILE)
                .exists()
        );
    }

    /// A model endpoint renamed on the hub moves what each node was given
    /// of it, of its class only, with its origin, and the same rename sent
    /// again moves nothing, whether a server runs or not.
    #[test]
    fn a_rename_moves_the_endpoint_each_node_holds_with_its_origin_once() {
        let state = TempDir::new().unwrap();
        let dir = StateDir::from_path(state.path().to_path_buf());
        LendingFollower
            .follow_endpoint(&dir, EndpointClass::Embeddings, SMALL, RENAMED)
            .unwrap();
        let serve_directory = dir
            .for_class(StateClass::Persistent)
            .path()
            .join(SERVE_DIRECTORY);
        fs::create_dir_all(&serve_directory).unwrap();
        let store = HubProviderAccountsStore::open(&serve_directory).unwrap();
        for (node, class) in [
            (NODE, ModelClass::Decisions),
            (NODE, ModelClass::Embeddings),
            (OTHER_NODE, ModelClass::Embeddings),
        ] {
            store.give_endpoint(node, &MEASURED_TENURE, class, SMALL);
        }
        let origins = store.endpoint_origins().unwrap();
        let origin = |class, name: &str| origins[&(class, name.to_owned())].clone();
        let (lent, other_class) = (
            origin(ModelClass::Embeddings, SMALL),
            origin(ModelClass::Decisions, SMALL),
        );
        drop(store);

        LendingFollower
            .follow_endpoint(&dir, EndpointClass::Embeddings, SMALL, RENAMED)
            .unwrap();
        let store = HubProviderAccountsStore::open(&serve_directory).unwrap();
        let revision = store.revision().unwrap();
        let again = store
            .move_endpoint(ModelClass::Embeddings, SMALL, RENAMED)
            .unwrap();

        let holders = |class, name| store.endpoint_holders(class, name).unwrap();
        assert!(holders(ModelClass::Embeddings, SMALL).is_empty());
        assert_eq!(holders(ModelClass::Embeddings, RENAMED), [NODE, OTHER_NODE]);
        assert_eq!(holders(ModelClass::Decisions, SMALL), [NODE]);
        let origins = store.endpoint_origins().unwrap();
        assert_eq!(
            origins.get(&(ModelClass::Embeddings, RENAMED.to_owned())),
            Some(&lent)
        );
        assert_eq!(
            origins.get(&(ModelClass::Decisions, SMALL.to_owned())),
            Some(&other_class)
        );
        assert_ne!(lent, other_class);
        assert!(again.is_empty());
        assert_eq!(store.revision().unwrap(), revision);
    }

    /// A store a build from before endpoint origins wrote gives each model
    /// endpoint a node holds an origin once, which it keeps.
    #[test]
    fn a_store_from_before_endpoint_origins_gives_each_held_endpoint_one() {
        let dir = TempDir::new().unwrap();
        HubProviderAccountsStore::open(dir.path())
            .unwrap()
            .give_endpoint(NODE, &MEASURED_TENURE, ModelClass::Embeddings, SMALL);
        let path = dir.path().join(HUB_PROVIDER_ACCOUNTS_FILE);
        let mut old: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        old["version"] = json!(PRE_ENDPOINT_ORIGIN_HUB_PROVIDER_ACCOUNTS_VERSION);
        old.as_object_mut().unwrap().remove(ENDPOINT_ORIGINS_FIELD);
        fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();

        let origins = HubProviderAccountsStore::open(dir.path())
            .unwrap()
            .endpoint_origins()
            .unwrap();
        let kept = HubProviderAccountsStore::open(dir.path())
            .unwrap()
            .endpoint_origins()
            .unwrap();

        assert_eq!(
            origins.keys().collect::<Vec<_>>(),
            [&(ModelClass::Embeddings, SMALL.to_owned())]
        );
        assert_eq!(origins, kept);
    }

    /// A definition edited on disk past one control message is withheld
    /// with its provider accounts, so the node still hears the rest and its link
    /// stays up.
    #[test]
    fn a_lending_too_large_for_one_message_withholds_its_largest_provider() {
        let lending = Lending {
            provider_accounts: vec![provider_account(SMALL), provider_account(LARGE)],
            keys: [SMALL, LARGE]
                .map(|slug| {
                    (
                        (slug.to_owned(), PROVIDER_ACCOUNT.to_owned()),
                        DIGEST.to_owned(),
                    )
                })
                .into(),
            providers: vec![
                provider(SMALL, SMALL.to_owned()),
                provider(LARGE, LARGE.repeat(MAX_CONTROL_MESSAGE)),
            ],
            ..Lending::default()
        };
        assert!(lending.told().encode().is_err());

        let sent = lending.within_one_message(NODE);

        assert!(sent.told().encode().is_ok());
        assert_eq!(sent.providers, [provider(SMALL, SMALL.to_owned())]);
        assert_eq!(sent.provider_accounts, [provider_account(SMALL)]);
        assert_eq!(
            sent.keys.into_keys().collect::<Vec<_>>(),
            [(SMALL.to_owned(), PROVIDER_ACCOUNT.to_owned())]
        );
    }

    #[test_case(PRE_VARIABLES_HUB_PROVIDER_ACCOUNTS_VERSION ; "pre_variables")]
    #[test_case(PRE_NODE_ID_HUB_PROVIDER_ACCOUNTS_VERSION ; "pre_node_id")]
    fn an_older_file_keys_its_nodes_by_node_ids(version: u32) {
        let old = Stored {
            version,
            revision: 0,
            nodes: BTreeMap::from([(LEGACY_NODE.to_owned(), Given::new(MEASURED_TENURE))]),
            ..Stored::default()
        };

        let stored = decode(Some(&serde_json::to_vec(&old).unwrap())).unwrap();

        assert_eq!(stored.version, HUB_PROVIDER_ACCOUNTS_VERSION);
        assert_eq!(stored.nodes.keys().collect::<Vec<_>>(), [NODE]);
    }

    #[test]
    fn a_file_from_before_the_library_holds_no_entries() {
        let old = Stored {
            version: PRE_LIBRARY_HUB_PROVIDER_ACCOUNTS_VERSION,
            revision: 0,
            nodes: BTreeMap::from([(NODE.to_owned(), Given::new(MEASURED_TENURE))]),
            ..Stored::default()
        };

        let stored = decode(Some(&serde_json::to_vec(&old).unwrap())).unwrap();

        assert_eq!(stored.version, HUB_PROVIDER_ACCOUNTS_VERSION);
        assert!(stored.hub_library.is_empty());
        assert!(stored.nodes[NODE].library.is_empty());
    }

    /// A file stays readable by the oldest build that knows all it holds.
    #[test_case(false, false, false, false, None, PRE_LIBRARY_HUB_PROVIDER_ACCOUNTS_VERSION ; "no_entries")]
    #[test_case(true, false, false, false, None, PRE_ORIGIN_HUB_PROVIDER_ACCOUNTS_VERSION ; "a_node_holds_one")]
    #[test_case(false, true, false, false, None, PRE_ORIGIN_HUB_PROVIDER_ACCOUNTS_VERSION ; "the_hub_holds_one")]
    #[test_case(false, false, true, false, None, PRE_ENDPOINT_ORIGIN_HUB_PROVIDER_ACCOUNTS_VERSION ; "a_provider_has_an_origin")]
    #[test_case(false, false, false, true, None, PRE_FIREWALL_HUB_PROVIDER_ACCOUNTS_VERSION ; "an_endpoint_has_an_origin")]
    #[test_case(false, false, false, false, Some(NODE), HUB_PROVIDER_ACCOUNTS_VERSION ; "a_node_holds_a_firewall_profile")]
    #[test_case(false, false, false, false, Some(SELF_NODE), HUB_PROVIDER_ACCOUNTS_VERSION ; "the_hub_holds_a_firewall_profile")]
    fn a_file_is_written_at_the_oldest_version_that_holds_it(
        node_holds: bool,
        hub_holds: bool,
        has_origin: bool,
        has_endpoint_origin: bool,
        firewall_holder: Option<&str>,
        written: u32,
    ) {
        let mut given = Given::new(MEASURED_TENURE);
        if node_holds {
            given.library.push(ENTRY.to_owned());
        }
        if firewall_holder == Some(NODE) {
            given.firewall.push(FIREWALL_PROFILE.to_owned());
        }
        let mut stored = Stored {
            version: HUB_PROVIDER_ACCOUNTS_VERSION,
            revision: 0,
            nodes: BTreeMap::from([(NODE.to_owned(), given)]),
            hub_library: hub_holds.then(|| ENTRY.to_owned()).into_iter().collect(),
            hub_firewall: (firewall_holder == Some(SELF_NODE))
                .then(|| FIREWALL_PROFILE.to_owned())
                .into_iter()
                .collect(),
            origins: has_origin
                .then(|| (SMALL.to_owned(), MEASURED_TENURE))
                .into_iter()
                .collect(),
            endpoint_origins: has_endpoint_origin
                .then(|| {
                    (
                        ModelClass::Embeddings,
                        BTreeMap::from([(SMALL.to_owned(), MEASURED_TENURE)]),
                    )
                })
                .into_iter()
                .collect(),
        };

        let bytes = encode(&mut stored).unwrap();

        assert_eq!(stored.version, written);
        assert_eq!(
            decode(Some(&bytes)).unwrap().version,
            HUB_PROVIDER_ACCOUNTS_VERSION
        );
    }

    #[test]
    fn an_assignment_a_development_build_saved_as_a_credential_reads() {
        let assignment: Assignment =
            serde_json::from_value(json!({ "provider": SMALL, "credential": PROVIDER_ACCOUNT }))
                .unwrap();

        assert_eq!(assignment.provider_account.as_str(), PROVIDER_ACCOUNT);
    }
}
