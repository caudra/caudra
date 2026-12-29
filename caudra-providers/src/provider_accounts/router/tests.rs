use std::collections::{HashMap, VecDeque};
use std::iter;
use std::sync::Mutex;

use caudra_storage::auth::{OAuthTokens, now_millis};
use caudra_storage::provider_accounts::{AccountIdentity, ProviderAccountId, ProviderAccountName};
use flume::Receiver;
use serde_json::json;
use test_case::test_case;

use super::*;
use crate::OutputControls;
use crate::provider_accounts::hub::{HubAssignment, HubProviderAccountKind, Lease};
use crate::provider_accounts::quota::{QuotaWindow, WindowKind};
use crate::provider_accounts::registry::test_support::{slot, snapshot, with_hub_slot};
use crate::provider_accounts::registry::{
    ProviderAccountSlot, ProviderFactory, follow_rename, register_pool,
};
use crate::provider_accounts::resolved::test_support::api_key_provider_account;
use crate::provider_accounts::resolved::{CredentialSource, ProviderAccountSecret};
use crate::provider_accounts::route::RerouteReason;
use crate::provider_accounts::route::SelectionMode;
use crate::timing::timed;

const SLUG: &str = "test-provider";
const PRIMARY: &str = "primary";
const SECONDARY: &str = "secondary";
const SESSION: &str = "session";
const CHILD: &str = "session/task";
const OTHER_SESSION: &str = "other";
const MODEL_SPEC: &str = "anthropic/claude-opus-4-8";
const OTHER_MODEL_SPEC: &str = "anthropic/claude-sonnet-4-5";
const SPENT_PERCENT: f32 = 97.0;
const HOUR_MS: u64 = 60 * 60 * 1000;
const LONG_WAIT: Duration = Duration::from_secs(120);
const SHORT_WAIT: Duration = Duration::from_secs(10);
const REFUSED: &str = "refused";
const MODEL_UNAVAILABLE: &str = r#"{"code":"model_not_found"}"#;
const FREE_USAGE_EXHAUSTED: &str = r#"{"code":"subscription:free-usage-exhausted"}"#;
const HOME_SLUG: &str = "test-home";
const AWAY_SLUG: &str = "test-away";
const HOME_MODEL: &str = "test-home/claude-opus-4-8";
const AWAY_MODEL: &str = "test-away/claude-opus-4-8";
const LOW_PERCENT: f32 = 90.0;
const HEALTHY_PERCENT: f32 = 10.0;
const NEARLY_SPENT_PERCENT: f32 = 95.0;
const WARM_TTL: Duration = Duration::from_secs(300);
const WARM_STAYS: &str = "a warm goes to the lineage's provider account, never another";
const WARM_KEEPS_LINEAGE_WARM: &str = "a warm counts as a use, so the lineage stays warm";
const WARM_SPARES_LOW_PROVIDER_ACCOUNT: &str =
    "a provider account nearly out of quota is not warmed";
const WARM_SKIPS_LEND_ONLY: &str = "a lend-only provider account is never warmed";
const RENAMED: &str = "renamed";
const TWIN: &str = "twin";
const RENAME_SLUG: &str = "test-rename";
const SPENT_SLUG: &str = "test-spent";
const SPENT_MODEL: &str = "test-spent/claude-opus-4-8";
const SIGNED_OUT: &str = "signed out";
const EVERY_LEND_ONLY: &str = "account here is lend only";
const PINNED_LEND_ONLY: &str = "is selected but lend only";
const RENAME_KEEPS_PROVIDER_ACCOUNT: &str =
    "a renamed provider account is the same provider account, never a refused one";
const HUB: &str = "hub-node-id";
const LENT: &str = "work";
const LENT_SLOT: &str = "work-hub";
const KEY: &str = "sk-test";
const KEY_VARIABLE: &str = "TEST_API_KEY";
const BLOCKING_TASK: &str = "scout";
const ONLY: &str = "only";
const EXCEPT: &str = "except";

#[derive(Default)]
struct Script {
    replies: HashMap<String, VecDeque<StreamResponse>>,
    failure: Option<AgentError>,
    /// Runs while the next request is under way.
    meanwhile: Option<Box<dyn FnOnce() + Send>>,
    served: Vec<String>,
    warmed: Vec<String>,
    /// Provider accounts whose credential is gone from storage, so reloading it fails.
    gone: Vec<String>,
}

struct FakeWarm {
    name: String,
    script: Arc<Mutex<Script>>,
}

impl CacheWarm for FakeWarm {
    fn ttl(&self) -> Duration {
        WARM_TTL
    }

    fn warm(&self) -> BoxFuture<'_, Result<TokenUsage, AgentError>> {
        Box::pin(async move {
            self.script.lock().unwrap().warmed.push(self.name.clone());
            Ok(TokenUsage::default())
        })
    }
}

struct FakeProviderAccount {
    name: String,
    script: Arc<Mutex<Script>>,
}

impl Provider for FakeProviderAccount {
    fn stream_message<'a>(
        &'a self,
        _model: &'a Model,
        _messages: &'a [Message],
        _system: &'a str,
        _tools: &'a Value,
        _event_tx: &'a Sender<ProviderEvent>,
        _opts: RequestOptions,
        _cache_key: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async move {
            let mut script = self.script.lock().unwrap();
            script.served.push(self.name.clone());
            if let Some(meanwhile) = script.meanwhile.take() {
                meanwhile();
            }
            if let Some(error) = script.failure.take() {
                return Err(error);
            }
            Ok(script
                .replies
                .get_mut(&self.name)
                .and_then(VecDeque::pop_front)
                .unwrap_or_default())
        })
    }

    fn refuses(&self, _model: &Model, opts: &RequestOptions) -> Option<String> {
        (self.name == SECONDARY && opts.output.is_some()).then(|| self.name.clone())
    }

    fn wire_request(
        &self,
        _model: &Model,
        _messages: &[Message],
        _system: &str,
        _tools: &Value,
        _opts: &RequestOptions,
        _cache_key: Option<&CacheKey>,
    ) -> Result<WireRequest, AgentError> {
        Ok(WireRequest::post(self.name.clone(), Value::Null))
    }

    fn cache_warmer(
        &self,
        _model: &Model,
        _messages: &[Message],
        _system: &str,
        _tools: &Value,
        _opts: &RequestOptions,
        _cache_key: Option<&CacheKey>,
    ) -> Option<Box<dyn CacheWarm>> {
        Some(Box::new(FakeWarm {
            name: self.name.clone(),
            script: Arc::clone(&self.script),
        }))
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn reload_auth_if_changed(&self) -> BoxFuture<'_, Result<bool, AgentError>> {
        Box::pin(async move {
            match self.script.lock().unwrap().gone.contains(&self.name) {
                true => Err(AgentError::Config {
                    message: SIGNED_OUT.into(),
                }),
                false => Ok(false),
            }
        })
    }
}

struct Harness {
    router: RoutedProvider,
    state: Arc<SlugState>,
    script: Arc<Mutex<Script>>,
    model: Model,
    opts: RequestOptions,
    events_tx: Sender<ProviderEvent>,
    events: Receiver<ProviderEvent>,
}

impl Harness {
    fn new(provider_accounts: &[&str], selection: ProviderAccountSelection) -> Self {
        Self::on(SLUG, provider_accounts, selection)
    }

    fn on(slug: &str, provider_accounts: &[&str], selection: ProviderAccountSelection) -> Self {
        let script = Arc::new(Mutex::new(Script::default()));
        let factory_script = Arc::clone(&script);
        let factory: ProviderFactory =
            Arc::new(move |provider_account: &ResolvedProviderAccount, _| {
                Ok(Box::new(FakeProviderAccount {
                    name: provider_account.id.name.to_string(),
                    script: Arc::clone(&factory_script),
                }) as Box<dyn Provider>)
            });
        let slots = provider_accounts
            .iter()
            .map(|name| slot(subscription_on(slug, name), false))
            .collect();
        let state = Arc::new(SlugState::fixed(slug, factory, snapshot(slots, selection)));
        let router = RoutedProvider::with_state(Arc::clone(&state), Timeouts::default()).unwrap();
        let (events_tx, events) = flume::unbounded();
        Self {
            router,
            state,
            script,
            model: Model::from_spec(MODEL_SPEC).unwrap(),
            opts: RequestOptions::default(),
            events_tx,
            events,
        }
    }

    /// Holds the requests that follow to limits that block `provider_account`.
    fn block(&mut self, provider_account: &str) {
        self.limit(EXCEPT, provider_account);
    }

    /// Holds the requests that follow to limits that allow `ONLY`, or all
    /// `EXCEPT`, `provider_account`.
    fn limit(&mut self, allowed: &str, provider_account: &str) {
        let limits = json!({"provider_accounts": {allowed: [
            format!("{}:{provider_account}", self.state.slug)
        ]}});
        let limits = serde_json::from_value(limits).unwrap();
        let space = SpaceContext::detached().with_limits(BLOCKING_TASK, limits);
        self.opts.space = Some(space.unwrap());
    }

    /// Leaves one account in the pool and returns the name that limits block it
    /// by. For a `lent` account that is the name its hub gives it.
    fn leave_one(&self, lent: bool) -> &'static str {
        let slug = &self.state.slug;
        let (slots, name) = if lent {
            (lent_on(slug, Some(lease())), LENT)
        } else {
            (vec![slot(subscription_on(slug, PRIMARY), false)], PRIMARY)
        };
        let pool = snapshot(slots, ProviderAccountSelection::Auto);
        self.state.replace_snapshot(pool);
        name
    }

    /// Lets the conversation move along `targets` in order, with the other
    /// providers registered from `peers`.
    fn across(mut self, home: &str, targets: &[&str], peers: &[&Harness]) -> Self {
        for peer in peers {
            register_pool(Arc::clone(&peer.state));
        }
        self.opts.cross = Some(Arc::new(CrossRoute {
            home: home.to_owned(),
            targets: targets.iter().map(|spec| (*spec).to_owned()).collect(),
        }));
        self
    }

    fn observe(&self, provider_account: &str, used_percent: f32) {
        let now_ms = now_millis();
        self.state.health.observe(
            provider_account,
            QuotaSource::Response,
            vec![QuotaWindow::new(
                WindowKind::FiveHour,
                used_percent,
                Some(now_ms + HOUR_MS),
            )],
            now_ms,
        );
    }

    fn reply(&self, provider_account: &str, response: StreamResponse) {
        self.script
            .lock()
            .unwrap()
            .replies
            .entry(provider_account.to_owned())
            .or_default()
            .push_back(response);
    }

    fn send(&self, key: &str) -> Result<StreamResponse, AgentError> {
        self.request(Some(&CacheKey::task(None, key)))
    }

    fn request(&self, key: Option<&CacheKey>) -> Result<StreamResponse, AgentError> {
        smol::block_on(self.router.stream_message(
            &self.model,
            &[],
            "",
            &Value::Null,
            &self.events_tx,
            self.opts.clone(),
            key,
        ))
    }

    fn failover(&self, key: &str, error: &AgentError) -> Failover {
        self.recover(Some(&CacheKey::task(None, key)), &self.last_served(), error)
    }

    fn recover(&self, key: Option<&CacheKey>, account: &str, error: &AgentError) -> Failover {
        smol::block_on(self.router.failover(RefusedRequest {
            account,
            error,
            model_id: &self.model.id,
            opts: &self.opts,
            cache_key: key,
        }))
    }

    fn refused(&self) -> RefusedProviderAccount {
        self.events
            .try_iter()
            .find_map(|event| match event {
                ProviderEvent::ProviderAccountRefused(account) => Some(*account),
                _ => None,
            })
            .unwrap()
    }

    fn unauthorized(&self) -> RefusedProviderAccount {
        self.script.lock().unwrap().failure = Some(refusal(STATUS_UNAUTHORIZED, None));
        self.send(SESSION).unwrap_err();
        self.refused()
    }

    fn warmer(&self, key: &str) -> Option<Box<dyn CacheWarm>> {
        self.router.cache_warmer(
            &self.model,
            &[],
            "",
            &Value::Null,
            &self.opts,
            Some(&CacheKey::task(None, key)),
        )
    }

    fn idle_for(&self, key: &str) -> Duration {
        let key = CacheKey::task(None, key);
        self.state.lineages.lock().unwrap().map[key.as_str()]
            .used_at
            .elapsed()
    }

    fn lineage_provider_account(&self, key: &str) -> String {
        let key = CacheKey::task(None, key);
        self.state.lineages.lock().unwrap().map[key.as_str()]
            .provider_account
            .clone()
    }

    fn served(&self) -> Vec<String> {
        self.script.lock().unwrap().served.clone()
    }

    fn last_served(&self) -> String {
        self.served().last().cloned().unwrap_or_default()
    }

    fn switches(&self) -> Vec<Option<ProviderAccountSwitch>> {
        self.events
            .try_iter()
            .filter_map(|event| match event {
                ProviderEvent::ProviderAccountRouted { switch, .. } => Some(switch),
                _ => None,
            })
            .collect()
    }
}

fn subscription(name: &str) -> ResolvedProviderAccount {
    subscription_on(SLUG, name)
}

fn subscription_on(slug: &str, name: &str) -> ResolvedProviderAccount {
    ResolvedProviderAccount {
        id: ProviderAccountId::new(slug, ProviderAccountName::new(name).unwrap()),
        secret: ProviderAccountSecret::OAuth(OAuthTokens {
            access: name.to_owned(),
            refresh: name.to_owned(),
            expires: u64::MAX,
            refresh_expires: None,
            account_id: None,
        }),
        source: CredentialSource::Stored,
        identity: AccountIdentity::default(),
    }
}

/// A login whose provider names its provider account `subject`, so a rename finds it.
fn identified(name: &str, subject: &str) -> ProviderAccountSlot {
    let mut provider_account = subscription(name);
    provider_account.identity.subject = Some(subject.to_owned());
    slot(provider_account, false)
}

fn pinned(name: &str) -> ProviderAccountSelection {
    ProviderAccountSelection::Pinned(ProviderAccountName::new(name).unwrap())
}

fn spent_reply() -> StreamResponse {
    StreamResponse {
        quota: vec![QuotaWindow::new(
            WindowKind::FiveHour,
            SPENT_PERCENT,
            Some(now_millis() + HOUR_MS),
        )],
        ..StreamResponse::default()
    }
}

fn refusal(status: u16, retry_after: Option<Duration>) -> AgentError {
    AgentError::Api {
        status,
        message: REFUSED.into(),
        retry_after,
    }
}

/// What `status` stands for, with a wait too long for the same account.
fn refused_with(status: u16) -> AgentError {
    match status {
        STATUS_NOT_FOUND => AgentError::api(status, MODEL_UNAVAILABLE),
        _ => refusal(status, Some(LONG_WAIT)),
    }
}

#[test]
fn a_conversation_stays_on_its_provider_account() {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.send(SESSION).unwrap();
    harness.send(SESSION).unwrap();
    assert_eq!(harness.served(), vec![PRIMARY, PRIMARY]);
    assert_eq!(harness.switches(), vec![None]);
}

#[test]
fn responses_name_the_provider_account_that_served_them() {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    let provider_account = harness.send(SESSION).unwrap().provider_account.unwrap();
    assert_eq!(
        (
            provider_account.name.as_str(),
            provider_account.mode,
            provider_account.pool_size
        ),
        (PRIMARY, SelectionMode::Auto, 2)
    );
}

#[test]
fn quota_headers_move_a_spent_conversation() {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.reply(PRIMARY, spent_reply());
    harness.send(SESSION).unwrap();
    harness.send(SESSION).unwrap();
    assert_eq!(harness.served(), vec![PRIMARY, SECONDARY]);
    assert_eq!(
        harness.switches(),
        vec![
            None,
            None,
            Some(ProviderAccountSwitch {
                from: PRIMARY.into(),
                reason: SwitchReason::Spent {
                    window: WindowKind::FiveHour,
                    used_percent: SPENT_PERCENT as u8,
                },
                cached_tokens: 0,
            }),
        ]
    );
}

#[test_case(LONG_WAIT, Failover::Switched, SECONDARY ; "long_wait_switches")]
#[test_case(SHORT_WAIT, Failover::STAY, PRIMARY ; "short_wait_stays")]
fn rate_limits_switch_only_when_the_wait_is_long(wait: Duration, expected: Failover, next: &str) {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.send(SESSION).unwrap();
    let failover = harness.failover(SESSION, &refusal(STATUS_RATE_LIMITED, Some(wait)));
    harness.send(SESSION).unwrap();
    assert_eq!(
        (failover, harness.last_served()),
        (expected, next.to_owned())
    );
}

#[test_case(true, STATUS_RATE_LIMITED ; "rate_limit")]
#[test_case(false, STATUS_RATE_LIMITED ; "rate_limit_without_a_conversation")]
#[test_case(true, STATUS_PAYMENT_REQUIRED ; "billing")]
#[test_case(true, STATUS_UNAUTHORIZED ; "authentication")]
#[test_case(true, STATUS_NOT_FOUND ; "model")]
fn a_late_refusal_does_not_block_the_account_that_took_over(keyed: bool, status: u16) {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    let key = keyed.then(|| CacheKey::task(None, SESSION));
    let refuse = |wait| {
        harness.script.lock().unwrap().failure = Some(if status == STATUS_NOT_FOUND {
            AgentError::api(status, MODEL_UNAVAILABLE)
        } else {
            refusal(status, Some(wait))
        });
        let error = harness.request(key.as_ref()).unwrap_err();
        (harness.refused(), error)
    };
    let (first, error) = refuse(LONG_WAIT);
    let (late, late_error) = refuse(LONG_WAIT * 2);
    assert_eq!(
        harness.recover(key.as_ref(), &first.name, &error),
        Failover::Switched
    );
    let until = harness.state.health.get(PRIMARY).blocked_until;
    harness.request(key.as_ref()).unwrap();
    assert_eq!(
        harness.recover(key.as_ref(), &late.name, &late_error),
        Failover::Switched
    );
    assert_eq!(harness.state.health.get(PRIMARY).blocked_until, until);
    assert_eq!(harness.state.health.get(SECONDARY).blocked_until, None);
    harness.request(key.as_ref()).unwrap();
    assert_eq!(harness.served(), [PRIMARY, PRIMARY, SECONDARY, SECONDARY]);
}

#[test]
fn a_refusal_without_a_conversation_blames_an_account_the_space_allows() {
    let mut harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.block(PRIMARY);
    harness.script.lock().unwrap().failure = Some(refusal(STATUS_RATE_LIMITED, Some(LONG_WAIT)));
    let error = harness.request(None).unwrap_err();
    harness.recover(None, &harness.refused().name, &error);
    let blamed = |name| harness.state.health.get(name).blocked_until.is_some();
    assert_eq!((blamed(PRIMARY), blamed(SECONDARY)), (false, true));
}

#[test_case(ProviderAccountSelection::Auto, None ; "auto_without_retry_after")]
#[test_case(ProviderAccountSelection::Auto, Some(SHORT_WAIT) ; "auto_with_short_retry_after")]
#[test_case(pinned(PRIMARY), None ; "pinned_without_retry_after")]
#[test_case(pinned(PRIMARY), Some(SHORT_WAIT) ; "pinned_with_short_retry_after")]
fn xai_free_usage_exhaustion_routes_despite_healthy_weekly_quota(
    selection: ProviderAccountSelection,
    retry_after: Option<Duration>,
) {
    let pinned = matches!(selection, ProviderAccountSelection::Pinned(_));
    let harness = Harness::on(XAI_SLUG, &[PRIMARY, SECONDARY], selection);
    harness.state.health.observe(
        PRIMARY,
        QuotaSource::Response,
        vec![QuotaWindow::new(WindowKind::Weekly, HEALTHY_PERCENT, None)],
        now_millis(),
    );
    harness.send(SESSION).unwrap();
    let error = AgentError::Api {
        status: STATUS_RATE_LIMITED,
        message: FREE_USAGE_EXHAUSTED.into(),
        retry_after,
    };
    assert!(!error.is_retryable());
    let failover = harness.failover(SESSION, &error);
    let health = harness.state.health.get(PRIMARY);
    assert_eq!(
        health.blocked_until,
        Some(health.observed_at + retry_after.unwrap_or(QUOTA_STALE).as_millis() as u64)
    );
    assert_eq!(health.blocked_reason.as_deref(), Some(BLOCKED_RATE_LIMITED));
    assert_eq!(health.windows[0].used_percent, HEALTHY_PERCENT);
    assert_eq!(health.windows[0].resets_at, None);
    if pinned {
        let Failover::Stay {
            exhausted: Some(exhaustion),
        } = failover
        else {
            panic!("expected pinned provider account exhaustion");
        };
        assert_eq!(exhaustion.provider_account, PRIMARY);
        assert_eq!(exhaustion.mode, SelectionMode::Pinned);
        assert_eq!(
            exhaustion.until_ms,
            retry_after.map(|wait| health.observed_at + wait.as_millis() as u64)
        );
        assert_eq!(exhaustion.alternatives.len(), 1);
        assert_eq!(exhaustion.alternatives[0].name, SECONDARY);
        assert_eq!(harness.served(), vec![PRIMARY]);
    } else {
        assert_eq!(failover, Failover::Switched);
        harness.send(SESSION).unwrap();
        assert_eq!(harness.served(), vec![PRIMARY, SECONDARY]);
    }
}

#[test]
fn an_answer_leaves_a_block_set_while_its_request_ran() {
    let harness = Harness::new(&[PRIMARY], ProviderAccountSelection::Auto);
    let state = Arc::clone(&harness.state);
    let blocked = || harness.state.health.get(PRIMARY).blocked_until.is_some();
    harness.script.lock().unwrap().meanwhile = Some(Box::new(move || {
        let started = now_millis();
        let mut later = iter::repeat_with(now_millis);
        let now_ms = later.find(|now_ms| *now_ms > started).unwrap();
        state
            .health
            .block(PRIMARY, now_ms + HOUR_MS, BLOCKED_RATE_LIMITED, now_ms);
    }));
    harness.send(SESSION).unwrap();
    assert!(blocked());
    harness.send(SESSION).unwrap();
    assert!(!blocked());
}

/// The account waits for a reset and has quota left.
#[test]
fn a_rate_limit_without_a_wait_leaves_a_shorter_block() {
    let harness = Harness::new(&[PRIMARY], ProviderAccountSelection::Auto);
    let now_ms = now_millis();
    let window = QuotaWindow::new(WindowKind::Weekly, HEALTHY_PERCENT, Some(now_ms + HOUR_MS));
    harness
        .state
        .health
        .observe(PRIMARY, QuotaSource::Response, vec![window], now_ms);
    harness.send(SESSION).unwrap();
    let refused = |retry_after| {
        harness.failover(SESSION, &refusal(STATUS_RATE_LIMITED, retry_after));
        harness.state.health.get(PRIMARY).blocked_until
    };
    let until = refused(Some(LONG_WAIT));
    assert!(until.is_some());
    assert_eq!(refused(None), until);
}

#[test]
fn a_request_without_a_conversation_goes_on_after_a_rename() {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.request(None).unwrap();
    harness.state.replace_snapshot(snapshot(
        vec![slot(subscription(RENAMED), false)],
        ProviderAccountSelection::Auto,
    ));
    let error = refused_with(STATUS_PAYMENT_REQUIRED);
    let refused = |account| harness.recover(None, account, &error);
    assert_eq!(refused(PRIMARY), Failover::Switched);
    assert!(matches!(refused(RENAMED), Failover::Stay { .. }));
}

/// The first account has a rate limit, which may be over when the second one refuses.
#[test_case(STATUS_RATE_LIMITED, false => (false, SECONDARY.to_owned()) ; "both_wait_for_a_reset")]
#[test_case(STATUS_RATE_LIMITED, true => (true, PRIMARY.to_owned()) ; "the_first_is_open_again")]
#[test_case(STATUS_UNAUTHORIZED, false => (true, PRIMARY.to_owned()) ; "the_second_is_signed_out")]
#[test_case(STATUS_NOT_FOUND, false => (true, PRIMARY.to_owned()) ; "the_second_lacks_the_model")]
fn a_request_goes_back_to_an_account_that_can_still_answer(
    second: u16,
    over: bool,
) -> (bool, String) {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.send(SESSION).unwrap();
    let limit = refusal(STATUS_RATE_LIMITED, Some(LONG_WAIT));
    assert_eq!(harness.failover(SESSION, &limit), Failover::Switched);
    harness.send(SESSION).unwrap();
    if over {
        let now_ms = now_millis();
        harness
            .state
            .health
            .block(PRIMARY, now_ms, BLOCKED_RATE_LIMITED, now_ms);
    }
    let failover = harness.failover(SESSION, &refused_with(second));
    harness.send(SESSION).unwrap();
    (failover == Failover::Switched, harness.last_served())
}

#[test]
fn a_refused_model_is_the_one_its_request_was_for() {
    let mut harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    let refused = harness.model.clone();
    harness.send(SESSION).unwrap();
    harness.model = Model::from_spec(OTHER_MODEL_SPEC).unwrap();
    harness.send(SESSION).unwrap();
    let newer = mem::replace(&mut harness.model, refused);
    harness.failover(SESSION, &refused_with(STATUS_NOT_FOUND));
    let account = slot(subscription(PRIMARY), false);
    let unusable = |model: &Model| harness.state.unusable(&account, &model.id, None);
    assert_eq!(unusable(&harness.model), Some(Unusable::ModelUnsupported));
    assert_eq!(unusable(&newer), None);
}

#[test_case(ProviderAccountSelection::Auto ; "one_account")]
#[test_case(pinned(PRIMARY) ; "pinned")]
fn a_new_attempt_on_the_same_account_uses_its_latest_reset(selection: ProviderAccountSelection) {
    let harness = Harness::new(&[PRIMARY], selection);
    for wait in [LONG_WAIT, LONG_WAIT * 2] {
        harness.script.lock().unwrap().failure = Some(refusal(STATUS_RATE_LIMITED, Some(wait)));
        let error = harness.send(SESSION).unwrap_err();
        let Failover::Stay {
            exhausted: Some(spent),
        } = harness.failover(SESSION, &error)
        else {
            panic!("expected provider account exhaustion");
        };
        let health = harness.state.health.get(PRIMARY);
        assert_eq!(
            spent.until_ms,
            Some(health.observed_at + wait.as_millis() as u64)
        );
    }
}

#[test_case(ProviderAccountSelection::Auto ; "auto")]
#[test_case(pinned(PRIMARY) ; "pinned")]
fn lone_xai_free_usage_exhaustion_has_no_invented_refill(selection: ProviderAccountSelection) {
    let harness = Harness::on(XAI_SLUG, &[PRIMARY], selection);
    harness.send(SESSION).unwrap();
    let error = AgentError::api(STATUS_RATE_LIMITED, FREE_USAGE_EXHAUSTED);
    let Failover::Stay {
        exhausted: Some(exhaustion),
    } = harness.failover(SESSION, &error)
    else {
        panic!("expected provider account exhaustion");
    };
    assert_eq!(exhaustion.provider_account, PRIMARY);
    assert_eq!(exhaustion.until_ms, None);
    assert!(exhaustion.alternatives.is_empty());
    assert_eq!(harness.served(), vec![PRIMARY]);
    let health = harness.state.health.get(PRIMARY);
    assert_eq!(
        health.blocked_until,
        Some(health.observed_at + QUOTA_STALE.as_millis() as u64)
    );
    assert!(health.windows.is_empty());
    assert!(!error.is_retryable());
}

#[test_case(XAI_SLUG, REFUSED, None ; "ordinary_xai_rate_limit")]
#[test_case(XAI_SLUG, REFUSED, Some(SHORT_WAIT) ; "ordinary_short_xai_rate_limit")]
#[test_case(SLUG, FREE_USAGE_EXHAUSTED, None ; "other_provider_without_wait")]
#[test_case(SLUG, FREE_USAGE_EXHAUSTED, Some(SHORT_WAIT) ; "other_provider_short_wait")]
fn free_usage_routing_exception_is_scoped(slug: &str, body: &str, retry_after: Option<Duration>) {
    let harness = Harness::on(slug, &[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.send(SESSION).unwrap();
    let error = AgentError::Api {
        status: STATUS_RATE_LIMITED,
        message: body.into(),
        retry_after,
    };
    assert_eq!(harness.failover(SESSION, &error), Failover::STAY);
    assert_eq!(harness.state.health.get(PRIMARY).blocked_until, None);
    harness.send(SESSION).unwrap();
    assert_eq!(harness.last_served(), PRIMARY);
}

#[test]
fn a_failover_is_reported_with_the_retry() {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.send(SESSION).unwrap();
    harness.failover(SESSION, &refusal(STATUS_UNAUTHORIZED, None));
    harness.send(SESSION).unwrap();
    let switch = harness.switches().pop().flatten().unwrap();
    assert_eq!(
        (switch.from.as_str(), switch.reason),
        (PRIMARY, SwitchReason::AuthFailed)
    );
}

#[test_case(ProviderAccountSelection::Auto, Failover::Switched, SECONDARY ; "auto_moves")]
#[test_case(pinned(PRIMARY), Failover::STAY, PRIMARY ; "pinned_stays")]
fn auth_failures_move_only_in_auto(
    selection: ProviderAccountSelection,
    expected: Failover,
    next: &str,
) {
    let harness = Harness::new(&[PRIMARY, SECONDARY], selection);
    harness.send(SESSION).unwrap();
    let failover = harness.failover(SESSION, &refusal(STATUS_UNAUTHORIZED, None));
    harness.send(SESSION).unwrap();
    assert_eq!(
        (failover, harness.last_served()),
        (expected, next.to_owned())
    );
}

#[test]
fn a_lone_provider_account_keeps_serving_after_a_refusal() {
    let harness = Harness::new(&[PRIMARY], ProviderAccountSelection::Auto);
    harness.send(SESSION).unwrap();
    let failover = harness.failover(SESSION, &refusal(STATUS_UNAUTHORIZED, None));
    harness.send(SESSION).unwrap();
    assert_eq!(
        (failover, harness.last_served()),
        (Failover::STAY, PRIMARY.to_owned())
    );
}

#[test]
fn a_spent_pinned_provider_account_offers_the_others() {
    let harness = Harness::new(&[PRIMARY, SECONDARY], pinned(PRIMARY));
    harness.send(SESSION).unwrap();
    let Failover::Stay {
        exhausted: Some(exhaustion),
    } = harness.failover(SESSION, &refusal(STATUS_RATE_LIMITED, Some(LONG_WAIT)))
    else {
        panic!("a long rate limit on a pinned provider account should report exhaustion");
    };
    let alternatives: Vec<&str> = exhaustion
        .alternatives
        .iter()
        .map(|alternative| alternative.name.as_str())
        .collect();
    assert_eq!(
        (
            exhaustion.provider_account.as_str(),
            exhaustion.mode,
            alternatives
        ),
        (PRIMARY, SelectionMode::Pinned, vec![SECONDARY])
    );
    assert!(exhaustion.until_ms.is_some());
}

#[test]
fn a_subagent_starts_on_its_sessions_provider_account() {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    let now_ms = now_millis();
    harness
        .state
        .health
        .block(PRIMARY, now_ms + HOUR_MS, BLOCKED_RATE_LIMITED, now_ms);
    harness.send(SESSION).unwrap();
    harness.state.health.served(PRIMARY, now_ms, now_ms);
    harness.send(CHILD).unwrap();
    harness.send(OTHER_SESSION).unwrap();
    assert_eq!(harness.served(), vec![SECONDARY, SECONDARY, PRIMARY]);
}

#[test]
fn a_selection_moves_the_conversation_at_its_next_request() {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.send(SESSION).unwrap();
    harness.state.replace_snapshot(snapshot(
        vec![
            slot(subscription(PRIMARY), false),
            slot(subscription(SECONDARY), false),
        ],
        pinned(SECONDARY),
    ));
    harness.send(SESSION).unwrap();
    let switch = harness.switches().pop().flatten().unwrap();
    assert_eq!(
        (harness.last_served(), switch.reason),
        (SECONDARY.to_owned(), SwitchReason::Selected)
    );
}

#[test]
fn limits_that_block_the_pinned_account_leave_the_others_to_choose_from() {
    let mut harness = Harness::new(&[PRIMARY, SECONDARY], pinned(PRIMARY));
    harness.block(PRIMARY);
    harness.send(SESSION).unwrap();
    assert_eq!(harness.served(), vec![SECONDARY]);
}

/// The accounts of one provider may take different controls.
#[test]
fn a_request_is_checked_and_shown_as_an_account_the_space_allows_sends_it() {
    let mut harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.block(PRIMARY);
    harness.opts.output = Some(Arc::default());
    let (router, model, opts) = (&harness.router, &harness.model, &harness.opts);
    assert_eq!(router.refuses(model, opts).as_deref(), Some(SECONDARY));
    let refused = router.wire_request(model, &[], "", &Value::Null, opts, None);
    assert!(matches!(refused, Err(AgentError::Config { message }) if message == SECONDARY));
    harness.opts.output = None;
    let shown = router.wire_request(model, &[], "", &Value::Null, &harness.opts, None);
    assert_eq!(shown.unwrap().url, SECONDARY);
}

#[test]
fn a_new_call_checks_the_subscription_even_if_the_key_takes_the_controls() {
    let mut harness = Harness::new(&[SECONDARY, PRIMARY], ProviderAccountSelection::Auto);
    harness.state.replace_snapshot(snapshot(
        vec![
            slot(subscription(SECONDARY), false),
            slot(api_key_provider_account(SLUG, PRIMARY, KEY), false),
        ],
        ProviderAccountSelection::Auto,
    ));
    harness.opts.output = Some(Arc::new(OutputControls {
        temperature: Some(0.into()),
        ..OutputControls::default()
    }));
    let provider = timed(SLUG, Box::new(harness.router));
    assert_eq!(provider.refuses(&harness.model, &harness.opts), None);
    assert_eq!(
        provider
            .refuses_new_call(&harness.model, &harness.opts)
            .as_deref(),
        Some(SECONDARY)
    );
}

#[test]
fn a_preferred_accounts_refusal_does_not_stop_a_conversation_that_takes_the_controls() {
    let mut harness = Harness::new(&[SECONDARY, PRIMARY], ProviderAccountSelection::Auto);
    harness.block(SECONDARY);
    harness.send(SESSION).unwrap();
    harness.opts.space = None;
    harness.opts.output = Some(Arc::default());
    assert_eq!(harness.router.refuses(&harness.model, &harness.opts), None);
    harness.send(SESSION).unwrap();
    assert_eq!(harness.served(), [PRIMARY, PRIMARY]);
}

#[test_case(false ; "space_blocks_the_account")]
#[test_case(true ; "retry_after_failover")]
fn refusing_controls_does_not_switch_accounts_or_announce_a_switch(failover: bool) {
    let mut harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.send(SESSION).unwrap();
    if failover {
        assert_eq!(
            harness.failover(SESSION, &refusal(STATUS_UNAUTHORIZED, None)),
            Failover::Switched
        );
    } else {
        harness.block(PRIMARY);
    }
    harness.opts.output = Some(Arc::default());
    let result = harness.send(SESSION);
    assert!(matches!(result, Err(AgentError::Config { message }) if message == SECONDARY));
    assert_eq!(harness.served(), [PRIMARY]);
    assert_eq!(harness.lineage_provider_account(SESSION), PRIMARY);
    assert_eq!(harness.switches(), [None]);
}

#[test]
fn a_blocked_account_loses_its_conversation_at_the_next_request() {
    let mut harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.send(SESSION).unwrap();
    harness.block(PRIMARY);
    harness.send(SESSION).unwrap();
    assert_eq!(harness.served(), vec![PRIMARY, SECONDARY]);
}

#[test_case(ProviderAccountSelection::Auto ; "auto")]
#[test_case(pinned(PRIMARY) ; "pinned")]
fn the_refusal_names_who_blocks_the_only_account(selection: ProviderAccountSelection) {
    let mut harness = Harness::new(&[PRIMARY], selection);
    harness.block(PRIMARY);
    let error = harness.send(SESSION).unwrap_err().to_string();
    assert!(error.contains(BLOCKING_TASK), "{error}");
    assert!(error.contains(&format!("{SLUG}:{PRIMARY}")), "{error}");
    assert!(harness.served().is_empty());
}

#[test]
fn a_blocked_account_is_no_way_out_of_a_rate_limit() {
    let mut harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.block(SECONDARY);
    harness.send(SESSION).unwrap();
    let Failover::Stay {
        exhausted: Some(exhaustion),
    } = harness.failover(SESSION, &refusal(STATUS_RATE_LIMITED, Some(LONG_WAIT)))
    else {
        panic!("the only account left is out of quota");
    };
    assert!(exhaustion.alternatives.is_empty());
}

#[test]
fn an_idle_conversation_turns_cold() {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.send(SESSION).unwrap();
    harness
        .state
        .lineages
        .lock()
        .unwrap()
        .age(SESSION, UNKNOWN_CACHE_IDLE);
    let standing = harness
        .router
        .standing(Some(SESSION), &harness.model, hash_text(""), 0);
    assert!(matches!(standing, Standing::Cold { .. }));
}

fn rerouted(result: Result<StreamResponse, AgentError>) -> Reroute {
    match result {
        Err(AgentError::Rerouted(reroute)) => *reroute,
        other => panic!("expected a move to another provider, got {other:?}"),
    }
}

#[test]
fn a_spent_provider_moves_the_conversation_to_the_next_one() {
    let away = Harness::on(AWAY_SLUG, &[PRIMARY], ProviderAccountSelection::Auto);
    let home = Harness::on(HOME_SLUG, &[PRIMARY], ProviderAccountSelection::Auto).across(
        HOME_MODEL,
        &[HOME_MODEL, AWAY_MODEL],
        &[&away],
    );
    home.reply(PRIMARY, spent_reply());
    home.send(SESSION).unwrap();

    let reroute = rerouted(home.send(SESSION));

    assert_eq!(
        reroute,
        Reroute {
            from: HOME_MODEL.into(),
            to: AWAY_MODEL.into(),
            reason: RerouteReason::Spent {
                window: Some(WindowKind::FiveHour),
                used_percent: Some(SPENT_PERCENT as u8),
            },
            cached_tokens: 0,
        }
    );
    assert_eq!(home.served(), vec![PRIMARY]);
}

#[test]
fn a_spent_provider_with_nowhere_to_go_keeps_the_conversation() {
    let away = Harness::on(AWAY_SLUG, &[PRIMARY], ProviderAccountSelection::Auto);
    away.observe(PRIMARY, SPENT_PERCENT);
    let home = Harness::on(HOME_SLUG, &[PRIMARY], ProviderAccountSelection::Auto).across(
        HOME_MODEL,
        &[HOME_MODEL, AWAY_MODEL],
        &[&away],
    );
    home.reply(PRIMARY, spent_reply());
    home.send(SESSION).unwrap();

    home.send(SESSION).unwrap();

    assert_eq!(home.served(), vec![PRIMARY, PRIMARY]);
}

#[test]
fn a_pinned_provider_is_never_left() {
    let away = Harness::on(AWAY_SLUG, &[PRIMARY], ProviderAccountSelection::Auto);
    let home = Harness::on(HOME_SLUG, &[PRIMARY], pinned(PRIMARY)).across(
        HOME_MODEL,
        &[HOME_MODEL, AWAY_MODEL],
        &[&away],
    );
    home.reply(PRIMARY, spent_reply());
    home.send(SESSION).unwrap();

    home.send(SESSION).unwrap();

    assert_eq!(home.served(), vec![PRIMARY, PRIMARY]);
}

#[test_case(false ; "its_own")]
#[test_case(true ; "one_a_hub_lends")]
fn a_provider_whose_only_subscription_is_blocked_is_not_left_for_another(lent: bool) {
    let away = Harness::on(AWAY_SLUG, &[PRIMARY], ProviderAccountSelection::Auto);
    let mut home = Harness::on(HOME_SLUG, &[PRIMARY], ProviderAccountSelection::Auto).across(
        HOME_MODEL,
        &[HOME_MODEL, AWAY_MODEL],
        &[&away],
    );
    let account = home.leave_one(lent);
    home.block(account);

    let error = home.send(SESSION).unwrap_err().to_string();

    assert!(error.contains(BLOCKING_TASK), "{error}");
}

#[test]
fn a_low_provider_moves_only_at_a_cold_point() {
    let away = Harness::on(AWAY_SLUG, &[PRIMARY], ProviderAccountSelection::Auto);
    let home = Harness::on(HOME_SLUG, &[PRIMARY], ProviderAccountSelection::Auto).across(
        HOME_MODEL,
        &[HOME_MODEL, AWAY_MODEL],
        &[&away],
    );
    home.send(SESSION).unwrap();
    home.observe(PRIMARY, LOW_PERCENT);

    home.send(SESSION).unwrap();
    home.state
        .lineages
        .lock()
        .unwrap()
        .age(SESSION, UNKNOWN_CACHE_IDLE);
    let reroute = rerouted(home.send(SESSION));

    assert_eq!(home.served(), vec![PRIMARY, PRIMARY]);
    assert_eq!(
        (reroute.to.as_str(), reroute.reason),
        (
            AWAY_MODEL,
            RerouteReason::Low {
                window: Some(WindowKind::FiveHour),
                used_percent: Some(LOW_PERCENT as u8),
            }
        )
    );
}

#[test]
fn a_moved_conversation_returns_home_at_a_cold_point() {
    let home = Harness::on(HOME_SLUG, &[PRIMARY], ProviderAccountSelection::Auto);
    home.observe(PRIMARY, LOW_PERCENT);
    let away = Harness::on(AWAY_SLUG, &[PRIMARY], ProviderAccountSelection::Auto).across(
        HOME_MODEL,
        &[HOME_MODEL, AWAY_MODEL],
        &[&home],
    );
    away.send(SESSION).unwrap();
    home.observe(PRIMARY, HEALTHY_PERCENT);

    away.send(SESSION).unwrap();
    away.state
        .lineages
        .lock()
        .unwrap()
        .age(SESSION, UNKNOWN_CACHE_IDLE);
    let reroute = rerouted(away.send(SESSION));

    assert_eq!(away.served(), vec![PRIMARY, PRIMARY]);
    assert_eq!(
        (reroute.from.as_str(), reroute.to.as_str(), reroute.reason),
        (AWAY_MODEL, HOME_MODEL, RerouteReason::Home)
    );
}

#[test_case(ProviderAccountSelection::Auto, true ; "auto_moves")]
#[test_case(pinned(PRIMARY), false ; "pinned_stays")]
fn a_long_rate_limit_on_the_last_subscription_moves_providers(
    selection: ProviderAccountSelection,
    moves: bool,
) {
    let away = Harness::on(AWAY_SLUG, &[PRIMARY], ProviderAccountSelection::Auto);
    let home = Harness::on(HOME_SLUG, &[PRIMARY], selection).across(
        HOME_MODEL,
        &[HOME_MODEL, AWAY_MODEL],
        &[&away],
    );
    home.send(SESSION).unwrap();

    let failover = home.failover(SESSION, &refusal(STATUS_RATE_LIMITED, Some(LONG_WAIT)));

    assert_eq!(
        matches!(failover, Failover::Reroute(reroute) if reroute.to == AWAY_MODEL),
        moves
    );
}

#[test]
fn list_models_asks_every_signed_in_provider_account() {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    let models = smol::block_on(harness.router.list_models()).unwrap();
    assert!(models.is_empty());
    assert_eq!(harness.state.built_instances().len(), 2);
}

#[test]
fn a_warm_stays_on_the_lineage_provider_account_and_keeps_it_warm() {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.send(SESSION).unwrap();
    let warmer = harness.warmer(SESSION).unwrap();
    harness
        .state
        .lineages
        .lock()
        .unwrap()
        .age(CacheKey::task(None, SESSION).as_str(), LONG_WAIT);

    smol::block_on(warmer.warm()).unwrap();

    assert_eq!(
        warmer
            .provider_account()
            .map(|provider_account| provider_account.name.as_str()),
        Some(PRIMARY),
        "{WARM_STAYS}"
    );
    assert_eq!(
        harness.script.lock().unwrap().warmed,
        [PRIMARY],
        "{WARM_STAYS}"
    );
    assert!(
        harness.idle_for(SESSION) < SHORT_WAIT,
        "{WARM_KEEPS_LINEAGE_WARM}"
    );
}

#[test]
fn a_conversation_with_no_lineage_has_nothing_to_warm() {
    let harness = Harness::new(&[PRIMARY], ProviderAccountSelection::Auto);
    assert!(harness.warmer(SESSION).is_none());
}

#[test]
fn a_provider_account_nearly_out_of_quota_is_not_warmed() {
    let harness = Harness::new(&[PRIMARY], ProviderAccountSelection::Auto);
    harness.send(SESSION).unwrap();
    let warmer = harness.warmer(SESSION).unwrap();
    harness.observe(PRIMARY, NEARLY_SPENT_PERCENT);

    assert!(
        harness.warmer(SESSION).is_none(),
        "{WARM_SPARES_LOW_PROVIDER_ACCOUNT}"
    );
    assert!(
        smol::block_on(warmer.warm()).is_err(),
        "{WARM_SPARES_LOW_PROVIDER_ACCOUNT}"
    );
    assert!(
        harness.script.lock().unwrap().warmed.is_empty(),
        "{WARM_SPARES_LOW_PROVIDER_ACCOUNT}"
    );
}

#[test_case(false ; "its_own")]
#[test_case(true ; "one_a_hub_lends")]
fn a_blocked_account_is_not_warmed(lent: bool) {
    let mut harness = Harness::new(&[PRIMARY], ProviderAccountSelection::Auto);
    let account = harness.leave_one(lent);
    harness.send(SESSION).unwrap();
    harness.block(account);
    let warmer = harness.warmer(SESSION).unwrap();
    assert!(smol::block_on(warmer.warm()).is_err());
    assert!(harness.script.lock().unwrap().warmed.is_empty());
}

#[test_case(STATUS_UNAUTHORIZED ; "authentication")]
#[test_case(STATUS_PAYMENT_REQUIRED ; "billing")]
#[test_case(STATUS_NOT_FOUND ; "model")]
#[test_case(STATUS_RATE_LIMITED ; "rate_limit")]
fn a_rename_elsewhere_keeps_the_conversation_on_its_provider_account(status: u16) {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.state.replace_snapshot(snapshot(
        vec![
            identified(PRIMARY, PRIMARY),
            identified(SECONDARY, SECONDARY),
        ],
        ProviderAccountSelection::Auto,
    ));
    harness.send(SESSION).unwrap();
    harness.state.replace_snapshot(snapshot(
        vec![
            identified(RENAMED, PRIMARY),
            identified(SECONDARY, SECONDARY),
        ],
        ProviderAccountSelection::Auto,
    ));

    let failover = harness.failover(SESSION, &refused_with(status));
    harness.send(SESSION).unwrap();

    assert_eq!(
        failover,
        Failover::Switched,
        "{RENAME_KEEPS_PROVIDER_ACCOUNT}"
    );
    assert_eq!(
        harness.served(),
        vec![PRIMARY, RENAMED],
        "{RENAME_KEEPS_PROVIDER_ACCOUNT}"
    );
    assert_eq!(
        harness.switches(),
        vec![None, None],
        "{RENAME_KEEPS_PROVIDER_ACCOUNT}"
    );
    assert!(
        harness
            .state
            .unusable(&identified(RENAMED, PRIMARY), &harness.model.id, None)
            .is_none(),
        "{RENAME_KEEPS_PROVIDER_ACCOUNT}"
    );
}

#[test_case(false, false, SECONDARY ; "inherits_the_key_without_fallback")]
#[test_case(true, false, PRIMARY ; "a_subscription_cannot_switch_to_the_key")]
#[test_case(false, true, PRIMARY ; "the_space_blocks_the_parents_key")]
fn the_task_quota_check_follows_its_parents_account(
    key_first: bool,
    block_key: bool,
    expected: &str,
) {
    let mut harness = Harness::on(
        SPENT_SLUG,
        &[PRIMARY, SECONDARY],
        ProviderAccountSelection::Auto,
    );
    let mut slots = vec![
        slot(subscription_on(SPENT_SLUG, PRIMARY), false),
        slot(api_key_provider_account(SPENT_SLUG, SECONDARY, KEY), false),
    ];
    if key_first {
        slots.reverse();
    }
    harness
        .state
        .replace_snapshot(snapshot(slots, ProviderAccountSelection::Auto));
    register_pool(Arc::clone(&harness.state));
    harness.model.provider = SPENT_SLUG.into();
    harness.block(if key_first { SECONDARY } else { PRIMARY });
    harness.send(SESSION).unwrap();
    harness.opts.space = None;
    if block_key {
        harness.block(SECONDARY);
    }
    let now = now_millis();
    let until = now + HOUR_MS;
    harness
        .state
        .health
        .block(PRIMARY, until, BLOCKED_RATE_LIMITED, now);
    let space = harness.opts.space.as_ref().map(SpaceContext::held);
    let limits = space.as_deref().map(SpaceView::limits);
    let key = CacheKey::task(None, CHILD);
    let spent = across::spent_until(&harness.model, &key, None, limits);
    harness.send(CHILD).unwrap();
    assert_eq!(harness.last_served(), expected);
    assert_eq!(spent, (expected == PRIMARY).then_some(until));
}

/// Every account is refused in turn, `ago` before now, `away` is how much of the other
/// provider's quota is used, and `limits` are those of [`Harness::limit`].
#[test_case(ProviderAccountSelection::Auto, &[PRIMARY, SECONDARY], Duration::ZERO, None, None => true ; "every_account_is_refused")]
#[test_case(ProviderAccountSelection::Auto, &[PRIMARY], Duration::ZERO, None, None => false ; "another_account_has_quota")]
#[test_case(pinned(PRIMARY), &[PRIMARY], Duration::ZERO, None, None => true ; "the_pinned_account_is_refused")]
#[test_case(pinned(SECONDARY), &[PRIMARY], Duration::ZERO, None, None => false ; "the_pinned_account_has_quota")]
#[test_case(ProviderAccountSelection::Auto, &[PRIMARY, SECONDARY], QUOTA_STALE, None, None => false ; "an_old_refusal_is_tried_again")]
#[test_case(ProviderAccountSelection::Auto, &[PRIMARY, SECONDARY], Duration::ZERO, Some(HEALTHY_PERCENT), None => false ; "another_provider_takes_over")]
#[test_case(ProviderAccountSelection::Auto, &[PRIMARY, SECONDARY], Duration::ZERO, Some(SPENT_PERCENT), None => true ; "every_provider_is_spent")]
#[test_case(pinned(PRIMARY), &[PRIMARY], Duration::ZERO, None, Some((EXCEPT, PRIMARY)) => false ; "the_refused_pin_is_blocked")]
#[test_case(pinned(SECONDARY), &[PRIMARY], Duration::ZERO, None, Some((ONLY, PRIMARY)) => true ; "the_pin_with_quota_is_blocked")]
#[test_case(ProviderAccountSelection::Auto, &[PRIMARY, SECONDARY], Duration::ZERO, Some(HEALTHY_PERCENT), Some((ONLY, PRIMARY)) => true ; "the_other_provider_is_blocked")]
#[test_case(pinned(PRIMARY), &[PRIMARY, SECONDARY], Duration::ZERO, None, Some((ONLY, RENAMED)) => false ; "every_account_is_blocked")]
fn a_model_is_spent_while_no_request_may_go_through(
    selection: ProviderAccountSelection,
    refused: &[&str],
    ago: Duration,
    away: Option<f32>,
    limits: Option<(&str, &str)>,
) -> bool {
    let mut harness = Harness::on(SPENT_SLUG, &[PRIMARY, SECONDARY], selection);
    if let Some((allowed, account)) = limits {
        harness.limit(allowed, account);
    }
    register_pool(Arc::clone(&harness.state));
    let now_ms = now_millis();
    let until = now_ms + HOUR_MS;
    for name in refused {
        let refused_at = now_ms - ago.as_millis() as u64;
        harness
            .state
            .health
            .block(name, until, BLOCKED_RATE_LIMITED, refused_at);
    }
    let cross = away.map(|used_percent| {
        let away = Harness::on(AWAY_SLUG, &[PRIMARY], ProviderAccountSelection::Auto);
        away.observe(PRIMARY, used_percent);
        register_pool(Arc::clone(&away.state));
        CrossRoute {
            home: SPENT_MODEL.to_owned(),
            targets: vec![SPENT_MODEL.to_owned(), AWAY_MODEL.to_owned()],
        }
    });
    let mut model = harness.model.clone();
    model.provider = SPENT_SLUG.into();
    let space = harness.opts.space.as_ref().map(SpaceContext::held);
    let limits = space.as_deref().map(SpaceView::limits);

    let spent = across::spent_until(&model, &CacheKey::task(None, CHILD), cross.as_ref(), limits);

    assert!(spent.is_none_or(|spent| spent == until));
    spent.is_some()
}

#[test]
fn an_ambiguous_rename_is_not_followed() {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.state.replace_snapshot(snapshot(
        vec![
            identified(PRIMARY, PRIMARY),
            identified(SECONDARY, SECONDARY),
        ],
        ProviderAccountSelection::Auto,
    ));
    harness.send(SESSION).unwrap();
    harness.state.replace_snapshot(snapshot(
        vec![
            identified(RENAMED, PRIMARY),
            identified(TWIN, PRIMARY),
            identified(SECONDARY, SECONDARY),
        ],
        ProviderAccountSelection::Auto,
    ));

    let failover = harness.failover(SESSION, &refusal(STATUS_UNAUTHORIZED, None));

    assert_eq!(
        (failover, harness.lineage_provider_account(SESSION)),
        (Failover::STAY, PRIMARY.to_owned())
    );
}

#[test]
fn follow_rename_moves_lineage_failures_and_health() {
    let harness = Harness::on(
        RENAME_SLUG,
        &[PRIMARY, SECONDARY],
        ProviderAccountSelection::Auto,
    );
    register_pool(Arc::clone(&harness.state));
    harness.send(SESSION).unwrap();
    harness.state.mark_auth_failed(PRIMARY);
    harness.observe(PRIMARY, LOW_PERCENT);

    follow_rename(
        RENAME_SLUG,
        &ProviderAccountName::new(PRIMARY).unwrap(),
        &ProviderAccountName::new(RENAMED).unwrap(),
    );

    let renamed = slot(subscription_on(RENAME_SLUG, RENAMED), false);
    assert_eq!(harness.lineage_provider_account(SESSION), RENAMED);
    assert!(matches!(
        harness.state.unusable(&renamed, &harness.model.id, None),
        Some(Unusable::AuthFailed)
    ));
    assert_eq!(
        (
            harness.state.health.get(RENAMED).windows.len(),
            harness.state.health.get(PRIMARY).windows.len()
        ),
        (1, 0)
    );
}

#[test]
fn reload_auth_skips_provider_accounts_that_left_the_pool() {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.send(SESSION).unwrap();
    harness.script.lock().unwrap().gone.push(PRIMARY.to_owned());

    harness.state.replace_snapshot(snapshot(
        vec![slot(subscription(SECONDARY), false)],
        ProviderAccountSelection::Auto,
    ));

    assert!(smol::block_on(harness.router.reload_auth_if_changed()).is_ok());
}

/// The hub's provider account in the pool of `slug`, signed in with `lease`.
fn lent_on(slug: &str, lease: Option<Lease>) -> Vec<ProviderAccountSlot> {
    let assignment = HubAssignment {
        hub: HUB.to_owned(),
        provider: slug.to_owned(),
        provider_account: ProviderAccountName::new(LENT).unwrap(),
        kind: HubProviderAccountKind::Subscription,
    };
    with_hub_slot(Vec::new(), &assignment, lease)
}

/// The pool as the node lists it: the hub's provider account first, signed in with
/// `lease`, and the node's own provider account after it.
fn lent_first(lease: Option<Lease>) -> PoolSnapshot {
    let mut slots = lent_on(SLUG, lease);
    slots.push(slot(subscription(PRIMARY), false));
    snapshot(slots, ProviderAccountSelection::Auto)
}

fn lease() -> Lease {
    Lease::Access(OAuthTokens {
        access: LENT.to_owned(),
        refresh: String::new(),
        expires: u64::MAX,
        refresh_expires: None,
        account_id: None,
    })
}

/// A hub that goes offline leaves its provider account with nothing lent, so the
/// conversation on it and every new one go to the node's own provider account.
#[test]
fn an_offline_hub_moves_its_conversations_to_the_nodes_own_provider_account() {
    let harness = Harness::new(&[PRIMARY], ProviderAccountSelection::Auto);
    harness.state.replace_snapshot(lent_first(Some(lease())));
    harness.send(SESSION).unwrap();

    harness.state.replace_snapshot(lent_first(None));
    harness.send(SESSION).unwrap();
    harness.send(OTHER_SESSION).unwrap();

    assert_eq!(harness.served(), vec![LENT_SLOT, PRIMARY, PRIMARY]);
}

#[test_case(ONLY, LENT, LENT_SLOT ; "only_as_its_hub_names_it")]
#[test_case(ONLY, LENT_SLOT, LENT_SLOT ; "only_as_the_pool_names_it")]
#[test_case(EXCEPT, LENT, PRIMARY ; "except_as_its_hub_names_it")]
#[test_case(EXCEPT, LENT_SLOT, PRIMARY ; "except_as_the_pool_names_it")]
fn a_lent_account_answers_to_both_names(allowed: &str, name: &str, left: &str) {
    for selection in [
        ProviderAccountSelection::Auto,
        pinned(LENT_SLOT),
        pinned(PRIMARY),
    ] {
        let mut harness = Harness::new(&[PRIMARY], ProviderAccountSelection::Auto);
        harness.state.replace_snapshot(PoolSnapshot {
            selection,
            ..lent_first(Some(lease()))
        });
        harness.limit(allowed, name);
        harness.send(SESSION).unwrap();
        assert_eq!(harness.served(), [left]);
        let Failover::Stay {
            exhausted: Some(exhaustion),
        } = harness.failover(SESSION, &refusal(STATUS_RATE_LIMITED, Some(LONG_WAIT)))
        else {
            panic!("the only account left is out of quota");
        };
        assert!(exhaustion.alternatives.is_empty());
    }
}

fn refused(name: &str, hub_name: Option<&str>, renewable: bool) -> RefusedProviderAccount {
    RefusedProviderAccount {
        provider: SLUG.to_owned(),
        name: name.to_owned(),
        hub_name: hub_name.map(str::to_owned),
        renewable,
    }
}

#[test_case(subscription(PRIMARY), true ; "a_stored_subscription")]
#[test_case(api_key_provider_account(SLUG, PRIMARY, KEY), false ; "a_stored_key")]
#[test_case(ResolvedProviderAccount { source: CredentialSource::Env(KEY_VARIABLE.to_owned()), ..subscription(PRIMARY) }, false ; "an_environment_token")]
#[test_case(ResolvedProviderAccount { source: CredentialSource::Config, ..api_key_provider_account(SLUG, PRIMARY, KEY) }, false ; "a_config_key")]
fn a_refusal_names_the_conversations_provider_account(
    provider_account: ResolvedProviderAccount,
    renewable: bool,
) {
    let harness = Harness::new(&[PRIMARY], ProviderAccountSelection::Auto);
    harness.state.replace_snapshot(snapshot(
        vec![slot(provider_account, false)],
        ProviderAccountSelection::Auto,
    ));
    assert_eq!(harness.unauthorized(), refused(PRIMARY, None, renewable));
}

#[test]
fn a_refusal_names_a_lent_provider_account_as_its_hub_does() {
    let harness = Harness::new(&[PRIMARY], ProviderAccountSelection::Auto);
    harness.state.replace_snapshot(lent_first(Some(lease())));
    assert_eq!(harness.unauthorized(), refused(LENT_SLOT, Some(LENT), true));
}

/// The turn fails with the last refusal, which is of the account the failover
/// moved to.
#[test]
fn a_refusal_of_every_provider_account_names_the_last_one_refused() {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    let unauthorized = refusal(STATUS_UNAUTHORIZED, None);
    assert_eq!(harness.unauthorized(), refused(PRIMARY, None, true));
    assert_eq!(harness.failover(SESSION, &unauthorized), Failover::Switched);
    let last = harness.unauthorized();
    assert_eq!(harness.failover(SESSION, &unauthorized), Failover::STAY);
    assert_eq!(last, refused(SECONDARY, None, true));
}

fn lend_only(name: &str) -> ProviderAccountSlot {
    ProviderAccountSlot {
        lend_only: true,
        ..slot(subscription(name), false)
    }
}

#[test]
fn a_conversation_leaves_a_provider_account_made_lend_only() {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.send(SESSION).unwrap();
    harness.state.replace_snapshot(snapshot(
        vec![lend_only(PRIMARY), slot(subscription(SECONDARY), false)],
        ProviderAccountSelection::Auto,
    ));
    harness.send(SESSION).unwrap();
    harness.send(OTHER_SESSION).unwrap();
    assert_eq!(harness.served(), vec![PRIMARY, SECONDARY, SECONDARY]);
}

#[test_case(vec![lend_only(PRIMARY), lend_only(SECONDARY)], ProviderAccountSelection::Auto, EVERY_LEND_ONLY ; "every_provider_account")]
#[test_case(vec![slot(subscription(PRIMARY), false), lend_only(SECONDARY)], pinned(SECONDARY), PINNED_LEND_ONLY ; "a_pinned_provider_account")]
fn a_lend_only_provider_account_never_serves_this_machine(
    slots: Vec<ProviderAccountSlot>,
    selection: ProviderAccountSelection,
    expected: &str,
) {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.state.replace_snapshot(snapshot(slots, selection));

    let refused = harness.send(SESSION).unwrap_err().to_string();

    assert!(refused.contains(expected), "{refused}");
    assert!(harness.served().is_empty());
}

/// Whether a provider account may be warmed follows it in and out of lend only: a
/// warm armed before the change sends nothing after it, and none arms while
/// it lasts.
#[test]
fn a_warm_follows_a_provider_account_in_and_out_of_lend_only() {
    let harness = Harness::new(&[PRIMARY, SECONDARY], ProviderAccountSelection::Auto);
    harness.send(SESSION).unwrap();
    let armed = harness.warmer(SESSION).unwrap();
    let pool = |primary: ProviderAccountSlot| {
        snapshot(
            vec![primary, slot(subscription(SECONDARY), false)],
            ProviderAccountSelection::Auto,
        )
    };

    harness.state.replace_snapshot(pool(lend_only(PRIMARY)));
    let refused = smol::block_on(armed.warm()).is_err();
    let rearmed = harness.warmer(SESSION).is_some();
    harness
        .state
        .replace_snapshot(pool(slot(subscription(PRIMARY), false)));
    smol::block_on(harness.warmer(SESSION).unwrap().warm()).unwrap();

    assert_eq!((refused, rearmed), (true, false), "{WARM_SKIPS_LEND_ONLY}");
    assert_eq!(
        harness.script.lock().unwrap().warmed,
        [PRIMARY],
        "{WARM_SKIPS_LEND_ONLY}"
    );
}

#[test]
fn list_models_skips_a_lend_only_provider_account() {
    let harness = Harness::new(&[SECONDARY], ProviderAccountSelection::Auto);
    harness.state.replace_snapshot(snapshot(
        vec![lend_only(PRIMARY), slot(subscription(SECONDARY), false)],
        ProviderAccountSelection::Auto,
    ));

    smol::block_on(harness.router.list_models()).unwrap();

    assert_eq!(harness.state.built_instances().len(), 1);
}

/// A provider whose every provider account is lend only is unavailable here, and
/// asking for it by name says why.
#[test]
fn a_provider_with_only_lend_only_provider_accounts_is_not_built() {
    let factory: ProviderFactory = Arc::new(|provider_account: &ResolvedProviderAccount, _| {
        Ok(Box::new(FakeProviderAccount {
            name: provider_account.id.name.to_string(),
            script: Arc::default(),
        }) as Box<dyn Provider>)
    });
    let state = Arc::new(SlugState::fixed(
        SLUG,
        factory,
        snapshot(vec![lend_only(PRIMARY)], ProviderAccountSelection::Auto),
    ));

    let refused = RoutedProvider::with_state(state, Timeouts::default())
        .err()
        .map(|error| error.to_string())
        .unwrap_or_default();

    assert!(refused.contains(EVERY_LEND_ONLY), "{refused}");
}
