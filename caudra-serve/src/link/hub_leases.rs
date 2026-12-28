//! A node's end of hub provider accounts. The hub that manages the node tells it
//! which of its provider accounts it may use, which the node keeps in
//! `link/hub-provider-accounts.json` with no secret and bound to that hub's tenure,
//! so they stay listed while the hub is unreachable and go once another hub
//! manages the node. What a hub lends lives in memory only, for at most
//! [`LEASE_TERM`], ends with the link it came over, and is asked for again
//! over the next one. [`HubLeases`] implements [`hub::HubLeases`] for the process.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime};

use caudra_config::decisions::{DecisionEndpoint, DecisionEndpointDef};
use caudra_config::embeddings::{EmbeddingEndpoint, EmbeddingEndpointDef};
use caudra_config::named_endpoint::ModelClass as EndpointClass;
use caudra_config::providers::{EndpointTable, PROVIDERS_FILE, ProvidersFile, hub_defined};
use caudra_link::LinkError;
use caudra_link::control::{
    Control, HubEndpoint, HubMcpServer, HubProvider, HubProviderAccount,
    HubProviderAccountKind as WireKind, HubVariable, LeaseGrant, LeaseOutcome, LeaseResource,
    LeasedSecret, MAX_HUB_ENDPOINTS, MAX_HUB_PROVIDERS, Message, ModelClass, QuotaWindowReading,
    REFUSED_DEFINITION, REFUSED_NAME_TAKEN, REFUSED_PROTOCOL, REFUSED_TAKEN, REFUSED_TOO_MANY,
    RefusedEndpoint, RefusedProvider, origin_renames,
};
use caudra_link::identity::{Locator, random_id};
use caudra_providers::AgentError;
use caudra_providers::provider_accounts::hub::{
    self, CustomProvider, HubAssignment, HubProviderAccountKind, HubRename, Lease, Lent,
    LentEndpoints, LentMcp, LentMcpCredential, LentMcpRefusal, define_hub_providers,
    names_own_provider, notify_hub_providers_changed,
};
use caudra_providers::provider_accounts::{
    follow_hub_rename, invalidate, lent_slot_name, quota_window,
};
use caudra_storage::StateDir;
use caudra_storage::auth::{OAuthTokens, now_millis};
use caudra_storage::id::{Node, canonical_id};
use caudra_storage::paths::config_dir_path;
use caudra_storage::private_file::PrivateFile;
use caudra_storage::provider_accounts::{ProviderAccountName, StoredProviderAccountHealth};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;

use self::follows::{Followed, Follows, InState, Kind, Named};
use self::mcp::{McpFrom, McpScreen};
use self::variables::VariablesFrom;
use super::hub_provider_accounts::{LEASE_BUSY, LEASE_NOT_LEASABLE, adopt_retired};
use super::hub_providers::{received, references};
use crate::manage::Managers;

mod endpoints;
mod follows;
mod mcp;
mod variables;

/// The version of the file: 2 keys hubs by `node_` ids. 3 adds the origin
/// of each model endpoint a hub lends, which a file of version 2 holds none
/// of: a file that holds none is still written as 2.
pub(crate) const HUB_LEASES_VERSION: u32 = 3;
const PRE_NODE_ID_HUB_LEASES_VERSION: u32 = 1;
const PRE_ENDPOINT_ORIGIN_HUB_LEASES_VERSION: u32 = 2;
const HUB_LEASES_FILE: &str = "link/hub-provider-accounts.json";
/// What earlier builds called [`HUB_LEASES_FILE`], newest first: while
/// provider accounts were named credentials, and before that.
const RETIRED_HUB_LEASES_FILES: [&str; 2] = ["link/hub-credentials.json", "link/hub-accounts.json"];
const HUB_LEASES_LIMIT: usize = 256 * 1024;
/// How long a request for a lease waits for the hub's answer.
const LEASE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a node holds what a hub lent before it must ask again, however
/// long the provider would take the credential.
pub(super) const LEASE_TERM: Duration = Duration::from_secs(15 * 60);
/// How long before its term ends a held lease is asked for again.
const RENEW_BEFORE: Duration = Duration::from_secs(5 * 60);
/// How often a link checks the terms of what its hub lent.
pub(super) const TERMS_CHECKED_EVERY: Duration = Duration::from_secs(30);
/// How long after a busy hub's first refusal of an endpoint key the node
/// asks again, doubling with each refusal after up to [`BUSY_RETRY_MAX`].
const BUSY_RETRY_FIRST: Duration = TERMS_CHECKED_EVERY;
const BUSY_RETRY_MAX: Duration = Duration::from_secs(8 * 60);
/// The code a request gets once what it asked for was withdrawn, or its
/// link ended, before the hub answered.
pub(crate) const LEASE_WITHDRAWN: &str = "withdrawn";
/// What a request the hub was too busy to answer fails with, which a
/// provider retries.
const BUSY_STATUS: u16 = 503;
const WINDOW_SCOPE_SEPARATOR: char = ' ';
const REFRESH_THREAD: &str = "hub-provider-accounts";

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    /// The managing hub's provider accounts, by the hub's id.
    hubs: BTreeMap<String, Told>,
}

/// The version a file of any version names.
#[derive(Deserialize)]
struct Versioned {
    version: u32,
}

/// What a hub told while it managed this node in the tenure `tenure`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Told {
    tenure: Locator,
    provider_accounts: Vec<HubProviderAccount>,
    /// The origin of each provider the hub defined and the node took, by
    /// slug, which pairs a rename the hub made while the node was away.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    providers: BTreeMap<String, String>,
    /// The origin of each model endpoint the hub lent, taken or refused,
    /// by class and name, which pairs a rename the hub made while the node
    /// was away.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    endpoints: BTreeMap<ModelClass, BTreeMap<String, String>>,
}

type Key = (String, String, String);

/// Who waits for the answer to one lease request, and what it was asked
/// under: the link it went over and the hub's withdrawals so far.
struct Asked {
    hub: String,
    provider: String,
    provider_account: String,
    link: u64,
    generation: u64,
    /// The digest of the endpoint definition a key was asked for.
    definition: Option<String>,
    waiter: Option<SyncSender<LeaseOutcome>>,
}

/// How often a busy hub refused a key in a row, and when the node asks
/// again, in Unix milliseconds.
struct Backoff {
    refusals: u32,
    next_ms: u64,
}

impl Backoff {
    fn after(refusals: u32, now_ms: u64) -> Self {
        let delay = BUSY_RETRY_FIRST
            .saturating_mul(1 << refusals.saturating_sub(1).min(u32::BITS - 1))
            .min(BUSY_RETRY_MAX);
        Self {
            refusals,
            next_ms: now_ms.saturating_add(millis(delay)),
        }
    }
}

struct Held {
    lease: Lease,
    /// Unix milliseconds, when the node stops using it.
    until_ms: u64,
    /// The digest of the endpoint definition the key was lent for, which
    /// it is used with alone.
    definition: Option<String>,
}

#[derive(Default)]
struct Leasing {
    assigned: BTreeMap<String, Told>,
    /// The link each hub is linked over now, by a token its end names.
    links: HashMap<String, (u64, Control)>,
    next_link: u64,
    /// The token of the link to the node of this state, over which a TUI
    /// hears what the hub that manages the machine lends. A link of that
    /// hub's own never takes its place.
    through_node: Option<u64>,
    /// Moves for a hub each time it withdraws a provider account, so no answer to
    /// a request asked before reaches a caller or the pool.
    generations: HashMap<String, u64>,
    asked: HashMap<String, Asked>,
    held: HashMap<Key, Held>,
    /// Each endpoint key a busy hub refused, which the node holds none of
    /// and asks for again once its backoff ends.
    busy: HashMap<Key, Backoff>,
    /// The hub whose provider definitions this process holds, in memory
    /// only, while it lists provider accounts of theirs, and their slugs, whose
    /// provider accounts the file never keeps either.
    defined: Option<(String, HashSet<String>)>,
    lent: Option<LentFrom>,
    mcp: Option<McpFrom>,
    variables: Option<VariablesFrom>,
    /// The providers the hub that told last defined and the node refused.
    refused_providers: Vec<RefusedProvider>,
}

/// The decision and embedding endpoints a hub lends, in memory only, and
/// the tenure it told them in: all it told, screened against
/// `providers.toml` as `stamp` found it, those the node took, and those it
/// refused, which it tells the hub with the providers it refused.
struct LentFrom {
    hub: String,
    tenure: Locator,
    all: Vec<HubEndpoint>,
    stamp: Option<FileStamp>,
    told: Vec<HubEndpoint>,
    endpoints: LentEndpoints,
    refused: Vec<RefusedEndpoint>,
    refused_providers: Vec<RefusedProvider>,
}

/// When `providers.toml` was last changed, and how long it is.
type FileStamp = (SystemTime, u64);

impl LentFrom {
    /// The digest of the keyed endpoint whose key's lease `provider` and
    /// `name` name.
    fn key_definition(&self, provider: &str, name: &str) -> Option<String> {
        self.told
            .iter()
            .find(|endpoint| {
                endpoint.keyed && endpoint.class.as_str() == provider && endpoint.name == name
            })
            .map(HubEndpoint::digest)
    }
}

impl Leasing {
    fn generation(&self, hub: &str) -> u64 {
        self.generations.get(hub).copied().unwrap_or_default()
    }

    /// Whether the node may hold a lease from `hub` of `provider`'s
    /// `provider_account`, or of the key of the endpoint the [`ModelClass`]
    /// `provider` names.
    fn allows(&self, hub: &str, provider: &str, provider_account: &str) -> bool {
        self.assigned.get(hub).is_some_and(|told| {
            told.provider_accounts
                .iter()
                .any(|held| held.provider == provider && held.provider_account == provider_account)
        }) || self.lends_key(hub, provider, provider_account)
    }

    fn lends_key(&self, hub: &str, provider: &str, name: &str) -> bool {
        self.key_definition(hub, provider, name).is_some()
    }

    fn key_definition(&self, hub: &str, provider: &str, name: &str) -> Option<String> {
        self.lent_by(hub)?.key_definition(provider, name)
    }

    fn lent_by(&self, hub: &str) -> Option<&LentFrom> {
        self.lent.as_ref().filter(|lent| lent.hub == hub)
    }

    /// Withdraws whatever `hub` lent or was asked for that `drops` picks,
    /// failing each request still waiting, and answers the providers whose
    /// pools change.
    fn withdraw(&mut self, hub: &str, drops: impl Fn(&str, &str) -> bool) -> HashSet<String> {
        *self.generations.entry(hub.to_owned()).or_default() += 1;
        self.asked.retain(|_, asked| {
            let dropped = asked.hub == hub && drops(&asked.provider, &asked.provider_account);
            if dropped && let Some(waiter) = &asked.waiter {
                let _ = waiter.try_send(withdrawn());
            }
            !dropped
        });
        take_held(self, |(lender, provider, provider_account), _| {
            lender == hub && drops(provider, provider_account)
        })
    }

    /// Withdraws whatever any hub lent or was asked for.
    fn withdraw_all(&mut self) -> HashSet<String> {
        let hubs: HashSet<String> = self
            .held
            .keys()
            .map(|(hub, _, _)| hub.clone())
            .chain(self.asked.values().map(|asked| asked.hub.clone()))
            .collect();
        hubs.iter()
            .flat_map(|hub| self.withdraw(hub, |_, _| true))
            .collect()
    }

    fn listable(&self, hub: &str) -> Listable {
        Listable {
            provider_accounts: self
                .assigned
                .get(hub)
                .map(|told| told.provider_accounts.clone())
                .unwrap_or_default(),
            held: self
                .held
                .keys()
                .filter(|(lender, provider, _)| lender == hub && ModelClass::of(provider).is_none())
                .map(|(_, provider, provider_account)| (provider.clone(), provider_account.clone()))
                .collect(),
            defined: serde_json::to_value(hub_defined()).ok(),
        }
    }

    fn defined_by(&self, hub: &str) -> bool {
        self.defined
            .as_ref()
            .is_some_and(|(defining, _)| defining == hub)
    }

    /// What to ask `hub` for at `now_ms`: each lease whose term ends within
    /// [`RENEW_BEFORE`], and each endpoint key a busy hub refused once its
    /// backoff ended, while the node holds none and asks for none.
    fn due(&mut self, hub: &str, now_ms: u64) -> Vec<(String, String)> {
        let renew_from = now_ms.saturating_add(millis(RENEW_BEFORE));
        let asking: HashSet<(&str, &str)> = self
            .asked
            .values()
            .filter(|asked| asked.hub == hub)
            .map(|asked| (asked.provider.as_str(), asked.provider_account.as_str()))
            .collect();
        let lent = self.lent_by(hub);
        let mut stale = Vec::new();
        let retried = self.busy.iter().filter_map(|(key, backoff)| {
            let (lender, class, name) = key;
            let wanted = lent.is_some_and(|lent| lent.key_definition(class, name).is_some())
                && !self.held.contains_key(key);
            if lender == hub && !wanted {
                stale.push(key.clone());
            }
            (lender == hub
                && wanted
                && backoff.next_ms <= now_ms
                && !asking.contains(&(class.as_str(), name.as_str())))
            .then(|| (class.clone(), name.clone()))
        });
        let due = self
            .held
            .iter()
            .filter(|((lender, provider, provider_account), held)| {
                lender == hub
                    && held.until_ms <= renew_from
                    && !asking.contains(&(provider.as_str(), provider_account.as_str()))
            })
            .map(|((_, provider, provider_account), _)| {
                (provider.clone(), provider_account.clone())
            })
            .chain(retried)
            .collect();
        for key in stale {
            self.busy.remove(&key);
        }
        due
    }

    /// What `told`, what `hub` tells now in `tenure`, renamed of what it
    /// told before in that tenure, with the lease of each old name taken
    /// over to the new one, as the hub keeps lending the same secret.
    fn renames(
        &mut self,
        hub: &str,
        tenure: Option<&Locator>,
        told: &[HubProviderAccount],
    ) -> Vec<HubRename> {
        let Some(before) = self
            .assigned
            .get(hub)
            .filter(|before| Some(&before.tenure) == tenure)
        else {
            return Vec::new();
        };
        let renames: Vec<HubRename> = HubProviderAccount::renames(&before.provider_accounts, told)
            .into_iter()
            .filter_map(|(from, to)| {
                let from_name = ProviderAccountName::new(from.provider_account.as_str()).ok()?;
                Some(HubRename {
                    hub: hub.to_owned(),
                    provider: from.provider.clone(),
                    slot: lent_slot_name(&from.provider, hub, &from_name),
                    from: from_name,
                    to: ProviderAccountName::new(to.provider_account.as_str()).ok()?,
                })
            })
            .collect();
        for rename in &renames {
            let key = |name: &ProviderAccountName| {
                (hub.to_owned(), rename.provider.clone(), name.to_string())
            };
            if let Some(held) = self.held.remove(&key(&rename.from)) {
                self.held.insert(key(&rename.to), held);
            }
            tracing::info!(%hub, provider = %rename.provider, from = %rename.from, to = %rename.to, "following a hub's rename of a provider account it lends");
        }
        renames
    }

    /// `(from, to)` for each provider `hub` defined before in `tenure` that
    /// `defined`, the origins of what it defines now, has under another
    /// slug, with the lease of each of its accounts taken over to the new
    /// slug, as the hub keeps lending the same secrets.
    fn provider_renames(
        &mut self,
        hub: &str,
        tenure: Option<&Locator>,
        defined: &BTreeMap<String, String>,
    ) -> Vec<(String, String)> {
        let Some(before) = self
            .assigned
            .get(hub)
            .filter(|before| Some(&before.tenure) == tenure)
        else {
            return Vec::new();
        };
        let renames: Vec<(String, String)> = origin_renames(&before.providers, defined)
            .into_iter()
            .map(|(from, to)| (from.to_owned(), to.to_owned()))
            .collect();
        for (from, to) in &renames {
            let moved: Vec<Key> = self
                .held
                .keys()
                .filter(|(lender, provider, _)| lender == hub && provider == from)
                .cloned()
                .collect();
            for key in moved {
                if let Some(held) = self.held.remove(&key) {
                    let (lender, _, provider_account) = key;
                    self.held
                        .insert((lender, to.clone(), provider_account), held);
                }
            }
            tracing::info!(%hub, %from, %to, "following a hub's rename of a provider it defines");
        }
        renames
    }

    /// `(class, from, to)` for each model endpoint `hub` lent before in
    /// `tenure` that `all`, what it lends now, has under another name in
    /// the same class, with the lease of its key taken over to the new name
    /// while the definition is the same but for its name, as the hub keeps
    /// lending the same key.
    fn endpoint_renames(
        &mut self,
        hub: &str,
        tenure: Option<&Locator>,
        all: &[HubEndpoint],
    ) -> Vec<(ModelClass, String, String)> {
        let Some(before) = self
            .assigned
            .get(hub)
            .filter(|before| Some(&before.tenure) == tenure)
        else {
            return Vec::new();
        };
        let renames: Vec<(ModelClass, String, String)> = before
            .endpoints
            .iter()
            .flat_map(|(class, origins)| {
                origin_renames(origins, &HubEndpoint::origins(all, *class))
                    .into_iter()
                    .map(|(from, to)| (*class, from.to_owned(), to.to_owned()))
                    .collect::<Vec<_>>()
            })
            .collect();
        for (class, from, to) in &renames {
            tracing::info!(%hub, class = class.as_str(), %from, %to, "following a hub's rename of a model endpoint it lends");
            let key = |name: &str| (hub.to_owned(), class.as_str().to_owned(), name.to_owned());
            let Some(renamed) = all
                .iter()
                .find(|endpoint| endpoint.class == *class && endpoint.name == *to)
            else {
                continue;
            };
            let lent_before = HubEndpoint {
                name: from.clone(),
                ..renamed.clone()
            }
            .digest();
            let unchanged = self
                .held
                .get(&key(from))
                .is_some_and(|held| held.definition.as_ref() == Some(&lent_before));
            if unchanged && let Some(mut held) = self.held.remove(&key(from)) {
                held.definition = Some(renamed.digest());
                self.held.insert(key(to), held);
            }
        }
        renames
    }

    /// Whether `hub` told its provider accounts, endpoints, or MCP servers in
    /// `tenure`.
    fn told_in(&self, hub: &str, tenure: &Locator) -> bool {
        self.assigned
            .get(hub)
            .is_some_and(|told| told.tenure == *tenure)
            || self.lent_by(hub).is_some_and(|lent| lent.tenure == *tenure)
            || self.mcp_by(hub).is_some_and(|mcp| mcp.tenure == *tenure)
            || self
                .variables_by(hub)
                .is_some_and(|variables| variables.tenure == *tenure)
    }
}

pub(crate) struct HubLeases {
    file: PrivateFile,
    follows: Arc<Follows>,
    managers: Managers,
    leasing: Mutex<Leasing>,
    mcp_changed: watch::Sender<()>,
}

/// Ends the node's use of a link once the code that heard it stops, however
/// it stops, and takes the hub's answers over that link only.
pub(super) struct LinkedHub<'a> {
    leases: &'a HubLeases,
    hub: String,
    token: u64,
}

impl Drop for LinkedHub<'_> {
    fn drop(&mut self) {
        self.leases.unlinked(&self.hub, self.token);
    }
}

impl LinkedHub<'_> {
    /// Takes the hub's answer to request `request`.
    pub(super) fn answered(&self, request: &str, outcome: LeaseOutcome) {
        self.leases
            .answered(&self.hub, self.token, request, outcome, now_millis());
    }

    /// Screens what the hub lends again once `providers.toml` or `mcp.toml`
    /// changed, asks again for each lease whose term ends soon, and drops
    /// each whose term ended.
    pub(super) fn renew(&self) {
        self.leases.rescreen();
        self.leases.rescreen_mcp();
        let now_ms = now_millis();
        self.leases.renew(&self.hub, now_ms);
        self.leases.renew_variables(&self.hub, now_ms);
    }
}

/// Refuses `data` of a version newer than this build knows, which it must
/// neither read as empty nor write over.
fn known(data: &[u8]) -> Result<(), LinkError> {
    match serde_json::from_slice::<Versioned>(data) {
        Ok(Versioned { version }) if version > HUB_LEASES_VERSION => Err(LinkError::StoreVersion {
            file: HUB_LEASES_FILE,
            version,
        }),
        _ => Ok(()),
    }
}

/// What each hub told, as `data` keeps it, `None` when it is unreadable or
/// of a version this build does not know.
fn decode(data: &[u8]) -> Option<BTreeMap<String, Told>> {
    let stored: Stored = serde_json::from_slice(data).ok()?;
    match stored.version {
        HUB_LEASES_VERSION | PRE_ENDPOINT_ORIGIN_HUB_LEASES_VERSION => Some(stored.hubs),
        PRE_NODE_ID_HUB_LEASES_VERSION => Some(
            stored
                .hubs
                .into_iter()
                .map(|(hub, told)| (canonical_id::<Node>(&hub), told))
                .collect(),
        ),
        _ => None,
    }
}

impl HubLeases {
    /// Opens the list the node keeps under the state's persistent root, an
    /// empty one when it cannot be read, keeping only what the hub that
    /// manages the node now told in its current tenure. A list a newer build
    /// wrote is refused.
    pub(crate) fn open(root: &Path, managers: Managers) -> Result<Self, LinkError> {
        for retired in RETIRED_HUB_LEASES_FILES {
            adopt_retired(&root.join(retired), &root.join(HUB_LEASES_FILE));
        }
        let file = PrivateFile::new(root.join(HUB_LEASES_FILE), HUB_LEASES_LIMIT)?;
        let mut assigned = match file.load() {
            Ok(snapshot) => match snapshot.data.as_deref() {
                Some(data) => {
                    known(data)?;
                    decode(data).unwrap_or_default()
                }
                None => BTreeMap::new(),
            },
            Err(error) => {
                tracing::warn!(%error, "could not read which hub provider accounts this node may use");
                BTreeMap::new()
            }
        };
        let current = managing(&managers).unwrap_or_else(|error| {
            tracing::warn!(%error, "could not read which hub manages this node");
            None
        });
        assigned.retain(|hub, told| current.as_ref() == Some(&(hub.clone(), told.tenure.clone())));
        let follows = Follows::open(
            root,
            Arc::clone(&managers),
            Arc::new(InState(state_of(root))),
            || {
                assigned
                    .iter()
                    .map(|(hub, told)| {
                        let named = named(&told.providers, &told.endpoints);
                        (hub.clone(), Followed::new(told.tenure.clone(), named))
                    })
                    .collect()
            },
        )?;
        Ok(Self {
            file,
            follows,
            managers,
            leasing: Mutex::new(Leasing {
                assigned,
                ..Leasing::default()
            }),
            mcp_changed: watch::Sender::new(()),
        })
    }

    fn leasing(&self) -> MutexGuard<'_, Leasing> {
        self.leasing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The tenure in which `hub` manages this node now, `None` when it
    /// does not or the pins cannot be read, which confirms no tenure.
    fn tenure(&self, hub: &str) -> Option<Locator> {
        match managing(&self.managers) {
            Ok(managing) => managing
                .filter(|(managing, _)| managing == hub)
                .map(|(_, tenure)| tenure),
            Err(error) => {
                tracing::warn!(%hub, %error, "could not read which hub manages this node");
                None
            }
        }
    }

    /// The hub that manages this node now, `None` when none does or the
    /// pins cannot be read.
    pub(super) fn managing_hub(&self) -> Option<String> {
        managing(&self.managers)
            .inspect_err(
                |error| tracing::warn!(%error, "could not read which hub manages this node"),
            )
            .ok()
            .flatten()
            .map(|(hub, _)| hub)
    }

    /// Takes `control` as the way to `hub` until the returned guard drops.
    pub(super) fn linked(&self, hub: &str, control: Control) -> LinkedHub<'_> {
        self.link(hub, control, false)
    }

    /// Takes `control`, a link to the node of this state that relays what
    /// `hub` lends, as the way to `hub` until the returned guard drops.
    pub(super) fn linked_through_node(&self, hub: &str, control: Control) -> LinkedHub<'_> {
        self.link(hub, control, true)
    }

    fn link(&self, hub: &str, control: Control, through_node: bool) -> LinkedHub<'_> {
        let mut leasing = self.leasing();
        leasing.next_link += 1;
        let token = leasing.next_link;
        let relayed = leasing
            .links
            .get(hub)
            .is_some_and(|(held, _)| leasing.through_node == Some(*held));
        if through_node {
            leasing.through_node = Some(token);
        }
        if through_node || !relayed {
            leasing.links.insert(hub.to_owned(), (token, control));
        }
        LinkedHub {
            leases: self,
            hub: hub.to_owned(),
            token,
        }
    }

    /// Drops what `hub` lent once the link `token` names ended, unless
    /// another link took its place, and fails every request still waiting.
    /// Its MCP servers go too, as they run only while its link is up: the
    /// hub tells them again when it links again.
    fn unlinked(&self, hub: &str, token: u64) {
        let _endpoints = self.endpoints_notice();
        let providers = {
            let mut leasing = self.leasing();
            if leasing
                .links
                .get(hub)
                .is_none_or(|(held, _)| *held != token)
            {
                return;
            }
            leasing.links.remove(hub);
            if leasing.through_node == Some(token) {
                leasing.through_node = None;
            }
            if leasing.mcp_by(hub).is_some() {
                let before = leasing.mcp_servers().to_vec();
                leasing.mcp = None;
                tracing::info!(%hub, "dropped the hub's MCP servers as its link ended");
                self.note_mcp(&before, &leasing);
            }
            leasing.drop_variable_values(hub);
            leasing.withdraw(hub, |_, _| true)
        };
        refresh_pools(providers);
    }

    /// Keeps the provider accounts `hub` lets the node use while it manages the
    /// node in `told_in`, the tenure it told them for, the definitions of
    /// the hub's providers those provider accounts belong to, the decision and
    /// embedding endpoints, the MCP servers, and the shell variables it
    /// lends, and drops what it lent for any other, then asks for a lease of
    /// each provider account, endpoint key, and variable it does not hold. A hub
    /// that does not manage the node in that tenure, as far as the node can
    /// confirm under the same lock that publishes the list, is heard as
    /// listing none.
    #[expect(clippy::too_many_arguments)]
    pub(super) fn told(
        &self,
        hub: &str,
        told_in: Option<Locator>,
        provider_accounts: Vec<HubProviderAccount>,
        defined: Vec<HubProvider>,
        endpoints: Vec<HubEndpoint>,
        mcp: Vec<HubMcpServer>,
        variables: Vec<HubVariable>,
    ) {
        let _endpoints = self.endpoints_notice();
        let told_definitions = !defined.is_empty()
            || !endpoints.is_empty()
            || !mcp.is_empty()
            || !variables.is_empty();
        let stamp = providers_stamp();
        let all = endpoints.clone();
        let origins = HubProvider::origins(&defined);
        let (taken, refused) = screen(defined);
        let (lent, refused_endpoints) = screen_endpoints(endpoints);
        let mcp = McpScreen::of(mcp);
        let (providers, control, asking, answer, renames, relist) = {
            let mut leasing = self.leasing();
            let listable = leasing.listable(hub);
            let mcp_before = leasing.mcp_servers().to_vec();
            let tenure = self
                .tenure(hub)
                .filter(|tenure| told_in.as_ref() == Some(tenure));
            let (provider_accounts, mut taken, refused, all, lent, refused_endpoints) = if tenure
                .is_some()
            {
                (
                    provider_accounts,
                    taken,
                    refused,
                    all,
                    lent,
                    refused_endpoints,
                )
            } else {
                if !provider_accounts.is_empty() || told_definitions {
                    tracing::warn!(%hub, "ignored hub provider accounts told outside the hub's current management of this node");
                }
                Default::default()
            };
            for refusal in &refused {
                tracing::warn!(%hub, provider = %refusal.slug, code = %refusal.code, "refused a provider the hub defined");
            }
            for refusal in &refused_endpoints {
                tracing::warn!(%hub, class = refusal.class.as_str(), endpoint = %refusal.name, code = %refusal.code, "refused a model endpoint the hub lends");
            }
            let provider_accounts: Vec<HubProviderAccount> = provider_accounts
                .into_iter()
                .filter(|provider_account| {
                    let defined = taken
                        .iter()
                        .any(|provider| provider.slug == provider_account.provider);
                    let refused = refused
                        .iter()
                        .any(|refusal| refusal.slug == provider_account.provider);
                    !refused && (defined || provider_account.kind != WireKind::Keyless)
                })
                .collect();
            taken.retain(|provider| {
                provider_accounts
                    .iter()
                    .any(|provider_account| provider_account.provider == provider.slug)
            });
            let defined_origins: BTreeMap<String, String> = origins
                .into_iter()
                .filter(|(slug, _)| taken.iter().any(|provider| provider.slug == *slug))
                .collect();
            let provider_renames = leasing.provider_renames(hub, tenure.as_ref(), &defined_origins);
            let mut providers = HashSet::new();
            if !taken.is_empty() || leasing.defined_by(hub) {
                leasing.defined = (!taken.is_empty()).then(|| {
                    let slugs = taken.iter().map(|provider| provider.slug.clone());
                    (hub.to_owned(), slugs.collect())
                });
                providers.extend(define_hub_providers(taken));
            }
            let keyed: Vec<(String, String, String)> = lent
                .iter()
                .filter(|(told, _)| told.keyed)
                .map(|(told, _)| {
                    (
                        told.class.as_str().to_owned(),
                        told.name.clone(),
                        told.digest(),
                    )
                })
                .collect();
            let kept = |provider: &str, provider_account: &str| {
                provider_accounts.iter().any(|kept| {
                    kept.provider == provider && kept.provider_account == provider_account
                }) || keyed
                    .iter()
                    .any(|(class, name, _)| class == provider && name == provider_account)
            };
            let renames = leasing.renames(hub, tenure.as_ref(), &provider_accounts);
            leasing.endpoint_renames(hub, tenure.as_ref(), &all);
            let endpoint_origins: BTreeMap<ModelClass, BTreeMap<String, String>> = ModelClass::ALL
                .into_iter()
                .map(|class| (class, HubEndpoint::origins(&all, class)))
                .filter(|(_, origins)| !origins.is_empty())
                .collect();
            providers.extend(leasing.withdraw(hub, |provider, provider_account| {
                !kept(provider, provider_account)
            }));
            take_held(
                &mut leasing,
                |(lender, provider, provider_account), held| {
                    lender == hub
                        && held.definition.as_ref().is_some_and(|definition| {
                            !keyed.iter().any(|(class, name, digest)| {
                                (class, name, digest) == (provider, provider_account, definition)
                            })
                        })
                },
            );
            providers.extend(
                provider_accounts
                    .iter()
                    .map(|provider_account| provider_account.provider.clone()),
            );
            providers.extend(
                leasing
                    .assigned
                    .get(hub)
                    .into_iter()
                    .flat_map(|told| &told.provider_accounts)
                    .map(|provider_account| provider_account.provider.clone()),
            );
            leasing.keep_mcp(hub, tenure.as_ref(), mcp);
            self.note_mcp(&mcp_before, &leasing);
            leasing.keep_variables(hub, tenure.as_ref(), variables);
            leasing.refused_providers = refused.clone();
            let answer =
                (tenure.is_some() && told_definitions).then(|| Message::HubProvidersRefused {
                    refused: refused.clone(),
                    endpoints: refused_endpoints.clone(),
                    mcp: leasing.refused_mcp(hub),
                    variables: leasing.refused_variables(hub),
                });
            let asking: Vec<(String, String)> = provider_accounts
                .iter()
                .filter(|provider_account| provider_account.kind != WireKind::Keyless)
                .map(|provider_account| {
                    (
                        provider_account.provider.clone(),
                        provider_account.provider_account.clone(),
                    )
                })
                .chain(keyed.into_iter().map(|(class, name, _)| (class, name)))
                .filter(|(provider, provider_account)| {
                    !leasing.held.contains_key(&(
                        hub.to_owned(),
                        provider.clone(),
                        provider_account.clone(),
                    )) || renames.iter().any(|renamed| {
                        renamed.provider == *provider && renamed.to.as_str() == provider_account
                    }) || provider_renames.iter().any(|(_, to)| to == provider)
                })
                .collect();
            if let Some(tenure) = &tenure {
                self.follows
                    .told(hub, tenure, named(&defined_origins, &endpoint_origins));
            }
            match &tenure {
                Some(tenure) if !provider_accounts.is_empty() || !endpoint_origins.is_empty() => {
                    leasing.assigned.insert(
                        hub.to_owned(),
                        Told {
                            tenure: tenure.clone(),
                            provider_accounts,
                            providers: defined_origins,
                            endpoints: endpoint_origins,
                        },
                    );
                }
                _ => {
                    leasing.assigned.remove(hub);
                }
            }
            match tenure {
                Some(tenure) if !all.is_empty() => {
                    leasing.lent = Some(LentFrom {
                        all,
                        stamp,
                        refused: refused_endpoints,
                        refused_providers: refused,
                        ..lent_from(hub, tenure, lent)
                    });
                }
                _ if leasing.lent_by(hub).is_some() => {
                    tracing::info!(%hub, "dropped the model endpoints a hub no longer lends");
                    leasing.lent = None;
                }
                _ => {}
            }
            self.keep(&leasing);
            (
                providers,
                leasing.links.get(hub).map(|(_, control)| control.clone()),
                asking,
                answer,
                renames,
                Relist::when(leasing.listable(hub) != listable),
            )
        };
        spawn_refresh(renames, providers, relist);
        let Some(control) = control else {
            return;
        };
        if let Some(answer) = answer
            && let Err(error) = control.send(answer)
        {
            tracing::debug!(%hub, %error, "could not tell a hub which providers this node refused");
        }
        self.renew_variables(hub, now_millis());
        for (provider, provider_account) in asking {
            if let Err(error) = self.ask(hub, &control, &provider, &provider_account, None, None) {
                tracing::debug!(%hub, %error, "could not ask a hub for a lease");
            }
        }
    }

    /// Screens the endpoints the hub lends again once `providers.toml`
    /// changed since they were screened: one whose name an endpoint of the
    /// node's own took since is dropped with its key, one whose name was
    /// freed is taken, and the hub hears what the node refuses now.
    pub(super) fn rescreen(&self) {
        let stamp = providers_stamp();
        let all = match &self.leasing().lent {
            Some(lent) if lent.stamp != stamp => lent.all.clone(),
            _ => return,
        };
        let _endpoints = self.endpoints_notice();
        let (taken, refused) = screen_endpoints(all.clone());
        let (hub, control, message, asking) = {
            let mut leasing = self.leasing();
            let (refused_mcp, refused_variables) = leasing
                .lent
                .as_ref()
                .map(|lent| {
                    (
                        leasing.refused_mcp(&lent.hub),
                        leasing.refused_variables(&lent.hub),
                    )
                })
                .unwrap_or_default();
            let Some(lent) = leasing.lent.as_mut().filter(|lent| lent.all == all) else {
                return;
            };
            lent.stamp = stamp;
            if lent.refused == refused {
                return;
            }
            let hub = lent.hub.clone();
            tracing::info!(%hub, refused = refused.len(), "screened the hub's model endpoints again as providers.toml changed");
            let message = Message::HubProvidersRefused {
                refused: lent.refused_providers.clone(),
                endpoints: refused.clone(),
                mcp: refused_mcp,
                variables: refused_variables,
            };
            *lent = LentFrom {
                all,
                stamp,
                refused,
                refused_providers: lent.refused_providers.clone(),
                ..lent_from(&hub, lent.tenure.clone(), taken)
            };
            let keyed: Vec<(String, String, String)> = lent
                .told
                .iter()
                .filter(|endpoint| endpoint.keyed)
                .map(|endpoint| {
                    (
                        endpoint.class.as_str().to_owned(),
                        endpoint.name.clone(),
                        endpoint.digest(),
                    )
                })
                .collect();
            take_held(
                &mut leasing,
                |(lender, provider, provider_account), held| {
                    *lender == hub
                        && held.definition.as_ref().is_some_and(|definition| {
                            !keyed.iter().any(|(class, name, digest)| {
                                (class, name, digest) == (provider, provider_account, definition)
                            })
                        })
                },
            );
            let asking: Vec<(String, String)> = keyed
                .into_iter()
                .filter(|(class, name, _)| {
                    !leasing
                        .held
                        .contains_key(&(hub.clone(), class.clone(), name.clone()))
                })
                .map(|(class, name, _)| (class, name))
                .collect();
            let control = leasing.links.get(&hub).map(|(_, control)| control.clone());
            (hub, control, message, asking)
        };
        let Some(control) = control else {
            return;
        };
        if let Err(error) = control.send(message) {
            tracing::debug!(%hub, %error, "could not tell a hub which model endpoints this node refuses now");
        }
        for (class, name) in asking {
            if let Err(error) = self.ask(&hub, &control, &class, &name, None, None) {
                tracing::debug!(%hub, %error, "could not ask a hub for a lease");
            }
        }
    }

    /// Drops every hub's provider accounts, leases, and definitions unless that hub
    /// manages the node now in the tenure it told them in, as after a
    /// hand-over. While the pins cannot be read, which confirms no tenure,
    /// withdraws every lease and every provider a hub defined, with the
    /// provider accounts of those, which need no lease, and keeps the rest listed.
    pub(super) fn recheck_management(&self) {
        let _endpoints = self.endpoints_notice();
        let providers = {
            let mut leasing = self.leasing();
            let mcp_before = leasing.mcp_servers().to_vec();
            let providers = match managing(&self.managers) {
                Ok(current) => self.drop_ended(&mut leasing, current.as_ref()),
                Err(error) => {
                    tracing::warn!(%error, "withdrew hub leases, providers, model endpoints, MCP servers, and shell variables as this node could not read which hub manages it");
                    let mut providers = leasing.withdraw_all();
                    leasing.lent = None;
                    leasing.mcp = None;
                    leasing.variables = None;
                    if let Some((hub, slugs)) = leasing.defined.take() {
                        if let Some(told) = leasing.assigned.get_mut(&hub) {
                            told.provider_accounts.retain(|provider_account| {
                                !slugs.contains(&provider_account.provider)
                            });
                        }
                        providers.extend(define_hub_providers(Vec::new()));
                    }
                    providers
                }
            };
            self.note_mcp(&mcp_before, &leasing);
            providers
        };
        refresh_pools(providers);
    }

    /// Drops what each hub told, lent, and defined unless it is `current`,
    /// the hub that manages the node now and its tenure, and told it in
    /// that tenure, and answers the providers whose pools change.
    fn drop_ended(
        &self,
        leasing: &mut Leasing,
        current: Option<&(String, Locator)>,
    ) -> HashSet<String> {
        let ended: HashSet<String> = leasing
            .assigned
            .keys()
            .chain(leasing.defined.as_ref().map(|(hub, _)| hub))
            .chain(leasing.lent.as_ref().map(|lent| &lent.hub))
            .chain(leasing.mcp.as_ref().map(|mcp| &mcp.hub))
            .chain(leasing.variables.as_ref().map(|variables| &variables.hub))
            .filter(|hub| {
                current.is_none_or(|(managing, tenure)| {
                    *hub != managing || !leasing.told_in(hub, tenure)
                })
            })
            .cloned()
            .collect();
        let mut providers = HashSet::new();
        for hub in ended {
            tracing::info!(%hub, "dropped a hub's provider accounts as it no longer manages this node");
            if leasing.defined_by(&hub) {
                leasing.defined = None;
                providers.extend(define_hub_providers(Vec::new()));
            }
            if leasing.lent_by(&hub).is_some() {
                leasing.lent = None;
            }
            if leasing.mcp_by(&hub).is_some() {
                leasing.mcp = None;
            }
            if leasing.variables_by(&hub).is_some() {
                leasing.variables = None;
            }
            if let Some(told) = leasing.assigned.remove(&hub) {
                providers.extend(
                    told.provider_accounts
                        .into_iter()
                        .map(|provider_account| provider_account.provider),
                );
            }
            providers.extend(leasing.withdraw(&hub, |_, _| true));
        }
        if !providers.is_empty() {
            self.keep(leasing);
        }
        providers
    }

    /// Whether the node keeps any hub's provider accounts, endpoints, MCP servers,
    /// or shell variables.
    pub(super) fn keeps_any(&self) -> bool {
        let leasing = self.leasing();
        !leasing.assigned.is_empty()
            || leasing.lent.is_some()
            || leasing.mcp.is_some()
            || leasing.variables.is_some()
    }

    /// Writes what each hub told, but for the accounts of a provider a hub
    /// defined, which last only as long as this process holds the
    /// definition.
    fn keep(&self, leasing: &Leasing) {
        let mut hubs = leasing.assigned.clone();
        if let Some((hub, slugs)) = &leasing.defined
            && let Some(told) = hubs.get_mut(hub)
        {
            told.provider_accounts
                .retain(|provider_account| !slugs.contains(&provider_account.provider));
        }
        let version = if hubs.values().any(|told| !told.endpoints.is_empty()) {
            HUB_LEASES_VERSION
        } else {
            PRE_ENDPOINT_ORIGIN_HUB_LEASES_VERSION
        };
        let stored = Stored { version, hubs };
        if let Err(error) = self.save(&stored) {
            tracing::warn!(%error, "could not keep which hub provider accounts this node may use");
        }
    }

    fn save(&self, stored: &Stored) -> Result<(), LinkError> {
        let bytes = serde_json::to_vec(stored)?;
        let snapshot = self.file.load()?;
        snapshot.data.as_deref().map(known).transpose()?;
        self.file
            .compare_exchange(&snapshot.revision, Some(&bytes))?;
        Ok(())
    }

    /// Takes `hub`'s answer, over the link `link`, to request `request`:
    /// a lease is kept, and reaches whoever waits, only while the request
    /// is current, the link the same, the provider account still the node's, and
    /// the hub lent it in the tenure it manages the node in now and told
    /// the provider account in. A refusal drops what the node held of the provider account,
    /// unless the hub was only busy.
    fn answered(&self, hub: &str, link: u64, request: &str, outcome: LeaseOutcome, now_ms: u64) {
        let Some(outcome) = self
            .mcp_answered(hub, link, request, outcome, now_ms)
            .and_then(|outcome| self.variables_answered(hub, link, request, outcome, now_ms))
        else {
            return;
        };
        let tenure = match &outcome {
            LeaseOutcome::Granted { tenure, .. } => {
                self.tenure(hub).filter(|current| current == tenure)
            }
            LeaseOutcome::Refused { .. } => None,
        };
        let _endpoints = self.endpoints_notice();
        let (provider, held_changed) = {
            let mut leasing = self.leasing();
            let Some(asked) = leasing.asked.remove(request) else {
                return;
            };
            let key = (
                asked.hub.clone(),
                asked.provider.clone(),
                asked.provider_account.clone(),
            );
            let was_held = leasing.held.contains_key(&key);
            let current = asked.hub == hub
                && asked.link == link
                && asked.generation == leasing.generation(hub)
                && leasing.allows(hub, &asked.provider, &asked.provider_account)
                && asked.definition
                    == leasing.key_definition(hub, &asked.provider, &asked.provider_account);
            let outcome = match outcome {
                LeaseOutcome::Granted {
                    grant,
                    tenure: lent_in,
                } if current
                    && tenure
                        .as_ref()
                        .is_some_and(|tenure| leasing.told_in(hub, tenure)) =>
                {
                    match lease(grant.clone()) {
                        Some(lease) => {
                            tracing::trace!(%hub, provider = %asked.provider, provider_account = %asked.provider_account, "holding what a hub lent");
                            leasing.busy.remove(&key);
                            leasing.held.insert(
                                key.clone(),
                                Held {
                                    lease,
                                    until_ms: now_ms.saturating_add(millis(LEASE_TERM)),
                                    definition: asked.definition.clone(),
                                },
                            );
                            LeaseOutcome::Granted {
                                grant,
                                tenure: lent_in,
                            }
                        }
                        None => {
                            tracing::warn!(%hub, provider = %asked.provider, "refused headers a hub lent for a provider account or model endpoint, which takes none");
                            leasing.held.remove(&key);
                            LeaseOutcome::Refused {
                                code: LEASE_NOT_LEASABLE.to_owned(),
                            }
                        }
                    }
                }
                LeaseOutcome::Granted { .. } => {
                    tracing::info!(%hub, provider = %asked.provider, "dropped a lease that came after its provider account was withdrawn");
                    withdrawn()
                }
                LeaseOutcome::Refused { code } => {
                    if code != LEASE_BUSY {
                        leasing.held.remove(&key);
                    } else if current
                        && asked.definition.is_some()
                        && !leasing.held.contains_key(&key)
                    {
                        let refusals = leasing
                            .busy
                            .get(&key)
                            .map_or(1, |backoff| backoff.refusals.saturating_add(1));
                        tracing::info!(%hub, class = %asked.provider, endpoint = %asked.provider_account, refusals, "a busy hub refused a model endpoint's key; asking again later");
                        leasing
                            .busy
                            .insert(key.clone(), Backoff::after(refusals, now_ms));
                    }
                    LeaseOutcome::Refused { code }
                }
            };
            if let Some(waiter) = asked.waiter {
                let _ = waiter.try_send(outcome);
            }
            (asked.provider, was_held != leasing.held.contains_key(&key))
        };
        let providers = HashSet::from([provider]);
        if held_changed {
            refresh_pools(providers);
        } else {
            refresh_pools_quietly(providers);
        }
    }

    /// Drops what `hub` lent for `provider`'s `provider_account`, and asks again
    /// while the provider account is still the node's, as after the hub replaced
    /// its key.
    pub(super) fn revoked(&self, hub: &str, provider: &str, provider_account: &str) {
        let endpoints = self.endpoints_notice();
        let (providers, control) = {
            let mut leasing = self.leasing();
            let mut providers = leasing.withdraw(hub, |held_provider, held_provider_account| {
                held_provider == provider && held_provider_account == provider_account
            });
            providers.insert(provider.to_owned());
            let control = leasing
                .links
                .get(hub)
                .filter(|_| leasing.allows(hub, provider, provider_account))
                .map(|(_, control)| control.clone());
            (providers, control)
        };
        drop(endpoints);
        refresh_pools(providers);
        if let Some(control) = control
            && let Err(error) = self.ask(hub, &control, provider, provider_account, None, None)
        {
            tracing::debug!(%hub, %error, "could not ask a hub for a lease again");
        }
    }

    /// Asks `hub` for what is [`Leasing::due`] at `now_ms`, and drops each
    /// lease whose term ended.
    fn renew(&self, hub: &str, now_ms: u64) {
        let endpoints = self.endpoints_notice();
        let (expired, due, control) = {
            let mut leasing = self.leasing();
            let mut expired = HashSet::new();
            leasing.held.retain(|(lender, provider, _), held| {
                let ended = lender == hub && held.until_ms <= now_ms;
                if ended {
                    expired.insert(provider.clone());
                }
                !ended
            });
            let due = leasing.due(hub, now_ms);
            (
                expired,
                due,
                leasing.links.get(hub).map(|(_, control)| control.clone()),
            )
        };
        drop(endpoints);
        if !expired.is_empty() {
            tracing::info!(%hub, "dropped hub leases whose term ended");
        }
        refresh_pools(expired);
        let Some(control) = control else {
            return;
        };
        for (provider, provider_account) in due {
            if let Err(error) = self.ask(hub, &control, &provider, &provider_account, None, None) {
                tracing::debug!(%hub, %error, "could not ask a hub to renew a lease");
            }
        }
    }

    /// Sends a lease request over `control`, answered through `waiter`
    /// when one waits.
    fn ask(
        &self,
        hub: &str,
        control: &Control,
        provider: &str,
        provider_account: &str,
        rejected: Option<&str>,
        waiter: Option<SyncSender<LeaseOutcome>>,
    ) -> Result<String, LinkError> {
        let request = random_id()?;
        let key = request.to_string();
        let definition = {
            let mut leasing = self.leasing();
            let link = leasing.links.get(hub).map_or(0, |(token, _)| *token);
            let generation = leasing.generation(hub);
            let definition = leasing.key_definition(hub, provider, provider_account);
            leasing.asked.insert(
                key.clone(),
                Asked {
                    hub: hub.to_owned(),
                    provider: provider.to_owned(),
                    provider_account: provider_account.to_owned(),
                    link,
                    generation,
                    definition: definition.clone(),
                    waiter,
                },
            );
            definition
        };
        let sent = control.send(Message::LeaseRequest {
            request,
            resource: LeaseResource::ProviderAccount,
            provider: provider.to_owned(),
            name: provider_account.to_owned(),
            rejected: rejected.map(LeasedSecret::new),
            definition,
        });
        if let Err(error) = sent {
            self.leasing().asked.remove(&key);
            return Err(error);
        }
        Ok(key)
    }

    pub(super) fn control(&self, hub: &str) -> Option<Control> {
        self.leasing()
            .links
            .get(hub)
            .map(|(_, control)| control.clone())
    }

    /// What `key`'s hub lent, while its term lasts at `now_ms` and the hub
    /// still manages the node in the tenure it told the provider account in.
    fn held_at(&self, key: &Key, definition: Option<&str>, now_ms: u64) -> Option<Lease> {
        let tenure = self.tenure(&key.0)?;
        let leasing = self.leasing();
        leasing
            .held
            .get(key)
            .filter(|held| {
                held.until_ms > now_ms
                    && held.definition.as_deref() == definition
                    && leasing.told_in(&key.0, &tenure)
            })
            .map(|held| held.lease.clone())
    }
}

/// The hub that manages the node `managers` reads the pins of now, and
/// its tenure, `None` when no hub does.
fn managing(managers: &Managers) -> Result<Option<(String, Locator)>, LinkError> {
    Ok(managers
        .managing()?
        .map(|(hub, enrollment)| (hub, enrollment.tenure().clone())))
}

/// Drops each lease `drops` picks, answering the providers they were for.
fn take_held(leasing: &mut Leasing, drops: impl Fn(&Key, &Held) -> bool) -> HashSet<String> {
    let mut providers = HashSet::new();
    leasing.held.retain(|key, held| {
        let dropped = drops(key, held);
        if dropped {
            providers.insert(key.1.clone());
        }
        !dropped
    });
    providers
}

#[derive(PartialEq, Eq)]
enum Relist {
    Yes,
    No,
}

impl Relist {
    fn when(changed: bool) -> Self {
        if changed { Self::Yes } else { Self::No }
    }
}

/// What of a hub's the models this node lists hang on: the provider
/// accounts it told, the leases held of them, and the providers it defines.
#[derive(PartialEq)]
struct Listable {
    provider_accounts: Vec<HubProviderAccount>,
    held: BTreeSet<(String, String)>,
    defined: Option<Value>,
}

fn withdrawn() -> LeaseOutcome {
    LeaseOutcome::Refused {
        code: LEASE_WITHDRAWN.to_owned(),
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Makes each provider's pool read the hub provider accounts again, which drops the
/// provider instances built with what was withdrawn, off the caller's
/// thread since it reads storage, and with or without a runtime, as a
/// link's end may come while the runtime stops.
fn refresh_pools(providers: HashSet<String>) {
    spawn_refresh(Vec::new(), providers, Relist::Yes);
}

/// Like [`refresh_pools`], for a renewed lease, which leaves the models
/// the node can list as they were.
fn refresh_pools_quietly(providers: HashSet<String>) {
    spawn_refresh(Vec::new(), providers, Relist::No);
}

/// Follows each of `renames` on this node, then makes `providers`' pools
/// read what the hub lends again, off the caller's thread, and with
/// [`Relist::Yes`] tells whoever lists models to list them again.
fn spawn_refresh(renames: Vec<HubRename>, mut providers: HashSet<String>, relist: Relist) {
    providers.retain(|provider| ModelClass::of(provider).is_none());
    if providers.is_empty() {
        return;
    }
    #[cfg(test)]
    if relist == Relist::Yes {
        tests::RELISTS_ASKED.with(|asked| asked.set(asked.get() + 1));
    }
    let spawned = thread::Builder::new()
        .name(REFRESH_THREAD.to_owned())
        .spawn(move || {
            for rename in &renames {
                follow_hub_rename(rename);
            }
            for provider in providers {
                invalidate(Some(&provider));
            }
            if relist == Relist::Yes {
                notify_hub_providers_changed();
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "could not refresh the provider account pools after a hub provider account changed");
    }
}

/// The state of this process when its persistent root is `root`, with its
/// volatile root, else `root` alone.
fn state_of(root: &Path) -> StateDir {
    StateDir::resolve()
        .ok()
        .filter(|state| {
            state
                .persistent_path()
                .canonicalize()
                .is_ok_and(|persistent| persistent == root)
        })
        .unwrap_or_else(|| StateDir::from_path(root.to_path_buf()))
}

/// Each of `providers`, the origin of each provider a hub defines by slug,
/// and `endpoints`, the origin of each model endpoint it lends by class and
/// name, as what to follow the renames of.
fn named(
    providers: &BTreeMap<String, String>,
    endpoints: &BTreeMap<ModelClass, BTreeMap<String, String>>,
) -> BTreeMap<Kind, Vec<Named>> {
    let named = |origins: &BTreeMap<String, String>| {
        origins
            .iter()
            .map(|(name, origin)| Named {
                name: name.clone(),
                origin: origin.clone(),
            })
            .collect()
    };
    endpoints
        .iter()
        .map(|(class, origins)| (Kind::from(*class), named(origins)))
        .chain([(Kind::Providers, named(providers))])
        .collect()
}

/// The providers among `defined` this node takes from its managing hub,
/// and why it refuses each other: over the bounds, out of shape, reading a
/// variable or a file anywhere, or under a slug a provider of its own
/// already answers to.
fn screen(defined: Vec<HubProvider>) -> (Vec<CustomProvider>, Vec<RefusedProvider>) {
    let mut taken: Vec<CustomProvider> = Vec::new();
    let mut refused = Vec::new();
    for (position, provider) in defined.into_iter().enumerate() {
        let slug = provider.slug.clone();
        let screened = if position >= MAX_HUB_PROVIDERS {
            Err(REFUSED_TOO_MANY)
        } else if let Some(code) = provider.problem() {
            Err(code)
        } else if references(&provider) {
            Err(REFUSED_DEFINITION)
        } else if names_own_provider(&slug) || taken.iter().any(|kept| kept.slug == slug) {
            Err(REFUSED_TAKEN)
        } else {
            received(provider)
        };
        match screened {
            Ok(provider) => taken.push(provider),
            Err(code) => refused.push(RefusedProvider {
                slug,
                code: code.to_owned(),
            }),
        }
    }
    (taken, refused)
}

/// The endpoints among `told` this node takes from its managing hub, each
/// with what it calls, and why it refuses each other: over the bounds, out
/// of shape, or under a name an endpoint of its own of that class already
/// answers to.
fn screen_endpoints(told: Vec<HubEndpoint>) -> (Vec<(HubEndpoint, Built)>, Vec<RefusedEndpoint>) {
    let own = if told.is_empty() {
        Some(HashSet::new())
    } else {
        own_endpoint_names()
    };
    let mut taken: Vec<(HubEndpoint, Built)> = Vec::new();
    let mut refused = Vec::new();
    for (position, endpoint) in told.into_iter().enumerate() {
        let named = (endpoint.class, endpoint.name.clone());
        let built = if position >= MAX_HUB_ENDPOINTS {
            Err(REFUSED_TOO_MANY)
        } else if let Some(code) = endpoint.problem() {
            Err(code)
        } else if own.as_ref().is_none_or(|own| own.contains(&named))
            || taken
                .iter()
                .any(|(kept, _)| (kept.class, kept.name.as_str()) == (named.0, named.1.as_str()))
        {
            Err(REFUSED_NAME_TAKEN)
        } else {
            built(&endpoint)
        };
        match built {
            Ok(built) => taken.push((endpoint, built)),
            Err(code) => refused.push(RefusedEndpoint {
                class: endpoint.class,
                name: endpoint.name,
                code: code.to_owned(),
            }),
        }
    }
    (taken, refused)
}

/// The names of this node's own decision and embedding endpoints, by class,
/// as `providers.toml` writes them. `None` when it cannot be read, so no
/// hub endpoint is taken under a name the node might use.
pub(super) fn own_endpoint_names() -> Option<HashSet<(ModelClass, String)>> {
    let file = match ProvidersFile::load() {
        Ok(file) => file,
        Err(error) => {
            tracing::warn!(path = %error.path().display(), kind = error.kind(), "refused the hub's model endpoints as providers.toml could not be read");
            return None;
        }
    };
    let written = file.written();
    Some(
        written
            .decisions
            .keys()
            .map(|name| (ModelClass::Decisions, name.clone()))
            .chain(
                written
                    .embeddings
                    .keys()
                    .map(|name| (ModelClass::Embeddings, name.clone())),
            )
            .collect(),
    )
}

/// A lent endpoint as this node calls it.
enum Built {
    Decisions(DecisionEndpoint),
    Embeddings(EmbeddingEndpoint),
}

/// What `endpoint` resolves to, marked lent and with no variable for its
/// key, or why it does not.
fn built(endpoint: &HubEndpoint) -> Result<Built, &'static str> {
    let model = endpoint.model.clone();
    let allow_http = Some(endpoint.allow_http);
    match endpoint.class {
        ModelClass::Decisions => {
            let def = DecisionEndpointDef {
                protocol: protocol(&endpoint.protocol)?,
                base_url: endpoint.base_url.clone(),
                model: Some(model),
                api_key: None,
                allow_http,
                images: endpoint.images,
                usage_provider: None,
            };
            if def.signs_in() {
                return Err(REFUSED_DEFINITION);
            }
            let mut resolved = def
                .resolve(&endpoint.name)
                .map_err(|_| REFUSED_DEFINITION)?;
            resolved.lent = true;
            Ok(Built::Decisions(resolved))
        }
        ModelClass::Embeddings => {
            let def = EmbeddingEndpointDef {
                protocol: protocol(&endpoint.protocol)?,
                base_url: endpoint.base_url.clone(),
                model,
                dimensions: endpoint.dimensions,
                api_key: None,
                allow_http,
                usage_provider: None,
            };
            let mut resolved = def
                .resolve(&endpoint.name)
                .map_err(|_| REFUSED_DEFINITION)?;
            resolved.lent = true;
            Ok(Built::Embeddings(resolved))
        }
    }
}

fn protocol<T: DeserializeOwned>(name: &str) -> Result<T, &'static str> {
    serde_json::from_value(Value::String(name.to_owned())).map_err(|_| REFUSED_PROTOCOL)
}

/// What the hub lends, as `taken` holds it, with nothing it refused yet.
fn lent_from(hub: &str, tenure: Locator, taken: Vec<(HubEndpoint, Built)>) -> LentFrom {
    let mut endpoints = LentEndpoints {
        hub: hub.to_owned(),
        tenure: tenure.to_string(),
        ..LentEndpoints::default()
    };
    let mut told = Vec::with_capacity(taken.len());
    for (endpoint, built) in taken {
        let (keyed, definition, origin) =
            (endpoint.keyed, endpoint.digest(), endpoint.origin.clone());
        match built {
            Built::Decisions(built) => endpoints.decisions.push(Lent {
                endpoint: built,
                keyed,
                definition,
                origin,
            }),
            Built::Embeddings(built) => endpoints.embeddings.push(Lent {
                endpoint: built,
                keyed,
                definition,
                origin,
            }),
        }
        told.push(endpoint);
    }
    LentFrom {
        hub: hub.to_owned(),
        tenure,
        all: Vec::new(),
        stamp: None,
        told,
        endpoints,
        refused: Vec::new(),
        refused_providers: Vec::new(),
    }
}

/// When `providers.toml` last changed and its length, `None` while it
/// cannot be read, which no stamp of a readable file equals.
fn providers_stamp() -> Option<FileStamp> {
    let metadata = fs::metadata(config_dir_path().ok()?.join(PROVIDERS_FILE)).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

pub(super) const fn wire_class(class: EndpointClass) -> ModelClass {
    match class {
        EndpointClass::Decisions => ModelClass::Decisions,
        EndpointClass::Embeddings => ModelClass::Embeddings,
    }
}

/// What a provider account or model endpoint holds of `grant`, `None` for the
/// headers only an MCP server takes.
fn lease(grant: LeaseGrant) -> Option<Lease> {
    match grant {
        LeaseGrant::Access {
            access,
            expires_ms,
            account_id,
        } => Some(Lease::Access(OAuthTokens {
            access: access.expose().to_owned(),
            refresh: String::new(),
            expires: expires_ms,
            refresh_expires: None,
            account_id,
        })),
        LeaseGrant::ApiKey { key, host } => Some(Lease::ApiKey {
            key: key.expose().to_owned(),
            host,
        }),
        LeaseGrant::Headers { .. } | LeaseGrant::Value { .. } => None,
    }
}

fn unreachable(hub: &str) -> AgentError {
    AgentError::Config {
        message: format!("hub {hub} is unreachable"),
    }
}

impl hub::HubLeases for HubLeases {
    fn assigned(&self) -> Vec<HubAssignment> {
        self.leasing()
            .assigned
            .iter()
            .flat_map(|(hub, told)| {
                told.provider_accounts
                    .iter()
                    .filter_map(|provider_account| {
                        Some(HubAssignment {
                            hub: hub.clone(),
                            provider: provider_account.provider.clone(),
                            provider_account: ProviderAccountName::new(
                                provider_account.provider_account.as_str(),
                            )
                            .ok()?,
                            kind: match provider_account.kind {
                                WireKind::Subscription => HubProviderAccountKind::Subscription,
                                WireKind::ApiKey => HubProviderAccountKind::ApiKey,
                                WireKind::Keyless => HubProviderAccountKind::Keyless,
                            },
                        })
                    })
            })
            .collect()
    }

    fn held(
        &self,
        hub: &str,
        provider: &str,
        provider_account: &ProviderAccountName,
    ) -> Option<Lease> {
        self.held_at(
            &(
                hub.to_owned(),
                provider.to_owned(),
                provider_account.to_string(),
            ),
            None,
            now_millis(),
        )
    }

    fn lease(
        &self,
        hub: &str,
        provider: &str,
        provider_account: &ProviderAccountName,
        rejected: Option<&str>,
    ) -> Result<Lease, AgentError> {
        let control = self.control(hub).ok_or_else(|| unreachable(hub))?;
        let (waiter, answer) = mpsc::sync_channel(1);
        let request = self
            .ask(
                hub,
                &control,
                provider,
                provider_account.as_str(),
                rejected,
                Some(waiter),
            )
            .map_err(|_| unreachable(hub))?;
        let outcome = answer.recv_timeout(LEASE_TIMEOUT).map_err(|_| {
            self.leasing().asked.remove(&request);
            unreachable(hub)
        })?;
        match outcome {
            LeaseOutcome::Granted { grant, .. } => lease(grant).ok_or_else(|| {
                AgentError::api(
                    401,
                    format!("hub {hub} lent {provider} account {provider_account} as headers"),
                )
            }),
            LeaseOutcome::Refused { code } if code == LEASE_BUSY => Err(AgentError::api(
                BUSY_STATUS,
                format!("hub {hub} is busy lending provider accounts, try again"),
            )),
            LeaseOutcome::Refused { code } => Err(AgentError::api(
                401,
                format!("hub {hub} refused to lend {provider} account {provider_account}: {code}"),
            )),
        }
    }

    /// What the hub that manages the node now lends, while it does so in
    /// the tenure it told them in.
    fn lent_endpoints(&self) -> LentEndpoints {
        let Some(hub) = self.leasing().lent.as_ref().map(|lent| lent.hub.clone()) else {
            return LentEndpoints::default();
        };
        let tenure = self.tenure(&hub);
        let leasing = self.leasing();
        leasing
            .lent_by(&hub)
            .filter(|lent| tenure.as_ref() == Some(&lent.tenure))
            .map(|lent| lent.endpoints.clone())
            .unwrap_or_default()
    }

    fn lent_key(&self, class: EndpointClass, name: &str, definition: &str) -> Option<String> {
        let hub = self.leasing().lent.as_ref()?.hub.clone();
        let key = (hub, wire_class(class).as_str().to_owned(), name.to_owned());
        match self.held_at(&key, Some(definition), now_millis())? {
            Lease::ApiKey { key, .. } => Some(key),
            Lease::Access(_) => None,
        }
    }

    fn rescreen(&self) {
        Self::rescreen(self);
    }

    fn lent_mcp(&self) -> LentMcp {
        self.lent_mcp_now()
    }

    fn lent_mcp_credential(
        &self,
        server: &str,
        lend: &str,
        rejected: Option<&LentMcpCredential>,
    ) -> Result<LentMcpCredential, LentMcpRefusal> {
        self.lent_mcp_credential_now(server, lend, rejected)
    }

    fn report_quota(
        &self,
        hub: &str,
        provider: &str,
        provider_account: &ProviderAccountName,
        reading: &StoredProviderAccountHealth,
    ) {
        let Some(control) = self.control(hub) else {
            return;
        };
        let windows = reading
            .windows
            .iter()
            .map(|window| {
                let kind = quota_window(window).map(|quota| quota.kind);
                QuotaWindowReading {
                    config_name: kind
                        .as_ref()
                        .and_then(|kind| kind.config_name())
                        .map(str::to_owned),
                    model_scope: kind
                        .as_ref()
                        .and_then(|kind| kind.model_scope())
                        .map(str::to_owned),
                    label: match &window.scope {
                        Some(scope) => format!("{}{WINDOW_SCOPE_SEPARATOR}{scope}", window.kind),
                        None => window.kind.clone(),
                    },
                    used_percent: window.used_percent,
                    resets_at_ms: window.resets_at,
                }
            })
            .collect();
        let sent = control.send(Message::QuotaReading {
            provider: provider.to_owned(),
            provider_account: provider_account.to_string(),
            observed_at_ms: reading.observed_at,
            windows,
        });
        if let Err(error) = sent {
            tracing::debug!(%hub, %error, "could not tell a hub a quota reading");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::convert::identity;
    use std::io::{self, ErrorKind};
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{self, Receiver};
    use std::time::Duration;
    use std::{env, fs, iter, thread};

    use caudra_agent::decisions::follow;
    use caudra_config::ModelPolicy;
    use caudra_config::decisions::{DecisionEndpointDef, DecisionProtocol};
    use caudra_config::named_endpoint::ModelClass as EndpointClass;
    use caudra_config::providers::{ProvidersConfig, ProvidersFile};
    use caudra_link::control::{
        HUB_ENDPOINT_VERSION, HUB_PROVIDER_VERSION, HubEndpoint, HubProvider, HubProviderAccount,
        HubProviderAccountKind as WireKind, LeaseGrant, LeaseOutcome, LeasedSecret,
        MAX_HUB_ENDPOINTS, MAX_HUB_PROVIDERS, ModelClass, REFUSED_BASE_URL, REFUSED_DEFINITION,
        REFUSED_NAME_TAKEN, REFUSED_PROTOCOL, REFUSED_STALE_DEFINITION, REFUSED_TAKEN,
        REFUSED_TOO_MANY,
    };
    use caudra_link::identity::{Locator, random_id};
    use caudra_link::{
        AddressKind, HubPin, HubTrust, LinkError, Management, NodeIdentity, TrustState,
    };
    use caudra_providers::Model;
    use caudra_providers::provider::available_model_specs;
    use caudra_providers::provider_accounts::hub::{HubLeases as _, follow_hub_providers};
    use caudra_storage::StateDir;
    use caudra_storage::active_endpoint::{ActiveEndpoint, EndpointSelection};
    use caudra_storage::decisions::ACTIVE_DECISION_ENDPOINT;
    use caudra_storage::embeddings::ACTIVE_EMBEDDING_ENDPOINT;
    use caudra_storage::paths::config_dir_path;
    use caudra_storage::provider_accounts::ProviderAccountName;
    use caudra_storage::thinking::{ReasoningOption, ReasoningOptions};
    use futures_lite::future;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        Asked, BUSY_RETRY_FIRST, BUSY_RETRY_MAX, HUB_LEASES_FILE, HUB_LEASES_VERSION, HubLeases,
        LEASE_BUSY, LEASE_TERM, LEASE_WITHDRAWN, PRE_ENDPOINT_ORIGIN_HUB_LEASES_VERSION,
        PRE_NODE_ID_HUB_LEASES_VERSION, Stored, Told, decode, millis, screen, screen_endpoints,
        withdrawn,
    };
    use crate::link::hub_providers::tests::{
        NINFER, NINFER_EFFORTS, NINFER_MODEL, NINFER_OUTPUT, NINFER_WINDOW, ninfer, told,
    };
    use crate::manage::Managers;
    use crate::test_server::{OWN_CONFIG_DONE, OWN_CONFIG_ENV, in_own_config, private_dir};

    const MANAGING: &str = "managing";
    const OTHER: &str = "other";
    const HUB_ADDRESS: &str = "https://localhost/link";
    const PINS_FILE: &str = "link/hubs.json";
    const UNREADABLE_PINS: &[u8] = b"not pins";
    const PROVIDER: &str = "openrouter";
    const WORK: &str = "work";
    const SPARE: &str = "spare";
    const ORIGIN_SUFFIX: &str = "-origin";
    const KEY: &str = "sk-canary-key";
    const REQUEST: &str = "request-one";
    const NOT_HEARD: &str = "a change of the lent endpoints or keys must reach sessions once";
    const NOW_MS: u64 = 1_800_000_000_000;
    const CHANGED_OUTPUT: u32 = 16_384;
    /// A level above any the hub's models declare.
    const UNDECLARED_EFFORT: &str = "max";
    const SNAPPED_EFFORT: &str = "xhigh";
    const DEFINED: &str = "ninfer";
    const DEFINED_URL: &str = "https://ninfer.example.com/v1";
    const DEFINED_PROTOCOL: &str = "openai";
    const OWN_PROVIDER: &str = "anthropic";
    const UNSAFE_URL: &str = "https://ninfer.example.com/v1?key=sk";
    const REFERENCE: &str = "{env:NINFER_4090_API_KEY}";
    const LENT: &str = "tunnel";
    const LENT_URL: &str = "https://models.example.com/v1";
    const MOVED_URL: &str = "https://moved.example.com/v1";
    const LENT_PROTOCOL: &str = "openai";
    const LENT_MODEL: &str = "jev-1";
    const UNKNOWN_PROTOCOL: &str = "carrier-pigeon";
    const OWN_ENDPOINT: &str = "own-tunnel";
    const OWN_URL: &str = "https://own.example.com/v1";
    /// Slugs of a provider the hub renames, which no other test in the run
    /// defines, as a followed rename lands in the run's shared state.
    const MOVED_FROM: &str = "hub-box";
    const MOVED_TO: &str = "hub-rig";
    const MOVED_TWIN: &str = "hub-twin";
    const LEGACY_HUB: &str = "aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo0";
    const HUB_ID: &str = "node_38phrs88j1p40fz73ewyzqpehv";
    const HEARD_WITHIN: Duration = Duration::from_secs(10);

    thread_local! {
        /// How many times this thread told whoever lists models to list them again.
        pub(super) static RELISTS_ASKED: Cell<usize> = const { Cell::new(0) };
    }

    fn relists_asked() -> usize {
        RELISTS_ASKED.with(Cell::get)
    }

    #[test]
    fn a_v1_file_keys_its_hubs_by_node_ids() {
        let told = Told {
            tenure: random_id().unwrap(),
            provider_accounts: Vec::new(),
            providers: BTreeMap::new(),
            endpoints: BTreeMap::new(),
        };
        let old = Stored {
            version: PRE_NODE_ID_HUB_LEASES_VERSION,
            hubs: BTreeMap::from([(LEGACY_HUB.to_owned(), told)]),
        };

        let hubs = decode(&serde_json::to_vec(&old).unwrap()).unwrap();

        assert_eq!(hubs.keys().collect::<Vec<_>>(), [HUB_ID]);
    }

    /// A list a newer build wrote is neither read as empty nor written over.
    #[test]
    fn a_newer_file_is_refused_and_kept() {
        let node = Node::managed();
        let root = node.state.path().canonicalize().unwrap();
        let newer = format!(r#"{{"version":{},"hubs":{{}}}}"#, HUB_LEASES_VERSION + 1);
        let file = &node.leases.file;
        file.compare_exchange(&file.load().unwrap().revision, Some(newer.as_bytes()))
            .unwrap();

        let opened = HubLeases::open(&root, Arc::clone(&node.trust) as Managers);
        let saved = node.leases.save(&Stored::default());

        assert!(matches!(opened, Err(LinkError::StoreVersion { .. })));
        assert!(matches!(saved, Err(LinkError::StoreVersion { .. })));
        assert_eq!(
            fs::read_to_string(root.join(HUB_LEASES_FILE)).unwrap(),
            newer
        );
    }

    /// A node whose pins name a managing hub and another, and its leases.
    struct Node {
        state: TempDir,
        trust: Arc<HubTrust>,
        leases: HubLeases,
        hub: String,
    }

    impl Node {
        fn managed_by(management: Management) -> Self {
            let state = private_dir();
            let root = state.path().canonicalize().unwrap();
            let trust = Arc::new(HubTrust::open(&root).unwrap());
            let managing = pin(MANAGING);
            trust.pair(&managing).unwrap();
            trust.pair(&pin(OTHER)).unwrap();
            trust.set_management(MANAGING, management).unwrap();
            let leases = HubLeases::open(&root, Arc::clone(&trust) as Managers).unwrap();
            Self {
                state,
                trust,
                leases,
                hub: managing.identity.node_id().to_string(),
            }
        }

        fn managed() -> Self {
            Self::managed_by(Management::Managing)
        }

        fn tenure(&self) -> Locator {
            self.leases.tenure(&self.hub).unwrap()
        }

        /// Hands management to the other hub and back, which starts a new
        /// tenure.
        fn hand_over_and_back(&self) {
            self.trust
                .set_management(OTHER, Management::Managing)
                .unwrap();
            self.trust
                .set_management(MANAGING, Management::Managing)
                .unwrap();
        }

        fn told(&self, provider_accounts: Vec<HubProviderAccount>) {
            self.leases.told(
                &self.hub,
                Some(self.tenure()),
                provider_accounts,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            );
        }

        fn told_defined(
            &self,
            provider_accounts: Vec<HubProviderAccount>,
            providers: Vec<HubProvider>,
        ) {
            self.leases.told(
                &self.hub,
                Some(self.tenure()),
                provider_accounts,
                providers,
                Vec::new(),
                Vec::new(),
                Vec::new(),
            );
        }

        fn told_endpoints(&self, endpoints: Vec<HubEndpoint>) {
            self.leases.told(
                &self.hub,
                Some(self.tenure()),
                Vec::new(),
                Vec::new(),
                endpoints,
                Vec::new(),
                Vec::new(),
            );
        }

        /// Waits for a lease of `provider_account` as asked before anything changed.
        fn asking(&self, provider_account: &str) -> Receiver<LeaseOutcome> {
            self.asking_for(PROVIDER, provider_account)
        }

        /// Waits for a lease of `provider`'s `provider_account` as asked before
        /// anything changed.
        fn asking_for(&self, provider: &str, provider_account: &str) -> Receiver<LeaseOutcome> {
            let (waiter, answer) = mpsc::sync_channel(1);
            let mut leasing = self.leases.leasing();
            let generation = leasing.generation(&self.hub);
            let definition = leasing.key_definition(&self.hub, provider, provider_account);
            leasing.asked.insert(
                REQUEST.to_owned(),
                Asked {
                    hub: self.hub.clone(),
                    provider: provider.to_owned(),
                    provider_account: provider_account.to_owned(),
                    link: 0,
                    generation,
                    definition,
                    waiter: Some(waiter),
                },
            );
            answer
        }

        fn answered(&self, link: u64, outcome: LeaseOutcome) {
            self.leases
                .answered(&self.hub, link, REQUEST, outcome, NOW_MS);
        }

        fn granted(&self) -> LeaseOutcome {
            granted_in(self.tenure())
        }

        fn held(&self) -> bool {
            self.leases.held(&self.hub, PROVIDER, &work()).is_some()
        }

        /// Holds a lease of [`WORK`].
        fn leased() -> Self {
            let node = Self::managed();
            node.told(vec![provider_account(WORK)]);
            let answer = node.asking(WORK);
            node.answered(0, node.granted());
            assert!(answer.try_recv().is_ok());
            assert!(node.held());
            node
        }
    }

    pub(super) fn pin(id: &str) -> HubPin {
        HubPin {
            id: id.to_owned(),
            url: HUB_ADDRESS.to_owned(),
            url_kind: AddressKind::Direct,
            addresses: Vec::new(),
            label: id.to_owned(),
            identity: NodeIdentity::generate().unwrap().public().clone(),
            state: TrustState::Active,
            created_at: 0,
            expires_at: None,
            revoked_at: None,
            removed_at: None,
            management: Management::Operational,
        }
    }

    fn provider_account(name: &str) -> HubProviderAccount {
        HubProviderAccount {
            provider: PROVIDER.to_owned(),
            provider_account: name.to_owned(),
            kind: WireKind::ApiKey,
            origin: Some(format!("{name}{ORIGIN_SUFFIX}")),
        }
    }

    fn defined(slug: &str) -> HubProvider {
        HubProvider {
            version: HUB_PROVIDER_VERSION,
            slug: slug.to_owned(),
            name: slug.to_owned(),
            protocol: DEFINED_PROTOCOL.to_owned(),
            base_url: DEFINED_URL.to_owned(),
            discover_models: true,
            default_model: None,
            purposes: BTreeMap::new(),
            model_defaults: None,
            model_list: Vec::new(),
            origin: Some(format!("{slug}{ORIGIN_SUFFIX}")),
            unknown: BTreeMap::new(),
        }
    }

    /// The hub's [`WORK`] of `provider`, which it defines.
    fn defined_account(provider: &str) -> HubProviderAccount {
        HubProviderAccount {
            provider: provider.to_owned(),
            ..provider_account(WORK)
        }
    }

    /// `defined(origin_of)`, which the hub lends as `slug`.
    fn defined_as(slug: &str, origin_of: &str) -> HubProvider {
        HubProvider {
            slug: slug.to_owned(),
            ..defined(origin_of)
        }
    }

    fn lent(class: ModelClass, name: &str, keyed: bool) -> HubEndpoint {
        HubEndpoint {
            version: HUB_ENDPOINT_VERSION,
            class,
            name: name.to_owned(),
            protocol: LENT_PROTOCOL.to_owned(),
            base_url: LENT_URL.to_owned(),
            model: LENT_MODEL.to_owned(),
            dimensions: None,
            images: None,
            allow_http: false,
            keyed,
            origin: Some(format!("{name}{ORIGIN_SUFFIX}")),
        }
    }

    fn keyless(provider: &str) -> HubProviderAccount {
        HubProviderAccount {
            provider: provider.to_owned(),
            provider_account: WORK.to_owned(),
            kind: WireKind::Keyless,
            origin: None,
        }
    }

    /// Whether any file under `dir` holds `text`. A path gone before it
    /// was read holds nothing, and any other read error fails the check.
    fn written_under(dir: &Path, text: &str) -> io::Result<bool> {
        let entries = match fs::read_dir(dir) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            entries => entries?,
        };
        for entry in entries {
            let path = entry?.path();
            let holds = if path.is_dir() {
                written_under(&path, text)?
            } else {
                match fs::read(&path) {
                    Err(error) if error.kind() == ErrorKind::NotFound => false,
                    read => String::from_utf8_lossy(&read?).contains(text),
                }
            };
            if holds {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn granted_in(tenure: Locator) -> LeaseOutcome {
        LeaseOutcome::Granted {
            grant: LeaseGrant::ApiKey {
                key: LeasedSecret::new(KEY),
                host: None,
            },
            tenure,
        }
    }

    fn work() -> ProviderAccountName {
        ProviderAccountName::new(WORK).unwrap()
    }

    #[test]
    fn a_node_keeps_no_provider_accounts_from_a_hub_that_does_not_manage_it() {
        let node = Node::managed_by(Management::Operational);

        node.leases.told(
            &node.hub,
            Some(random_id().unwrap()),
            vec![provider_account(WORK)],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );

        assert!(node.leases.assigned().is_empty());
    }

    /// A list the hub told for another tenure, as one it kept from before
    /// management went away and came back, is taken as empty.
    #[test]
    fn a_list_told_for_another_tenure_is_taken_as_empty() {
        let node = Node::managed();

        node.leases.told(
            &node.hub,
            Some(random_id().unwrap()),
            vec![provider_account(WORK)],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );

        assert!(node.leases.assigned().is_empty());
    }

    /// Once another hub manages the node, or none does, what the old hub
    /// told and lent goes, on the node's own reading of its pins.
    #[test]
    fn a_hand_over_drops_the_old_hubs_provider_accounts_and_leases() {
        let node = Node::leased();

        node.hand_over_and_back();
        assert!(!node.held());
        node.leases.recheck_management();

        assert!(node.leases.assigned().is_empty());
        assert!(node.leases.leasing().held.is_empty());
    }

    /// Pins the node cannot read confirm no tenure: every lease goes, and
    /// the provider accounts stay listed for when they read again.
    #[test]
    fn unreadable_pins_withdraw_every_lease() {
        let node = Node::leased();
        fs::write(node.state.path().join(PINS_FILE), UNREADABLE_PINS).unwrap();

        node.leases.recheck_management();

        assert!(node.leases.leasing().held.is_empty());
        assert_eq!(node.leases.assigned().len(), 1);
    }

    #[test]
    fn a_grant_lent_in_another_tenure_is_never_delivered() {
        let node = Node::managed();
        node.told(vec![provider_account(WORK)]);
        let answer = node.asking(WORK);

        node.answered(0, granted_in(random_id().unwrap()));

        assert_eq!(answer.try_recv().unwrap(), withdrawn());
        assert!(!node.held());
    }

    /// A hub's rename of a provider account keeps the lease the node holds
    /// under the new name, while another account that takes the place of
    /// one gone, with an origin of its own, holds none.
    #[test_case(WORK, true ; "a_rename_keeps_the_lease")]
    #[test_case(SPARE, false ; "another_account_holds_none")]
    fn a_renamed_provider_account_keeps_its_lease(origin_of: &str, kept: bool) {
        let node = Node::leased();
        let renamed = HubProviderAccount {
            provider_account: SPARE.to_owned(),
            ..provider_account(origin_of)
        };

        node.told(vec![renamed]);

        let spare = ProviderAccountName::new(SPARE).unwrap();
        assert!(!node.held());
        assert_eq!(
            node.leases.held(&node.hub, PROVIDER, &spare).is_some(),
            kept
        );
    }

    /// A hub's rename of a provider it defines keeps the lease the node
    /// holds of its account under the new slug, but only when exactly one
    /// slug arrives with the origin of the one gone.
    #[test_case(&[(MOVED_TO, MOVED_FROM)], true ; "the_same_origin")]
    #[test_case(&[(MOVED_TO, MOVED_TO)], false ; "another_origin")]
    #[test_case(&[(MOVED_TO, MOVED_FROM), (MOVED_TWIN, MOVED_FROM)], false ; "two_slugs_share_the_origin")]
    fn a_renamed_hub_provider_keeps_its_lease(arrived: &[(&str, &str)], kept: bool) {
        let node = Node::managed();
        node.told_defined(vec![defined_account(MOVED_FROM)], vec![defined(MOVED_FROM)]);
        let answer = node.asking_for(MOVED_FROM, WORK);
        node.answered(0, node.granted());
        assert!(answer.try_recv().is_ok());

        node.told_defined(
            arrived
                .iter()
                .map(|(slug, _)| defined_account(slug))
                .collect(),
            arrived
                .iter()
                .map(|(slug, origin_of)| defined_as(slug, origin_of))
                .collect(),
        );

        assert!(node.leases.held(&node.hub, MOVED_FROM, &work()).is_none());
        assert_eq!(
            node.leases.held(&node.hub, MOVED_TO, &work()).is_some(),
            kept
        );
    }

    /// The origins of what the hub defined outlast the process, so a node
    /// that was away when the hub renamed a provider pairs the rename the
    /// next time the hub tells it.
    #[test]
    fn a_hub_provider_rename_made_while_the_node_was_away_pairs_on_return() {
        let node = Node::managed();
        node.told_defined(vec![defined_account(MOVED_FROM)], vec![defined(MOVED_FROM)]);
        let root = node.state.path().canonicalize().unwrap();
        let tenure = node.tenure();

        let reopened = HubLeases::open(&root, Arc::clone(&node.trust) as Managers).unwrap();
        let renames = reopened.leasing().provider_renames(
            &node.hub,
            Some(&tenure),
            &HubProvider::origins(&[defined_as(MOVED_TO, MOVED_FROM)]),
        );

        assert_eq!(renames, [(MOVED_FROM.to_owned(), MOVED_TO.to_owned())]);
    }

    /// A grant that arrives after its provider account was withdrawn reaches neither
    /// the caller nor the pool.
    #[test]
    fn a_grant_after_its_provider_account_was_withdrawn_is_never_delivered() {
        let node = Node::managed();
        node.told(vec![provider_account(WORK), provider_account(SPARE)]);
        let answer = node.asking(WORK);

        node.told(vec![provider_account(SPARE)]);
        node.answered(0, node.granted());

        assert_eq!(answer.try_recv().unwrap(), withdrawn());
        assert!(!node.held());
    }

    /// A request asked before the hub withdrew anything of the node's gets
    /// no lease, even of a provider account the node keeps, and is asked again.
    #[test]
    fn a_grant_asked_before_a_withdrawal_is_never_delivered() {
        let node = Node::managed();
        node.told(vec![provider_account(WORK), provider_account(SPARE)]);
        let answer = node.asking(WORK);

        node.leases.revoked(&node.hub, PROVIDER, SPARE);
        node.answered(0, node.granted());

        assert_eq!(answer.try_recv().unwrap(), withdrawn());
        assert!(!node.held());
    }

    #[test]
    fn a_grant_over_another_link_is_never_delivered() {
        let node = Node::managed();
        node.told(vec![provider_account(WORK)]);
        let answer = node.asking(WORK);

        node.answered(1, node.granted());

        assert_eq!(answer.try_recv().unwrap(), withdrawn());
    }

    /// A key is held for [`LEASE_TERM`] at most, however long the provider
    /// would take it, and a term that ended drops it.
    #[test]
    fn a_lease_ends_with_its_term() {
        let node = Node::leased();
        let key = (node.hub.clone(), PROVIDER.to_owned(), WORK.to_owned());
        let ended = NOW_MS + millis(LEASE_TERM);

        assert!(node.leases.held_at(&key, None, ended - 1).is_some());
        assert!(node.leases.held_at(&key, None, ended).is_none());
        node.leases.renew(&node.hub, ended);
        assert!(node.leases.leasing().held.is_empty());
    }

    /// What the managing hub defines lives in this process only, never in
    /// the node's files or its `providers.toml`, but for the slug and
    /// origin a rename pairs by, and goes once the hub's management ends.
    #[test]
    fn a_hub_provider_lives_in_memory_only_until_the_tenure_ends() {
        let node = Node::managed();

        node.told_defined(vec![keyless(DEFINED)], vec![defined(DEFINED)]);

        assert!(ProvidersConfig::load().is_hub_defined(DEFINED));
        assert_eq!(node.leases.assigned().len(), 1);
        assert!(!written_under(node.state.path(), DEFINED_URL).unwrap());
        assert!(!written_under(&config_dir_path().unwrap(), DEFINED_URL).unwrap());
        node.hand_over_and_back();
        node.leases.recheck_management();
        assert!(ProvidersConfig::load().get(DEFINED).is_none());
        assert!(node.leases.assigned().is_empty());
    }

    /// What the hub declares of its provider's models is what the node's
    /// models read, each change the hub tells included, and a level the
    /// models never declared snaps onto their ladder instead of reaching the
    /// endpoint. The node never reads a key variable for it.
    #[test]
    fn a_hub_provider_brings_its_model_facts_and_each_change() {
        let node = Node::managed();
        let mut definition = ninfer();
        let spec = format!("{NINFER}/{NINFER_MODEL}");

        node.told_defined(vec![keyless(NINFER)], vec![told(&definition).unwrap()]);
        let model = Model::from_spec(&spec).unwrap();
        definition
            .model_defaults
            .as_mut()
            .unwrap()
            .max_output_tokens = Some(CHANGED_OUTPUT);
        node.told_defined(vec![keyless(NINFER)], vec![told(&definition).unwrap()]);
        let changed = Model::from_spec(&spec).unwrap();

        assert_eq!(
            (model.context_window, model.max_output_tokens),
            (NINFER_WINDOW, Some(NINFER_OUTPUT))
        );
        assert_eq!(model.reasoning_options().efforts(), NINFER_EFFORTS);
        assert_eq!(
            model.reasoning_options().snap(UNDECLARED_EFFORT),
            Some(SNAPPED_EFFORT)
        );
        assert!(model.supports_cache_breakpoints());
        assert_eq!(changed.max_output_tokens, Some(CHANGED_OUTPUT));
        let held = ProvidersConfig::load();
        assert!(held.is_hub_defined(NINFER));
        assert!(held.get(NINFER).unwrap().api_key.is_none());
    }

    /// Whoever lists models hears that the hub defined a provider, and the
    /// listing it runs then finds the provider's models.
    #[test]
    fn a_hub_provider_wakes_whoever_lists_models() {
        let node = Node::managed();
        let definition = ninfer();
        let spec = format!("{NINFER}/{}", definition.models[0].id);
        let (heard, hears) = mpsc::channel();
        let following = follow_hub_providers(move || {
            heard
                .send(available_model_specs(&ModelPolicy::default()).contains(&spec))
                .is_ok()
        });
        thread::spawn(move || future::block_on(following));

        node.told_defined(vec![keyless(NINFER)], vec![told(&definition).unwrap()]);

        assert!(iter::from_fn(|| hears.recv_timeout(HEARD_WITHIN).ok()).any(identity));
    }

    /// A hub telling again what it told changes nothing this node lists, so
    /// only what changed it relists the models.
    #[test_case(vec![provider_account(WORK)], 0 ; "told_again")]
    #[test_case(vec![provider_account(WORK), provider_account(SPARE)], 1 ; "told_another_account")]
    #[test_case(Vec::new(), 1 ; "told_none")]
    fn only_a_change_to_the_lent_accounts_relists(told: Vec<HubProviderAccount>, relists: usize) {
        let node = Node::leased();
        let before = relists_asked();

        node.told(told);

        assert_eq!(relists_asked() - before, relists);
    }

    #[test_case(DEFINED_URL, 0 ; "defined_again")]
    #[test_case(MOVED_URL, 1 ; "defined_anew")]
    fn only_a_change_to_a_definition_relists(base_url: &str, relists: usize) {
        let node = Node::managed();
        node.told_defined(vec![keyless(DEFINED)], vec![defined(DEFINED)]);
        let before = relists_asked();

        node.told_defined(
            vec![keyless(DEFINED)],
            vec![HubProvider {
                base_url: base_url.to_owned(),
                ..defined(DEFINED)
            }],
        );

        assert_eq!(relists_asked() - before, relists);
    }

    /// A definition that none of the provider accounts told with it belongs to is
    /// never held.
    #[test]
    fn a_hub_provider_with_no_provider_account_is_never_defined() {
        let node = Node::managed();

        node.told_defined(vec![provider_account(WORK)], vec![defined(DEFINED)]);

        assert!(ProvidersConfig::load().get(DEFINED).is_none());
        assert_eq!(node.leases.assigned().len(), 1);
    }

    /// Pins the node cannot read confirm no tenure, so a keyless provider account
    /// of a hub's provider, which needs no lease, goes with the definition.
    #[test]
    fn unreadable_pins_drop_every_hub_provider_and_its_keyless_access() {
        let node = Node::managed();
        node.told_defined(
            vec![keyless(DEFINED), provider_account(WORK)],
            vec![defined(DEFINED)],
        );
        fs::write(node.state.path().join(PINS_FILE), UNREADABLE_PINS).unwrap();

        node.leases.recheck_management();

        assert!(ProvidersConfig::load().get(DEFINED).is_none());
        let assigned = node.leases.assigned();
        assert_eq!(assigned.len(), 1);
        assert_eq!(assigned[0].provider, PROVIDER);
    }

    /// A definition under a slug the node's own provider answers to is
    /// refused, and the hub's provider accounts under it never join that provider.
    #[test]
    fn a_hub_provider_never_takes_the_slug_of_one_of_the_nodes_own() {
        let node = Node::managed();

        node.told_defined(
            vec![keyless(OWN_PROVIDER), provider_account(WORK)],
            vec![defined(OWN_PROVIDER)],
        );

        assert!(!ProvidersConfig::load().is_hub_defined(OWN_PROVIDER));
        let assigned = node.leases.assigned();
        assert_eq!(assigned.len(), 1);
        assert_eq!(assigned[0].provider, PROVIDER);
    }

    #[test]
    fn a_node_refuses_each_provider_past_the_bounds() {
        let mut providers: Vec<HubProvider> = (0..=MAX_HUB_PROVIDERS)
            .map(|position| defined(&format!("{DEFINED}-{position}")))
            .collect();
        providers[0].base_url = UNSAFE_URL.to_owned();
        providers.push(defined(OWN_PROVIDER));

        let (taken, refused) = screen(providers);

        assert_eq!(taken.len(), MAX_HUB_PROVIDERS - 1);
        let codes: Vec<&str> = refused
            .iter()
            .map(|refusal| refusal.code.as_str())
            .collect();
        assert_eq!(
            codes,
            [REFUSED_BASE_URL, REFUSED_TOO_MANY, REFUSED_TOO_MANY]
        );
        let (_, refused) = screen(vec![defined(OWN_PROVIDER)]);
        assert_eq!(refused[0].code, REFUSED_TAKEN);
    }

    #[test_case(|provider| provider.model_list[0].id = REFERENCE.to_owned() ; "a_model_id")]
    #[test_case(|provider| provider.model_defaults.as_mut().unwrap().reasoning_options = Some(ReasoningOptions::new(vec![ReasoningOption::Effort { values: vec![REFERENCE.to_owned()] }])) ; "an_effort_level")]
    fn a_node_refuses_a_definition_that_reads_a_variable_anywhere(change: fn(&mut HubProvider)) {
        let mut provider = told(&ninfer()).unwrap();
        change(&mut provider);

        let (taken, refused) = screen(vec![provider]);

        assert!(taken.is_empty());
        assert_eq!(refused[0].code, REFUSED_DEFINITION);
    }

    #[test]
    fn a_busy_hub_leaves_the_held_lease() {
        let node = Node::leased();
        node.asking(WORK);

        node.answered(
            0,
            LeaseOutcome::Refused {
                code: LEASE_BUSY.to_owned(),
            },
        );

        assert!(node.held());
    }

    #[test]
    fn a_refused_renewal_drops_the_lease() {
        let node = Node::leased();
        node.asking(WORK);

        node.answered(
            0,
            LeaseOutcome::Refused {
                code: LEASE_WITHDRAWN.to_owned(),
            },
        );

        assert!(node.leases.leasing().held.is_empty());
    }

    /// What the managing hub lends of its model endpoints lives in this
    /// process only, marked lent, and goes once the hub's management ends.
    #[test]
    fn a_lent_endpoint_lives_in_memory_only_until_the_tenure_ends() {
        let node = Node::managed();

        node.told_endpoints(vec![
            lent(ModelClass::Decisions, LENT, false),
            lent(ModelClass::Embeddings, LENT, true),
        ]);

        let held = node.leases.lent_endpoints();
        assert!(held.decisions[0].endpoint.lent && !held.decisions[0].keyed);
        assert!(held.embeddings[0].endpoint.lent && held.embeddings[0].keyed);
        assert!(!written_under(node.state.path(), LENT_URL).unwrap());
        assert!(!written_under(&config_dir_path().unwrap(), LENT_URL).unwrap());
        node.hand_over_and_back();
        assert_eq!(node.leases.lent_endpoints(), Default::default());
        node.leases.recheck_management();
        assert!(node.leases.leasing().lent.is_none());
    }

    #[test]
    fn a_node_takes_no_endpoints_told_outside_the_hubs_tenure() {
        let node = Node::managed();

        node.leases.told(
            &node.hub,
            Some(random_id().unwrap()),
            Vec::new(),
            Vec::new(),
            vec![lent(ModelClass::Decisions, LENT, false)],
            Vec::new(),
            Vec::new(),
        );

        assert!(node.leases.leasing().lent.is_none());
    }

    /// A keyed endpoint's key is leased like a provider account's: held in memory
    /// for its term, asked for again before, gone after, and gone with the
    /// endpoint once the hub stops lending it.
    #[test]
    fn a_lent_endpoint_key_is_held_for_its_term_and_withdrawn_with_the_endpoint() {
        let node = Node::managed();
        let endpoint = lent(ModelClass::Embeddings, LENT, true);
        let definition = endpoint.digest();
        node.told_endpoints(vec![endpoint]);
        let answer = node.asking_for(ModelClass::Embeddings.as_str(), LENT);

        node.answered(0, node.granted());

        assert!(answer.try_recv().is_ok());
        assert_eq!(
            node.leases
                .lent_key(EndpointClass::Embeddings, LENT, &definition)
                .as_deref(),
            Some(KEY)
        );
        assert!(
            node.leases
                .lent_key(EndpointClass::Decisions, LENT, &definition)
                .is_none()
        );
        assert!(!written_under(node.state.path(), KEY).unwrap());
        let key = (
            node.hub.clone(),
            ModelClass::Embeddings.as_str().to_owned(),
            LENT.to_owned(),
        );
        let ended = NOW_MS + millis(LEASE_TERM);
        let held = |at| node.leases.held_at(&key, Some(&definition), at);
        assert!(held(ended - 1).is_some());
        assert!(held(ended).is_none());
        node.told_endpoints(Vec::new());
        assert!(node.leases.leasing().held.is_empty());
        assert!(
            node.leases
                .lent_key(EndpointClass::Embeddings, LENT, &definition)
                .is_none()
        );
    }

    /// A hub that moves an endpoint to another address with another key
    /// while a renewal is on its way: the node drops the key it held for
    /// the old definition, a grant asked for that definition is dropped,
    /// and no key is used until the hub lends one for the new definition.
    #[test]
    fn a_renewal_never_lends_a_key_to_an_endpoint_s_old_address() {
        let node = Node::managed();
        let before = lent(ModelClass::Embeddings, LENT, true);
        let mut moved = before.clone();
        moved.base_url = MOVED_URL.to_owned();
        node.told_endpoints(vec![before.clone()]);
        node.asking_for(ModelClass::Embeddings.as_str(), LENT);
        node.answered(0, node.granted());
        let renewal = node.asking_for(ModelClass::Embeddings.as_str(), LENT);

        node.told_endpoints(vec![moved.clone()]);
        node.answered(0, node.granted());

        assert_eq!(renewal.try_recv().unwrap(), withdrawn());
        assert!(node.leases.leasing().held.is_empty());
        let key = |definition: &str| {
            node.leases
                .lent_key(EndpointClass::Embeddings, LENT, definition)
        };
        assert!(key(&before.digest()).is_none());
        assert!(key(&moved.digest()).is_none());
        let lent = node.leases.lent_endpoints();
        assert_eq!(lent.embeddings[0].endpoint.base_url.as_str(), MOVED_URL);
        assert_eq!(lent.embeddings[0].definition, moved.digest());
        node.asking_for(ModelClass::Embeddings.as_str(), LENT);
        node.answered(0, node.granted());
        assert_eq!(key(&moved.digest()).as_deref(), Some(KEY));
        assert!(key(&before.digest()).is_none());
    }

    /// A hub that replaced a lent endpoint's key revokes the lease, and the
    /// node drops its copy before it asks again.
    #[test]
    fn a_revoked_endpoint_key_drops_the_nodes_copy() {
        let node = Node::managed();
        let endpoint = lent(ModelClass::Embeddings, LENT, true);
        node.told_endpoints(vec![endpoint.clone()]);
        node.asking_for(ModelClass::Embeddings.as_str(), LENT);
        node.answered(0, node.granted());

        node.leases
            .revoked(&node.hub, ModelClass::Embeddings.as_str(), LENT);

        assert!(node.leases.leasing().held.is_empty());
        assert!(
            node.leases
                .lent_key(EndpointClass::Embeddings, LENT, &endpoint.digest())
                .is_none()
        );
    }

    /// A busy hub's refusal of an endpoint key is asked for again once a
    /// backoff that doubles with each refusal ends, and a grant ends it.
    #[test]
    fn a_busy_hub_is_asked_again_for_an_endpoint_key_after_a_backoff() {
        let node = Node::managed();
        node.told_endpoints(vec![lent(ModelClass::Embeddings, LENT, true)]);
        let class = ModelClass::Embeddings.as_str();
        let busy = || LeaseOutcome::Refused {
            code: LEASE_BUSY.to_owned(),
        };
        let due = |at: u64| node.leases.leasing().due(&node.hub, at);
        let wanted = vec![(class.to_owned(), LENT.to_owned())];
        let first = millis(BUSY_RETRY_FIRST);

        node.asking_for(class, LENT);
        node.answered(0, busy());
        assert!(due(NOW_MS + first - 1).is_empty());
        assert_eq!(due(NOW_MS + first), wanted);
        node.asking_for(class, LENT);
        assert!(due(NOW_MS + first).is_empty());
        node.answered(0, busy());
        assert!(due(NOW_MS + 2 * first - 1).is_empty());
        assert_eq!(due(NOW_MS + 2 * first), wanted);
        node.asking_for(class, LENT);
        node.answered(0, node.granted());

        assert!(due(NOW_MS + millis(BUSY_RETRY_MAX)).is_empty());
        assert!(node.leases.leasing().busy.is_empty());
    }

    #[test]
    fn a_stale_definition_refusal_drops_the_key() {
        let node = Node::managed();
        node.told_endpoints(vec![lent(ModelClass::Embeddings, LENT, true)]);
        node.asking_for(ModelClass::Embeddings.as_str(), LENT);
        node.answered(0, node.granted());
        node.asking_for(ModelClass::Embeddings.as_str(), LENT);

        node.answered(
            0,
            LeaseOutcome::Refused {
                code: REFUSED_STALE_DEFINITION.to_owned(),
            },
        );

        assert!(node.leases.leasing().held.is_empty());
    }

    /// `lent(class, origin_of, true)`, which the hub lends as `name`.
    fn lent_as(class: ModelClass, name: &str, origin_of: &str) -> HubEndpoint {
        HubEndpoint {
            name: name.to_owned(),
            ..lent(class, origin_of, true)
        }
    }

    impl Node {
        fn state_dir(&self) -> StateDir {
            StateDir::from_path(self.state.path().canonicalize().unwrap())
        }

        fn choose(&self, class: ModelClass, name: &str) {
            active(class)
                .persist_selection(&self.state_dir(), Some(&self.hubs(name)))
                .unwrap();
        }

        fn chosen(&self, class: ModelClass) -> Option<EndpointSelection> {
            active(class).selection(&self.state_dir())
        }

        fn hubs(&self, name: &str) -> EndpointSelection {
            EndpointSelection::Hub {
                hub: self.hub.clone(),
                name: name.to_owned(),
            }
        }

        /// Lends `endpoint`, keyed, with its key leased, as the one in use.
        fn leased_endpoint(endpoint: &HubEndpoint) -> Self {
            let node = Self::managed();
            node.choose(endpoint.class, &endpoint.name);
            node.told_endpoints(vec![endpoint.clone()]);
            node.asking_for(endpoint.class.as_str(), &endpoint.name);
            node.answered(0, node.granted());
            node
        }

        fn lent_key(&self, endpoint: &HubEndpoint) -> Option<String> {
            let class = match endpoint.class {
                ModelClass::Decisions => EndpointClass::Decisions,
                ModelClass::Embeddings => EndpointClass::Embeddings,
            };
            self.leases
                .lent_key(class, &endpoint.name, &endpoint.digest())
        }
    }

    fn active(class: ModelClass) -> ActiveEndpoint {
        match class {
            ModelClass::Decisions => ACTIVE_DECISION_ENDPOINT,
            ModelClass::Embeddings => ACTIVE_EMBEDDING_ENDPOINT,
        }
    }

    /// A hub's rename of the endpoint in use, paired by its origin within
    /// its class, moves the node's key lease and its choice to the new
    /// name. Another origin, or two arrivals sharing the origin, pair
    /// nothing, so the old name is gone with its lease and the choice
    /// lapses under it.
    #[test_case(&[(MOVED_TO, LENT)], true ; "renamed")]
    #[test_case(&[(MOVED_TO, MOVED_TO)], false ; "another_origin")]
    #[test_case(&[(MOVED_TO, LENT), (MOVED_TWIN, LENT)], false ; "two_arrivals")]
    fn a_hubs_endpoint_rename_moves_the_lease_and_the_choice_in_use(
        arrived: &[(&str, &str)],
        follows: bool,
    ) {
        let class = ModelClass::Embeddings;
        let node = Node::leased_endpoint(&lent(class, LENT, true));
        let arrived: Vec<HubEndpoint> = arrived
            .iter()
            .map(|(name, origin_of)| lent_as(class, name, origin_of))
            .collect();

        node.told_endpoints(arrived.clone());

        assert_eq!(node.lent_key(&arrived[0]).is_some(), follows);
        let held: Vec<String> = node
            .leases
            .leasing()
            .held
            .keys()
            .map(|(_, _, name)| name.clone())
            .collect();
        assert_eq!(
            held,
            follows
                .then(|| MOVED_TO.to_owned())
                .into_iter()
                .collect::<Vec<_>>()
        );
        assert_eq!(node.leases.follows.run(), None);
        let chosen = if follows { MOVED_TO } else { LENT };
        assert_eq!(node.chosen(class), Some(node.hubs(chosen)));
    }

    /// The origins of the endpoints the hub lent outlast the process, so a
    /// node that was away when the hub renamed one pairs the rename the
    /// next time the hub tells it, in that endpoint's class alone.
    #[test]
    fn a_hub_endpoint_rename_made_while_the_node_was_away_pairs_on_return() {
        let node = Node::managed();
        node.told_endpoints(vec![
            lent(ModelClass::Decisions, LENT, false),
            lent(ModelClass::Embeddings, LENT, false),
        ]);
        let root = node.state.path().canonicalize().unwrap();
        let tenure = node.tenure();

        let reopened = HubLeases::open(&root, Arc::clone(&node.trust) as Managers).unwrap();
        let renames = reopened.leasing().endpoint_renames(
            &node.hub,
            Some(&tenure),
            &[
                lent_as(ModelClass::Embeddings, MOVED_TO, LENT),
                lent(ModelClass::Decisions, LENT, false),
            ],
        );

        assert_eq!(
            renames,
            [(ModelClass::Embeddings, LENT.to_owned(), MOVED_TO.to_owned())]
        );
    }

    /// A file holds no endpoint origins until a hub lends an endpoint, and
    /// stays readable by a build from before them until then.
    #[test_case(false, PRE_ENDPOINT_ORIGIN_HUB_LEASES_VERSION ; "provider_accounts_alone")]
    #[test_case(true, HUB_LEASES_VERSION ; "an_endpoint_lent")]
    fn a_file_is_written_at_the_oldest_version_that_holds_it(lends: bool, written: u32) {
        let node = Node::managed();
        node.leases.told(
            &node.hub,
            Some(node.tenure()),
            vec![provider_account(WORK)],
            Vec::new(),
            lends
                .then(|| lent(ModelClass::Embeddings, LENT, false))
                .into_iter()
                .collect(),
            Vec::new(),
            Vec::new(),
        );

        let data = fs::read(node.state.path().join(HUB_LEASES_FILE)).unwrap();
        let stored: Stored = serde_json::from_slice(&data).unwrap();
        assert_eq!(stored.version, written);
        assert!(decode(&data).is_some());
    }

    /// A hub's rename onto a name an endpoint of the node's own holds moves
    /// the choice, which lapses there as the name is taken, drops the
    /// key lease, and leaves the node's own endpoint as it was.
    #[test]
    fn a_hubs_rename_onto_a_name_the_node_holds_lapses_as_taken() {
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            return in_own_config(thread::current().name().unwrap(), &[]);
        }
        let class = ModelClass::Decisions;
        let node = Node::leased_endpoint(&lent(class, LENT, true));
        let mut file = ProvidersFile::load().unwrap();
        file.upsert_endpoint(OWN_ENDPOINT, &own_decisions())
            .unwrap();
        file.save().unwrap();

        node.told_endpoints(vec![lent_as(class, OWN_ENDPOINT, LENT)]);

        assert_eq!(node.leases.follows.run(), None);
        assert_eq!(node.chosen(class), Some(node.hubs(OWN_ENDPOINT)));
        assert!(node.leases.leasing().held.is_empty());
        let refused = node
            .leases
            .leasing()
            .lent
            .as_ref()
            .map(|lent| lent.refused.clone())
            .unwrap_or_default();
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0].code, REFUSED_NAME_TAKEN);
        let file = ProvidersFile::load().unwrap();
        assert_eq!(
            file.endpoints::<DecisionEndpointDef>().get(OWN_ENDPOINT),
            Some(&own_decisions())
        );
        println!("{OWN_CONFIG_DONE}");
    }

    fn own_decisions() -> DecisionEndpointDef {
        DecisionEndpointDef {
            protocol: DecisionProtocol::OpenAI,
            base_url: OWN_URL.to_owned(),
            model: Some(LENT_MODEL.to_owned()),
            api_key: None,
            allow_http: None,
            images: None,
            usage_provider: None,
        }
    }

    /// An endpoint of the node's own that takes a lent endpoint's name after
    /// the hub lent it drops the hub's with its key and refuses it, and once
    /// the name is free again the hub's is taken back.
    #[test]
    fn a_name_the_node_takes_later_drops_the_hubs_endpoint_and_its_key() {
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            return in_own_config(thread::current().name().unwrap(), &[]);
        }
        let node = Node::managed();
        let endpoint = lent(ModelClass::Decisions, OWN_ENDPOINT, true);
        node.told_endpoints(vec![endpoint.clone()]);
        node.asking_for(ModelClass::Decisions.as_str(), OWN_ENDPOINT);
        node.answered(0, node.granted());
        let key = || {
            node.leases
                .lent_key(EndpointClass::Decisions, OWN_ENDPOINT, &endpoint.digest())
        };
        let refused = || {
            node.leases
                .leasing()
                .lent
                .as_ref()
                .map(|lent| lent.refused.clone())
                .unwrap_or_default()
        };
        assert_eq!(key().as_deref(), Some(KEY));

        let mut file = ProvidersFile::load().unwrap();
        file.upsert_endpoint(OWN_ENDPOINT, &own_decisions())
            .unwrap();
        file.save().unwrap();
        node.leases.rescreen();

        assert!(node.leases.lent_endpoints().decisions.is_empty());
        assert!(key().is_none());
        let taken = refused();
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].name, OWN_ENDPOINT);
        assert_eq!(taken[0].code, REFUSED_NAME_TAKEN);

        file.remove_endpoint::<DecisionEndpointDef>(OWN_ENDPOINT);
        file.save().unwrap();
        node.leases.rescreen();

        assert_eq!(node.leases.lent_endpoints().decisions.len(), 1);
        assert!(refused().is_empty());
        println!("{OWN_CONFIG_DONE}");
    }

    /// Sessions hear once for each change of what the hub lends or of an
    /// endpoint's key, and never for a change that leaves both as they were.
    #[test]
    fn sessions_hear_each_change_of_the_lent_endpoints_and_keys() {
        let heard = Arc::new(AtomicUsize::new(0));
        let _listener = follow::listen({
            let heard = Arc::clone(&heard);
            move || {
                heard.fetch_add(1, Ordering::SeqCst);
            }
        });
        let count = || heard.load(Ordering::SeqCst);
        let node = Node::managed();
        let endpoint = lent(ModelClass::Decisions, LENT, true);

        node.told_endpoints(vec![endpoint.clone()]);
        assert_eq!(count(), 1, "{NOT_HEARD}");
        node.told_endpoints(vec![endpoint]);
        assert_eq!(count(), 1, "{NOT_HEARD}");

        node.asking_for(ModelClass::Decisions.as_str(), LENT);
        node.answered(0, node.granted());
        assert_eq!(count(), 2, "{NOT_HEARD}");

        node.leases
            .revoked(&node.hub, ModelClass::Decisions.as_str(), LENT);
        assert_eq!(count(), 3, "{NOT_HEARD}");

        node.told_endpoints(Vec::new());
        assert_eq!(count(), 4, "{NOT_HEARD}");
    }

    /// A hub endpoint under a name an endpoint of the node's own class
    /// already answers to is refused, while the same name in the other
    /// class is taken.
    #[test]
    fn a_lent_endpoint_never_takes_the_name_of_one_of_the_nodes_own() {
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            return in_own_config(thread::current().name().unwrap(), &[]);
        }
        let mut file = ProvidersFile::load().unwrap();
        file.upsert_endpoint(OWN_ENDPOINT, &own_decisions())
            .unwrap();
        file.save().unwrap();

        let (taken, refused) = screen_endpoints(vec![
            lent(ModelClass::Decisions, OWN_ENDPOINT, false),
            lent(ModelClass::Embeddings, OWN_ENDPOINT, false),
        ]);

        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].0.class, ModelClass::Embeddings);
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0].class, ModelClass::Decisions);
        assert_eq!(refused[0].code, REFUSED_NAME_TAKEN);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_node_refuses_each_endpoint_out_of_shape_or_past_the_bounds() {
        let mut told: Vec<HubEndpoint> = (0..=MAX_HUB_ENDPOINTS)
            .map(|position| lent(ModelClass::Decisions, &format!("{LENT}-{position}"), false))
            .collect();
        told[0].base_url = UNSAFE_URL.to_owned();
        told[1].protocol = UNKNOWN_PROTOCOL.to_owned();
        told[3].name = told[2].name.clone();

        let (taken, refused) = screen_endpoints(told);

        assert_eq!(taken.len(), MAX_HUB_ENDPOINTS - 3);
        let codes: Vec<&str> = refused
            .iter()
            .map(|refusal| refusal.code.as_str())
            .collect();
        assert_eq!(
            codes,
            [
                REFUSED_BASE_URL,
                REFUSED_PROTOCOL,
                REFUSED_NAME_TAKEN,
                REFUSED_TOO_MANY
            ]
        );
    }
}
