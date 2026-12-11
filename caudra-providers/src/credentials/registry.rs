//! The process-wide credential pools, one per provider slug. A pool is the union
//! of the credentials `providers.toml` lists, the credentials `caudra auth login`
//! stored, the provider-level `api_key`, and the provider's environment
//! variable, in that priority order. Every routed provider of a slug shares
//! its pool's quota readings, conversation lineages, and per-credential provider
//! instances, so `provider_for_slug` stays cheap to call from anywhere.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::env;
use std::hash::{Hash, Hasher};
use std::mem;
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant};

use caudra_config::providers::{
    ProviderAccountDef, ProviderDef, ProvidersConfig, QuotaWindowName, SwitchStrategy, SwitchingDef,
};
use caudra_storage::StateDir;
use caudra_storage::auth::now_millis;
use caudra_storage::provider_accounts::{
    AccountIdentity, ProviderAccountId, ProviderAccountName, ProviderAccountSelection,
    SavedSelection, StoredProviderAccount, StoredProviderAccountHealth, StoredSecret,
    list_provider_accounts, list_providers_with_accounts, lock_provider_account_edits,
    persist_saved_selection, read_saved_selection, save_provider_account_health,
};
use tracing::warn;

use super::credential::{CredentialSecret, CredentialSource, ResolvedCredential, SourceKind};
use super::health::{HealthBook, QuotaSource};
use super::hub::{HubAssignment, HubCredentialKind, Lease, hub_leases};
use super::manage::PoolChangeError;
use super::policy::{
    Candidate, Lineage, PolicyInput, Selection, Strategy, Thresholds, Unusable, assess, next_up,
};
use super::quota::{QuotaWindow, WindowKind};
use super::route::{CredentialTier, SelectionMode};
use crate::AgentError;
use crate::model::Billing;
use crate::model_data::{Current, current};
use crate::provider::{
    CredentialSpec, Provider, create_for_credential, credential_spec, credential_spec_in,
};
use crate::providers::{Timeouts, custom};
use crate::types::ProviderUsage;

/// How often a cold decision re-reads config, stored credentials, and the
/// selection, so changes another process made reach this one.
const SNAPSHOT_REFRESH: Duration = Duration::from_secs(5);
const CONFIG_CREDENTIAL: &str = "config";
const ENV_CREDENTIAL: &str = "env";
pub(crate) const KEYLESS_CREDENTIAL: &str = "default";
const KEYLESS_ALTERNATE: &str = "local";
const ENV_KEY_SEPARATOR: char = ',';
const OVERRIDE_SEPARATOR: char = ':';
const OVERRIDE_LIST_SEPARATOR: char = ',';
/// What a hub credential's pool name ends with, so it never takes a local
/// credential's name.
const HUB_SUFFIX: &str = "-hub";
/// How many numbered pool names a hub credential tries before it is left out.
const MAX_HUB_NAME_TRIES: usize = 16;

#[cfg(test)]
pub(crate) type ProviderFactory = Arc<
    dyn Fn(&ResolvedCredential, Timeouts) -> Result<Box<dyn Provider>, AgentError> + Send + Sync,
>;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CredentialOverrideError {
    #[error("`{0}` must look like PROVIDER:CREDENTIAL or PROVIDER:auto")]
    Shape(String),
    #[error("`{spec}`: {source}")]
    Name {
        spec: String,
        #[source]
        source: caudra_storage::provider_accounts::ProviderAccountNameError,
    },
}

/// One credential of a pool. `credential` is `None` for a credential that is
/// listed but signed out, or a hub credential with no lease while its hub is
/// unreachable.
#[derive(Clone, Debug)]
pub(crate) struct CredentialSlot {
    pub name: ProviderAccountName,
    pub credential: Option<ResolvedCredential>,
    pub fallback: bool,
    /// This machine's own sessions never use it, though a hub lends it.
    pub lend_only: bool,
    pub configured: bool,
    /// The hub that lends a hub credential, its own name for it, and how it
    /// signs in.
    pub hub: Option<HubSlot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HubSlot {
    pub hub: String,
    pub credential: ProviderAccountName,
    pub kind: HubCredentialKind,
}

impl CredentialSlot {
    /// The credential this machine's own sessions may sign with: none for an
    /// credential that is signed out or lend only. Every path that sends a
    /// request, lists models, or reports the provider usable here goes
    /// through it, while renewal and quota reads keep using `credential`.
    pub(crate) fn local_credential(&self) -> Option<&ResolvedCredential> {
        self.credential.as_ref().filter(|_| !self.lend_only)
    }

    pub(crate) fn billing(&self) -> Billing {
        self.credential
            .as_ref()
            .map_or(Billing::Api, ResolvedCredential::billing)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PoolSnapshot {
    pub credentials: Vec<CredentialSlot>,
    pub selection: ProviderAccountSelection,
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
            ProviderAccountSelection::Auto => SelectionMode::Auto,
            ProviderAccountSelection::Pinned(_) => SelectionMode::Pinned,
        }
    }

    pub(crate) fn position(&self, name: &str) -> Option<usize> {
        self.credentials
            .iter()
            .position(|slot| slot.name.as_str() == name)
    }

    fn signed_in(&self) -> usize {
        self.credentials
            .iter()
            .filter(|slot| slot.credential.is_some())
            .count()
    }

    fn fingerprints(&self) -> Vec<(String, Option<String>)> {
        self.credentials
            .iter()
            .map(|slot| {
                (
                    slot.name.to_string(),
                    slot.credential
                        .as_ref()
                        .map(ResolvedCredential::fingerprint),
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

/// Why requests may not go to a credential, beyond its quota.
#[derive(Default)]
struct Failures {
    auth: HashSet<String>,
    /// (credential, model id)
    models: HashSet<(String, String)>,
}

/// (credential, credential fingerprint, config digest, connect ms, stream ms)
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

    /// Takes a fresh pool, following each credential that only changed its name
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
                .credentials
                .iter()
                .any(|slot| slot.name.as_str() == name && slot.credential.is_some())
        });
        previous.fingerprints() != fresh.fingerprints()
    }

    /// Moves what this process knows of `from` over to `to`, the same
    /// credential under a new name.
    fn follow(&self, from: &str, to: &str) {
        self.lineages.lock().unwrap().follow(from, to);
        {
            let mut failures = self.failures.lock().unwrap();
            if failures.auth.remove(from) {
                failures.auth.insert(to.to_owned());
            }
            failures.models = mem::take(&mut failures.models)
                .into_iter()
                .map(|(credential, model)| {
                    let credential = if credential == from {
                        to.to_owned()
                    } else {
                        credential
                    };
                    (credential, model)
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
                warn!(provider = %self.slug, %error, "keeping the previous credential pool");
                self.snapshot.lock().unwrap().1 = Instant::now();
                return false;
            }
        };
        self.install(fresh)
    }

    /// Quota readings are shared through storage only once there is more
    /// than one credential to choose between.
    pub(crate) fn shares_health(&self) -> bool {
        self.snapshot().signed_in() > 1
    }

    pub(crate) fn reload_health(&self) {
        if let Some(storage) = self.storage.as_ref().filter(|_| self.shares_health()) {
            self.health.reload_if_due(storage);
        }
    }

    pub(crate) fn persist_health(&self, row: Option<StoredProviderAccountHealth>) {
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
            if let Err(error) = save_provider_account_health(&storage, &row) {
                warn!(provider = %row.provider, credential = %row.provider_account, %error, "failed to store credential health");
            }
        }))
        .detach();
    }

    /// Tells the hub that lends the credential what this node read of its
    /// quota, so the hub sees every node's reading.
    fn report_to_hub(&self, row: &StoredProviderAccountHealth) {
        let snapshot = self.snapshot();
        let Some(CredentialSource::Hub { hub, credential }) = snapshot
            .position(&row.provider_account)
            .and_then(|index| snapshot.credentials[index].credential.as_ref())
            .map(|credential| &credential.source)
        else {
            return;
        };
        if let Some(lender) = hub_leases() {
            lender.report_quota(hub, &self.slug, credential, row);
        }
    }

    pub(crate) fn instance(
        &self,
        credential: &ResolvedCredential,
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
            SnapshotSource::Live => create_for_credential(&self.slug, credential, timeouts, data)?,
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

    pub(crate) fn unusable(&self, slot: &CredentialSlot, model_id: &str) -> Option<Unusable> {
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

    pub(crate) fn mark_auth_failed(&self, credential: &str) {
        self.failures
            .lock()
            .unwrap()
            .auth
            .insert(credential.to_owned());
    }

    pub(crate) fn mark_model_unsupported(&self, credential: &str, model_id: &str) {
        self.failures
            .lock()
            .unwrap()
            .models
            .insert((credential.to_owned(), model_id.to_owned()));
    }

    /// Lifts a refusal that left nowhere better to go, so the next request
    /// meets the provider's own error rather than an empty pool.
    pub(crate) fn forgive(&self, credential: &str, model_id: &str) {
        let mut failures = self.failures.lock().unwrap();
        failures.auth.remove(credential);
        failures
            .models
            .remove(&(credential.to_owned(), model_id.to_owned()));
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
static OVERRIDES: LazyLock<RwLock<HashMap<String, ProviderAccountSelection>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));
/// The kinds of credential source every pool takes, every kind when `None`.
static ALLOWED_SOURCES: RwLock<Option<Vec<SourceKind>>> = RwLock::new(None);

/// Narrows every pool to credentials from `sources`, or opens it to every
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

/// The providers `/credentials` lists: `current` first, then
/// [`listed_providers`].
pub fn credential_providers(current: &str) -> Vec<String> {
    let mut providers = vec![current.to_owned()];
    for provider in listed_providers() {
        if !providers.contains(&provider) {
            providers.push(provider);
        }
    }
    providers
}

/// The order Auto moves conversations across, then every other provider
/// with a stored or configured credential.
pub fn listed_providers() -> Vec<String> {
    let config = ProvidersConfig::load();
    let stored = registry_storage()
        .map(|dir| {
            list_providers_with_accounts(&dir).unwrap_or_else(|error| {
                warn!(%error, "failed to list providers with stored credentials");
                Vec::new()
            })
        })
        .unwrap_or_default();
    let mut configured: Vec<&String> = config
        .providers
        .iter()
        .filter(|(_, definition)| !definition.accounts.is_empty())
        .map(|(slug, _)| slug)
        .collect();
    configured.sort();
    let lent: Vec<String> = hub_leases()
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
/// has no signed-in credential. Blocks on storage, so callers run it unblocked.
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
pub(crate) fn hub_credentials_join(config: &ProvidersConfig, slug: &str) -> bool {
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
            list_provider_accounts(dir, slug).unwrap_or_else(|error| {
                warn!(provider = slug, %error, "failed to list stored credentials");
                Vec::new()
            })
        })
        .unwrap_or_default();
    let configured = definition.map_or(&[][..], |definition| definition.accounts.as_slice());
    let mut credentials = if config.is_hub_defined(slug) {
        Vec::new()
    } else {
        union(slug, &spec, configured, stored)
    };
    let lender = hub_leases();
    let assigned: Vec<HubAssignment> = lender
        .as_ref()
        .filter(|_| hub_credentials_join(&config, slug))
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
        (None, Some(dir)) if !credentials.is_empty() || !assigned.is_empty() => {
            read_saved_selection(dir, slug)
        }
        _ => SavedSelection::default(),
    };
    if let Some(lender) = lender {
        let own_pin = match &saved {
            SavedSelection::Own(ProviderAccountSelection::Pinned(name)) => Some(name),
            _ => None,
        };
        add_hub_slots(&mut credentials, slug, &assigned, own_pin, |assignment| {
            lender.held(&assignment.hub, slug, &assignment.credential)
        });
    }
    let allowed = ALLOWED_SOURCES.read().unwrap().clone();
    credentials.retain(|slot| takes_source(slot, allowed.as_deref()));
    let switching = definition
        .and_then(|definition| definition.switching.clone())
        .unwrap_or_default();
    let (selection, overridden) = match overridden {
        Some(selection) => (selection, true),
        None => (resolve(saved, &credentials), false),
    };
    Ok(PoolSnapshot {
        credentials,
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

/// The selection `saved` names in a pool of `credentials`: a pin of this
/// machine's own credential as it is, and a pin of a hub's credential by the name
/// its slot has now, automatic once the pool no longer lists it.
fn resolve(saved: SavedSelection, credentials: &[CredentialSlot]) -> ProviderAccountSelection {
    match saved {
        SavedSelection::Own(selection) => selection,
        SavedSelection::Hub {
            hub,
            provider_account: credential,
        } => credentials
            .iter()
            .find(|slot| {
                slot.hub
                    .as_ref()
                    .is_some_and(|lent| lent.hub == hub && lent.credential == credential)
            })
            .map_or(ProviderAccountSelection::Auto, |slot| {
                ProviderAccountSelection::Pinned(slot.name.clone())
            }),
    }
}

/// What to save for `selection` of `provider`'s pool: a pin of a hub
/// credential by its hub and the hub's own name, so a local credential that later
/// takes the name it shows never inherits the pin.
fn saved_selection(provider: &str, selection: &ProviderAccountSelection) -> SavedSelection {
    let ProviderAccountSelection::Pinned(name) = selection else {
        return SavedSelection::Own(selection.clone());
    };
    slug_state(provider)
        .ok()
        .and_then(|state| {
            state
                .snapshot()
                .credentials
                .iter()
                .find(|slot| &slot.name == name)
                .and_then(|slot| slot.hub.clone())
        })
        .map_or_else(
            || SavedSelection::Own(selection.clone()),
            |lent| SavedSelection::Hub {
                hub: lent.hub,
                provider_account: lent.credential,
            },
        )
}

/// `(from, to)` for each stored credential that left the pool under one name
/// while exactly one arrival is the same credential, and no other leaver claims
/// that arrival.
fn renamed(before: &PoolSnapshot, after: &PoolSnapshot) -> Vec<(String, String)> {
    let arrived = stored_only_in(after, before);
    let pairs: Vec<(&ResolvedCredential, &ResolvedCredential)> = stored_only_in(before, after)
        .into_iter()
        .filter_map(|left| {
            let mut matches = arrived
                .iter()
                .filter(|arrival| same_credential(left, arrival));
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
) -> Vec<&'a ResolvedCredential> {
    snapshot
        .credentials
        .iter()
        .filter(|slot| other.position(slot.name.as_str()).is_none())
        .filter_map(|slot| slot.credential.as_ref())
        .filter(|credential| credential.source == CredentialSource::Stored)
        .collect()
}

/// A login is the same credential when the provider names the same identity;
/// a key, when it is the same key.
fn same_credential(left: &ResolvedCredential, right: &ResolvedCredential) -> bool {
    match (&left.secret, &right.secret) {
        (CredentialSecret::OAuth(_), CredentialSecret::OAuth(_)) => {
            left.identity.same_as(&right.identity)
        }
        (CredentialSecret::ApiKey { .. }, CredentialSecret::ApiKey { .. }) => {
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
    configured: &[ProviderAccountDef],
    mut stored: Vec<(ProviderAccountName, StoredProviderAccount)>,
) -> Vec<CredentialSlot> {
    let mut slots: Vec<CredentialSlot> = Vec::new();
    let mut used_env = HashSet::new();
    for definition in configured {
        let Ok(name) = ProviderAccountName::new(definition.name.as_str()) else {
            continue;
        };
        let credential = match &definition.api_key_env {
            Some(var) => {
                used_env.insert(var.clone());
                stored.retain(|(stored_name, _)| stored_name != &name);
                env_keys(var).into_iter().next().map(|key| {
                    keyed_credential(slug, &name, key, CredentialSource::Env(var.clone()))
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
            warn!(provider = slug, credential = %name, "`fallback` only applies to API-key credentials; ignoring it");
        }
        slots.push(CredentialSlot {
            hub: None,
            fallback: definition.fallback,
            lend_only: definition.lend_only,
            name,
            credential,
            configured: true,
        });
    }
    for (name, credential) in stored {
        slots.push(CredentialSlot {
            hub: None,
            credential: Some(stored_credential(slug, (name.clone(), credential))),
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
            CONFIG_CREDENTIAL,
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
                format!("{ENV_CREDENTIAL}-{}", position + 1)
            } else {
                ENV_CREDENTIAL.to_owned()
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
        let name = [KEYLESS_CREDENTIAL, KEYLESS_ALTERNATE]
            .into_iter()
            .find(|name| slots.iter().all(|slot| slot.name.as_str() != *name))
            .and_then(|name| ProviderAccountName::new(name).ok());
        if let Some(name) = name {
            slots.push(CredentialSlot {
                hub: None,
                credential: Some(ResolvedCredential {
                    id: ProviderAccountId::new(slug, name.clone()),
                    secret: CredentialSecret::Keyless,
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
    slots: &mut Vec<CredentialSlot>,
    slug: &str,
    name: &str,
    key: String,
    source: CredentialSource,
) {
    let Ok(name) = ProviderAccountName::new(name) else {
        return;
    };
    if slots.iter().any(|slot| slot.name == name) {
        return;
    }
    slots.push(CredentialSlot {
        hub: None,
        credential: Some(keyed_credential(slug, &name, key, source)),
        name,
        fallback: false,
        lend_only: false,
        configured: false,
    });
}

/// Adds a slot for each hub credential in `assigned`, named after the hub's
/// own name with [`HUB_SUFFIX`] and a number when that is taken, by another
/// credential or by `own_pin`, the name of this machine's pinned credential, so it
/// never takes another credential's name or its pin. A slot signs in with the
/// lease `held` finds, and has no credential without one.
fn add_hub_slots(
    slots: &mut Vec<CredentialSlot>,
    slug: &str,
    assigned: &[HubAssignment],
    own_pin: Option<&ProviderAccountName>,
    held: impl Fn(&HubAssignment) -> Option<Lease>,
) {
    for assignment in assigned {
        let Some(name) = (1..=MAX_HUB_NAME_TRIES)
            .map(|number| match number {
                1 => format!("{}{HUB_SUFFIX}", assignment.credential),
                _ => format!("{}{HUB_SUFFIX}-{number}", assignment.credential),
            })
            .filter_map(|name| ProviderAccountName::new(name).ok())
            .find(|name| Some(name) != own_pin && slots.iter().all(|slot| &slot.name != name))
        else {
            warn!(provider = slug, credential = %assignment.credential, "left out a hub credential with no free name");
            continue;
        };
        let secret = match assignment.kind {
            HubCredentialKind::Keyless => Some(CredentialSecret::Keyless),
            HubCredentialKind::Subscription | HubCredentialKind::ApiKey => {
                held(assignment).map(CredentialSecret::from)
            }
        };
        let credential = secret.map(|secret| ResolvedCredential {
            id: ProviderAccountId::new(slug, name.clone()),
            secret,
            source: CredentialSource::Hub {
                hub: assignment.hub.clone(),
                credential: assignment.credential.clone(),
            },
            identity: AccountIdentity::default(),
        });
        slots.push(CredentialSlot {
            name,
            credential,
            fallback: false,
            lend_only: false,
            configured: false,
            hub: Some(HubSlot {
                hub: assignment.hub.clone(),
                credential: assignment.credential.clone(),
                kind: assignment.kind,
            }),
        });
    }
}

/// Whether a pool that takes only `allowed` sources, or every source
/// when `None`, keeps `slot`. A signed-out local credential names no source.
fn takes_source(slot: &CredentialSlot, allowed: Option<&[SourceKind]>) -> bool {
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

fn keyed_credential(
    slug: &str,
    name: &ProviderAccountName,
    key: String,
    source: CredentialSource,
) -> ResolvedCredential {
    ResolvedCredential {
        id: ProviderAccountId::new(slug, name.clone()),
        secret: CredentialSecret::ApiKey { key, host: None },
        source,
        identity: AccountIdentity::default(),
    }
}

fn stored_credential(
    slug: &str,
    (name, credential): (ProviderAccountName, StoredProviderAccount),
) -> ResolvedCredential {
    ResolvedCredential {
        id: ProviderAccountId::new(slug, name),
        secret: match credential.secret {
            StoredSecret::OAuth(tokens) => CredentialSecret::OAuth(tokens),
            StoredSecret::ApiKey(credentials) => CredentialSecret::ApiKey {
                key: credentials.api_key,
                host: credentials.host,
            },
        },
        source: CredentialSource::Stored,
        identity: credential.identity,
    }
}

/// Whether `credentials` hold signed-in credentials and every one is lend only.
pub(crate) fn only_lend_only(credentials: &[CredentialSlot]) -> bool {
    credentials
        .iter()
        .all(|slot| slot.local_credential().is_none())
        && credentials
            .iter()
            .any(|slot| slot.lend_only && slot.credential.is_some())
}

/// Why `credentials` give this machine no credential: every signed-in one is
/// lend only, or none is signed in.
pub(crate) fn no_local_credential_error(slug: &str, credentials: &[CredentialSlot]) -> AgentError {
    match only_lend_only(credentials) {
        true => AgentError::Config {
            message: format!(
                "every {slug} credential here is lend only, so this machine's sessions have none to use; add another credential or let this machine use one again"
            ),
        },
        false => no_credential_error(slug),
    }
}

pub(crate) fn no_credential_error(slug: &str) -> AgentError {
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

/// `--credential` and `CAUDRA_CREDENTIAL`: `PROVIDER:NAME` or `PROVIDER:auto`, one
/// or several separated by commas.
pub fn parse_credential_overrides(
    specs: &str,
) -> Result<Vec<(String, ProviderAccountSelection)>, CredentialOverrideError> {
    specs
        .split(OVERRIDE_LIST_SEPARATOR)
        .map(str::trim)
        .filter(|spec| !spec.is_empty())
        .map(parse_credential_override)
        .collect()
}

pub fn parse_credential_override(
    spec: &str,
) -> Result<(String, ProviderAccountSelection), CredentialOverrideError> {
    let (provider, credential) = spec
        .split_once(OVERRIDE_SEPARATOR)
        .filter(|(provider, credential)| !provider.is_empty() && !credential.is_empty())
        .ok_or_else(|| CredentialOverrideError::Shape(spec.to_owned()))?;
    let selection = credential
        .parse()
        .map_err(|source| CredentialOverrideError::Name {
            spec: spec.to_owned(),
            source,
        })?;
    Ok((provider.to_owned(), selection))
}

/// A selection for this process only, which outranks the stored one and is
/// never written. `None` lifts it.
pub fn set_process_selection(provider: &str, selection: Option<ProviderAccountSelection>) {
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
pub fn select_credential(
    dir: &StateDir,
    provider: &str,
    selection: &ProviderAccountSelection,
) -> Result<(), AgentError> {
    let _edits = lock_provider_account_edits(dir)?;
    if let ProviderAccountSelection::Pinned(name) = selection
        && ProvidersConfig::load()
            .get(provider)
            .is_some_and(|definition| {
                definition
                    .accounts
                    .iter()
                    .any(|credential| credential.lend_only && credential.name == name.as_str())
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
            message: format!("failed to save the {provider} credential selection: {error}"),
        },
    )?;
    invalidate(Some(provider));
    Ok(())
}

/// Keeps this process's conversations, refusals, quota readings and
/// `--credential` pin on a renamed credential, so its prompt cache stays warm.
pub(crate) fn follow_rename(provider: &str, from: &ProviderAccountName, to: &ProviderAccountName) {
    if let Some(selection) = OVERRIDES.write().unwrap().get_mut(provider)
        && *selection == ProviderAccountSelection::Pinned(from.clone())
    {
        *selection = ProviderAccountSelection::Pinned(to.clone());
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

/// The credential a subscription-only feature signs with: the pinned one when it
/// is a subscription, else the first signed-in subscription credential.
pub fn oauth_credential(provider: &str) -> Option<ResolvedCredential> {
    provider_credential_where(provider, ResolvedCredential::is_oauth)
}

/// The credential a key-only feature, such as an image API, signs with: the
/// pinned one when it holds an API key, else the first that does.
pub fn api_key_credential(provider: &str) -> Option<ResolvedCredential> {
    provider_credential_where(provider, |credential| {
        credential.optional_api_key().is_some()
    })
}

fn provider_credential_where(
    provider: &str,
    accepts: impl Fn(&ResolvedCredential) -> bool,
) -> Option<ResolvedCredential> {
    credential_where(&slug_state(provider).ok()?.snapshot(), accepts)
}

/// The pinned credential of `snapshot` when `accepts` takes its credential, else
/// the first such credential this machine's sessions may use.
fn credential_where(
    snapshot: &PoolSnapshot,
    accepts: impl Fn(&ResolvedCredential) -> bool,
) -> Option<ResolvedCredential> {
    let accepted = |slot: &CredentialSlot| slot.local_credential().filter(|c| accepts(c)).cloned();
    let pinned = match &snapshot.selection {
        ProviderAccountSelection::Pinned(name) => snapshot
            .credentials
            .iter()
            .find(|slot| &slot.name == name)
            .and_then(accepted),
        ProviderAccountSelection::Auto => None,
    };
    pinned.or_else(|| snapshot.credentials.iter().find_map(accepted))
}

/// Whether every credential of the slug signed in here is lend only, so this
/// machine's sessions have none, for a check that never builds a provider.
pub fn lend_only_here(provider: &str) -> bool {
    slug_state(provider).is_ok_and(|state| only_lend_only(&state.snapshot().credentials))
}

/// Whether the slug has a credential this machine's sessions may sign with,
/// as stored and configured now, without building a provider. A keyless
/// provider always has one. The error names the `caudra auth login` to run,
/// or says every signed-in credential is lend only.
pub fn require_credential(provider: &str) -> Result<(), AgentError> {
    check_local_credential(provider, &slug_state(provider)?.snapshot())
}

fn check_local_credential(provider: &str, snapshot: &PoolSnapshot) -> Result<(), AgentError> {
    if snapshot
        .credentials
        .iter()
        .any(|slot| slot.local_credential().is_some())
    {
        return Ok(());
    }
    Err(no_local_credential_error(provider, &snapshot.credentials))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialKind {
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
    /// A hub credential with no lease while its hub is unreachable.
    HubUnreachable,
}

/// One credential as `/credentials` and `caudra auth status` list it.
#[derive(Debug, Clone)]
pub struct CredentialStatus {
    pub name: String,
    /// The hub's own name for a credential a hub lends, which listings show
    /// as `work (hub)`.
    pub hub_credential: Option<String>,
    /// The hub that lends it, by the hub's id.
    pub hub: Option<String>,
    pub kind: CredentialKind,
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
    pub tier: CredentialTier,
    pub left_percent: Option<u8>,
    pub tightest_window: Option<WindowKind>,
}

impl CredentialStatus {
    /// Whether this process asks the provider for its quota: a subscription
    /// signed in here, which a Copilot token is as much as a login. A hub
    /// reads the credentials it lends.
    pub fn reads_own_quota(&self) -> bool {
        self.billing == Billing::Subscription
            && !matches!(
                self.kind,
                CredentialKind::HubSubscription
                    | CredentialKind::HubKey
                    | CredentialKind::HubUnreachable
                    | CredentialKind::SignedOut
            )
    }

    /// The saved selection that pins it: a hub's credential by its hub and the
    /// hub's own name, which keep naming it whatever name the pool gives it.
    pub fn pin(&self) -> Option<SavedSelection> {
        match (&self.hub, &self.hub_credential) {
            (Some(hub), Some(credential)) => Some(SavedSelection::Hub {
                hub: hub.clone(),
                provider_account: ProviderAccountName::new(credential).ok()?,
            }),
            _ => ProviderAccountName::new(&self.name)
                .ok()
                .map(|name| SavedSelection::Own(ProviderAccountSelection::Pinned(name))),
        }
    }
}

/// The credential Auto gives a new conversation now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextUp {
    pub name: String,
    /// It is spent, so the conversation waits for its quota to reset.
    pub exhausted: bool,
}

#[derive(Debug, Clone)]
pub struct PoolStatus {
    pub provider: String,
    pub selection: ProviderAccountSelection,
    /// The selection comes from `--credential` or `CAUDRA_CREDENTIAL`.
    pub overridden: bool,
    pub strategy: SwitchStrategy,
    pub switch_below: u8,
    pub prefer_below: u8,
    /// The windows the thresholds watch, `None` for every window.
    pub windows: Option<Vec<QuotaWindowName>>,
    pub credentials: Vec<CredentialStatus>,
    /// The credential Auto gives a new conversation now, for any model, `None`
    /// while no credential is usable.
    pub next: Option<NextUp>,
}

/// Where every credential of the slug stands, as of the latest readings.
pub fn pool_status(provider: &str, model_id: Option<&str>) -> Result<PoolStatus, AgentError> {
    let state = slug_state(provider)?;
    if let Some(storage) = state.storage.as_ref() {
        state.health.reload_if_due(storage);
    }
    let snapshot = state.snapshot();
    let now_ms = now_millis();
    let model_id = model_id.unwrap_or_default();
    let healths: Vec<_> = snapshot
        .credentials
        .iter()
        .map(|slot| state.health.get(slot.name.as_str()))
        .collect();
    let candidates: Vec<Candidate> = snapshot
        .credentials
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
        name: snapshot.credentials[index].name.to_string(),
        exhausted,
    });
    let credentials = snapshot
        .credentials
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
            CredentialStatus {
                name: slot.name.to_string(),
                hub_credential: slot.hub.as_ref().map(|lent| lent.credential.to_string()),
                hub: slot.hub.as_ref().map(|lent| lent.hub.clone()),
                kind: credential_kind(slot),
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
                    .and_then(ResolvedCredential::masked_key),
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
        credentials,
        next,
    })
}

fn credential_kind(slot: &CredentialSlot) -> CredentialKind {
    match (
        slot.credential.as_ref(),
        slot.hub.as_ref().map(|lent| lent.kind),
    ) {
        (None, Some(_)) => CredentialKind::HubUnreachable,
        (Some(_), Some(HubCredentialKind::Subscription)) => CredentialKind::HubSubscription,
        (Some(_), Some(HubCredentialKind::ApiKey)) => CredentialKind::HubKey,
        (Some(_), Some(HubCredentialKind::Keyless)) => CredentialKind::Keyless,
        (None, None) => CredentialKind::SignedOut,
        (Some(credential), None) => match (&credential.secret, &credential.source) {
            (CredentialSecret::OAuth(_), _) => CredentialKind::Subscription,
            (CredentialSecret::Keyless, _) => CredentialKind::Keyless,
            (
                CredentialSecret::ApiKey { .. },
                CredentialSource::Stored | CredentialSource::StoredAt(_),
            ) => CredentialKind::StoredKey,
            (CredentialSecret::ApiKey { .. }, CredentialSource::Env(_)) => CredentialKind::EnvKey,
            (CredentialSecret::ApiKey { .. }, CredentialSource::Config) => {
                CredentialKind::ConfigKey
            }
            (CredentialSecret::ApiKey { .. }, CredentialSource::Hub { .. }) => {
                CredentialKind::HubKey
            }
        },
    }
}

pub(crate) fn percent(left: f32) -> u8 {
    left.round().clamp(0.0, 100.0) as u8
}

/// Asks one credential's provider for its quota, and records the windows it
/// reports so switching sees them.
pub async fn fetch_credential_usage(
    provider: &str,
    credential: &str,
    timeouts: Timeouts,
) -> Result<Option<ProviderUsage>, AgentError> {
    let state = slug_state(provider)?;
    let snapshot = state.snapshot();
    let resolved = snapshot
        .position(credential)
        .and_then(|index| snapshot.credentials[index].credential.clone())
        .ok_or_else(|| AgentError::Config {
            message: format!("{provider} has no signed-in credential named `{credential}`"),
        })?;
    let instance = state.instance(&resolved, timeouts, &current())?;
    let usage = instance.fetch_usage().await?;
    if let Some(usage) = &usage {
        let windows: Vec<QuotaWindow> = usage
            .limits
            .iter()
            .filter_map(crate::types::UsageLimit::quota_window)
            .collect();
        let row = state
            .health
            .observe(credential, QuotaSource::Usage, windows, now_millis());
        state.persist_health(row);
    }
    Ok(usage)
}

/// Tells the hub that lends `provider`'s `credential` the windows this process
/// holds of it again, however long ago they were read and whether or not
/// they moved, as after the hub restarted and forgot them. Does nothing
/// for a credential no hub lends or with no windows.
pub fn report_reading_to_hub(provider: &str, credential: &str) -> Result<(), AgentError> {
    let state = slug_state(provider)?;
    if let Some(row) = state.health.reading(credential) {
        state.report_to_hub(&row);
    }
    Ok(())
}

/// Asks the provider for the usage limits of `credential` alone, outside
/// every pool, so nothing it answers reaches switching or persisted health.
/// `None` when the provider reports no quota.
pub async fn fetch_quota(
    credential: &ResolvedCredential,
    timeouts: Timeouts,
) -> Result<Option<ProviderUsage>, AgentError> {
    create_for_credential(&credential.id.provider, credential, timeouts, &current())?
        .fetch_quota()
        .await
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::slice;

    use super::*;

    pub(crate) fn slot(credential: ResolvedCredential, fallback: bool) -> CredentialSlot {
        CredentialSlot {
            hub: None,
            name: credential.id.name.clone(),
            credential: Some(credential),
            fallback,
            lend_only: false,
            configured: true,
        }
    }

    /// `slots` with `assignment` added as the hub credential it is, signed in
    /// with `lease`, or with no credential while the hub lent none.
    pub(crate) fn with_hub_slot(
        mut slots: Vec<CredentialSlot>,
        assignment: &HubAssignment,
        lease: Option<Lease>,
    ) -> Vec<CredentialSlot> {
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
        credentials: Vec<CredentialSlot>,
        selection: ProviderAccountSelection,
    ) -> PoolSnapshot {
        PoolSnapshot {
            credentials,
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
    const EVERY_LEND_ONLY: &str = "every test-provider credential here is lend only";
    const NO_CREDENTIALS: &str = "no saved credentials for 'test-provider'";

    fn spec(env_vars: &[&str], keyless: bool, config_key: Option<&str>) -> CredentialSpec {
        CredentialSpec {
            env_vars: env_vars.iter().map(|var| (*var).to_owned()).collect(),
            keyless,
            oauth: false,
            config_key: config_key.map(str::to_owned),
        }
    }

    fn definition(name: &str, api_key_env: Option<&str>) -> ProviderAccountDef {
        ProviderAccountDef {
            name: name.to_owned(),
            api_key_env: api_key_env.map(str::to_owned),
            fallback: false,
            lend_only: false,
        }
    }

    fn stored(
        name: &str,
        key: &str,
        created_at: u64,
    ) -> (ProviderAccountName, StoredProviderAccount) {
        (
            ProviderAccountName::new(name).unwrap(),
            StoredProviderAccount {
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

    fn names(slots: &[CredentialSlot]) -> Vec<(String, bool)> {
        slots
            .iter()
            .map(|slot| (slot.name.to_string(), slot.credential.is_some()))
            .collect()
    }

    fn unique_var(label: &str) -> String {
        format!("CAUDRA_TEST_CREDENTIALS_{label}_{}", fastrand::u32(..))
    }

    #[test]
    fn configured_credentials_lead_and_stored_ones_follow() {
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
            &[ProviderAccountDef {
                lend_only: true,
                ..definition(WORK, Some(&var))
            }],
            vec![stored(WORK, OTHER_KEY, 1)],
        );
        unsafe { env::remove_var(&var) };

        assert_eq!(names(&slots), vec![(WORK.into(), true)]);
        let refused = check_local_credential(SLUG, &pool(slots)).unwrap_err();
        assert!(refused.to_string().contains(EVERY_LEND_ONLY), "{refused}");
    }

    #[test_case(true, vec![("default".into(), true)] ; "keyless_provider")]
    #[test_case(false, vec![] ; "keyed_provider")]
    fn keyless_providers_get_one_credential(keyless: bool, expected: Vec<(String, bool)>) {
        let slots = union(SLUG, &spec(&[], keyless, None), &[], Vec::new());
        assert_eq!(names(&slots), expected);
    }

    #[test]
    fn a_keyless_provider_always_has_a_credential() {
        assert!(require_credential(KEYLESS_SLUG).is_ok());
    }

    #[test_case("anthropic:team", "anthropic", "team" ; "pinned")]
    #[test_case("openai:auto", "openai", "auto" ; "auto")]
    fn overrides_parse(spec: &str, provider: &str, selection: &str) {
        let parsed = parse_credential_overrides(spec).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, provider);
        assert_eq!(parsed[0].1.to_string(), selection);
    }

    #[test]
    fn overrides_take_lists() {
        assert_eq!(
            parse_credential_overrides("anthropic:team, openai:auto")
                .unwrap()
                .len(),
            2
        );
    }

    #[test_case("anthropic" ; "no_separator")]
    #[test_case(":team" ; "no_provider")]
    #[test_case("anthropic:" ; "no_credential")]
    fn malformed_overrides_are_refused(spec: &str) {
        assert_eq!(
            parse_credential_overrides(spec),
            Err(CredentialOverrideError::Shape(spec.to_owned()))
        );
    }

    fn key_slot(name: &str, key: &str) -> CredentialSlot {
        test_support::slot(stored_credential(SLUG, stored(name, key, 1)), false)
    }

    fn login_slot(name: &str, subject: &str) -> CredentialSlot {
        let credential = StoredProviderAccount {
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
            stored_credential(SLUG, (ProviderAccountName::new(name).unwrap(), credential)),
            false,
        )
    }

    fn pool(credentials: Vec<CredentialSlot>) -> PoolSnapshot {
        test_support::snapshot(credentials, ProviderAccountSelection::Auto)
    }

    fn lend_only(slot: CredentialSlot) -> CredentialSlot {
        CredentialSlot {
            lend_only: true,
            ..slot
        }
    }

    fn has_key(credential: &ResolvedCredential) -> bool {
        credential.optional_api_key().is_some()
    }

    #[test_case(login_slot, ResolvedCredential::is_oauth ; "a_subscription")]
    #[test_case(key_slot, has_key ; "an_api_key")]
    fn a_feature_never_signs_with_a_lend_only_credential(
        slot: fn(&str, &str) -> CredentialSlot,
        accepts: fn(&ResolvedCredential) -> bool,
    ) {
        let pinned = test_support::snapshot(
            vec![lend_only(slot(WORK, ALICE)), slot(PERSONAL, BOB)],
            ProviderAccountSelection::Pinned(ProviderAccountName::new(WORK).unwrap()),
        );

        let chosen =
            credential_where(&pinned, accepts).map(|credential| credential.id.name.to_string());

        assert_eq!(chosen.as_deref(), Some(PERSONAL));
        assert!(credential_where(&pool(vec![lend_only(slot(WORK, ALICE))]), accepts).is_none());
    }

    #[test_case(vec![key_slot(WORK, KEY)], None ; "a_usable_credential")]
    #[test_case(vec![lend_only(key_slot(WORK, KEY)), key_slot(PERSONAL, OTHER_KEY)], None ; "one_usable_beside_a_lend_only_one")]
    #[test_case(vec![lend_only(key_slot(WORK, KEY))], Some(EVERY_LEND_ONLY) ; "only_lend_only")]
    #[test_case(Vec::new(), Some(NO_CREDENTIALS) ; "none")]
    fn this_machine_needs_a_credential_it_may_use(
        credentials: Vec<CredentialSlot>,
        refusal: Option<&str>,
    ) {
        let refused = check_local_credential(SLUG, &pool(credentials))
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
    #[test_case(vec![login_slot(PERSONAL, ALICE)], vec![login_slot(PERSONAL, ALICE), login_slot(WORK, ALICE)], &[] ; "a_credential_that_stayed_is_not_renamed")]
    fn a_renamed_credential_is_found_by_what_it_is(
        before: Vec<CredentialSlot>,
        after: Vec<CredentialSlot>,
        expected: &[(&str, &str)],
    ) {
        let expected: Vec<(String, String)> = expected
            .iter()
            .map(|(from, to)| ((*from).to_owned(), (*to).to_owned()))
            .collect();
        assert_eq!(renamed(&pool(before), &pool(after)), expected);
    }

    fn assignment(credential: &str, kind: HubCredentialKind) -> HubAssignment {
        HubAssignment {
            hub: HUB.to_owned(),
            provider: SLUG.to_owned(),
            credential: ProviderAccountName::new(credential).unwrap(),
            kind,
        }
    }

    fn lent_key(_: &HubAssignment) -> Option<Lease> {
        Some(Lease::ApiKey {
            key: KEY.to_owned(),
            host: None,
        })
    }

    /// A hub credential joins the pool under a name of its own, numbered past
    /// any credential that holds it, and names the hub's credential to show.
    #[test]
    fn a_hub_credential_never_takes_a_local_name() {
        let mut slots = vec![key_slot(WORK, KEY), key_slot(WORK_HUB, OTHER_KEY)];

        add_hub_slots(
            &mut slots,
            SLUG,
            &[assignment(WORK, HubCredentialKind::ApiKey)],
            None,
            lent_key,
        );

        let added = slots.last().unwrap();
        assert_eq!(added.name.as_str(), WORK_HUB_NUMBERED);
        assert_eq!(credential_kind(added), CredentialKind::HubKey);
        assert_eq!(
            added
                .credential
                .as_ref()
                .map(|credential| &credential.source),
            Some(&CredentialSource::Hub {
                hub: HUB.to_owned(),
                credential: ProviderAccountName::new(WORK).unwrap(),
            })
        );
    }

    /// While the hub is unreachable and nothing is held, the credential stays
    /// listed with no credential, so routing passes over it to the local
    /// credentials.
    #[test]
    fn a_hub_credential_with_no_lease_reads_unreachable() {
        let mut slots = vec![key_slot(PERSONAL, KEY)];

        add_hub_slots(
            &mut slots,
            SLUG,
            &[assignment(WORK, HubCredentialKind::Subscription)],
            None,
            |_| None,
        );

        assert_eq!(
            names(&slots),
            vec![(PERSONAL.into(), true), (WORK_HUB.into(), false)]
        );
        assert_eq!(credential_kind(&slots[1]), CredentialKind::HubUnreachable);
    }

    /// A keyless provider the hub defined needs nothing lent, so its
    /// credential signs in while the hub is unreachable too.
    #[test]
    fn a_keyless_hub_credential_signs_in_with_no_lease() {
        let mut slots = Vec::new();

        add_hub_slots(
            &mut slots,
            SLUG,
            &[assignment(WORK, HubCredentialKind::Keyless)],
            None,
            |_| None,
        );

        assert_eq!(names(&slots), vec![(WORK_HUB.into(), true)]);
        assert_eq!(credential_kind(&slots[0]), CredentialKind::Keyless);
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
            &[assignment(WORK, HubCredentialKind::ApiKey)],
            None,
            lent_key,
        );

        slots.retain(|slot| takes_source(slot, allowed.as_deref()));

        let kept: Vec<&str> = slots.iter().map(|slot| slot.name.as_str()).collect();
        assert_eq!(kept, expected);
    }

    /// A pin of a hub credential is saved by its hub and the hub's own name,
    /// so a local credential that later takes the name the hub credential showed
    /// never inherits it: the pin moves with the hub credential to its new
    /// name.
    #[test]
    fn a_hub_pin_survives_a_colliding_local_name() {
        let hub_pin = SavedSelection::Hub {
            hub: HUB.to_owned(),
            provider_account: ProviderAccountName::new(WORK).unwrap(),
        };
        let pool = |local: &[&str]| {
            let mut slots: Vec<CredentialSlot> =
                local.iter().map(|name| key_slot(name, OTHER_KEY)).collect();
            add_hub_slots(
                &mut slots,
                SLUG,
                &[assignment(WORK, HubCredentialKind::ApiKey)],
                None,
                lent_key,
            );
            slots
        };
        let before = pool(&[PERSONAL]);
        let pinned = before.last().unwrap().name.clone();
        assert_eq!(pinned.as_str(), WORK_HUB);

        let after = pool(&[PERSONAL, WORK_HUB]);

        let ProviderAccountSelection::Pinned(now) = resolve(hub_pin, &after) else {
            panic!("the hub pin read as automatic");
        };
        assert_eq!(now.as_str(), WORK_HUB_NUMBERED);
        let slot = after.iter().find(|slot| slot.name == now).unwrap();
        assert!(slot.hub.is_some());
    }

    /// A local pin keeps its name from a hub credential, so the hub credential
    /// never takes the pin of a local credential gone from the pool.
    #[test]
    fn a_hub_credential_never_takes_a_local_pins_name() {
        let mut slots = vec![key_slot(PERSONAL, KEY)];
        let pinned = ProviderAccountName::new(WORK_HUB).unwrap();

        add_hub_slots(
            &mut slots,
            SLUG,
            &[assignment(WORK, HubCredentialKind::ApiKey)],
            Some(&pinned),
            lent_key,
        );

        assert_eq!(slots.last().unwrap().name.as_str(), WORK_HUB_NUMBERED);
    }

    #[test]
    fn a_hub_pin_reads_automatic_once_the_hub_credential_is_gone() {
        let hub_pin = SavedSelection::Hub {
            hub: HUB.to_owned(),
            provider_account: ProviderAccountName::new(WORK).unwrap(),
        };

        assert_eq!(
            resolve(hub_pin, &[key_slot(PERSONAL, KEY)]),
            ProviderAccountSelection::Auto
        );
    }

    #[test_case(PERSONAL, WORK ; "a_pin_on_the_credential_follows_it")]
    #[test_case(TEAM, TEAM ; "a_pin_on_another_credential_stays")]
    fn a_rename_carries_the_process_pin(pinned: &str, expected: &str) {
        let pin =
            |name: &str| ProviderAccountSelection::Pinned(ProviderAccountName::new(name).unwrap());
        let slug = format!("{PIN_SLUG}-{pinned}");
        set_process_selection(&slug, Some(pin(pinned)));

        follow_rename(
            &slug,
            &ProviderAccountName::new(PERSONAL).unwrap(),
            &ProviderAccountName::new(WORK).unwrap(),
        );

        let selection = OVERRIDES.write().unwrap().remove(&slug);
        assert_eq!(selection, Some(pin(expected)));
    }
}
