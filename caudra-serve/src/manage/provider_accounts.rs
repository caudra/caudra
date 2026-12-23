//! `GET manage/provider_accounts`: every provider account `/provider_accounts` in the node's
//! TUI lists, with where its quota stands and how Auto chooses among them,
//! and `POST manage/provider_accounts/refresh`, which asks every subscription whose
//! reading is [`reading_due`] for a new one, as opening `/provider_accounts` there
//! does, and answers before they do. `PATCH manage/provider_accounts/{provider}`
//! changes how Auto chooses among a provider's accounts, `PUT
//! manage/provider accounts/switching` the providers it moves a conversation across,
//! and `POST manage/provider-accounts/{provider}/{name}/rename` renames one,
//! each against the revision the list was read at, in `If-Match`. The list
//! never carries a credential, a masked key, an environment variable, or an
//! provider account's email or id at its provider.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use axum::{Extension, Json, Router};
use caudra_config::atomic_file::{AtomicFileError, Locking};
use caudra_config::migration::MigrationError;
use caudra_config::providers::{
    ProvidersConfig, ProvidersFileError, QuotaWindowName, SwitchStrategy,
};
use caudra_config::settings::Applies;
use caudra_providers::provider::provider_display_name;
use caudra_providers::provider_accounts::{
    EditableProviderAccounts, LoginEnd, NextUp, PoolChange, PoolChangeError, PoolChanged,
    PoolStatus, ProviderAccountKind, ProviderAccountStatus, ProviderAccountTier, QuotaWindow,
    ResolvedProviderAccount, change_pool, change_provider_order, editable_provider_accounts,
    fetch_provider_account_usage, fetch_quota, listed_providers, orderable, pinnable, pool_status,
    rename_provider_account, report_reading_to_hub, takes_fallback, takes_lend_only,
};
use caudra_providers::{AgentError, ProviderUsage, Timeouts};
use caudra_storage::auth::now_millis;
use caudra_storage::provider_accounts::{
    ProviderAccountName, ProviderAccountSelection, SavedSelection,
};
use caudra_storage::{StateDir, StorageError};
use futures_lite::future;
use http::{HeaderMap, HeaderValue, StatusCode};
use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize};
use tokio::task::{self, JoinError};

use super::logins::Logins;
use super::settings::{INVALID_BODY_KIND, INVALID_KIND, KEYS_HEADER, WRITE_FAILED_KIND};
use super::{LOCK_UNAVAILABLE_KIND, ManageGuard};
use crate::Access;
use crate::node::NodeState;
use crate::precondition::{STALE_KIND, if_match, refused, with_etag};

pub(crate) const PROVIDER_ACCOUNTS_PATH: &str = "/manage/provider-accounts";
pub(crate) const PROVIDER_ACCOUNTS_REFRESH_PATH: &str = "/manage/provider-accounts/refresh";
pub(crate) const PROVIDER_PATH: &str = "/manage/provider-accounts/{provider}";
pub(crate) const SWITCHING_PATH: &str = "/manage/provider-accounts/switching";
pub(crate) const RENAME_PATH: &str = "/manage/provider-accounts/{provider}/{name}/rename";
/// The operations [`super::Capabilities`] lists for these routes.
pub(super) const READ_OPERATION: &str = "provider_accounts.read";
pub(super) const REFRESH_OPERATION: &str = "provider_accounts.refresh";
pub(super) const WRITE_OPERATION: &str = "provider_accounts.write";
/// What a write may change, which the hub's audit names without the values.
pub(super) const WRITE_FIELDS: [&str; 10] = [
    SELECTION_FIELD,
    STRATEGY_FIELD,
    SWITCH_BELOW_FIELD,
    PREFER_BELOW_FIELD,
    WINDOWS_FIELD,
    ORDER_FIELD,
    FALLBACK_FIELD,
    LEND_ONLY_FIELD,
    PROVIDERS_FIELD,
    NAME_FIELD,
];
const SELECTION_FIELD: &str = "selection";
const STRATEGY_FIELD: &str = "strategy";
const SWITCH_BELOW_FIELD: &str = "switch_below";
const PREFER_BELOW_FIELD: &str = "prefer_below";
const WINDOWS_FIELD: &str = "windows";
const ORDER_FIELD: &str = "order";
const FALLBACK_FIELD: &str = "fallback";
const LEND_ONLY_FIELD: &str = "lend_only";
const PROVIDERS_FIELD: &str = "providers";
/// What a rename changes: a provider account's name.
const NAME_FIELD: &str = "name";
const KEYS_SEPARATOR: &str = ",";
const SELECTION_SEPARATOR: char = ':';
const REVISION_REQUIRED: &str = "Send the revision the provider accounts were read at in If-Match";
const STALE: &str =
    "The provider accounts changed since they were read. Read them again and make the change again";
const INVALID_BODY: &str = "Send any of selection, strategy, switch_below, prefer_below, windows, order, fallback and lend_only";
const INVALID_ORDER_BODY: &str = "Send {\"providers\": [...]}, the providers first to last";
const INVALID_SELECTION: &str = "Send auto, or the pin of one of the provider's accounts";
const INVALID_RENAME_BODY: &str = "Send {\"to\": ...}, the account's new name";
const UNKNOWN_NAME: &str = "The provider has no account by that name";
const LENDING_KEPT: &str = "The account was renamed, but the nodes this hub lent it to still hold it by its old name. Assign it to them again";
const UNKNOWN_PROVIDER_KIND: &str = "unknown_provider";
const UNKNOWN_PROVIDER_ACCOUNT_KIND: &str = "unknown_provider_account";
const PROVIDER_ACCOUNT_EXISTS_KIND: &str = "provider_account_exists";
const LENDING_KEPT_KIND: &str = "lending_kept";
const HUB_PROVIDER_ACCOUNT_KIND: &str = "hub_provider_account";
const NOT_ORDERABLE_KIND: &str = "not_orderable";
const SIGNED_OUT_KIND: &str = "signed_out";
const NOT_A_KEY_KIND: &str = "not_a_key";
const LEND_ONLY_KIND: &str = "lend_only";
const PINNED_KIND: &str = "pinned";
const HUB_UNREACHABLE_KIND: &str = "hub_unreachable";
const TOO_FEW_PROVIDERS_KIND: &str = "too_few_providers";
const BUSY: &str =
    "Another Caudra process on the node is changing its provider accounts. Try again";
const BUSY_KIND: &str = "provider_accounts_busy";
const PARTLY_SAVED: &str = "The node saved the change except the selection, and could not undo the rest. Read the provider accounts again";
const PARTLY_SAVED_KIND: &str = "partly_saved";
const PARTLY_RENAMED: &str = "The rename did not finish. Rename again to finish it";
const PARTLY_RENAMED_KIND: &str = "partly_renamed";
const RENAME_UNFINISHED: &str = "a provider account rename did not finish";
const SELECTIONS_UNREADABLE: &str =
    "The node could not read which provider account each provider uses";
const SELECTIONS_UNREADABLE_KIND: &str = "selections_unreadable";
const UNREADABLE: &str = "This node's providers.toml does not load, so its provider accounts cannot be changed here. Fix it on the node";
const UNREADABLE_KIND: &str = "providers_unreadable";
const PENDING: &str = "This node's providers.toml waits for a format upgrade. Run caudra once on the node, then try again";
const PENDING_KIND: &str = "migration_pending";
const LOCK_UNAVAILABLE: &str = "This node could not lock its providers.toml against other editors, so nothing was saved. Try again";
const WRITE_FAILED: &str = "The node could not save the change";
const NOT_SAVED: &str = "provider account change not saved";
const FULL_PERCENT: f32 = 100.0;
/// What a provider's error logs say, which never quote the provider's
/// answer: it may echo a credential or a provider account's email.
const LEFT_OUT: &str = "provider left out of the provider accounts list";
const NO_NEW_READING: &str = "no new quota reading";
const NOT_TOLD: &str = "a hub was not told a quota reading";
const MILLIS_PER_SECOND: u64 = 1_000;
/// A reading this fresh is kept when a refresh asks again, so a page opened
/// again and again stays clear of a provider's usage limit, as `/provider_accounts`
/// in the TUI does.
const FRESH_READING: Duration = Duration::from_secs(60);

/// Where the provider accounts and their quota readings come from.
pub(crate) trait PoolSource: Send + Sync {
    /// Every listed provider's accounts. Blocks on storage.
    fn pools(&self) -> Vec<ProviderPool>;
    /// What a remote editor reads, at one revision. Blocks on storage and on
    /// another process's provider account edit.
    fn editable(&self, dir: &StateDir) -> Result<Editable, PoolChangeError>;
    /// Asks the provider for the provider account's quota and records what it
    /// reports. Blocks until the provider answers.
    fn read_quota(&self, provider: &str, provider_account: &str) -> Result<(), AgentError>;
    /// Asks the provider for the usage limits of `provider_account` alone, outside
    /// every pool, `None` when the provider reports none. Blocks until the
    /// provider answers.
    fn read_vault_quota(
        &self,
        provider_account: &ResolvedProviderAccount,
    ) -> Result<Option<ProviderUsage>, AgentError>;
    /// Tells the hub that lends the provider account the windows this process holds
    /// of it, read however long ago.
    fn tell_hub(&self, provider: &str, provider_account: &str) -> Result<(), AgentError>;
    /// Makes `change` to `provider`'s provider accounts while they are still at
    /// `expected`. Blocks on storage.
    fn change(
        &self,
        dir: &StateDir,
        provider: &str,
        expected: &str,
        change: &PoolChange,
    ) -> Result<PoolChanged, PoolChangeError>;
    /// Sets the providers Auto moves a conversation across while the
    /// provider accounts are still at `expected`, answering the revision after.
    fn change_across(
        &self,
        dir: &StateDir,
        expected: &str,
        providers: &[String],
    ) -> Result<String, PoolChangeError>;
    /// Renames `provider`'s account `from` to `to` with everything that
    /// names it while the provider accounts are still at `expected`,
    /// answering the revision after.
    fn rename(
        &self,
        dir: &StateDir,
        provider: &str,
        expected: &str,
        from: &ProviderAccountName,
        to: &ProviderAccountName,
    ) -> Result<String, PoolChangeError>;
}

pub(crate) struct ProviderPool {
    /// The name the user knows the provider by, as `/login` lists it.
    pub display: String,
    pub pool: PoolStatus,
}

/// [`EditableProviderAccounts`], each pool with its provider's display name.
pub(crate) struct Editable {
    pub revision: String,
    pub pools: Vec<ProviderPool>,
    pub stored: BTreeMap<String, SavedSelection>,
    pub across: Vec<String>,
}

/// The provider accounts the TUI's `/provider_accounts` reads, in the providers' registry.
struct Registry;

impl PoolSource for Registry {
    fn pools(&self) -> Vec<ProviderPool> {
        let config = ProvidersConfig::load();
        listed_providers()
            .into_iter()
            .filter_map(|provider| match pool_status(&provider, None) {
                Ok(pool) => Some(ProviderPool {
                    display: provider_display_name(&provider, &config),
                    pool,
                }),
                Err(error) => {
                    tracing::warn!(
                        %provider,
                        kind = error.kind(),
                        status = error.status(),
                        "{LEFT_OUT}"
                    );
                    None
                }
            })
            .collect()
    }

    fn editable(&self, dir: &StateDir) -> Result<Editable, PoolChangeError> {
        let EditableProviderAccounts {
            revision,
            pools,
            stored,
            across,
        } = editable_provider_accounts(dir)?;
        let config = ProvidersConfig::load();
        Ok(Editable {
            revision,
            pools: pools
                .into_iter()
                .map(|pool| ProviderPool {
                    display: provider_display_name(&pool.provider, &config),
                    pool,
                })
                .collect(),
            stored,
            across,
        })
    }

    fn read_quota(&self, provider: &str, provider_account: &str) -> Result<(), AgentError> {
        future::block_on(fetch_provider_account_usage(
            provider,
            provider_account,
            Timeouts::default(),
        ))
        .map(drop)
    }

    fn read_vault_quota(
        &self,
        provider_account: &ResolvedProviderAccount,
    ) -> Result<Option<ProviderUsage>, AgentError> {
        future::block_on(fetch_quota(provider_account, Timeouts::default()))
    }

    fn tell_hub(&self, provider: &str, provider_account: &str) -> Result<(), AgentError> {
        report_reading_to_hub(provider, provider_account)
    }

    fn change(
        &self,
        dir: &StateDir,
        provider: &str,
        expected: &str,
        change: &PoolChange,
    ) -> Result<PoolChanged, PoolChangeError> {
        change_pool(dir, provider, Some(expected), Locking::Required, change)
    }

    fn change_across(
        &self,
        dir: &StateDir,
        expected: &str,
        providers: &[String],
    ) -> Result<String, PoolChangeError> {
        change_provider_order(dir, Some(expected), Locking::Required, providers)
    }

    fn rename(
        &self,
        dir: &StateDir,
        provider: &str,
        expected: &str,
        from: &ProviderAccountName,
        to: &ProviderAccountName,
    ) -> Result<String, PoolChangeError> {
        rename_provider_account(dir, provider, Some(expected), Locking::Required, from, to)
    }
}

#[cfg(test)]
pub(crate) fn source(access: &Access) -> Arc<dyn PoolSource> {
    access.provider_accounts.clone().unwrap_or_else(registry)
}

#[cfg(not(test))]
pub(crate) fn source(_: &Access) -> Arc<dyn PoolSource> {
    registry()
}

/// The provider accounts of this machine's providers' registry.
pub(crate) fn registry() -> Arc<dyn PoolSource> {
    Arc::new(Registry)
}

pub(crate) struct ProviderAccountPools {
    source: Arc<dyn PoolSource>,
    refreshing: AtomicBool,
    pub logins: Logins,
}

impl ProviderAccountPools {
    pub(crate) fn new(source: Arc<dyn PoolSource>) -> Self {
        Self {
            source,
            refreshing: AtomicBool::new(false),
            logins: Logins::default(),
        }
    }

    /// Asks every signed-in subscription for a new reading off the workers,
    /// one after another, unless an earlier refresh is still asking.
    fn refresh(self: Arc<Self>) {
        if self.refreshing.swap(true, Ordering::AcqRel) {
            return;
        }
        let refreshing = Refreshing(self);
        task::spawn_blocking(move || read_subscriptions(refreshing.0.source.as_ref()));
    }
}

/// Whether windows read at `read_at_ms`, 0 for none, are old enough at
/// `now_ms` for a refresh to ask for new ones. A time past `now_ms`, from a
/// clock set back since, counts as old.
pub(crate) fn reading_due(read_at_ms: u64, now_ms: u64) -> bool {
    now_ms
        .checked_sub(read_at_ms)
        .is_none_or(|age| Duration::from_millis(age) >= FRESH_READING)
}

/// Asks every signed-in subscription `source` lists whose reading is
/// [`reading_due`] for a new one, one after another, then tells each hub
/// the windows of the subscriptions it lends, read now or before, as a hub
/// that restarted since holds none of them.
fn read_subscriptions(source: &dyn PoolSource) {
    let pools = source.pools();
    for (provider, provider_account) in subscriptions(&pools, now_millis()) {
        if let Err(error) = source.read_quota(&provider, &provider_account) {
            tracing::warn!(
                %provider,
                %provider_account,
                kind = error.kind(),
                status = error.status(),
                "{NO_NEW_READING}"
            );
        }
    }
    for (provider, provider_account) in borrowed(&pools) {
        if let Err(error) = source.tell_hub(&provider, &provider_account) {
            tracing::warn!(%provider, %provider_account, kind = error.kind(), "{NOT_TOLD}");
        }
    }
}

/// Lets the next refresh start once this one ends, however it ends.
struct Refreshing(Arc<ProviderAccountPools>);

impl Drop for Refreshing {
    fn drop(&mut self) {
        self.0.refreshing.store(false, Ordering::Release);
    }
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize, PartialEq))]
pub(crate) struct ProviderAccountsList {
    /// What a write names in `If-Match`: `providers.toml` and every saved
    /// selection.
    pub revision: String,
    pub providers: Vec<ProviderAccounts>,
    /// The providers Auto moves a conversation across once every
    /// subscription of its own is spent, first to last. Empty keeps every
    /// conversation on its provider.
    pub across: Vec<String>,
    /// A refresh is asking the providers, so the readings may change soon.
    pub refreshing: bool,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize, PartialEq))]
pub(crate) struct ProviderAccounts {
    /// The provider's id, such as `anthropic`.
    pub provider: String,
    pub name: String,
    /// Auto chooses the provider account in the serving process, else one is pinned.
    pub auto: bool,
    /// The saved selection, as a change's `selection` names it: `auto`, an
    /// provider account's name, or `hub:HUB/PROVIDER_ACCOUNT` for a hub's provider account.
    pub selection: String,
    /// The selection the serving process uses, named as `selection` is,
    /// which `--account` or `CAUDRA_ACCOUNT` may hold apart from it.
    pub effective_selection: String,
    /// The selection comes from `--account` or `CAUDRA_ACCOUNT`.
    pub overridden: bool,
    /// What `--account` or `CAUDRA_ACCOUNT` chose for the serving process,
    /// as `PROVIDER:PROVIDER_ACCOUNT` or `PROVIDER:auto`, which a saved selection
    /// does not change there until it runs without them.
    pub locked_by: Option<String>,
    pub strategy: SwitchStrategy,
    pub switch_below: u8,
    pub prefer_below: u8,
    /// The windows the thresholds watch, `None` for every window.
    pub windows: Option<Vec<QuotaWindowName>>,
    /// The provider account Auto gives a new conversation now, for any model,
    /// `None` while no provider account is usable.
    pub next: Option<Next>,
    pub accounts: Vec<ProviderAccount>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize, PartialEq))]
pub(crate) struct Next {
    pub provider_account: String,
    /// It is spent, so a new conversation waits for its quota to reset.
    pub exhausted: bool,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize, PartialEq))]
pub(crate) struct ProviderAccount {
    pub name: String,
    /// The hub's own name for a provider account the hub lends, which the page
    /// shows as `work (hub)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hub_provider_account: Option<String>,
    pub kind: Kind,
    pub state: ProviderAccountState,
    /// The serving process uses it.
    pub pinned: bool,
    /// What a change's `selection` names to pin it.
    pub pin: Option<String>,
    /// Signed in, or lent by a hub that lends it now, so a pin may name it.
    pub pinnable: bool,
    /// Its place in the order can change. A hub's provider account and a key no
    /// `providers.toml` entry names are tried after every one that can.
    pub orderable: bool,
    /// A key Auto may move a conversation onto once every subscription is spent.
    pub fallback: bool,
    /// A saved key, whose `fallback` a write may change.
    pub takes_fallback: bool,
    /// This machine's own sessions never use it. A write may clear it on
    /// an `orderable` provider account.
    pub lend_only: bool,
    /// Saved by `caudra auth login`, so a write may make it lend only.
    pub takes_lend_only: bool,
    pub plan: Option<String>,
    /// When its login stops working, which only a new sign-in moves. `state`
    /// is `signed_out` once it has.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_ends_at: Option<Timestamp>,
    /// Percent left in the tightest window that counts, when one is known.
    pub left_percent: Option<u8>,
    pub windows: Vec<Window>,
    pub observed_at: Option<Timestamp>,
    /// Seconds since `observed_at` by the server's clock, which a device
    /// whose clock is off reads better than the time.
    pub reading_age_secs: Option<u64>,
    pub rate_limited_until: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Subscription,
    ApiKey,
    Keyless,
    SignedOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
#[serde(rename_all = "snake_case")]
pub(crate) enum ProviderAccountState {
    Healthy,
    Low,
    Spent,
    SignedOut,
    /// A hub provider account with no lease while its hub is unreachable.
    HubUnreachable,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize, PartialEq))]
pub(crate) struct Window {
    /// The saved switching filter name, not the presentation label.
    pub config_name: Option<String>,
    pub model_scope: Option<String>,
    /// Such as `5h`, `weekly`, or `weekly opus`.
    pub label: String,
    /// 0 once the window has reset.
    pub used_percent: f32,
    pub resets_at: Option<Timestamp>,
}

/// A change of one provider's accounts. Each field left out keeps what is
/// there.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Patch {
    /// `auto`, or the provider account to pin as its `pin` names it.
    #[serde(default)]
    selection: Option<String>,
    #[serde(default)]
    strategy: Option<SwitchStrategy>,
    #[serde(default)]
    switch_below: Option<u8>,
    #[serde(default)]
    prefer_below: Option<u8>,
    /// `null` watches every window.
    #[serde(default, deserialize_with = "sent")]
    windows: Option<Option<Vec<QuotaWindowName>>>,
    /// Every saved provider account, first to last.
    #[serde(default)]
    order: Option<Vec<String>>,
    #[serde(default)]
    fallback: BTreeMap<String, bool>,
    #[serde(default)]
    lend_only: BTreeMap<String, bool>,
}

impl Patch {
    /// The fields it sends, which the hub's audit names.
    fn fields(&self) -> Vec<&'static str> {
        [
            (SELECTION_FIELD, self.selection.is_some()),
            (STRATEGY_FIELD, self.strategy.is_some()),
            (SWITCH_BELOW_FIELD, self.switch_below.is_some()),
            (PREFER_BELOW_FIELD, self.prefer_below.is_some()),
            (WINDOWS_FIELD, self.windows.is_some()),
            (ORDER_FIELD, self.order.is_some()),
            (FALLBACK_FIELD, !self.fallback.is_empty()),
            (LEND_ONLY_FIELD, !self.lend_only.is_empty()),
        ]
        .into_iter()
        .filter_map(|(field, sent)| sent.then_some(field))
        .collect()
    }

    /// `None` when `selection` names no provider account.
    fn into_change(self) -> Option<PoolChange> {
        let selection = match self.selection {
            Some(selection) => Some(selection.parse().ok()?),
            None => None,
        };
        Some(PoolChange {
            selection,
            strategy: self.strategy,
            switch_below: self.switch_below,
            prefer_below: self.prefer_below,
            windows: self.windows,
            order: self.order,
            fallback: self.fallback,
            lend_only: self.lend_only,
        })
    }
}

/// A field that is `Some` once sent, `null` included.
fn sent<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Across {
    providers: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rename {
    to: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct Changed {
    pub revision: String,
    /// When the serving process follows the change: at once, for a new
    /// session (the providers to move across, which a running one keeps), or
    /// for a selection that `--account` or `CAUDRA_ACCOUNT` overrides there,
    /// once it restarts without them. Every other process on the node
    /// follows a change of its own pools at its next request.
    pub applies: Applies,
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(PROVIDER_ACCOUNTS_PATH, get(list))
        .route(PROVIDER_ACCOUNTS_REFRESH_PATH, post(refresh))
        .route(SWITCHING_PATH, put(change_across))
        .route(PROVIDER_PATH, patch(change))
        .route(RENAME_PATH, post(rename))
}

async fn list(State(state): State<Arc<NodeState>>) -> Response {
    let provider_accounts = Arc::clone(&state.provider_accounts);
    let listed = task::spawn_blocking(move || {
        let Editable {
            revision,
            pools,
            stored,
            across,
        } = provider_accounts.source.editable(&state.state_dir)?;
        Ok::<_, PoolChangeError>(ProviderAccountsList {
            refreshing: provider_accounts.refreshing.load(Ordering::Acquire),
            providers: listing(pools, &stored, now_millis()),
            across,
            revision,
        })
    })
    .await;
    match listed {
        Ok(Ok(listed)) => with_etag(&listed.revision.clone(), Json(listed)),
        Ok(Err(error)) => unread(error),
        Err(error) => {
            tracing::error!(%error, "the provider accounts list did not finish");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// Why the provider accounts could not be read at one revision. A list that said
/// every provider is on Auto when the selections did not read would let a
/// change overwrite them.
fn unread(error: PoolChangeError) -> Response {
    match error {
        PoolChangeError::Selection(StorageError::ProviderAccountsBusy) => {
            refused(StatusCode::SERVICE_UNAVAILABLE, BUSY, BUSY_KIND)
        }
        error => {
            tracing::error!(%error, "the provider accounts list did not read");
            refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                SELECTIONS_UNREADABLE,
                SELECTIONS_UNREADABLE_KIND,
            )
        }
    }
}

async fn change(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Path(provider): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let expected = match if_match(&headers) {
        Ok(expected) => expected.to_owned(),
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let Ok(patch) = serde_json::from_slice::<Patch>(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND);
    };
    let fields = patch.fields();
    let named = fields.join(KEYS_SEPARATOR);
    let selected = patch.selection.is_some();
    let Some(change) = patch.into_change() else {
        return refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            INVALID_SELECTION,
            UNKNOWN_PROVIDER_ACCOUNT_KIND,
        );
    };
    let provider_accounts = Arc::clone(&state.provider_accounts);
    let answered = task::spawn_blocking(move || {
        let committed = guard.commit(|| {
            provider_accounts
                .source
                .change(&state.state_dir, &provider, &expected, &change)
        });
        let changed = match committed {
            Ok(Ok(changed)) => changed,
            Ok(Err(error)) => return refusal(&provider, error),
            Err(unmanaged) => return unmanaged.into_response(),
        };
        tracing::info!(%provider, fields = named, "changed a provider's accounts for the hub");
        let applies = match selected && changed.overridden {
            true => Applies::Restart,
            false => Applies::Now,
        };
        with_etag(
            &changed.revision.clone(),
            Json(Changed {
                revision: changed.revision,
                applies,
            }),
        )
    })
    .await;
    audited(answered, &fields)
}

async fn change_across(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let expected = match if_match(&headers) {
        Ok(expected) => expected.to_owned(),
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let Ok(Across { providers }) = serde_json::from_slice(&body) else {
        return refused(
            StatusCode::BAD_REQUEST,
            INVALID_ORDER_BODY,
            INVALID_BODY_KIND,
        );
    };
    let provider_accounts = Arc::clone(&state.provider_accounts);
    let answered = task::spawn_blocking(move || {
        let committed = guard.commit(|| {
            provider_accounts
                .source
                .change_across(&state.state_dir, &expected, &providers)
        });
        let revision = match committed {
            Ok(Ok(revision)) => revision,
            Ok(Err(error)) => return refusal(SWITCHING_PATH, error),
            Err(unmanaged) => return unmanaged.into_response(),
        };
        tracing::info!(
            providers = providers.len(),
            "changed the providers Auto moves conversations across for the hub"
        );
        with_etag(
            &revision.clone(),
            Json(Changed {
                revision,
                applies: Applies::NewSession,
            }),
        )
    })
    .await;
    audited(answered, &[PROVIDERS_FIELD])
}

async fn rename(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Path((provider, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let expected = match if_match(&headers) {
        Ok(expected) => expected.to_owned(),
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let Ok(Rename { to }) = serde_json::from_slice(&body) else {
        return refused(
            StatusCode::BAD_REQUEST,
            INVALID_RENAME_BODY,
            INVALID_BODY_KIND,
        );
    };
    let to = match ProviderAccountName::new(&to) {
        Ok(to) => to,
        Err(error) => {
            return refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                &error.to_string(),
                INVALID_KIND,
            );
        }
    };
    let Ok(from) = ProviderAccountName::new(&name) else {
        return refused(
            StatusCode::NOT_FOUND,
            UNKNOWN_NAME,
            UNKNOWN_PROVIDER_ACCOUNT_KIND,
        );
    };
    let provider_accounts = Arc::clone(&state.provider_accounts);
    let answered = task::spawn_blocking(move || {
        let committed = guard.commit(|| {
            provider_accounts
                .source
                .rename(&state.state_dir, &provider, &expected, &from, &to)
        });
        let revision = match committed {
            Ok(Ok(revision)) => revision,
            Ok(Err(error @ PoolChangeError::UnknownProviderAccount { .. })) => {
                return refused(
                    StatusCode::NOT_FOUND,
                    &error.to_string(),
                    UNKNOWN_PROVIDER_ACCOUNT_KIND,
                );
            }
            Ok(Err(error)) => return refusal(&provider, error),
            Err(unmanaged) => return unmanaged.into_response(),
        };
        tracing::info!(%provider, %from, %to, "renamed a provider account for the hub");
        with_etag(
            &revision.clone(),
            Json(Changed {
                revision,
                applies: Applies::Now,
            }),
        )
    })
    .await;
    audited(answered, &[NAME_FIELD])
}

/// The answer, naming in [`KEYS_HEADER`] the fields the write sent.
fn audited(answered: Result<Response, JoinError>, fields: &[&str]) -> Response {
    let mut response = match answered {
        Ok(response) => response,
        Err(error) => {
            tracing::error!(%error, "a provider accounts change did not finish");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    };
    if let Ok(keys) = HeaderValue::from_str(&fields.join(KEYS_SEPARATOR)) {
        response.headers_mut().insert(KEYS_HEADER, keys);
    }
    response
}

/// Why a change of `target`'s provider accounts changed nothing. A refusal names
/// providers and provider accounts, never a credential, and an unreadable file is
/// never quoted: its line may hold a key.
fn refusal(target: &str, error: PoolChangeError) -> Response {
    let message = error.to_string();
    let invalid = |kind| refused(StatusCode::UNPROCESSABLE_ENTITY, &message, kind);
    match &error {
        PoolChangeError::Stale
        | PoolChangeError::File(ProvidersFileError::File(AtomicFileError::Conflict { .. })) => {
            refused(StatusCode::PRECONDITION_FAILED, STALE, STALE_KIND)
        }
        PoolChangeError::UnknownProvider(_) => {
            refused(StatusCode::NOT_FOUND, &message, UNKNOWN_PROVIDER_KIND)
        }
        PoolChangeError::UnknownProviderAccount { .. } => invalid(UNKNOWN_PROVIDER_ACCOUNT_KIND),
        PoolChangeError::SignedOut { .. } => invalid(SIGNED_OUT_KIND),
        PoolChangeError::Unreachable { .. } => invalid(HUB_UNREACHABLE_KIND),
        PoolChangeError::TooFewProviders => invalid(TOO_FEW_PROVIDERS_KIND),
        PoolChangeError::HubProviderAccount { .. } => invalid(HUB_PROVIDER_ACCOUNT_KIND),
        PoolChangeError::NotOrderable { .. } | PoolChangeError::Repeated { .. } => {
            invalid(NOT_ORDERABLE_KIND)
        }
        PoolChangeError::NotAKey { .. } => invalid(NOT_A_KEY_KIND),
        PoolChangeError::LendOnly { .. } => invalid(LEND_ONLY_KIND),
        PoolChangeError::PinnedLendOnly { .. } => invalid(PINNED_KIND),
        PoolChangeError::NotSaved { .. } => invalid(NOT_ORDERABLE_KIND),
        PoolChangeError::ProviderAccountExists { .. } => {
            refused(StatusCode::CONFLICT, &message, PROVIDER_ACCOUNT_EXISTS_KIND)
        }
        PoolChangeError::LendingKept { .. } => {
            tracing::error!(%target, %error, "a renamed provider account is still lent by its old name");
            refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                LENDING_KEPT,
                LENDING_KEPT_KIND,
            )
        }
        PoolChangeError::LendingUnreleased { .. } => {
            tracing::error!(%target, %error, "{NOT_SAVED}");
            refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                WRITE_FAILED,
                WRITE_FAILED_KIND,
            )
        }
        PoolChangeError::PartlyRenamed { source, .. } => {
            match source.as_ref() {
                PoolChangeError::File(file) => {
                    tracing::error!(%target, kind = file.kind(), "{RENAME_UNFINISHED}");
                }
                _ => tracing::error!(%target, %error, "{RENAME_UNFINISHED}"),
            }
            refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                PARTLY_RENAMED,
                PARTLY_RENAMED_KIND,
            )
        }
        PoolChangeError::Switching(_)
        | PoolChangeError::File(ProvidersFileError::ProviderAccounts(_)) => invalid(INVALID_KIND),
        PoolChangeError::File(ProvidersFileError::File(AtomicFileError::LockUnavailable {
            ..
        })) => {
            tracing::warn!(%target, "{NOT_SAVED}: providers.toml could not be locked");
            refused(
                StatusCode::SERVICE_UNAVAILABLE,
                LOCK_UNAVAILABLE,
                LOCK_UNAVAILABLE_KIND,
            )
        }
        PoolChangeError::File(ProvidersFileError::Format(MigrationError::Pending { .. })) => {
            refused(StatusCode::CONFLICT, PENDING, PENDING_KIND)
        }
        PoolChangeError::File(
            ProvidersFileError::Invalid { .. } | ProvidersFileError::Format(_),
        ) => {
            tracing::warn!(%target, "{NOT_SAVED}: providers.toml does not load");
            refused(StatusCode::CONFLICT, UNREADABLE, UNREADABLE_KIND)
        }
        PoolChangeError::File(error) => {
            tracing::error!(%target, kind = error.kind(), "{NOT_SAVED}");
            refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                WRITE_FAILED,
                WRITE_FAILED_KIND,
            )
        }
        PoolChangeError::Selection(StorageError::ProviderAccountsBusy) => {
            refused(StatusCode::SERVICE_UNAVAILABLE, BUSY, BUSY_KIND)
        }
        PoolChangeError::Selection(error) => {
            tracing::error!(%target, %error, "{NOT_SAVED}");
            refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                WRITE_FAILED,
                WRITE_FAILED_KIND,
            )
        }
        PoolChangeError::PartlySaved(error) => {
            tracing::error!(%target, %error, "{NOT_SAVED}: providers.toml kept the rest");
            refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                PARTLY_SAVED,
                PARTLY_SAVED_KIND,
            )
        }
        PoolChangeError::Pool(error) => {
            tracing::error!(%target, kind = error.kind(), "{NOT_SAVED}");
            refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                WRITE_FAILED,
                WRITE_FAILED_KIND,
            )
        }
    }
}

/// Starts a refresh while the hub that asked still manages this node.
async fn refresh(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
) -> Response {
    let provider_accounts = Arc::clone(&state.provider_accounts);
    match task::spawn_blocking(move || guard.commit(|| provider_accounts.refresh())).await {
        Ok(Ok(())) => StatusCode::ACCEPTED.into_response(),
        Ok(Err(refusal)) => refusal.into_response(),
        Err(error) => {
            tracing::error!(%error, "a quota refresh did not start");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// The providers with a provider account, as they stand at `now_ms`, each with the
/// selection `stored` saves for it.
fn listing(
    pools: Vec<ProviderPool>,
    stored: &BTreeMap<String, SavedSelection>,
    now_ms: u64,
) -> Vec<ProviderAccounts> {
    pools
        .into_iter()
        .filter(|pool| !pool.pool.provider_accounts.is_empty())
        .map(|ProviderPool { display, pool }| {
            let pinned = match &pool.selection {
                ProviderAccountSelection::Pinned(name) => Some(name.as_str()),
                ProviderAccountSelection::Auto => None,
            };
            let effective_selection = pool
                .provider_accounts
                .iter()
                .find(|provider_account| Some(provider_account.name.as_str()) == pinned)
                .and_then(ProviderAccountStatus::pin)
                .unwrap_or_else(|| SavedSelection::Own(pool.selection.clone()));
            ProviderAccounts {
                selection: stored
                    .get(&pool.provider)
                    .cloned()
                    .unwrap_or_default()
                    .to_string(),
                effective_selection: effective_selection.to_string(),
                accounts: pool
                    .provider_accounts
                    .iter()
                    .map(|provider_account| listed(provider_account, pinned, now_ms))
                    .collect(),
                auto: pinned.is_none(),
                locked_by: pool
                    .overridden
                    .then(|| format!("{}{SELECTION_SEPARATOR}{}", pool.provider, pool.selection)),
                provider: pool.provider,
                name: display,
                overridden: pool.overridden,
                strategy: pool.strategy,
                switch_below: pool.switch_below,
                prefer_below: pool.prefer_below,
                windows: pool.windows,
                next: pool.next.map(|NextUp { name, exhausted }| Next {
                    provider_account: name,
                    exhausted,
                }),
            }
        })
        .collect()
}

fn listed(
    provider_account: &ProviderAccountStatus,
    pinned: Option<&str>,
    now_ms: u64,
) -> ProviderAccount {
    let kind = match provider_account.kind {
        ProviderAccountKind::Subscription | ProviderAccountKind::HubSubscription => {
            Kind::Subscription
        }
        ProviderAccountKind::StoredKey
        | ProviderAccountKind::EnvKey
        | ProviderAccountKind::ConfigKey
        | ProviderAccountKind::HubKey => Kind::ApiKey,
        ProviderAccountKind::Keyless => Kind::Keyless,
        ProviderAccountKind::SignedOut | ProviderAccountKind::HubUnreachable => Kind::SignedOut,
    };
    let state = match (provider_account.kind, kind, provider_account.tier) {
        (ProviderAccountKind::HubUnreachable, ..) => ProviderAccountState::HubUnreachable,
        (_, Kind::SignedOut, _) => ProviderAccountState::SignedOut,
        _ if provider_account.login_end(now_ms) == Some(LoginEnd::Ended) => {
            ProviderAccountState::SignedOut
        }
        (.., ProviderAccountTier::Healthy) => ProviderAccountState::Healthy,
        (.., ProviderAccountTier::Low) => ProviderAccountState::Low,
        (.., ProviderAccountTier::Spent) => ProviderAccountState::Spent,
    };
    let observed = (provider_account.observed_at > 0).then_some(provider_account.observed_at);
    let pin = provider_account.pin();
    ProviderAccount {
        name: provider_account.name.clone(),
        hub_provider_account: provider_account.hub_provider_account.clone(),
        kind,
        state,
        pinned: pinned == Some(provider_account.name.as_str()),
        pinnable: pinnable(provider_account) && !provider_account.lend_only && pin.is_some(),
        pin: pin.map(|pin| pin.to_string()),
        orderable: orderable(provider_account),
        fallback: provider_account.fallback,
        takes_fallback: takes_fallback(provider_account),
        lend_only: provider_account.lend_only,
        takes_lend_only: takes_lend_only(provider_account),
        plan: provider_account.identity.plan.clone(),
        login_ends_at: provider_account.login_ends_at.and_then(timestamp),
        left_percent: provider_account.left_percent,
        windows: provider_account
            .windows
            .iter()
            .map(|reading| window(reading, now_ms))
            .collect(),
        observed_at: observed.and_then(timestamp),
        reading_age_secs: observed
            .map(|observed_at| now_ms.saturating_sub(observed_at) / MILLIS_PER_SECOND),
        rate_limited_until: provider_account.blocked_until.and_then(timestamp),
    }
}

fn window(reading: &QuotaWindow, now_ms: u64) -> Window {
    Window {
        config_name: reading.kind.config_name().map(str::to_owned),
        model_scope: reading.kind.model_scope().map(str::to_owned),
        label: reading.kind.label(),
        used_percent: FULL_PERCENT - reading.left_percent(now_ms),
        resets_at: reading.resets_at.and_then(timestamp),
    }
}

/// Every signed-in subscription, a hub's included, whose reading the node
/// tells that hub and is [`reading_due`] at `now_ms`, as `(provider,
/// provider account)`. Keys report no quota to ask for.
fn subscriptions(pools: &[ProviderPool], now_ms: u64) -> Vec<(String, String)> {
    pools
        .iter()
        .flat_map(|ProviderPool { pool, .. }| {
            pool.provider_accounts
                .iter()
                .filter(move |provider_account| {
                    (provider_account.reads_own_quota()
                        || provider_account.kind == ProviderAccountKind::HubSubscription)
                        && reading_due(provider_account.read_at, now_ms)
                })
                .map(|provider_account| (pool.provider.clone(), provider_account.name.clone()))
        })
        .collect()
}

/// Every subscription a hub lends, as `(provider, provider_account)`.
fn borrowed(pools: &[ProviderPool]) -> Vec<(String, String)> {
    pools
        .iter()
        .flat_map(|ProviderPool { pool, .. }| {
            pool.provider_accounts
                .iter()
                .filter(|provider_account| {
                    provider_account.kind == ProviderAccountKind::HubSubscription
                })
                .map(|provider_account| (pool.provider.clone(), provider_account.name.clone()))
        })
        .collect()
}

fn timestamp(millis: u64) -> Option<Timestamp> {
    Timestamp::from_millisecond(i64::try_from(millis).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::Mutex;
    use std::sync::mpsc::{self, Receiver, Sender, SyncSender};

    use tracing::Level;
    use tracing_subscriber::fmt::MakeWriter;

    use caudra_providers::Billing;
    use caudra_providers::provider_accounts::WindowKind;
    use caudra_storage::provider_accounts::{AccountIdentity, ProviderAccountName};
    use http::Method;
    use http::header::{ETAG, IF_MATCH};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::*;
    use crate::precondition::REVISION_REQUIRED_KIND;
    use crate::test_server::{Reply, TestServer, self_path};

    const PROVIDER: &str = "anthropic";
    const DISPLAY: &str = "Anthropic";
    const SUBSCRIPTION: &str = "work";
    const KEY: &str = "spare";
    const HUB_SUBSCRIPTION: &str = "work-hub";
    const MASKED_KEY: &str = "sk-ant-...WXYZ";
    const ENV_VAR: &str = "ANTHROPIC_API_KEY";
    const EMAIL: &str = "ada@example.com";
    const SUBJECT: &str = "org-0042";
    const PLAN: &str = "max";
    const NOW_MS: u64 = 1_800_000_000_000;
    const READING_AGE_SECS: u64 = 90;
    const HOUR_MS: u64 = 3_600_000;
    const FIVE_HOUR_USED: f32 = 30.0;
    const LEFT_PERCENT: u8 = 70;
    const WEEKLY_USED: f32 = 97.0;
    const SWITCH_BELOW: u8 = 5;
    const PREFER_BELOW: u8 = 20;
    const WAIT: Duration = Duration::from_secs(10);
    const UNAUTHORIZED: u16 = 401;
    const REFUSED_STATUS: &str = "status=401";
    const REFRESHING_FIELD: &str = "refreshing";
    const FRESH_AGE_SECS: u64 = 30;
    const MINUTE_MS: u64 = 60_000;
    /// Every field a provider account lists. One more is a decision to review, as
    /// none may carry a credential.
    const PROVIDER_ACCOUNT_FIELDS: [&str; 17] = [
        "fallback",
        "kind",
        "left_percent",
        "lend_only",
        "name",
        "observed_at",
        "orderable",
        "pin",
        "pinnable",
        "pinned",
        "plan",
        "rate_limited_until",
        "reading_age_secs",
        "state",
        "takes_fallback",
        "takes_lend_only",
        "windows",
    ];
    const REVISION_FIELD: &str = "revision";
    const KIND_FIELD: &str = "kind";
    const APPLIES_FIELD: &str = "applies";
    const STALE_REVISION: &str = "41";
    const HUB: &str = "hub-fingerprint";
    const HUB_PIN: &str = "hub:hub-fingerprint/work";
    const SELECTION_FIELD_NAME: &str = "selection";
    const EFFECTIVE_FIELD: &str = "effective_selection";
    const AUTO: &str = "auto";
    const ACROSS: [&str; 2] = ["anthropic", "openai"];
    const RENAMED: &str = "team";

    /// A provider and one of its provider accounts, by name.
    type Named = (String, String);

    struct Fixture {
        pools: Vec<PoolStatus>,
        stored: BTreeMap<String, SavedSelection>,
        asked: Mutex<SyncSender<(String, String)>>,
        told: Mutex<Sender<(String, String)>>,
        /// Moves with each change it takes.
        revision: Mutex<u64>,
        changed: Mutex<Vec<(String, PoolChange)>>,
        renamed: Mutex<Vec<Named>>,
    }

    fn provider_pools(pools: &[PoolStatus]) -> Vec<ProviderPool> {
        pools
            .iter()
            .map(|pool| ProviderPool {
                display: DISPLAY.to_owned(),
                pool: pool.clone(),
            })
            .collect()
    }

    impl PoolSource for Fixture {
        fn pools(&self) -> Vec<ProviderPool> {
            provider_pools(&self.pools)
        }

        fn editable(&self, _: &StateDir) -> Result<Editable, PoolChangeError> {
            Ok(Editable {
                revision: self.revision.lock().unwrap().to_string(),
                pools: provider_pools(&self.pools),
                stored: self.stored.clone(),
                across: ACROSS.map(str::to_owned).to_vec(),
            })
        }

        fn read_quota(&self, provider: &str, provider_account: &str) -> Result<(), AgentError> {
            self.asked
                .lock()
                .unwrap()
                .send((provider.to_owned(), provider_account.to_owned()))
                .unwrap();
            Ok(())
        }

        fn read_vault_quota(
            &self,
            _: &ResolvedProviderAccount,
        ) -> Result<Option<ProviderUsage>, AgentError> {
            Ok(None)
        }

        fn tell_hub(&self, provider: &str, provider_account: &str) -> Result<(), AgentError> {
            self.told
                .lock()
                .unwrap()
                .send((provider.to_owned(), provider_account.to_owned()))
                .unwrap();
            Ok(())
        }

        /// Checks `change` as the node's own write does, and records it.
        fn change(
            &self,
            _: &StateDir,
            provider: &str,
            expected: &str,
            change: &PoolChange,
        ) -> Result<PoolChanged, PoolChangeError> {
            let mut revision = self.revision.lock().unwrap();
            if revision.to_string() != expected {
                return Err(PoolChangeError::Stale);
            }
            let pool = self
                .pools
                .iter()
                .find(|pool| pool.provider == provider)
                .ok_or_else(|| PoolChangeError::UnknownProvider(provider.to_owned()))?;
            change.check(pool, &SavedSelection::Own(pool.selection.clone()))?;
            *revision += 1;
            self.changed
                .lock()
                .unwrap()
                .push((provider.to_owned(), change.clone()));
            Ok(PoolChanged {
                revision: revision.to_string(),
                overridden: pool.overridden,
            })
        }

        fn change_across(
            &self,
            _: &StateDir,
            expected: &str,
            _: &[String],
        ) -> Result<String, PoolChangeError> {
            let mut revision = self.revision.lock().unwrap();
            if revision.to_string() != expected {
                return Err(PoolChangeError::Stale);
            }
            *revision += 1;
            Ok(revision.to_string())
        }

        /// Refuses as the node's own rename does, and records it.
        fn rename(
            &self,
            _: &StateDir,
            provider: &str,
            expected: &str,
            from: &ProviderAccountName,
            to: &ProviderAccountName,
        ) -> Result<String, PoolChangeError> {
            let mut revision = self.revision.lock().unwrap();
            if revision.to_string() != expected {
                return Err(PoolChangeError::Stale);
            }
            let names: Vec<&str> = self
                .pools
                .iter()
                .filter(|pool| pool.provider == provider)
                .flat_map(|pool| &pool.provider_accounts)
                .map(|provider_account| provider_account.name.as_str())
                .collect();
            if !names.contains(&from.as_str()) {
                return Err(PoolChangeError::UnknownProviderAccount {
                    provider: provider.to_owned(),
                    name: from.to_string(),
                });
            }
            if names.contains(&to.as_str()) {
                return Err(PoolChangeError::ProviderAccountExists {
                    provider: provider.to_owned(),
                    name: to.to_string(),
                });
            }
            *revision += 1;
            self.renamed
                .lock()
                .unwrap()
                .push((from.to_string(), to.to_string()));
            Ok(revision.to_string())
        }
    }

    fn provider_account(
        name: &str,
        kind: ProviderAccountKind,
        tier: ProviderAccountTier,
    ) -> ProviderAccountStatus {
        ProviderAccountStatus {
            name: name.to_owned(),
            hub_provider_account: None,
            hub: None,
            kind,
            billing: match kind {
                ProviderAccountKind::Subscription => Billing::Subscription,
                _ => Billing::Api,
            },
            fallback: false,
            lend_only: false,
            configured: true,
            identity: AccountIdentity {
                subject: Some(SUBJECT.to_owned()),
                email: Some(EMAIL.to_owned()),
                organization: None,
                plan: Some(PLAN.to_owned()),
            },
            login_ends_at: None,
            masked_key: (kind != ProviderAccountKind::Subscription).then(|| MASKED_KEY.to_owned()),
            env_var: (kind == ProviderAccountKind::EnvKey).then(|| ENV_VAR.to_owned()),
            windows: Vec::new(),
            observed_at: 0,
            read_at: 0,
            blocked_until: None,
            tier,
            left_percent: None,
            tightest_window: None,
        }
    }

    fn reading() -> ProviderAccountStatus {
        ProviderAccountStatus {
            windows: vec![
                QuotaWindow {
                    kind: WindowKind::FiveHour,
                    used_percent: FIVE_HOUR_USED,
                    resets_at: Some(NOW_MS + HOUR_MS),
                    length_secs: None,
                },
                QuotaWindow {
                    kind: WindowKind::Weekly,
                    used_percent: WEEKLY_USED,
                    resets_at: Some(NOW_MS - HOUR_MS),
                    length_secs: None,
                },
            ],
            observed_at: NOW_MS - READING_AGE_SECS * MILLIS_PER_SECOND,
            read_at: NOW_MS - READING_AGE_SECS * MILLIS_PER_SECOND,
            left_percent: Some(LEFT_PERCENT),
            ..provider_account(
                SUBSCRIPTION,
                ProviderAccountKind::Subscription,
                ProviderAccountTier::Healthy,
            )
        }
    }

    fn pool(
        selection: ProviderAccountSelection,
        provider_accounts: Vec<ProviderAccountStatus>,
    ) -> PoolStatus {
        PoolStatus {
            provider: PROVIDER.to_owned(),
            selection,
            overridden: false,
            strategy: SwitchStrategy::default(),
            switch_below: SWITCH_BELOW,
            prefer_below: PREFER_BELOW,
            windows: None,
            provider_accounts,
            next: None,
        }
    }

    /// A server whose every read of a subscription's quota waits until the
    /// test takes it from the receiver.
    fn serving(pools: Vec<PoolStatus>) -> (TestServer, Receiver<Named>) {
        let (server, was_asked, _, _) = telling(pools);
        (server, was_asked)
    }

    /// [`serving`], with what the server tells each hub of a borrowed
    /// subscription's reading, and the source that records each change.
    fn telling(
        pools: Vec<PoolStatus>,
    ) -> (TestServer, Receiver<Named>, Receiver<Named>, Arc<Fixture>) {
        storing(pools, BTreeMap::new())
    }

    /// [`telling`], with the selections `stored` saves.
    fn storing(
        pools: Vec<PoolStatus>,
        stored: BTreeMap<String, SavedSelection>,
    ) -> (TestServer, Receiver<Named>, Receiver<Named>, Arc<Fixture>) {
        let (asked, was_asked) = mpsc::sync_channel(0);
        let (told, was_told) = mpsc::channel();
        let fixture = Arc::new(Fixture {
            pools,
            stored,
            asked: Mutex::new(asked),
            told: Mutex::new(told),
            revision: Mutex::default(),
            changed: Mutex::default(),
            renamed: Mutex::default(),
        });
        let server = TestServer::start_with_access(Access {
            provider_accounts: Some(Arc::clone(&fixture) as _),
            ..Access::default()
        });
        (server, was_asked, was_told, fixture)
    }

    /// A signed-in server over `pools`, and what it changed.
    struct Managed {
        server: TestServer,
        token: String,
        fixture: Arc<Fixture>,
    }

    impl Managed {
        fn start(pools: Vec<PoolStatus>) -> Self {
            Self::storing(pools, BTreeMap::new())
        }

        fn storing(pools: Vec<PoolStatus>, stored: BTreeMap<String, SavedSelection>) -> Self {
            let (server, _, _, fixture) = storing(pools, stored);
            let token = server.device_token();
            Self {
                server,
                token,
                fixture,
            }
        }

        fn list(&self) -> (Reply, Value) {
            let reply =
                self.server
                    .send(Method::GET, &self_path(PROVIDER_ACCOUNTS_PATH), |request| {
                        request.bearer_auth(&self.token)
                    });
            let body = serde_json::from_str(&reply.body).unwrap();
            (reply, body)
        }

        fn revision(&self) -> String {
            self.list().1[REVISION_FIELD].as_str().unwrap().to_owned()
        }

        fn change(&self, revision: Option<&str>, change: Value) -> (Reply, Value) {
            let path = PROVIDER_PATH.replace("{provider}", PROVIDER);
            self.write(Method::PATCH, &path, revision, change)
        }

        fn write(
            &self,
            method: Method,
            path: &str,
            revision: Option<&str>,
            change: Value,
        ) -> (Reply, Value) {
            let reply = self.server.send(method, &self_path(path), |request| {
                let request = request.bearer_auth(&self.token).json(&change);
                match revision {
                    Some(revision) => request.header(IF_MATCH, format!("\"{revision}\"")),
                    None => request,
                }
            });
            let body = serde_json::from_str(&reply.body).unwrap_or(Value::Null);
            (reply, body)
        }

        fn changes(&self) -> usize {
            self.fixture.changed.lock().unwrap().len()
        }
    }

    fn with_hub_provider_account() -> Vec<PoolStatus> {
        vec![pool(
            ProviderAccountSelection::Auto,
            vec![
                provider_account(
                    SUBSCRIPTION,
                    ProviderAccountKind::Subscription,
                    ProviderAccountTier::Healthy,
                ),
                ProviderAccountStatus {
                    hub_provider_account: Some(SUBSCRIPTION.to_owned()),
                    hub: Some(HUB.to_owned()),
                    ..provider_account(
                        HUB_SUBSCRIPTION,
                        ProviderAccountKind::HubSubscription,
                        ProviderAccountTier::Healthy,
                    )
                },
            ],
        )]
    }

    fn both_kinds() -> Vec<PoolStatus> {
        vec![pool(
            ProviderAccountSelection::Auto,
            vec![
                provider_account(
                    SUBSCRIPTION,
                    ProviderAccountKind::Subscription,
                    ProviderAccountTier::Healthy,
                ),
                provider_account(
                    KEY,
                    ProviderAccountKind::EnvKey,
                    ProviderAccountTier::Healthy,
                ),
            ],
        )]
    }

    #[test_case(Method::GET, PROVIDER_ACCOUNTS_PATH ; "list")]
    #[test_case(Method::POST, PROVIDER_ACCOUNTS_REFRESH_PATH ; "refresh")]
    fn provider_accounts_need_a_sign_in(method: Method, path: &str) {
        let (server, _) = serving(both_kinds());

        let refused = server.send(method, &self_path(path), |request| request);

        assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn provider_accounts_list_no_provider_account() {
        let (server, _) = serving(both_kinds());
        let token = server.device_token();

        let reply = server.send(Method::GET, &self_path(PROVIDER_ACCOUNTS_PATH), |request| {
            request.bearer_auth(&token)
        });

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let body: Value = serde_json::from_str(&reply.body).unwrap();
        let provider_accounts = body["providers"][0]["accounts"].as_array().unwrap();
        assert_eq!(provider_accounts.len(), 2);
        for provider_account in provider_accounts {
            let mut fields: Vec<&str> = provider_account
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            fields.sort_unstable();
            assert_eq!(fields, PROVIDER_ACCOUNT_FIELDS);
        }
        for secret in [MASKED_KEY, ENV_VAR, EMAIL, SUBJECT] {
            assert!(!reply.body.contains(secret), "{secret} in {}", reply.body);
        }
    }

    fn refreshing(server: &TestServer, token: &str) -> Value {
        let listed = server.send(Method::GET, &self_path(PROVIDER_ACCOUNTS_PATH), |request| {
            request.bearer_auth(token)
        });
        let body: Value = serde_json::from_str(&listed.body).unwrap();
        body[REFRESHING_FIELD].clone()
    }

    /// The list says a refresh is under way from the moment the node
    /// accepts it, so a page reads it again until the readings arrive.
    #[test]
    fn the_list_says_an_accepted_refresh_is_under_way_while_it_reads() {
        let (server, was_asked) = serving(both_kinds());
        let token = server.device_token();
        assert_eq!(refreshing(&server, &token), false);

        let reply = server.send(
            Method::POST,
            &self_path(PROVIDER_ACCOUNTS_REFRESH_PATH),
            |request| request.bearer_auth(&token),
        );

        assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
        assert_eq!(refreshing(&server, &token), true);
        assert_eq!(
            was_asked.recv_timeout(WAIT).unwrap(),
            (PROVIDER.to_owned(), SUBSCRIPTION.to_owned())
        );
    }

    #[test]
    fn refresh_asks_for_a_hub_subscriptions_reading() {
        let lent = provider_account(
            HUB_SUBSCRIPTION,
            ProviderAccountKind::HubSubscription,
            ProviderAccountTier::Healthy,
        );
        let (server, was_asked) = serving(vec![pool(ProviderAccountSelection::Auto, vec![lent])]);
        let token = server.device_token();

        let reply = server.send(
            Method::POST,
            &self_path(PROVIDER_ACCOUNTS_REFRESH_PATH),
            |request| request.bearer_auth(&token),
        );

        assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
        assert_eq!(
            was_asked.recv_timeout(WAIT).unwrap(),
            (PROVIDER.to_owned(), HUB_SUBSCRIPTION.to_owned())
        );
    }

    /// A provider that refuses every reading, saying what the provider account is.
    struct Refusing(Vec<PoolStatus>);

    impl PoolSource for Refusing {
        fn pools(&self) -> Vec<ProviderPool> {
            provider_pools(&self.0)
        }

        /// The selections do not read.
        fn editable(&self, _: &StateDir) -> Result<Editable, PoolChangeError> {
            Err(PoolChangeError::Selection(StorageError::Io(
                io::ErrorKind::PermissionDenied.into(),
            )))
        }

        fn read_quota(&self, _: &str, _: &str) -> Result<(), AgentError> {
            Err(AgentError::api(
                UNAUTHORIZED,
                format!("{EMAIL} ({SUBJECT}) may not read {MASKED_KEY}"),
            ))
        }

        fn read_vault_quota(
            &self,
            _: &ResolvedProviderAccount,
        ) -> Result<Option<ProviderUsage>, AgentError> {
            Ok(None)
        }

        fn tell_hub(&self, _: &str, _: &str) -> Result<(), AgentError> {
            Ok(())
        }

        fn change(
            &self,
            _: &StateDir,
            _: &str,
            _: &str,
            _: &PoolChange,
        ) -> Result<PoolChanged, PoolChangeError> {
            Err(PoolChangeError::Stale)
        }

        fn change_across(
            &self,
            _: &StateDir,
            _: &str,
            _: &[String],
        ) -> Result<String, PoolChangeError> {
            Err(PoolChangeError::Stale)
        }

        fn rename(
            &self,
            _: &StateDir,
            _: &str,
            _: &str,
            _: &ProviderAccountName,
            _: &ProviderAccountName,
        ) -> Result<String, PoolChangeError> {
            Err(PoolChangeError::Stale)
        }
    }

    #[test]
    fn a_refused_reading_logs_the_kind_of_failure_and_never_what_the_provider_said() {
        let logs: &'static Mutex<Vec<u8>> = Box::leak(Box::default());
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(Level::TRACE)
            .with_ansi(false)
            .with_writer(move || logs.make_writer())
            .finish();

        tracing::subscriber::with_default(subscriber, || {
            read_subscriptions(&Refusing(both_kinds()));
        });

        let logged = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
        let line = logged
            .lines()
            .find(|line| line.contains(NO_NEW_READING))
            .unwrap();
        assert!(line.contains(REFUSED_STATUS), "{line}");
        for secret in [EMAIL, SUBJECT, MASKED_KEY] {
            assert!(!logged.contains(secret), "{secret} in {logged}");
        }
    }

    #[test]
    fn only_subscriptions_are_asked_for_a_reading() {
        let pools: Vec<ProviderPool> = both_kinds()
            .into_iter()
            .map(|pool| ProviderPool {
                display: DISPLAY.to_owned(),
                pool,
            })
            .collect();

        assert_eq!(
            subscriptions(&pools, NOW_MS),
            [(PROVIDER.to_owned(), SUBSCRIPTION.to_owned())]
        );
    }

    /// Windows read under a minute ago are kept, so opening the page again
    /// and again asks the provider no more than once a minute. A block just
    /// now moves the reading's time but reads no windows.
    #[test_case(NOW_MS - FRESH_AGE_SECS * MILLIS_PER_SECOND, false ; "fresh")]
    #[test_case(NOW_MS - MINUTE_MS, true ; "a_minute_old")]
    #[test_case(NOW_MS - READING_AGE_SECS * MILLIS_PER_SECOND, true ; "older_than_a_minute")]
    #[test_case(0, true ; "no_windows_read")]
    #[test_case(NOW_MS + HOUR_MS, true ; "read_after_now_by_a_clock_set_back_since")]
    fn only_windows_a_minute_old_are_asked_again(read_at: u64, asked: bool) {
        let pools = vec![ProviderPool {
            display: DISPLAY.to_owned(),
            pool: pool(
                ProviderAccountSelection::Auto,
                vec![ProviderAccountStatus {
                    observed_at: NOW_MS,
                    read_at,
                    ..reading()
                }],
            ),
        }];

        assert_eq!(!subscriptions(&pools, NOW_MS).is_empty(), asked);
    }

    /// A hub that restarted holds no reading, so each refresh tells it the
    /// windows of every subscription it lends, read just now or not.
    #[test]
    fn a_refresh_tells_the_hub_a_fresh_reading_it_did_not_ask_for() {
        let read_at = now_millis();
        let lent = ProviderAccountStatus {
            name: HUB_SUBSCRIPTION.to_owned(),
            kind: ProviderAccountKind::HubSubscription,
            read_at,
            ..reading()
        };
        let own = ProviderAccountStatus {
            read_at,
            ..reading()
        };
        let (server, was_asked, was_told, _) =
            telling(vec![pool(ProviderAccountSelection::Auto, vec![own, lent])]);
        let token = server.device_token();

        let reply = server.send(
            Method::POST,
            &self_path(PROVIDER_ACCOUNTS_REFRESH_PATH),
            |request| request.bearer_auth(&token),
        );

        assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
        assert_eq!(
            was_told.recv_timeout(WAIT).unwrap(),
            (PROVIDER.to_owned(), HUB_SUBSCRIPTION.to_owned())
        );
        assert!(was_asked.try_recv().is_err());
    }

    #[test]
    fn a_reading_lists_each_window_and_its_age() {
        let pinned = pool(
            ProviderAccountSelection::Pinned(ProviderAccountName::new(SUBSCRIPTION).unwrap()),
            vec![reading()],
        );

        let listed = listing(
            vec![ProviderPool {
                display: DISPLAY.to_owned(),
                pool: pinned,
            }],
            &BTreeMap::new(),
            NOW_MS,
        );

        let expected = [ProviderAccounts {
            provider: PROVIDER.to_owned(),
            name: DISPLAY.to_owned(),
            auto: false,
            selection: ProviderAccountSelection::Auto.to_string(),
            effective_selection: SUBSCRIPTION.to_owned(),
            overridden: false,
            locked_by: None,
            strategy: SwitchStrategy::default(),
            switch_below: SWITCH_BELOW,
            prefer_below: PREFER_BELOW,
            windows: None,
            next: None,
            accounts: vec![ProviderAccount {
                name: SUBSCRIPTION.to_owned(),
                hub_provider_account: None,
                kind: Kind::Subscription,
                state: ProviderAccountState::Healthy,
                pinned: true,
                pin: Some(SUBSCRIPTION.to_owned()),
                pinnable: true,
                orderable: true,
                fallback: false,
                takes_fallback: false,
                lend_only: false,
                takes_lend_only: true,
                plan: Some(PLAN.to_owned()),
                login_ends_at: None,
                left_percent: Some(LEFT_PERCENT),
                windows: vec![
                    Window {
                        config_name: WindowKind::FiveHour.config_name().map(str::to_owned),
                        model_scope: None,
                        label: WindowKind::FiveHour.label(),
                        used_percent: FIVE_HOUR_USED,
                        resets_at: timestamp(NOW_MS + HOUR_MS),
                    },
                    Window {
                        config_name: WindowKind::Weekly.config_name().map(str::to_owned),
                        model_scope: None,
                        label: WindowKind::Weekly.label(),
                        used_percent: 0.0,
                        resets_at: timestamp(NOW_MS - HOUR_MS),
                    },
                ],
                observed_at: timestamp(NOW_MS - READING_AGE_SECS * MILLIS_PER_SECOND),
                reading_age_secs: Some(READING_AGE_SECS),
                rate_limited_until: None,
            }],
        }];
        assert_eq!(listed, expected);
    }

    #[test_case(ProviderAccountKind::Subscription, ProviderAccountTier::Low, Kind::Subscription, ProviderAccountState::Low ; "low_subscription")]
    #[test_case(ProviderAccountKind::ConfigKey, ProviderAccountTier::Spent, Kind::ApiKey, ProviderAccountState::Spent ; "spent_key")]
    #[test_case(ProviderAccountKind::SignedOut, ProviderAccountTier::Healthy, Kind::SignedOut, ProviderAccountState::SignedOut ; "signed_out")]
    fn each_provider_account_says_its_kind_and_state(
        kind: ProviderAccountKind,
        tier: ProviderAccountTier,
        expected_kind: Kind,
        expected_state: ProviderAccountState,
    ) {
        let listed = listed(&provider_account(KEY, kind, tier), None, NOW_MS);

        assert_eq!(
            (
                listed.kind,
                listed.state,
                listed.observed_at,
                listed.reading_age_secs
            ),
            (expected_kind, expected_state, None, None)
        );
    }

    #[test_case(NOW_MS + HOUR_MS, ProviderAccountState::Healthy ; "soon")]
    #[test_case(NOW_MS, ProviderAccountState::SignedOut ; "ended")]
    fn a_login_that_ends_says_when(login_ends_at: u64, expected: ProviderAccountState) {
        let status = ProviderAccountStatus {
            login_ends_at: Some(login_ends_at),
            ..reading()
        };

        let listed = listed(&status, None, NOW_MS);

        assert_eq!(
            (listed.kind, listed.state, listed.login_ends_at),
            (Kind::Subscription, expected, timestamp(login_ends_at))
        );
    }

    #[test]
    fn a_provider_without_provider_accounts_is_left_out() {
        let empty = ProviderPool {
            display: DISPLAY.to_owned(),
            pool: pool(ProviderAccountSelection::Auto, Vec::new()),
        };

        assert!(listing(vec![empty], &BTreeMap::new(), NOW_MS).is_empty());
    }

    #[test]
    fn the_list_names_its_revision_in_the_body_and_the_etag() {
        let managed = Managed::start(both_kinds());

        let (reply, body) = managed.list();

        let revision = body[REVISION_FIELD].as_str().unwrap();
        assert_eq!(
            reply.headers[ETAG].to_str().unwrap(),
            format!("\"{revision}\"")
        );
        assert_eq!(body["across"], json!(ACROSS));
    }

    #[test]
    fn a_change_moves_the_revision_and_applies_now() {
        let managed = Managed::start(both_kinds());
        let revision = managed.revision();

        let (reply, body) = managed.change(Some(&revision), json!({ "strategy": "ordered" }));

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_ne!(body[REVISION_FIELD].as_str().unwrap(), revision);
        assert_eq!(body[REVISION_FIELD], json!(managed.revision()));
        assert_eq!(body[APPLIES_FIELD], json!(Applies::Now));
        assert_eq!(
            managed.fixture.changed.lock().unwrap()[0],
            (
                PROVIDER.to_owned(),
                PoolChange {
                    strategy: Some(SwitchStrategy::Ordered),
                    ..PoolChange::default()
                }
            )
        );
    }

    #[test]
    fn a_change_makes_a_saved_provider_account_lend_only() {
        let managed = Managed::start(both_kinds());
        let revision = managed.revision();

        let (reply, _) = managed.change(
            Some(&revision),
            json!({ LEND_ONLY_FIELD: { SUBSCRIPTION: true } }),
        );

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(
            managed.fixture.changed.lock().unwrap()[0],
            (
                PROVIDER.to_owned(),
                PoolChange {
                    lend_only: BTreeMap::from([(SUBSCRIPTION.to_owned(), true)]),
                    ..PoolChange::default()
                }
            )
        );
    }

    #[test_case(Some(STALE_REVISION), StatusCode::PRECONDITION_FAILED, STALE_KIND ; "stale")]
    #[test_case(None, StatusCode::PRECONDITION_REQUIRED, REVISION_REQUIRED_KIND ; "no_revision")]
    fn a_change_without_the_current_revision_changes_nothing(
        revision: Option<&str>,
        status: StatusCode,
        kind: &str,
    ) {
        let managed = Managed::start(both_kinds());

        let (reply, body) = managed.change(revision, json!({ "strategy": "ordered" }));

        assert_eq!(
            (reply.status, body[KIND_FIELD].as_str()),
            (status, Some(kind))
        );
        assert_eq!(managed.changes(), 0);
    }

    #[test_case(json!({ "order": [SUBSCRIPTION, HUB_SUBSCRIPTION] }), HUB_PROVIDER_ACCOUNT_KIND ; "hub_slot_in_order")]
    #[test_case(json!({ "switch_below": 30, "prefer_below": 20 }), INVALID_KIND ; "switch_above_prefer")]
    #[test_case(json!({ "prefer_below": 101 }), INVALID_KIND ; "prefer_above_full")]
    #[test_case(json!({ "selection": "nobody" }), UNKNOWN_PROVIDER_ACCOUNT_KIND ; "pin_of_an_unknown_provider_account")]
    #[test_case(json!({ "fallback": { SUBSCRIPTION: true } }), NOT_A_KEY_KIND ; "fallback_on_a_subscription")]
    #[test_case(json!({ "lend_only": { HUB_SUBSCRIPTION: true } }), NOT_ORDERABLE_KIND ; "lend_only_on_a_hub_provider_account")]
    fn a_change_the_pool_cannot_take_is_refused(change: Value, kind: &str) {
        let managed = Managed::start(with_hub_provider_account());
        let revision = managed.revision();

        let (reply, body) = managed.change(Some(&revision), change);

        assert_eq!(
            (reply.status, body[KIND_FIELD].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some(kind)),
            "{}",
            reply.body
        );
        assert_eq!(managed.changes(), 0);
    }

    fn rename_path(name: &str) -> String {
        RENAME_PATH
            .replace("{provider}", PROVIDER)
            .replace("{name}", name)
    }

    #[test]
    fn a_rename_moves_the_revision_and_applies_now() {
        let managed = Managed::start(both_kinds());
        let revision = managed.revision();

        let (reply, body) = managed.write(
            Method::POST,
            &rename_path(SUBSCRIPTION),
            Some(&revision),
            json!({ "to": RENAMED }),
        );

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(body[REVISION_FIELD], json!(managed.revision()));
        assert_eq!(body[APPLIES_FIELD], json!(Applies::Now));
        assert_eq!(
            *managed.fixture.renamed.lock().unwrap(),
            [(SUBSCRIPTION.to_owned(), RENAMED.to_owned())]
        );
    }

    #[test_case(SUBSCRIPTION, json!({ "to": KEY }), StatusCode::CONFLICT, PROVIDER_ACCOUNT_EXISTS_KIND ; "onto_another_provider_account")]
    #[test_case("nobody", json!({ "to": RENAMED }), StatusCode::NOT_FOUND, UNKNOWN_PROVIDER_ACCOUNT_KIND ; "an_unknown_provider_account")]
    #[test_case("Not-A-Name", json!({ "to": RENAMED }), StatusCode::NOT_FOUND, UNKNOWN_PROVIDER_ACCOUNT_KIND ; "a_path_no_name_takes")]
    #[test_case(SUBSCRIPTION, json!({ "to": "Not A Name" }), StatusCode::UNPROCESSABLE_ENTITY, INVALID_KIND ; "an_invalid_name")]
    #[test_case(SUBSCRIPTION, json!({ "to": AUTO }), StatusCode::UNPROCESSABLE_ENTITY, INVALID_KIND ; "the_reserved_name")]
    #[test_case(SUBSCRIPTION, json!({ "name": RENAMED }), StatusCode::BAD_REQUEST, INVALID_BODY_KIND ; "an_unknown_field")]
    fn a_rename_the_pool_cannot_take_is_refused(
        from: &str,
        body: Value,
        status: StatusCode,
        kind: &str,
    ) {
        let managed = Managed::start(both_kinds());
        let revision = managed.revision();

        let (reply, refusal) =
            managed.write(Method::POST, &rename_path(from), Some(&revision), body);

        assert_eq!(
            (reply.status, refusal[KIND_FIELD].as_str()),
            (status, Some(kind)),
            "{}",
            reply.body
        );
        assert!(managed.fixture.renamed.lock().unwrap().is_empty());
    }

    #[test_case(Some(STALE_REVISION), StatusCode::PRECONDITION_FAILED, STALE_KIND ; "stale")]
    #[test_case(None, StatusCode::PRECONDITION_REQUIRED, REVISION_REQUIRED_KIND ; "no_revision")]
    fn a_rename_without_the_current_revision_changes_nothing(
        revision: Option<&str>,
        status: StatusCode,
        kind: &str,
    ) {
        let managed = Managed::start(both_kinds());

        let (reply, body) = managed.write(
            Method::POST,
            &rename_path(SUBSCRIPTION),
            revision,
            json!({ "to": RENAMED }),
        );

        assert_eq!(
            (reply.status, body[KIND_FIELD].as_str()),
            (status, Some(kind))
        );
        assert!(managed.fixture.renamed.lock().unwrap().is_empty());
    }

    #[test]
    fn an_unknown_field_is_refused_before_anything_is_read() {
        let managed = Managed::start(both_kinds());
        let revision = managed.revision();

        let (reply, body) = managed.change(Some(&revision), json!({ "api_key": "sk" }));

        assert_eq!(
            (reply.status, body[KIND_FIELD].as_str()),
            (StatusCode::BAD_REQUEST, Some(INVALID_BODY_KIND))
        );
    }

    /// `--account` holds the serving process to its choice, so a saved pin
    /// reaches it only once it runs without one.
    #[test]
    fn a_selection_the_process_overrides_applies_at_restart() {
        let pinned =
            ProviderAccountSelection::Pinned(ProviderAccountName::new(SUBSCRIPTION).unwrap());
        let managed = Managed::start(vec![PoolStatus {
            overridden: true,
            ..pool(pinned, both_kinds().remove(0).provider_accounts)
        }]);
        let (_, listed) = managed.list();
        assert_eq!(
            listed["providers"][0]["locked_by"],
            json!(format!("{PROVIDER}{SELECTION_SEPARATOR}{SUBSCRIPTION}"))
        );
        assert_eq!(
            (
                &listed["providers"][0][SELECTION_FIELD_NAME],
                &listed["providers"][0][EFFECTIVE_FIELD]
            ),
            (&json!(AUTO), &json!(SUBSCRIPTION))
        );

        let (selected, selected_body) = managed.change(
            Some(listed[REVISION_FIELD].as_str().unwrap()),
            json!({ "selection": "auto" }),
        );
        let (tuned, tuned_body) =
            managed.change(Some(&managed.revision()), json!({ "switch_below": 1 }));

        assert_eq!(
            (selected.status, tuned.status),
            (StatusCode::OK, StatusCode::OK)
        );
        assert_eq!(selected_body[APPLIES_FIELD], json!(Applies::Restart));
        assert_eq!(tuned_body[APPLIES_FIELD], json!(Applies::Now));
    }

    /// A hub's provider account is pinned by its hub and the hub's own name, which
    /// keep naming it however the pool names its slot.
    #[test_case(HUB_PIN, StatusCode::OK ; "by_its_hub_and_name")]
    #[test_case(HUB_SUBSCRIPTION, StatusCode::UNPROCESSABLE_ENTITY ; "by_the_pools_name")]
    fn a_hub_provider_account_is_pinned_by_its_hub_and_name(selection: &str, status: StatusCode) {
        let stored = BTreeMap::from([(PROVIDER.to_owned(), HUB_PIN.parse().unwrap())]);
        let managed = Managed::storing(with_hub_provider_account(), stored);
        let (_, listed) = managed.list();
        assert_eq!(listed["providers"][0]["accounts"][1]["pin"], json!(HUB_PIN));
        assert_eq!(listed["providers"][0][SELECTION_FIELD_NAME], json!(HUB_PIN));

        let (reply, _) = managed.change(
            Some(listed[REVISION_FIELD].as_str().unwrap()),
            json!({ "selection": selection }),
        );

        assert_eq!(reply.status, status, "{}", reply.body);
    }

    /// A list that took unreadable selections for every provider on Auto
    /// would let a change made from it overwrite them.
    #[test]
    fn a_list_whose_selections_do_not_read_fails() {
        let server = TestServer::start_with_access(Access {
            provider_accounts: Some(Arc::new(Refusing(both_kinds()))),
            ..Access::default()
        });
        let token = server.device_token();

        let reply = server.send(Method::GET, &self_path(PROVIDER_ACCOUNTS_PATH), |request| {
            request.bearer_auth(&token)
        });

        let body: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(
            (reply.status, body[KIND_FIELD].as_str()),
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Some(SELECTIONS_UNREADABLE_KIND)
            )
        );
    }

    /// A running session keeps the providers it moves across, so the order
    /// reaches new sessions.
    #[test]
    fn the_providers_to_move_across_apply_to_new_sessions() {
        let managed = Managed::start(both_kinds());
        let revision = managed.revision();

        let (reply, body) = managed.write(
            Method::PUT,
            SWITCHING_PATH,
            Some(&revision),
            json!({ "providers": ACROSS }),
        );

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(body[APPLIES_FIELD], json!(Applies::NewSession));
    }

    /// Once every provider account is spent, a new conversation still goes to one
    /// and waits for its reset, which the list says.
    #[test]
    fn next_up_says_when_it_waits_for_a_reset() {
        let spent = PoolStatus {
            next: Some(NextUp {
                name: SUBSCRIPTION.to_owned(),
                exhausted: true,
            }),
            ..pool(ProviderAccountSelection::Auto, vec![reading()])
        };

        let listed = listing(
            vec![ProviderPool {
                display: DISPLAY.to_owned(),
                pool: spent,
            }],
            &BTreeMap::new(),
            NOW_MS,
        );

        assert_eq!(
            listed[0].next,
            Some(Next {
                provider_account: SUBSCRIPTION.to_owned(),
                exhausted: true,
            })
        );
    }
}
