//! The process-wide account pools, one per provider slug. A pool is the union
//! of the accounts `providers.toml` lists, the credentials `caudra auth login`
//! stored, the provider-level `api_key`, and the provider's environment
//! variable, in that priority order. Every routed provider of a slug shares
//! its pool's quota readings, conversation lineages, and per-account provider
//! instances, so `provider_for_slug` stays cheap to call from anywhere.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::env;
use std::hash::{Hash, Hasher};
use std::mem;
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant};

use caudra_config::providers::{
    CredentialDef, ProviderDef, ProvidersConfig, QuotaWindowName, SwitchStrategy, SwitchingDef,
};
use caudra_storage::StateDir;
use caudra_storage::auth::now_millis;
use caudra_storage::credentials::{
    AccountIdentity, CredentialId, CredentialName, CredentialSelection, SavedSelection,
    StoredCredential, StoredCredentialHealth, StoredSecret, list_credential_providers,
    list_credentials, lock_credential_edits, persist_saved_selection, read_saved_selection,
    save_credential_health,
};
use tracing::warn;

use super::credential::{AccountCredential, AccountSecret, CredentialSource, SourceKind};
use super::health::{HealthBook, QuotaSource};
use super::hub::{HubAccountKind, HubAssignment, Lease, hub_credentials};
use super::manage::PoolChangeError;
use super::policy::{
    Candidate, Lineage, PolicyInput, Selection, Strategy, Thresholds, Unusable, assess, next_up,
};
use super::quota::{QuotaWindow, WindowKind};
use super::route::{AccountTier, SelectionMode};
use crate::AgentError;
use crate::model::Billing;
use crate::model_data::{Current, current};
use crate::provider::{
    CredentialSpec, Provider, create_for_account, credential_spec, credential_spec_in,
};
use crate::providers::{Timeouts, custom};
use crate::types::ProviderUsage;

/// How often a cold decision re-reads config, stored credentials, and the
/// selection, so changes another process made reach this one.
const SNAPSHOT_REFRESH: Duration = Duration::from_secs(5);
const CONFIG_ACCOUNT: &str = "config";
const ENV_ACCOUNT: &str = "env";
pub(crate) const KEYLESS_ACCOUNT: &str = "default";
const KEYLESS_ALTERNATE: &str = "local";
const ENV_KEY_SEPARATOR: char = ',';
const OVERRIDE_SEPARATOR: char = ':';
const OVERRIDE_LIST_SEPARATOR: char = ',';
/// What a hub account's pool name ends with, so it never takes a local
/// account's name.
const HUB_SUFFIX: &str = "-hub";
/// How many numbered pool names a hub account tries before it is left out.
const MAX_HUB_NAME_TRIES: usize = 16;

#[cfg(test)]
pub(crate) type ProviderFactory = Arc<
    dyn Fn(&AccountCredential, Timeouts) -> Result<Box<dyn Provider>, AgentError> + Send + Sync,
>;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AccountOverrideError {
    #[error("`{0}` must look like PROVIDER:ACCOUNT or PROVIDER:auto")]
    Shape(String),
    #[error("`{spec}`: {source}")]
    Name {
        spec: String,
        #[source]
        source: caudra_storage::credentials::CredentialNameError,
    },
}

/// One account of a pool. `credential` is `None` for an account that is
/// listed but signed out, or a hub account with no lease while its hub is
/// unreachable.
#[derive(Clone, Debug)]
pub(crate) struct AccountSlot {
    pub name: CredentialName,
    pub credential: Option<AccountCredential>,
    pub fallback: bool,
    /// This machine's own sessions never use it, though a hub lends it.
    pub lend_only: bool,
    pub configured: bool,
    /// The hub that lends a hub account, its own name for it, and how it
    /// signs in.
    pub hub: Option<HubSlot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HubSlot {
    pub hub: String,
    pub account: CredentialName,
    pub kind: HubAccountKind,
}

impl AccountSlot {
    /// The credential this machine's own sessions may sign with: none for an
    /// account that is signed out or lend only. Every path that sends a
    /// request, lists models, or reports the provider usable here goes
    /// through it, while renewal and quota reads keep using `credential`.
    pub(crate) fn local_credential(&self) -> Option<&AccountCredential> {
        self.credential.as_ref().filter(|_| !self.lend_only)
    }

    pub(crate) fn billing(&self) -> Billing {
        self.credential
            .as_ref()
            .map_or(Billing::Api, AccountCredential::billing)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PoolSnapshot {
    pub accounts: Vec<AccountSlot>,
    pub selection: CredentialSelection,
    pub overridden: bool,
    pub strategy: Strategy,
    pub thresholds: Thresholds,
    pub watched: Option<Vec<&'static str>>,
    /// The provider's `providers.toml` entry, hashed, so an edited base URL or
    /// header builds fresh provider instances.
    pub config_digest: u64,
}

impl PoolSnapshot {
    pub(crate) fn mode(&self) -> SelectionMode {
        match self.selection {
            CredentialSelection::Auto => SelectionMode::Auto,
            CredentialSelection::Pinned(_) => SelectionMode::Pinned,
        }
    }

    pub(crate) fn position(&self, name: &str) -> Option<usize> {
        self.accounts
            .iter()
            .position(|slot| slot.name.as_str() == name)
    }

    fn signed_in(&self) -> usize {
        self.accounts
            .iter()
            .filter(|slot| slot.credential.is_some())
            .count()
    }

    fn fingerprints(&self) -> Vec<(String, Option<String>)> {
        self.accounts
            .iter()
            .map(|slot| {
                (
                    slot.name.to_string(),
                    slot.credential.as_ref().map(AccountCredential::fingerprint),
                )
            })
            .collect()
    }
}

enum SnapshotSource {
    Live,
    #[cfg(test)]
    Fixed(ProviderFactory),
}

/// Why requests may not go to an account, beyond its quota.
#[derive(Default)]
struct Failures {
    auth: HashSet<String>,
    /// (account, model id)
    models: HashSet<(String, String)>,
}

/// (account, credential fingerprint, config digest, connect ms, stream ms)
type InstanceKey = (String, String, u64, u128, u128, u64);

pub(crate) struct SlugState {
    pub slug: String,
    source: SnapshotSource,
    storage: Option<StateDir>,
    snapshot: Mutex<(Arc<PoolSnapshot>, Instant)>,
    pub health: HealthBook,
    pub lineages: Mutex<super::router::Lineages>,
    instances: Mutex<HashMap<InstanceKey, Arc<dyn Provider>>>,
    failures: Mutex<Failures>,
}

impl SlugState {
    fn live(slug: &str) -> Result<Self, AgentError> {
        let storage = registry_storage();
        let snapshot = build_snapshot(slug, storage.as_ref(), &current())?;
        Ok(Self::new(slug, SnapshotSource::Live, storage, snapshot))
    }

    fn new(
        slug: &str,
        source: SnapshotSource,
        storage: Option<StateDir>,
        snapshot: PoolSnapshot,
    ) -> Self {
        Self {
            slug: slug.to_owned(),
            source,
            storage,
            snapshot: Mutex::new((Arc::new(snapshot), Instant::now())),
            health: HealthBook::new(slug),
            lineages: Mutex::new(super::router::Lineages::default()),
            instances: Mutex::new(HashMap::new()),
            failures: Mutex::new(Failures::default()),
        }
    }

    #[cfg(test)]
    pub(crate) fn fixed(slug: &str, factory: ProviderFactory, snapshot: PoolSnapshot) -> Self {
        Self::new(slug, SnapshotSource::Fixed(factory), None, snapshot)
    }

    #[cfg(test)]
    pub(crate) fn replace_snapshot(&self, snapshot: PoolSnapshot) {
        self.install(snapshot);
    }

    /// Takes a fresh pool, following each account that only changed its name
    /// and dropping the instances of every name that left. Returns whether
    /// any credential changed.
    fn install(&self, fresh: PoolSnapshot) -> bool {
        let fresh = Arc::new(fresh);
        let (previous, _) = mem::replace(
            &mut *self.snapshot.lock().unwrap(),
            (Arc::clone(&fresh), Instant::now()),
        );
        for (from, to) in renamed(&previous, &fresh) {
            self.follow(&from, &to);
        }
        self.instances.lock().unwrap().retain(|(name, ..), _| {
            fresh
                .accounts
                .iter()
                .any(|slot| slot.name.as_str() == name && slot.credential.is_some())
        });
        previous.fingerprints() != fresh.fingerprints()
    }

    /// Moves what this process knows of `from` over to `to`, the same
    /// account under a new name.
    fn follow(&self, from: &str, to: &str) {
        self.lineages.lock().unwrap().follow(from, to);
        {
            let mut failures = self.failures.lock().unwrap();
            if failures.auth.remove(from) {
                failures.auth.insert(to.to_owned());
            }
            failures.models = mem::take(&mut failures.models)
                .into_iter()
                .map(|(account, model)| {
                    let account = if account == from {
                        to.to_owned()
                    } else {
                        account
                    };
                    (account, model)
                })
                .collect();
        }
        self.health.rename(from, to);
    }

    pub(crate) fn snapshot(&self) -> Arc<PoolSnapshot> {
        Arc::clone(&self.snapshot.lock().unwrap().0)
    }

    /// Re-reads the pool when it is older than the refresh interval, or
    /// always with `force`. Returns whether any credential changed.
    pub(crate) fn refresh(&self, force: bool) -> bool {
        self.refresh_with_data(force, &current())
    }

    pub(crate) fn refresh_with_data(&self, force: bool, data: &Current) -> bool {
        if !matches!(self.source, SnapshotSource::Live) {
            return false;
        }
        let due = force || self.snapshot.lock().unwrap().1.elapsed() >= SNAPSHOT_REFRESH;
        if !due {
            return false;
        }
        let fresh = match build_snapshot(&self.slug, self.storage.as_ref(), data) {
            Ok(fresh) => fresh,
            Err(error) => {
                warn!(provider = %self.slug, %error, "keeping the previous account pool");
                self.snapshot.lock().unwrap().1 = Instant::now();
                return false;
            }
        };
        self.install(fresh)
    }

    /// Quota readings are shared through storage only once there is more
    /// than one account to choose between.
    pub(crate) fn shares_health(&self) -> bool {
        self.snapshot().signed_in() > 1
    }

    pub(crate) fn reload_health(&self) {
        if let Some(storage) = self.storage.as_ref().filter(|_| self.shares_health()) {
            self.health.reload_if_due(storage);
        }
    }

    pub(crate) fn persist_health(&self, row: Option<StoredCredentialHealth>) {
        let Some(row) = row else {
            return;
        };
        self.report_to_hub(&row);
        let Some(storage) = self.storage.clone() else {
            return;
        };
        if !self.shares_health() {
            return;
        }
        smol::spawn(smol::unblock(move || {
            if let Err(error) = save_credential_health(&storage, &row) {
                warn!(provider = %row.provider, account = %row.credential, %error, "failed to store account health");
            }
        }))
        .detach();
    }

    /// Tells the hub that lends the account what this node read of its
    /// quota, so the hub sees every node's reading.
    fn report_to_hub(&self, row: &StoredCredentialHealth) {
        let snapshot = self.snapshot();
        let Some(CredentialSource::Hub { hub, account }) = snapshot
            .position(&row.credential)
            .and_then(|index| snapshot.accounts[index].credential.as_ref())
            .map(|credential| &credential.source)
        else {
            return;
        };
        if let Some(lender) = hub_credentials() {
            lender.report_quota(hub, &self.slug, account, row);
        }
    }

    pub(crate) fn instance(
        &self,
        credential: &AccountCredential,
        timeouts: Timeouts,
        data: &Arc<Current>,
    ) -> Result<Arc<dyn Provider>, AgentError> {
        let key = (
            credential.id.name.to_string(),
            credential.fingerprint(),
            self.snapshot().config_digest,
            timeouts.connect.as_millis(),
            timeouts.stream.as_millis(),
            data.revision,
        );
        if let Some(instance) = self.instances.lock().unwrap().get(&key) {
            return Ok(Arc::clone(instance));
        }
        let built: Arc<dyn Provider> = Arc::from(match &self.source {
            SnapshotSource::Live => create_for_account(&self.slug, credential, timeouts, data)?,
            #[cfg(test)]
            SnapshotSource::Fixed(factory) => factory(credential, timeouts)?,
        });
        let mut instances = self.instances.lock().unwrap();
        instances.retain(|(name, fingerprint, digest, _, _, revision), _| {
            name != &key.0 || (fingerprint == &key.1 && *digest == key.2 && *revision == key.5)
        });
        Ok(Arc::clone(instances.entry(key).or_insert(built)))
    }

    pub(crate) fn built_instances(&self) -> Vec<Arc<dyn Provider>> {
        self.instances.lock().unwrap().values().cloned().collect()
    }

    pub(crate) fn unusable(&self, slot: &AccountSlot, model_id: &str) -> Option<Unusable> {
        if slot.lend_only {
            return Some(Unusable::LendOnly);
        }
        if slot.credential.is_none() {
            return Some(Unusable::SignedOut);
        }
        let failures = self.failures.lock().unwrap();
        let name = slot.name.as_str();
        if failures.auth.contains(name) {
            Some(Unusable::AuthFailed)
        } else if failures
            .models
            .contains(&(name.to_owned(), model_id.to_owned()))
        {
            Some(Unusable::ModelUnsupported)
        } else {
            None
        }
    }

    pub(crate) fn mark_auth_failed(&self, account: &str) {
        self.failures
            .lock()
            .unwrap()
            .auth
            .insert(account.to_owned());
    }

    pub(crate) fn mark_model_unsupported(&self, account: &str, model_id: &str) {
        self.failures
            .lock()
            .unwrap()
            .models
            .insert((account.to_owned(), model_id.to_owned()));
    }

    /// Lifts a refusal that left nowhere better to go, so the next request
    /// meets the provider's own error rather than an empty pool.
    pub(crate) fn forgive(&self, account: &str, model_id: &str) {
        let mut failures = self.failures.lock().unwrap();
        failures.auth.remove(account);
        failures
            .models
            .remove(&(account.to_owned(), model_id.to_owned()));
    }

    pub(crate) fn clear_auth_failures(&self) {
        self.failures.lock().unwrap().auth.clear();
    }

    pub(crate) fn now_ms(&self) -> u64 {
        now_millis()
    }
}

static POOLS: LazyLock<Mutex<HashMap<String, Arc<SlugState>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static OVERRIDES: LazyLock<RwLock<HashMap<String, CredentialSelection>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));
/// The kinds of credential source every pool takes, every kind when `None`.
static ALLOWED_SOURCES: RwLock<Option<Vec<SourceKind>>> = RwLock::new(None);

/// Narrows every pool to accounts from `sources`, or opens it to every
/// source again with `None`.
pub fn set_allowed_sources(sources: Option<Vec<SourceKind>>) {
    *ALLOWED_SOURCES.write().unwrap() = sources;
    invalidate(None);
}

/// Unit tests never read or write the developer's real state directory.
fn registry_storage() -> Option<StateDir> {
    if cfg!(test) {
        None
    } else {
        StateDir::resolve().ok()
    }
}

/// The slug's shared state, its pool re-read so a caller building a provider
/// sees what is configured and stored right now.
pub(crate) fn slug_state(slug: &str) -> Result<Arc<SlugState>, AgentError> {
    let existing = POOLS.lock().unwrap().get(slug).cloned();
    if let Some(state) = existing {
        state.refresh(true);
        return Ok(state);
    }
    let state = Arc::new(SlugState::live(slug)?);
    Ok(Arc::clone(
        POOLS
            .lock()
            .unwrap()
            .entry(slug.to_owned())
            .or_insert(state),
    ))
}

/// The providers `/accounts` lists: `current` first, then
/// [`listed_providers`].
pub fn account_providers(current: &str) -> Vec<String> {
    let mut providers = vec![current.to_owned()];
    for provider in listed_providers() {
        if !providers.contains(&provider) {
            providers.push(provider);
        }
    }
    providers
}

/// The order Auto moves conversations across, then every other provider
/// with a stored or configured account.
pub fn listed_providers() -> Vec<String> {
    let config = ProvidersConfig::load();
    let stored = registry_storage()
        .map(|dir| {
            list_credential_providers(&dir).unwrap_or_else(|error| {
                warn!(%error, "failed to list providers with stored accounts");
                Vec::new()
            })
        })
        .unwrap_or_default();
    let mut configured: Vec<&String> = config
        .providers
        .iter()
        .filter(|(_, definition)| !definition.credentials.is_empty())
        .map(|(slug, _)| slug)
        .collect();
    configured.sort();
    let lent: Vec<String> = hub_credentials()
        .map(|lender| {
            lender
                .assigned()
                .into_iter()
                .map(|assignment| assignment.provider)
                .collect()
        })
        .unwrap_or_default();
    let mut providers = Vec::new();
    for provider in config
        .provider_order()
        .iter()
        .chain(&stored)
        .chain(configured)
        .chain(&lent)
    {
        if !providers.contains(provider) {
            providers.push(provider.clone());
        }
    }
    providers
}

/// Another provider's state, for weighing a move to it: its pool and quota
/// readings as fresh as the refresh interval keeps them, and `None` when it
/// has no signed-in account. Blocks on storage, so callers run it unblocked.
pub(crate) fn peer_state(slug: &str) -> Option<Arc<SlugState>> {
    let existing = POOLS.lock().unwrap().get(slug).cloned();
    let state = match existing {
        Some(state) => {
            state.refresh(false);
            state
        }
        None => {
            let state = Arc::new(SlugState::live(slug).ok()?);
            Arc::clone(
                POOLS
                    .lock()
                    .unwrap()
                    .entry(slug.to_owned())
                    .or_insert(state),
            )
        }
    };
    state.reload_health();
    Some(state)
}

#[cfg(test)]
pub(crate) fn register_pool(state: Arc<SlugState>) {
    POOLS.lock().unwrap().insert(state.slug.clone(), state);
}

/// Whether what the managing hub lends for `slug` may sign in here: never
/// once this machine's own `providers.toml` defines a custom provider
/// under that slug, whose base URL the hub never chose.
pub(crate) fn hub_accounts_join(config: &ProvidersConfig, slug: &str) -> bool {
    !config.refuses_hub_provider(slug) && custom::own_definition(slug, config).is_none()
}

fn build_snapshot(
    slug: &str,
    storage: Option<&StateDir>,
    data: &Current,
) -> Result<PoolSnapshot, AgentError> {
    let spec = credential_spec_in(slug, data)?;
    let config = ProvidersConfig::load();
    let definition = config.get(slug);
    let stored = storage
        .map(|dir| {
            list_credentials(dir, slug).unwrap_or_else(|error| {
                warn!(provider = slug, %error, "failed to list stored accounts");
                Vec::new()
            })
        })
        .unwrap_or_default();
    let configured = definition.map_or(&[][..], |definition| definition.credentials.as_slice());
    let mut accounts = if config.is_hub_defined(slug) {
        Vec::new()
    } else {
        union(slug, &spec, configured, stored)
    };
    let lender = hub_credentials();
    let assigned: Vec<HubAssignment> = lender
        .as_ref()
        .filter(|_| hub_accounts_join(&config, slug))
        .map(|lender| {
            lender
                .assigned()
                .into_iter()
                .filter(|assignment| assignment.provider == slug)
                .collect()
        })
        .unwrap_or_default();
    let overridden = OVERRIDES.read().unwrap().get(slug).cloned();
    // An empty pool has nothing to pin, and offline model listing builds one
    // per catalog provider, so it skips the database read.
    let saved = match (&overridden, storage) {
        (None, Some(dir)) if !accounts.is_empty() || !assigned.is_empty() => {
            read_saved_selection(dir, slug)
        }
        _ => SavedSelection::default(),
    };
    if let Some(lender) = lender {
        let own_pin = match &saved {
            SavedSelection::Own(CredentialSelection::Pinned(name)) => Some(name),
            _ => None,
        };
        add_hub_slots(&mut accounts, slug, &assigned, own_pin, |assignment| {
            lender.held(&assignment.hub, slug, &assignment.account)
        });
    }
    let allowed = ALLOWED_SOURCES.read().unwrap().clone();
    accounts.retain(|slot| takes_source(slot, allowed.as_deref()));
    let switching = definition
        .and_then(|definition| definition.switching.clone())
        .unwrap_or_default();
    let (selection, overridden) = match overridden {
        Some(selection) => (selection, true),
        None => (resolve(saved, &accounts), false),
    };
    Ok(PoolSnapshot {
        accounts,
        selection,
        overridden,
        strategy: strategy(&switching),
        thresholds: thresholds(&switching),
        watched: switching.windows.as_ref().map(|windows| {
            windows
                .iter()
                .map(|window| QuotaWindowName::as_str(*window))
                .collect()
        }),
        config_digest: config_digest(definition),
    })
}

/// The selection `saved` names in a pool of `accounts`: a pin of this
/// machine's own account as it is, and a pin of a hub's account by the name
/// its slot has now, automatic once the pool no longer lists it.
fn resolve(saved: SavedSelection, accounts: &[AccountSlot]) -> CredentialSelection {
    match saved {
        SavedSelection::Own(selection) => selection,
        SavedSelection::Hub {
            hub,
            credential: account,
        } => accounts
            .iter()
            .find(|slot| {
                slot.hub
                    .as_ref()
                    .is_some_and(|lent| lent.hub == hub && lent.account == account)
            })
            .map_or(CredentialSelection::Auto, |slot| {
                CredentialSelection::Pinned(slot.name.clone())
            }),
    }
}

/// What to save for `selection` of `provider`'s pool: a pin of a hub
/// account by its hub and the hub's own name, so a local account that later
/// takes the name it shows never inherits the pin.
fn saved_selection(provider: &str, selection: &CredentialSelection) -> SavedSelection {
    let CredentialSelection::Pinned(name) = selection else {
        return SavedSelection::Own(selection.clone());
    };
    slug_state(provider)
        .ok()
        .and_then(|state| {
            state
                .snapshot()
                .accounts
                .iter()
                .find(|slot| &slot.name == name)
                .and_then(|slot| slot.hub.clone())
        })
        .map_or_else(
            || SavedSelection::Own(selection.clone()),
            |lent| SavedSelection::Hub {
                hub: lent.hub,
                credential: lent.account,
            },
        )
}

/// `(from, to)` for each stored account that left the pool under one name
/// while exactly one arrival is the same account, and no other leaver claims
/// that arrival.
fn renamed(before: &PoolSnapshot, after: &PoolSnapshot) -> Vec<(String, String)> {
    let arrived = stored_only_in(after, before);
    let pairs: Vec<(&AccountCredential, &AccountCredential)> = stored_only_in(before, after)
        .into_iter()
        .filter_map(|left| {
            let mut matches = arrived.iter().filter(|arrival| same_account(left, arrival));
            let arrival = matches.next()?;
            matches.next().is_none().then_some((left, *arrival))
        })
        .collect();
    pairs
        .iter()
        .filter(|(_, arrival)| {
            pairs
                .iter()
                .filter(|(_, other)| other.id == arrival.id)
                .count()
                == 1
        })
        .map(|(left, arrival)| (left.id.name.to_string(), arrival.id.name.to_string()))
        .collect()
}

fn stored_only_in<'a>(
    snapshot: &'a PoolSnapshot,
    other: &PoolSnapshot,
) -> Vec<&'a AccountCredential> {
    snapshot
        .accounts
        .iter()
        .filter(|slot| other.position(slot.name.as_str()).is_none())
        .filter_map(|slot| slot.credential.as_ref())
        .filter(|credential| credential.source == CredentialSource::Stored)
        .collect()
}

/// A login is the same account when the provider names the same identity;
/// a key, when it is the same key.
fn same_account(left: &AccountCredential, right: &AccountCredential) -> bool {
    match (&left.secret, &right.secret) {
        (AccountSecret::OAuth(_), AccountSecret::OAuth(_)) => {
            left.identity.same_as(&right.identity)
        }
        (AccountSecret::ApiKey { .. }, AccountSecret::ApiKey { .. }) => {
            left.fingerprint() == right.fingerprint()
        }
        _ => false,
    }
}

fn config_digest(definition: Option<&ProviderDef>) -> u64 {
    let mut hasher = DefaultHasher::new();
    serde_json::to_string(&definition)
        .unwrap_or_default()
        .hash(&mut hasher);
    hasher.finish()
}

fn strategy(switching: &SwitchingDef) -> Strategy {
    match switching.strategy {
        SwitchStrategy::Drain => Strategy::Drain,
        SwitchStrategy::Ordered => Strategy::Ordered,
        SwitchStrategy::Paced => Strategy::Paced,
    }
}

fn thresholds(switching: &SwitchingDef) -> Thresholds {
    Thresholds {
        switch_below: f32::from(switching.switch_below),
        prefer_below: f32::from(switching.prefer_below),
    }
}

fn union(
    slug: &str,
    spec: &CredentialSpec,
    configured: &[CredentialDef],
    mut stored: Vec<(CredentialName, StoredCredential)>,
) -> Vec<AccountSlot> {
    let mut slots: Vec<AccountSlot> = Vec::new();
    let mut used_env = HashSet::new();
    for definition in configured {
        let Ok(name) = CredentialName::new(definition.name.as_str()) else {
            continue;
        };
        let credential = match &definition.api_key_env {
            Some(var) => {
                used_env.insert(var.clone());
                stored.retain(|(stored_name, _)| stored_name != &name);
                env_keys(var).into_iter().next().map(|key| {
                    api_key_credential(slug, &name, key, CredentialSource::Env(var.clone()))
                })
            }
            None => stored
                .iter()
                .position(|(stored_name, _)| stored_name == &name)
                .map(|index| stored_credential(slug, stored.remove(index))),
        };
        if credential
            .as_ref()
            .is_some_and(|credential| definition.fallback && credential.is_oauth())
        {
            warn!(provider = slug, account = %name, "`fallback` only applies to API-key accounts; ignoring it");
        }
        slots.push(AccountSlot {
            hub: None,
            fallback: definition.fallback,
            lend_only: definition.lend_only,
            name,
            credential,
            configured: true,
        });
    }
    for (name, account) in stored {
        slots.push(AccountSlot {
            hub: None,
            credential: Some(stored_credential(slug, (name.clone(), account))),
            name,
            fallback: false,
            lend_only: false,
            configured: false,
        });
    }
    if let Some(key) = spec.config_key.clone() {
        push_implicit(
            &mut slots,
            slug,
            CONFIG_ACCOUNT,
            key,
            CredentialSource::Config,
        );
    }
    if let Some((var, keys)) = spec
        .env_vars
        .iter()
        .filter(|var| !used_env.contains(*var))
        .map(|var| (var, env_keys(var)))
        .find(|(_, keys)| !keys.is_empty())
    {
        let numbered = keys.len() > 1;
        for (position, key) in keys.into_iter().enumerate() {
            let name = if numbered {
                format!("{ENV_ACCOUNT}-{}", position + 1)
            } else {
                ENV_ACCOUNT.to_owned()
            };
            push_implicit(
                &mut slots,
                slug,
                &name,
                key,
                CredentialSource::Env(var.clone()),
            );
        }
    }
    if spec.keyless && slots.iter().all(|slot| slot.credential.is_none()) {
        let name = [KEYLESS_ACCOUNT, KEYLESS_ALTERNATE]
            .into_iter()
            .find(|name| slots.iter().all(|slot| slot.name.as_str() != *name))
            .and_then(|name| CredentialName::new(name).ok());
        if let Some(name) = name {
            slots.push(AccountSlot {
                hub: None,
                credential: Some(AccountCredential {
                    id: CredentialId::new(slug, name.clone()),
                    secret: AccountSecret::Keyless,
                    source: CredentialSource::Config,
                    identity: AccountIdentity::default(),
                }),
                name,
                fallback: false,
                lend_only: false,
                configured: false,
            });
        }
    }
    slots
}

fn push_implicit(
    slots: &mut Vec<AccountSlot>,
    slug: &str,
    name: &str,
    key: String,
    source: CredentialSource,
) {
    let Ok(name) = CredentialName::new(name) else {
        return;
    };
    if slots.iter().any(|slot| slot.name == name) {
        return;
    }
    slots.push(AccountSlot {
        hub: None,
        credential: Some(api_key_credential(slug, &name, key, source)),
        name,
        fallback: false,
        lend_only: false,
        configured: false,
    });
}

/// Adds a slot for each hub account in `assigned`, named after the hub's
/// own name with [`HUB_SUFFIX`] and a number when that is taken, by another
/// account or by `own_pin`, the name of this machine's pinned account, so it
/// never takes another account's name or its pin. A slot signs in with the
/// lease `held` finds, and has no credential without one.
fn add_hub_slots(
    slots: &mut Vec<AccountSlot>,
    slug: &str,
    assigned: &[HubAssignment],
    own_pin: Option<&CredentialName>,
    held: impl Fn(&HubAssignment) -> Option<Lease>,
) {
    for assignment in assigned {
        let Some(name) = (1..=MAX_HUB_NAME_TRIES)
            .map(|number| match number {
                1 => format!("{}{HUB_SUFFIX}", assignment.account),
                _ => format!("{}{HUB_SUFFIX}-{number}", assignment.account),
            })
            .filter_map(|name| CredentialName::new(name).ok())
            .find(|name| Some(name) != own_pin && slots.iter().all(|slot| &slot.name != name))
        else {
            warn!(provider = slug, account = %assignment.account, "left out a hub account with no free name");
            continue;
        };
        let secret = match assignment.kind {
            HubAccountKind::Keyless => Some(AccountSecret::Keyless),
            HubAccountKind::Subscription | HubAccountKind::ApiKey => {
                held(assignment).map(AccountSecret::from)
            }
        };
        let credential = secret.map(|secret| AccountCredential {
            id: CredentialId::new(slug, name.clone()),
            secret,
            source: CredentialSource::Hub {
                hub: assignment.hub.clone(),
                account: assignment.account.clone(),
            },
            identity: AccountIdentity::default(),
        });
        slots.push(AccountSlot {
            name,
            credential,
            fallback: false,
            lend_only: false,
            configured: false,
            hub: Some(HubSlot {
                hub: assignment.hub.clone(),
                account: assignment.account.clone(),
                kind: assignment.kind,
            }),
        });
    }
}

/// Whether a pool that takes only `allowed` sources, or every source
/// when `None`, keeps `slot`. A signed-out local account names no source.
fn takes_source(slot: &AccountSlot, allowed: Option<&[SourceKind]>) -> bool {
    let source = match (&slot.credential, &slot.hub) {
        (Some(credential), _) => Some(credential.source.kind()),
        (None, Some(_)) => Some(SourceKind::Hub),
        (None, None) => None,
    };
    match (source, allowed) {
        (Some(source), Some(allowed)) => allowed.contains(&source),
        _ => true,
    }
}

fn env_keys(var: &str) -> Vec<String> {
    env::var(var)
        .map(|raw| {
            raw.split(ENV_KEY_SEPARATOR)
                .map(str::trim)
                .filter(|key| !key.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn api_key_credential(
    slug: &str,
    name: &CredentialName,
    key: String,
    source: CredentialSource,
) -> AccountCredential {
    AccountCredential {
        id: CredentialId::new(slug, name.clone()),
        secret: AccountSecret::ApiKey { key, host: None },
        source,
        identity: AccountIdentity::default(),
    }
}

fn stored_credential(
    slug: &str,
    (name, account): (CredentialName, StoredCredential),
) -> AccountCredential {
    AccountCredential {
        id: CredentialId::new(slug, name),
        secret: match account.secret {
            StoredSecret::OAuth(tokens) => AccountSecret::OAuth(tokens),
            StoredSecret::ApiKey(credentials) => AccountSecret::ApiKey {
                key: credentials.api_key,
                host: credentials.host,
            },
        },
        source: CredentialSource::Stored,
        identity: account.identity,
    }
}

/// Whether `accounts` hold signed-in accounts and every one is lend only.
pub(crate) fn only_lend_only(accounts: &[AccountSlot]) -> bool {
    accounts
        .iter()
        .all(|slot| slot.local_credential().is_none())
        && accounts
            .iter()
            .any(|slot| slot.lend_only && slot.credential.is_some())
}

/// Why `accounts` give this machine no credential: every signed-in one is
/// lend only, or none is signed in.
pub(crate) fn no_local_account_error(slug: &str, accounts: &[AccountSlot]) -> AgentError {
    match only_lend_only(accounts) {
        true => AgentError::Config {
            message: format!(
                "every {slug} account here is lend only, so this machine's sessions have none to use; sign in to another account or let this machine use one again"
            ),
        },
        false => no_account_error(slug),
    }
}

pub(crate) fn no_account_error(slug: &str) -> AgentError {
    let env_var = credential_spec(slug)
        .ok()
        .and_then(|spec| spec.env_vars.into_iter().next());
    let message = match env_var {
        Some(var) => format!(
            "{var} not set and no saved credentials for '{slug}' — run `caudra auth login {slug}`"
        ),
        None => format!("no saved credentials for '{slug}' — run `caudra auth login {slug}`"),
    };
    AgentError::Config { message }
}

/// `--account` and `CAUDRA_ACCOUNT`: `PROVIDER:NAME` or `PROVIDER:auto`, one
/// or several separated by commas.
pub fn parse_account_overrides(
    specs: &str,
) -> Result<Vec<(String, CredentialSelection)>, AccountOverrideError> {
    specs
        .split(OVERRIDE_LIST_SEPARATOR)
        .map(str::trim)
        .filter(|spec| !spec.is_empty())
        .map(parse_account_override)
        .collect()
}

pub fn parse_account_override(
    spec: &str,
) -> Result<(String, CredentialSelection), AccountOverrideError> {
    let (provider, account) = spec
        .split_once(OVERRIDE_SEPARATOR)
        .filter(|(provider, account)| !provider.is_empty() && !account.is_empty())
        .ok_or_else(|| AccountOverrideError::Shape(spec.to_owned()))?;
    let selection = account
        .parse()
        .map_err(|source| AccountOverrideError::Name {
            spec: spec.to_owned(),
            source,
        })?;
    Ok((provider.to_owned(), selection))
}

/// A selection for this process only, which outranks the stored one and is
/// never written. `None` lifts it.
pub fn set_process_selection(provider: &str, selection: Option<CredentialSelection>) {
    {
        let mut overrides = OVERRIDES.write().unwrap();
        match selection {
            Some(selection) => overrides.insert(provider.to_owned(), selection),
            None => overrides.remove(provider),
        };
    }
    invalidate(Some(provider));
}

/// Stores the user's choice and applies it to every routed provider of the
/// slug at its next request.
pub fn select_account(
    dir: &StateDir,
    provider: &str,
    selection: &CredentialSelection,
) -> Result<(), AgentError> {
    let _edits = lock_credential_edits(dir)?;
    if let CredentialSelection::Pinned(name) = selection
        && ProvidersConfig::load()
            .get(provider)
            .is_some_and(|definition| {
                definition
                    .credentials
                    .iter()
                    .any(|account| account.lend_only && account.name == name.as_str())
            })
    {
        return Err(AgentError::Config {
            message: PoolChangeError::LendOnly {
                provider: provider.to_owned(),
                name: name.to_string(),
            }
            .to_string(),
        });
    }
    persist_saved_selection(dir, provider, &saved_selection(provider, selection)).map_err(
        |error| AgentError::Config {
            message: format!("failed to save the {provider} account selection: {error}"),
        },
    )?;
    invalidate(Some(provider));
    Ok(())
}

/// Keeps this process's conversations, refusals, quota readings and
/// `--account` pin on a renamed account, so its prompt cache stays warm.
pub(crate) fn follow_rename(provider: &str, from: &CredentialName, to: &CredentialName) {
    if let Some(selection) = OVERRIDES.write().unwrap().get_mut(provider)
        && *selection == CredentialSelection::Pinned(from.clone())
    {
        *selection = CredentialSelection::Pinned(to.clone());
    }
    let state = POOLS.lock().unwrap().get(provider).cloned();
    if let Some(state) = state {
        state.follow(from.as_str(), to.as_str());
    }
}

/// Makes the next request of the slug, or of every slug, re-read its pool:
/// after a login, a logout, a config change, or a selection.
pub fn invalidate(provider: Option<&str>) {
    let states: Vec<Arc<SlugState>> = {
        let pools = POOLS.lock().unwrap();
        match provider {
            Some(provider) => pools.get(provider).cloned().into_iter().collect(),
            None => pools.values().cloned().collect(),
        }
    };
    for state in states {
        state.refresh(true);
        state.clear_auth_failures();
    }
}

/// The account a subscription-only feature signs with: the pinned one when it
/// is a subscription, else the first signed-in subscription account.
pub fn oauth_account(provider: &str) -> Option<AccountCredential> {
    account_where(provider, AccountCredential::is_oauth)
}

/// The account a key-only feature, such as an image API, signs with: the
/// pinned one when it holds an API key, else the first that does.
pub fn api_key_account(provider: &str) -> Option<AccountCredential> {
    account_where(provider, |credential| {
        credential.optional_api_key().is_some()
    })
}

fn account_where(
    provider: &str,
    accepts: impl Fn(&AccountCredential) -> bool,
) -> Option<AccountCredential> {
    credential_where(&slug_state(provider).ok()?.snapshot(), accepts)
}

/// The pinned account of `snapshot` when `accepts` takes its credential, else
/// the first such account this machine's sessions may use.
fn credential_where(
    snapshot: &PoolSnapshot,
    accepts: impl Fn(&AccountCredential) -> bool,
) -> Option<AccountCredential> {
    let accepted = |slot: &AccountSlot| slot.local_credential().filter(|c| accepts(c)).cloned();
    let pinned = match &snapshot.selection {
        CredentialSelection::Pinned(name) => snapshot
            .accounts
            .iter()
            .find(|slot| &slot.name == name)
            .and_then(accepted),
        CredentialSelection::Auto => None,
    };
    pinned.or_else(|| snapshot.accounts.iter().find_map(accepted))
}

/// Whether every account of the slug signed in here is lend only, so this
/// machine's sessions have none, for a check that never builds a provider.
pub fn lend_only_here(provider: &str) -> bool {
    slug_state(provider).is_ok_and(|state| only_lend_only(&state.snapshot().accounts))
}

/// Whether the slug has an account this machine's sessions may sign with,
/// as stored and configured now, without building a provider. A keyless
/// provider always has one. The error names the `caudra auth login` to run,
/// or says every signed-in account is lend only.
pub fn require_account(provider: &str) -> Result<(), AgentError> {
    local_account(provider, &slug_state(provider)?.snapshot())
}

fn local_account(provider: &str, snapshot: &PoolSnapshot) -> Result<(), AgentError> {
    if snapshot
        .accounts
        .iter()
        .any(|slot| slot.local_credential().is_some())
    {
        return Ok(());
    }
    Err(no_local_account_error(provider, &snapshot.accounts))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountKind {
    Subscription,
    StoredKey,
    EnvKey,
    ConfigKey,
    Keyless,
    SignedOut,
    /// A hub's subscription, signed in with what the hub lent.
    HubSubscription,
    /// A hub's API key, as the hub lent it.
    HubKey,
    /// A hub account with no lease while its hub is unreachable.
    HubUnreachable,
}

/// One account as `/accounts` and `caudra auth status` list it.
#[derive(Debug, Clone)]
pub struct AccountStatus {
    pub name: String,
    /// The hub's own name for an account a hub lends, which listings show
    /// as `work (hub)`.
    pub hub_account: Option<String>,
    /// The hub that lends it, by the hub's id.
    pub hub: Option<String>,
    pub kind: AccountKind,
    pub billing: Billing,
    pub fallback: bool,
    /// This machine's own sessions never use it.
    pub lend_only: bool,
    pub configured: bool,
    pub identity: AccountIdentity,
    pub masked_key: Option<String>,
    pub env_var: Option<String>,
    pub windows: Vec<QuotaWindow>,
    /// Epoch milliseconds of the latest quota reading, 0 when there is none.
    pub observed_at: u64,
    /// Epoch milliseconds of the latest reading with windows this process
    /// holds, 0 when there is none, which a block never moves.
    pub read_at: u64,
    pub blocked_until: Option<u64>,
    pub tier: AccountTier,
    pub left_percent: Option<u8>,
    pub tightest_window: Option<WindowKind>,
}

impl AccountStatus {
    /// The saved selection that pins it: a hub's account by its hub and the
    /// hub's own name, which keep naming it whatever name the pool gives it.
    pub fn pin(&self) -> Option<SavedSelection> {
        match (&self.hub, &self.hub_account) {
            (Some(hub), Some(account)) => Some(SavedSelection::Hub {
                hub: hub.clone(),
                credential: CredentialName::new(account).ok()?,
            }),
            _ => CredentialName::new(&self.name)
                .ok()
                .map(|name| SavedSelection::Own(CredentialSelection::Pinned(name))),
        }
    }
}

/// The account Auto gives a new conversation now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextUp {
    pub name: String,
    /// It is spent, so the conversation waits for its quota to reset.
    pub exhausted: bool,
}

#[derive(Debug, Clone)]
pub struct PoolStatus {
    pub provider: String,
    pub selection: CredentialSelection,
    /// The selection comes from `--account` or `CAUDRA_ACCOUNT`.
    pub overridden: bool,
    pub strategy: SwitchStrategy,
    pub switch_below: u8,
    pub prefer_below: u8,
    /// The windows the thresholds watch, `None` for every window.
    pub windows: Option<Vec<QuotaWindowName>>,
    pub accounts: Vec<AccountStatus>,
    /// The account Auto gives a new conversation now, for any model, `None`
    /// while no account is usable.
    pub next: Option<NextUp>,
}

/// Where every account of the slug stands, as of the latest readings.
pub fn pool_status(provider: &str, model_id: Option<&str>) -> Result<PoolStatus, AgentError> {
    let state = slug_state(provider)?;
    if let Some(storage) = state.storage.as_ref() {
        state.health.reload_if_due(storage);
    }
    let snapshot = state.snapshot();
    let now_ms = now_millis();
    let model_id = model_id.unwrap_or_default();
    let healths: Vec<_> = snapshot
        .accounts
        .iter()
        .map(|slot| state.health.get(slot.name.as_str()))
        .collect();
    let candidates: Vec<Candidate> = snapshot
        .accounts
        .iter()
        .zip(&healths)
        .map(|(slot, health)| Candidate {
            name: slot.name.as_str(),
            billing: slot.billing(),
            fallback: slot.fallback,
            unusable: state.unusable(slot, model_id),
            windows: &health.windows,
            blocked_until: health.blocked_until,
        })
        .collect();
    let next = next_up(&PolicyInput {
        candidates: &candidates,
        selection: Selection::Auto,
        strategy: snapshot.strategy,
        thresholds: snapshot.thresholds,
        watched: snapshot.watched.as_deref(),
        model_id,
        lineage: Lineage::New { parent: None },
        now_ms,
    })
    .map(|(index, exhausted)| NextUp {
        name: snapshot.accounts[index].name.to_string(),
        exhausted,
    });
    let accounts = snapshot
        .accounts
        .iter()
        .zip(&candidates)
        .zip(&healths)
        .map(|((slot, candidate), health)| {
            let assessment = assess(
                candidate,
                snapshot.thresholds,
                snapshot.watched.as_deref(),
                model_id,
                now_ms,
            );
            AccountStatus {
                name: slot.name.to_string(),
                hub_account: slot.hub.as_ref().map(|lent| lent.account.to_string()),
                hub: slot.hub.as_ref().map(|lent| lent.hub.clone()),
                kind: account_kind(slot),
                billing: slot.billing(),
                fallback: slot.fallback,
                lend_only: slot.lend_only,
                configured: slot.configured,
                identity: slot
                    .credential
                    .as_ref()
                    .map(|credential| credential.identity.clone())
                    .unwrap_or_default(),
                masked_key: slot
                    .credential
                    .as_ref()
                    .and_then(AccountCredential::masked_key),
                env_var: slot
                    .credential
                    .as_ref()
                    .and_then(|credential| match &credential.source {
                        CredentialSource::Env(var) => Some(var.clone()),
                        CredentialSource::Stored
                        | CredentialSource::StoredAt(_)
                        | CredentialSource::Config
                        | CredentialSource::Hub { .. } => None,
                    }),
                windows: health.windows.clone(),
                observed_at: health.observed_at,
                read_at: health.read_at,
                blocked_until: health.blocked_until.filter(|until| *until > now_ms),
                tier: assessment.tier,
                left_percent: assessment.left.map(percent),
                tightest_window: assessment.tightest,
            }
        })
        .collect();
    let switching = ProvidersConfig::load()
        .get(provider)
        .and_then(|definition| definition.switching.clone())
        .unwrap_or_default();
    Ok(PoolStatus {
        provider: provider.to_owned(),
        selection: snapshot.selection.clone(),
        overridden: snapshot.overridden,
        strategy: switching.strategy,
        switch_below: switching.switch_below,
        prefer_below: switching.prefer_below,
        windows: switching.windows,
        accounts,
        next,
    })
}

fn account_kind(slot: &AccountSlot) -> AccountKind {
    match (
        slot.credential.as_ref(),
        slot.hub.as_ref().map(|lent| lent.kind),
    ) {
        (None, Some(_)) => AccountKind::HubUnreachable,
        (Some(_), Some(HubAccountKind::Subscription)) => AccountKind::HubSubscription,
        (Some(_), Some(HubAccountKind::ApiKey)) => AccountKind::HubKey,
        (Some(_), Some(HubAccountKind::Keyless)) => AccountKind::Keyless,
        (None, None) => AccountKind::SignedOut,
        (Some(credential), None) => match (&credential.secret, &credential.source) {
            (AccountSecret::OAuth(_), _) => AccountKind::Subscription,
            (AccountSecret::Keyless, _) => AccountKind::Keyless,
            (
                AccountSecret::ApiKey { .. },
                CredentialSource::Stored | CredentialSource::StoredAt(_),
            ) => AccountKind::StoredKey,
            (AccountSecret::ApiKey { .. }, CredentialSource::Env(_)) => AccountKind::EnvKey,
            (AccountSecret::ApiKey { .. }, CredentialSource::Config) => AccountKind::ConfigKey,
            (AccountSecret::ApiKey { .. }, CredentialSource::Hub { .. }) => AccountKind::HubKey,
        },
    }
}

pub(crate) fn percent(left: f32) -> u8 {
    left.round().clamp(0.0, 100.0) as u8
}

/// Asks one account's provider for its quota, and records the windows it
/// reports so switching sees them.
pub async fn fetch_account_usage(
    provider: &str,
    account: &str,
    timeouts: Timeouts,
) -> Result<Option<ProviderUsage>, AgentError> {
    let state = slug_state(provider)?;
    let snapshot = state.snapshot();
    let credential = snapshot
        .position(account)
        .and_then(|index| snapshot.accounts[index].credential.clone())
        .ok_or_else(|| AgentError::Config {
            message: format!("{provider} has no signed-in account named `{account}`"),
        })?;
    let instance = state.instance(&credential, timeouts, &current())?;
    let usage = instance.fetch_usage().await?;
    if let Some(usage) = &usage {
        let windows: Vec<QuotaWindow> = usage
            .limits
            .iter()
            .filter_map(crate::types::UsageLimit::quota_window)
            .collect();
        let row = state
            .health
            .observe(account, QuotaSource::Usage, windows, now_millis());
        state.persist_health(row);
    }
    Ok(usage)
}

/// Tells the hub that lends `provider`'s `account` the windows this process
/// holds of it again, however long ago they were read and whether or not
/// they moved, as after the hub restarted and forgot them. Does nothing
/// for an account no hub lends or with no windows.
pub fn report_reading_to_hub(provider: &str, account: &str) -> Result<(), AgentError> {
    let state = slug_state(provider)?;
    if let Some(row) = state.health.reading(account) {
        state.report_to_hub(&row);
    }
    Ok(())
}

/// Asks the provider for the quota windows of `credential` alone, outside
/// every pool, so nothing it answers reaches switching or persisted health.
/// `None` when the provider reports no quota.
pub async fn fetch_quota(
    credential: &AccountCredential,
    timeouts: Timeouts,
) -> Result<Option<Vec<QuotaWindow>>, AgentError> {
    create_for_account(&credential.id.provider, credential, timeouts, &current())?
        .fetch_quota()
        .await
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::slice;

    use super::*;

    pub(crate) fn slot(credential: AccountCredential, fallback: bool) -> AccountSlot {
        AccountSlot {
            hub: None,
            name: credential.id.name.clone(),
            credential: Some(credential),
            fallback,
            lend_only: false,
            configured: true,
        }
    }

    /// `slots` with `assignment` added as the hub account it is, signed in
    /// with `lease`, or with no credential while the hub lent none.
    pub(crate) fn with_hub_slot(
        mut slots: Vec<AccountSlot>,
        assignment: &HubAssignment,
        lease: Option<Lease>,
    ) -> Vec<AccountSlot> {
        add_hub_slots(
            &mut slots,
            &assignment.provider,
            slice::from_ref(assignment),
            None,
            |_| lease.clone(),
        );
        slots
    }

    pub(crate) fn snapshot(
        accounts: Vec<AccountSlot>,
        selection: CredentialSelection,
    ) -> PoolSnapshot {
        PoolSnapshot {
            accounts,
            selection,
            overridden: false,
            strategy: Strategy::Ordered,
            thresholds: thresholds(&SwitchingDef::default()),
            watched: None,
            config_digest: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const SLUG: &str = "test-provider";
    const KEYLESS_SLUG: &str = "ollama";
    const PIN_SLUG: &str = "test-pin-follows-rename";
    const PERSONAL: &str = "personal";
    const WORK: &str = "work";
    const TEAM: &str = "team";
    const ALICE: &str = "alice";
    const BOB: &str = "bob";
    const KEY: &str = "sk-1";
    const OTHER_KEY: &str = "sk-2";
    const HUB: &str = "hub-node-id";
    const WORK_HUB: &str = "work-hub";
    const WORK_HUB_NUMBERED: &str = "work-hub-2";
    const EVERY_LEND_ONLY: &str = "every test-provider account here is lend only";
    const NO_CREDENTIALS: &str = "no saved credentials for 'test-provider'";

    fn spec(env_vars: &[&str], keyless: bool, config_key: Option<&str>) -> CredentialSpec {
        CredentialSpec {
            env_vars: env_vars.iter().map(|var| (*var).to_owned()).collect(),
            keyless,
            oauth: false,
            config_key: config_key.map(str::to_owned),
        }
    }

    fn definition(name: &str, api_key_env: Option<&str>) -> CredentialDef {
        CredentialDef {
            name: name.to_owned(),
            api_key_env: api_key_env.map(str::to_owned),
            fallback: false,
            lend_only: false,
        }
    }

    fn stored(name: &str, key: &str, created_at: u64) -> (CredentialName, StoredCredential) {
        (
            CredentialName::new(name).unwrap(),
            StoredCredential {
                secret: StoredSecret::ApiKey(caudra_storage::auth::ProviderCredentials {
                    api_key: key.to_owned(),
                    host: None,
                    origin: None,
                }),
                identity: AccountIdentity::default(),
                created_at,
            },
        )
    }

    fn names(slots: &[AccountSlot]) -> Vec<(String, bool)> {
        slots
            .iter()
            .map(|slot| (slot.name.to_string(), slot.credential.is_some()))
            .collect()
    }

    fn unique_var(label: &str) -> String {
        format!("CAUDRA_TEST_ACCOUNTS_{label}_{}", fastrand::u32(..))
    }

    #[test]
    fn configured_accounts_lead_and_stored_ones_follow() {
        let slots = union(
            SLUG,
            &spec(&[], false, None),
            &[definition("team", None), definition("missing", None)],
            vec![stored("personal", "sk-1", 1), stored("team", "sk-2", 2)],
        );
        assert_eq!(
            names(&slots),
            vec![
                ("team".into(), true),
                ("missing".into(), false),
                ("personal".into(), true),
            ]
        );
    }

    #[test]
    fn config_and_env_keys_come_last() {
        let var = unique_var("ENV");
        unsafe { env::set_var(&var, "sk-a, sk-b") };
        let slots = union(
            SLUG,
            &spec(&[&var], false, Some("sk-config")),
            &[],
            Vec::new(),
        );
        unsafe { env::remove_var(&var) };
        assert_eq!(
            names(&slots),
            vec![
                ("config".into(), true),
                ("env-1".into(), true),
                ("env-2".into(), true),
            ]
        );
    }

    #[test]
    fn an_env_var_an_entry_names_is_not_listed_twice() {
        let var = unique_var("CLAIMED");
        unsafe { env::set_var(&var, "sk-a") };
        let slots = union(
            SLUG,
            &spec(&[&var], false, None),
            &[definition("api", Some(&var))],
            Vec::new(),
        );
        unsafe { env::remove_var(&var) };
        assert_eq!(names(&slots), vec![("api".into(), true)]);
    }

    #[test]
    fn an_entry_that_reads_a_variable_hides_the_login_saved_under_its_name() {
        let var = unique_var("SHADOWED");
        unsafe { env::set_var(&var, KEY) };
        let slots = union(
            SLUG,
            &spec(&[], false, None),
            &[CredentialDef {
                lend_only: true,
                ..definition(WORK, Some(&var))
            }],
            vec![stored(WORK, OTHER_KEY, 1)],
        );
        unsafe { env::remove_var(&var) };

        assert_eq!(names(&slots), vec![(WORK.into(), true)]);
        let refused = local_account(SLUG, &pool(slots)).unwrap_err();
        assert!(refused.to_string().contains(EVERY_LEND_ONLY), "{refused}");
    }

    #[test_case(true, vec![("default".into(), true)] ; "keyless_provider")]
    #[test_case(false, vec![] ; "keyed_provider")]
    fn keyless_providers_get_one_account(keyless: bool, expected: Vec<(String, bool)>) {
        let slots = union(SLUG, &spec(&[], keyless, None), &[], Vec::new());
        assert_eq!(names(&slots), expected);
    }

    #[test]
    fn a_keyless_provider_always_has_an_account() {
        assert!(require_account(KEYLESS_SLUG).is_ok());
    }

    #[test_case("anthropic:team", "anthropic", "team" ; "pinned")]
    #[test_case("openai:auto", "openai", "auto" ; "auto")]
    fn overrides_parse(spec: &str, provider: &str, selection: &str) {
        let parsed = parse_account_overrides(spec).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, provider);
        assert_eq!(parsed[0].1.to_string(), selection);
    }

    #[test]
    fn overrides_take_lists() {
        assert_eq!(
            parse_account_overrides("anthropic:team, openai:auto")
                .unwrap()
                .len(),
            2
        );
    }

    #[test_case("anthropic" ; "no_separator")]
    #[test_case(":team" ; "no_provider")]
    #[test_case("anthropic:" ; "no_account")]
    fn malformed_overrides_are_refused(spec: &str) {
        assert_eq!(
            parse_account_overrides(spec),
            Err(AccountOverrideError::Shape(spec.to_owned()))
        );
    }

    fn key_slot(name: &str, key: &str) -> AccountSlot {
        test_support::slot(stored_credential(SLUG, stored(name, key, 1)), false)
    }

    fn login_slot(name: &str, subject: &str) -> AccountSlot {
        let account = StoredCredential {
            secret: StoredSecret::OAuth(caudra_storage::auth::OAuthTokens {
                access: name.to_owned(),
                refresh: name.to_owned(),
                expires: u64::MAX,
                account_id: None,
            }),
            identity: AccountIdentity {
                subject: Some(subject.to_owned()),
                ..AccountIdentity::default()
            },
            created_at: 1,
        };
        test_support::slot(
            stored_credential(SLUG, (CredentialName::new(name).unwrap(), account)),
            false,
        )
    }

    fn pool(accounts: Vec<AccountSlot>) -> PoolSnapshot {
        test_support::snapshot(accounts, CredentialSelection::Auto)
    }

    fn lend_only(slot: AccountSlot) -> AccountSlot {
        AccountSlot {
            lend_only: true,
            ..slot
        }
    }

    fn has_key(credential: &AccountCredential) -> bool {
        credential.optional_api_key().is_some()
    }

    #[test_case(login_slot, AccountCredential::is_oauth ; "a_subscription")]
    #[test_case(key_slot, has_key ; "an_api_key")]
    fn a_feature_never_signs_with_a_lend_only_account(
        slot: fn(&str, &str) -> AccountSlot,
        accepts: fn(&AccountCredential) -> bool,
    ) {
        let pinned = test_support::snapshot(
            vec![lend_only(slot(WORK, ALICE)), slot(PERSONAL, BOB)],
            CredentialSelection::Pinned(CredentialName::new(WORK).unwrap()),
        );

        let chosen =
            credential_where(&pinned, accepts).map(|credential| credential.id.name.to_string());

        assert_eq!(chosen.as_deref(), Some(PERSONAL));
        assert!(credential_where(&pool(vec![lend_only(slot(WORK, ALICE))]), accepts).is_none());
    }

    #[test_case(vec![key_slot(WORK, KEY)], None ; "a_usable_account")]
    #[test_case(vec![lend_only(key_slot(WORK, KEY)), key_slot(PERSONAL, OTHER_KEY)], None ; "one_usable_beside_a_lend_only_one")]
    #[test_case(vec![lend_only(key_slot(WORK, KEY))], Some(EVERY_LEND_ONLY) ; "only_lend_only")]
    #[test_case(Vec::new(), Some(NO_CREDENTIALS) ; "none")]
    fn this_machine_needs_an_account_it_may_use(accounts: Vec<AccountSlot>, refusal: Option<&str>) {
        let refused = local_account(SLUG, &pool(accounts))
            .err()
            .map(|error| error.to_string());

        assert_eq!(
            refused
                .as_deref()
                .map(|message| refusal.is_some_and(|expected| message.contains(expected))),
            refusal.map(|_| true),
            "{refused:?}"
        );
    }

    #[test_case(vec![login_slot(PERSONAL, ALICE)], vec![login_slot(WORK, ALICE)], &[(PERSONAL, WORK)] ; "a_login_follows_its_identity")]
    #[test_case(vec![key_slot(PERSONAL, KEY)], vec![key_slot(WORK, KEY)], &[(PERSONAL, WORK)] ; "a_key_follows_itself")]
    #[test_case(vec![login_slot(PERSONAL, ALICE)], vec![login_slot(WORK, ALICE), login_slot(TEAM, ALICE)], &[] ; "two_matches_follow_neither")]
    #[test_case(vec![login_slot(PERSONAL, ALICE), login_slot(TEAM, ALICE)], vec![login_slot(WORK, ALICE)], &[] ; "two_leavers_claim_one_arrival")]
    #[test_case(vec![login_slot(PERSONAL, ALICE)], vec![login_slot(WORK, BOB)], &[] ; "another_identity_is_new")]
    #[test_case(vec![key_slot(PERSONAL, KEY)], vec![key_slot(WORK, OTHER_KEY)], &[] ; "another_key_is_new")]
    #[test_case(vec![login_slot(PERSONAL, ALICE)], vec![login_slot(PERSONAL, ALICE), login_slot(WORK, ALICE)], &[] ; "an_account_that_stayed_is_not_renamed")]
    fn a_renamed_account_is_found_by_what_it_is(
        before: Vec<AccountSlot>,
        after: Vec<AccountSlot>,
        expected: &[(&str, &str)],
    ) {
        let expected: Vec<(String, String)> = expected
            .iter()
            .map(|(from, to)| ((*from).to_owned(), (*to).to_owned()))
            .collect();
        assert_eq!(renamed(&pool(before), &pool(after)), expected);
    }

    fn assignment(account: &str, kind: HubAccountKind) -> HubAssignment {
        HubAssignment {
            hub: HUB.to_owned(),
            provider: SLUG.to_owned(),
            account: CredentialName::new(account).unwrap(),
            kind,
        }
    }

    fn lent_key(_: &HubAssignment) -> Option<Lease> {
        Some(Lease::ApiKey {
            key: KEY.to_owned(),
            host: None,
        })
    }

    /// A hub account joins the pool under a name of its own, numbered past
    /// any account that holds it, and names the hub's account to show.
    #[test]
    fn a_hub_account_never_takes_a_local_name() {
        let mut slots = vec![key_slot(WORK, KEY), key_slot(WORK_HUB, OTHER_KEY)];

        add_hub_slots(
            &mut slots,
            SLUG,
            &[assignment(WORK, HubAccountKind::ApiKey)],
            None,
            lent_key,
        );

        let added = slots.last().unwrap();
        assert_eq!(added.name.as_str(), WORK_HUB_NUMBERED);
        assert_eq!(account_kind(added), AccountKind::HubKey);
        assert_eq!(
            added
                .credential
                .as_ref()
                .map(|credential| &credential.source),
            Some(&CredentialSource::Hub {
                hub: HUB.to_owned(),
                account: CredentialName::new(WORK).unwrap(),
            })
        );
    }

    /// While the hub is unreachable and nothing is held, the account stays
    /// listed with no credential, so routing passes over it to the local
    /// accounts.
    #[test]
    fn a_hub_account_with_no_lease_reads_unreachable() {
        let mut slots = vec![key_slot(PERSONAL, KEY)];

        add_hub_slots(
            &mut slots,
            SLUG,
            &[assignment(WORK, HubAccountKind::Subscription)],
            None,
            |_| None,
        );

        assert_eq!(
            names(&slots),
            vec![(PERSONAL.into(), true), (WORK_HUB.into(), false)]
        );
        assert_eq!(account_kind(&slots[1]), AccountKind::HubUnreachable);
    }

    /// A keyless provider the hub defined needs nothing lent, so its
    /// account signs in while the hub is unreachable too.
    #[test]
    fn a_keyless_hub_account_signs_in_with_no_lease() {
        let mut slots = Vec::new();

        add_hub_slots(
            &mut slots,
            SLUG,
            &[assignment(WORK, HubAccountKind::Keyless)],
            None,
            |_| None,
        );

        assert_eq!(names(&slots), vec![(WORK_HUB.into(), true)]);
        assert_eq!(account_kind(&slots[0]), AccountKind::Keyless);
    }

    #[test_case(None, &[PERSONAL, WORK_HUB] ; "every_source_by_default")]
    #[test_case(Some(vec![SourceKind::Hub]), &[WORK_HUB] ; "hub_only")]
    #[test_case(Some(vec![SourceKind::Stored]), &[PERSONAL] ; "local_only")]
    fn a_pool_takes_only_the_sources_it_allows(
        allowed: Option<Vec<SourceKind>>,
        expected: &[&str],
    ) {
        let mut slots = vec![key_slot(PERSONAL, KEY)];
        add_hub_slots(
            &mut slots,
            SLUG,
            &[assignment(WORK, HubAccountKind::ApiKey)],
            None,
            lent_key,
        );

        slots.retain(|slot| takes_source(slot, allowed.as_deref()));

        let kept: Vec<&str> = slots.iter().map(|slot| slot.name.as_str()).collect();
        assert_eq!(kept, expected);
    }

    /// A pin of a hub account is saved by its hub and the hub's own name,
    /// so a local account that later takes the name the hub account showed
    /// never inherits it: the pin moves with the hub account to its new
    /// name.
    #[test]
    fn a_hub_pin_survives_a_colliding_local_name() {
        let hub_pin = SavedSelection::Hub {
            hub: HUB.to_owned(),
            credential: CredentialName::new(WORK).unwrap(),
        };
        let pool = |local: &[&str]| {
            let mut slots: Vec<AccountSlot> =
                local.iter().map(|name| key_slot(name, OTHER_KEY)).collect();
            add_hub_slots(
                &mut slots,
                SLUG,
                &[assignment(WORK, HubAccountKind::ApiKey)],
                None,
                lent_key,
            );
            slots
        };
        let before = pool(&[PERSONAL]);
        let pinned = before.last().unwrap().name.clone();
        assert_eq!(pinned.as_str(), WORK_HUB);

        let after = pool(&[PERSONAL, WORK_HUB]);

        let CredentialSelection::Pinned(now) = resolve(hub_pin, &after) else {
            panic!("the hub pin read as automatic");
        };
        assert_eq!(now.as_str(), WORK_HUB_NUMBERED);
        let slot = after.iter().find(|slot| slot.name == now).unwrap();
        assert!(slot.hub.is_some());
    }

    /// A local pin keeps its name from a hub account, so the hub account
    /// never takes the pin of a local account gone from the pool.
    #[test]
    fn a_hub_account_never_takes_a_local_pins_name() {
        let mut slots = vec![key_slot(PERSONAL, KEY)];
        let pinned = CredentialName::new(WORK_HUB).unwrap();

        add_hub_slots(
            &mut slots,
            SLUG,
            &[assignment(WORK, HubAccountKind::ApiKey)],
            Some(&pinned),
            lent_key,
        );

        assert_eq!(slots.last().unwrap().name.as_str(), WORK_HUB_NUMBERED);
    }

    #[test]
    fn a_hub_pin_reads_automatic_once_the_hub_account_is_gone() {
        let hub_pin = SavedSelection::Hub {
            hub: HUB.to_owned(),
            credential: CredentialName::new(WORK).unwrap(),
        };

        assert_eq!(
            resolve(hub_pin, &[key_slot(PERSONAL, KEY)]),
            CredentialSelection::Auto
        );
    }

    #[test_case(PERSONAL, WORK ; "a_pin_on_the_account_follows_it")]
    #[test_case(TEAM, TEAM ; "a_pin_on_another_account_stays")]
    fn a_rename_carries_the_process_pin(pinned: &str, expected: &str) {
        let pin = |name: &str| CredentialSelection::Pinned(CredentialName::new(name).unwrap());
        let slug = format!("{PIN_SLUG}-{pinned}");
        set_process_selection(&slug, Some(pin(pinned)));

        follow_rename(
            &slug,
            &CredentialName::new(PERSONAL).unwrap(),
            &CredentialName::new(WORK).unwrap(),
        );

        let selection = OVERRIDES.write().unwrap().remove(&slug);
        assert_eq!(selection, Some(pin(expected)));
    }
}
