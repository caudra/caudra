//! The provider every slug resolves to: it sends each conversation lineage to
//! one provider account of the slug's pool and keeps it there while its prompt cache is
//! warm, moving it only at a cold point or when the provider account runs out.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::mem;
use std::sync::Arc;
use std::time::{Duration, Instant};

use flume::Sender;
use futures::future::join_all;
use serde_json::Value;
use tracing::{info, warn};

use super::across::{self, CrossRoute, Departure};
use super::health::{
    BLOCKED_BILLING, BLOCKED_RATE_LIMITED, ProviderAccountHealth, QUOTA_STALE, QuotaSource,
};
use super::policy::{
    self, Assessment, Candidate, Decision, Lineage, NoProviderAccountReason, PolicyInput,
    Selection, Unusable,
};
use super::registry::{
    PoolSnapshot, SlugState, blocked_account, no_local_provider_account_error,
    no_provider_account_error, only_lend_only, percent, slug_state,
};
use super::resolved::{CredentialSource, ResolvedProviderAccount, SourceKind};
use super::route::{
    Failover, ProviderAccountAlternative, ProviderAccountExhaustion, ProviderAccountSwitch,
    ProviderAccountTier, RefusedProviderAccount, Reroute, RoutedProviderAccount, SwitchReason,
};
use crate::AgentError;
use crate::model::{Billing, Model, ModelInfo, TokenUsage};
use crate::model_data::{Current, current};
use crate::provider::{BoxFuture, CacheWarm, Provider, RefusedRequest, WireRequest};
use crate::providers::Timeouts;
use crate::types::{
    CacheKey, Message, ProviderEvent, ProviderUsage, ReasoningTransport, RequestOptions,
    StreamResponse,
};
use caudra_config::limits::{EffectiveLimits, Refusal as SpaceRefusal};
use caudra_config::spaces::{SpaceContext, SpaceView};
use caudra_storage::provider_accounts::ProviderAccountSelection;

/// A rate limit this short waits on the same provider account, which keeps its cache.
pub(crate) const MAX_SAME_PROVIDER_ACCOUNT_WAIT: Duration = Duration::from_secs(30);
/// How long a cache lives where the provider does not say.
pub(crate) const UNKNOWN_CACHE_IDLE: Duration = Duration::from_secs(60 * 60);
/// A billing refusal parks the provider account this long before it is tried again.
const BILLING_BLOCK: Duration = Duration::from_secs(60 * 60);
const LINEAGE_EVICT_IDLE: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_LINEAGES: usize = 1024;
const LINEAGE_SEPARATOR: char = '/';
const STATUS_RATE_LIMITED: u16 = 429;
const STATUS_PAYMENT_REQUIRED: u16 = 402;
const STATUS_UNAUTHORIZED: u16 = 401;
const STATUS_FORBIDDEN: u16 = 403;
const STATUS_NOT_FOUND: u16 = 404;
const XAI_SLUG: &str = "xai";
const EVENT_PROVIDER_ACCOUNT_SWITCHED: &str = "account_switched";
const EVENT_PROVIDER_ACCOUNT_FAILOVER: &str = "account_failover";
const EVENT_PROVIDER_REROUTED: &str = "provider_rerouted";
/// Below this share of its tightest window a provider account is not warmed.
const MIN_WARM_LEFT_PERCENT: u8 = 10;
const WARM_PROVIDER_ACCOUNT_LOW: &str =
    "the provider account is too low on quota to warm its cache";

/// What the router remembers about one conversation's last request.
struct LineageState {
    provider_account: String,
    model: String,
    system_hash: u64,
    messages: usize,
    used_at: Instant,
    prompt_tokens: u32,
    /// The provider account was renamed since the last request, which reports it.
    followed: bool,
}

#[derive(Default)]
pub(crate) struct Lineages {
    map: HashMap<String, LineageState>,
}

impl Lineages {
    fn insert(&mut self, key: String, state: LineageState) -> Option<LineageState> {
        if self.map.len() >= MAX_LINEAGES {
            self.map
                .retain(|_, lineage| lineage.used_at.elapsed() < LINEAGE_EVICT_IDLE);
        }
        if self.map.len() >= MAX_LINEAGES
            && let Some(oldest) = self
                .map
                .iter()
                .min_by_key(|(_, lineage)| lineage.used_at)
                .map(|(key, _)| key.clone())
        {
            self.map.remove(&oldest);
        }
        self.map.insert(key, state)
    }

    /// A subagent's lineage is its session's key with the task appended.
    fn parent_provider_account(&self, key: &str) -> Option<String> {
        let (parent, _) = key.rsplit_once(LINEAGE_SEPARATOR)?;
        self.map
            .get(parent)
            .map(|lineage| lineage.provider_account.clone())
    }

    /// Conversations on `from` stay on it under its new name `to`.
    pub(crate) fn follow(&mut self, from: &str, to: &str) {
        for lineage in self.map.values_mut() {
            if lineage.provider_account == from {
                lineage.provider_account = to.to_owned();
                lineage.followed = true;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn age(&mut self, key: &str, by: Duration) {
        if let Some(lineage) = self.map.get_mut(key) {
            lineage.used_at -= by;
        }
    }
}

/// Where a lineage stands before a request, owned so no lock is held.
enum Standing {
    New { parent: Option<String> },
    Cold { current: String, prompt_tokens: u32 },
    Warm { current: String, prompt_tokens: u32 },
}

impl Standing {
    fn current(&self) -> Option<&str> {
        match self {
            Self::New { .. } => None,
            Self::Cold { current, .. } | Self::Warm { current, .. } => Some(current),
        }
    }

    fn prompt_tokens(&self) -> u32 {
        match self {
            Self::New { .. } => 0,
            Self::Cold { prompt_tokens, .. } | Self::Warm { prompt_tokens, .. } => *prompt_tokens,
        }
    }

    fn lineage(&self) -> Lineage<'_> {
        match self {
            Self::New { parent } => Lineage::New {
                parent: parent.as_deref(),
            },
            Self::Cold { current, .. } => Lineage::Cold { current },
            Self::Warm { current, .. } => Lineage::Warm { current },
        }
    }
}

/// The provider account a request resolved to.
struct Routed {
    index: usize,
    provider_account: ResolvedProviderAccount,
    switch: Option<SwitchReason>,
}

pub struct RoutedProvider {
    state: Arc<SlugState>,
    timeouts: Timeouts,
    model_data: Arc<Current>,
}

impl RoutedProvider {
    /// Fails when the slug has no signed-in provider account, so a provider with no
    /// credential reads as unavailable just as before provider accounts existed.
    pub(crate) fn new(slug: &str, timeouts: Timeouts) -> Result<Self, AgentError> {
        Self::with_state(slug_state(slug)?, timeouts)
    }

    pub(crate) fn with_state(
        state: Arc<SlugState>,
        timeouts: Timeouts,
    ) -> Result<Self, AgentError> {
        let router = Self {
            state,
            timeouts,
            model_data: current(),
        };
        let snapshot = router.state.snapshot();
        let provider_account = router
            .preferred(&snapshot, "", None)
            .map(|routed| routed.provider_account)
            .or_else(|_| {
                snapshot
                    .provider_accounts
                    .iter()
                    .find_map(|slot| slot.local_provider_account().cloned())
                    .ok_or_else(|| {
                        no_local_provider_account_error(
                            &router.state.slug,
                            &snapshot.provider_accounts,
                        )
                    })
            })?;
        router
            .state
            .instance(&provider_account, timeouts, &router.model_data)?;
        Ok(router)
    }
}

impl SlugState {
    fn healths(&self, snapshot: &PoolSnapshot) -> Vec<ProviderAccountHealth> {
        snapshot
            .provider_accounts
            .iter()
            .map(|slot| self.health.get(slot.name.as_str()))
            .collect()
    }

    fn candidates<'s>(
        &self,
        snapshot: &'s PoolSnapshot,
        healths: &'s [ProviderAccountHealth],
        model_id: &str,
        limits: Option<&EffectiveLimits>,
    ) -> Vec<Candidate<'s>> {
        snapshot
            .provider_accounts
            .iter()
            .zip(healths)
            .map(|(slot, health)| Candidate {
                name: slot.name.as_str(),
                billing: slot.billing(),
                fallback: slot.fallback,
                unusable: self.unusable(slot, model_id, limits),
                windows: &health.windows,
                blocked_until: health.blocked_until,
            })
            .collect()
    }

    fn decide(
        &self,
        snapshot: &PoolSnapshot,
        model_id: &str,
        limits: Option<&EffectiveLimits>,
        lineage: Lineage<'_>,
        now_ms: u64,
    ) -> Decision {
        let healths = self.healths(snapshot);
        let candidates = self.candidates(snapshot, &healths, model_id, limits);
        policy::decide(&PolicyInput {
            candidates: &candidates,
            selection: self
                .pinned(snapshot, limits)
                .map_or(Selection::Auto, |name| Selection::Pinned(name.as_str())),
            strategy: snapshot.strategy,
            thresholds: snapshot.thresholds,
            watched: snapshot.watched.as_deref(),
            model_id,
            lineage,
            now_ms,
        })
    }

    /// A new task inherits its parent. A resumed one has an account of its own;
    /// warm and cold requests agree on whether that account has any way out.
    pub(super) fn exhausted_task_account(
        &self,
        key: &CacheKey,
        model_id: &str,
        limits: Option<&EffectiveLimits>,
        now_ms: u64,
    ) -> Option<ProviderAccountHealth> {
        let snapshot = self.snapshot();
        let standing = {
            let lineages = self.lineages.lock().unwrap();
            match lineages.map.get(key.as_str()) {
                Some(task) => Standing::Cold {
                    current: task.provider_account.clone(),
                    prompt_tokens: task.prompt_tokens,
                },
                None => Standing::New {
                    parent: lineages.parent_provider_account(key.as_str()),
                },
            }
        };
        let Decision::Use {
            index,
            exhausted: true,
            ..
        } = self.decide(&snapshot, model_id, limits, standing.lineage(), now_ms)
        else {
            return None;
        };
        Some(
            self.health
                .get(snapshot.provider_accounts[index].name.as_str()),
        )
    }
}

impl RoutedProvider {
    /// The provider account's tier and headroom, whether or not it is usable.
    fn assess(
        &self,
        snapshot: &PoolSnapshot,
        index: usize,
        model_id: &str,
        now_ms: u64,
    ) -> (ProviderAccountHealth, Assessment) {
        let slot = &snapshot.provider_accounts[index];
        let health = self.state.health.get(slot.name.as_str());
        let assessment = policy::assess(
            &Candidate {
                name: slot.name.as_str(),
                billing: slot.billing(),
                fallback: slot.fallback,
                unusable: None,
                windows: &health.windows,
                blocked_until: health.blocked_until,
            },
            snapshot.thresholds,
            snapshot.watched.as_deref(),
            model_id,
            now_ms,
        );
        (health, assessment)
    }

    fn resolve(
        &self,
        snapshot: &PoolSnapshot,
        decision: Decision,
        model_id: &str,
        limits: Option<&EffectiveLimits>,
    ) -> Result<Routed, AgentError> {
        let slug = &self.state.slug;
        match decision {
            Decision::Use { index, switch, .. } => {
                let provider_account = snapshot.provider_accounts[index]
                    .local_provider_account()
                    .cloned()
                    .ok_or_else(|| {
                        no_local_provider_account_error(slug, &snapshot.provider_accounts)
                    })?;
                Ok(Routed {
                    index,
                    provider_account,
                    switch,
                })
            }
            Decision::NoProviderAccount { reason } => {
                Err(no_route_error(slug, snapshot, reason, model_id, limits))
            }
        }
    }

    /// The provider account a request with no lineage goes to.
    fn preferred(
        &self,
        snapshot: &PoolSnapshot,
        model_id: &str,
        limits: Option<&EffectiveLimits>,
    ) -> Result<Routed, AgentError> {
        let decision = self.state.decide(
            snapshot,
            model_id,
            limits,
            Lineage::New { parent: None },
            self.state.now_ms(),
        );
        self.resolve(snapshot, decision, model_id, limits)
    }

    fn preferred_instance(
        &self,
        model_id: &str,
        space: Option<&SpaceContext>,
    ) -> Result<Arc<dyn Provider>, AgentError> {
        let snapshot = self.state.snapshot();
        let view = space.map(SpaceContext::held);
        let limits = view.as_deref().map(SpaceView::limits);
        let routed = self.preferred(&snapshot, model_id, limits)?;
        self.state
            .instance(&routed.provider_account, self.timeouts, &self.model_data)
    }

    fn checked_route(
        &self,
        snapshot: &PoolSnapshot,
        model: &Model,
        opts: &RequestOptions,
        limits: Option<&EffectiveLimits>,
        lineage: Lineage<'_>,
        now_ms: u64,
    ) -> Result<(Routed, Arc<dyn Provider>), AgentError> {
        let decision = self
            .state
            .decide(snapshot, &model.id, limits, lineage, now_ms);
        let routed = self.resolve(snapshot, decision, &model.id, limits)?;
        let instance =
            self.state
                .instance(&routed.provider_account, self.timeouts, &self.model_data)?;
        if opts.output.is_some()
            && let Some(message) = instance.refuses(model, opts)
        {
            return Err(AgentError::Config { message });
        }
        Ok((routed, instance))
    }

    fn standing(
        &self,
        key: Option<&str>,
        model: &Model,
        system_hash: u64,
        messages: usize,
    ) -> Standing {
        let Some(key) = key else {
            return Standing::New { parent: None };
        };
        let (current, model_id, hash, count, used_at, prompt_tokens) = {
            let lineages = self.state.lineages.lock().unwrap();
            match lineages.map.get(key) {
                None => {
                    return Standing::New {
                        parent: lineages.parent_provider_account(key),
                    };
                }
                Some(lineage) => (
                    lineage.provider_account.clone(),
                    lineage.model.clone(),
                    lineage.system_hash,
                    lineage.messages,
                    lineage.used_at,
                    lineage.prompt_tokens,
                ),
            }
        };
        let snapshot = self.state.snapshot();
        let ttl = snapshot
            .position(&current)
            .and_then(|index| snapshot.provider_accounts[index].local_provider_account())
            .and_then(|provider_account| {
                self.state
                    .instance(provider_account, self.timeouts, &self.model_data)
                    .ok()
            })
            .and_then(|instance| instance.prompt_cache_ttl(model))
            .unwrap_or(UNKNOWN_CACHE_IDLE);
        let cold = model_id != model.id
            || hash != system_hash
            || messages < count
            || used_at.elapsed() >= ttl;
        if cold {
            Standing::Cold {
                current,
                prompt_tokens,
            }
        } else {
            Standing::Warm {
                current,
                prompt_tokens,
            }
        }
    }

    /// The provider account the conversation's lineage is on and its provider, while
    /// it has quota to spare for a warm. A warm never reroutes, fails over, or
    /// switches.
    fn warm_target(
        &self,
        model: &Model,
        cache_key: Option<&CacheKey>,
    ) -> Option<(Arc<dyn Provider>, RoutedProviderAccount)> {
        let name = self
            .state
            .lineages
            .lock()
            .ok()?
            .map
            .get(cache_key?.as_str())?
            .provider_account
            .clone();
        let snapshot = self.refreshed_snapshot();
        let index = snapshot.position(&name)?;
        let provider_account = snapshot.provider_accounts[index]
            .local_provider_account()?
            .clone();
        let routed = self.routed_provider_account(&snapshot, index, &model.id, self.state.now_ms());
        if !may_warm(&routed) {
            return None;
        }
        let instance = self
            .state
            .instance(&provider_account, self.timeouts, &self.model_data)
            .ok()?;
        Some((instance, routed))
    }

    /// The pool as stored now, so a toggle made since the last request,
    /// such as a provider account made lend only, holds before anything is sent.
    fn refreshed_snapshot(&self) -> Arc<PoolSnapshot> {
        self.state.refresh_with_data(false, &self.model_data);
        self.state.snapshot()
    }

    fn routed_provider_account(
        &self,
        snapshot: &PoolSnapshot,
        index: usize,
        model_id: &str,
        now_ms: u64,
    ) -> RoutedProviderAccount {
        let slot = &snapshot.provider_accounts[index];
        let (_, assessment) = self.assess(snapshot, index, model_id, now_ms);
        RoutedProviderAccount {
            provider: self.state.slug.clone(),
            name: slot.name.to_string(),
            billing: slot.billing(),
            mode: snapshot.mode(),
            left_percent: assessment.left.map(percent),
            tightest_window: assessment.tightest,
            tier: assessment.tier,
            pool_size: snapshot.provider_accounts.len(),
        }
    }

    /// Asks the other signed-in accounts for their quota when their reading
    /// is stale, so the next decision has something to go on. Never awaited.
    fn refresh_stale_quota(&self, snapshot: &PoolSnapshot, chosen: usize, now_ms: u64) {
        if !self.state.shares_health() {
            return;
        }
        for (index, slot) in snapshot.provider_accounts.iter().enumerate() {
            let Some(provider_account) = slot.provider_account.clone() else {
                continue;
            };
            if index == chosen || !self.state.health.claim_fetch(slot.name.as_str(), now_ms) {
                continue;
            }
            let state = Arc::clone(&self.state);
            let timeouts = self.timeouts;
            let model_data = Arc::clone(&self.model_data);
            smol::spawn(async move {
                let name = provider_account.id.name.to_string();
                let Ok(instance) = state.instance(&provider_account, timeouts, &model_data) else {
                    return;
                };
                match instance.fetch_usage().await {
                    Ok(Some(usage)) => {
                        let windows: Vec<_> = usage
                            .limits
                            .iter()
                            .filter_map(crate::types::UsageLimit::quota_window)
                            .collect();
                        if windows.is_empty() {
                            state.health.mark_no_usage(&name);
                        }
                        let row = state.health.observe(
                            &name,
                            QuotaSource::Usage,
                            windows,
                            state.now_ms(),
                        );
                        state.persist_health(row);
                    }
                    Ok(None) => state.health.mark_no_usage(&name),
                    Err(error) => {
                        warn!(provider = %state.slug, provider_account = %name, %error, "background quota check failed");
                    }
                }
            })
            .detach();
        }
    }

    fn record_lineage(&self, key: &str, lineage: LineageState) -> Option<LineageState> {
        self.state
            .lineages
            .lock()
            .unwrap()
            .insert(key.to_owned(), lineage)
    }

    /// The other provider the conversation should move to, reading their
    /// pools only when this one gives a reason to.
    async fn cross_reroute(
        &self,
        model_id: &str,
        cross: Arc<CrossRoute>,
        view: Option<Arc<SpaceView>>,
        cold: bool,
        cached_tokens: u32,
    ) -> Option<Reroute> {
        let departure = Departure {
            state: &self.state,
            model_id,
            limits: view.as_deref().map(SpaceView::limits),
            cold,
            cached_tokens,
        };
        if !across::worth_weighing(&departure, &cross) {
            return None;
        }
        let state = Arc::clone(&self.state);
        let model_id = model_id.to_owned();
        let reroute = smol::unblock(move || {
            across::weigh(
                &Departure {
                    state: &state,
                    model_id: &model_id,
                    limits: view.as_deref().map(SpaceView::limits),
                    cold,
                    cached_tokens,
                },
                &cross,
            )
        })
        .await?;
        info!(
            event = EVENT_PROVIDER_REROUTED,
            from = %reroute.from,
            to = %reroute.to,
            reason = ?reroute.reason,
            cached_tokens = reroute.cached_tokens,
            "moving a conversation to another provider"
        );
        Some(reroute)
    }

    /// Re-reads the pool after a refusal to learn whether another process
    /// renamed the conversation's stored provider account, which then answers to its
    /// old name no more.
    async fn followed_rename(&self, key: Option<&str>) -> bool {
        let Some(key) = key else {
            return false;
        };
        let state = Arc::clone(&self.state);
        let data = Arc::clone(&self.model_data);
        smol::unblock(move || state.refresh_with_data(true, &data)).await;
        self.state
            .lineages
            .lock()
            .unwrap()
            .map
            .get(key)
            .is_some_and(|lineage| lineage.followed)
    }

    fn exhaustion(
        &self,
        snapshot: &PoolSnapshot,
        current: usize,
        model_id: &str,
        limits: Option<&EffectiveLimits>,
        until_ms: Option<u64>,
    ) -> ProviderAccountExhaustion {
        let healths = self.state.healths(snapshot);
        let now_ms = self.state.now_ms();
        let current_name = snapshot.provider_accounts[current].name.to_string();
        let candidates = self.state.candidates(snapshot, &healths, model_id, limits);
        let alternatives = policy::alternatives(
            &PolicyInput {
                candidates: &candidates,
                selection: Selection::Auto,
                strategy: snapshot.strategy,
                thresholds: snapshot.thresholds,
                watched: snapshot.watched.as_deref(),
                model_id,
                lineage: Lineage::Warm {
                    current: &current_name,
                },
                now_ms,
            },
            current,
        );
        ProviderAccountExhaustion {
            provider: self.state.slug.clone(),
            provider_account: current_name,
            mode: snapshot.mode(),
            until_ms,
            alternatives: alternatives
                .into_iter()
                .map(|index| {
                    let routed = self.routed_provider_account(snapshot, index, model_id, now_ms);
                    ProviderAccountAlternative {
                        name: routed.name,
                        billing: routed.billing,
                        left_percent: routed.left_percent,
                        fallback: snapshot.provider_accounts[index].fallback,
                    }
                })
                .collect(),
        }
    }
}

fn hash_text(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn no_route_error(
    slug: &str,
    snapshot: &PoolSnapshot,
    reason: NoProviderAccountReason,
    model_id: &str,
    limits: Option<&EffectiveLimits>,
) -> AgentError {
    if reason == NoProviderAccountReason::NothingUsable
        && let Some(blocked) = limits.and_then(|limits| blocked_account(snapshot, slug, limits))
    {
        return SpaceRefusal::from(blocked).into();
    }
    let pinned = match &snapshot.selection {
        ProviderAccountSelection::Pinned(name) => name.to_string(),
        ProviderAccountSelection::Auto => String::new(),
    };
    let message = match reason {
        NoProviderAccountReason::Empty => return no_provider_account_error(slug),
        NoProviderAccountReason::PinnedMissing => format!(
            "{slug} account `{pinned}` is selected but does not exist; run `caudra auth use {slug} auto` or `caudra auth login {slug} --name {pinned}`"
        ),
        NoProviderAccountReason::PinnedUnusable(Unusable::SignedOut) => format!(
            "{slug} account `{pinned}` is selected but signed out; run `caudra auth login {slug} --name {pinned}`"
        ),
        NoProviderAccountReason::PinnedUnusable(Unusable::AuthFailed) => {
            return AgentError::api(
                STATUS_UNAUTHORIZED,
                format!("{slug} account `{pinned}` was refused; sign in again"),
            );
        }
        NoProviderAccountReason::PinnedUnusable(Unusable::ModelUnsupported) => {
            return AgentError::api(
                STATUS_NOT_FOUND,
                format!("{slug} account `{pinned}` does not offer {model_id}"),
            );
        }
        NoProviderAccountReason::PinnedUnusable(Unusable::LendOnly) => format!(
            "{slug} account `{pinned}` is selected but lend only, so this machine's sessions never use it; run `caudra auth use {slug} auto` or pick another account"
        ),
        NoProviderAccountReason::NothingUsable if only_lend_only(&snapshot.provider_accounts) => {
            return no_local_provider_account_error(slug, &snapshot.provider_accounts);
        }
        NoProviderAccountReason::NothingUsable
        | NoProviderAccountReason::PinnedUnusable(Unusable::Blocked) => format!(
            "no {slug} account can take this request; check `caudra auth status` or sign in again"
        ),
    };
    AgentError::Config { message }
}

/// The reason a refused provider account leaves, and for how long it stays parked.
enum Refusal {
    RateLimited { until_ms: u64 },
    Billing { until_ms: u64 },
    Auth,
    Model,
}

/// A warm must not spend the last of a provider account's quota on a turn that may
/// never come.
fn may_warm(provider_account: &RoutedProviderAccount) -> bool {
    provider_account.tier != ProviderAccountTier::Spent
        && provider_account
            .left_percent
            .is_none_or(|left| left >= MIN_WARM_LEFT_PERCENT)
}

/// A lineage provider account's warm, re-checked before every send because a long wait
/// can drain or block the provider account it armed on.
struct RoutedWarm {
    inner: Box<dyn CacheWarm>,
    provider_account: RoutedProviderAccount,
    router: RoutedProvider,
    key: String,
    model_id: String,
    space: Option<SpaceContext>,
}

impl CacheWarm for RoutedWarm {
    fn ttl(&self) -> Duration {
        self.inner.ttl()
    }

    fn provider_account(&self) -> Option<&RoutedProviderAccount> {
        Some(&self.provider_account)
    }

    fn warm(&self) -> BoxFuture<'_, Result<TokenUsage, AgentError>> {
        Box::pin(async move {
            let fresh = Arc::clone(&self.router.state);
            let data = Arc::clone(&self.router.model_data);
            smol::unblock(move || fresh.refresh_with_data(false, &data)).await;
            let state = &self.router.state;
            let snapshot = state.snapshot();
            let view = self.space.as_ref().map(SpaceContext::held);
            let current = snapshot
                .position(&self.provider_account.name)
                .filter(|index| {
                    let slot = &snapshot.provider_accounts[*index];
                    slot.local_provider_account().is_some()
                        && view
                            .as_deref()
                            .is_none_or(|view| slot.check(view.limits(), &state.slug).is_ok())
                })
                .map(|index| {
                    self.router.routed_provider_account(
                        &snapshot,
                        index,
                        &self.model_id,
                        state.now_ms(),
                    )
                });
            if !current.as_ref().is_some_and(may_warm) {
                return Err(AgentError::Config {
                    message: WARM_PROVIDER_ACCOUNT_LOW.into(),
                });
            }
            let usage = self.inner.warm().await?;
            if let Ok(mut lineages) = state.lineages.lock()
                && let Some(lineage) = lineages.map.get_mut(&self.key)
                && lineage.provider_account == self.provider_account.name
            {
                lineage.used_at = Instant::now();
            }
            Ok(usage)
        })
    }
}

impl Provider for RoutedProvider {
    fn same_model_route(&self, model: &Model, data: &Current) -> bool {
        let (slug, id) = if model
            .manifest
            .is_some_and(|manifest| manifest.slug == "opencode")
        {
            model.id.split_once('/').unwrap_or(("opencode", &model.id))
        } else {
            (model.provider.as_ref(), model.id.as_str())
        };
        self.model_data.catalog.same_route(&data.catalog, slug, id)
    }

    fn stream_message<'a>(
        &'a self,
        model: &'a Model,
        messages: &'a [Message],
        system: &'a str,
        tools: &'a Value,
        event_tx: &'a Sender<ProviderEvent>,
        opts: RequestOptions,
        cache_key: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async move {
            let key = cache_key.map(CacheKey::as_str);
            let view = opts.space.as_ref().map(SpaceContext::held);
            let limits = view.as_deref().map(SpaceView::limits);
            let system_hash = hash_text(system);
            let mut standing = self.standing(key, model, system_hash, messages.len());
            if !matches!(standing, Standing::Warm { .. }) {
                let state = Arc::clone(&self.state);
                let data = Arc::clone(&self.model_data);
                smol::unblock(move || {
                    state.refresh_with_data(false, &data);
                    state.reload_health();
                })
                .await;
                standing = self.standing(key, model, system_hash, messages.len());
            }
            if let Some(cross) = opts.cross.clone()
                && let Some(reroute) = self
                    .cross_reroute(
                        &model.id,
                        cross,
                        view.clone(),
                        !matches!(standing, Standing::Warm { .. }),
                        standing.prompt_tokens(),
                    )
                    .await
            {
                return Err(AgentError::Rerouted(Box::new(reroute)));
            }
            let snapshot = self.state.snapshot();
            let now_ms = self.state.now_ms();
            let (routed, instance) =
                self.checked_route(&snapshot, model, &opts, limits, standing.lineage(), now_ms)?;
            let name = routed.provider_account.id.name.to_string();
            let before = self.routed_provider_account(&snapshot, routed.index, &model.id, now_ms);
            if let Some(key) = key {
                let moved_from = standing.current().filter(|current| *current != name);
                let previous = self.record_lineage(
                    key,
                    LineageState {
                        provider_account: name.clone(),
                        model: model.id.clone(),
                        system_hash,
                        messages: messages.len(),
                        used_at: Instant::now(),
                        prompt_tokens: standing.prompt_tokens(),
                        followed: false,
                    },
                );
                if moved_from.is_some() || previous.is_none_or(|lineage| lineage.followed) {
                    let switch = moved_from.map(|from| ProviderAccountSwitch {
                        reason: routed.switch.unwrap_or(SwitchReason::Rebalanced),
                        from: from.to_owned(),
                        cached_tokens: standing.prompt_tokens(),
                    });
                    if let Some(switch) = &switch {
                        info!(
                            event = EVENT_PROVIDER_ACCOUNT_SWITCHED,
                            provider = %self.state.slug,
                            from = %switch.from,
                            to = %name,
                            reason = ?switch.reason,
                            cached_tokens = switch.cached_tokens,
                            "moved a conversation to another account"
                        );
                    }
                    let _ = event_tx.send(ProviderEvent::ProviderAccountRouted {
                        provider_account: before.clone(),
                        switch,
                    });
                }
            }
            self.refresh_stale_quota(&snapshot, routed.index, now_ms);
            let sent_ms = self.state.now_ms();
            let mut response = instance
                .stream_message(model, messages, system, tools, event_tx, opts, cache_key)
                .await
                .inspect_err(|error| {
                    if error.status().is_some() {
                        let refused = RefusedProviderAccount::from(&routed.provider_account);
                        let _ =
                            event_tx.send(ProviderEvent::ProviderAccountRefused(Box::new(refused)));
                    }
                })?;
            let now_ms = self.state.now_ms();
            let quota = mem::take(&mut response.quota);
            let observed = self
                .state
                .health
                .observe(&name, QuotaSource::Response, quota, now_ms);
            self.state.persist_health(observed);
            let served = self.state.health.served(&name, sent_ms, now_ms);
            self.state.persist_health(served);
            if let Some(key) = key
                && let Some(lineage) = self.state.lineages.lock().unwrap().map.get_mut(key)
            {
                lineage.prompt_tokens =
                    u32::try_from(response.usage.total_input()).unwrap_or(u32::MAX);
                lineage.used_at = Instant::now();
            }
            let after = self.routed_provider_account(&snapshot, routed.index, &model.id, now_ms);
            if key.is_some()
                && (after.left_percent, after.tier) != (before.left_percent, before.tier)
            {
                let _ = event_tx.send(ProviderEvent::ProviderAccountRouted {
                    provider_account: after.clone(),
                    switch: None,
                });
            }
            response.provider_account = Some(after);
            Ok(response)
        })
    }

    /// Before routing, refuse only what every usable account refuses. The
    /// account that sends checks again, including on a retry after failover.
    fn refuses(&self, model: &Model, opts: &RequestOptions) -> Option<String> {
        opts.output.as_ref()?;
        let view = opts.space.as_ref().map(SpaceContext::held);
        let limits = view.as_deref().map(SpaceView::limits);
        let snapshot = self.state.snapshot();
        let pinned = self.state.pinned(&snapshot, limits);
        let mut refusal = None;
        for slot in &snapshot.provider_accounts {
            if pinned.is_some_and(|name| name != &slot.name)
                || self.state.unusable(slot, &model.id, limits).is_some()
            {
                continue;
            }
            let instance = self
                .state
                .instance(
                    slot.local_provider_account()?,
                    self.timeouts,
                    &self.model_data,
                )
                .ok()?;
            refusal = Some(instance.refuses(model, opts)?);
        }
        refusal
    }

    fn refuses_new_call(&self, model: &Model, opts: &RequestOptions) -> Option<String> {
        opts.output.as_ref()?;
        self.preferred_instance(&model.id, opts.space.as_ref())
            .ok()?
            .refuses(model, opts)
    }

    fn wire_request(
        &self,
        model: &Model,
        messages: &[Message],
        system: &str,
        tools: &Value,
        opts: &RequestOptions,
        cache_key: Option<&CacheKey>,
    ) -> Result<WireRequest, AgentError> {
        let key = cache_key.map(CacheKey::as_str);
        let view = opts.space.as_ref().map(SpaceContext::held);
        let limits = view.as_deref().map(SpaceView::limits);
        let standing = self.standing(key, model, hash_text(system), messages.len());
        let snapshot = self.state.snapshot();
        let (_, instance) = self.checked_route(
            &snapshot,
            model,
            opts,
            limits,
            standing.lineage(),
            self.state.now_ms(),
        )?;
        instance.wire_request(model, messages, system, tools, opts, cache_key)
    }

    /// Warms only the provider account the lineage is on, and only while it has quota
    /// to spare: a warm never reroutes, fails over, or switches.
    fn cache_warmer(
        &self,
        model: &Model,
        messages: &[Message],
        system: &str,
        tools: &Value,
        opts: &RequestOptions,
        cache_key: Option<&CacheKey>,
    ) -> Option<Box<dyn CacheWarm>> {
        let (instance, provider_account) = self.warm_target(model, cache_key)?;
        let inner = instance.cache_warmer(model, messages, system, tools, opts, cache_key)?;
        Some(Box::new(RoutedWarm {
            inner,
            provider_account,
            router: Self {
                state: Arc::clone(&self.state),
                timeouts: self.timeouts,
                model_data: Arc::clone(&self.model_data),
            },
            key: cache_key?.as_str().to_owned(),
            model_id: model.id.clone(),
            space: opts.space.clone(),
        }))
    }

    fn cache_warm_ttl(
        &self,
        model: &Model,
        opts: &RequestOptions,
        cache_key: Option<&CacheKey>,
    ) -> Option<Duration> {
        let (instance, _) = self.warm_target(model, cache_key)?;
        instance.cache_warm_ttl(model, opts, cache_key)
    }

    /// The models of every provider account this machine's sessions may use, the
    /// preferred provider account's first.
    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        Box::pin(async move {
            let snapshot = self.state.snapshot();
            let preferred = self
                .preferred(&snapshot, "", None)
                .ok()
                .map(|routed| routed.index);
            let mut order: Vec<usize> = preferred.into_iter().collect();
            order.extend(
                (0..snapshot.provider_accounts.len())
                    .filter(|index| Some(*index) != preferred)
                    .filter(|index| {
                        snapshot.provider_accounts[*index]
                            .local_provider_account()
                            .is_some()
                    }),
            );
            let instances: Vec<Arc<dyn Provider>> = order
                .into_iter()
                .filter_map(|index| {
                    snapshot.provider_accounts[index]
                        .local_provider_account()
                        .cloned()
                })
                .filter_map(|provider_account| {
                    self.state
                        .instance(&provider_account, self.timeouts, &self.model_data)
                        .ok()
                })
                .collect();
            let listed = join_all(instances.iter().map(|instance| instance.list_models())).await;
            let mut models: Vec<ModelInfo> = Vec::new();
            let mut first_error = None;
            for result in listed {
                match result {
                    Ok(listing) => {
                        for model in listing {
                            if models.iter().all(|known| known.id != model.id) {
                                models.push(model);
                            }
                        }
                    }
                    Err(error) => {
                        first_error.get_or_insert(error);
                    }
                }
            }
            match (models.is_empty(), first_error) {
                (true, Some(error)) => Err(error),
                _ => Ok(models),
            }
        })
    }

    fn fetch_usage(&self) -> BoxFuture<'_, Result<Option<ProviderUsage>, AgentError>> {
        Box::pin(async move {
            let snapshot = self.state.snapshot();
            let routed = self.preferred(&snapshot, "", None)?;
            let name = routed.provider_account.id.name.to_string();
            let usage = self
                .state
                .instance(&routed.provider_account, self.timeouts, &self.model_data)?
                .fetch_usage()
                .await?;
            if let Some(usage) = &usage {
                let windows: Vec<_> = usage
                    .limits
                    .iter()
                    .filter_map(crate::types::UsageLimit::quota_window)
                    .collect();
                let row = self.state.health.observe(
                    &name,
                    QuotaSource::Usage,
                    windows,
                    self.state.now_ms(),
                );
                self.state.persist_health(row);
            }
            Ok(usage)
        })
    }

    fn refresh_auth(&self) -> BoxFuture<'_, Result<(), AgentError>> {
        Box::pin(async move {
            self.state.clear_auth_failures();
            let state = Arc::clone(&self.state);
            let data = Arc::clone(&self.model_data);
            smol::unblock(move || state.refresh_with_data(true, &data)).await;
            let mut last_error = None;
            let mut refreshed = false;
            for instance in self.state.built_instances() {
                match instance.refresh_auth().await {
                    Ok(()) => refreshed = true,
                    Err(error) => last_error = Some(error),
                }
            }
            match (refreshed, last_error) {
                (false, Some(error)) => Err(error),
                _ => Ok(()),
            }
        })
    }

    fn reload_auth(&self) -> BoxFuture<'_, Result<(), AgentError>> {
        Box::pin(async move {
            self.state.clear_auth_failures();
            let state = Arc::clone(&self.state);
            let data = Arc::clone(&self.model_data);
            smol::unblock(move || state.refresh_with_data(true, &data)).await;
            for instance in self.state.built_instances() {
                instance.reload_auth().await?;
            }
            Ok(())
        })
    }

    fn reload_auth_if_changed(&self) -> BoxFuture<'_, Result<bool, AgentError>> {
        Box::pin(async move {
            let state = Arc::clone(&self.state);
            let data = Arc::clone(&self.model_data);
            let mut changed = smol::unblock(move || state.refresh_with_data(true, &data)).await;
            for instance in self.state.built_instances() {
                changed |= instance.reload_auth_if_changed().await?;
            }
            if changed {
                self.state.clear_auth_failures();
            }
            Ok(changed)
        })
    }

    fn failover<'a>(&'a self, request: RefusedRequest<'a>) -> BoxFuture<'a, Failover> {
        Box::pin(async move {
            let RefusedRequest {
                account,
                error,
                model_id,
                opts,
                cache_key,
            } = request;
            let key = cache_key.map(CacheKey::as_str);
            let view = opts.space.as_ref().map(SpaceContext::held);
            let limits = view.as_deref().map(SpaceView::limits);
            let snapshot = self.state.snapshot();
            let current = snapshot.position(account);
            let may_be_renamed = current.is_none_or(|index| {
                matches!(error.status(), Some(STATUS_UNAUTHORIZED | STATUS_FORBIDDEN))
                    && snapshot.provider_accounts[index]
                        .provider_account
                        .as_ref()
                        .is_some_and(|account| account.source == CredentialSource::Stored)
            });
            if may_be_renamed && self.followed_rename(key).await {
                return Failover::Switched;
            }
            let Some(current) = current else {
                // Only a conversation tells the new name. The retry of any other
                // request picks an account anew.
                return if key.is_some() {
                    Failover::STAY
                } else {
                    Failover::Switched
                };
            };
            let now_ms = self.state.now_ms();
            let pinned = self.state.pinned(&snapshot, limits).is_some();
            let Some(refusal) = self.classify(error, &snapshot, current, model_id, now_ms) else {
                return Failover::STAY;
            };
            let decide = || {
                self.state.decide(
                    &snapshot,
                    model_id,
                    limits,
                    Lineage::Warm { current: account },
                    now_ms,
                )
            };
            let until_ms = match refusal {
                Refusal::RateLimited { until_ms } | Refusal::Billing { until_ms } => {
                    // A parallel refusal may already have moved us off this account.
                    if let Decision::Use {
                        switch: Some(SwitchReason::RateLimited { until_ms }),
                        ..
                    } = decide()
                    {
                        until_ms
                    } else {
                        let reason = match refusal {
                            Refusal::Billing { .. } => BLOCKED_BILLING,
                            _ => BLOCKED_RATE_LIMITED,
                        };
                        let row = self.state.health.block(account, until_ms, reason, now_ms);
                        self.state.persist_health(row);
                        Some(until_ms)
                    }
                }
                Refusal::Auth if !pinned => {
                    self.state.mark_auth_failed(account);
                    None
                }
                Refusal::Model if !pinned => {
                    self.state.mark_model_unsupported(account, model_id);
                    None
                }
                Refusal::Auth | Refusal::Model => return Failover::STAY,
            };
            let exhausted = |router: &Self| Failover::Stay {
                exhausted: until_ms.map(|until| {
                    let reset = if router.state.slug == XAI_SLUG
                        && error.is_free_usage_exhausted()
                        && error.retry_after().is_none()
                    {
                        None
                    } else {
                        Some(until)
                    };
                    router.exhaustion(&snapshot, current, model_id, limits, reset)
                }),
            };
            if pinned {
                return exhausted(self);
            }
            if let Some(cross) = opts.cross.clone() {
                let prompt_tokens = key
                    .and_then(|key| {
                        self.state
                            .lineages
                            .lock()
                            .unwrap()
                            .map
                            .get(key)
                            .map(|lineage| lineage.prompt_tokens)
                    })
                    .unwrap_or_default();
                if let Some(reroute) = self
                    .cross_reroute(model_id, cross, view.clone(), false, prompt_tokens)
                    .await
                {
                    return Failover::Reroute(Box::new(reroute));
                }
            }
            let index = match decide() {
                Decision::Use {
                    index,
                    switch: Some(_),
                    ..
                } if index != current => index,
                Decision::Use { .. } | Decision::NoProviderAccount { .. } => {
                    if until_ms.is_none() {
                        self.state.forgive(account, model_id);
                    }
                    return exhausted(self);
                }
            };
            let next = snapshot.provider_accounts[index].name.to_string();
            warn!(
                event = EVENT_PROVIDER_ACCOUNT_FAILOVER,
                provider = %self.state.slug,
                from = %account,
                to = %next,
                status = error.status(),
                "another account can retry the refused request"
            );
            // The retry records the switch only after its account accepts the controls.
            Failover::Switched
        })
    }

    fn adjust_model(&self, model: &mut Model) {
        let snapshot = self.state.snapshot();
        let Ok(routed) = self.preferred(&snapshot, &model.id, None) else {
            return;
        };
        if let Ok(instance) =
            self.state
                .instance(&routed.provider_account, self.timeouts, &self.model_data)
        {
            instance.adjust_model(model);
        }
        model.billing = routed.provider_account.billing();
    }

    fn reasoning_transport(&self, model: &Model) -> ReasoningTransport {
        self.preferred_instance(&model.id, None)
            .map_or(ReasoningTransport::Other, |instance| {
                instance.reasoning_transport(model)
            })
    }

    fn prompt_cache_ttl(&self, model: &Model) -> Option<Duration> {
        self.preferred_instance(&model.id, None)
            .ok()
            .and_then(|instance| instance.prompt_cache_ttl(model))
    }
}

impl From<&ResolvedProviderAccount> for RefusedProviderAccount {
    fn from(account: &ResolvedProviderAccount) -> Self {
        let hub_name = match &account.source {
            CredentialSource::Hub {
                provider_account, ..
            } => Some(provider_account.to_string()),
            _ => None,
        };
        let signed_in = matches!(account.source.kind(), SourceKind::Stored | SourceKind::Hub);
        Self {
            provider: account.id.provider.clone(),
            name: account.id.name.to_string(),
            hub_name,
            renewable: signed_in && account.billing() == Billing::Subscription,
        }
    }
}

impl RoutedProvider {
    fn classify(
        &self,
        error: &AgentError,
        snapshot: &PoolSnapshot,
        current: usize,
        model_id: &str,
        now_ms: u64,
    ) -> Option<Refusal> {
        match error.status()? {
            STATUS_RATE_LIMITED => {
                let wait = if self.state.slug == XAI_SLUG && error.is_free_usage_exhausted() {
                    error.retry_after().unwrap_or(QUOTA_STALE)
                } else {
                    match error.retry_after() {
                        Some(wait) if wait <= MAX_SAME_PROVIDER_ACCOUNT_WAIT => return None,
                        Some(wait) => wait,
                        None => self.spent_wait(snapshot, current, model_id, now_ms)?,
                    }
                };
                Some(Refusal::RateLimited {
                    until_ms: now_ms.saturating_add(wait.as_millis() as u64),
                })
            }
            STATUS_PAYMENT_REQUIRED => Some(Refusal::Billing {
                until_ms: now_ms.saturating_add(BILLING_BLOCK.as_millis() as u64),
            }),
            STATUS_UNAUTHORIZED | STATUS_FORBIDDEN => Some(Refusal::Auth),
            STATUS_NOT_FOUND if error.is_model_unavailable() => Some(Refusal::Model),
            _ => None,
        }
    }

    /// A rate limit without a wait counts as running out only when the
    /// provider account's own readings say it is spent; it then waits for the window
    /// that binds it, or a stale period when that is unknown.
    fn spent_wait(
        &self,
        snapshot: &PoolSnapshot,
        current: usize,
        model_id: &str,
        now_ms: u64,
    ) -> Option<Duration> {
        let (health, assessment) = self.assess(snapshot, current, model_id, now_ms);
        let threshold = snapshot.thresholds.switch_below;
        // The tier counts a block as spent too.
        if assessment.left.is_none_or(|left| left >= threshold) {
            return None;
        }
        let reset = health
            .windows
            .iter()
            .filter(|window| Some(&window.kind) == assessment.tightest.as_ref())
            .find_map(|window| window.resets_at)
            .filter(|reset| *reset > now_ms);
        Some(reset.map_or(QUOTA_STALE, |reset| Duration::from_millis(reset - now_ms)))
    }
}

#[cfg(test)]
mod tests;
