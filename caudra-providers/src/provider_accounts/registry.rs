//! The process-wide provider account pools, one per provider slug. A pool is the union
//! of the provider accounts `providers.toml` lists, the credentials `caudra auth login`
//! stored, the provider-level `api_key`, and the provider's environment
//! variable, in that priority order. Every routed provider of a slug shares
//! its pool's quota readings, conversation lineages, and per-account provider
//! instances, so `provider_for_slug` stays cheap to call from anywhere.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::mem;
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant};

use caudra_config::api_key::{ApiKeySetting, env_key};
use caudra_config::limits::{Blocked, EffectiveLimits, LimitPart, Refusal};
use caudra_config::providers::{
    ProviderAccountDef, ProviderDef, ProvidersConfig, QuotaWindowName, SwitchStrategy,
    SwitchingDef, global_providers_path,
};
use caudra_storage::auth::now_millis;
use caudra_storage::provider_accounts::{
    AccountIdentity, PendingRename, ProviderAccountId, ProviderAccountName,
    ProviderAccountSelection, SavedSelection, StoredProviderAccount, StoredProviderAccountHealth,
    StoredSecret, list_provider_accounts, list_providers_with_accounts,
    lock_provider_account_edits, pending_provider_account_rename, persist_saved_selection,
    read_saved_selection, save_provider_account_health,
};
use caudra_storage::{StateDir, StorageError};
use tracing::{info, warn};

use super::health::{HealthBook, QuotaSource};
use super::hub::{HubAssignment, HubProviderAccountKind, HubRename, Lease, hub_leases};
use super::manage::{PoolChangeError, finish_stopped_rename};
use super::policy::{
    Candidate, Lineage, PolicyInput, Selection, Strategy, Thresholds, Unusable, assess, next_up,
};
use super::quota::{QuotaWindow, WindowKind};
use super::resolved::{
    CredentialSource, ProviderAccountSecret, ResolvedProviderAccount, SourceKind,
};
use super::route::{ProviderAccountTier, SelectionMode};
use crate::AgentError;
use crate::endpoint_usage::rename_account_history;
use crate::model::Billing;
use crate::model_data::{Current, current};
use crate::provider::{
    CredentialSpec, Provider, create_for_provider_account, credential_spec, credential_spec_in,
    unreadable_api_key,
};
use crate::provider_rename::finish_stopped_provider_rename;
use crate::providers::{Timeouts, custom};
use crate::types::ProviderUsage;

/// How often a cold decision re-reads config, stored credentials, and the
/// selection, so changes another process made reach this one.
const SNAPSHOT_REFRESH: Duration = Duration::from_secs(5);
/// How long before a login ends every screen asks for a new sign-in.
pub const LOGIN_ENDS_SOON: Duration = Duration::from_secs(3 * 24 * 60 * 60);
const MILLIS_PER_HOUR: u64 = 60 * 60 * 1_000;
const HOURS_PER_DAY: u64 = 24;
const CONFIG_PROVIDER_ACCOUNT: &str = "config";
const ENV_PROVIDER_ACCOUNT: &str = "env";
pub(crate) const KEYLESS_PROVIDER_ACCOUNT: &str = "default";
const KEYLESS_ALTERNATE: &str = "local";
/// Between `env` and the position of the key in a list of several.
const ENV_NUMBER_SEPARATOR: char = '-';
const ENV_KEY_SEPARATOR: char = ',';
const OVERRIDE_SEPARATOR: char = ':';
const OVERRIDE_LIST_SEPARATOR: char = ',';
/// What a hub provider account's pool name ends with, so it never takes a local
/// provider account's name.
const HUB_SUFFIX: &str = "-hub";
/// How many numbered pool names a hub provider account tries before it is left out.
const MAX_HUB_NAME_TRIES: usize = 16;
const UNREADABLE_ACCOUNT_KEY_WARNING: &str =
    "the account's api_key cannot be read, so the account sends no key";

#[cfg(test)]
pub(crate) type ProviderFactory = Arc<
    dyn Fn(&ResolvedProviderAccount, Timeouts) -> Result<Box<dyn Provider>, AgentError>
        + Send
        + Sync,
>;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProviderAccountOverrideError {
    #[error("`{0}` must look like PROVIDER:ACCOUNT or PROVIDER:auto")]
    Shape(String),
    #[error("`{spec}`: {source}")]
    Name {
        spec: String,
        #[source]
        source: caudra_storage::provider_accounts::ProviderAccountNameError,
    },
}

/// One provider account of a pool. `provider_account` is `None` for a provider account that is
/// listed but signed out, or a hub provider account with no lease while its hub is
/// unreachable.
#[derive(Clone, Debug)]
pub(crate) struct ProviderAccountSlot {
    pub name: ProviderAccountName,
    pub provider_account: Option<ResolvedProviderAccount>,
    pub fallback: bool,
    /// This machine's own sessions never use it, though a hub lends it.
    pub lend_only: bool,
    pub configured: bool,
    /// The hub that lends a hub provider account, its own name for it, and how it
    /// signs in.
    pub hub: Option<HubSlot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HubSlot {
    pub hub: String,
    pub provider_account: ProviderAccountName,
    pub kind: HubProviderAccountKind,
}

impl ProviderAccountSlot {
    /// What this machine's own sessions may sign with: none for a
    /// provider account that is signed out or lend only. Every path that sends a
    /// request, lists models, or reports the provider usable here goes
    /// through it, while renewal and quota reads keep using `provider_account`.
    pub(crate) fn local_provider_account(&self) -> Option<&ResolvedProviderAccount> {
        self.provider_account.as_ref().filter(|_| !self.lend_only)
    }

    pub(crate) fn billing(&self) -> Billing {
        self.provider_account
            .as_ref()
            .map_or(Billing::Api, ResolvedProviderAccount::billing)
    }

    pub(crate) fn check(&self, limits: &EffectiveLimits, provider: &str) -> Result<(), Blocked> {
        check_account(limits, provider, &self.name, self.lent_as())
    }

    fn lent_as(&self) -> Option<&ProviderAccountName> {
        self.hub.as_ref().map(|lent| &lent.provider_account)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PoolSnapshot {
    pub provider_accounts: Vec<ProviderAccountSlot>,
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
    /// Refuses `provider` when `limits` block each of its accounts here.
    fn check(&self, limits: &EffectiveLimits, provider: &str) -> Result<(), Blocked> {
        let mut answer = Ok(());
        for slot in &self.provider_accounts {
            if slot.local_provider_account().is_some() {
                let checked = slot.check(limits, provider);
                if checked.is_ok() {
                    return checked;
                }
                answer = answer.and(checked);
            }
        }
        answer
    }

    pub(crate) fn mode(&self) -> SelectionMode {
        match self.selection {
            ProviderAccountSelection::Auto => SelectionMode::Auto,
            ProviderAccountSelection::Pinned(_) => SelectionMode::Pinned,
        }
    }

    pub(crate) fn position(&self, name: &str) -> Option<usize> {
        self.provider_accounts
            .iter()
            .position(|slot| slot.name.as_str() == name)
    }

    fn signed_in(&self) -> usize {
        self.provider_accounts
            .iter()
            .filter(|slot| slot.provider_account.is_some())
            .count()
    }

    fn fingerprints(&self) -> Vec<(String, Option<String>)> {
        self.provider_accounts
            .iter()
            .map(|slot| {
                (
                    slot.name.to_string(),
                    slot.provider_account
                        .as_ref()
                        .map(ResolvedProviderAccount::fingerprint),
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

/// Why requests may not go to a provider account, beyond its quota.
#[derive(Default)]
struct Failures {
    auth: HashSet<String>,
    /// (provider account, model id)
    models: HashSet<(String, String)>,
}

/// (provider account, credential fingerprint, config digest, connect ms, stream ms)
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
        if let Some(dir) = &storage {
            finish_stopped_provider_rename(dir);
            finish_stopped_rename(dir, slug);
        }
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

    /// Takes a fresh pool, following each provider account that only changed its name,
    /// with the `--account` pin on it, and dropping the instances of every
    /// name that left. Returns whether any credential changed.
    fn install(&self, mut fresh: PoolSnapshot) -> bool {
        let renames = renamed(&self.snapshot(), &fresh);
        for (from, to) in &renames {
            follow_override(&self.slug, from, to);
            if fresh.overridden && fresh.selection == ProviderAccountSelection::Pinned(from.clone())
            {
                fresh.selection = ProviderAccountSelection::Pinned(to.clone());
            }
        }
        let fresh = Arc::new(fresh);
        let (previous, _) = mem::replace(
            &mut *self.snapshot.lock().unwrap(),
            (Arc::clone(&fresh), Instant::now()),
        );
        for (from, to) in renames {
            self.follow(from.as_str(), to.as_str());
        }
        self.instances.lock().unwrap().retain(|(name, ..), _| {
            fresh
                .provider_accounts
                .iter()
                .any(|slot| slot.name.as_str() == name && slot.provider_account.is_some())
        });
        previous.fingerprints() != fresh.fingerprints()
    }

    /// Moves what this process knows of `from` over to `to`, the same
    /// provider account under a new name.
    fn follow(&self, from: &str, to: &str) {
        self.lineages.lock().unwrap().follow(from, to);
        {
            let mut failures = self.failures.lock().unwrap();
            if failures.auth.remove(from) {
                failures.auth.insert(to.to_owned());
            }
            failures.models = mem::take(&mut failures.models)
                .into_iter()
                .map(|(provider_account, model)| {
                    let provider_account = if provider_account == from {
                        to.to_owned()
                    } else {
                        provider_account
                    };
                    (provider_account, model)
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
                warn!(provider = %self.slug, %error, "keeping the previous provider account pool");
                self.snapshot.lock().unwrap().1 = Instant::now();
                return false;
            }
        };
        self.install(fresh)
    }

    /// Quota readings are shared through storage only once there is more
    /// than one provider account to choose between.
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
                warn!(provider = %row.provider, provider_account = %row.provider_account, %error, "failed to store provider account health");
            }
        }))
        .detach();
    }

    /// Tells the hub that lends the provider account what this node read of its
    /// quota, so the hub sees every node's reading.
    fn report_to_hub(&self, row: &StoredProviderAccountHealth) {
        let snapshot = self.snapshot();
        let Some(CredentialSource::Hub {
            hub,
            provider_account,
        }) = snapshot
            .position(&row.provider_account)
            .and_then(|index| snapshot.provider_accounts[index].provider_account.as_ref())
            .map(|provider_account| &provider_account.source)
        else {
            return;
        };
        if let Some(lender) = hub_leases() {
            lender.report_quota(hub, &self.slug, provider_account, row);
        }
    }

    pub(crate) fn instance(
        &self,
        provider_account: &ResolvedProviderAccount,
        timeouts: Timeouts,
        data: &Arc<Current>,
    ) -> Result<Arc<dyn Provider>, AgentError> {
        let key = (
            provider_account.id.name.to_string(),
            provider_account.fingerprint(),
            self.snapshot().config_digest,
            timeouts.connect.as_millis(),
            timeouts.stream.as_millis(),
            data.revision,
        );
        if let Some(instance) = self.instances.lock().unwrap().get(&key) {
            return Ok(Arc::clone(instance));
        }
        let built: Arc<dyn Provider> = Arc::from(match &self.source {
            SnapshotSource::Live => {
                create_for_provider_account(&self.slug, provider_account, timeouts, data)?
            }
            #[cfg(test)]
            SnapshotSource::Fixed(factory) => factory(provider_account, timeouts)?,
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

    /// The account the user pinned, unless `limits` block it: the choice among
    /// the others is then automatic.
    pub(crate) fn pinned<'s>(
        &self,
        snapshot: &'s PoolSnapshot,
        limits: Option<&EffectiveLimits>,
    ) -> Option<&'s ProviderAccountName> {
        match &snapshot.selection {
            ProviderAccountSelection::Auto => None,
            ProviderAccountSelection::Pinned(name) => {
                let slot = snapshot.position(name.as_str());
                let lent = slot.and_then(|index| snapshot.provider_accounts[index].lent_as());
                limits
                    .is_none_or(|limits| check_account(limits, &self.slug, name, lent).is_ok())
                    .then_some(name)
            }
        }
    }

    /// Why `slot` cannot take a request for `model_id` held to `limits`.
    pub(crate) fn unusable(
        &self,
        slot: &ProviderAccountSlot,
        model_id: &str,
        limits: Option<&EffectiveLimits>,
    ) -> Option<Unusable> {
        if slot.lend_only {
            return Some(Unusable::LendOnly);
        }
        if limits.is_some_and(|limits| slot.check(limits, &self.slug).is_err()) {
            return Some(Unusable::Blocked);
        }
        if slot.provider_account.is_none() {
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

    pub(crate) fn mark_auth_failed(&self, provider_account: &str) {
        self.failures
            .lock()
            .unwrap()
            .auth
            .insert(provider_account.to_owned());
    }

    pub(crate) fn mark_model_unsupported(&self, provider_account: &str, model_id: &str) {
        self.failures
            .lock()
            .unwrap()
            .models
            .insert((provider_account.to_owned(), model_id.to_owned()));
    }

    /// Lifts a refusal that left nowhere better to go, so the next request
    /// meets the provider's own error rather than an empty pool.
    pub(crate) fn forgive(&self, provider_account: &str, model_id: &str) {
        let mut failures = self.failures.lock().unwrap();
        failures.auth.remove(provider_account);
        failures
            .models
            .remove(&(provider_account.to_owned(), model_id.to_owned()));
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

/// Narrows every pool to provider accounts from `sources`, or opens it to every
/// source again with `None`.
pub fn set_allowed_sources(sources: Option<Vec<SourceKind>>) {
    *ALLOWED_SOURCES.write().unwrap() = sources;
    invalidate(None);
}

/// Unit tests never read or write the developer's real state directory.
pub(crate) fn registry_storage() -> Option<StateDir> {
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

/// The providers `/providers` lists: `current` first, then
/// [`listed_providers`].
pub fn provider_account_providers(current: &str) -> Vec<String> {
    let mut providers = vec![current.to_owned()];
    for provider in listed_providers() {
        if !providers.contains(&provider) {
            providers.push(provider);
        }
    }
    providers
}

/// The order Auto moves conversations across, then every other provider
/// with a stored or configured provider account.
pub fn listed_providers() -> Vec<String> {
    let config = ProvidersConfig::load();
    let stored = registry_storage()
        .map(|dir| {
            list_providers_with_accounts(&dir).unwrap_or_else(|error| {
                warn!(%error, "failed to list providers with stored provider accounts");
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
/// has no signed-in provider account. Blocks on storage, so callers run it unblocked.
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
pub(crate) fn hub_provider_accounts_join(config: &ProvidersConfig, slug: &str) -> bool {
    !config.refuses_hub_provider(slug) && custom::own_definition(slug, config).is_none()
}

/// The accounts of `slug` this machine holds itself, by name.
pub(crate) fn local_accounts(
    state: &StateDir,
    slug: &str,
    providers: &ProvidersConfig,
    data: &Current,
) -> Option<Vec<(String, ResolvedProviderAccount)>> {
    if providers.is_hub_defined(slug) {
        return None;
    }
    let spec = credential_spec_in(slug, data).ok()?;
    let stored = list_provider_accounts(state, slug).ok()?;
    let configured = providers
        .get(slug)
        .map_or(&[][..], |def| def.accounts.as_slice());
    let allowed = ALLOWED_SOURCES.read().ok()?;
    let accounts = union(slug, &spec, configured, stored)
        .iter()
        .filter(|slot| takes_source(slot, allowed.as_deref()))
        .filter_map(|slot| {
            Some((
                slot.name.to_string(),
                slot.local_provider_account()?.clone(),
            ))
        })
        .collect();
    Some(accounts)
}

pub(crate) fn pinned_local_account(
    state: &StateDir,
    slug: &str,
    name: &str,
    providers: &ProvidersConfig,
    data: &Current,
) -> Option<ResolvedProviderAccount> {
    local_accounts(state, slug, providers, data)?
        .into_iter()
        .find_map(|(known, account)| (known == name).then_some(account))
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
                warn!(provider = slug, %error, "failed to list stored provider accounts");
                Vec::new()
            })
        })
        .unwrap_or_default();
    let configured = definition.map_or(&[][..], |definition| definition.accounts.as_slice());
    let mut provider_accounts = if config.is_hub_defined(slug) {
        Vec::new()
    } else {
        union(slug, &spec, configured, stored)
    };
    let lender = hub_leases();
    let assigned: Vec<HubAssignment> = lender
        .as_ref()
        .filter(|_| hub_provider_accounts_join(&config, slug))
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
        (None, Some(dir)) if !provider_accounts.is_empty() || !assigned.is_empty() => {
            read_saved_selection(dir, slug)
        }
        _ => SavedSelection::default(),
    };
    if let Some(lender) = lender {
        let own_pin = match &saved {
            SavedSelection::Own(ProviderAccountSelection::Pinned(name)) => Some(name),
            _ => None,
        };
        add_hub_slots(
            &mut provider_accounts,
            slug,
            &assigned,
            own_pin,
            |assignment| lender.held(&assignment.hub, slug, &assignment.provider_account),
        );
    }
    let allowed = ALLOWED_SOURCES.read().unwrap().clone();
    provider_accounts.retain(|slot| takes_source(slot, allowed.as_deref()));
    let switching = definition
        .and_then(|definition| definition.switching.clone())
        .unwrap_or_default();
    let renaming = match (&saved, storage) {
        (SavedSelection::Own(ProviderAccountSelection::Pinned(name)), Some(dir))
            if provider_accounts.iter().all(|slot| &slot.name != name) =>
        {
            pending_provider_account_rename(dir)
                .ok()
                .flatten()
                .filter(|renaming| renaming.provider == slug)
        }
        _ => None,
    };
    let (selection, overridden) = match overridden {
        Some(selection) => (selection, true),
        None => (resolve(saved, &provider_accounts, renaming.as_ref()), false),
    };
    Ok(PoolSnapshot {
        provider_accounts,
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

/// The selection `saved` names in a pool of `provider_accounts`: a pin of this
/// machine's own provider account as it is, and a pin of a hub's provider account by the name
/// its slot has now, automatic once the pool no longer lists it. A pin of a
/// provider account the pool no longer lists that `renaming`, a rename not
/// finished yet, moves, reads its new name.
fn resolve(
    saved: SavedSelection,
    provider_accounts: &[ProviderAccountSlot],
    renaming: Option<&PendingRename>,
) -> ProviderAccountSelection {
    match saved {
        SavedSelection::Own(ProviderAccountSelection::Pinned(name)) => match renaming {
            Some(renaming)
                if renaming.from == name
                    && provider_accounts.iter().all(|slot| slot.name != name) =>
            {
                ProviderAccountSelection::Pinned(renaming.to.clone())
            }
            _ => ProviderAccountSelection::Pinned(name),
        },
        SavedSelection::Own(selection) => selection,
        SavedSelection::Hub {
            hub,
            provider_account,
        } => lent_slot(provider_accounts, &hub, &provider_account)
            .map_or(ProviderAccountSelection::Auto, |slot| {
                ProviderAccountSelection::Pinned(slot.name.clone())
            }),
    }
}

/// What to save for `selection` of `provider`'s pool: a pin of a hub
/// provider account by its hub and the hub's own name, so a local provider account that later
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
                .provider_accounts
                .iter()
                .find(|slot| &slot.name == name)
                .and_then(|slot| slot.hub.clone())
        })
        .map_or_else(
            || SavedSelection::Own(selection.clone()),
            |lent| SavedSelection::Hub {
                hub: lent.hub,
                provider_account: lent.provider_account,
            },
        )
}

/// `(from, to)` for each provider account stored under one name before and
/// no longer, while exactly one name stored now and not before is the same
/// provider account, and no other leaver claims that arrival. Either name
/// may stay listed signed out, as a rename onto a listed entry leaves them.
fn renamed(
    before: &PoolSnapshot,
    after: &PoolSnapshot,
) -> Vec<(ProviderAccountName, ProviderAccountName)> {
    let arrived = stored_only_in(after, before);
    let pairs: Vec<(&ResolvedProviderAccount, &ResolvedProviderAccount)> =
        stored_only_in(before, after)
            .into_iter()
            .filter_map(|left| {
                let mut matches = arrived
                    .iter()
                    .filter(|arrival| same_provider_account(left, arrival));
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
        .map(|(left, arrival)| (left.id.name.clone(), arrival.id.name.clone()))
        .collect()
}

fn stored_only_in<'a>(
    snapshot: &'a PoolSnapshot,
    other: &PoolSnapshot,
) -> Vec<&'a ResolvedProviderAccount> {
    snapshot
        .provider_accounts
        .iter()
        .filter_map(stored_in)
        .filter(|stored| {
            !other
                .provider_accounts
                .iter()
                .filter_map(stored_in)
                .any(|kept| kept.id.name == stored.id.name)
        })
        .collect()
}

fn stored_in(slot: &ProviderAccountSlot) -> Option<&ResolvedProviderAccount> {
    slot.provider_account
        .as_ref()
        .filter(|provider_account| provider_account.source == CredentialSource::Stored)
}

/// A login is the same provider account when the provider names the same identity;
/// a key, when it is the same key.
fn same_provider_account(left: &ResolvedProviderAccount, right: &ResolvedProviderAccount) -> bool {
    match (&left.secret, &right.secret) {
        (ProviderAccountSecret::OAuth(_), ProviderAccountSecret::OAuth(_)) => {
            left.identity.same_as(&right.identity)
        }
        (ProviderAccountSecret::ApiKey { .. }, ProviderAccountSecret::ApiKey { .. }) => {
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
) -> Vec<ProviderAccountSlot> {
    let mut slots: Vec<ProviderAccountSlot> = Vec::new();
    let mut used_env = HashSet::new();
    for definition in configured {
        let Ok(name) = ProviderAccountName::new(definition.name.as_str()) else {
            continue;
        };
        let written = definition
            .api_key
            .as_ref()
            .filter(|api_key| !api_key.is_disabled());
        if let Some(var) = written.and_then(ApiKeySetting::env_name) {
            used_env.insert(var.to_owned());
        }
        let stored_login = stored
            .iter()
            .position(|(stored_name, _)| stored_name == &name)
            .map(|index| stored.remove(index));
        let provider_account = written
            .and_then(|api_key| account_key(slug, &name, api_key))
            .or_else(|| stored_login.map(|login| stored_provider_account(slug, login)));
        if provider_account
            .as_ref()
            .is_some_and(|provider_account| definition.fallback && provider_account.is_oauth())
        {
            warn!(provider = slug, provider_account = %name, "`fallback` only applies to API-key provider accounts; ignoring it");
        }
        slots.push(ProviderAccountSlot {
            hub: None,
            fallback: definition.fallback,
            lend_only: definition.lend_only,
            name,
            provider_account,
            configured: true,
        });
    }
    for (name, provider_account) in stored {
        slots.push(ProviderAccountSlot {
            hub: None,
            provider_account: Some(stored_provider_account(
                slug,
                (name.clone(), provider_account),
            )),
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
            CONFIG_PROVIDER_ACCOUNT,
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
                format!(
                    "{ENV_PROVIDER_ACCOUNT}{ENV_NUMBER_SEPARATOR}{}",
                    position + 1
                )
            } else {
                ENV_PROVIDER_ACCOUNT.to_owned()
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
    if spec.keyless && slots.iter().all(|slot| slot.provider_account.is_none()) {
        let name = [KEYLESS_PROVIDER_ACCOUNT, KEYLESS_ALTERNATE]
            .into_iter()
            .find(|name| slots.iter().all(|slot| slot.name.as_str() != *name))
            .and_then(|name| ProviderAccountName::new(name).ok());
        if let Some(name) = name {
            slots.push(ProviderAccountSlot {
                hub: None,
                provider_account: Some(ResolvedProviderAccount {
                    id: ProviderAccountId::new(slug, name.clone()),
                    secret: ProviderAccountSecret::Keyless,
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
    slots: &mut Vec<ProviderAccountSlot>,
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
    slots.push(ProviderAccountSlot {
        hub: None,
        provider_account: Some(keyed_provider_account(slug, &name, key, source)),
        name,
        fallback: false,
        lend_only: false,
        configured: false,
    });
}

/// Adds a slot for each hub provider account in `assigned`, named after the hub's
/// own name with [`HUB_SUFFIX`] and a number when that is taken, by another
/// provider account or by `own_pin`, the name of this machine's pinned provider account, so it
/// never takes another account's name or its pin. A slot signs in with the
/// lease `held` finds, and has no credential without one.
fn add_hub_slots(
    slots: &mut Vec<ProviderAccountSlot>,
    slug: &str,
    assigned: &[HubAssignment],
    own_pin: Option<&ProviderAccountName>,
    held: impl Fn(&HubAssignment) -> Option<Lease>,
) {
    for assignment in assigned {
        let Some(name) = free_hub_name(&assignment.provider_account, own_pin, slots) else {
            warn!(provider = slug, provider_account = %assignment.provider_account, "left out a hub provider account with no free name");
            continue;
        };
        let secret = match assignment.kind {
            HubProviderAccountKind::Keyless => Some(ProviderAccountSecret::Keyless),
            HubProviderAccountKind::Subscription | HubProviderAccountKind::ApiKey => {
                held(assignment).map(ProviderAccountSecret::from)
            }
        };
        let provider_account = secret.map(|secret| ResolvedProviderAccount {
            id: ProviderAccountId::new(slug, name.clone()),
            secret,
            source: CredentialSource::Hub {
                hub: assignment.hub.clone(),
                provider_account: assignment.provider_account.clone(),
            },
            identity: AccountIdentity::default(),
        });
        slots.push(ProviderAccountSlot {
            name,
            provider_account,
            fallback: false,
            lend_only: false,
            configured: false,
            hub: Some(HubSlot {
                hub: assignment.hub.clone(),
                provider_account: assignment.provider_account.clone(),
                kind: assignment.kind,
            }),
        });
    }
}

/// The name a slot of the hub's provider account `name` takes among `slots`:
/// the hub's own name with [`HUB_SUFFIX`], and a number when another slot or
/// `own_pin` has it.
fn free_hub_name(
    name: &ProviderAccountName,
    own_pin: Option<&ProviderAccountName>,
    slots: &[ProviderAccountSlot],
) -> Option<ProviderAccountName> {
    (1..=MAX_HUB_NAME_TRIES)
        .map(|number| match number {
            1 => format!("{name}{HUB_SUFFIX}"),
            _ => format!("{name}{HUB_SUFFIX}-{number}"),
        })
        .filter_map(|name| ProviderAccountName::new(name).ok())
        .find(|name| Some(name) != own_pin && slots.iter().all(|slot| &slot.name != name))
}

fn lent_slot<'a>(
    slots: &'a [ProviderAccountSlot],
    hub: &str,
    name: &ProviderAccountName,
) -> Option<&'a ProviderAccountSlot> {
    slots.iter().find(|slot| {
        slot.hub
            .as_ref()
            .is_some_and(|lent| lent.hub == hub && lent.provider_account == *name)
    })
}

/// The name this process's pool of `provider` gives the hub `hub`'s
/// provider account `name`, while the pool is loaded.
pub fn lent_slot_name(
    provider: &str,
    hub: &str,
    name: &ProviderAccountName,
) -> Option<ProviderAccountName> {
    let state = POOLS.lock().unwrap().get(provider).cloned()?;
    lent_slot(&state.snapshot().provider_accounts, hub, name).map(|slot| slot.name.clone())
}

/// Whether a provider account named `name` is one a process makes from its
/// configuration, its environment's keys, or a keyless provider, rather
/// than one stored. Another process with other keys in its environment may
/// have it when this one does not.
pub fn implicit_provider_account(name: &str) -> bool {
    [
        CONFIG_PROVIDER_ACCOUNT,
        ENV_PROVIDER_ACCOUNT,
        KEYLESS_PROVIDER_ACCOUNT,
        KEYLESS_ALTERNATE,
    ]
    .contains(&name)
        || name
            .strip_prefix(ENV_PROVIDER_ACCOUNT)
            .and_then(|rest| rest.strip_prefix(ENV_NUMBER_SEPARATOR))
            .is_some_and(|position| {
                !position.is_empty() && position.bytes().all(|byte| byte.is_ascii_digit())
            })
}

/// Follows `rename` on this node: a pin of the hub's account moves to its
/// new name, and the quota readings, spend and switches kept under the
/// name of its slot here, with this process's conversations on it, move to
/// the name its slot has now. Blocks on storage.
pub fn follow_hub_rename(rename: &HubRename) {
    let HubRename {
        hub,
        provider,
        from,
        to,
        ..
    } = rename;
    let storage = registry_storage();
    if let Some(dir) = &storage
        && let Err(error) = repin_hub_provider_account(dir, rename)
    {
        warn!(%provider, %hub, %from, %to, %error, "could not move a pin of a hub's renamed provider account");
    }
    let Ok(state) = slug_state(provider) else {
        return;
    };
    let Some((before, after)) = renamed_slot(&state.snapshot().provider_accounts, rename) else {
        return;
    };
    follow_rename(provider, &before, &after);
    let Some(dir) = &storage else {
        return;
    };
    match rename_account_history(dir, provider, before.as_str(), after.as_str()) {
        Ok(moved) => info!(
            %provider,
            %hub,
            %from,
            %to,
            health = moved.health,
            usage_buckets = moved.usage_buckets,
            switches = moved.switches,
            cache_warm_episodes = moved.cache_warm_episodes,
            "followed a hub's rename of a provider account it lends"
        ),
        Err(error) => {
            warn!(%provider, %hub, %from, %to, %error, "could not move the history of a hub's renamed provider account");
        }
    }
}

/// The name the slot of `rename`'s account had among `slots` and has now,
/// while they differ. A pool not loaded before names the old slot as it
/// would among the others.
fn renamed_slot(
    slots: &[ProviderAccountSlot],
    rename: &HubRename,
) -> Option<(ProviderAccountName, ProviderAccountName)> {
    let after = lent_slot(slots, &rename.hub, &rename.to)?.name.clone();
    let before = rename.slot.clone().or_else(|| {
        let others: Vec<ProviderAccountSlot> = slots
            .iter()
            .filter(|other| other.name != after)
            .cloned()
            .collect();
        free_hub_name(&rename.from, None, &others)
    })?;
    (before != after).then_some((before, after))
}

fn repin_hub_provider_account(dir: &StateDir, rename: &HubRename) -> Result<(), StorageError> {
    let _edits = lock_provider_account_edits(dir)?;
    let pinned = SavedSelection::Hub {
        hub: rename.hub.clone(),
        provider_account: rename.from.clone(),
    };
    if read_saved_selection(dir, &rename.provider) != pinned {
        return Ok(());
    }
    persist_saved_selection(
        dir,
        &rename.provider,
        &SavedSelection::Hub {
            hub: rename.hub.clone(),
            provider_account: rename.to.clone(),
        },
    )
}

/// Whether a pool that takes only `allowed` sources, or every source
/// when `None`, keeps `slot`. A signed-out local provider account names no source.
fn takes_source(slot: &ProviderAccountSlot, allowed: Option<&[SourceKind]>) -> bool {
    let source = match (&slot.provider_account, &slot.hub) {
        (Some(provider_account), _) => Some(provider_account.source.kind()),
        (None, Some(_)) => Some(SourceKind::Hub),
        (None, None) => None,
    };
    match (source, allowed) {
        (Some(source), Some(allowed)) => allowed.contains(&source),
        _ => true,
    }
}

/// The keys `var` holds in the global environment, never a project's
/// `.env`, split at [`ENV_KEY_SEPARATOR`].
fn env_keys(var: &str) -> Vec<String> {
    env_key(var)
        .ok()
        .flatten()
        .map(|raw| {
            raw.split(ENV_KEY_SEPARATOR)
                .map(str::trim)
                .filter(|key| !key.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The key a configured account's `api_key` yields now: the first one a
/// whole `{env:NAME}` holds, else what the text reads to.
fn account_key(
    slug: &str,
    name: &ProviderAccountName,
    api_key: &ApiKeySetting,
) -> Option<ResolvedProviderAccount> {
    let (key, source) = match api_key.env_name() {
        Some(var) => (
            env_keys(var).into_iter().next()?,
            CredentialSource::Env(var.to_owned()),
        ),
        None => match api_key.resolve(&global_providers_path()) {
            Ok(key) => (key?, CredentialSource::Config),
            Err(error) => {
                warn!(provider = slug, provider_account = %name, %error, "{UNREADABLE_ACCOUNT_KEY_WARNING}");
                return None;
            }
        },
    };
    Some(keyed_provider_account(slug, name, key, source))
}

fn keyed_provider_account(
    slug: &str,
    name: &ProviderAccountName,
    key: String,
    source: CredentialSource,
) -> ResolvedProviderAccount {
    ResolvedProviderAccount {
        id: ProviderAccountId::new(slug, name.clone()),
        secret: ProviderAccountSecret::ApiKey { key, host: None },
        source,
        identity: AccountIdentity::default(),
    }
}

fn stored_provider_account(
    slug: &str,
    (name, provider_account): (ProviderAccountName, StoredProviderAccount),
) -> ResolvedProviderAccount {
    ResolvedProviderAccount {
        id: ProviderAccountId::new(slug, name),
        secret: match provider_account.secret {
            StoredSecret::OAuth(tokens) => ProviderAccountSecret::OAuth(tokens),
            StoredSecret::ApiKey(credentials) => ProviderAccountSecret::ApiKey {
                key: credentials.api_key,
                host: credentials.host,
            },
        },
        source: CredentialSource::Stored,
        identity: provider_account.identity,
    }
}

/// Whether `provider_accounts` hold signed-in provider accounts and every one is lend only.
pub(crate) fn only_lend_only(provider_accounts: &[ProviderAccountSlot]) -> bool {
    provider_accounts
        .iter()
        .all(|slot| slot.local_provider_account().is_none())
        && provider_accounts
            .iter()
            .any(|slot| slot.lend_only && slot.provider_account.is_some())
}

/// Why `provider_accounts` give this machine no credential: every signed-in one is
/// lend only, or none is signed in.
pub(crate) fn no_local_provider_account_error(
    slug: &str,
    provider_accounts: &[ProviderAccountSlot],
) -> AgentError {
    match only_lend_only(provider_accounts) {
        true => AgentError::Config {
            message: format!(
                "every {slug} account here is lend only, so this machine's sessions have none to use; add another account or let this machine use one again"
            ),
        },
        false => no_provider_account_error(slug),
    }
}

pub(crate) fn no_provider_account_error(slug: &str) -> AgentError {
    if let Some(error) = unreadable_api_key(slug) {
        return AgentError::Config {
            message: format!("no usable credentials for '{slug}': {error}"),
        };
    }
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
pub fn parse_provider_account_overrides(
    specs: &str,
) -> Result<Vec<(String, ProviderAccountSelection)>, ProviderAccountOverrideError> {
    specs
        .split(OVERRIDE_LIST_SEPARATOR)
        .map(str::trim)
        .filter(|spec| !spec.is_empty())
        .map(parse_provider_account_override)
        .collect()
}

pub fn parse_provider_account_override(
    spec: &str,
) -> Result<(String, ProviderAccountSelection), ProviderAccountOverrideError> {
    let (provider, provider_account) = spec
        .split_once(OVERRIDE_SEPARATOR)
        .filter(|(provider, provider_account)| !provider.is_empty() && !provider_account.is_empty())
        .ok_or_else(|| ProviderAccountOverrideError::Shape(spec.to_owned()))?;
    let selection =
        provider_account
            .parse()
            .map_err(|source| ProviderAccountOverrideError::Name {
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
pub fn select_provider_account(
    dir: &StateDir,
    provider: &str,
    selection: &ProviderAccountSelection,
) -> Result<(), AgentError> {
    let _edits = lock_provider_account_edits(dir)?;
    if let ProviderAccountSelection::Pinned(name) = selection
        && ProvidersConfig::load()
            .get(provider)
            .is_some_and(|definition| {
                definition.accounts.iter().any(|provider_account| {
                    provider_account.lend_only && provider_account.name == name.as_str()
                })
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
/// `--account` pin on a renamed provider account, so its prompt cache stays warm.
pub(crate) fn follow_rename(provider: &str, from: &ProviderAccountName, to: &ProviderAccountName) {
    follow_override(provider, from, to);
    let state = POOLS.lock().unwrap().get(provider).cloned();
    if let Some(state) = state {
        state.follow(from.as_str(), to.as_str());
    }
}

fn follow_override(provider: &str, from: &ProviderAccountName, to: &ProviderAccountName) {
    if let Some(selection) = OVERRIDES.write().unwrap().get_mut(provider)
        && *selection == ProviderAccountSelection::Pinned(from.clone())
    {
        *selection = ProviderAccountSelection::Pinned(to.clone());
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

/// Refuses `provider`'s account `name` when `limits` block it. Limits name it
/// the way `--account` does, such as `anthropic:work`, or by the name `lent`
/// it has on the hub that lends it.
pub(crate) fn check_account(
    limits: &EffectiveLimits,
    provider: &str,
    name: impl fmt::Display,
    lent: Option<&ProviderAccountName>,
) -> Result<(), Blocked> {
    let part = LimitPart::ProviderAccount;
    let name = format!("{provider}:{name}");
    match lent {
        None => limits.check(part, &name),
        Some(lent) => limits.check_either(part, &format!("{provider}:{lent}"), Some(&name)),
    }
}

/// The provider account a subscription-only feature signs with: the pinned one when it
/// is a subscription, else the first signed-in subscription provider account.
pub fn oauth_provider_account(
    provider: &str,
    limits: Option<&EffectiveLimits>,
) -> Option<ResolvedProviderAccount> {
    provider_account_where(provider, limits, ResolvedProviderAccount::is_oauth)
}

/// The provider account a key-only feature, such as an image API, signs with: the
/// pinned one when it holds an API key, else the first that does.
pub fn api_key_provider_account(
    provider: &str,
    limits: Option<&EffectiveLimits>,
) -> Option<ResolvedProviderAccount> {
    provider_account_where(provider, limits, |provider_account| {
        provider_account.optional_api_key().is_some()
    })
}

fn provider_account_where(
    provider: &str,
    limits: Option<&EffectiveLimits>,
    accepts: impl Fn(&ResolvedProviderAccount) -> bool,
) -> Option<ResolvedProviderAccount> {
    provider_account_in(&slug_state(provider).ok()?.snapshot(), |account| {
        accepts(account) && limits.is_none_or(|limits| account.check(limits).is_ok())
    })
}

/// Why no account signs a request held to `limits`: they block `unlimited`,
/// which would without them, or else `missing`.
pub(crate) fn no_account(
    limits: &EffectiveLimits,
    unlimited: Option<ResolvedProviderAccount>,
    missing: AgentError,
) -> AgentError {
    unlimited
        .and_then(|account| account.check(limits).err())
        .map_or(missing, |blocked| Refusal::from(blocked).into())
}

/// Refuses `provider` when `limits` block every account of it that this
/// machine's sessions may sign with.
pub fn check_provider(provider: &str, limits: &EffectiveLimits) -> Result<(), Blocked> {
    if !limits.limits_part(LimitPart::ProviderAccount) {
        return Ok(());
    }
    slug_state(provider).map_or(Ok(()), |state| state.snapshot().check(limits, provider))
}

/// The refusal of the first account of `snapshot` that `limits` block.
pub(crate) fn blocked_account(
    snapshot: &PoolSnapshot,
    provider: &str,
    limits: &EffectiveLimits,
) -> Option<Blocked> {
    snapshot
        .provider_accounts
        .iter()
        .find_map(|slot| slot.check(limits, provider).err())
}

/// The pinned provider account of `snapshot` when `accepts` takes its credential, else
/// the first such provider account this machine's sessions may use.
fn provider_account_in(
    snapshot: &PoolSnapshot,
    accepts: impl Fn(&ResolvedProviderAccount) -> bool,
) -> Option<ResolvedProviderAccount> {
    let accepted = |slot: &ProviderAccountSlot| {
        slot.local_provider_account()
            .filter(|c| accepts(c))
            .cloned()
    };
    let pinned = match &snapshot.selection {
        ProviderAccountSelection::Pinned(name) => snapshot
            .provider_accounts
            .iter()
            .find(|slot| &slot.name == name)
            .and_then(accepted),
        ProviderAccountSelection::Auto => None,
    };
    pinned.or_else(|| snapshot.provider_accounts.iter().find_map(accepted))
}

/// Whether every provider account of the slug signed in here is lend only, so this
/// machine's sessions have none, for a check that never builds a provider.
pub fn lend_only_here(provider: &str) -> bool {
    slug_state(provider).is_ok_and(|state| only_lend_only(&state.snapshot().provider_accounts))
}

/// Whether the slug has a provider account this machine's sessions may sign with,
/// as stored and configured now, without building a provider. A keyless
/// provider always has one. The error names the `caudra auth login` to run,
/// or says every signed-in provider account is lend only.
pub fn require_provider_account(provider: &str) -> Result<(), AgentError> {
    check_local_provider_account(provider, &slug_state(provider)?.snapshot())
}

fn check_local_provider_account(provider: &str, snapshot: &PoolSnapshot) -> Result<(), AgentError> {
    if snapshot
        .provider_accounts
        .iter()
        .any(|slot| slot.local_provider_account().is_some())
    {
        return Ok(());
    }
    Err(no_local_provider_account_error(
        provider,
        &snapshot.provider_accounts,
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderAccountKind {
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
    /// A hub provider account with no lease while its hub is unreachable.
    HubUnreachable,
}

/// One provider account as `/providers` and `caudra auth status` list it.
#[derive(Debug, Clone)]
pub struct ProviderAccountStatus {
    pub name: String,
    /// The hub's own name for a provider account a hub lends, which listings show
    /// as `work (hub)`.
    pub hub_provider_account: Option<String>,
    /// The hub that lends it, by the hub's id.
    pub hub: Option<String>,
    pub kind: ProviderAccountKind,
    pub billing: Billing,
    pub fallback: bool,
    /// This machine's own sessions never use it.
    pub lend_only: bool,
    pub configured: bool,
    pub identity: AccountIdentity,
    /// Epoch milliseconds at which a login saved here stops working, when the
    /// provider said so or refused to renew it.
    pub login_ends_at: Option<u64>,
    pub masked_key: Option<String>,
    pub env_var: Option<String>,
    pub windows: Vec<QuotaWindow>,
    /// Epoch milliseconds of the latest quota reading, 0 when there is none.
    pub observed_at: u64,
    /// Epoch milliseconds of the latest reading with windows this process
    /// holds, 0 when there is none, which a block never moves.
    pub read_at: u64,
    pub blocked_until: Option<u64>,
    pub tier: ProviderAccountTier,
    pub left_percent: Option<u8>,
    pub tightest_window: Option<WindowKind>,
}

/// How near a login is to the end only a new sign-in moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginEnd {
    Soon { left_ms: u64 },
    Ended,
}

impl LoginEnd {
    /// `None` while `ends_at` is more than [`LOGIN_ENDS_SOON`] away.
    pub fn of(ends_at: u64, now_ms: u64) -> Option<Self> {
        match ends_at.saturating_sub(now_ms) {
            0 => Some(Self::Ended),
            left_ms if u128::from(left_ms) <= LOGIN_ENDS_SOON.as_millis() => {
                Some(Self::Soon { left_ms })
            }
            _ => None,
        }
    }
}

impl fmt::Display for LoginEnd {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self::Soon { left_ms } = self else {
            return formatter.write_str("login ended");
        };
        let hours = left_ms / MILLIS_PER_HOUR;
        formatter.write_str("sign in again within ")?;
        match (hours / HOURS_PER_DAY, hours) {
            (0, 0) => formatter.write_str("the hour"),
            (0, hours) => write!(formatter, "{hours}h"),
            (days, _) => write!(formatter, "{days}d"),
        }
    }
}

impl ProviderAccountStatus {
    pub fn login_end(&self, now_ms: u64) -> Option<LoginEnd> {
        LoginEnd::of(self.login_ends_at?, now_ms)
    }

    pub fn login_ended(&self) -> bool {
        self.login_end(now_millis()) == Some(LoginEnd::Ended)
    }

    /// Whether this process asks the provider for its quota: a subscription
    /// signed in here, which a Copilot token is as much as a login. A hub
    /// reads the provider accounts it lends.
    pub fn reads_own_quota(&self) -> bool {
        self.billing == Billing::Subscription
            && !self.login_ended()
            && !matches!(
                self.kind,
                ProviderAccountKind::HubSubscription
                    | ProviderAccountKind::HubKey
                    | ProviderAccountKind::HubUnreachable
                    | ProviderAccountKind::SignedOut
            )
    }

    /// The saved selection that pins it: a hub's provider account by its hub and the
    /// hub's own name, which keep naming it whatever name the pool gives it.
    pub fn pin(&self) -> Option<SavedSelection> {
        match (&self.hub, &self.hub_provider_account) {
            (Some(hub), Some(provider_account)) => Some(SavedSelection::Hub {
                hub: hub.clone(),
                provider_account: ProviderAccountName::new(provider_account).ok()?,
            }),
            _ => ProviderAccountName::new(&self.name)
                .ok()
                .map(|name| SavedSelection::Own(ProviderAccountSelection::Pinned(name))),
        }
    }
}

/// The provider account Auto gives a new conversation now.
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
    /// The selection comes from `--account` or `CAUDRA_ACCOUNT`.
    pub overridden: bool,
    pub strategy: SwitchStrategy,
    pub switch_below: u8,
    pub prefer_below: u8,
    /// The windows the thresholds watch, `None` for every window.
    pub windows: Option<Vec<QuotaWindowName>>,
    pub provider_accounts: Vec<ProviderAccountStatus>,
    /// The provider account Auto gives a new conversation now, for any model, `None`
    /// while no provider account is usable.
    pub next: Option<NextUp>,
}

/// Where every provider account of the slug stands, as of the latest readings.
pub fn pool_status(provider: &str, model_id: Option<&str>) -> Result<PoolStatus, AgentError> {
    pool_status_within(provider, model_id, None)
}

/// [`pool_status`], whose [`PoolStatus::next`] is a provider account `limits` allow.
pub(crate) fn pool_status_within(
    provider: &str,
    model_id: Option<&str>,
    limits: Option<&EffectiveLimits>,
) -> Result<PoolStatus, AgentError> {
    let state = slug_state(provider)?;
    if let Some(storage) = state.storage.as_ref() {
        state.health.reload_if_due(storage);
    }
    let snapshot = state.snapshot();
    let now_ms = now_millis();
    let model_id = model_id.unwrap_or_default();
    let healths: Vec<_> = snapshot
        .provider_accounts
        .iter()
        .map(|slot| state.health.get(slot.name.as_str()))
        .collect();
    let candidates: Vec<Candidate> = snapshot
        .provider_accounts
        .iter()
        .zip(&healths)
        .map(|(slot, health)| Candidate {
            name: slot.name.as_str(),
            billing: slot.billing(),
            fallback: slot.fallback,
            unusable: match login_ends_at(slot) {
                Some(end) if end <= now_ms => Some(Unusable::SignedOut),
                _ => state.unusable(slot, model_id, limits),
            },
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
        name: snapshot.provider_accounts[index].name.to_string(),
        exhausted,
    });
    let provider_accounts = snapshot
        .provider_accounts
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
            ProviderAccountStatus {
                name: slot.name.to_string(),
                hub_provider_account: slot
                    .hub
                    .as_ref()
                    .map(|lent| lent.provider_account.to_string()),
                hub: slot.hub.as_ref().map(|lent| lent.hub.clone()),
                kind: provider_account_kind(slot),
                billing: slot.billing(),
                fallback: slot.fallback,
                lend_only: slot.lend_only,
                configured: slot.configured,
                identity: slot
                    .provider_account
                    .as_ref()
                    .map(|provider_account| provider_account.identity.clone())
                    .unwrap_or_default(),
                login_ends_at: login_ends_at(slot),
                masked_key: slot
                    .provider_account
                    .as_ref()
                    .and_then(ResolvedProviderAccount::masked_key),
                env_var: slot.provider_account.as_ref().and_then(|provider_account| {
                    match &provider_account.source {
                        CredentialSource::Env(var) => Some(var.clone()),
                        CredentialSource::Stored
                        | CredentialSource::StoredAt(_)
                        | CredentialSource::Config
                        | CredentialSource::Hub { .. } => None,
                    }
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
        provider_accounts,
        next,
    })
}

fn login_ends_at(slot: &ProviderAccountSlot) -> Option<u64> {
    slot.provider_account
        .as_ref()?
        .oauth_tokens()?
        .login_ends_at()
}

fn provider_account_kind(slot: &ProviderAccountSlot) -> ProviderAccountKind {
    match (
        slot.provider_account.as_ref(),
        slot.hub.as_ref().map(|lent| lent.kind),
    ) {
        (None, Some(_)) => ProviderAccountKind::HubUnreachable,
        (Some(_), Some(HubProviderAccountKind::Subscription)) => {
            ProviderAccountKind::HubSubscription
        }
        (Some(_), Some(HubProviderAccountKind::ApiKey)) => ProviderAccountKind::HubKey,
        (Some(_), Some(HubProviderAccountKind::Keyless)) => ProviderAccountKind::Keyless,
        (None, None) => ProviderAccountKind::SignedOut,
        (Some(provider_account), None) => {
            match (&provider_account.secret, &provider_account.source) {
                (ProviderAccountSecret::OAuth(_), _) => ProviderAccountKind::Subscription,
                (ProviderAccountSecret::Keyless, _) => ProviderAccountKind::Keyless,
                (
                    ProviderAccountSecret::ApiKey { .. },
                    CredentialSource::Stored | CredentialSource::StoredAt(_),
                ) => ProviderAccountKind::StoredKey,
                (ProviderAccountSecret::ApiKey { .. }, CredentialSource::Env(_)) => {
                    ProviderAccountKind::EnvKey
                }
                (ProviderAccountSecret::ApiKey { .. }, CredentialSource::Config) => {
                    ProviderAccountKind::ConfigKey
                }
                (ProviderAccountSecret::ApiKey { .. }, CredentialSource::Hub { .. }) => {
                    ProviderAccountKind::HubKey
                }
            }
        }
    }
}

pub(crate) fn percent(left: f32) -> u8 {
    left.round().clamp(0.0, 100.0) as u8
}

/// Asks one provider account's provider for its quota, and records the windows it
/// reports so switching sees them.
pub async fn fetch_provider_account_usage(
    provider: &str,
    provider_account: &str,
    timeouts: Timeouts,
) -> Result<Option<ProviderUsage>, AgentError> {
    let state = slug_state(provider)?;
    let snapshot = state.snapshot();
    let resolved = snapshot
        .position(provider_account)
        .and_then(|index| snapshot.provider_accounts[index].provider_account.clone())
        .ok_or_else(|| AgentError::Config {
            message: format!("{provider} has no signed-in account named `{provider_account}`"),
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
            .observe(provider_account, QuotaSource::Usage, windows, now_millis());
        state.persist_health(row);
    }
    Ok(usage)
}

/// Tells the hub that lends `provider`'s `provider_account` the windows this process
/// holds of it again, however long ago they were read and whether or not
/// they moved, as after the hub restarted and forgot them. Does nothing
/// for a provider account no hub lends or with no windows.
pub fn report_reading_to_hub(provider: &str, provider_account: &str) -> Result<(), AgentError> {
    let state = slug_state(provider)?;
    if let Some(row) = state.health.reading(provider_account) {
        state.report_to_hub(&row);
    }
    Ok(())
}

/// Asks the provider for the usage limits of `provider_account` alone, outside
/// every pool, so nothing it answers reaches switching or persisted health.
/// `None` when the provider reports no quota.
pub async fn fetch_quota(
    provider_account: &ResolvedProviderAccount,
    timeouts: Timeouts,
) -> Result<Option<ProviderUsage>, AgentError> {
    create_for_provider_account(
        &provider_account.id.provider,
        provider_account,
        timeouts,
        &current(),
    )?
    .fetch_quota()
    .await
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::slice;

    use super::*;

    pub(crate) fn slot(
        provider_account: ResolvedProviderAccount,
        fallback: bool,
    ) -> ProviderAccountSlot {
        ProviderAccountSlot {
            hub: None,
            name: provider_account.id.name.clone(),
            provider_account: Some(provider_account),
            fallback,
            lend_only: false,
            configured: true,
        }
    }

    /// `slots` with `assignment` added as the hub provider account it is, signed in
    /// with `lease`, or with no credential while the hub lent none.
    pub(crate) fn with_hub_slot(
        mut slots: Vec<ProviderAccountSlot>,
        assignment: &HubAssignment,
        lease: Option<Lease>,
    ) -> Vec<ProviderAccountSlot> {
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
        provider_accounts: Vec<ProviderAccountSlot>,
        selection: ProviderAccountSelection,
    ) -> PoolSnapshot {
        PoolSnapshot {
            provider_accounts,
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
    use std::env;

    use caudra_config::limits::{Level, LevelOwner};
    use serde_json::{from_value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const SLUG: &str = "test-provider";
    const KEYLESS_SLUG: &str = "ollama";
    const PIN_SLUG: &str = "test-pin-follows-rename";
    const UNREAD_SLUG: &str = "tensorx";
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
    const TEAM_HUB: &str = "team-hub";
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

    fn definition(name: &str, variable: Option<&str>) -> ProviderAccountDef {
        ProviderAccountDef {
            name: name.to_owned(),
            api_key: variable.map(ApiKeySetting::env),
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

    fn names(slots: &[ProviderAccountSlot]) -> Vec<(String, bool)> {
        slots
            .iter()
            .map(|slot| (slot.name.to_string(), slot.provider_account.is_some()))
            .collect()
    }

    fn unique_var(label: &str) -> String {
        format!(
            "CAUDRA_TEST_PROVIDER_ACCOUNTS_{label}_{}",
            fastrand::u32(..)
        )
    }

    #[test]
    fn configured_provider_accounts_lead_and_stored_ones_follow() {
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
        let refused = check_local_provider_account(SLUG, &pool(slots)).unwrap_err();
        assert!(refused.to_string().contains(EVERY_LEND_ONLY), "{refused}");
    }

    #[test_case(&[WORK], true; "one_is_left")]
    #[test_case(&[WORK, PERSONAL], false; "none_is_left")]
    fn a_provider_is_refused_once_limits_block_each_account(blocked: &[&str], allowed: bool) {
        let slots = union(
            SLUG,
            &spec(&[], false, None),
            &[ProviderAccountDef {
                lend_only: true,
                ..definition(TEAM, None)
            }],
            vec![
                stored(TEAM, KEY, 1),
                stored(WORK, KEY, 2),
                stored(PERSONAL, OTHER_KEY, 3),
            ],
        );
        let blocked: Vec<String> = blocked
            .iter()
            .map(|name| format!("{SLUG}:{name}"))
            .collect();
        let limits = from_value(json!({"provider_accounts": {"except": blocked}})).unwrap();
        let level = Level::new(LevelOwner::Task(SLUG.to_owned()), limits).unwrap();
        let limits = EffectiveLimits::new(vec![Arc::new(level)]);
        assert_eq!(pool(slots).check(&limits, SLUG).is_ok(), allowed);
    }

    #[test]
    fn accounts_are_left_unread_where_nothing_limits_them() {
        check_provider(UNREAD_SLUG, &EffectiveLimits::default()).unwrap();
        assert!(!POOLS.lock().unwrap().contains_key(UNREAD_SLUG));
    }

    #[test]
    fn an_entry_whose_variable_is_unset_signs_in_with_its_saved_login() {
        let var = unique_var("UNSET");
        let slots = union(
            SLUG,
            &spec(&[], false, None),
            &[definition(WORK, Some(&var))],
            vec![stored(WORK, OTHER_KEY, 1)],
        );

        assert_eq!(names(&slots), vec![(WORK.into(), true)]);
        assert_eq!(
            slots[0].provider_account.as_ref().unwrap().source,
            CredentialSource::Stored
        );
    }

    #[test_case("", CredentialSource::Stored ; "disabled_keeps_the_login")]
    #[test_case(KEY, CredentialSource::Config ; "written_key_wins")]
    fn an_entry_key_takes_the_place_of_its_saved_login(api_key: &str, source: CredentialSource) {
        let slots = union(
            SLUG,
            &spec(&[], false, None),
            &[ProviderAccountDef {
                api_key: Some(ApiKeySetting::from(api_key.to_owned())),
                ..definition(WORK, None)
            }],
            vec![stored(WORK, OTHER_KEY, 1)],
        );

        assert_eq!(names(&slots), vec![(WORK.into(), true)]);
        assert_eq!(slots[0].provider_account.as_ref().unwrap().source, source);
    }

    #[test_case(true, vec![("default".into(), true)] ; "keyless_provider")]
    #[test_case(false, vec![] ; "keyed_provider")]
    fn keyless_providers_get_one_provider_account(keyless: bool, expected: Vec<(String, bool)>) {
        let slots = union(SLUG, &spec(&[], keyless, None), &[], Vec::new());
        assert_eq!(names(&slots), expected);
    }

    #[test]
    fn a_keyless_provider_always_has_a_provider_account() {
        assert!(require_provider_account(KEYLESS_SLUG).is_ok());
    }

    #[test_case(ENV_PROVIDER_ACCOUNT, true ; "env")]
    #[test_case("env-2", true ; "numbered_env")]
    #[test_case(CONFIG_PROVIDER_ACCOUNT, true ; "config")]
    #[test_case(KEYLESS_PROVIDER_ACCOUNT, true ; "keyless")]
    #[test_case(KEYLESS_ALTERNATE, true ; "keyless_alternate")]
    #[test_case("env-work", false ; "env_prefixed_name")]
    #[test_case("environment", false ; "longer_name")]
    #[test_case("work", false ; "stored")]
    fn implicit_names_are_told_from_stored_ones(name: &str, implicit: bool) {
        assert_eq!(implicit_provider_account(name), implicit);
    }

    #[test_case("anthropic:team", "anthropic", "team" ; "pinned")]
    #[test_case("openai:auto", "openai", "auto" ; "auto")]
    fn overrides_parse(spec: &str, provider: &str, selection: &str) {
        let parsed = parse_provider_account_overrides(spec).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, provider);
        assert_eq!(parsed[0].1.to_string(), selection);
    }

    #[test]
    fn overrides_take_lists() {
        assert_eq!(
            parse_provider_account_overrides("anthropic:team, openai:auto")
                .unwrap()
                .len(),
            2
        );
    }

    #[test_case("anthropic" ; "no_separator")]
    #[test_case(":team" ; "no_provider")]
    #[test_case("anthropic:" ; "no_provider_account")]
    fn malformed_overrides_are_refused(spec: &str) {
        assert_eq!(
            parse_provider_account_overrides(spec),
            Err(ProviderAccountOverrideError::Shape(spec.to_owned()))
        );
    }

    fn key_slot(name: &str, key: &str) -> ProviderAccountSlot {
        test_support::slot(stored_provider_account(SLUG, stored(name, key, 1)), false)
    }

    fn login_slot(name: &str, subject: &str) -> ProviderAccountSlot {
        let provider_account = StoredProviderAccount {
            secret: StoredSecret::OAuth(caudra_storage::auth::OAuthTokens {
                access: name.to_owned(),
                refresh: name.to_owned(),
                expires: u64::MAX,
                refresh_expires: None,
                account_id: None,
            }),
            identity: AccountIdentity {
                subject: Some(subject.to_owned()),
                ..AccountIdentity::default()
            },
            created_at: 1,
        };
        test_support::slot(
            stored_provider_account(
                SLUG,
                (ProviderAccountName::new(name).unwrap(), provider_account),
            ),
            false,
        )
    }

    fn pool(provider_accounts: Vec<ProviderAccountSlot>) -> PoolSnapshot {
        test_support::snapshot(provider_accounts, ProviderAccountSelection::Auto)
    }

    fn lend_only(slot: ProviderAccountSlot) -> ProviderAccountSlot {
        ProviderAccountSlot {
            lend_only: true,
            ..slot
        }
    }

    fn has_key(provider_account: &ResolvedProviderAccount) -> bool {
        provider_account.optional_api_key().is_some()
    }

    #[test_case(login_slot, ResolvedProviderAccount::is_oauth ; "a_subscription")]
    #[test_case(key_slot, has_key ; "an_api_key")]
    fn a_feature_never_signs_with_a_lend_only_provider_account(
        slot: fn(&str, &str) -> ProviderAccountSlot,
        accepts: fn(&ResolvedProviderAccount) -> bool,
    ) {
        let pinned = test_support::snapshot(
            vec![lend_only(slot(WORK, ALICE)), slot(PERSONAL, BOB)],
            ProviderAccountSelection::Pinned(ProviderAccountName::new(WORK).unwrap()),
        );

        let chosen = provider_account_in(&pinned, accepts)
            .map(|provider_account| provider_account.id.name.to_string());

        assert_eq!(chosen.as_deref(), Some(PERSONAL));
        assert!(provider_account_in(&pool(vec![lend_only(slot(WORK, ALICE))]), accepts).is_none());
    }

    #[test_case(vec![key_slot(WORK, KEY)], None ; "a_usable_provider_account")]
    #[test_case(vec![lend_only(key_slot(WORK, KEY)), key_slot(PERSONAL, OTHER_KEY)], None ; "one_usable_beside_a_lend_only_one")]
    #[test_case(vec![lend_only(key_slot(WORK, KEY))], Some(EVERY_LEND_ONLY) ; "only_lend_only")]
    #[test_case(Vec::new(), Some(NO_CREDENTIALS) ; "none")]
    fn this_machine_needs_a_provider_account_it_may_use(
        provider_accounts: Vec<ProviderAccountSlot>,
        refusal: Option<&str>,
    ) {
        let refused = check_local_provider_account(SLUG, &pool(provider_accounts))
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
    #[test_case(vec![login_slot(PERSONAL, ALICE)], vec![login_slot(PERSONAL, ALICE), login_slot(WORK, ALICE)], &[] ; "a_provider_account_that_stayed_is_not_renamed")]
    #[test_case(vec![key_slot(PERSONAL, KEY), signed_out(WORK)], vec![key_slot(WORK, KEY)], &[(PERSONAL, WORK)] ; "a_listed_signed_out_name_is_filled")]
    #[test_case(vec![key_slot(PERSONAL, KEY)], vec![signed_out(PERSONAL), key_slot(WORK, KEY)], &[(PERSONAL, WORK)] ; "the_old_name_may_stay_listed")]
    fn a_renamed_provider_account_is_found_by_what_it_is(
        before: Vec<ProviderAccountSlot>,
        after: Vec<ProviderAccountSlot>,
        expected: &[(&str, &str)],
    ) {
        let expected: Vec<(ProviderAccountName, ProviderAccountName)> = expected
            .iter()
            .map(|(from, to)| (name(from), name(to)))
            .collect();
        assert_eq!(renamed(&pool(before), &pool(after)), expected);
    }

    fn name(name: &str) -> ProviderAccountName {
        ProviderAccountName::new(name).unwrap()
    }

    fn signed_out(name: &str) -> ProviderAccountSlot {
        ProviderAccountSlot {
            provider_account: None,
            ..key_slot(name, KEY)
        }
    }

    /// Another process renamed the provider account onto a name listed
    /// signed out: this process's pool follows it at its next read, with the
    /// `--account` pin on it.
    #[test]
    fn a_rename_another_process_made_carries_the_process_pin() {
        let slug = format!("{PIN_SLUG}-elsewhere");
        let pinned_personal = |provider_accounts| PoolSnapshot {
            overridden: true,
            ..test_support::snapshot(
                provider_accounts,
                ProviderAccountSelection::Pinned(name(PERSONAL)),
            )
        };
        set_process_selection(
            &slug,
            Some(ProviderAccountSelection::Pinned(name(PERSONAL))),
        );
        let factory: ProviderFactory = Arc::new(|_, _| {
            Err(AgentError::Config {
                message: String::new(),
            })
        });
        let state = SlugState::fixed(
            &slug,
            factory,
            pinned_personal(vec![key_slot(PERSONAL, KEY), signed_out(WORK)]),
        );

        state.replace_snapshot(pinned_personal(vec![key_slot(WORK, KEY)]));

        assert_eq!(
            state.snapshot().selection,
            ProviderAccountSelection::Pinned(name(WORK))
        );
        assert_eq!(
            OVERRIDES.write().unwrap().remove(&slug),
            Some(ProviderAccountSelection::Pinned(name(WORK)))
        );
    }

    fn assignment(provider_account: &str, kind: HubProviderAccountKind) -> HubAssignment {
        HubAssignment {
            hub: HUB.to_owned(),
            provider: SLUG.to_owned(),
            provider_account: ProviderAccountName::new(provider_account).unwrap(),
            kind,
        }
    }

    fn lent_key(_: &HubAssignment) -> Option<Lease> {
        Some(Lease::ApiKey {
            key: KEY.to_owned(),
            host: None,
        })
    }

    /// A hub provider account joins the pool under a name of its own, numbered past
    /// any provider account that holds it, and names the hub's provider account to show.
    #[test]
    fn a_hub_provider_account_never_takes_a_local_name() {
        let mut slots = vec![key_slot(WORK, KEY), key_slot(WORK_HUB, OTHER_KEY)];

        add_hub_slots(
            &mut slots,
            SLUG,
            &[assignment(WORK, HubProviderAccountKind::ApiKey)],
            None,
            lent_key,
        );

        let added = slots.last().unwrap();
        assert_eq!(added.name.as_str(), WORK_HUB_NUMBERED);
        assert_eq!(provider_account_kind(added), ProviderAccountKind::HubKey);
        assert_eq!(
            added
                .provider_account
                .as_ref()
                .map(|provider_account| &provider_account.source),
            Some(&CredentialSource::Hub {
                hub: HUB.to_owned(),
                provider_account: ProviderAccountName::new(WORK).unwrap(),
            })
        );
    }

    /// While the hub is unreachable and nothing is held, the provider account stays
    /// listed with no credential, so routing passes over it to the local
    /// provider accounts.
    #[test]
    fn a_hub_provider_account_with_no_lease_reads_unreachable() {
        let mut slots = vec![key_slot(PERSONAL, KEY)];

        add_hub_slots(
            &mut slots,
            SLUG,
            &[assignment(WORK, HubProviderAccountKind::Subscription)],
            None,
            |_| None,
        );

        assert_eq!(
            names(&slots),
            vec![(PERSONAL.into(), true), (WORK_HUB.into(), false)]
        );
        assert_eq!(
            provider_account_kind(&slots[1]),
            ProviderAccountKind::HubUnreachable
        );
    }

    /// A keyless provider the hub defined needs nothing lent, so its
    /// provider account signs in while the hub is unreachable too.
    #[test]
    fn a_keyless_hub_provider_account_signs_in_with_no_lease() {
        let mut slots = Vec::new();

        add_hub_slots(
            &mut slots,
            SLUG,
            &[assignment(WORK, HubProviderAccountKind::Keyless)],
            None,
            |_| None,
        );

        assert_eq!(names(&slots), vec![(WORK_HUB.into(), true)]);
        assert_eq!(
            provider_account_kind(&slots[0]),
            ProviderAccountKind::Keyless
        );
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
            &[assignment(WORK, HubProviderAccountKind::ApiKey)],
            None,
            lent_key,
        );

        slots.retain(|slot| takes_source(slot, allowed.as_deref()));

        let kept: Vec<&str> = slots.iter().map(|slot| slot.name.as_str()).collect();
        assert_eq!(kept, expected);
    }

    /// A pin of a hub provider account is saved by its hub and the hub's own name,
    /// so a local provider account that later takes the name the hub provider account showed
    /// never inherits it: the pin moves with the hub provider account to its new
    /// name.
    #[test]
    fn a_hub_pin_survives_a_colliding_local_name() {
        let hub_pin = SavedSelection::Hub {
            hub: HUB.to_owned(),
            provider_account: ProviderAccountName::new(WORK).unwrap(),
        };
        let pool = |local: &[&str]| {
            let mut slots: Vec<ProviderAccountSlot> =
                local.iter().map(|name| key_slot(name, OTHER_KEY)).collect();
            add_hub_slots(
                &mut slots,
                SLUG,
                &[assignment(WORK, HubProviderAccountKind::ApiKey)],
                None,
                lent_key,
            );
            slots
        };
        let before = pool(&[PERSONAL]);
        let pinned = before.last().unwrap().name.clone();
        assert_eq!(pinned.as_str(), WORK_HUB);

        let after = pool(&[PERSONAL, WORK_HUB]);

        let ProviderAccountSelection::Pinned(now) = resolve(hub_pin, &after, None) else {
            panic!("the hub pin read as automatic");
        };
        assert_eq!(now.as_str(), WORK_HUB_NUMBERED);
        let slot = after.iter().find(|slot| slot.name == now).unwrap();
        assert!(slot.hub.is_some());
    }

    fn hub_rename(to: &str, slot: Option<&str>) -> HubRename {
        let name = |name: &str| ProviderAccountName::new(name).unwrap();
        HubRename {
            hub: HUB.to_owned(),
            provider: SLUG.to_owned(),
            from: name(WORK),
            to: name(to),
            slot: slot.map(name),
        }
    }

    /// A hub's rename moves the slot from the name the loaded pool gave it,
    /// or else the name it would have had among the others, to the name it
    /// has now, and a rename of an account the pool does not list moves none.
    #[test_case(&[PERSONAL], TEAM, None, Some((WORK_HUB, TEAM_HUB)) ; "named_as_it_would_be")]
    #[test_case(&[PERSONAL, WORK_HUB], TEAM, None, Some((WORK_HUB_NUMBERED, TEAM_HUB)) ; "numbered_as_it_would_be")]
    #[test_case(&[PERSONAL], TEAM, Some(WORK_HUB_NUMBERED), Some((WORK_HUB_NUMBERED, TEAM_HUB)) ; "named_as_the_pool_had_it")]
    #[test_case(&[PERSONAL], BOB, None, None ; "not_listed")]
    fn a_hub_rename_moves_its_slot(
        local: &[&str],
        to: &str,
        slot: Option<&str>,
        expected: Option<(&str, &str)>,
    ) {
        let mut slots: Vec<ProviderAccountSlot> =
            local.iter().map(|name| key_slot(name, OTHER_KEY)).collect();
        add_hub_slots(
            &mut slots,
            SLUG,
            &[assignment(TEAM, HubProviderAccountKind::ApiKey)],
            None,
            lent_key,
        );

        let moved = renamed_slot(&slots, &hub_rename(to, slot));

        assert_eq!(
            moved
                .as_ref()
                .map(|(before, after)| (before.as_str(), after.as_str())),
            expected
        );
    }

    /// A pin of the hub's renamed account follows it, and any other pin
    /// stays.
    #[test_case(SavedSelection::Hub { hub: HUB.to_owned(), provider_account: ProviderAccountName::new(WORK).unwrap() }, SavedSelection::Hub { hub: HUB.to_owned(), provider_account: ProviderAccountName::new(TEAM).unwrap() } ; "the_renamed_account")]
    #[test_case(SavedSelection::Hub { hub: HUB.to_owned(), provider_account: ProviderAccountName::new(PERSONAL).unwrap() }, SavedSelection::Hub { hub: HUB.to_owned(), provider_account: ProviderAccountName::new(PERSONAL).unwrap() } ; "another_hub_account")]
    #[test_case(SavedSelection::Own(ProviderAccountSelection::Pinned(ProviderAccountName::new(WORK).unwrap())), SavedSelection::Own(ProviderAccountSelection::Pinned(ProviderAccountName::new(WORK).unwrap())) ; "an_own_account_of_the_same_name")]
    fn a_hub_rename_moves_only_its_own_pin(saved: SavedSelection, expected: SavedSelection) {
        let state = TempDir::new().unwrap();
        let dir = StateDir::from_path(state.path().to_path_buf());
        persist_saved_selection(&dir, SLUG, &saved).unwrap();

        repin_hub_provider_account(&dir, &hub_rename(TEAM, None)).unwrap();

        assert_eq!(read_saved_selection(&dir, SLUG), expected);
    }

    /// A local pin keeps its name from a hub provider account, so the hub provider account
    /// never takes the pin of a local provider account gone from the pool.
    #[test]
    fn a_hub_provider_account_never_takes_a_local_pins_name() {
        let mut slots = vec![key_slot(PERSONAL, KEY)];
        let pinned = ProviderAccountName::new(WORK_HUB).unwrap();

        add_hub_slots(
            &mut slots,
            SLUG,
            &[assignment(WORK, HubProviderAccountKind::ApiKey)],
            Some(&pinned),
            lent_key,
        );

        assert_eq!(slots.last().unwrap().name.as_str(), WORK_HUB_NUMBERED);
    }

    #[test]
    fn a_hub_pin_reads_automatic_once_the_hub_provider_account_is_gone() {
        let hub_pin = SavedSelection::Hub {
            hub: HUB.to_owned(),
            provider_account: ProviderAccountName::new(WORK).unwrap(),
        };

        assert_eq!(
            resolve(hub_pin, &[key_slot(PERSONAL, KEY)], None),
            ProviderAccountSelection::Auto
        );
    }

    /// A pin a stopped rename left on the old name reads the new one, while
    /// a pin the pool still lists, or another rename, keeps it.
    #[test_case(PERSONAL, &[WORK], WORK ; "a_pin_on_the_renamed_account_reads_its_new_name")]
    #[test_case(PERSONAL, &[PERSONAL, WORK], PERSONAL ; "a_pin_the_pool_still_lists_stays")]
    #[test_case(TEAM, &[WORK], TEAM ; "a_pin_on_another_account_stays")]
    fn a_pin_follows_a_rename_that_has_not_finished(pinned: &str, listed: &[&str], expected: &str) {
        let name = |name: &str| ProviderAccountName::new(name).unwrap();
        let renaming = PendingRename {
            provider: SLUG.to_owned(),
            from: name(PERSONAL),
            to: name(WORK),
        };
        let slots: Vec<ProviderAccountSlot> =
            listed.iter().map(|listed| key_slot(listed, KEY)).collect();

        let resolved = resolve(
            SavedSelection::Own(ProviderAccountSelection::Pinned(name(pinned))),
            &slots,
            Some(&renaming),
        );

        assert_eq!(resolved, ProviderAccountSelection::Pinned(name(expected)));
    }

    #[test_case(PERSONAL, WORK ; "a_pin_on_the_provider_account_follows_it")]
    #[test_case(TEAM, TEAM ; "a_pin_on_another_provider_account_stays")]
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
