//! `GET manage/accounts`: every provider account `/accounts` in the node's
//! TUI lists, with where its quota stands, and `POST
//! manage/accounts/refresh`, which asks every subscription whose reading is
//! [`reading_due`] for a new one, as opening `/accounts` there does, and
//! answers before they do. The list never carries a credential, a masked
//! key, an environment variable, or an account's email or id at its
//! provider.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use caudra_config::providers::{ProvidersConfig, resolve_display_name};
use caudra_providers::accounts::{
    AccountCredential, AccountKind, AccountStatus, AccountTier, PoolStatus, QuotaWindow,
    fetch_account_usage, fetch_quota, listed_providers, pool_status, report_reading_to_hub,
};
use caudra_providers::{AgentError, Timeouts};
use caudra_storage::accounts::AccountSelection;
use caudra_storage::auth::now_millis;
use futures_lite::future;
use http::StatusCode;
use jiff::Timestamp;
use serde::Serialize;
use tokio::task;

use super::ManageGuard;
use super::logins::Logins;
use crate::Access;
use crate::node::NodeState;

pub(crate) const ACCOUNTS_PATH: &str = "/manage/accounts";
pub(crate) const ACCOUNTS_REFRESH_PATH: &str = "/manage/accounts/refresh";
/// The operations [`super::Capabilities`] lists for these routes.
pub(super) const READ_OPERATION: &str = "accounts.read";
pub(super) const REFRESH_OPERATION: &str = "accounts.refresh";
const FULL_PERCENT: f32 = 100.0;
/// What a provider's error logs say, which never quote the provider's
/// answer: it may echo a credential or an account's email.
const LEFT_OUT: &str = "provider left out of the accounts list";
const NO_NEW_READING: &str = "no new quota reading";
const NOT_TOLD: &str = "a hub was not told a quota reading";
const MILLIS_PER_SECOND: u64 = 1_000;
/// A reading this fresh is kept when a refresh asks again, so a page opened
/// again and again stays clear of a provider's usage limit, as `/accounts`
/// in the TUI does.
const FRESH_READING: Duration = Duration::from_secs(60);

/// Where the accounts and their quota readings come from.
pub(crate) trait AccountSource: Send + Sync {
    /// Every listed provider's accounts. Blocks on storage.
    fn pools(&self) -> Vec<ProviderPool>;
    /// Asks the provider for the account's quota and records what it
    /// reports. Blocks until the provider answers.
    fn read_quota(&self, provider: &str, account: &str) -> Result<(), AgentError>;
    /// Asks the provider for the quota of `credential` alone, outside every
    /// pool, `None` when the provider reports none. Blocks until the
    /// provider answers.
    fn read_vault_quota(
        &self,
        credential: &AccountCredential,
    ) -> Result<Option<Vec<QuotaWindow>>, AgentError>;
    /// Tells the hub that lends the account the windows this process holds
    /// of it, read however long ago.
    fn tell_hub(&self, provider: &str, account: &str) -> Result<(), AgentError>;
}

pub(crate) struct ProviderPool {
    /// The name the user knows the provider by, as `/login` lists it.
    pub display: String,
    pub pool: PoolStatus,
}

/// The accounts the TUI's `/accounts` reads, in the providers' registry.
struct Registry;

impl AccountSource for Registry {
    fn pools(&self) -> Vec<ProviderPool> {
        let config = ProvidersConfig::load();
        listed_providers()
            .into_iter()
            .filter_map(|provider| match pool_status(&provider, None) {
                Ok(pool) => Some(ProviderPool {
                    display: resolve_display_name(&provider, config.get(&provider)),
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

    fn read_quota(&self, provider: &str, account: &str) -> Result<(), AgentError> {
        future::block_on(fetch_account_usage(provider, account, Timeouts::default())).map(drop)
    }

    fn read_vault_quota(
        &self,
        credential: &AccountCredential,
    ) -> Result<Option<Vec<QuotaWindow>>, AgentError> {
        future::block_on(fetch_quota(credential, Timeouts::default()))
    }

    fn tell_hub(&self, provider: &str, account: &str) -> Result<(), AgentError> {
        report_reading_to_hub(provider, account)
    }
}

#[cfg(test)]
pub(crate) fn source(access: &Access) -> Arc<dyn AccountSource> {
    access.accounts.clone().unwrap_or_else(registry)
}

#[cfg(not(test))]
pub(crate) fn source(_: &Access) -> Arc<dyn AccountSource> {
    registry()
}

/// The accounts of this machine's providers' registry.
pub(crate) fn registry() -> Arc<dyn AccountSource> {
    Arc::new(Registry)
}

pub(crate) struct Accounts {
    source: Arc<dyn AccountSource>,
    refreshing: AtomicBool,
    pub logins: Logins,
}

impl Accounts {
    pub(crate) fn new(source: Arc<dyn AccountSource>) -> Self {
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
fn read_subscriptions(source: &dyn AccountSource) {
    let pools = source.pools();
    for (provider, account) in subscriptions(&pools, now_millis()) {
        if let Err(error) = source.read_quota(&provider, &account) {
            tracing::warn!(
                %provider,
                %account,
                kind = error.kind(),
                status = error.status(),
                "{NO_NEW_READING}"
            );
        }
    }
    for (provider, account) in borrowed(&pools) {
        if let Err(error) = source.tell_hub(&provider, &account) {
            tracing::warn!(%provider, %account, kind = error.kind(), "{NOT_TOLD}");
        }
    }
}

/// Lets the next refresh start once this one ends, however it ends.
struct Refreshing(Arc<Accounts>);

impl Drop for Refreshing {
    fn drop(&mut self) {
        self.0.refreshing.store(false, Ordering::Release);
    }
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize, PartialEq))]
pub(crate) struct AccountsList {
    pub providers: Vec<ProviderAccounts>,
    /// A refresh is asking the providers, so the readings may change soon.
    pub refreshing: bool,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize, PartialEq))]
pub(crate) struct ProviderAccounts {
    /// The provider's id, such as `anthropic`.
    pub provider: String,
    pub name: String,
    /// Auto chooses the account, else one is pinned.
    pub auto: bool,
    /// The selection comes from `--account` or `CAUDRA_ACCOUNT`.
    pub overridden: bool,
    pub switch_below: u8,
    pub prefer_below: u8,
    pub accounts: Vec<Account>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize, PartialEq))]
pub(crate) struct Account {
    pub name: String,
    /// The hub's own name for an account the hub lends, which the page
    /// shows as `work (hub)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hub_account: Option<String>,
    pub kind: Kind,
    pub state: AccountState,
    pub pinned: bool,
    /// A key Auto may move a conversation onto once every subscription is spent.
    pub fallback: bool,
    pub plan: Option<String>,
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
pub(crate) enum AccountState {
    Healthy,
    Low,
    Spent,
    SignedOut,
    /// A hub account with no lease while its hub is unreachable.
    HubUnreachable,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize, PartialEq))]
pub(crate) struct Window {
    /// Such as `5h`, `weekly`, or `weekly opus`.
    pub label: String,
    /// 0 once the window has reset.
    pub used_percent: f32,
    pub resets_at: Option<Timestamp>,
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(ACCOUNTS_PATH, get(list))
        .route(ACCOUNTS_REFRESH_PATH, post(refresh))
}

async fn list(State(state): State<Arc<NodeState>>) -> Result<Json<AccountsList>, StatusCode> {
    let accounts = Arc::clone(&state.accounts);
    task::spawn_blocking(move || AccountsList {
        refreshing: accounts.refreshing.load(Ordering::Acquire),
        providers: listing(accounts.source.pools(), now_millis()),
    })
    .await
    .map(Json)
    .map_err(|error| {
        tracing::error!(%error, "the accounts list did not finish");
        StatusCode::INTERNAL_SERVER_ERROR
    })
}

/// Starts a refresh while the hub that asked still manages this node.
async fn refresh(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
) -> Response {
    let accounts = Arc::clone(&state.accounts);
    match task::spawn_blocking(move || guard.commit(|| accounts.refresh())).await {
        Ok(Ok(())) => StatusCode::ACCEPTED.into_response(),
        Ok(Err(refusal)) => refusal.into_response(),
        Err(error) => {
            tracing::error!(%error, "a quota refresh did not start");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// The providers with an account, as they stand at `now_ms`.
fn listing(pools: Vec<ProviderPool>, now_ms: u64) -> Vec<ProviderAccounts> {
    pools
        .into_iter()
        .filter(|pool| !pool.pool.accounts.is_empty())
        .map(|ProviderPool { display, pool }| {
            let pinned = match &pool.selection {
                AccountSelection::Pinned(name) => Some(name.as_str()),
                AccountSelection::Auto => None,
            };
            ProviderAccounts {
                accounts: pool
                    .accounts
                    .iter()
                    .map(|account| listed(account, pinned, now_ms))
                    .collect(),
                auto: pinned.is_none(),
                provider: pool.provider,
                name: display,
                overridden: pool.overridden,
                switch_below: pool.switch_below,
                prefer_below: pool.prefer_below,
            }
        })
        .collect()
}

fn listed(account: &AccountStatus, pinned: Option<&str>, now_ms: u64) -> Account {
    let kind = match account.kind {
        AccountKind::Subscription | AccountKind::HubSubscription => Kind::Subscription,
        AccountKind::StoredKey
        | AccountKind::EnvKey
        | AccountKind::ConfigKey
        | AccountKind::HubKey => Kind::ApiKey,
        AccountKind::Keyless => Kind::Keyless,
        AccountKind::SignedOut | AccountKind::HubUnreachable => Kind::SignedOut,
    };
    let state = match (account.kind, kind, account.tier) {
        (AccountKind::HubUnreachable, ..) => AccountState::HubUnreachable,
        (_, Kind::SignedOut, _) => AccountState::SignedOut,
        (.., AccountTier::Healthy) => AccountState::Healthy,
        (.., AccountTier::Low) => AccountState::Low,
        (.., AccountTier::Spent) => AccountState::Spent,
    };
    let observed = (account.observed_at > 0).then_some(account.observed_at);
    Account {
        name: account.name.clone(),
        hub_account: account.hub_account.clone(),
        kind,
        state,
        pinned: pinned == Some(account.name.as_str()),
        fallback: account.fallback,
        plan: account.identity.plan.clone(),
        left_percent: account.left_percent,
        windows: account
            .windows
            .iter()
            .map(|reading| window(reading, now_ms))
            .collect(),
        observed_at: observed.and_then(timestamp),
        reading_age_secs: observed
            .map(|observed_at| now_ms.saturating_sub(observed_at) / MILLIS_PER_SECOND),
        rate_limited_until: account.blocked_until.and_then(timestamp),
    }
}

fn window(reading: &QuotaWindow, now_ms: u64) -> Window {
    Window {
        label: reading.kind.label(),
        used_percent: FULL_PERCENT - reading.left_percent(now_ms),
        resets_at: reading.resets_at.and_then(timestamp),
    }
}

/// Every signed-in subscription, a hub's included, whose reading the node
/// tells that hub and is [`reading_due`] at `now_ms`, as `(provider,
/// account)`. Keys report no quota to ask for.
fn subscriptions(pools: &[ProviderPool], now_ms: u64) -> Vec<(String, String)> {
    pools
        .iter()
        .flat_map(|ProviderPool { pool, .. }| {
            pool.accounts
                .iter()
                .filter(move |account| {
                    matches!(
                        account.kind,
                        AccountKind::Subscription | AccountKind::HubSubscription
                    ) && reading_due(account.read_at, now_ms)
                })
                .map(|account| (pool.provider.clone(), account.name.clone()))
        })
        .collect()
}

/// Every subscription a hub lends, as `(provider, account)`.
fn borrowed(pools: &[ProviderPool]) -> Vec<(String, String)> {
    pools
        .iter()
        .flat_map(|ProviderPool { pool, .. }| {
            pool.accounts
                .iter()
                .filter(|account| account.kind == AccountKind::HubSubscription)
                .map(|account| (pool.provider.clone(), account.name.clone()))
        })
        .collect()
}

fn timestamp(millis: u64) -> Option<Timestamp> {
    Timestamp::from_millisecond(i64::try_from(millis).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::mpsc::{self, Receiver, Sender, SyncSender};

    use tracing::Level;
    use tracing_subscriber::fmt::MakeWriter;

    use caudra_config::providers::SwitchStrategy;
    use caudra_providers::Billing;
    use caudra_providers::accounts::WindowKind;
    use caudra_storage::accounts::{AccountIdentity, AccountName};
    use http::Method;
    use serde_json::Value;
    use test_case::test_case;

    use super::*;
    use crate::test_server::{TestServer, self_path};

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
    /// Every field an account lists. One more is a decision to review, as
    /// none may carry a credential.
    const ACCOUNT_FIELDS: [&str; 11] = [
        "fallback",
        "kind",
        "left_percent",
        "name",
        "observed_at",
        "pinned",
        "plan",
        "rate_limited_until",
        "reading_age_secs",
        "state",
        "windows",
    ];

    /// A provider and one of its accounts, by name.
    type Named = (String, String);

    struct Fixture {
        pools: Vec<PoolStatus>,
        asked: Mutex<SyncSender<(String, String)>>,
        told: Mutex<Sender<(String, String)>>,
    }

    impl AccountSource for Fixture {
        fn pools(&self) -> Vec<ProviderPool> {
            self.pools
                .iter()
                .map(|pool| ProviderPool {
                    display: DISPLAY.to_owned(),
                    pool: pool.clone(),
                })
                .collect()
        }

        fn read_quota(&self, provider: &str, account: &str) -> Result<(), AgentError> {
            self.asked
                .lock()
                .unwrap()
                .send((provider.to_owned(), account.to_owned()))
                .unwrap();
            Ok(())
        }

        fn read_vault_quota(
            &self,
            _: &AccountCredential,
        ) -> Result<Option<Vec<QuotaWindow>>, AgentError> {
            Ok(None)
        }

        fn tell_hub(&self, provider: &str, account: &str) -> Result<(), AgentError> {
            self.told
                .lock()
                .unwrap()
                .send((provider.to_owned(), account.to_owned()))
                .unwrap();
            Ok(())
        }
    }

    fn account(name: &str, kind: AccountKind, tier: AccountTier) -> AccountStatus {
        AccountStatus {
            name: name.to_owned(),
            hub_account: None,
            kind,
            billing: match kind {
                AccountKind::Subscription => Billing::Subscription,
                _ => Billing::Api,
            },
            fallback: false,
            configured: true,
            identity: AccountIdentity {
                subject: Some(SUBJECT.to_owned()),
                email: Some(EMAIL.to_owned()),
                organization: None,
                plan: Some(PLAN.to_owned()),
            },
            masked_key: (kind != AccountKind::Subscription).then(|| MASKED_KEY.to_owned()),
            env_var: (kind == AccountKind::EnvKey).then(|| ENV_VAR.to_owned()),
            windows: Vec::new(),
            observed_at: 0,
            read_at: 0,
            blocked_until: None,
            tier,
            left_percent: None,
            tightest_window: None,
        }
    }

    fn reading() -> AccountStatus {
        AccountStatus {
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
            ..account(
                SUBSCRIPTION,
                AccountKind::Subscription,
                AccountTier::Healthy,
            )
        }
    }

    fn pool(selection: AccountSelection, accounts: Vec<AccountStatus>) -> PoolStatus {
        PoolStatus {
            provider: PROVIDER.to_owned(),
            selection,
            overridden: false,
            strategy: SwitchStrategy::default(),
            switch_below: SWITCH_BELOW,
            prefer_below: PREFER_BELOW,
            accounts,
        }
    }

    /// A server whose every read of a subscription's quota waits until the
    /// test takes it from the receiver.
    fn serving(pools: Vec<PoolStatus>) -> (TestServer, Receiver<Named>) {
        let (server, was_asked, _) = telling(pools);
        (server, was_asked)
    }

    /// [`serving`], with what the server tells each hub of a borrowed
    /// subscription's reading.
    fn telling(pools: Vec<PoolStatus>) -> (TestServer, Receiver<Named>, Receiver<Named>) {
        let (asked, was_asked) = mpsc::sync_channel(0);
        let (told, was_told) = mpsc::channel();
        let fixture = Fixture {
            pools,
            asked: Mutex::new(asked),
            told: Mutex::new(told),
        };
        let server = TestServer::start_with_access(Access {
            accounts: Some(Arc::new(fixture)),
            ..Access::default()
        });
        (server, was_asked, was_told)
    }

    fn both_kinds() -> Vec<PoolStatus> {
        vec![pool(
            AccountSelection::Auto,
            vec![
                account(
                    SUBSCRIPTION,
                    AccountKind::Subscription,
                    AccountTier::Healthy,
                ),
                account(KEY, AccountKind::EnvKey, AccountTier::Healthy),
            ],
        )]
    }

    #[test_case(Method::GET, ACCOUNTS_PATH ; "list")]
    #[test_case(Method::POST, ACCOUNTS_REFRESH_PATH ; "refresh")]
    fn accounts_need_a_sign_in(method: Method, path: &str) {
        let (server, _) = serving(both_kinds());

        let refused = server.send(method, &self_path(path), |request| request);

        assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn accounts_list_no_credential() {
        let (server, _) = serving(both_kinds());
        let token = server.device_token();

        let reply = server.send(Method::GET, &self_path(ACCOUNTS_PATH), |request| {
            request.bearer_auth(&token)
        });

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let body: Value = serde_json::from_str(&reply.body).unwrap();
        let accounts = body["providers"][0]["accounts"].as_array().unwrap();
        assert_eq!(accounts.len(), 2);
        for account in accounts {
            let mut fields: Vec<&str> = account
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            fields.sort_unstable();
            assert_eq!(fields, ACCOUNT_FIELDS);
        }
        for secret in [MASKED_KEY, ENV_VAR, EMAIL, SUBJECT] {
            assert!(!reply.body.contains(secret), "{secret} in {}", reply.body);
        }
    }

    fn refreshing(server: &TestServer, token: &str) -> Value {
        let listed = server.send(Method::GET, &self_path(ACCOUNTS_PATH), |request| {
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

        let reply = server.send(Method::POST, &self_path(ACCOUNTS_REFRESH_PATH), |request| {
            request.bearer_auth(&token)
        });

        assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
        assert_eq!(refreshing(&server, &token), true);
        assert_eq!(
            was_asked.recv_timeout(WAIT).unwrap(),
            (PROVIDER.to_owned(), SUBSCRIPTION.to_owned())
        );
    }

    #[test]
    fn refresh_asks_for_a_hub_subscriptions_reading() {
        let lent = account(
            HUB_SUBSCRIPTION,
            AccountKind::HubSubscription,
            AccountTier::Healthy,
        );
        let (server, was_asked) = serving(vec![pool(AccountSelection::Auto, vec![lent])]);
        let token = server.device_token();

        let reply = server.send(Method::POST, &self_path(ACCOUNTS_REFRESH_PATH), |request| {
            request.bearer_auth(&token)
        });

        assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
        assert_eq!(
            was_asked.recv_timeout(WAIT).unwrap(),
            (PROVIDER.to_owned(), HUB_SUBSCRIPTION.to_owned())
        );
    }

    /// A provider that refuses every reading, saying what the account is.
    struct Refusing(Vec<PoolStatus>);

    impl AccountSource for Refusing {
        fn pools(&self) -> Vec<ProviderPool> {
            self.0
                .iter()
                .map(|pool| ProviderPool {
                    display: DISPLAY.to_owned(),
                    pool: pool.clone(),
                })
                .collect()
        }

        fn read_quota(&self, _: &str, _: &str) -> Result<(), AgentError> {
            Err(AgentError::api(
                UNAUTHORIZED,
                format!("{EMAIL} ({SUBJECT}) may not read {MASKED_KEY}"),
            ))
        }

        fn read_vault_quota(
            &self,
            _: &AccountCredential,
        ) -> Result<Option<Vec<QuotaWindow>>, AgentError> {
            Ok(None)
        }

        fn tell_hub(&self, _: &str, _: &str) -> Result<(), AgentError> {
            Ok(())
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
                AccountSelection::Auto,
                vec![AccountStatus {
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
        let lent = AccountStatus {
            name: HUB_SUBSCRIPTION.to_owned(),
            kind: AccountKind::HubSubscription,
            read_at,
            ..reading()
        };
        let own = AccountStatus {
            read_at,
            ..reading()
        };
        let (server, was_asked, was_told) =
            telling(vec![pool(AccountSelection::Auto, vec![own, lent])]);
        let token = server.device_token();

        let reply = server.send(Method::POST, &self_path(ACCOUNTS_REFRESH_PATH), |request| {
            request.bearer_auth(&token)
        });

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
            AccountSelection::Pinned(AccountName::new(SUBSCRIPTION).unwrap()),
            vec![reading()],
        );

        let listed = listing(
            vec![ProviderPool {
                display: DISPLAY.to_owned(),
                pool: pinned,
            }],
            NOW_MS,
        );

        let expected = [ProviderAccounts {
            provider: PROVIDER.to_owned(),
            name: DISPLAY.to_owned(),
            auto: false,
            overridden: false,
            switch_below: SWITCH_BELOW,
            prefer_below: PREFER_BELOW,
            accounts: vec![Account {
                name: SUBSCRIPTION.to_owned(),
                hub_account: None,
                kind: Kind::Subscription,
                state: AccountState::Healthy,
                pinned: true,
                fallback: false,
                plan: Some(PLAN.to_owned()),
                left_percent: Some(LEFT_PERCENT),
                windows: vec![
                    Window {
                        label: WindowKind::FiveHour.label(),
                        used_percent: FIVE_HOUR_USED,
                        resets_at: timestamp(NOW_MS + HOUR_MS),
                    },
                    Window {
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

    #[test_case(AccountKind::Subscription, AccountTier::Low, Kind::Subscription, AccountState::Low ; "low_subscription")]
    #[test_case(AccountKind::ConfigKey, AccountTier::Spent, Kind::ApiKey, AccountState::Spent ; "spent_key")]
    #[test_case(AccountKind::SignedOut, AccountTier::Healthy, Kind::SignedOut, AccountState::SignedOut ; "signed_out")]
    fn each_account_says_its_kind_and_state(
        kind: AccountKind,
        tier: AccountTier,
        expected_kind: Kind,
        expected_state: AccountState,
    ) {
        let listed = listed(&account(KEY, kind, tier), None, NOW_MS);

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

    #[test]
    fn a_provider_without_accounts_is_left_out() {
        let empty = ProviderPool {
            display: DISPLAY.to_owned(),
            pool: pool(AccountSelection::Auto, Vec::new()),
        };

        assert!(listing(vec![empty], NOW_MS).is_empty());
    }
}
