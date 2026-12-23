//! `manage/logins`: provider logins run on the node from a browser, with no
//! terminal. `GET manage/logins/choices` lists every provider a login may
//! sign in to, `POST manage/logins` begins one and answers its challenge,
//! `POST manage/logins/{id}/finish` takes the pasted redirect or the API key,
//! `GET manage/logins/{id}` says where it stands, and `DELETE` cancels it.
//! A device code login waits for the provider in the background from the
//! moment it begins. Each login answers only whoever began it, and the node
//! saves the credential it brings back as one more stored provider account, or as
//! the one the login names, while the hub that asked still manages the node. Ended and abandoned logins
//! are swept, so a login's secrets never outlive it for long.

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use caudra_config::providers::{ProviderDef, ProvidersConfig, all_builtins};
use caudra_link::Acting;
use caudra_link::identity::random_id;
use caudra_providers::AgentError;
use caudra_providers::catalog_providers;
use caudra_providers::copilot_auth::{CopilotAccount, EnterpriseHost};
use caudra_providers::provider::{ProviderKind, credential_spec};
use caudra_providers::provider_accounts::login_flow::{
    Challenge, FinishedLogin, LoginError, LoginErrorKind, LoginInput, LoginOptions, LoginRequest,
    LoginState, PendingLogin, Subscription, XaiMethod, begin,
};
use caudra_providers::provider_accounts::{
    LoginCredential, RenewLoginError, renew_login, save_login,
};
use caudra_storage::StateDir;
use caudra_storage::provider_accounts::{
    ProviderAccountId, ProviderAccountName, load_provider_account,
};
use http::StatusCode;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;
use tokio::task;
use tokio::time::{self, Instant};

use super::settings::INVALID_BODY_KIND;
use super::{ManageGuard, ManageRefusal};
use crate::auth::Principal;
use crate::node::NodeState;
use crate::precondition::refused;

pub(crate) const LOGINS_PATH: &str = "/manage/logins";
pub(crate) const LOGIN_PATH: &str = "/manage/logins/{id}";
pub(crate) const LOGIN_FINISH_PATH: &str = "/manage/logins/{id}/finish";
pub(crate) const LOGIN_CHOICES_PATH: &str = "/manage/logins/choices";
/// The operations [`super::Capabilities`] lists for these routes.
pub(super) const CHOICES_OPERATION: &str = "logins.choices";
pub(super) const BEGIN_OPERATION: &str = "logins.begin";
pub(super) const READ_OPERATION: &str = "logins.read";
pub(super) const FINISH_OPERATION: &str = "logins.finish";
pub(super) const CANCEL_OPERATION: &str = "logins.cancel";
/// The most logins one node holds at once, ended ones included until swept.
const MAX_LOGINS: usize = 8;
/// How long an ended login still answers its owner, which reads how it ended.
const KEEP_ENDED: Duration = Duration::from_secs(5 * 60);
/// Longer than any provider's login lasts: a login still held past it was
/// abandoned, and is cancelled and swept.
const MAX_LOGIN_AGE: Duration = Duration::from_secs(30 * 60);
/// How often held logins are swept, with or without requests.
const SWEEP_EVERY: Duration = Duration::from_secs(30);
const ANTHROPIC: &str = "anthropic";
const OPENAI: &str = "openai";
const XAI: &str = "xai";
const COPILOT: &str = "copilot";
const COPILOT_ENTERPRISE: &str = "copilot-enterprise";
/// The providers a subscription login signs in to, as the choices list them
/// first, with every way each offers.
const SUBSCRIPTION_LOGINS: [(&str, &[Method]); 5] = [
    (ANTHROPIC, &[Method::Subscription, Method::ApiKey]),
    (OPENAI, &[Method::Subscription, Method::ApiKey]),
    (XAI, &[Method::Device, Method::Browser, Method::ApiKey]),
    (COPILOT, &[Method::Subscription]),
    (COPILOT_ENTERPRISE, &[Method::Subscription]),
];
const NO_LOGIN: &str = "No login with this id is waiting here";
const NO_LOGIN_KIND: &str = "unknown_login";
const TOO_MANY: &str = "Too many logins are open on this node. Finish or cancel one first";
const TOO_MANY_KIND: &str = "too_many_logins";
const UNSUPPORTED: &str = "This provider has no login of that kind";
const UNSUPPORTED_KIND: &str = "unsupported_login";
const NOTICE_REQUIRED: &str = "Read the provider's notice and accept it to begin this login";
const NOTICE_REQUIRED_KIND: &str = "notice_required";
const NO_HOST: &str = "A GitHub Enterprise login needs the enterprise host name";
const INVALID_BEGIN: &str = "Send {\"provider\": ..., \"method\": \"subscription\" | \"device\" | \"browser\" | \"api_key\"}";
const INVALID_FINISH: &str = "Send {\"pasted\": ...} or {\"api_key\": ...}";
const NOT_SAVED: &str = "The node could not save the provider account the login signed in to";
const NOT_SAVED_KIND: &str = "save_failed";
const NOT_READ: &str = "The node could not read the provider account to sign in to again";
const NOT_READ_KIND: &str = "read_failed";
const ACCOUNT_GONE: &str =
    "This machine no longer stores the account. It may have been renamed or removed";
const ACCOUNT_GONE_KIND: &str = "account_gone";
const OTHER_ACCOUNT: &str = "You signed in as a different account, so nothing was saved. Start again and sign in as the one you chose";
const OTHER_ACCOUNT_KIND: &str = "other_account";
const LOGIN_PANICKED: &str = "a login did not finish";

/// Who began a login: the hub across a link and whom it acted for, or the
/// command line or device on the hub's own node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Owner {
    hub: Option<String>,
    acting: Option<Acting>,
}

impl Owner {
    pub(super) fn of(principal: &Principal) -> Self {
        Self {
            hub: match principal {
                Principal::Hub(caller) => Some(caller.hub.clone()),
                Principal::Cli | Principal::Device(_) => None,
            },
            acting: principal.acting(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Method {
    Subscription,
    Device,
    Browser,
    ApiKey,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Begin {
    provider: String,
    method: Method,
    #[serde(default)]
    notice_accepted: bool,
    /// The GitHub Enterprise host a `copilot-enterprise` login signs in at.
    #[serde(default)]
    host: Option<String>,
    /// The stored provider account to sign in to again, which the login
    /// replaces instead of adding one.
    #[serde(default)]
    provider_account: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum Finish {
    Pasted(String),
    ApiKey(String),
}

/// Where a provider a login may sign in to comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ChoiceSource {
    BuiltIn,
    Custom,
    Catalog,
}

/// A provider a login may sign in to, and the ways it offers.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct LoginChoice {
    provider: String,
    name: String,
    source: ChoiceSource,
    methods: Vec<Method>,
    /// The provider runs without a key, so a key login is optional.
    key_optional: bool,
    /// A login names the GitHub Enterprise host it signs in at.
    needs_host: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct LoginChoices {
    providers: Vec<LoginChoice>,
}

impl LoginChoices {
    fn offers(&self, provider: &str, method: Method) -> bool {
        self.providers
            .iter()
            .any(|choice| choice.provider == provider && choice.methods.contains(&method))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Pending,
    InProgress,
    Done,
    Cancelled,
    Expired,
    Failed,
}

impl From<LoginState> for Phase {
    fn from(state: LoginState) -> Self {
        match state {
            LoginState::Pending => Self::Pending,
            LoginState::InProgress => Self::InProgress,
            LoginState::Done => Self::Done,
            LoginState::Cancelled => Self::Cancelled,
            LoginState::Expired => Self::Expired,
            LoginState::Failed => Self::Failed,
        }
    }
}

impl Phase {
    fn ended(self) -> bool {
        !matches!(self, Self::Pending | Self::InProgress)
    }
}

/// What the user has to do, as a page shows it. No `Debug`, as a log line
/// would print one: it holds the user code and the authorize URL.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ChallengeView {
    DeviceCode {
        verification_uri: String,
        user_code: String,
        expires_at: Option<Timestamp>,
    },
    Paste {
        authorize_url: String,
        expires_at: Option<Timestamp>,
    },
    ApiKey {
        env_hint: String,
        expires_at: Option<Timestamp>,
    },
}

impl From<&Challenge> for ChallengeView {
    fn from(challenge: &Challenge) -> Self {
        match challenge {
            Challenge::DeviceCode {
                verification_uri,
                user_code,
                expires_at,
                ..
            } => Self::DeviceCode {
                verification_uri: verification_uri.clone(),
                user_code: user_code.clone(),
                expires_at: timestamp(*expires_at),
            },
            Challenge::Paste {
                authorize_url,
                expires_at,
                ..
            } => Self::Paste {
                authorize_url: authorize_url.clone(),
                expires_at: timestamp(*expires_at),
            },
            Challenge::ApiKey {
                env_hint,
                expires_at,
            } => Self::ApiKey {
                env_hint: env_hint.clone(),
                expires_at: timestamp(*expires_at),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Problem {
    pub kind: String,
    pub error: String,
}

impl From<&LoginError> for Problem {
    fn from(error: &LoginError) -> Self {
        Self {
            kind: serde_json::to_value(error.kind())
                .ok()
                .and_then(|kind| kind.as_str().map(str::to_owned))
                .unwrap_or_default(),
            error: error.to_string(),
        }
    }
}

impl Problem {
    fn new(kind: &str, error: &str) -> Self {
        Self {
            kind: kind.to_owned(),
            error: error.to_owned(),
        }
    }
}

/// A login, as its owner reads it. Never the credential it brought back.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct LoginView {
    pub id: String,
    pub provider: String,
    pub state: Phase,
    pub challenge: ChallengeView,
    /// The provider account the login was saved as, once it is done.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_account: Option<String>,
    /// Why the last answer did not complete it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<Problem>,
}

/// How a login's last attempt went.
#[derive(Clone, Default)]
struct Outcome {
    provider_account: Option<String>,
    problem: Option<Problem>,
    /// The login could not be saved, so it ended failed whatever the
    /// provider said.
    unsaved: bool,
}

impl Outcome {
    fn unsaved(problem: Problem) -> Self {
        Self {
            problem: Some(problem),
            unsaved: true,
            ..Self::default()
        }
    }
}

struct Login {
    owner: Owner,
    provider: String,
    /// The provider account it signs in to again.
    renews: Option<ProviderAccountId>,
    pending: PendingLogin,
    challenge: ChallengeView,
    begun: Instant,
    outcome: Mutex<Outcome>,
    ended: Mutex<Option<Instant>>,
}

impl Login {
    fn state(&self) -> Phase {
        self.phase(&self.outcome())
    }

    /// Where the login stands with `outcome`: done only once the provider account
    /// it brought back was saved, failed once it could not be.
    fn phase(&self, outcome: &Outcome) -> Phase {
        match Phase::from(self.pending.state()) {
            _ if outcome.unsaved => Phase::Failed,
            Phase::Done if outcome.provider_account.is_none() => Phase::InProgress,
            phase => phase,
        }
    }

    fn outcome(&self) -> Outcome {
        self.outcome
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn view(&self, id: &str) -> LoginView {
        let outcome = self.outcome();
        LoginView {
            id: id.to_owned(),
            provider: self.provider.clone(),
            state: self.phase(&outcome),
            challenge: self.challenge.clone(),
            provider_account: outcome.provider_account,
            problem: outcome.problem,
        }
    }

    /// Whether the sweep at `now` drops it: ended for longer than an owner
    /// waits to read how, or abandoned.
    fn expired_at(&self, now: Instant) -> bool {
        let mut ended = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
        if ended.is_none() && self.state().ended() {
            *ended = Some(now);
        }
        ended.is_some_and(|ended| now.saturating_duration_since(ended) >= KEEP_ENDED)
            || now.saturating_duration_since(self.begun) >= MAX_LOGIN_AGE
    }
}

#[derive(Default)]
struct Held {
    logins: HashMap<String, Arc<Login>>,
    /// Slots taken by logins whose provider work has begun, not held yet.
    reserved: usize,
    /// Whether a timer sweeps them, as it does while any is held.
    sweeping: bool,
}

impl Held {
    /// Drops every login the sweep at `now` expires, cancelling it first,
    /// which drops the secrets it waits with.
    fn sweep(&mut self, now: Instant) {
        self.logins.retain(|_, login| {
            let keep = !login.expired_at(now);
            if !keep {
                login.pending.cancel();
            }
            keep
        });
    }
}

/// The logins a node holds, by id.
#[derive(Default)]
pub(crate) struct Logins {
    held: Arc<Mutex<Held>>,
}

/// One of the node's [`MAX_LOGINS`] slots, taken before a login's provider
/// work begins and given back unless a login is held in it.
struct Reservation {
    held: Weak<Mutex<Held>>,
    taken: bool,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(held) = self.held.upgrade().filter(|_| !self.taken) {
            locked(&held).reserved -= 1;
        }
    }
}

fn locked(held: &Mutex<Held>) -> MutexGuard<'_, Held> {
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Logins {
    fn owned(&self, id: &str, owner: &Owner) -> Option<Arc<Login>> {
        let mut held = locked(&self.held);
        held.sweep(Instant::now());
        held.logins
            .get(id)
            .filter(|login| login.owner == *owner)
            .cloned()
    }

    /// Takes a slot for a login about to begin, `None` while every slot is
    /// taken.
    fn reserve(&self) -> Option<Reservation> {
        let mut held = locked(&self.held);
        held.sweep(Instant::now());
        if held.logins.len() + held.reserved >= MAX_LOGINS {
            return None;
        }
        held.reserved += 1;
        Some(Reservation {
            held: Arc::downgrade(&self.held),
            taken: false,
        })
    }

    /// Holds `login` in the slot `reservation` took, and sweeps on a timer
    /// from then on while any login is held.
    fn hold(&self, mut reservation: Reservation, login: Login) -> Option<(String, Arc<Login>)> {
        let mut held = locked(&self.held);
        reservation.taken = true;
        held.reserved -= 1;
        let Ok(id) = random_id() else {
            login.pending.cancel();
            return None;
        };
        let (id, login) = (id.to_string(), Arc::new(login));
        held.logins.insert(id.clone(), Arc::clone(&login));
        if !held.sweeping
            && let Ok(runtime) = Handle::try_current()
        {
            held.sweeping = true;
            runtime.spawn(sweep_on_timer(Arc::downgrade(&self.held)));
        }
        Some((id, login))
    }

    #[cfg(test)]
    fn sweep(&self, now: Instant) {
        locked(&self.held).sweep(now);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        locked(&self.held).logins.len()
    }
}

/// Sweeps the logins every [`SWEEP_EVERY`] until none is held, so an
/// abandoned one ends with no request to notice it.
async fn sweep_on_timer(held: Weak<Mutex<Held>>) {
    loop {
        time::sleep(SWEEP_EVERY).await;
        let Some(held) = held.upgrade() else {
            return;
        };
        let mut held = locked(&held);
        held.sweep(Instant::now());
        if held.logins.is_empty() {
            held.sweeping = false;
            return;
        }
    }
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(LOGIN_CHOICES_PATH, get(list_choices))
        .route(LOGINS_PATH, post(start))
        .route(LOGIN_PATH, get(read).delete(cancel))
        .route(LOGIN_FINISH_PATH, post(finish))
}

fn unknown() -> Response {
    refused(StatusCode::NOT_FOUND, NO_LOGIN, NO_LOGIN_KIND)
}

fn too_many() -> Response {
    refused(StatusCode::TOO_MANY_REQUESTS, TOO_MANY, TOO_MANY_KIND)
}

fn panicked(error: &task::JoinError) -> Response {
    tracing::error!(%error, "{LOGIN_PANICKED}");
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

/// The login `begin` asks for, or why there is none: only what `choices`
/// offers begins.
fn request(begin: &Begin, choices: &LoginChoices) -> Result<LoginRequest, String> {
    if !choices.offers(&begin.provider, begin.method) {
        return Err(UNSUPPORTED.to_owned());
    }
    let subscription = match (begin.method, begin.provider.as_str()) {
        (Method::ApiKey, provider) => {
            return Ok(LoginRequest::ApiKey {
                provider: provider.to_owned(),
            });
        }
        (Method::Subscription, ANTHROPIC) => Subscription::Anthropic,
        (Method::Subscription, OPENAI) => Subscription::OpenAi,
        (Method::Device, XAI) => Subscription::Xai(XaiMethod::Device),
        (Method::Browser, XAI) => Subscription::Xai(XaiMethod::Browser),
        (Method::Subscription, COPILOT) => Subscription::Copilot(CopilotAccount::Public),
        (Method::Subscription, COPILOT_ENTERPRISE) => {
            let host = begin.host.as_deref().ok_or(NO_HOST)?;
            let host =
                EnterpriseHost::parse(host).map_err(|error| format!("{NO_HOST}: {error}"))?;
            Subscription::Copilot(CopilotAccount::Enterprise(host))
        }
        _ => return Err(UNSUPPORTED.to_owned()),
    };
    Ok(LoginRequest::Subscription(subscription))
}

/// The stored provider account `begin` signs in to again, if it names one.
fn renewed(begin: &Begin, state_dir: &StateDir) -> Result<Option<ProviderAccountId>, Problem> {
    let Some(name) = &begin.provider_account else {
        return Ok(None);
    };
    let gone = || Problem::new(ACCOUNT_GONE_KIND, ACCOUNT_GONE);
    let name = ProviderAccountName::new(name.clone()).map_err(|_| gone())?;
    let id = ProviderAccountId::new(&begin.provider, name);
    match load_provider_account(state_dir, &id) {
        Ok(Some(_)) => Ok(Some(id)),
        Ok(None) => Err(gone()),
        Err(error) => {
            tracing::warn!(provider_account = %id, %error, "could not read a provider account to sign in to again");
            Err(Problem::new(NOT_READ_KIND, NOT_READ))
        }
    }
}

/// Every provider a login on this node may sign in to, and the only logins
/// a begin accepts: the subscription logins first, then the other built-in
/// providers that take a key or run without one, the custom providers
/// `providers.toml` defines, and the bundled catalog's. A provider the
/// managing hub defined signs in only with what the hub lends, so it is
/// never offered.
fn choices() -> LoginChoices {
    let config = ProvidersConfig::load();
    let mut providers: Vec<LoginChoice> = Vec::new();
    let mut offer = |provider: &str, name: &str, source: ChoiceSource, methods: &[Method]| {
        if config.is_hub_defined(provider)
            || providers.iter().any(|offered| offered.provider == provider)
        {
            return;
        }
        let Ok(spec) = credential_spec(provider) else {
            return;
        };
        providers.push(LoginChoice {
            provider: provider.to_owned(),
            name: name.to_owned(),
            source,
            methods: methods.to_vec(),
            key_optional: spec.keyless,
            needs_host: provider == COPILOT_ENTERPRISE,
        });
    };
    let builtins = all_builtins();
    for (slug, methods) in SUBSCRIPTION_LOGINS {
        let name = builtins
            .iter()
            .find(|builtin| builtin.slug == slug)
            .map_or(slug, |builtin| builtin.display_name);
        offer(slug, name, ChoiceSource::BuiltIn, methods);
    }
    for builtin in builtins.iter().filter(|builtin| {
        !builtin.default_api_key_env.is_empty()
            || credential_spec(builtin.slug).is_ok_and(|spec| spec.keyless)
    }) {
        offer(
            builtin.slug,
            builtin.display_name,
            ChoiceSource::BuiltIn,
            &[Method::ApiKey],
        );
    }
    let mut custom: Vec<(&String, &ProviderDef)> = config
        .providers
        .iter()
        .filter(|(slug, definition)| {
            ProviderKind::from_str(slug).is_err()
                && definition.protocol.is_some()
                && config.defines_provider(slug)
        })
        .collect();
    custom.sort_unstable_by_key(|(slug, _)| *slug);
    for (slug, definition) in custom {
        let name = definition.display_name.as_deref().unwrap_or(slug);
        offer(slug, name, ChoiceSource::Custom, &[Method::ApiKey]);
    }
    for provider in catalog_providers() {
        offer(
            &provider.slug,
            &provider.display_name,
            ChoiceSource::Catalog,
            &[Method::ApiKey],
        );
    }
    LoginChoices { providers }
}

/// `GET manage/logins/choices`: every provider a login may sign in to.
async fn list_choices() -> Response {
    match task::spawn_blocking(choices).await {
        Ok(choices) => Json(choices).into_response(),
        Err(error) => panicked(&error),
    }
}

/// `POST manage/logins`: begins a login and answers its challenge. A login
/// with a notice is refused until the request says the user accepted it,
/// with the notice to show.
async fn start(
    State(state): State<Arc<NodeState>>,
    Extension(principal): Extension<Principal>,
    Extension(guard): Extension<ManageGuard>,
    body: Bytes,
) -> Response {
    let Ok(asked) = serde_json::from_slice::<Begin>(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BEGIN, INVALID_BODY_KIND);
    };
    let notice_accepted = asked.notice_accepted;
    let state_dir = state.state_dir.clone();
    let checked = task::spawn_blocking(move || {
        let request =
            request(&asked, &choices()).map_err(|why| Problem::new(UNSUPPORTED_KIND, &why))?;
        Ok::<_, Problem>((request, renewed(&asked, &state_dir)?))
    });
    let (request, renews) = match checked.await {
        Ok(Ok(checked)) => checked,
        Ok(Err(problem)) => {
            return refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                &problem.error,
                &problem.kind,
            );
        }
        Err(error) => return panicked(&error),
    };
    if let Some(notice) = request.notice().filter(|_| !notice_accepted) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": NOTICE_REQUIRED,
                "kind": NOTICE_REQUIRED_KIND,
                "notice": notice,
            })),
        )
            .into_response();
    }
    let Some(reservation) = state.provider_accounts.logins.reserve() else {
        return too_many();
    };
    let options = LoginOptions {
        loopback: false,
        notice_accepted,
    };
    let provider = request.provider().to_owned();
    let pending = match task::spawn_blocking(move || begin(request, &options)).await {
        Ok(Ok(pending)) => pending,
        Ok(Err(error)) => return login_refusal(&error),
        Err(error) => return panicked(&error),
    };
    let login = Login {
        owner: Owner::of(&principal),
        provider,
        renews,
        challenge: ChallengeView::from(pending.challenge()),
        pending,
        begun: Instant::now(),
        outcome: Mutex::default(),
        ended: Mutex::default(),
    };
    let Some((id, login)) = state.provider_accounts.logins.hold(reservation, login) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    tracing::info!(provider = %login.provider, "a login began");
    if matches!(login.challenge, ChallengeView::DeviceCode { .. }) {
        let (waiting, state_dir) = (Arc::clone(&login), state.state_dir.clone());
        task::spawn_blocking(move || attempt(&waiting, LoginInput::Wait, &guard, &state_dir));
    }
    (StatusCode::CREATED, Json(login.view(&id))).into_response()
}

async fn read(
    State(state): State<Arc<NodeState>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> Response {
    match state
        .provider_accounts
        .logins
        .owned(&id, &Owner::of(&principal))
    {
        Some(login) => Json(login.view(&id)).into_response(),
        None => unknown(),
    }
}

/// `POST manage/logins/{id}/finish`: completes a paste or API key login,
/// answering once the provider did. An answer the user can correct leaves
/// the login pending, with what was wrong.
async fn finish(
    State(state): State<Arc<NodeState>>,
    Extension(principal): Extension<Principal>,
    Extension(guard): Extension<ManageGuard>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let Ok(answer) = serde_json::from_slice::<Finish>(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_FINISH, INVALID_BODY_KIND);
    };
    let Some(login) = state
        .provider_accounts
        .logins
        .owned(&id, &Owner::of(&principal))
    else {
        return unknown();
    };
    let input = match answer {
        Finish::Pasted(pasted) => LoginInput::Pasted(pasted),
        Finish::ApiKey(key) => LoginInput::ApiKey(key),
    };
    let state_dir = state.state_dir.clone();
    let finishing = Arc::clone(&login);
    match task::spawn_blocking(move || attempt(&finishing, input, &guard, &state_dir)).await {
        Ok(Ok(())) => Json(login.view(&id)).into_response(),
        Ok(Err(refusal)) => refusal.into_response(),
        Err(error) => panicked(&error),
    }
}

/// `DELETE manage/logins/{id}`: ends the login, dropping what it waits with.
async fn cancel(
    State(state): State<Arc<NodeState>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> Response {
    match state
        .provider_accounts
        .logins
        .owned(&id, &Owner::of(&principal))
    {
        Some(login) => {
            login.pending.cancel();
            StatusCode::NO_CONTENT.into_response()
        }
        None => unknown(),
    }
}

/// Answers `login` with `input` and saves what it brings back while the
/// hub `guard` let in still manages the node. What went wrong is kept for
/// the owner to read.
fn attempt(
    login: &Login,
    input: LoginInput,
    guard: &ManageGuard,
    state_dir: &StateDir,
) -> Result<(), ManageRefusal> {
    let finished = login.pending.finish(input);
    let (outcome, refusal) = match finished {
        Ok(FinishedLogin { credential, .. }) => {
            match guard.commit(|| save(login, credential, state_dir)) {
                Ok(Ok(name)) => {
                    tracing::info!(provider = %login.provider, "a login saved a provider account");
                    let saved = Outcome {
                        provider_account: Some(name.to_string()),
                        ..Outcome::default()
                    };
                    (saved, None)
                }
                Ok(Err(problem)) => (Outcome::unsaved(problem), None),
                Err(refusal) => {
                    let problem = Problem::new(refusal.kind(), &refusal.to_string());
                    (Outcome::unsaved(problem), Some(refusal))
                }
            }
        }
        Err(error) => {
            tracing::info!(provider = %login.provider, kind = %error.kind(), "a login attempt failed");
            let problem = Outcome {
                problem: Some(Problem::from(&error)),
                ..Outcome::default()
            };
            (problem, None)
        }
    };
    *login.outcome.lock().unwrap_or_else(PoisonError::into_inner) = outcome;
    refusal.map_or(Ok(()), Err)
}

/// Saves `credential` as the provider account `login` signs in to again, or
/// else where [`save_login`] puts it, and answers its name.
fn save(
    login: &Login,
    credential: LoginCredential,
    state_dir: &StateDir,
) -> Result<ProviderAccountName, Problem> {
    let not_saved = |error: AgentError| {
        tracing::warn!(provider = %login.provider, kind = error.kind(), "{NOT_SAVED}");
        Problem::new(NOT_SAVED_KIND, NOT_SAVED)
    };
    let Some(id) = &login.renews else {
        return save_login(state_dir, &login.provider, credential, None)
            .map(|saved| saved.id.name)
            .map_err(not_saved);
    };
    match renew_login(state_dir, id, credential) {
        Ok(()) => Ok(id.name.clone()),
        Err(RenewLoginError::NotStored(_)) => Err(Problem::new(ACCOUNT_GONE_KIND, ACCOUNT_GONE)),
        Err(RenewLoginError::OtherAccount(_)) => {
            Err(Problem::new(OTHER_ACCOUNT_KIND, OTHER_ACCOUNT))
        }
        Err(RenewLoginError::Storage(error)) => Err(not_saved(error.into())),
    }
}

fn login_refusal(error: &LoginError) -> Response {
    let status = match error.kind() {
        LoginErrorKind::Network => StatusCode::BAD_GATEWAY,
        LoginErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    (status, Json(Problem::from(error))).into_response()
}

fn timestamp(time: SystemTime) -> Option<Timestamp> {
    Timestamp::try_from(time).ok()
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::{Value, json};
    use test_case::test_case;

    use tempfile::TempDir;

    use caudra_config::providers::{Protocol, custom_provider_def};
    use caudra_providers::copilot_auth::EnterpriseHostError;
    use caudra_providers::provider_accounts::hub::{CustomProvider, define_hub_providers};
    use caudra_storage::auth::{OAuthTokens, ProviderCredentials};
    use caudra_storage::provider_accounts::{
        AccountIdentity, StoredProviderAccount, StoredSecret, list_provider_accounts,
        save_provider_account,
    };

    use super::Method as LoginMethod;
    use super::*;
    use crate::manage::tests::handed_over_guard;
    use crate::test_server::{TestServer, self_path};

    const PROVIDER: &str = "anthropic";
    const ACCOUNT: &str = "work";
    const EMAIL: &str = "jane@example.com";
    const OTHER_EMAIL: &str = "sam@example.com";
    const OLD_ACCESS: &str = "expired-access";
    const CREATED_AT: u64 = 1_767_225_600_000;
    const LOGIN_ID: &str = "login";
    const NOT_MANAGING_KIND: &str = "not_managing";
    const API_KEY: &str = "sk-ant-canary-0451-secret";
    const KIND_FIELD: &str = "kind";
    const CANCELLED_STATE: &str = "cancelled";
    const DEVICE_PROVIDER: &str = "openai";
    const ENTERPRISE_HOST: &str = "acme.ghe.com";
    const APERTURE: &str = "aperture";
    const HUB_SLUG: &str = "ninfer";
    const HUB_URL: &str = "https://ninfer.example.com/v1";

    fn login_path(id: &str) -> String {
        self_path(&LOGIN_PATH.replace("{id}", id))
    }

    fn finish_path(id: &str) -> String {
        self_path(&LOGIN_FINISH_PATH.replace("{id}", id))
    }

    fn begin_key(server: &TestServer, token: &str) -> LoginView {
        begin_key_for(server, token, PROVIDER)
    }

    fn begin_key_for(server: &TestServer, token: &str, provider: &str) -> LoginView {
        let reply = server.send(Method::POST, &self_path(LOGINS_PATH), |request| {
            request
                .bearer_auth(token)
                .json(&json!({ "provider": provider, "method": "api_key" }))
        });
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    #[test_case(PROVIDER ; "keyed")]
    #[test_case(APERTURE ; "key_optional")]
    fn an_api_key_login_saves_a_provider_account_and_never_answers_the_key(provider: &str) {
        let server = TestServer::start();
        let token = server.device_token();
        let begun = begin_key_for(&server, &token, provider);
        assert!(matches!(begun.challenge, ChallengeView::ApiKey { .. }));

        let reply = server.send(Method::POST, &finish_path(&begun.id), |request| {
            request
                .bearer_auth(&token)
                .json(&json!({ "api_key": API_KEY }))
        });

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert!(!reply.body.contains(API_KEY), "{}", reply.body);
        let done: LoginView = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(done.state, Phase::Done);
        assert!(done.provider_account.is_some());
    }

    fn stored_id() -> ProviderAccountId {
        ProviderAccountId::new(
            PROVIDER,
            ProviderAccountName::new(ACCOUNT.to_owned()).unwrap(),
        )
    }

    fn store(dir: &StateDir, email: Option<&str>) {
        let stored = StoredProviderAccount {
            secret: StoredSecret::OAuth(OAuthTokens {
                access: OLD_ACCESS.to_owned(),
                refresh: OLD_ACCESS.to_owned(),
                expires: 0,
                refresh_expires: None,
                account_id: None,
            }),
            identity: AccountIdentity {
                email: email.map(str::to_owned),
                ..AccountIdentity::default()
            },
            created_at: CREATED_AT,
        };
        save_provider_account(dir, &stored_id(), &stored).unwrap();
    }

    #[test]
    fn a_login_that_names_a_provider_account_replaces_it() {
        let server = TestServer::start();
        let token = server.device_token();
        store(&server.state_dir, None);
        let begun = server.send(Method::POST, &self_path(LOGINS_PATH), |request| {
            request.bearer_auth(&token).json(
                &json!({ "provider": PROVIDER, "method": "api_key", "provider_account": ACCOUNT }),
            )
        });
        assert_eq!(begun.status, StatusCode::CREATED, "{}", begun.body);
        let begun: LoginView = serde_json::from_str(&begun.body).unwrap();

        let reply = server.send(Method::POST, &finish_path(&begun.id), |request| {
            request
                .bearer_auth(&token)
                .json(&json!({ "api_key": API_KEY }))
        });

        let done: LoginView = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(done.provider_account.as_deref(), Some(ACCOUNT));
        let stored = list_provider_accounts(&server.state_dir, PROVIDER).unwrap();
        assert_eq!(stored.len(), 1);
        assert!(matches!(&stored[0].1.secret, StoredSecret::ApiKey(key) if key.api_key == API_KEY));
    }

    #[test_case(ACCOUNT ; "not_stored")]
    #[test_case("../work" ; "no_account_name")]
    fn a_login_to_an_account_not_stored_is_refused_before_it_begins(name: &str) {
        let server = TestServer::start();
        let token = server.device_token();

        let reply = server.send(Method::POST, &self_path(LOGINS_PATH), |request| {
            request.bearer_auth(&token).json(&json!({
                "provider": DEVICE_PROVIDER, "method": "subscription", "provider_account": name,
            }))
        });

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        let refused: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(refused[KIND_FIELD], ACCOUNT_GONE_KIND);
    }

    #[test_case(true, OTHER_ACCOUNT_KIND ; "someone_else_signed_in")]
    #[test_case(false, ACCOUNT_GONE_KIND ; "removed_during_the_login")]
    fn a_renewal_that_cannot_be_saved_says_why(stored: bool, kind: &str) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_owned());
        if stored {
            store(&dir, Some(EMAIL));
        }
        let mut login = api_key_login(owner());
        login.renews = Some(stored_id());
        let credential = LoginCredential {
            secret: StoredSecret::ApiKey(ProviderCredentials {
                api_key: API_KEY.to_owned(),
                host: None,
                origin: None,
            }),
            identity: AccountIdentity {
                email: Some(OTHER_EMAIL.to_owned()),
                ..AccountIdentity::default()
            },
        };

        let problem = save(&login, credential, &dir).unwrap_err();

        assert_eq!(problem.kind, kind);
        assert_eq!(
            list_provider_accounts(&dir, PROVIDER).unwrap().len(),
            usize::from(stored)
        );
    }

    #[test]
    fn a_login_answers_only_whoever_began_it() {
        let server = TestServer::start();
        let (owner, stranger) = (server.device_token(), server.device_token());
        let begun = begin_key(&server, &owner);

        for (method, path) in [
            (Method::GET, login_path(&begun.id)),
            (Method::DELETE, login_path(&begun.id)),
            (Method::POST, finish_path(&begun.id)),
        ] {
            let reply = server.send(method, &path, |request| {
                request
                    .bearer_auth(&stranger)
                    .json(&json!({ "api_key": API_KEY }))
            });
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
        }
        let reply = server.send(Method::GET, &login_path(&begun.id), |request| {
            request.bearer_auth(&owner)
        });
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    }

    #[test]
    fn a_cancelled_login_reads_cancelled() {
        let server = TestServer::start();
        let token = server.device_token();
        let begun = begin_key(&server, &token);

        let cancelled = server.send(Method::DELETE, &login_path(&begun.id), |request| {
            request.bearer_auth(&token)
        });
        let read = server.send(Method::GET, &login_path(&begun.id), |request| {
            request.bearer_auth(&token)
        });

        assert_eq!(cancelled.status, StatusCode::NO_CONTENT);
        let read: Value = serde_json::from_str(&read.body).unwrap();
        assert_eq!(read["state"], CANCELLED_STATE);
    }

    #[test]
    fn a_retryable_answer_keeps_the_login_pending_and_says_why() {
        let server = TestServer::start();
        let token = server.device_token();
        let begun = begin_key(&server, &token);

        let reply = server.send(Method::POST, &finish_path(&begun.id), |request| {
            request.bearer_auth(&token).json(&json!({ "api_key": " " }))
        });

        let view: LoginView = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(view.state, Phase::Pending);
        assert_eq!(view.problem.unwrap().kind, "empty_api_key");
    }

    #[test]
    fn an_anthropic_login_needs_its_notice_accepted() {
        let server = TestServer::start();
        let token = server.device_token();

        let reply = server.send(Method::POST, &self_path(LOGINS_PATH), |request| {
            request
                .bearer_auth(&token)
                .json(&json!({ "provider": PROVIDER, "method": "subscription" }))
        });

        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
        let refused: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(refused[KIND_FIELD], NOTICE_REQUIRED_KIND);
        assert!(refused["notice"].as_str().is_some());
    }

    #[test_case("no-such-provider", "api_key" ; "unknown_provider")]
    #[test_case("openrouter", "subscription" ; "no_subscription_login")]
    fn a_login_no_provider_offers_is_refused(provider: &str, method: &str) {
        let server = TestServer::start();
        let token = server.device_token();

        let reply = server.send(Method::POST, &self_path(LOGINS_PATH), |request| {
            request
                .bearer_auth(&token)
                .json(&json!({ "provider": provider, "method": method }))
        });

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        let refused: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(refused[KIND_FIELD], UNSUPPORTED_KIND);
    }

    /// The picker offers only what a login begins, so each choice it lists
    /// passes the same check a begin does.
    #[test]
    fn every_listed_choice_begins_a_login() {
        let server = TestServer::start();
        let token = server.device_token();

        let reply = server.send(Method::GET, &self_path(LOGIN_CHOICES_PATH), |request| {
            request.bearer_auth(&token)
        });

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let listed: LoginChoices = serde_json::from_str(&reply.body).unwrap();
        let first: Vec<&str> = listed.providers[..SUBSCRIPTION_LOGINS.len()]
            .iter()
            .map(|choice| choice.provider.as_str())
            .collect();
        assert_eq!(first, SUBSCRIPTION_LOGINS.map(|(slug, _)| slug));
        assert!(
            listed
                .providers
                .iter()
                .any(|choice| choice.source == ChoiceSource::Catalog)
        );
        for choice in &listed.providers {
            for method in &choice.methods {
                let begin = Begin {
                    provider: choice.provider.clone(),
                    method: *method,
                    notice_accepted: false,
                    host: choice.needs_host.then(|| ENTERPRISE_HOST.to_owned()),
                    provider_account: None,
                };
                assert!(
                    request(&begin, &listed).is_ok(),
                    "{} {method:?}",
                    choice.provider
                );
            }
        }
    }

    #[test_case(XAI, LoginMethod::Device ; "xai_device")]
    #[test_case(XAI, LoginMethod::Browser ; "xai_browser")]
    #[test_case(APERTURE, LoginMethod::ApiKey ; "aperture_key")]
    fn the_picker_offers_every_login_a_node_can_complete(provider: &str, method: LoginMethod) {
        assert!(choices().offers(provider, method));
    }

    #[test]
    fn a_provider_the_hub_defined_offers_no_login() {
        let defined = custom_provider_def(
            HUB_SLUG.to_owned(),
            Protocol::Openai,
            HUB_URL.to_owned(),
            Vec::new(),
            false,
        );
        define_hub_providers(vec![CustomProvider::of(HUB_SLUG, &defined).unwrap()]);
        let begin = Begin {
            provider: HUB_SLUG.to_owned(),
            method: LoginMethod::ApiKey,
            notice_accepted: false,
            host: None,
            provider_account: None,
        };

        let listed = choices();
        let refused = request(&begin, &listed);
        define_hub_providers(Vec::new());

        assert!(
            listed
                .providers
                .iter()
                .all(|choice| choice.provider != HUB_SLUG)
        );
        assert_eq!(refused.err().as_deref(), Some(UNSUPPORTED));
    }

    #[test_case(None, NO_HOST.to_owned() ; "no_host")]
    #[test_case(Some("http://acme.ghe.com"), EnterpriseHostError::InsecureScheme.to_string() ; "insecure")]
    #[test_case(Some("github.com"), EnterpriseHostError::PublicGithub.to_string() ; "public_github")]
    fn an_enterprise_login_says_what_is_wrong_with_its_host(host: Option<&str>, expected: String) {
        let begin = Begin {
            provider: COPILOT_ENTERPRISE.to_owned(),
            method: LoginMethod::Subscription,
            notice_accepted: false,
            host: host.map(str::to_owned),
            provider_account: None,
        };

        let refused = request(&begin, &choices()).err().unwrap();

        assert!(refused.contains(&expected), "{refused}");
    }

    fn api_key_login(owner: Owner) -> Login {
        let pending = begin(
            LoginRequest::ApiKey {
                provider: PROVIDER.to_owned(),
            },
            &LoginOptions::default(),
        )
        .unwrap();
        Login {
            owner,
            provider: PROVIDER.to_owned(),
            renews: None,
            challenge: ChallengeView::from(pending.challenge()),
            pending,
            begun: Instant::now(),
            outcome: Mutex::default(),
            ended: Mutex::default(),
        }
    }

    fn owner() -> Owner {
        Owner {
            hub: None,
            acting: Some(Acting::Cli),
        }
    }

    fn held(logins: &Logins) -> Arc<Login> {
        let reservation = logins.reserve().unwrap();
        logins.hold(reservation, api_key_login(owner())).unwrap().1
    }

    #[test]
    fn the_sweep_drops_ended_logins_once_read_and_abandoned_ones() {
        let logins = Logins::default();
        let ended = held(&logins);
        held(&logins);
        ended.pending.cancel();
        let now = Instant::now();

        logins.sweep(now);
        assert_eq!(logins.len(), 2);
        logins.sweep(now + KEEP_ENDED);
        assert_eq!(logins.len(), 1);
        logins.sweep(now + MAX_LOGIN_AGE);
        assert_eq!(logins.len(), 0);
    }

    #[test]
    fn a_node_holds_a_bounded_number_of_logins() {
        let logins = Logins::default();
        held(&logins);
        let reserved: Vec<Reservation> =
            (1..MAX_LOGINS).map(|_| logins.reserve().unwrap()).collect();

        assert!(logins.reserve().is_none());
        drop(reserved);
        assert!(logins.reserve().is_some());
    }

    /// A slot is taken before any provider work begins, so a device login
    /// past the bound is refused without asking the provider for a code.
    #[test]
    fn a_begin_past_the_bound_is_refused_before_the_login_starts() {
        let server = TestServer::start();
        let token = server.device_token();
        for _ in 0..MAX_LOGINS {
            begin_key(&server, &token);
        }

        let reply = server.send(Method::POST, &self_path(LOGINS_PATH), |request| {
            request
                .bearer_auth(&token)
                .json(&json!({ "provider": DEVICE_PROVIDER, "method": "subscription" }))
        });

        assert_eq!(
            reply.status,
            StatusCode::TOO_MANY_REQUESTS,
            "{}",
            reply.body
        );
        let refused: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(refused[KIND_FIELD], TOO_MANY_KIND);
    }

    /// An abandoned login ends on the sweep's timer, with no request to
    /// notice it.
    #[tokio::test(start_paused = true)]
    async fn an_abandoned_login_is_swept_with_no_request() {
        let logins = Logins::default();
        let abandoned = held(&logins);
        task::yield_now().await;

        time::advance(MAX_LOGIN_AGE + SWEEP_EVERY).await;
        while logins.len() > 0 {
            task::yield_now().await;
        }

        assert_eq!(Phase::from(abandoned.pending.state()), Phase::Cancelled);
    }

    /// A login the provider finished reads in progress until its provider account
    /// is saved, so its owner never reads done before the save.
    #[test]
    fn a_login_reads_done_only_once_its_provider_account_is_saved() {
        let login = api_key_login(owner());

        login
            .pending
            .finish(LoginInput::ApiKey(API_KEY.to_owned()))
            .unwrap();

        assert_eq!(Phase::from(login.pending.state()), Phase::Done);
        assert_eq!(login.state(), Phase::InProgress);
    }

    /// A save the node refuses, as once another hub manages it, fails the
    /// login with the refusal's reason.
    #[test]
    fn a_refused_save_fails_the_login_and_says_why() {
        let (_pins, guard) = handed_over_guard();
        let state = TempDir::new().unwrap();
        let login = api_key_login(owner());

        let refused = attempt(
            &login,
            LoginInput::ApiKey(API_KEY.to_owned()),
            &guard,
            &StateDir::from_path(state.path().to_owned()),
        );

        assert!(refused.is_err());
        let view = login.view(LOGIN_ID);
        assert_eq!(view.state, Phase::Failed);
        assert_eq!(view.problem.unwrap().kind, NOT_MANAGING_KIND);
    }
}
