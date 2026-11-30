//! Logins that need no terminal. [`begin`] returns the challenge to show the
//! user, and [`PendingLogin::finish`] completes it with what the user did.
//! The secrets a login holds while it waits (the PKCE verifier, the device
//! code) stay in the [`PendingLogin`] of the process that began it, so only
//! that process can finish it.

pub mod terminal;

use std::fmt;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use caudra_config::providers::{ProvidersConfig, resolve_api_key_env};
use caudra_storage::accounts::{AccountIdentity, StoredSecret};
use caudra_storage::auth::ProviderCredentials;

use super::LoginCredential;
use crate::AgentError;
use crate::providers::anthropic::{self, auth as anthropic_auth};
use crate::providers::copilot::auth::{self as copilot, CopilotAccount};
use crate::providers::openai::auth as openai;
use crate::providers::xai::auth as xai;

const MAX_API_KEY_BYTES: usize = 8 * 1024;
const ANTHROPIC_NOTICE: &str = "Anthropic subscription OAuth uses Claude Code's public client registration.\nThis may conflict with Anthropic's terms for Claude subscriptions.";
const NOTICE_NOT_ACCEPTED: &str =
    "this login needs its notice shown to the user and accepted first";
const WRONG_INPUT: &str = "this login does not take that kind of input";
pub(crate) const LOGIN_EXPIRED: &str = "this login expired; start it again";
pub(crate) const NO_CALLBACK_LISTENER: &str =
    "this login has no callback listener; paste the redirect URL instead";
const EMPTY_API_KEY: &str = "the API key is empty";
const API_KEY_TOO_LONG: &str = "the API key is too long";
const API_KEY_CONTROL_CHARACTER: &str = "the API key contains a control character";
/// What a `Debug` shows in place of a secret.
const REDACTED: &str = "<redacted>";

/// A subscription that signs in through its provider's own login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subscription {
    Anthropic,
    OpenAi,
    Xai(XaiMethod),
    Copilot(CopilotAccount),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XaiMethod {
    Browser,
    Device,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginRequest {
    Subscription(Subscription),
    ApiKey { provider: String },
}

impl LoginRequest {
    /// The provider slug the credential is saved under.
    pub fn provider(&self) -> &str {
        match self {
            Self::Subscription(Subscription::Anthropic) => anthropic::PROVIDER,
            Self::Subscription(Subscription::OpenAi) => openai::PROVIDER,
            Self::Subscription(Subscription::Xai(_)) => xai::PROVIDER,
            Self::Subscription(Subscription::Copilot(account)) => account.identity().slug(),
            Self::ApiKey { provider } => provider,
        }
    }

    /// What the user has to read and accept before this login begins.
    pub fn notice(&self) -> Option<&'static str> {
        matches!(self, Self::Subscription(Subscription::Anthropic)).then_some(ANTHROPIC_NOTICE)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoginOptions {
    /// Listen on a loopback port for the browser's redirect, as a login begun
    /// at this machine's terminal does. Without it the user pastes the
    /// redirect back.
    pub loopback: bool,
    /// The caller showed [`LoginRequest::notice`] and the user accepted it.
    pub notice_accepted: bool,
}

/// What the user has to do to complete a login. Its `Debug` leaves out the user code and the
/// authorization URL, which carries the login's state.
#[derive(Clone, PartialEq, Eq)]
pub enum Challenge {
    /// Enter `user_code` at `verification_uri`. The login completes when the
    /// provider sees it approved.
    DeviceCode {
        verification_uri: String,
        user_code: String,
        expires_at: SystemTime,
        interval: Duration,
    },
    /// Authorize at `authorize_url`. The browser then goes to `redirect_uri`,
    /// which a loopback listener answers; otherwise the user pastes the
    /// address it landed on, or Anthropic's `CODE#STATE`.
    Paste {
        authorize_url: String,
        redirect_uri: String,
        expires_at: SystemTime,
    },
    /// Enter an API key, which the provider also reads from `env_hint`.
    ApiKey { env_hint: String },
}

impl fmt::Debug for Challenge {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DeviceCode {
                verification_uri,
                expires_at,
                interval,
                ..
            } => formatter
                .debug_struct("DeviceCode")
                .field("verification_uri", verification_uri)
                .field("user_code", &REDACTED)
                .field("expires_at", expires_at)
                .field("interval", interval)
                .finish(),
            Self::Paste {
                redirect_uri,
                expires_at,
                ..
            } => formatter
                .debug_struct("Paste")
                .field("authorize_url", &REDACTED)
                .field("redirect_uri", redirect_uri)
                .field("expires_at", expires_at)
                .finish(),
            Self::ApiKey { env_hint } => formatter
                .debug_struct("ApiKey")
                .field("env_hint", env_hint)
                .finish(),
        }
    }
}

/// What the user did in answer to the [`Challenge`]. Its `Debug` shows no pasted text or key.
pub enum LoginInput {
    /// Wait for the device code's approval or the loopback callback.
    Wait,
    /// The redirect URL or `CODE#STATE` the user pasted.
    Pasted(String),
    /// Lines typed at a terminal, raced against the loopback callback.
    Lines(PastedLines),
    ApiKey(String),
}

impl fmt::Debug for LoginInput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wait => formatter.write_str("Wait"),
            Self::Pasted(_) => formatter.debug_tuple("Pasted").field(&REDACTED).finish(),
            Self::Lines(_) => formatter.debug_tuple("Lines").finish_non_exhaustive(),
            Self::ApiKey(_) => formatter.debug_tuple("ApiKey").field(&REDACTED).finish(),
        }
    }
}

/// Lines a user pastes while the loopback listener waits. A line that does
/// not complete the login goes to `rejected`, and the wait goes on.
pub struct PastedLines {
    lines: Receiver<String>,
    rejected: Box<dyn FnMut(&AgentError)>,
}

impl PastedLines {
    pub fn new(lines: Receiver<String>, rejected: impl FnMut(&AgentError) + 'static) -> Self {
        Self {
            lines,
            rejected: Box::new(rejected),
        }
    }

    pub(crate) fn next(&self) -> Option<String> {
        self.lines.try_recv().ok()
    }

    pub(crate) fn reject(&mut self, error: &AgentError) {
        (self.rejected)(error);
    }
}

/// How a browser login gets its redirect back.
pub(crate) enum Redirect {
    Callback,
    Pasted(String),
    Lines(PastedLines),
}

impl Redirect {
    fn from_input(input: LoginInput) -> Result<Self, AgentError> {
        match input {
            LoginInput::Wait => Ok(Self::Callback),
            LoginInput::Pasted(pasted) => Ok(Self::Pasted(pasted)),
            LoginInput::Lines(lines) => Ok(Self::Lines(lines)),
            LoginInput::ApiKey(_) => Err(config_error(WRONG_INPUT)),
        }
    }
}

/// Stops a login that is waiting, from any thread.
#[derive(Debug, Clone, Default)]
pub struct LoginCancel(Arc<(Mutex<bool>, Condvar)>);

impl LoginCancel {
    pub fn cancel(&self) {
        let (cancelled, wake) = &*self.0;
        *cancelled.lock().unwrap_or_else(PoisonError::into_inner) = true;
        wake.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        *self.0.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits `duration`, or less when the login is cancelled meanwhile.
    pub(crate) fn wait(&self, duration: Duration) {
        let (cancelled, wake) = &*self.0;
        let guard = cancelled.lock().unwrap_or_else(PoisonError::into_inner);
        drop(
            wake.wait_timeout_while(guard, duration, |cancelled| !*cancelled)
                .unwrap_or_else(PoisonError::into_inner),
        );
    }
}

/// The clock a device login polls on, apart so tests can drive it.
pub(crate) trait LoginClock {
    fn now(&self) -> Instant;
    fn wait(&self, duration: Duration, cancel: &LoginCancel);
}

pub(crate) struct SystemClock;

impl LoginClock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn wait(&self, duration: Duration, cancel: &LoginCancel) {
        cancel.wait(duration);
    }
}

pub(crate) enum Poll<T> {
    Ready(T),
    Pending,
    /// The provider asked for this interval from now on.
    SlowDown(Duration),
}

pub(crate) struct DevicePolling {
    pub(crate) deadline: Instant,
    pub(crate) interval: Duration,
    /// Added to every wait, so a poll never lands early.
    pub(crate) margin: Duration,
}

/// Calls `poll` with the current interval, once per interval, until it is
/// ready, fails, the deadline passes (`expired`), or the login is cancelled.
pub(crate) fn poll_device<T>(
    clock: &impl LoginClock,
    cancel: &LoginCancel,
    polling: DevicePolling,
    expired: &str,
    mut poll: impl FnMut(Duration) -> Result<Poll<T>, AgentError>,
) -> Result<T, AgentError> {
    let mut interval = polling.interval;
    loop {
        let remaining = polling.deadline.saturating_duration_since(clock.now());
        if remaining.is_zero() {
            return Err(config_error(expired));
        }
        clock.wait((interval + polling.margin).min(remaining), cancel);
        if cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }
        if clock.now() >= polling.deadline {
            return Err(config_error(expired));
        }
        match poll(interval)? {
            Poll::Ready(value) => return Ok(value),
            Poll::Pending => {}
            Poll::SlowDown(next) => interval = next,
        }
    }
}

/// When a login that lasts `lifetime` from now expires, on the monotonic
/// clock it is checked against and on the wall clock it is shown on.
pub(crate) fn expiry(lifetime: Duration) -> (Instant, SystemTime) {
    (Instant::now() + lifetime, SystemTime::now() + lifetime)
}

/// A login completed but not stored yet; `accounts::save_login` stores it.
#[derive(Debug)]
pub struct FinishedLogin {
    pub credential: LoginCredential,
    /// How refreshing the provider's model catalog went, for a provider that
    /// refreshes it on login.
    pub catalog: Option<CatalogRefresh>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogRefresh {
    Loaded(usize),
    /// The catalog could not be read, so the curated list stays in use.
    Fallback,
}

/// A begun login. Its `Debug` shows the request and the challenge only.
pub struct PendingLogin {
    request: LoginRequest,
    challenge: Challenge,
    flow: Flow,
}

enum Flow {
    Anthropic(anthropic_auth::PendingOAuth),
    OpenAi(openai::PendingDevice),
    XaiDevice(xai::PendingDevice),
    XaiBrowser(xai::PendingBrowser),
    Copilot(copilot::PendingDevice),
    ApiKey,
}

impl fmt::Debug for PendingLogin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PendingLogin")
            .field("request", &self.request)
            .field("challenge", &self.challenge)
            .finish_non_exhaustive()
    }
}

/// Starts `request`: asks the provider for a device code, or prepares the
/// authorization URL and, with [`LoginOptions::loopback`], its listener.
pub fn begin(request: LoginRequest, options: &LoginOptions) -> Result<PendingLogin, AgentError> {
    if request.notice().is_some() && !options.notice_accepted {
        return Err(config_error(NOTICE_NOT_ACCEPTED));
    }
    let (challenge, flow) = match &request {
        LoginRequest::Subscription(Subscription::Anthropic) => {
            let (challenge, pending) = anthropic_auth::begin(options.loopback)?;
            (challenge, Flow::Anthropic(pending))
        }
        LoginRequest::Subscription(Subscription::OpenAi) => {
            let (challenge, pending) = openai::begin()?;
            (challenge, Flow::OpenAi(pending))
        }
        LoginRequest::Subscription(Subscription::Xai(XaiMethod::Device)) => {
            let (challenge, pending) = xai::begin_device()?;
            (challenge, Flow::XaiDevice(pending))
        }
        LoginRequest::Subscription(Subscription::Xai(XaiMethod::Browser)) => {
            let (challenge, pending) = xai::begin_browser(options.loopback)?;
            (challenge, Flow::XaiBrowser(pending))
        }
        LoginRequest::Subscription(Subscription::Copilot(account)) => {
            let (challenge, pending) = copilot::begin(account.clone())?;
            (challenge, Flow::Copilot(pending))
        }
        LoginRequest::ApiKey { provider } => (
            Challenge::ApiKey {
                env_hint: resolve_api_key_env(provider, ProvidersConfig::load().get(provider)),
            },
            Flow::ApiKey,
        ),
    };
    Ok(PendingLogin {
        request,
        challenge,
        flow,
    })
}

impl PendingLogin {
    pub fn request(&self) -> &LoginRequest {
        &self.request
    }

    pub fn challenge(&self) -> &Challenge {
        &self.challenge
    }

    /// Completes the login with `input`, blocking while it waits. A pasted
    /// answer that fails leaves the login pending, so the user can paste
    /// again until it expires.
    pub fn finish(
        &self,
        input: LoginInput,
        cancel: &LoginCancel,
    ) -> Result<FinishedLogin, AgentError> {
        let credential = match (&self.flow, input) {
            (Flow::Anthropic(pending), input) => {
                anthropic_auth::finish(pending, Redirect::from_input(input)?, cancel)?
            }
            (Flow::XaiBrowser(pending), input) => {
                return xai::finish_browser(pending, Redirect::from_input(input)?, cancel);
            }
            (Flow::XaiDevice(pending), LoginInput::Wait) => {
                return xai::finish_device(pending, cancel);
            }
            (Flow::OpenAi(pending), LoginInput::Wait) => openai::finish(pending, cancel)?,
            (Flow::Copilot(pending), LoginInput::Wait) => copilot::finish(pending, cancel)?,
            (Flow::ApiKey, LoginInput::ApiKey(key)) => api_key_credential(&key)?,
            _ => return Err(config_error(WRONG_INPUT)),
        };
        Ok(FinishedLogin {
            credential,
            catalog: None,
        })
    }
}

fn api_key_credential(key: &str) -> Result<LoginCredential, AgentError> {
    let key = key.trim();
    if key.is_empty() {
        return Err(config_error(EMPTY_API_KEY));
    }
    if key.len() > MAX_API_KEY_BYTES {
        return Err(config_error(API_KEY_TOO_LONG));
    }
    if key.chars().any(char::is_control) {
        return Err(config_error(API_KEY_CONTROL_CHARACTER));
    }
    Ok(LoginCredential {
        secret: StoredSecret::ApiKey(ProviderCredentials {
            api_key: key.to_owned(),
            host: None,
        }),
        identity: AccountIdentity::default(),
    })
}

pub(crate) fn config_error(message: impl Into<String>) -> AgentError {
    AgentError::Config {
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use caudra_storage::auth::OAuthTokens;
    use test_case::test_case;

    use super::*;

    const EXPIRED: &str = "expired";
    const INTERVAL: Duration = Duration::from_secs(5);
    const LIFETIME: Duration = Duration::from_secs(60);
    const LONG_WAIT: Duration = Duration::from_secs(3600);
    const API_KEY: &str = "sk-test-key";
    const PROVIDER: &str = "openrouter";
    const CANARY: &str = "canary-6f1d";
    const VERIFICATION_URI: &str = "https://auth.example/device";
    const REDIRECT_URI: &str = "http://127.0.0.1:1455/callback";

    /// A clock that only `wait` moves.
    struct FakeClock {
        start: Instant,
        elapsed: Cell<Duration>,
    }

    impl FakeClock {
        fn new() -> Self {
            Self {
                start: Instant::now(),
                elapsed: Cell::new(Duration::ZERO),
            }
        }

        fn polling(&self) -> DevicePolling {
            DevicePolling {
                deadline: self.start + LIFETIME,
                interval: INTERVAL,
                margin: Duration::ZERO,
            }
        }
    }

    impl LoginClock for FakeClock {
        fn now(&self) -> Instant {
            self.start + self.elapsed.get()
        }

        fn wait(&self, duration: Duration, _cancel: &LoginCancel) {
            self.elapsed.set(self.elapsed.get() + duration);
        }
    }

    fn message(error: AgentError) -> String {
        match error {
            AgentError::Config { message } => message,
            other => panic!("unexpected error: {other:?}"),
        }
    }

    fn api_key_login() -> PendingLogin {
        begin(
            LoginRequest::ApiKey {
                provider: PROVIDER.into(),
            },
            &LoginOptions::default(),
        )
        .unwrap()
    }

    #[test]
    fn cancelling_stops_polling() {
        let clock = FakeClock::new();
        let cancel = LoginCancel::default();
        let polls = Cell::new(0);

        let result = poll_device(&clock, &cancel, clock.polling(), EXPIRED, |_| {
            polls.set(polls.get() + 1);
            if polls.get() == 2 {
                cancel.cancel();
            }
            Ok(Poll::<()>::Pending)
        });

        assert!(matches!(result, Err(AgentError::Cancelled)));
        assert_eq!(polls.get(), 2);
    }

    #[test]
    fn polling_ends_when_the_device_code_expires() {
        let clock = FakeClock::new();
        let polls = Cell::new(0);

        let error = poll_device(
            &clock,
            &LoginCancel::default(),
            clock.polling(),
            EXPIRED,
            |_| {
                polls.set(polls.get() + 1);
                Ok(Poll::<()>::Pending)
            },
        )
        .unwrap_err();

        assert_eq!(message(error), EXPIRED);
        assert_eq!(
            polls.get(),
            LIFETIME.div_duration_f64(INTERVAL) as usize - 1
        );
        assert_eq!(clock.now(), clock.start + LIFETIME);
    }

    #[test]
    fn slow_down_stretches_every_later_wait() {
        let clock = FakeClock::new();
        let slower = INTERVAL * 2;
        let seen = Cell::new(Vec::new());

        poll_device(
            &clock,
            &LoginCancel::default(),
            clock.polling(),
            EXPIRED,
            |interval| {
                let mut intervals = seen.take();
                intervals.push(interval);
                let done = intervals.len() == 3;
                seen.set(intervals);
                Ok(if done {
                    Poll::Ready(())
                } else {
                    Poll::SlowDown(slower)
                })
            },
        )
        .unwrap();

        assert_eq!(seen.take(), [INTERVAL, slower, slower]);
        assert_eq!(clock.now(), clock.start + INTERVAL + slower * 2);
    }

    #[test]
    fn a_cancelled_wait_returns_at_once() {
        let cancel = LoginCancel::default();
        cancel.cancel();
        let started = Instant::now();

        cancel.wait(LONG_WAIT);

        assert!(started.elapsed() < LONG_WAIT);
        assert!(cancel.is_cancelled());
    }

    #[test]
    fn a_login_with_a_notice_needs_it_accepted() {
        let request = LoginRequest::Subscription(Subscription::Anthropic);
        assert_eq!(request.notice(), Some(ANTHROPIC_NOTICE));

        let error = begin(request, &LoginOptions::default()).unwrap_err();

        assert_eq!(message(error), NOTICE_NOT_ACCEPTED);
    }

    #[test]
    fn debug_never_shows_the_pkce_verifier() {
        let pending = begin(
            LoginRequest::Subscription(Subscription::Anthropic),
            &LoginOptions {
                loopback: false,
                notice_accepted: true,
            },
        )
        .unwrap();
        let Flow::Anthropic(flow) = &pending.flow else {
            panic!("expected an Anthropic login");
        };

        let shown = format!("{pending:?}");

        assert!(!shown.contains(&flow.verifier), "{shown}");
        assert!(matches!(pending.challenge(), Challenge::Paste { .. }));
    }

    #[test]
    fn pending_logins_can_be_shared_across_threads() {
        fn shareable<T: Send + Sync>() {}
        shareable::<PendingLogin>();
        shareable::<LoginCancel>();
    }

    #[test_case(LoginInput::Wait ; "wait")]
    #[test_case(LoginInput::Pasted(API_KEY.into()) ; "pasted")]
    fn an_api_key_login_takes_only_a_key(input: LoginInput) {
        let error = api_key_login()
            .finish(input, &LoginCancel::default())
            .err()
            .unwrap();

        assert_eq!(message(error), WRONG_INPUT);
    }

    #[test]
    fn an_api_key_is_trimmed_and_stored_without_identity() {
        let finished = api_key_login()
            .finish(
                LoginInput::ApiKey(format!("  {API_KEY}\n")),
                &LoginCancel::default(),
            )
            .unwrap();

        assert_eq!(
            finished.credential,
            LoginCredential {
                secret: StoredSecret::ApiKey(ProviderCredentials {
                    api_key: API_KEY.into(),
                    host: None,
                }),
                identity: AccountIdentity::default(),
            }
        );
        assert!(finished.catalog.is_none());
    }

    #[test_case(" \n", EMPTY_API_KEY ; "blank")]
    #[test_case("sk-\u{7}bell", API_KEY_CONTROL_CHARACTER ; "control_character")]
    #[test_case("sk-two\nlines", API_KEY_CONTROL_CHARACTER ; "inner_newline")]
    fn malformed_api_keys_are_refused(key: &str, expected: &str) {
        let error = api_key_credential(key).unwrap_err();

        assert_eq!(message(error), expected);
    }

    #[test]
    fn oversized_api_keys_are_refused() {
        let error = api_key_credential(&"k".repeat(MAX_API_KEY_BYTES + 1)).unwrap_err();

        assert_eq!(message(error), API_KEY_TOO_LONG);
    }

    #[test]
    fn api_key_challenge_names_the_variable_it_reads() {
        assert!(matches!(
            api_key_login().challenge(),
            Challenge::ApiKey { env_hint } if env_hint == "OPENROUTER_API_KEY"
        ));
    }

    #[test]
    fn no_debug_print_shows_a_secret() {
        let signed_in = AccountIdentity {
            subject: Some(CANARY.into()),
            email: Some(CANARY.into()),
            ..AccountIdentity::default()
        };
        let credentials = [
            LoginCredential {
                secret: StoredSecret::OAuth(OAuthTokens {
                    access: CANARY.into(),
                    refresh: CANARY.into(),
                    expires: 0,
                    account_id: Some(CANARY.into()),
                }),
                identity: signed_in.clone(),
            },
            LoginCredential {
                secret: StoredSecret::ApiKey(ProviderCredentials {
                    api_key: CANARY.into(),
                    host: None,
                }),
                identity: signed_in,
            },
        ];
        let challenges = [
            Challenge::DeviceCode {
                verification_uri: VERIFICATION_URI.into(),
                user_code: CANARY.into(),
                expires_at: SystemTime::UNIX_EPOCH,
                interval: INTERVAL,
            },
            Challenge::Paste {
                authorize_url: format!("{VERIFICATION_URI}?state={CANARY}"),
                redirect_uri: REDIRECT_URI.into(),
                expires_at: SystemTime::UNIX_EPOCH,
            },
        ];
        let pending = challenges.clone().map(|challenge| PendingLogin {
            request: LoginRequest::ApiKey {
                provider: PROVIDER.into(),
            },
            challenge,
            flow: Flow::ApiKey,
        });
        let finished = credentials.clone().map(|credential| FinishedLogin {
            credential,
            catalog: None,
        });
        let inputs = [
            LoginInput::Pasted(CANARY.into()),
            LoginInput::ApiKey(CANARY.into()),
        ];
        for text in [
            format!("{credentials:?}"),
            format!("{finished:?}"),
            format!("{challenges:?}"),
            format!("{pending:?}"),
            format!("{inputs:?}"),
        ] {
            assert!(!text.contains(CANARY), "{text}");
        }
    }
}
