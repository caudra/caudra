//! Anthropic allows 4 cache breakpoints per request. We place them on: the last tool
//! definition, the system prompt, and the last block of the 2 most recent messages.

pub mod auth;
pub(crate) mod bedrock;
pub(crate) mod shared;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use caudra_config::client::{HttpClient, RequestTimeoutExt, Response};
use caudra_storage::auth::OAuthTokens;
use caudra_storage::log::{outcome, target};
use caudra_storage::provider_accounts::AccountIdentity;
use flume::Sender;
use futures_lite::io::{AsyncBufReadExt, BufReader};
use http::Request;
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::{debug, info, warn};

use crate::model::{Model, TokenUsage};
use crate::provider::{
    BoxFuture, CONTROL_SEED, CONTROL_TEMPERATURE, CacheWarm, Provider, WireRequest, refusal,
};
use crate::provider_accounts::{
    ProviderAccountSecret, QuotaWindow, ResolvedProviderAccount, WindowKind, quota,
};
use crate::providers::oauth::ProviderAccountStore;
use crate::types::{THINKING_ADAPTIVE, THINKING_BUDGET, ThinkingConfig};
use crate::{
    AgentError, CacheKey, Message, ProviderEvent, ProviderUsage, RequestOptions, StreamResponse,
    UsageLimit,
};

use super::Timeouts;

pub(crate) const API_VERSION: &str = "2023-06-01";
const API_ORIGIN: &str = auth::API_ORIGIN;
const MESSAGES_PATH: &str = "/v1/messages";
const OAUTH_MESSAGES_PATH: &str = "/v1/messages?beta=true";
const MODELS_PATH: &str = "/v1/models?limit=1000";
const USAGE_PATH: &str = "/api/oauth/usage";
const PROFILE_PATH: &str = "/api/oauth/profile";
const FAST_MODE_BETA: &str = "fast-mode-2026-02-01";
const BLOCK_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";
const DROP_BLOCK: &str = "drop_block";
const OAUTH_BETA: &str = "oauth-2025-04-20";
const THINKING_TOKEN_BETA: &str = "thinking-token-count-2026-05-13";
const OAUTH_MESSAGE_BETAS: &[&str] = &[
    "claude-code-20250219",
    OAUTH_BETA,
    "interleaved-thinking-2025-05-14",
    "prompt-caching-scope-2026-01-05",
    "context-management-2025-06-27",
    "advisor-tool-2026-03-01",
    THINKING_TOKEN_BETA,
    "extended-cache-ttl-2025-04-11",
];
const MONEY_EXPONENT: u32 = 2;
const LABEL_SESSION: &str = "5-hour usage";
const LABEL_WEEK_ALL: &str = "Weekly usage";
const EMPTY_USAGE_ERROR: &str =
    "Anthropic usage response contained no quota limits; the endpoint schema may have changed";
const OAUTH_METADATA_TIMEOUT: Duration = Duration::from_secs(10);
const AUTH_CHANGED_STATUS: u16 = 503;
const AUTH_CHANGED_MESSAGE: &str = "Anthropic authentication changed while retrying";
const NO_CREDENTIAL: &str = "this Anthropic account has neither a login nor an API key";
const STATUS_OK: u16 = 200;
const NO_SEED: &str = "the Anthropic API has no such field";
const TEMPERATURE_WHILE_THINKING: &str = "Claude takes one only with thinking off";
/// `tool_choice` types that make the model call a tool, so it must output.
const FORCED_TOOL_CHOICES: &[&str] = &["any", "tool"];

pub(crate) const PROVIDER: &str = "anthropic";
const ENV_VAR: &str = "ANTHROPIC_API_KEY";

inventory::submit!(caudra_config::providers::BuiltInProvider {
    slug: PROVIDER,
    display_name: "Anthropic",
    protocol: caudra_config::providers::Protocol::Anthropic,
    default_base_url: API_ORIGIN,
    default_api_key_env: ENV_VAR,
    default_model: "anthropic/claude-sonnet-5-5",
    plans: None,
    login_url: Some("https://console.anthropic.com/settings/keys"),
    needs_url: false,
});

/// Returns whether the fast-mode beta header must be attached. We re-check
/// `supports_fast()` here rather than trusting `opts.fast` alone, so a stale UI
/// flag can never bill an ineligible model at the premium fast-mode rate.
fn apply_fast_mode(body: &mut Value, model: &Model, opts: &RequestOptions) -> bool {
    let on = opts.fast && model.supports_fast();
    if on {
        body["speed"] = json!("fast");
    }
    on
}

pub(crate) fn apply_output_controls(body: &mut Value, opts: &RequestOptions) {
    if let Some(schema) = opts.schema() {
        body["output_config"]["format"] = json!({"type": "json_schema", "schema": schema});
    }
    if let Some(temperature) = opts.temperature() {
        body["temperature"] = json!(temperature);
    }
}

pub(crate) fn refuses_controls(model: &Model, opts: &RequestOptions) -> Option<String> {
    if opts.seed().is_some() {
        return Some(refusal(model, CONTROL_SEED, NO_SEED));
    }
    (opts.temperature().is_some() && opts.thinking.resolve(model).is_enabled())
        .then(|| refusal(model, CONTROL_TEMPERATURE, TEMPERATURE_WHILE_THINKING))
}

/// Newer models sign each thinking block over everything before it, and newer
/// provider accounts reject a turn whose signed prefix changed. Caudra changes it
/// routinely (pruned tool results, reloaded tools and instructions), so the
/// binding asks the API to drop the stale blocks instead. Only adaptive
/// thinking takes one: `between_tools` rejects any other field, and budgets
/// belong to models that run no prefix check. Returns whether the beta header
/// must be attached.
fn apply_block_binding(body: &mut Value) -> bool {
    let adaptive = body["thinking"]["type"] == THINKING_ADAPTIVE;
    if adaptive {
        body["thinking"]["block_binding"] = json!({"prefix_mismatch_behavior": DROP_BLOCK});
    }
    adaptive
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct OauthUsage {
    limits: Option<Vec<Value>>,
    spend: Option<Spend>,
    five_hour: Option<UsageWindow>,
    seven_day: Option<UsageWindow>,
    seven_day_oauth_apps: Option<UsageWindow>,
    seven_day_sonnet: Option<UsageWindow>,
    seven_day_opus: Option<UsageWindow>,
    cinder_cove: Option<UsageWindow>,
    extra_usage: Option<ExtraUsage>,
}

#[derive(Deserialize)]
struct ApiLimit {
    kind: String,
    #[serde(default)]
    percent: Option<f64>,
    #[serde(default)]
    resets_at: Option<String>,
    #[serde(default)]
    scope: Value,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Spend {
    enabled: bool,
    percent: Option<f64>,
    used: Option<Money>,
}

#[derive(Deserialize)]
struct Money {
    amount_minor: i64,
    #[serde(default)]
    currency: Option<String>,
    #[serde(default)]
    exponent: Option<u32>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct UsageWindow {
    utilization: Option<f64>,
    resets_at: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ExtraUsage {
    is_enabled: bool,
    utilization: Option<f64>,
    used_credits: Option<f64>,
    currency: Option<String>,
    decimal_places: Option<u32>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct OauthProfile {
    account: Option<ProfileAccount>,
    organization: Option<ProfileOrganization>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ProfileAccount {
    uuid: Option<String>,
    email_address: Option<String>,
    has_claude_pro: bool,
    has_claude_max: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ProfileOrganization {
    name: Option<String>,
    organization_type: Option<String>,
}

fn parse_reset(rfc3339: &str) -> Option<u64> {
    let ts: jiff::Timestamp = rfc3339.parse().ok()?;
    u64::try_from(ts.as_millisecond()).ok()
}

fn spent(minor_units: f64, exponent: Option<u32>, currency: Option<&str>) -> String {
    let amount = minor_units / 10f64.powi(exponent.unwrap_or(MONEY_EXPONENT) as i32);
    match currency {
        None | Some("USD") => format!("${amount:.2} spent"),
        Some(c) => format!("{amount:.2} {c} spent"),
    }
}

fn usage_percentage(percentage: f64) -> Option<u32> {
    percentage
        .is_finite()
        .then(|| percentage.round().clamp(0.0, 100.0) as u32)
}

fn limit_label(l: &ApiLimit) -> String {
    match l.kind.as_str() {
        "session" => LABEL_SESSION.into(),
        "weekly_all" => LABEL_WEEK_ALL.into(),
        "weekly_scoped" => match l
            .scope
            .pointer("/model/display_name")
            .or_else(|| l.scope.pointer("/surface/display_name"))
            .and_then(Value::as_str)
        {
            Some(name) => format!("Weekly {name} usage"),
            None => LABEL_WEEK_ALL.into(),
        },
        other => other.into(),
    }
}

fn credits_limit(u: &OauthUsage) -> Option<UsageLimit> {
    if let Some(spend) = u.spend.as_ref().filter(|spend| spend.enabled) {
        let detail = spend.used.as_ref().map(|money| {
            spent(
                money.amount_minor as f64,
                money.exponent,
                money.currency.as_deref(),
            )
        });
        let percentage = spend.percent.and_then(usage_percentage);
        if percentage.is_some() || detail.is_some() {
            return Some(UsageLimit {
                label: "Usage credits".into(),
                percentage,
                reset_at: None,
                detail,
                window: None,
                length_secs: None,
            });
        }
    }
    let extra = u.extra_usage.as_ref().filter(|extra| extra.is_enabled)?;
    let detail = extra
        .used_credits
        .map(|credits| spent(credits, extra.decimal_places, extra.currency.as_deref()));
    let percentage = extra.utilization.and_then(usage_percentage);
    (percentage.is_some() || detail.is_some()).then_some(UsageLimit {
        label: "Usage credits".into(),
        percentage,
        reset_at: None,
        detail,
        window: None,
        length_secs: None,
    })
}

fn limit_window(l: &ApiLimit) -> Option<WindowKind> {
    match l.kind.as_str() {
        "session" => Some(WindowKind::FiveHour),
        "weekly_all" | "weekly_oauth_apps" | "seven_day_oauth_apps" => Some(WindowKind::Weekly),
        "weekly_scoped" => Some(
            match l
                .scope
                .pointer("/model/display_name")
                .and_then(Value::as_str)
            {
                Some(model) => WindowKind::WeeklyScoped(model.to_ascii_lowercase()),
                None => WindowKind::Weekly,
            },
        ),
        other => Some(WindowKind::Other(other.replace('_', " "))),
    }
}

impl From<OauthUsage> for ProviderUsage {
    fn from(u: OauthUsage) -> Self {
        let mut limits = Vec::new();
        let mut has_session = false;
        let mut has_weekly = false;
        let mut has_oauth_apps = false;
        let mut has_sonnet = false;
        let mut has_opus = false;
        let mut has_cinder_cove = false;
        for value in u.limits.as_deref().unwrap_or_default() {
            let Ok(limit) = serde_json::from_value::<ApiLimit>(value.clone()) else {
                continue;
            };
            match limit.kind.as_str() {
                "session" => has_session = true,
                "weekly_all" => has_weekly = true,
                "weekly_oauth_apps" | "seven_day_oauth_apps" => has_oauth_apps = true,
                "cinder_cove" => has_cinder_cove = true,
                "weekly_scoped" => {
                    let name = limit
                        .scope
                        .pointer("/model/display_name")
                        .or_else(|| limit.scope.pointer("/surface/display_name"))
                        .and_then(Value::as_str);
                    has_sonnet |= name == Some("Sonnet");
                    has_opus |= name == Some("Opus");
                    has_oauth_apps |= name.is_some_and(|name| {
                        name.eq_ignore_ascii_case("OAuth apps")
                            || name.eq_ignore_ascii_case("Claude Code")
                    });
                }
                _ => {}
            }
            let percentage = limit.percent.and_then(usage_percentage);
            let reset_at = limit.resets_at.as_deref().and_then(parse_reset);
            if percentage.is_some() || reset_at.is_some() {
                let window = limit_window(&limit);
                limits.push(UsageLimit {
                    label: limit_label(&limit),
                    percentage,
                    reset_at,
                    detail: None,
                    length_secs: window
                        .as_ref()
                        .and_then(|kind| QuotaWindow::new(kind.clone(), 0.0, None).length_secs),
                    window,
                });
            }
        }
        let windows = [
            (
                !has_session,
                LABEL_SESSION,
                &u.five_hour,
                WindowKind::FiveHour,
            ),
            (
                !has_weekly,
                LABEL_WEEK_ALL,
                &u.seven_day,
                WindowKind::Weekly,
            ),
            (
                !has_oauth_apps,
                "Weekly OAuth apps usage",
                &u.seven_day_oauth_apps,
                WindowKind::Weekly,
            ),
            (
                !has_sonnet,
                "Weekly Sonnet usage",
                &u.seven_day_sonnet,
                WindowKind::WeeklyScoped("sonnet".into()),
            ),
            (
                !has_opus,
                "Weekly Opus usage",
                &u.seven_day_opus,
                WindowKind::WeeklyScoped("opus".into()),
            ),
            (
                !has_cinder_cove,
                "Cinder Cove usage",
                &u.cinder_cove,
                WindowKind::Other("cinder cove".into()),
            ),
        ];
        limits.extend(
            windows
                .into_iter()
                .filter_map(|(missing, label, window, kind)| {
                    let window = missing.then_some(window)?.as_ref()?;
                    let percentage = window.utilization.and_then(usage_percentage);
                    let reset_at = window.resets_at.as_deref().and_then(parse_reset);
                    (percentage.is_some() || reset_at.is_some()).then(|| UsageLimit {
                        label: label.into(),
                        percentage,
                        reset_at,
                        detail: None,
                        length_secs: QuotaWindow::new(kind.clone(), 0.0, None).length_secs,
                        window: Some(kind),
                    })
                }),
        );
        limits.extend(credits_limit(&u));
        ProviderUsage { plan: None, limits }
    }
}

fn parse_usage(response: &str) -> Result<ProviderUsage, AgentError> {
    let usage: ProviderUsage = serde_json::from_str::<OauthUsage>(response)?.into();
    if usage.limits.is_empty() {
        return Err(AgentError::Config {
            message: EMPTY_USAGE_ERROR.into(),
        });
    }
    Ok(usage)
}

fn profile_identity(profile: &OauthProfile) -> AccountIdentity {
    AccountIdentity {
        subject: profile
            .account
            .as_ref()
            .and_then(|account| account.uuid.clone()),
        email: profile
            .account
            .as_ref()
            .and_then(|account| account.email_address.clone()),
        organization: profile
            .organization
            .as_ref()
            .and_then(|organization| organization.name.clone()),
        plan: profile_plan(profile),
    }
}

fn profile_plan(profile: &OauthProfile) -> Option<String> {
    let organization_type = profile
        .organization
        .as_ref()
        .and_then(|organization| organization.organization_type.as_deref());
    match organization_type {
        Some("claude_pro") => Some("pro".into()),
        Some("claude_max") => Some("max".into()),
        Some("claude_team") => Some("team".into()),
        Some("claude_enterprise") => Some("enterprise".into()),
        _ if profile
            .account
            .as_ref()
            .is_some_and(|account| account.has_claude_max) =>
        {
            Some("max".into())
        }
        _ if profile
            .account
            .as_ref()
            .is_some_and(|account| account.has_claude_pro) =>
        {
            Some("pro".into())
        }
        _ => None,
    }
}

/// Reduce a `base_url` to a bare origin, tolerating a trailing `/v1/messages`
/// (which Anthropic base URLs historically included) and any query string
/// (e.g. `?beta=true` from Claude Code style endpoints).
fn origin(base_url: &str) -> &str {
    let without_query = base_url.split(['?', '#']).next().unwrap_or(base_url);
    let trimmed = without_query.trim_end_matches('/');
    trimmed.strip_suffix(MESSAGES_PATH).unwrap_or(trimmed)
}

fn api_url(auth: &super::ResolvedAuth, path: &str) -> String {
    format!(
        "{}{path}",
        origin(auth.base_url.as_deref().unwrap_or(API_ORIGIN))
    )
}

/// True when `base_url` targets the real Anthropic API, directly or via the
/// construction-time base-URL override (so quota stays visible behind a proxy).
fn first_party(base_url: &str, configured_override: Option<&str>) -> bool {
    let target = origin(base_url);
    target
        .strip_prefix("https://")
        .and_then(|rest| rest.split(['/', ':']).next())
        == Some("api.anthropic.com")
        || configured_override.is_some_and(|configured| origin(configured) == target)
}

/// Subscription quota only exists for OAuth tokens against the real Anthropic
/// API; API keys and anthropic-protocol third-party endpoints have none.
fn usage_eligible(auth: &super::ResolvedAuth, configured_override: Option<&str>) -> bool {
    auth.headers.iter().any(|(key, value)| {
        key.eq_ignore_ascii_case("authorization")
            && value
                .get(..7)
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case("bearer "))
    }) && auth
        .base_url
        .as_deref()
        .is_none_or(|url| first_party(url, configured_override))
}

fn resolve_anthropic_base_url() -> Option<String> {
    let config = caudra_config::providers::ProvidersConfig::load();
    caudra_config::providers::resolve_base_url("anthropic", config.get("anthropic"))
}

fn resolve_auth_from_key(key: &str, base_url: Option<String>) -> super::ResolvedAuth {
    super::ResolvedAuth {
        base_url,
        headers: vec![("x-api-key".into(), key.to_string())],
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthMode {
    ApiKey,
    ClaudeOauth,
    Injected,
}

fn native_auth(
    secret: &ProviderAccountSecret,
    base_url: Option<String>,
) -> Result<AuthSnapshot, AgentError> {
    match secret {
        ProviderAccountSecret::OAuth(tokens) => Ok(AuthSnapshot {
            resolved: auth::build_oauth_resolved(tokens),
            mode: AuthMode::ClaudeOauth,
            oauth_tokens: Some(tokens.clone()),
        }),
        ProviderAccountSecret::ApiKey { key, .. } => Ok(AuthSnapshot {
            resolved: resolve_auth_from_key(key, base_url),
            mode: AuthMode::ApiKey,
            oauth_tokens: None,
        }),
        ProviderAccountSecret::Keyless => Err(AgentError::Config {
            message: NO_CREDENTIAL.into(),
        }),
    }
}

#[derive(Clone, PartialEq, Eq)]
struct AuthSnapshot {
    resolved: super::ResolvedAuth,
    mode: AuthMode,
    oauth_tokens: Option<OAuthTokens>,
}

/// A turn as [`Anthropic::prepare`] builds it, with what its send needs beside
/// the request: the wire-to-canonical names that read an OAuth reply, and the
/// betas its body relies on.
struct PreparedRequest {
    wire: WireRequest,
    oauth_tool_names: Option<HashMap<String, String>>,
    betas: Vec<&'static str>,
}

struct AuthState {
    resolved: Arc<Mutex<super::ResolvedAuth>>,
    mode: AuthMode,
    oauth_tokens: Option<OAuthTokens>,
}

pub struct Anthropic {
    client: HttpClient,
    auth_state: Mutex<AuthState>,
    auth_update: async_lock::Mutex<()>,
    rejected_auth_credentials: Mutex<HashSet<String>>,
    store: Option<ProviderAccountStore>,
    system_prefix: Option<String>,
    stream_timeout: Duration,
    oauth_session_id: String,
    /// The subscription plan from the OAuth profile. It does not change between
    /// refreshes, so `/usage` asks once instead of spending the endpoint's tight
    /// rate limit on it every time.
    cached_plan: Mutex<Option<Option<String>>>,
    /// Env / `providers.toml` / inventory default, resolved once at construction.
    /// Reused by key rotation / reload so they do not re-parse providers.toml.
    resolved_base_url: Option<String>,
}

impl Anthropic {
    pub fn new(
        provider_account: &ResolvedProviderAccount,
        timeouts: Timeouts,
    ) -> Result<Self, AgentError> {
        let resolved_base_url = resolve_anthropic_base_url();
        let auth = native_auth(&provider_account.secret, resolved_base_url.clone())?;
        Ok(Self {
            client: super::http_client(timeouts, &super::proxy_route(resolved_base_url.as_deref())),
            auth_state: Mutex::new(AuthState {
                resolved: Arc::new(Mutex::new(auth.resolved)),
                mode: auth.mode,
                oauth_tokens: auth.oauth_tokens,
            }),
            auth_update: async_lock::Mutex::new(()),
            rejected_auth_credentials: Mutex::new(HashSet::new()),
            store: ProviderAccountStore::for_provider_account(provider_account)?,
            system_prefix: None,
            stream_timeout: timeouts.stream,
            oauth_session_id: random_id(),
            cached_plan: Mutex::new(None),
            resolved_base_url,
        })
    }

    pub(crate) fn with_auth(auth: Arc<Mutex<super::ResolvedAuth>>, timeouts: Timeouts) -> Self {
        Self {
            client: super::http_client(timeouts, &super::auth_proxy_route(&auth)),
            auth_state: Mutex::new(AuthState {
                resolved: auth,
                mode: AuthMode::Injected,
                oauth_tokens: None,
            }),
            auth_update: async_lock::Mutex::new(()),
            rejected_auth_credentials: Mutex::new(HashSet::new()),
            store: None,
            system_prefix: None,
            stream_timeout: timeouts.stream,
            oauth_session_id: random_id(),
            cached_plan: Mutex::new(None),
            // Custom / dynamic callers own their base URL; treating it as the
            // anthropic override would make every third-party endpoint look
            // first party and poll `/api/oauth/usage` against it.
            resolved_base_url: None,
        }
    }

    pub(crate) fn with_system_prefix(mut self, prefix: Option<String>) -> Self {
        self.system_prefix = prefix;
        self
    }

    fn auth_snapshot(&self) -> AuthSnapshot {
        let state = self.auth_state.lock().unwrap();
        let resolved = state.resolved.lock().unwrap().clone();
        AuthSnapshot {
            resolved,
            mode: state.mode,
            oauth_tokens: state.oauth_tokens.clone(),
        }
    }

    fn is_oauth(&self) -> bool {
        self.auth_snapshot().mode == AuthMode::ClaudeOauth
    }

    fn current_auth(&self) -> super::ResolvedAuth {
        self.auth_snapshot().resolved
    }

    fn rejected_auth_credentials(&self) -> Vec<String> {
        self.rejected_auth_credentials
            .lock()
            .unwrap()
            .iter()
            .cloned()
            .collect()
    }

    fn mark_auth_rejected(&self, credential: Option<String>) {
        if let Some(credential) = credential {
            self.rejected_auth_credentials
                .lock()
                .unwrap()
                .insert(credential);
        }
    }

    fn auth_replacement_available(&self, snapshot: &AuthSnapshot) -> bool {
        auth_credential(&snapshot.resolved).is_some_and(|credential| {
            !self
                .rejected_auth_credentials
                .lock()
                .unwrap()
                .contains(&credential)
        })
    }

    fn install_oauth_tokens(&self, tokens: &OAuthTokens) {
        let mut state = self.auth_state.lock().unwrap();
        *state.resolved.lock().unwrap() = auth::build_oauth_resolved(tokens);
        state.mode = AuthMode::ClaudeOauth;
        state.oauth_tokens = Some(tokens.clone());
        drop(state);
        let mut rejected = self.rejected_auth_credentials.lock().unwrap();
        if !rejected.contains(&tokens.access) {
            rejected.clear();
        }
    }

    fn install_resolved_auth(&self, auth: AuthSnapshot) {
        let mut state = self.auth_state.lock().unwrap();
        *state.resolved.lock().unwrap() = auth.resolved;
        state.mode = auth.mode;
        state.oauth_tokens = auth.oauth_tokens;
    }

    async fn refresh_oauth(
        &self,
        mut rejected_accesses: Vec<String>,
    ) -> Result<AuthSnapshot, AgentError> {
        let store = self.store.clone().ok_or_else(|| AgentError::Config {
            message: "OAuth refresh not available for externally-managed auth".into(),
        })?;
        let _update = self.auth_update.lock().await;
        let current = self.auth_snapshot();
        if current.mode != AuthMode::ClaudeOauth {
            return Ok(current);
        }
        for access in self.rejected_auth_credentials() {
            if !rejected_accesses.contains(&access) {
                rejected_accesses.push(access);
            }
        }
        let tokens =
            smol::unblock(move || auth::refresh_from_storage(&store, &rejected_accesses)).await?;
        self.install_oauth_tokens(&tokens);
        info!(
            target: target::PROVIDER,
            event = crate::auth_events::REFRESHED,
            provider = "anthropic",
            outcome = outcome::OK,
            "refreshed OAuth token"
        );
        Ok(self.auth_snapshot())
    }

    async fn auth_for_request(&self) -> Result<AuthSnapshot, AgentError> {
        let snapshot = self.auth_snapshot();
        let Some(store) = self
            .store
            .clone()
            .filter(|_| snapshot.mode == AuthMode::ClaudeOauth)
        else {
            return Ok(snapshot);
        };
        let _update = self.auth_update.lock().await;
        let current = self.auth_snapshot();
        if current.mode != AuthMode::ClaudeOauth {
            return Ok(current);
        }
        let attempted_access = auth_credential(&current.resolved);
        let rejected_accesses = self.rejected_auth_credentials();
        let tokens = smol::unblock(move || auth::refresh_from_storage(&store, &rejected_accesses))
            .await
            .inspect_err(|error| {
                if oauth_auth_error(error) {
                    self.mark_auth_rejected(attempted_access);
                }
                warn!(%error, "proactive Anthropic OAuth refresh failed");
            })?;
        self.install_oauth_tokens(&tokens);
        Ok(self.auth_snapshot())
    }

    async fn with_oauth_retry<T, F, Fut>(&self, operation: F) -> Result<T, AgentError>
    where
        F: Fn(super::ResolvedAuth, bool) -> Fut,
        Fut: std::future::Future<Output = Result<T, AgentError>>,
    {
        let snapshot = self.auth_for_request().await?;
        let oauth = snapshot.mode == AuthMode::ClaudeOauth;
        let request_auth = snapshot.resolved;
        let attempted_access = auth_credential(&request_auth);
        let result = operation(request_auth, oauth).await;
        let Err(error) = result else {
            return result;
        };
        if (oauth && oauth_auth_error(&error)) || (!oauth && error.is_auth_error()) {
            self.mark_auth_rejected(attempted_access);
        }
        if !oauth || !oauth_auth_error(&error) {
            return Err(error);
        }
        let retry_snapshot = self.refresh_oauth(self.rejected_auth_credentials()).await?;
        let retry_oauth = retry_snapshot.mode == AuthMode::ClaudeOauth;
        let retry_auth = retry_snapshot.resolved;
        let retry_access = bearer_token(&retry_auth);
        let retry = operation(retry_auth, retry_oauth).await;
        if matches!(&retry, Err(error) if oauth_auth_error(error)) {
            self.mark_auth_rejected(retry_access);
        }
        retry.map_err(normalize_oauth_auth_error)
    }

    /// The turn a send on `auth` carries. The dry run builds it from the auth
    /// in hand, so the preview and the send can never disagree.
    fn prepare(
        &self,
        auth: &AuthSnapshot,
        model: &Model,
        messages: &[Message],
        system: &str,
        tools: &Value,
        opts: &RequestOptions,
    ) -> PreparedRequest {
        let oauth = auth.mode == AuthMode::ClaudeOauth;
        let mut body = shared::messages_body(
            model,
            shared::strip_long_context(&model.id),
            messages,
            self.system_prefix.as_deref(),
            system,
            tools,
            &opts.thinking,
        );
        let oauth_tool_names = oauth.then(|| {
            shared::apply_oauth_request_profile(&mut body, system, auth::CLAUDE_CODE_VERSION)
        });
        let mut betas = if oauth {
            OAUTH_MESSAGE_BETAS.to_vec()
        } else if body["thinking"]["display"] == "summarized"
            && auth
                .resolved
                .base_url
                .as_deref()
                .is_none_or(|url| first_party(url, None))
            && ThinkingConfig::supports_summary_estimates(&model.id)
        {
            vec![THINKING_TOKEN_BETA]
        } else {
            Vec::new()
        };
        apply_output_controls(&mut body, opts);
        if apply_fast_mode(&mut body, model, opts) {
            betas.push(FAST_MODE_BETA);
        }
        if apply_block_binding(&mut body) {
            betas.push(BLOCK_BINDING_BETA);
        }
        let path = if oauth {
            OAUTH_MESSAGES_PATH
        } else {
            MESSAGES_PATH
        };
        PreparedRequest {
            wire: WireRequest::post(api_url(&auth.resolved, path), body),
            oauth_tool_names,
            betas,
        }
    }

    fn build_request(
        &self,
        auth: &super::ResolvedAuth,
        oauth: bool,
        method: &str,
        path: &str,
    ) -> http::request::Builder {
        self.build_request_with_session(auth, oauth, method, &api_url(auth, path), None)
    }

    fn build_request_with_session(
        &self,
        auth: &super::ResolvedAuth,
        oauth: bool,
        method: &str,
        url: &str,
        session_id: Option<&str>,
    ) -> http::request::Builder {
        request_builder(
            auth,
            oauth,
            method,
            url,
            session_id.unwrap_or(&self.oauth_session_id),
        )
    }

    /// `None` unless the request goes to the first-party API, where a send with
    /// `max_tokens: 0` refreshes the cache and bills only a cache read. Budget
    /// thinking, a structured format, and a forced tool choice each refuse it.
    fn prepare_warm(
        &self,
        model: &Model,
        messages: &[Message],
        system: &str,
        tools: &Value,
        opts: &RequestOptions,
        cache_key: Option<&CacheKey>,
    ) -> Option<AnthropicWarm> {
        let auth = self.auth_snapshot();
        let ttl = self.warm_ttl(&auth, model, opts)?;
        let mut request = self.prepare(&auth, model, messages, system, tools, opts);
        let body = &mut request.wire.body;
        if !warmable_body(body) {
            return None;
        }
        body["max_tokens"] = json!(0);
        body.as_object_mut()?.remove("stream");
        Some(AnthropicWarm {
            client: self.client.clone(),
            oauth: auth.mode == AuthMode::ClaudeOauth,
            auth: auth.resolved,
            session_id: cache_key
                .map_or(self.oauth_session_id.as_str(), CacheKey::as_str)
                .to_owned(),
            method: request.wire.method,
            url: request.wire.url,
            betas: request.betas.join(","),
            body: serde_json::to_vec(&request.wire.body).ok()?,
            ttl,
        })
    }

    /// The lifetime a warm refreshes, when the request would warm at all:
    /// first-party only, and with thinking that can run with no output.
    fn warm_ttl(
        &self,
        auth: &AuthSnapshot,
        model: &Model,
        opts: &RequestOptions,
    ) -> Option<Duration> {
        if auth.mode == AuthMode::Injected
            || !auth
                .resolved
                .base_url
                .as_deref()
                .is_none_or(|url| first_party(url, None))
        {
            return None;
        }
        let mut thinking = json!({});
        opts.thinking.apply_to_body(&mut thinking, model);
        if !warmable_body(&thinking) {
            return None;
        }
        self.prompt_cache_ttl(model)
    }

    async fn do_stream_request(
        &self,
        auth: &AuthSnapshot,
        request: &PreparedRequest,
        event_tx: &Sender<ProviderEvent>,
        cache_key: Option<&CacheKey>,
    ) -> Result<StreamResponse, AgentError> {
        let json_body = serde_json::to_vec(&request.wire.body)?;
        let oauth = auth.mode == AuthMode::ClaudeOauth;
        let mut builder = self
            .build_request_with_session(
                &auth.resolved,
                oauth,
                request.wire.method,
                &request.wire.url,
                cache_key.map(CacheKey::as_str),
            )
            .header("content-type", "application/json");
        if !request.betas.is_empty() {
            builder = builder.header("anthropic-beta", request.betas.join(","));
        }
        let response = self.client.send(builder.body(json_body)?).await?;
        let status = response.status().as_u16();

        if status == STATUS_OK {
            let quota = quota::from_anthropic_headers(response.headers());
            event_tx.send_async(ProviderEvent::ResponseHead).await?;
            let mut streamed = parse_sse_inner(
                response,
                event_tx,
                self.stream_timeout,
                request.oauth_tool_names.as_ref(),
            )
            .await?;
            streamed.quota = quota;
            Ok(streamed)
        } else {
            Err(AgentError::from_response(response).await)
        }
    }

    async fn do_list_models(
        &self,
        auth: &super::ResolvedAuth,
        oauth: bool,
    ) -> Result<Vec<crate::model::ModelInfo>, AgentError> {
        let mut models = Vec::new();
        let mut after_id: Option<String> = None;

        loop {
            let mut path = MODELS_PATH.to_string();
            if let Some(cursor) = &after_id {
                path.push_str(&format!("&after_id={cursor}"));
            }

            let request = self
                .build_request(auth, oauth, "GET", &path)
                .body(Vec::new())?;
            let mut response = self.client.send(request).await?;
            if response.status().as_u16() != 200 {
                return Err(AgentError::from_response(response).await);
            }

            let body_text = response.body_mut().text().await?;
            let page: ModelsPage = serde_json::from_str(&body_text)?;
            for m in page.data {
                if !super::serves_endpoint(&m.supported_endpoints, MESSAGES_PATH) {
                    continue;
                }
                if m.max_input_tokens >= shared::LONG_CONTEXT_WINDOW {
                    models.push(crate::model::ModelInfo::id_only(format!(
                        "{}{}",
                        m.id,
                        shared::LONG_CONTEXT_SUFFIX
                    )));
                }
                models.push(crate::model::ModelInfo::id_only(m.id));
            }

            if !page.has_more {
                break;
            }
            after_id = page.last_id;
        }

        models.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(models)
    }

    async fn do_oauth_get(
        &self,
        auth: &super::ResolvedAuth,
        path: &str,
    ) -> Result<String, AgentError> {
        let request = self
            .build_request(auth, true, "GET", path)
            .timeout(OAUTH_METADATA_TIMEOUT)
            .header("anthropic-beta", OAUTH_BETA)
            .header("content-type", "application/json")
            .body(Vec::new())?;
        let mut response = self.client.send(request).await?;
        if response.status().as_u16() != 200 {
            return Err(AgentError::from_response(response).await);
        }
        Ok(response.body_mut().text().await?)
    }

    async fn do_fetch_usage(
        &self,
        auth: &super::ResolvedAuth,
    ) -> Result<ProviderUsage, AgentError> {
        parse_usage(&self.do_oauth_get(auth, USAGE_PATH).await?)
    }

    async fn usage_without_plan(&self) -> Result<Option<ProviderUsage>, AgentError> {
        if !usage_eligible(&self.current_auth(), self.resolved_base_url.as_deref()) {
            return Ok(None);
        }
        self.with_oauth_retry(|auth, _| async move { self.do_fetch_usage(&auth).await })
            .await
            .map(Some)
    }

    async fn do_fetch_profile_plan(
        &self,
        auth: &super::ResolvedAuth,
    ) -> Result<Option<String>, AgentError> {
        let profile: OauthProfile =
            serde_json::from_str(&self.do_oauth_get(auth, PROFILE_PATH).await?)?;
        Ok(profile_plan(&profile))
    }

    /// A failure is not remembered, so the next refresh asks again.
    async fn cached_profile_plan(&self) -> Option<String> {
        if let Some(plan) = self.cached_plan.lock().unwrap().clone() {
            return plan;
        }
        match self
            .with_oauth_retry(|auth, _| async move { self.do_fetch_profile_plan(&auth).await })
            .await
        {
            Ok(plan) => {
                *self.cached_plan.lock().unwrap() = Some(plan.clone());
                plan
            }
            Err(error) => {
                warn!(%error, "failed to fetch Anthropic OAuth profile");
                None
            }
        }
    }
}

#[cfg(test)]
impl Anthropic {
    fn with_test_auth(resolved: super::ResolvedAuth, mode: AuthMode) -> Self {
        let provider = Self::with_auth(Arc::new(Mutex::new(resolved)), Timeouts::default());
        provider.auth_state.lock().unwrap().mode = mode;
        provider
    }
}

fn bearer_token(auth: &super::ResolvedAuth) -> Option<String> {
    auth.headers.iter().find_map(|(key, value)| {
        key.eq_ignore_ascii_case("authorization")
            .then(|| {
                value
                    .strip_prefix("Bearer ")
                    .or_else(|| value.strip_prefix("bearer "))
            })
            .flatten()
            .map(ToOwned::to_owned)
    })
}

fn auth_credential(auth: &super::ResolvedAuth) -> Option<String> {
    bearer_token(auth).or_else(|| {
        auth.headers
            .iter()
            .find_map(|(key, value)| key.eq_ignore_ascii_case("x-api-key").then(|| value.clone()))
    })
}

fn oauth_auth_error(error: &AgentError) -> bool {
    matches!(error, AgentError::Api { status: 401, .. })
        || matches!(error, AgentError::Api { status: 403, message, .. } if message.contains("OAuth token has been revoked"))
}

fn normalize_oauth_auth_error(error: AgentError) -> AgentError {
    match error {
        AgentError::Api {
            status: 403,
            message,
            ..
        } if message.contains("OAuth token has been revoked") => AgentError::api(401, message),
        error => error,
    }
}

fn request_builder(
    auth: &super::ResolvedAuth,
    oauth: bool,
    method: &str,
    url: &str,
    session_id: &str,
) -> http::request::Builder {
    let user_agent = if oauth {
        format!("claude-cli/{} (external, cli)", auth::CLAUDE_CODE_VERSION)
    } else {
        super::user_agent().into()
    };
    let mut builder = Request::builder()
        .method(method)
        .uri(url)
        .header("anthropic-version", API_VERSION)
        .header("user-agent", user_agent);
    if oauth {
        builder = builder
            .header("x-app", "cli")
            .header("x-claude-code-session-id", session_id)
            .header("x-client-request-id", random_id())
            .header("anthropic-dangerous-direct-browser-access", "true");
    }
    auth.configure_request(builder)
}

/// Budget thinking cannot run with no output, a structured format and a forced
/// tool choice must produce some, so the API refuses `max_tokens: 0` for each.
fn warmable_body(body: &Value) -> bool {
    body["thinking"]["type"] != THINKING_BUDGET
        && body["output_config"].get("format").is_none()
        && !FORCED_TOOL_CHOICES.contains(&body["tool_choice"]["type"].as_str().unwrap_or_default())
}

/// A turn's request as [`Anthropic::prepare`] built it, with `max_tokens: 0`
/// and no stream, on the credential the turn was sent with.
struct AnthropicWarm {
    client: HttpClient,
    oauth: bool,
    auth: super::ResolvedAuth,
    session_id: String,
    method: &'static str,
    url: String,
    betas: String,
    body: Vec<u8>,
    ttl: Duration,
}

impl CacheWarm for AnthropicWarm {
    fn ttl(&self) -> Duration {
        self.ttl
    }

    fn warm(&self) -> BoxFuture<'_, Result<TokenUsage, AgentError>> {
        Box::pin(async move {
            let mut builder = request_builder(
                &self.auth,
                self.oauth,
                self.method,
                &self.url,
                &self.session_id,
            )
            .header("content-type", "application/json");
            if !self.betas.is_empty() {
                builder = builder.header("anthropic-beta", &self.betas);
            }
            let mut response = self.client.send(builder.body(self.body.clone())?).await?;
            if response.status().as_u16() != STATUS_OK {
                return Err(AgentError::from_response(response).await);
            }
            Ok(shared::reply_usage(&response.body_mut().read_all().await?)?)
        })
    }
}

fn random_id() -> String {
    let high = fastrand::u64(..);
    let low = fastrand::u64(..);
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        high >> 32,
        (high >> 16) & 0xffff,
        high & 0xffff,
        low >> 48,
        low & 0xffff_ffff_ffff,
    )
}

impl Provider for Anthropic {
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
            let auth_snapshot = self.auth_for_request().await?;
            let request = self.prepare(&auth_snapshot, model, messages, system, tools, &opts);

            debug!(model = %model.id, num_messages = messages.len(), thinking = ?opts.thinking, betas = ?request.betas, "sending API request");
            if auth_snapshot.mode != AuthMode::ClaudeOauth {
                let attempted_credential = auth_credential(&auth_snapshot.resolved);
                let result = self
                    .do_stream_request(&auth_snapshot, &request, event_tx, cache_key)
                    .await;
                if matches!(&result, Err(error) if error.is_auth_error()) {
                    self.mark_auth_rejected(attempted_credential);
                }
                return result;
            }

            let attempted_access = bearer_token(&auth_snapshot.resolved);
            let (relay_tx, relay_rx) = flume::unbounded();
            let attempt = async {
                let result = self
                    .do_stream_request(&auth_snapshot, &request, &relay_tx, cache_key)
                    .await;
                drop(relay_tx);
                result
            };
            let forward = async move {
                let mut forwarded = 0usize;
                while let Ok(event) = relay_rx.recv_async().await {
                    forwarded += usize::from(event.is_content());
                    if event_tx.send_async(event).await.is_err() {
                        break;
                    }
                }
                forwarded
            };
            let (result, forwarded) = futures_lite::future::zip(attempt, forward).await;
            if matches!(&result, Err(error) if oauth_auth_error(error)) {
                self.mark_auth_rejected(attempted_access);
            }
            if matches!(&result, Err(error) if oauth_auth_error(error)) && forwarded == 0 {
                let retry_auth = self.refresh_oauth(self.rejected_auth_credentials()).await?;
                if retry_auth.mode != AuthMode::ClaudeOauth {
                    return Err(AgentError::api(AUTH_CHANGED_STATUS, AUTH_CHANGED_MESSAGE));
                }
                let retry_access = bearer_token(&retry_auth.resolved);
                let retry_request =
                    self.prepare(&retry_auth, model, messages, system, tools, &opts);
                let retry = self
                    .do_stream_request(&retry_auth, &retry_request, event_tx, cache_key)
                    .await;
                if matches!(&retry, Err(error) if oauth_auth_error(error)) {
                    self.mark_auth_rejected(retry_access);
                }
                return retry.map_err(normalize_oauth_auth_error);
            }
            result.map_err(normalize_oauth_auth_error)
        })
    }

    fn refuses(&self, model: &Model, opts: &RequestOptions) -> Option<String> {
        refuses_controls(model, opts)
    }

    fn wire_request(
        &self,
        model: &Model,
        messages: &[Message],
        system: &str,
        tools: &Value,
        opts: &RequestOptions,
        _cache_key: Option<&CacheKey>,
    ) -> Result<WireRequest, AgentError> {
        Ok(self
            .prepare(&self.auth_snapshot(), model, messages, system, tools, opts)
            .wire)
    }

    fn cache_warmer(
        &self,
        model: &Model,
        messages: &[Message],
        system: &str,
        tools: &Value,
        opts: &RequestOptions,
        cache_key: Option<&CacheKey>,
    ) -> Option<Box<dyn CacheWarm>> {
        self.prepare_warm(model, messages, system, tools, opts, cache_key)
            .map(|warm| Box::new(warm) as Box<dyn CacheWarm>)
    }

    fn cache_warm_ttl(
        &self,
        model: &Model,
        opts: &RequestOptions,
        _cache_key: Option<&CacheKey>,
    ) -> Option<Duration> {
        self.warm_ttl(&self.auth_snapshot(), model, opts)
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<crate::model::ModelInfo>, AgentError>> {
        Box::pin(async move {
            self.with_oauth_retry(
                |auth, oauth| async move { self.do_list_models(&auth, oauth).await },
            )
            .await
        })
    }

    fn reload_auth(&self) -> BoxFuture<'_, Result<(), AgentError>> {
        Box::pin(async {
            let Some(store) = self.store.clone() else {
                return Ok(());
            };
            let _update = self.auth_update.lock().await;
            let base_url = self.resolved_base_url.clone();
            let auth = smol::unblock(move || native_auth(&store.reload()?, base_url)).await?;
            self.install_resolved_auth(auth);
            let snapshot = self.auth_snapshot();
            let mut rejected = self.rejected_auth_credentials.lock().unwrap();
            if auth_credential(&snapshot.resolved)
                .is_none_or(|credential| !rejected.contains(&credential))
            {
                rejected.clear();
            }
            debug!("reloaded Anthropic auth from storage");
            Ok(())
        })
    }

    fn reload_auth_if_changed(&self) -> BoxFuture<'_, Result<bool, AgentError>> {
        Box::pin(async {
            let previous = self.auth_snapshot();
            self.reload_auth().await?;
            let current = self.auth_snapshot();
            Ok(previous.resolved != current.resolved || self.auth_replacement_available(&current))
        })
    }

    fn refresh_auth(&self) -> BoxFuture<'_, Result<(), AgentError>> {
        Box::pin(async {
            if self.is_oauth() {
                let mut rejected = self.rejected_auth_credentials();
                if rejected.is_empty()
                    && let Some(access) = bearer_token(&self.auth_snapshot().resolved)
                {
                    rejected.push(access);
                }
                self.refresh_oauth(rejected).await.map(|_| ())
            } else {
                self.reload_auth().await
            }
        })
    }

    fn renew_auth(&self) -> BoxFuture<'_, Result<(), AgentError>> {
        Box::pin(async { self.auth_for_request().await.map(drop) })
    }

    fn fetch_usage(&self) -> BoxFuture<'_, Result<Option<ProviderUsage>, AgentError>> {
        Box::pin(async move {
            let Some(mut usage) = self.usage_without_plan().await? else {
                return Ok(None);
            };
            usage.plan = self.cached_profile_plan().await;
            Ok(Some(usage))
        })
    }

    fn fetch_quota(&self) -> BoxFuture<'_, Result<Option<ProviderUsage>, AgentError>> {
        Box::pin(self.usage_without_plan())
    }

    fn adjust_model(&self, model: &mut Model) {
        // A custom endpoint speaks the protocol but may refuse a document,
        // so there a model reads PDFs only when its config declares it.
        if self.auth_snapshot().mode != AuthMode::Injected {
            model.supports_pdf = true;
        }
    }

    fn reasoning_transport(&self, _model: &Model) -> crate::ReasoningTransport {
        crate::ReasoningTransport::AnthropicMessages
    }
}

#[derive(Deserialize)]
struct ApiModelInfo {
    id: String,
    #[serde(default)]
    max_input_tokens: u32,
    #[serde(default)]
    supported_endpoints: Value,
}

#[derive(Deserialize)]
struct ModelsPage {
    data: Vec<ApiModelInfo>,
    #[serde(default)]
    has_more: bool,
    last_id: Option<String>,
}

pub(crate) async fn parse_sse(
    response: Response,
    event_tx: &Sender<ProviderEvent>,
    stream_timeout: Duration,
) -> Result<StreamResponse, AgentError> {
    parse_sse_inner(response, event_tx, stream_timeout, None).await
}

async fn parse_sse_inner(
    response: Response,
    event_tx: &Sender<ProviderEvent>,
    stream_timeout: Duration,
    oauth_tool_names: Option<&HashMap<String, String>>,
) -> Result<StreamResponse, AgentError> {
    let reader = BufReader::new(response.into_body());
    let mut lines = reader.lines();
    let mut parser = oauth_tool_names.map_or_else(shared::EventParser::new, |names| {
        shared::EventParser::new_oauth(names.clone())
    });
    let mut current_event = String::new();
    let mut deadline = Instant::now() + stream_timeout;

    while let Some(line) = super::next_sse_line(&mut lines, &mut deadline, stream_timeout).await? {
        if let Some(rest) = line.strip_prefix("event:") {
            current_event = rest.strip_prefix(' ').unwrap_or(rest).to_string();
            continue;
        }

        let data = match line.strip_prefix("data:") {
            Some(d) => d.strip_prefix(' ').unwrap_or(d),
            None => continue,
        };

        if parser
            .process(&current_event, data, event_tx)
            .await?
            .is_break()
        {
            break;
        }
    }

    Ok(parser.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Billing;
    use crate::providers::ResolvedAuth;
    use crate::providers::test_support::CREDENTIAL_IN_URL;
    use crate::{
        ContentBlock, EMPTY_RESPONSE_MARKER, INVALID_TOOL_JSON_KEY, OutputControls, ProviderEvent,
        Role, StopReason, ThinkingConfig, TokenUsage,
    };
    use caudra_config::client::Body;
    use caudra_storage::id::SessionId;
    use caudra_storage::tool_outputs::ToolOutputRef;
    use serde_json::{Value, json};
    use shared::build_wire_messages;
    use std::time::Duration;
    use test_case::test_case;

    const TEST_STREAM_TIMEOUT: Duration = Duration::from_secs(300);
    const RAW_TEXT_LOST: &str = "an unparseable tool input must keep its raw text for the model";
    const THIRD_PARTY_BASE_URL: &str = "https://proxy.example.com/v1/messages";
    const STORED_OUTPUT: &str = "first\nsecond";
    const CREDENTIAL: &str = "sk-ant-credential";
    const REFRESH_TOKEN: &str = "refresh";
    const LONG_CONTEXT_MODEL: &str = "anthropic/claude-opus-4-8-1m";
    const WIRE_MODEL: &str = "claude-opus-4-8";
    const USER_TEXT: &str = "hello";
    const SYSTEM_PROMPT: &str = "Caudra system";
    const SYSTEM_PREFIX: &str = "Operator prefix";
    const CACHE_CONTROL_KEY: &str = "\"cache_control\"";
    const BREAKPOINT_BUDGET: usize = 4;
    const BUDGET_TOKENS: u32 = 4_096;
    const OVER_BUDGET: &str = "the Messages API rejects a request with more than four breakpoints";
    const BREAKPOINT_MISPLACED: &str =
        "only the last tool and the last block of the last message cache what precedes them";
    const REPLY_TEXT: &str = "reply";
    const WARM_BODY_DRIFTED: &str =
        "a warm must send the turn's body byte for byte apart from max_tokens and stream";
    const UNWARMABLE_WARMED: &str = "a request the API refuses at max_tokens 0 must not warm";
    /// A model that keeps an explicit thinking budget instead of adapting it.
    const BUDGET_MODEL: &str = "anthropic/claude-sonnet-4-5";
    const OPTIONAL_THINKING_MODEL: &str = "anthropic/claude-haiku-5-5";
    const CHEAP_TTL_DISAGREES: &str =
        "the cheap lifetime check must agree with the warm the request builds";
    const WARM_REPLY: &str = r#"{"id":"msg_1","type":"message","role":"assistant","content":[],
        "stop_reason":"max_tokens","usage":{"input_tokens":3,"output_tokens":0,
        "cache_creation_input_tokens":0,"cache_read_input_tokens":150000}}"#;
    const FOLLOW_UP_TEXT: &str = "and then";
    const PROVIDER_ACCOUNT_NAME: &str = "personal";
    const PROFILE_UUID: &str = "4f1c9e2a-account";
    const PROFILE_EMAIL: &str = "jane@example.com";
    const PROFILE_ORGANIZATION: &str = "Jane's Organization";

    const USAGE_BODY: &str = r#"{
        "five_hour": {"utilization": 14.0, "resets_at": "2026-02-06T22:00:00+00:00"},
        "seven_day": {"utilization": 2.0,  "resets_at": "2026-02-09T00:00:00+00:00"},
        "limits": [
            {"kind": "session",       "group": "session", "percent": 14, "severity": "normal",
             "resets_at": "2026-02-06T22:00:00+00:00", "scope": null, "is_active": true},
            {"kind": "weekly_all",    "group": "weekly",  "percent": 2,  "severity": "normal",
             "resets_at": "2026-02-09T00:00:00+00:00", "scope": null, "is_active": false},
            {"kind": "weekly_scoped", "group": "weekly",  "percent": 3,  "severity": "normal",
             "resets_at": "2026-02-09T00:00:00+00:00",
             "scope": {"model": {"id": null, "display_name": "Fable"}, "surface": null},
             "is_active": false}
        ],
        "extra_usage": {"is_enabled": true, "monthly_limit": 15000, "used_credits": 233.0,
                        "utilization": 1.55, "currency": "USD", "decimal_places": 2},
        "spend": {
            "used":  {"amount_minor": 233,   "currency": "USD", "exponent": 2},
            "limit": {"amount_minor": 15000, "currency": "USD", "exponent": 2},
            "percent": 2, "severity": "normal", "enabled": true
        }
    }"#;

    #[test]
    fn parse_oauth_usage_response() {
        let parsed: OauthUsage = serde_json::from_str(USAGE_BODY).unwrap();
        let usage: ProviderUsage = parsed.into();
        assert!(usage.plan.is_none());
        assert_eq!(usage.limits.len(), 4);
        assert_eq!(usage.limits[0].label, "5-hour usage");
        assert_eq!(usage.limits[0].percentage, Some(14));
        assert_eq!(usage.limits[0].reset_at, Some(1770415200000));
        assert_eq!(usage.limits[1].label, "Weekly usage");
        assert_eq!(usage.limits[1].percentage, Some(2));
        assert_eq!(usage.limits[2].label, "Weekly Fable usage");
        assert_eq!(usage.limits[2].percentage, Some(3));
        assert_eq!(usage.limits[3].label, "Usage credits");
        assert_eq!(usage.limits[3].percentage, Some(2));
        assert_eq!(usage.limits[3].reset_at, None);
        assert_eq!(usage.limits[3].detail.as_deref(), Some("$2.33 spent"));
    }

    #[test]
    fn parse_oauth_usage_windows_fallback() {
        let body = r#"{
            "five_hour":        {"utilization": 35.4, "resets_at": "2026-02-06T22:00:00+00:00"},
            "seven_day":        {"utilization": 14.0, "resets_at": "2026-02-09T00:00:00+00:00"},
            "seven_day_sonnet": {"utilization": 39.0, "resets_at": "2026-02-09T00:00:00+00:00"},
            "seven_day_opus":   {"utilization": 2.6,  "resets_at": "2026-02-09T00:00:00+00:00"},
            "extra_usage":      {"is_enabled": true, "used_credits": 233.0, "utilization": 2.0}
        }"#;
        let parsed: OauthUsage = serde_json::from_str(body).unwrap();
        let usage: ProviderUsage = parsed.into();
        assert_eq!(usage.limits.len(), 5);
        assert_eq!(usage.limits[0].label, "5-hour usage");
        assert_eq!(usage.limits[0].percentage, Some(35));
        assert_eq!(usage.limits[0].reset_at, Some(1770415200000));
        assert_eq!(usage.limits[1].label, "Weekly usage");
        assert_eq!(usage.limits[2].label, "Weekly Sonnet usage");
        assert_eq!(usage.limits[3].label, "Weekly Opus usage");
        assert_eq!(usage.limits[3].percentage, Some(3));
        assert_eq!(usage.limits[4].label, "Usage credits");
        assert_eq!(usage.limits[4].percentage, Some(2));
        assert_eq!(usage.limits[4].detail.as_deref(), Some("$2.33 spent"));
    }

    #[test]
    fn parse_oauth_usage_null_windows_skipped() {
        let body = r#"{
            "five_hour": {"utilization": 5.0, "resets_at": "not a timestamp"},
            "seven_day_opus": null,
            "extra_usage": {"is_enabled": true, "utilization": null}
        }"#;
        let parsed: OauthUsage = serde_json::from_str(body).unwrap();
        let usage: ProviderUsage = parsed.into();
        assert_eq!(usage.limits.len(), 1);
        assert_eq!(usage.limits[0].label, "5-hour usage");
        assert_eq!(usage.limits[0].reset_at, None);
    }

    #[test]
    fn structured_limits_fill_missing_flat_windows() {
        let body = r#"{
            "limits": [{"kind": "weekly_all", "percent": 24, "resets_at": null}],
            "five_hour": {"utilization": 12, "resets_at": "2026-02-06T22:00:00Z"}
        }"#;
        let usage = parse_usage(body).unwrap();
        assert_eq!(usage.limits.len(), 2);
        assert_eq!(usage.limits[0].label, "Weekly usage");
        assert_eq!(usage.limits[1].label, "5-hour usage");
    }

    #[test]
    fn null_and_malformed_limits_fall_back_to_windows() {
        let null_limits = r#"{"limits": null, "seven_day": {"utilization": 8}}"#;
        assert_eq!(
            parse_usage(null_limits).unwrap().limits[0].label,
            "Weekly usage"
        );

        let malformed = r#"{
            "limits": [{"percent": "bad"}, {"kind": "session", "percent": 150}],
            "seven_day": {"utilization": -4}
        }"#;
        let usage = parse_usage(malformed).unwrap();
        assert_eq!(usage.limits[0].percentage, Some(100));
        assert_eq!(usage.limits[1].percentage, Some(0));
    }

    #[test]
    fn current_special_usage_windows_are_preserved() {
        let usage = parse_usage(
            r#"{
                "seven_day_oauth_apps": {"utilization": 18},
                "cinder_cove": {"utilization": 7}
            }"#,
        )
        .unwrap();
        assert_eq!(usage.limits.len(), 2);
        assert_eq!(usage.limits[0].label, "Weekly OAuth apps usage");
        assert_eq!(usage.limits[1].label, "Cinder Cove usage");
    }

    #[test]
    fn empty_usage_response_is_rejected() {
        assert_eq!(
            parse_usage("{}").unwrap_err().to_string(),
            EMPTY_USAGE_ERROR
        );
    }

    #[test_case("claude_pro", "pro")]
    #[test_case("claude_max", "max")]
    #[test_case("claude_team", "team")]
    #[test_case("claude_enterprise", "enterprise")]
    fn profile_maps_subscription_type(organization_type: &str, expected: &str) {
        let profile = OauthProfile {
            organization: Some(ProfileOrganization {
                organization_type: Some(organization_type.into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(profile_plan(&profile).as_deref(), Some(expected));
    }

    #[test]
    fn profile_names_the_account_it_signs_in_as() {
        let profile: OauthProfile = serde_json::from_value(json!({
            "account": {
                "uuid": PROFILE_UUID,
                "email_address": PROFILE_EMAIL,
                "has_claude_max": true,
            },
            "organization": {"name": PROFILE_ORGANIZATION, "organization_type": "claude_max"},
        }))
        .unwrap();

        assert_eq!(
            profile_identity(&profile),
            AccountIdentity {
                subject: Some(PROFILE_UUID.into()),
                email: Some(PROFILE_EMAIL.into()),
                organization: Some(PROFILE_ORGANIZATION.into()),
                plan: Some("max".into()),
            }
        );
    }

    #[test]
    fn expired_tokens_do_not_refresh_at_construction() {
        let provider_account = ResolvedProviderAccount {
            secret: ProviderAccountSecret::OAuth(OAuthTokens {
                access: CREDENTIAL.into(),
                refresh: REFRESH_TOKEN.into(),
                expires: 0,
                refresh_expires: None,
                account_id: None,
            }),
            ..crate::provider_accounts::resolved::test_support::api_key_provider_account(
                PROVIDER,
                PROVIDER_ACCOUNT_NAME,
                CREDENTIAL,
            )
        };

        let provider =
            Anthropic::new(&provider_account, crate::providers::Timeouts::default()).unwrap();

        assert_eq!(provider.current_auth().headers, oauth_auth().headers);
    }

    #[test]
    fn oauth_request_profile_rewrites_identity_and_tools() {
        let mut body = json!({
            "system": [{"type": "text", "text": "old"}],
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "hello world"}]},
                {"role": "assistant", "content": [{"type": "tool_use", "id": "1", "name": "bash", "input": {}}]}
            ],
            "tools": [
                {"name": "bash", "input_schema": {"type": "object"}},
                {"name": "mcp_fetch", "input_schema": {"type": "object"}},
                {"name": "Bash", "input_schema": {"type": "object"}},
                {"name": "abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijkl", "input_schema": {"type": "object"}}
            ]
        });
        let tool_names = shared::apply_oauth_request_profile(&mut body, "Caudra system", "2.1.248");
        assert!(
            body["system"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("x-anthropic-billing-header:")
        );
        assert_eq!(
            body["system"][1]["text"],
            "You are Claude Code, Anthropic's official CLI for Claude."
        );
        assert_eq!(body["messages"][0]["content"][0]["text"], "Caudra system");
        assert_eq!(body["tools"][0]["name"], "mcp_Bash");
        assert_eq!(body["tools"][1]["name"], "mcp_Mcp_fetch");
        assert_eq!(tool_names["mcp_Mcp_fetch"], "mcp_fetch");
        assert_ne!(body["tools"][2]["name"], body["tools"][0]["name"]);
        let long_wire_name = body["tools"][3]["name"].as_str().unwrap();
        assert!(long_wire_name.len() <= 64);
        assert_eq!(
            tool_names[long_wire_name],
            "abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijkl"
        );
        assert_eq!(body["messages"][1]["content"][0]["name"], "mcp_Bash");
    }

    /// Descriptions cross-reference siblings, and the system prompt names tools
    /// in no particular order, so both must follow the rename. The first tool
    /// names the last one to prove the map is complete before any rewriting.
    #[test]
    fn oauth_request_profile_rewrites_prose_to_wire_names() {
        const SYSTEM: &str = "Use `file_grep`, not `shell` with rg. A shell pipeline is fine.";
        let mut body = json!({
            "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}],
            "tools": [
                {
                    "name": "shell",
                    "description": "Prefer file_read over sed. Piping into rg is fine.",
                    "input_schema": {"type": "object"}
                },
                {"name": "file_grep", "input_schema": {"type": "object"}},
                {"name": "file_read", "input_schema": {"type": "object"}}
            ]
        });
        shared::apply_oauth_request_profile(&mut body, SYSTEM, "2.1.248");

        assert_eq!(
            body["tools"][0]["description"],
            "Prefer mcp_File_read over sed. Piping into rg is fine."
        );
        assert_eq!(
            body["messages"][0]["content"][0]["text"],
            "Use `mcp_File_grep`, not `mcp_Shell` with rg. A shell pipeline is fine."
        );
    }

    /// A tool with no description must not grow one.
    #[test]
    fn oauth_request_profile_leaves_a_missing_description_absent() {
        let mut body = json!({
            "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}],
            "tools": [{"name": "shell", "input_schema": {"type": "object"}}]
        });
        shared::apply_oauth_request_profile(&mut body, "", "2.1.248");
        assert!(body["tools"][0].get("description").is_none());
    }

    fn oauth_auth() -> ResolvedAuth {
        auth::build_oauth_resolved(&OAuthTokens {
            access: CREDENTIAL.into(),
            refresh: REFRESH_TOKEN.into(),
            expires: u64::MAX,
            refresh_expires: None,
            account_id: None,
        })
    }

    fn shell_tool() -> Value {
        json!([{"name": "shell", "input_schema": {"type": "object"}}])
    }

    /// A subscription speaks as Claude Code, which carries the system prompt
    /// in the first user turn and prefixes every tool name.
    #[test_case(
        resolve_auth_from_key(CREDENTIAL, None),
        AuthMode::ApiKey,
        "https://api.anthropic.com/v1/messages",
        "/system/0/text",
        "shell"
        ; "an_api_key_posts_the_plain_profile"
    )]
    #[test_case(
        oauth_auth(),
        AuthMode::ClaudeOauth,
        "https://api.anthropic.com/v1/messages?beta=true",
        "/messages/0/content/0/text",
        "mcp_Shell"
        ; "a_subscription_posts_the_claude_code_profile"
    )]
    fn wire_request_follows_the_auth_mode(
        resolved: ResolvedAuth,
        mode: AuthMode,
        url: &str,
        system_at: &str,
        tool_name: &str,
    ) {
        let provider = Anthropic::with_test_auth(resolved, mode);
        let model = Model::from_spec(LONG_CONTEXT_MODEL).unwrap();
        let wire = provider
            .wire_request(
                &model,
                &[Message::user(USER_TEXT.into())],
                SYSTEM_PROMPT,
                &shell_tool(),
                &RequestOptions::default(),
                None,
            )
            .unwrap();

        assert_eq!(wire.url, url);
        assert!(!wire.url.contains(CREDENTIAL), "{CREDENTIAL_IN_URL}");
        assert_eq!(wire.body["model"], WIRE_MODEL);
        assert_eq!(wire.body.pointer(system_at), Some(&json!(SYSTEM_PROMPT)));
        assert_eq!(wire.body["tools"][0]["name"], tool_name);
    }

    fn controlled(thinking: ThinkingConfig, output: OutputControls) -> RequestOptions {
        RequestOptions {
            thinking,
            output: Some(Arc::new(output)),
            ..RequestOptions::default()
        }
    }

    #[test_case(resolve_auth_from_key(CREDENTIAL, None), AuthMode::ApiKey ; "api_key")]
    #[test_case(oauth_auth(), AuthMode::ClaudeOauth ; "subscription")]
    fn a_schema_joins_the_effort_in_the_output_config(resolved: ResolvedAuth, mode: AuthMode) {
        let schema = json!({"type": "object"});
        let opts = controlled(
            ThinkingConfig::Effort("high".into()),
            OutputControls {
                schema: Some(schema.clone()),
                ..OutputControls::default()
            },
        );
        let provider = Anthropic::with_test_auth(resolved, mode);
        let model = Model::from_spec(LONG_CONTEXT_MODEL).unwrap();
        let wire = provider
            .wire_request(&model, &[], SYSTEM_PROMPT, &json!([]), &opts, None)
            .unwrap();

        assert_eq!(provider.refuses(&model, &opts), None);
        assert_eq!(
            wire.body["output_config"],
            json!({"effort": "high", "format": {"type": "json_schema", "schema": schema}})
        );
    }

    #[test_case(ThinkingConfig::Off, OutputControls { seed: Some(1), ..OutputControls::default() }, Some(NO_SEED) ; "seed")]
    #[test_case(ThinkingConfig::Budget(BUDGET_TOKENS), OutputControls { temperature: Some(0.into()), ..OutputControls::default() }, Some(TEMPERATURE_WHILE_THINKING) ; "temperature_while_thinking")]
    #[test_case(ThinkingConfig::Off, OutputControls { temperature: Some(0.into()), ..OutputControls::default() }, None ; "temperature_without_thinking")]
    fn refuses_what_the_messages_api_cannot_take(
        thinking: ThinkingConfig,
        output: OutputControls,
        reason: Option<&str>,
    ) {
        let provider =
            Anthropic::with_test_auth(resolve_auth_from_key(CREDENTIAL, None), AuthMode::ApiKey);
        let refused = provider.refuses(
            &Model::from_spec(OPTIONAL_THINKING_MODEL).unwrap(),
            &controlled(thinking, output),
        );

        assert_eq!(refused.is_some(), reason.is_some());
        assert!(
            refused
                .unwrap_or_default()
                .ends_with(reason.unwrap_or_default())
        );
    }

    fn warm_for(provider: &Anthropic, opts: &RequestOptions) -> Option<AnthropicWarm> {
        provider.prepare_warm(
            &Model::from_spec(LONG_CONTEXT_MODEL).unwrap(),
            &[Message::user(USER_TEXT.into())],
            SYSTEM_PROMPT,
            &shell_tool(),
            opts,
            None,
        )
    }

    /// Anything but `max_tokens` and the stream flag differing from the sent
    /// body would write a new cache entry instead of refreshing the old one.
    #[test_case(resolve_auth_from_key(CREDENTIAL, None), AuthMode::ApiKey ; "api_key")]
    #[test_case(oauth_auth(), AuthMode::ClaudeOauth ; "subscription")]
    fn a_warm_resends_the_turn_with_no_output(resolved: ResolvedAuth, mode: AuthMode) {
        let provider = Anthropic::with_test_auth(resolved, mode);
        let opts = RequestOptions::default();
        let wire = provider
            .wire_request(
                &Model::from_spec(LONG_CONTEXT_MODEL).unwrap(),
                &[Message::user(USER_TEXT.into())],
                SYSTEM_PROMPT,
                &shell_tool(),
                &opts,
                None,
            )
            .unwrap();

        let warm = warm_for(&provider, &opts).unwrap();

        let mut expected = wire.body;
        expected["max_tokens"] = json!(0);
        expected.as_object_mut().unwrap().remove("stream");
        assert_eq!(
            serde_json::from_slice::<Value>(&warm.body).unwrap(),
            expected,
            "{WARM_BODY_DRIFTED}"
        );
        assert_eq!(warm.url, wire.url, "{WARM_BODY_DRIFTED}");
        assert_eq!(warm.ttl(), Duration::from_secs(5 * 60));
    }

    #[test_case(
        resolve_auth_from_key(CREDENTIAL, Some(THIRD_PARTY_BASE_URL.into())),
        AuthMode::ApiKey
        ; "a_proxy_base_url"
    )]
    #[test_case(
        resolve_auth_from_key(CREDENTIAL, None),
        AuthMode::Injected
        ; "injected_auth"
    )]
    fn only_first_party_turns_warm(resolved: ResolvedAuth, mode: AuthMode) {
        let provider = Anthropic::with_test_auth(resolved, mode);
        assert!(
            warm_for(&provider, &RequestOptions::default()).is_none(),
            "{UNWARMABLE_WARMED}"
        );
    }

    #[test_case(json!({"thinking": {"type": THINKING_BUDGET, "budget_tokens": BUDGET_TOKENS}}) ; "budget_thinking")]
    #[test_case(json!({"output_config": {"format": {"type": "json_schema"}}}) ; "structured_output")]
    #[test_case(json!({"tool_choice": {"type": "tool", "name": "shell"}}) ; "a_named_tool")]
    #[test_case(json!({"tool_choice": {"type": "any"}}) ; "any_tool")]
    fn a_body_that_must_output_cannot_warm(body: Value) {
        assert!(!warmable_body(&body), "{UNWARMABLE_WARMED}");
    }

    /// A shadow episode trusts the cheap answer, so it must never disagree
    /// with the warm the same request would really build.
    #[test_case(LONG_CONTEXT_MODEL, ThinkingConfig::Off ; "no_thinking")]
    #[test_case(LONG_CONTEXT_MODEL, ThinkingConfig::Adaptive ; "adaptive")]
    #[test_case(BUDGET_MODEL, ThinkingConfig::Budget(BUDGET_TOKENS) ; "budget_thinking")]
    fn the_cheap_ttl_matches_the_built_warm(spec: &str, thinking: ThinkingConfig) {
        let provider =
            Anthropic::with_test_auth(resolve_auth_from_key(CREDENTIAL, None), AuthMode::ApiKey);
        let model = Model::from_spec(spec).unwrap();
        let opts = RequestOptions {
            thinking,
            ..RequestOptions::default()
        }
        .clamped(&model);
        let built = provider
            .prepare_warm(
                &model,
                &[Message::user(USER_TEXT.into())],
                SYSTEM_PROMPT,
                &shell_tool(),
                &opts,
                None,
            )
            .map(|warm| warm.ttl);

        assert_eq!(
            provider.cache_warm_ttl(&model, &opts, None),
            built,
            "{CHEAP_TTL_DISAGREES}"
        );
    }

    #[test]
    fn a_warm_reads_its_usage_from_the_reply() {
        let usage = shared::reply_usage(WARM_REPLY.as_bytes()).unwrap();
        assert_eq!(
            usage,
            TokenUsage {
                input: 3,
                output: 0,
                cache_creation: 0,
                cache_read: 150_000,
                reasoning: 0,
            }
        );
    }

    #[test]
    fn a_system_prefix_spends_no_cache_breakpoint() {
        let provider =
            Anthropic::with_test_auth(resolve_auth_from_key(CREDENTIAL, None), AuthMode::ApiKey)
                .with_system_prefix(Some(SYSTEM_PREFIX.into()));
        let model = Model::from_spec(LONG_CONTEXT_MODEL).unwrap();
        let messages = [
            Message::user(USER_TEXT.into()),
            message(Role::Assistant, vec![text_block("reply")]),
            Message::user(USER_TEXT.into()),
        ];
        let wire = provider
            .wire_request(
                &model,
                &messages,
                SYSTEM_PROMPT,
                &shell_tool(),
                &RequestOptions::default(),
                None,
            )
            .unwrap();

        assert_eq!(
            wire.body["system"],
            json!([
                {"type": "text", "text": SYSTEM_PREFIX},
                {"type": "text", "text": SYSTEM_PROMPT, "cache_control": {"type": "ephemeral"}},
            ])
        );
        let breakpoints = wire.body.to_string().matches(CACHE_CONTROL_KEY).count();
        assert!(breakpoints <= BREAKPOINT_BUDGET, "{OVER_BUDGET}");
    }

    /// A breakpoint caches everything ahead of it, so the tools and the
    /// conversation are reused only when the last of each carries one. The
    /// subscription profile rewrites both and must leave the marks in place.
    #[test_case(resolve_auth_from_key(CREDENTIAL, None), AuthMode::ApiKey ; "an_api_key")]
    #[test_case(oauth_auth(), AuthMode::ClaudeOauth ; "a_subscription")]
    fn breakpoints_mark_the_last_tool_and_the_last_block(resolved: ResolvedAuth, mode: AuthMode) {
        let provider = Anthropic::with_test_auth(resolved, mode);
        let tools = json!([
            {"name": "shell", "input_schema": {"type": "object"}},
            {"name": "file_read", "input_schema": {"type": "object"}},
        ]);
        let messages = [
            Message::user(USER_TEXT.into()),
            message(Role::Assistant, vec![text_block(REPLY_TEXT)]),
            message(
                Role::User,
                vec![text_block(USER_TEXT), text_block(FOLLOW_UP_TEXT)],
            ),
        ];

        let wire = provider
            .wire_request(
                &Model::from_spec(LONG_CONTEXT_MODEL).unwrap(),
                &messages,
                SYSTEM_PROMPT,
                &tools,
                &RequestOptions::default(),
                None,
            )
            .unwrap();

        let ephemeral = json!({"type": "ephemeral"});
        let marked = |pointer: &str| -> Vec<bool> {
            wire.body
                .pointer(pointer)
                .and_then(Value::as_array)
                .unwrap()
                .iter()
                .map(|item| item["cache_control"] == ephemeral)
                .collect()
        };
        assert_eq!(marked("/tools"), [false, true], "{BREAKPOINT_MISPLACED}");
        assert_eq!(
            marked("/messages/2/content"),
            [false, true],
            "{BREAKPOINT_MISPLACED}"
        );
    }

    #[test]
    fn oauth_request_uses_first_party_headers_once() {
        let provider = Anthropic::with_test_auth(oauth_auth(), AuthMode::ClaudeOauth);
        let request_auth = provider.current_auth();
        let request = provider
            .build_request_with_session(
                &request_auth,
                true,
                "POST",
                &api_url(&request_auth, OAUTH_MESSAGES_PATH),
                Some("session-id"),
            )
            .body(Vec::<u8>::new())
            .unwrap();
        assert_eq!(
            request.uri().to_string(),
            "https://api.anthropic.com/v1/messages?beta=true"
        );
        assert_eq!(
            request.headers().get("authorization").unwrap(),
            &format!("Bearer {CREDENTIAL}")
        );
        assert_eq!(request.headers().get("x-app").unwrap(), "cli");
        assert_eq!(
            request.headers().get("x-claude-code-session-id").unwrap(),
            "session-id"
        );
        assert_eq!(request.headers().get_all("user-agent").iter().count(), 1);
        assert!(request.headers().get("x-api-key").is_none());
    }

    #[test_case("Authorization", "Bearer token", None, true ; "bearer_default_url_eligible")]
    #[test_case("authorization", "bearer token", Some("https://api.anthropic.com/v1/messages"), true ; "bearer_anthropic_url_eligible")]
    #[test_case("authorization", "Bearer token", Some("https://api.anthropic.com"), true ; "bearer_anthropic_origin_eligible")]
    #[test_case("authorization", "Basic token", None, false ; "basic_auth_not_eligible")]
    #[test_case("x-api-key", "token", None, false ; "api_key_not_eligible")]
    #[test_case("Authorization", "Bearer token", Some("https://proxy.example.com/v1/messages"), false ; "foreign_base_url_not_eligible")]
    #[test_case("Authorization", "Bearer token", Some("https://api.anthropic.com.evil.example"), false ; "lookalike_host_not_eligible")]
    fn usage_eligibility(header: &str, value: &str, base_url: Option<&str>, expected: bool) {
        let auth = crate::providers::ResolvedAuth {
            base_url: base_url.map(String::from),
            headers: vec![(header.into(), value.into())],
        };
        assert_eq!(usage_eligible(&auth, None), expected);
    }

    #[test]
    fn with_auth_keeps_third_party_endpoint_ineligible() {
        let mut auth = crate::providers::ResolvedAuth::bearer("token");
        auth.base_url = Some(THIRD_PARTY_BASE_URL.into());
        let provider = Anthropic::with_auth(
            Arc::new(Mutex::new(auth)),
            crate::providers::Timeouts::default(),
        );
        assert!(provider.resolved_base_url.is_none());
        assert!(!usage_eligible(
            &provider.current_auth(),
            provider.resolved_base_url.as_deref()
        ));
    }

    #[test]
    fn usage_eligible_when_url_matches_configured_override() {
        let auth = crate::providers::ResolvedAuth {
            base_url: Some(THIRD_PARTY_BASE_URL.into()),
            headers: vec![("Authorization".into(), "Bearer token".into())],
        };
        assert!(usage_eligible(&auth, Some(THIRD_PARTY_BASE_URL)));
        assert!(!usage_eligible(
            &auth,
            Some("https://other-proxy.example.com")
        ));
    }

    #[test_case("https://api.anthropic.com/v1/messages", "https://api.anthropic.com" ; "strips_messages_path")]
    #[test_case("https://proxy.example.com/v1/messages/", "https://proxy.example.com" ; "strips_messages_path_with_trailing_slash")]
    #[test_case("https://api.anthropic.com", "https://api.anthropic.com" ; "origin_unchanged")]
    #[test_case("http://localhost:8080/", "http://localhost:8080" ; "trims_trailing_slash")]
    #[test_case("https://api.anthropic.com/v1/messages?beta=true", "https://api.anthropic.com" ; "strips_query_string")]
    fn origin_normalizes(input: &str, expected: &str) {
        assert_eq!(origin(input), expected);
    }

    fn mock_response(data: &'static [u8]) -> Response {
        let body = Body::from_bytes(data);
        http::Response::builder().status(200).body(body).unwrap()
    }

    #[test]
    fn parse_sse_text_and_usage() {
        smol::block_on(async {
            let sse_data = b"\
event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":42,\"cache_creation_input_tokens\":5,\"cache_read_input_tokens\":8}}}\n\
\n\
event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\
\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\
\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\" world\"}}\n\
\n\
event: content_block_stop\n\
data: {\"type\":\"content_block_stop\"}\n\
\n\
event: message_delta\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":10}}\n\
\n\
event: message_stop\n\
data: {\"type\":\"message_stop\"}\n";

            let (tx, rx) = flume::unbounded();
            let resp = parse_sse(mock_response(sse_data), &tx, TEST_STREAM_TIMEOUT)
                .await
                .unwrap();

            assert_eq!(
                resp.usage,
                TokenUsage {
                    input: 42,
                    output: 10,
                    cache_creation: 5,
                    cache_read: 8,
                    reasoning: 0,
                }
            );
            assert!(
                matches!(&resp.message.content[0], ContentBlock::Text { text } if text == "Hello world")
            );
            assert_eq!(resp.stop_reason, Some(StopReason::EndTurn));

            let mut deltas = Vec::new();
            while let Ok(e) = rx.try_recv() {
                if let ProviderEvent::TextDelta { text: t } = e {
                    deltas.push(t);
                }
            }
            assert_eq!(deltas, vec!["Hello", " world"]);
        })
    }

    #[test]
    fn parse_sse_no_space_after_colon() {
        smol::block_on(async {
            let sse_data = b"\
event:message_start\n\
data:{\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":7}}}\n\
\n\
event:content_block_start\n\
data:{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\
\n\
event:content_block_delta\n\
data:{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"OK\"}}\n\
\n\
event:message_delta\n\
data:{\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\
\n\
event:message_stop\n\
data:{\"type\":\"message_stop\"}\n";

            let (tx, _rx) = flume::unbounded();
            let resp = parse_sse(mock_response(sse_data), &tx, TEST_STREAM_TIMEOUT)
                .await
                .unwrap();

            assert!(
                matches!(&resp.message.content[0], ContentBlock::Text { text } if text == "OK")
            );
            assert_eq!(resp.stop_reason, Some(StopReason::EndTurn));
            assert_eq!(resp.usage.input, 7);
            assert_eq!(resp.usage.output, 1);
        })
    }

    #[test]
    fn parse_sse_tool_use() {
        smol::block_on(async {
            let sse_data = "\
event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10}}}\n\
\n\
event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"tu_1\",\"name\":\"bash\"}}\n\
\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"command\\\":\"}}\n\
\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\" \\\"echo hi\\\"}\"}}\n\
\n\
event: content_block_stop\n\
data: {\"type\":\"content_block_stop\"}\n\
\n\
event: message_delta\n\
data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":5}}\n";

            let (tx, rx) = flume::unbounded();
            let resp = parse_sse(mock_response(sse_data.as_bytes()), &tx, TEST_STREAM_TIMEOUT)
                .await
                .unwrap();

            let tools: Vec<_> = resp.message.tool_uses().collect();
            assert_eq!(tools.len(), 1);
            assert_eq!(tools[0].0, "tu_1");
            assert_eq!(tools[0].1, "bash");

            let events: Vec<_> = rx.drain().collect();
            let starts: Vec<_> = events
                .iter()
                .filter_map(|e| match e {
                    ProviderEvent::ToolUseStart { id, name, .. } => {
                        Some((id.clone(), name.clone()))
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(starts, vec![("tu_1".to_string(), "bash".to_string())]);

            let fragments: Vec<_> = events
                .iter()
                .filter_map(|e| match e {
                    ProviderEvent::ToolInputDelta { id, delta } => {
                        Some((id.clone(), delta.clone()))
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(
                fragments,
                vec![
                    ("tu_1".to_string(), r#"{"command":"#.to_string()),
                    ("tu_1".to_string(), r#" "echo hi"}"#.to_string()),
                ]
            );
        })
    }

    #[test]
    fn parse_oauth_sse_restores_tool_name() {
        smol::block_on(async {
            let sse_data = b"event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"tu_1\",\"name\":\"mcp_Bash\"}}\n\
\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{}\"}}\n\
\n\
event: content_block_stop\n\
data: {\"type\":\"content_block_stop\"}\n";
            let (tx, rx) = flume::unbounded();
            let tool_names = HashMap::from([("mcp_Bash".into(), "bash".into())]);
            let response = parse_sse_inner(
                mock_response(sse_data),
                &tx,
                TEST_STREAM_TIMEOUT,
                Some(&tool_names),
            )
            .await
            .unwrap();
            assert_eq!(response.message.tool_uses().next().unwrap().1, "bash");
            assert_eq!(
                response.tool_name_aliases.as_ref().unwrap()["mcp_Bash"],
                "bash"
            );
            assert!(matches!(
                rx.recv().unwrap(),
                ProviderEvent::ToolUseStart { name, .. } if name == "bash"
            ));
        });
    }

    fn text_block(text: &str) -> ContentBlock {
        ContentBlock::Text { text: text.into() }
    }

    fn thinking_block(thinking: &str) -> ContentBlock {
        ContentBlock::thinking(thinking.into(), None)
    }

    fn output_ref() -> ToolOutputRef {
        ToolOutputRef {
            id: SessionId::generate().legacy_base58().parse().unwrap(),
            byte_count: STORED_OUTPUT.len(),
            line_count: STORED_OUTPUT.lines().count(),
        }
    }

    fn message(role: Role, content: Vec<ContentBlock>) -> Message {
        Message {
            role,
            content,
            ..Default::default()
        }
    }

    /// `expected` names the (message, block) pairs that should carry a breakpoint.
    #[test_case(vec![Message::user("only".into())], &[(0, 0)] ; "single_message")]
    #[test_case(
        vec![
            Message::user("first".into()),
            message(Role::Assistant, vec![text_block("reply")]),
            message(Role::User, vec![
                ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: "ok".into(),
                    is_error: false,
                    output_ref: None,
                },
                text_block("second"),
            ]),
        ],
        &[(1, 0), (2, 1)]
        ; "last_two_messages_only"
    )]
    #[test_case(
        vec![
            message(Role::Assistant, vec![
                thinking_block("hmm"),
                text_block("reply"),
                thinking_block("more"),
            ]),
            message(Role::Assistant, vec![thinking_block("stalled")]),
        ],
        &[(0, 1)]
        ; "skips_thinking_blocks"
    )]
    fn cache_control_placement(messages: Vec<Message>, expected: &[(usize, usize)]) {
        let json: Value = serde_json::to_value(build_wire_messages(&messages)).unwrap();

        let marked: Vec<(usize, usize)> = json
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .flat_map(|(msg_idx, msg)| {
                msg["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .enumerate()
                    .filter(|(_, block)| block["cache_control"] == json!({"type": "ephemeral"}))
                    .map(move |(block_idx, _)| (msg_idx, block_idx))
            })
            .collect();
        assert_eq!(marked, expected);
    }

    #[test]
    fn blank_text_blocks_never_reach_the_wire() {
        let messages = vec![
            message(Role::Assistant, vec![text_block(" \n"), text_block("kept")]),
            message(Role::Assistant, vec![text_block("   ")]),
        ];
        let json: Value = serde_json::to_value(build_wire_messages(&messages)).unwrap();

        assert_eq!(json[0]["content"].as_array().unwrap().len(), 1);
        assert_eq!(json[0]["content"][0]["text"], "kept");
        assert_eq!(json[1]["content"].as_array().unwrap().len(), 1);
        assert_eq!(json[1]["content"][0]["text"], EMPTY_RESPONSE_MARKER);
    }

    #[test]
    fn tool_result_with_trailing_image_serializes_valid_wire_blocks() {
        let messages = vec![Message {
            role: Role::User,
            content: vec![
                ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: "[image: pic.png 1KB]".into(),
                    is_error: false,
                    output_ref: Some(output_ref()),
                },
                ContentBlock::Image {
                    source: crate::ImageSource::new(
                        crate::ImageMediaType::Png,
                        std::sync::Arc::from("aGVsbG8="),
                    ),
                },
            ],
            ..Default::default()
        }];
        let wire = build_wire_messages(&messages);
        let json: Value = serde_json::to_value(&wire).unwrap();

        assert_eq!(
            json[0]["content"][0],
            json!({
                "type": "tool_result",
                "tool_use_id": "t1",
                "content": "[image: pic.png 1KB]",
            })
        );
        assert!(json[0]["content"][0].get("output_ref").is_none());
        assert_eq!(
            json[0]["content"][1],
            json!({
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": "image/png",
                    "data": "aGVsbG8=",
                },
                "cache_control": {"type": "ephemeral"},
            })
        );
    }

    #[test]
    fn apply_fast_mode_sets_speed_on_capable_model() {
        let model = Model::from_spec("anthropic/claude-opus-4-8").unwrap();
        let mut body = json!({});
        let header = apply_fast_mode(
            &mut body,
            &model,
            &RequestOptions {
                fast: true,
                ..Default::default()
            },
        );
        assert!(header);
        assert_eq!(body["speed"], json!("fast"));
    }

    const RATES_SURVIVE: &str = "a subscription still prices its tokens; only the payer changes, so zeroing the \
         rates would lose the figure instead of labelling it";

    /// Pricing was once zeroed under OAuth, which is why a Claude subscription
    /// reported no cost at all. The payer is the routed provider account's to set.
    #[test_case(AuthMode::ClaudeOauth ; "a_subscription")]
    #[test_case(AuthMode::Injected ; "an_api_key")]
    fn adjusting_leaves_the_payer_and_the_rates_alone(mode: AuthMode) {
        let provider = Anthropic::with_auth(
            Arc::new(Mutex::new(ResolvedAuth::bearer("test-key"))),
            crate::providers::Timeouts::default(),
        );
        let mut model = Model::from_spec("anthropic/claude-opus-4-8").unwrap();
        let baseline = model.pricing.clone();

        provider.auth_state.lock().unwrap().mode = mode;
        provider.adjust_model(&mut model);

        assert_eq!(model.billing, Billing::default());
        assert_eq!(model.pricing.input, baseline.input, "{RATES_SURVIVE}");
        assert_eq!(model.pricing.output, baseline.output, "{RATES_SURVIVE}");
        assert_eq!(
            model.pricing.cache_write, baseline.cache_write,
            "{RATES_SURVIVE}"
        );
        assert_eq!(
            model.pricing.cache_read, baseline.cache_read,
            "{RATES_SURVIVE}"
        );
    }

    /// Anthropic's own API reads PDFs under either sign-in. An injected
    /// endpoint only speaks the protocol, so there its config decides.
    #[test_case(AuthMode::ApiKey, true ; "an_api_key")]
    #[test_case(AuthMode::ClaudeOauth, true ; "a_subscription")]
    #[test_case(AuthMode::Injected, false ; "an_injected_endpoint")]
    fn the_first_party_api_reads_pdfs(mode: AuthMode, expected: bool) {
        let provider = Anthropic::with_auth(
            Arc::new(Mutex::new(ResolvedAuth::bearer(CREDENTIAL))),
            crate::providers::Timeouts::default(),
        );
        let mut model = Model::from_spec(LONG_CONTEXT_MODEL).unwrap();

        provider.auth_state.lock().unwrap().mode = mode;
        provider.adjust_model(&mut model);

        assert_eq!(model.supports_pdf, expected);
    }

    #[test]
    fn replacement_auth_remains_visible_to_all_waiters() {
        let provider = Anthropic::with_auth(
            Arc::new(Mutex::new(ResolvedAuth::bearer("rejected"))),
            crate::providers::Timeouts::default(),
        );
        provider.mark_auth_rejected(Some("rejected".into()));
        assert!(!provider.auth_replacement_available(&provider.auth_snapshot()));

        provider.install_resolved_auth(AuthSnapshot {
            resolved: ResolvedAuth::bearer("replacement"),
            mode: AuthMode::Injected,
            oauth_tokens: None,
        });
        assert!(provider.auth_replacement_available(&provider.auth_snapshot()));
    }

    #[test]
    fn apply_fast_mode_ignores_stale_flag_on_ineligible_model() {
        // Sonnet is not fast-capable, so opts.fast=true must still skip `speed`.
        let model = Model::from_spec("anthropic/claude-sonnet-4-5").unwrap();
        let mut body = json!({});
        let header = apply_fast_mode(
            &mut body,
            &model,
            &RequestOptions {
                fast: true,
                ..Default::default()
            },
        );
        assert!(!header);
        assert!(body.get("speed").is_none());
    }

    #[test]
    fn apply_fast_mode_off_when_not_requested() {
        let model = Model::from_spec("anthropic/claude-opus-4-8").unwrap();
        let mut body = json!({});
        let header = apply_fast_mode(&mut body, &model, &RequestOptions::default());
        assert!(!header);
        assert!(body.get("speed").is_none());
    }

    /// `between_tools`, `disabled` and budgets take no binding, and a binding
    /// without its beta header is a 400.
    #[test_case(resolve_auth_from_key(CREDENTIAL, None), AuthMode::ApiKey, "anthropic/claude-sonnet-5-5", ThinkingConfig::Adaptive, true ; "adaptive_sonnet_5_5_binds")]
    #[test_case(oauth_auth(), AuthMode::ClaudeOauth, "anthropic/claude-opus-5-5", ThinkingConfig::Adaptive, true ; "adaptive_opus_5_5_binds_on_a_subscription")]
    #[test_case(resolve_auth_from_key(CREDENTIAL, None), AuthMode::ApiKey, "anthropic/claude-sonnet-5-5", ThinkingConfig::Off, false ; "between_tools_takes_no_binding")]
    #[test_case(resolve_auth_from_key(CREDENTIAL, None), AuthMode::ApiKey, "anthropic/claude-sonnet-4-5", ThinkingConfig::Budget(BUDGET_TOKENS), false ; "a_budget_takes_no_binding")]
    #[test_case(resolve_auth_from_key(CREDENTIAL, None), AuthMode::ApiKey, "anthropic/claude-haiku-5-5", ThinkingConfig::Adaptive, true ; "adaptive_haiku_5_5_binds")]
    #[test_case(resolve_auth_from_key(CREDENTIAL, None), AuthMode::ApiKey, "anthropic/claude-haiku-5-5", ThinkingConfig::Off, false ; "disabled_takes_no_binding")]
    fn only_adaptive_thinking_binds_its_blocks(
        resolved: ResolvedAuth,
        mode: AuthMode,
        spec: &str,
        thinking: ThinkingConfig,
        bound: bool,
    ) {
        let provider = Anthropic::with_test_auth(resolved, mode);
        let request = provider.prepare(
            &provider.auth_snapshot(),
            &Model::from_spec(spec).unwrap(),
            &[Message::user(USER_TEXT.into())],
            SYSTEM_PROMPT,
            &shell_tool(),
            &RequestOptions {
                thinking,
                ..Default::default()
            },
        );

        let thinking_body = request.wire.body.get("thinking").unwrap();
        let binding = json!({"prefix_mismatch_behavior": DROP_BLOCK});
        assert_eq!(
            thinking_body.get("block_binding"),
            bound.then_some(&binding)
        );
        assert_eq!(request.betas.contains(&BLOCK_BINDING_BETA), bound);
    }

    #[test]
    fn long_context_spec_resolves_to_1m_window() {
        let model = Model::from_spec("anthropic/claude-opus-4-8-1m").unwrap();
        assert_eq!(model.id, "claude-opus-4-8-1m");
        assert_eq!(model.context_window, shared::LONG_CONTEXT_WINDOW);
        assert!(model.id.ends_with(shared::LONG_CONTEXT_SUFFIX));
        // The API has never heard of `-1m`, so strip it before sending.
        assert_eq!(shared::strip_long_context(&model.id), "claude-opus-4-8");
    }

    #[test]
    fn list_models_adds_1m_variant_from_max_input_tokens() {
        // The real /v1/models payload hides the 1M window in `max_input_tokens`.
        let page: ModelsPage = serde_json::from_str(
            r#"{
                "data": [
                    {"id": "claude-opus-4-8", "max_input_tokens": 1000000},
                    {"id": "claude-opus-4-5-20251101", "max_input_tokens": 200000}
                ],
                "has_more": false,
                "last_id": null
            }"#,
        )
        .unwrap();

        let mut models = Vec::new();
        for m in page.data {
            if m.max_input_tokens >= shared::LONG_CONTEXT_WINDOW {
                models.push(format!("{}{}", m.id, shared::LONG_CONTEXT_SUFFIX));
            }
            models.push(m.id);
        }
        models.sort();

        assert_eq!(
            models,
            vec![
                "claude-opus-4-5-20251101".to_string(),
                "claude-opus-4-8".to_string(),
                "claude-opus-4-8-1m".to_string(),
            ]
        );
    }

    #[test]
    fn parse_sse_overloaded_error() {
        smol::block_on(async {
            let input = b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n";
            let (tx, _rx) = flume::unbounded();
            let err = parse_sse(mock_response(input), &tx, TEST_STREAM_TIMEOUT)
                .await
                .unwrap_err();
            match err {
                AgentError::Api {
                    status, message, ..
                } => {
                    assert_eq!(status, 529);
                    assert_eq!(message, "Overloaded");
                }
                other => panic!("expected Api error, got: {other:?}"),
            }
        })
    }

    #[test]
    fn parse_sse_unparseable_error() {
        smol::block_on(async {
            let input = b"event: error\ndata: not-json\n";
            let (tx, _rx) = flume::unbounded();
            let err = parse_sse(mock_response(input), &tx, TEST_STREAM_TIMEOUT)
                .await
                .unwrap_err();
            match err {
                AgentError::Api {
                    status, message, ..
                } => {
                    assert_eq!(status, 400);
                    assert_eq!(message, "not-json");
                }
                other => panic!("expected Api error, got: {other:?}"),
            }
        })
    }

    #[test]
    fn parse_sse_unparseable_tool_json_is_wrapped_rather_than_emptied() {
        smol::block_on(async {
            let sse_data = "\
event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1}}}\n\
\n\
event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"tu_2\",\"name\":\"read\"}}\n\
\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{broken\"}}\n\
\n\
event: content_block_stop\n\
data: {\"type\":\"content_block_stop\"}\n\
\n\
event: message_delta\n\
data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":1}}\n";

            let (tx, _rx) = flume::unbounded();
            let resp = parse_sse(mock_response(sse_data.as_bytes()), &tx, TEST_STREAM_TIMEOUT)
                .await
                .unwrap();

            let tools: Vec<_> = resp.message.tool_uses().collect();
            assert_eq!(tools.len(), 1);
            assert_eq!(tools[0].1, "read");
            assert_eq!(
                tools[0].2[INVALID_TOOL_JSON_KEY],
                json!("{broken"),
                "{RAW_TEXT_LOST}"
            );
        })
    }

    #[test_case("claude-opus-5-6", None, true ; "opus")]
    #[test_case("claude-sonnet-5-6", None, true ; "sonnet")]
    #[test_case("claude-sonnet-5-5", None, false ; "older_summaries")]
    #[test_case("claude-opus-5-6", Some(THIRD_PARTY_BASE_URL.into()), false ; "third_party")]
    fn thinking_estimates_keep_summaries(id: &str, base_url: Option<String>, estimates: bool) {
        let provider = Anthropic::with_test_auth(
            resolve_auth_from_key(CREDENTIAL, base_url),
            AuthMode::ApiKey,
        );
        let mut model = Model::from_spec(LONG_CONTEXT_MODEL).unwrap();
        model.id = id.into();
        let request = provider.prepare(
            &provider.auth_snapshot(),
            &model,
            &[],
            SYSTEM_PROMPT,
            &shell_tool(),
            &RequestOptions {
                thinking: ThinkingConfig::Adaptive,
                ..Default::default()
            },
        );
        assert_eq!(request.wire.body["thinking"]["display"], "summarized");
        assert_eq!(request.betas.contains(&THINKING_TOKEN_BETA), estimates);
    }

    #[test]
    fn thinking_estimates_accumulate_per_block_without_changing_usage() {
        smol::block_on(async {
            let sse = br#"event: content_block_start
data: {"index":0,"content_block":{"type":"redacted_thinking","data":"opaque"}}

event: content_block_delta
data: {"index":0,"delta":{"type":"thinking_delta","estimated_tokens":12}}

event: content_block_stop
data: {"index":0}

event: content_block_start
data: {"index":1,"content_block":{"type":"thinking"}}

event: content_block_delta
data: {"index":1,"delta":{"type":"thinking_delta","thinking":"","estimated_tokens":150}}

event: content_block_delta
data: {"index":1,"delta":{"type":"thinking_delta","thinking":"","estimated_tokens":null}}

event: content_block_delta
data: {"index":1,"delta":{"type":"thinking_delta","thinking":"","estimated_tokens":0}}

event: content_block_delta
data: {"index":1,"delta":{"type":"thinking_delta","thinking":"summary","estimated_tokens":1200}}

event: content_block_stop
data: {"index":1}

event: message_delta
data: {"delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":43}}

event: message_stop
data: {}

"#;
            let (tx, rx) = flume::unbounded();
            let response = parse_sse(mock_response(sse), &tx, TEST_STREAM_TIMEOUT)
                .await
                .unwrap();
            assert_eq!(response.usage.output, 43);
            assert!(matches!(rx.drain().collect::<Vec<_>>().as_slice(), [
                ProviderEvent::ThinkingProgress { estimated_tokens: None },
                ProviderEvent::ThinkingProgress { estimated_tokens: Some(12) },
                ProviderEvent::ThinkingBoundary,
                ProviderEvent::ThinkingProgress { estimated_tokens: None },
                ProviderEvent::ThinkingProgress { estimated_tokens: Some(150) },
                ProviderEvent::ThinkingProgress { estimated_tokens: Some(1350) },
                ProviderEvent::ThinkingDelta { text },
                ProviderEvent::ThinkingBoundary,
            ] if text == "summary"));
        });
    }

    #[test]
    fn parse_sse_thinking_blocks() {
        smol::block_on(async {
            let sse_data = b"\
event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5}}}\n\
\n\
event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\
\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Let me\"}}\n\
\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\" think\"}}\n\
\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig123\"}}\n\
\n\
event: content_block_stop\n\
data: {\"type\":\"content_block_stop\"}\n\
\n\
event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\
\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\
\n\
event: content_block_stop\n\
data: {\"type\":\"content_block_stop\"}\n\
\n\
event: message_delta\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n";

            let (tx, rx) = flume::unbounded();
            let resp = parse_sse(mock_response(sse_data), &tx, TEST_STREAM_TIMEOUT)
                .await
                .unwrap();

            assert!(
                matches!(&resp.message.content[0], ContentBlock::Thinking { thinking, signature, .. }
                    if thinking == "Let me think" && *signature == Some("sig123".to_string()))
            );
            assert!(
                matches!(&resp.message.content[1], ContentBlock::Text { text } if text == "Hello")
            );

            let thinking_deltas: Vec<_> = rx
                .drain()
                .filter_map(|e| match e {
                    ProviderEvent::ThinkingDelta { text } => Some(text),
                    _ => None,
                })
                .collect();
            assert_eq!(thinking_deltas, vec!["Let me", " think"]);
        })
    }

    #[test]
    fn parse_sse_redacted_thinking() {
        smol::block_on(async {
            let sse_data = b"\
event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5}}}\n\
\n\
event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"redacted_thinking\",\"data\":\"opaque_data\"}}\n\
\n\
event: content_block_stop\n\
data: {\"type\":\"content_block_stop\"}\n\
\n\
event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\
\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\
\n\
event: content_block_stop\n\
data: {\"type\":\"content_block_stop\"}\n\
\n\
event: message_delta\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n";

            let (tx, _rx) = flume::unbounded();
            let resp = parse_sse(mock_response(sse_data), &tx, TEST_STREAM_TIMEOUT)
                .await
                .unwrap();

            assert!(
                matches!(&resp.message.content[0], ContentBlock::RedactedThinking { data } if data == "opaque_data")
            );
            assert!(
                matches!(&resp.message.content[1], ContentBlock::Text { text } if text == "Hi")
            );
        })
    }
}
