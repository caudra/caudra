//! Logins that need no terminal. [`begin`] returns the challenge to show the
//! user, and [`PendingLogin::finish`] completes it with what the user did.
//! The secrets a login holds while it waits (the PKCE verifier, the device
//! code) stay in the [`PendingLogin`] of the process that began it, so only
//! that process can finish it.
//!
//! A login is pending until one [`PendingLogin::finish`] claims it. It then
//! ends done, cancelled, expired or failed, or goes back to pending after an
//! answer the user can correct ([`LoginError::is_retryable`]). Ending drops
//! the login's secrets and its loopback listener.

mod error;
pub mod terminal;

use std::fmt;
use std::mem;
use std::sync::mpsc::Receiver;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use caudra_config::providers::{ProvidersConfig, provider_key_env};
use caudra_storage::auth::ProviderCredentials;
use caudra_storage::provider_accounts::{AccountIdentity, StoredSecret};

pub use error::{LoginError, LoginErrorKind};

use super::LoginCredential;
use crate::providers::anthropic::{self, auth as anthropic_auth};
use crate::providers::copilot::auth::{self as copilot, CopilotAccount};
use crate::providers::openai::auth as openai;
use crate::providers::xai::auth as xai;

const MAX_API_KEY_BYTES: usize = 8 * 1024;
const API_KEY_LIFETIME: Duration = Duration::from_secs(10 * 60);
/// The longest one request of a device poll blocks, which bounds how late a
/// cancel lands.
pub(crate) const POLL_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const ANTHROPIC_NOTICE: &str = "Anthropic subscription OAuth uses Claude Code's public client registration.\nThis may conflict with Anthropic's terms for Claude subscriptions.";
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

#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// at this machine's terminal does. Without it nothing listens, and the
    /// user pastes the redirect back.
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
    ApiKey {
        env_hint: String,
        expires_at: SystemTime,
    },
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
            Self::ApiKey {
                env_hint,
                expires_at,
            } => formatter
                .debug_struct("ApiKey")
                .field("env_hint", env_hint)
                .field("expires_at", expires_at)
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
    ApiKey(String),
}

impl fmt::Debug for LoginInput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wait => formatter.write_str("Wait"),
            Self::Pasted(_) => formatter.debug_tuple("Pasted").field(&REDACTED).finish(),
            Self::ApiKey(_) => formatter.debug_tuple("ApiKey").field(&REDACTED).finish(),
        }
    }
}

/// Lines a user pastes at a terminal while the loopback listener waits. A
/// line that does not complete the login goes to `rejected`, and the wait
/// goes on.
pub(crate) struct PastedLines {
    lines: Receiver<String>,
    rejected: Box<dyn FnMut(&LoginError)>,
}

impl PastedLines {
    pub(crate) fn new(
        lines: Receiver<String>,
        rejected: impl FnMut(&LoginError) + 'static,
    ) -> Self {
        Self {
            lines,
            rejected: Box::new(rejected),
        }
    }

    pub(crate) fn next(&self) -> Option<String> {
        self.lines.try_recv().ok()
    }

    pub(crate) fn reject(&mut self, error: &LoginError) {
        (self.rejected)(error);
    }
}

/// How a browser login gets its redirect back.
pub(crate) enum Redirect {
    Callback,
    Pasted(String),
    Lines(PastedLines),
}

/// What an attempt at finishing a login answers with: a caller's input, or
/// the lines pasted at a terminal.
enum Answer {
    Input(LoginInput),
    Lines(PastedLines),
}

impl Answer {
    fn into_redirect(self) -> Result<Redirect, LoginError> {
        match self {
            Self::Input(LoginInput::Wait) => Ok(Redirect::Callback),
            Self::Input(LoginInput::Pasted(pasted)) => Ok(Redirect::Pasted(pasted)),
            Self::Input(LoginInput::ApiKey(_)) => Err(LoginErrorKind::WrongInput.into()),
            Self::Lines(lines) => Ok(Redirect::Lines(lines)),
        }
    }
}

/// Stops a login that is waiting, from any thread.
#[derive(Debug, Default)]
pub(crate) struct LoginCancel {
    cancelled: Mutex<bool>,
    wake: Condvar,
}

impl LoginCancel {
    pub(crate) fn cancel(&self) {
        *self
            .cancelled
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = true;
        self.wake.notify_all();
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        *self
            .cancelled
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Fails once the login is cancelled: checked before each exchange and
    /// after each blocking call.
    pub(crate) fn check(&self) -> Result<(), LoginError> {
        if self.is_cancelled() {
            return Err(LoginErrorKind::Cancelled.into());
        }
        Ok(())
    }

    /// Waits `duration`, or less when the login is cancelled meanwhile.
    pub(crate) fn wait(&self, duration: Duration) {
        let guard = self
            .cancelled
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        drop(
            self.wake
                .wait_timeout_while(guard, duration, |cancelled| !*cancelled)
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
/// ready, fails, the deadline passes, or the login is cancelled. A cancel
/// while a poll is out discards whatever it brings back.
pub(crate) fn poll_device<T>(
    clock: &impl LoginClock,
    cancel: &LoginCancel,
    polling: DevicePolling,
    mut poll: impl FnMut(Duration) -> Result<Poll<T>, LoginError>,
) -> Result<T, LoginError> {
    let mut interval = polling.interval;
    loop {
        let remaining = polling.deadline.saturating_duration_since(clock.now());
        if remaining.is_zero() {
            return Err(LoginErrorKind::Expired.into());
        }
        clock.wait((interval + polling.margin).min(remaining), cancel);
        cancel.check()?;
        if clock.now() >= polling.deadline {
            return Err(LoginErrorKind::Expired.into());
        }
        let answer = poll(interval);
        cancel.check()?;
        match answer? {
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

/// A login completed but not stored yet; `provider_accounts::save_login` stores it.
#[derive(Debug)]
pub struct FinishedLogin {
    pub credential: LoginCredential,
    /// How refreshing the provider's model catalog went, for a provider that
    /// refreshes it on login.
    pub catalog: Option<CatalogRefresh>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogRefresh {
    Loaded(usize),
    /// The catalog could not be read, so the curated list stays in use.
    Fallback,
}

/// Where a [`PendingLogin`] stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginState {
    /// Waiting for [`PendingLogin::finish`].
    Pending,
    /// One [`PendingLogin::finish`] is running.
    InProgress,
    /// A [`PendingLogin::finish`] returned the credential.
    Done,
    Cancelled,
    Expired,
    /// The provider refused, or the login broke in a way another answer
    /// cannot mend.
    Failed,
}

/// A begun login. Its `Debug` shows the request and the challenge only.
pub struct PendingLogin {
    request: LoginRequest,
    challenge: Challenge,
    deadline: Instant,
    phase: Mutex<Phase>,
    cancel: LoginCancel,
}

enum Phase {
    Pending(Flow),
    InProgress,
    Done,
    Cancelled,
    Expired,
    Failed,
}

impl Phase {
    fn state(&self) -> LoginState {
        match self {
            Self::Pending(_) => LoginState::Pending,
            Self::InProgress => LoginState::InProgress,
            Self::Done => LoginState::Done,
            Self::Cancelled => LoginState::Cancelled,
            Self::Expired => LoginState::Expired,
            Self::Failed => LoginState::Failed,
        }
    }

    /// Why a login in this phase takes no answer.
    fn refusal(&self) -> LoginErrorKind {
        match self {
            Self::Pending(_) | Self::InProgress => LoginErrorKind::Busy,
            Self::Done | Self::Failed => LoginErrorKind::AlreadyFinished,
            Self::Cancelled => LoginErrorKind::Cancelled,
            Self::Expired => LoginErrorKind::Expired,
        }
    }
}

enum Flow {
    Anthropic(anthropic_auth::PendingOAuth),
    OpenAi(openai::PendingDevice),
    XaiDevice(xai::PendingDevice),
    XaiBrowser(xai::PendingBrowser),
    Copilot(copilot::PendingDevice),
    ApiKey { deadline: Instant },
}

impl Flow {
    fn deadline(&self) -> Instant {
        match self {
            Self::Anthropic(pending) => pending.deadline,
            Self::OpenAi(pending) => pending.deadline,
            Self::XaiDevice(pending) => pending.deadline,
            Self::XaiBrowser(pending) => pending.deadline,
            Self::Copilot(pending) => pending.deadline,
            Self::ApiKey { deadline } => *deadline,
        }
    }

    fn finish(&self, answer: Answer, cancel: &LoginCancel) -> Result<FinishedLogin, LoginError> {
        let credential = match (self, answer) {
            (Self::Anthropic(pending), answer) => {
                anthropic_auth::finish(pending, answer.into_redirect()?, cancel)?
            }
            (Self::XaiBrowser(pending), answer) => {
                return xai::finish_browser(pending, answer.into_redirect()?, cancel);
            }
            (Self::XaiDevice(pending), Answer::Input(LoginInput::Wait)) => {
                return xai::finish_device(pending, cancel);
            }
            (Self::OpenAi(pending), Answer::Input(LoginInput::Wait)) => {
                openai::finish(pending, cancel)?
            }
            (Self::Copilot(pending), Answer::Input(LoginInput::Wait)) => {
                copilot::finish(pending, cancel)?
            }
            (Self::ApiKey { .. }, Answer::Input(LoginInput::ApiKey(key))) => {
                api_key_credential(&key)?
            }
            _ => return Err(LoginErrorKind::WrongInput.into()),
        };
        Ok(FinishedLogin {
            credential,
            catalog: None,
        })
    }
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
pub fn begin(request: LoginRequest, options: &LoginOptions) -> Result<PendingLogin, LoginError> {
    if request.notice().is_some() && !options.notice_accepted {
        return Err(LoginErrorKind::NoticeNotAccepted.into());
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
        LoginRequest::ApiKey { provider } => {
            let (deadline, expires_at) = expiry(API_KEY_LIFETIME);
            let env_hint = provider_key_env(provider, ProvidersConfig::load().get(provider))
                .unwrap_or_default();
            (
                Challenge::ApiKey {
                    env_hint,
                    expires_at,
                },
                Flow::ApiKey { deadline },
            )
        }
    };
    Ok(PendingLogin {
        request,
        challenge,
        deadline: flow.deadline(),
        phase: Mutex::new(Phase::Pending(flow)),
        cancel: LoginCancel::default(),
    })
}

impl PendingLogin {
    pub fn request(&self) -> &LoginRequest {
        &self.request
    }

    pub fn challenge(&self) -> &Challenge {
        &self.challenge
    }

    /// Where the login stands. A pending login past its deadline expires
    /// here, which drops its listener.
    pub fn state(&self) -> LoginState {
        let mut phase = self.phase();
        self.expire(&mut phase);
        phase.state()
    }

    /// Completes the login with `input`, blocking while it waits. One call
    /// runs at a time: another one meanwhile fails with
    /// [`LoginErrorKind::Busy`]. An answer the user can correct leaves the
    /// login pending until it expires. Once the login has ended, every call
    /// fails without reaching the provider: with
    /// [`LoginErrorKind::AlreadyFinished`] after a success or a failure, and
    /// with `Cancelled` or `Expired` after those.
    pub fn finish(&self, input: LoginInput) -> Result<FinishedLogin, LoginError> {
        self.attempt(Answer::Input(input))
    }

    /// Ends the login and wakes a [`PendingLogin::finish`] that waits. A
    /// finish that is running returns [`LoginErrorKind::Cancelled`] rather
    /// than a credential, however far it got. Answers `false` only when the
    /// login already returned its credential, which its caller then holds.
    pub fn cancel(&self) -> bool {
        let mut phase = self.phase();
        match *phase {
            Phase::Done => return false,
            Phase::Pending(_) | Phase::InProgress => *phase = Phase::Cancelled,
            Phase::Cancelled | Phase::Expired | Phase::Failed => {}
        }
        drop(phase);
        self.cancel.cancel();
        true
    }

    fn attempt(&self, answer: Answer) -> Result<FinishedLogin, LoginError> {
        let flow = self.claim()?;
        let outcome = flow.finish(answer, &self.cancel);
        self.settle(flow, outcome)
    }

    fn phase(&self) -> MutexGuard<'_, Phase> {
        self.phase.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn expire(&self, phase: &mut Phase) {
        if matches!(phase, Phase::Pending(_)) && Instant::now() >= self.deadline {
            *phase = Phase::Expired;
        }
    }

    fn claim(&self) -> Result<Flow, LoginError> {
        let mut phase = self.phase();
        self.expire(&mut phase);
        match mem::replace(&mut *phase, Phase::InProgress) {
            Phase::Pending(flow) => Ok(flow),
            ended => {
                let refusal = ended.refusal();
                *phase = ended;
                Err(refusal.into())
            }
        }
    }

    /// Ends the attempt that claimed `flow`. A cancel that came first wins
    /// over its outcome.
    fn settle(
        &self,
        flow: Flow,
        outcome: Result<FinishedLogin, LoginError>,
    ) -> Result<FinishedLogin, LoginError> {
        let mut phase = self.phase();
        if !matches!(*phase, Phase::InProgress) {
            return Err(LoginErrorKind::Cancelled.into());
        }
        *phase = match &outcome {
            Ok(_) => Phase::Done,
            Err(error) if error.is_retryable() => Phase::Pending(flow),
            Err(error) => match error.kind() {
                LoginErrorKind::Cancelled => Phase::Cancelled,
                LoginErrorKind::Expired => Phase::Expired,
                _ => Phase::Failed,
            },
        };
        outcome
    }
}

fn api_key_credential(key: &str) -> Result<LoginCredential, LoginError> {
    let key = key.trim();
    if key.is_empty() {
        return Err(LoginErrorKind::EmptyApiKey.into());
    }
    if key.len() > MAX_API_KEY_BYTES {
        return Err(LoginErrorKind::ApiKeyTooLong.into());
    }
    if key.chars().any(char::is_control) {
        return Err(LoginErrorKind::ApiKeyControlCharacter.into());
    }
    Ok(LoginCredential {
        secret: StoredSecret::ApiKey(ProviderCredentials {
            api_key: key.to_owned(),
            host: None,
            origin: None,
        }),
        identity: AccountIdentity::default(),
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io::{self, Write};
    use std::net::{Ipv4Addr, TcpStream};
    use std::sync::{Arc, mpsc};
    use std::thread;

    use caudra_storage::auth::OAuthTokens;
    use test_case::test_case;
    use url::Url;

    use super::*;

    const INTERVAL: Duration = Duration::from_secs(5);
    const LIFETIME: Duration = Duration::from_secs(60);
    const LONG_WAIT: Duration = Duration::from_secs(3600);
    /// How long a test waits on another thread before it fails.
    const FAILURE_BOUND: Duration = Duration::from_secs(10);
    const API_KEY: &str = "sk-test-key";
    const PROVIDER: &str = "openrouter";
    const CANARY: &str = "canary-6f1d";
    const VERIFICATION_URI: &str = "https://auth.example/device";
    const REDIRECT_URI: &str = "http://127.0.0.1:1455/callback";
    const STRAY_REQUEST: &str = "GET /elsewhere HTTP/1.1\r\n\r\n";
    const NOT_FOUND: &str = "HTTP/1.1 404";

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

    fn kind<T>(result: Result<T, LoginError>) -> LoginErrorKind {
        match result {
            Ok(_) => panic!("expected an error"),
            Err(error) => error.kind().clone(),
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

    fn api_key_login_until(deadline: Instant) -> PendingLogin {
        PendingLogin {
            request: LoginRequest::ApiKey {
                provider: PROVIDER.into(),
            },
            challenge: Challenge::ApiKey {
                env_hint: PROVIDER.into(),
                expires_at: SystemTime::UNIX_EPOCH,
            },
            deadline,
            phase: Mutex::new(Phase::Pending(Flow::ApiKey { deadline })),
            cancel: LoginCancel::default(),
        }
    }

    fn anthropic_login(loopback: bool) -> PendingLogin {
        begin(
            LoginRequest::Subscription(Subscription::Anthropic),
            &LoginOptions {
                loopback,
                notice_accepted: true,
            },
        )
        .unwrap()
    }

    fn redirect_uri(login: &PendingLogin) -> &str {
        let Challenge::Paste { redirect_uri, .. } = login.challenge() else {
            panic!("expected a browser login");
        };
        redirect_uri
    }

    fn redirect_port(login: &PendingLogin) -> u16 {
        Url::parse(redirect_uri(login)).unwrap().port().unwrap()
    }

    fn key(key: &str) -> LoginInput {
        LoginInput::ApiKey(key.into())
    }

    #[test]
    fn cancelling_stops_polling() {
        let clock = FakeClock::new();
        let cancel = LoginCancel::default();
        let polls = Cell::new(0);

        let result = poll_device(&clock, &cancel, clock.polling(), |_| {
            polls.set(polls.get() + 1);
            if polls.get() == 2 {
                cancel.cancel();
            }
            Ok(Poll::<()>::Pending)
        });

        assert_eq!(kind(result), LoginErrorKind::Cancelled);
        assert_eq!(polls.get(), 2);
    }

    #[test]
    fn a_cancel_during_a_poll_discards_its_answer() {
        let cancel = LoginCancel::default();
        let (in_flight, polling) = mpsc::channel();
        let (release, released) = mpsc::channel();

        let result = thread::scope(|scope| {
            let cancel = &cancel;
            let poller = scope.spawn(move || {
                let clock = FakeClock::new();
                poll_device(&clock, cancel, clock.polling(), |_| {
                    in_flight.send(()).unwrap();
                    released.recv().unwrap();
                    Ok(Poll::Ready(()))
                })
            });
            polling.recv_timeout(FAILURE_BOUND).unwrap();
            cancel.cancel();
            release.send(()).unwrap();
            poller.join().unwrap()
        });

        assert_eq!(kind(result), LoginErrorKind::Cancelled);
    }

    #[test]
    fn polling_ends_when_the_device_code_expires() {
        let clock = FakeClock::new();
        let polls = Cell::new(0);

        let result = poll_device(&clock, &LoginCancel::default(), clock.polling(), |_| {
            polls.set(polls.get() + 1);
            Ok(Poll::<()>::Pending)
        });

        assert_eq!(kind(result), LoginErrorKind::Expired);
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
    fn a_waiting_finish_refuses_a_second_one_and_ends_on_cancel() {
        let login = Arc::new(anthropic_login(true));
        let (done, finished) = mpsc::channel();
        let waiting = Arc::clone(&login);
        thread::spawn(move || done.send(kind(waiting.finish(LoginInput::Wait))));
        let mut stray = TcpStream::connect((Ipv4Addr::LOCALHOST, redirect_port(&login))).unwrap();
        stray.set_read_timeout(Some(FAILURE_BOUND)).unwrap();
        stray.write_all(STRAY_REQUEST.as_bytes()).unwrap();
        assert!(io::read_to_string(stray).unwrap().starts_with(NOT_FOUND));

        assert_eq!(login.state(), LoginState::InProgress);
        assert_eq!(kind(login.finish(LoginInput::Wait)), LoginErrorKind::Busy);
        assert!(login.cancel());

        assert_eq!(
            finished.recv_timeout(FAILURE_BOUND).unwrap(),
            LoginErrorKind::Cancelled
        );
        assert_eq!(login.state(), LoginState::Cancelled);
    }

    #[test]
    fn cancelling_releases_the_listener() {
        let login = anthropic_login(true);
        let address = (Ipv4Addr::LOCALHOST, redirect_port(&login));
        TcpStream::connect(address).unwrap();

        assert!(login.cancel());

        assert!(TcpStream::connect(address).is_err());
        assert_eq!(
            kind(login.finish(LoginInput::Wait)),
            LoginErrorKind::Cancelled
        );
    }

    #[test]
    fn a_paste_only_login_listens_on_nothing() {
        let login = anthropic_login(false);

        assert_eq!(redirect_uri(&login), anthropic_auth::PASTE_REDIRECT_URI);
        assert_eq!(
            kind(login.finish(LoginInput::Wait)),
            LoginErrorKind::NoCallbackListener
        );
        assert_eq!(login.state(), LoginState::Pending);
    }

    #[test]
    fn a_second_finish_while_one_runs_is_busy() {
        let login = api_key_login();
        let flow = login.claim().unwrap();

        assert_eq!(kind(login.finish(key(API_KEY))), LoginErrorKind::Busy);

        let outcome = flow.finish(Answer::Input(key(API_KEY)), &login.cancel);
        assert!(login.settle(flow, outcome).is_ok());
        assert_eq!(login.state(), LoginState::Done);
    }

    #[test]
    fn a_cancel_wins_over_an_answer_that_lands_after_it() {
        let login = api_key_login();
        let flow = login.claim().unwrap();
        assert!(login.cancel());

        let outcome = flow.finish(Answer::Input(key(API_KEY)), &login.cancel);
        assert!(outcome.is_ok());

        assert_eq!(kind(login.settle(flow, outcome)), LoginErrorKind::Cancelled);
        assert_eq!(login.state(), LoginState::Cancelled);
        assert_eq!(kind(login.finish(key(API_KEY))), LoginErrorKind::Cancelled);
    }

    #[test]
    fn a_finished_login_never_finishes_again() {
        let login = api_key_login();
        login.finish(key(API_KEY)).unwrap();

        assert_eq!(
            kind(login.finish(key(API_KEY))),
            LoginErrorKind::AlreadyFinished
        );
        assert!(!login.cancel());
        assert_eq!(login.state(), LoginState::Done);
    }

    #[test]
    fn a_failed_login_takes_no_more_answers() {
        let login = api_key_login();
        let flow = login.claim().unwrap();

        let denied = login.settle(flow, Err(LoginErrorKind::Denied.into()));

        assert_eq!(kind(denied), LoginErrorKind::Denied);
        assert_eq!(login.state(), LoginState::Failed);
        assert_eq!(
            kind(login.finish(key(API_KEY))),
            LoginErrorKind::AlreadyFinished
        );
    }

    #[test]
    fn a_malformed_key_leaves_the_login_pending() {
        let login = api_key_login();

        assert_eq!(kind(login.finish(key(" "))), LoginErrorKind::EmptyApiKey);
        assert_eq!(login.state(), LoginState::Pending);

        login.finish(key(API_KEY)).unwrap();
        assert_eq!(login.state(), LoginState::Done);
    }

    #[test]
    fn an_expired_login_takes_no_answer() {
        let login = api_key_login_until(Instant::now());

        assert_eq!(kind(login.finish(key(API_KEY))), LoginErrorKind::Expired);
        assert_eq!(login.state(), LoginState::Expired);
    }

    #[test]
    fn an_api_key_challenge_expires() {
        let Challenge::ApiKey { expires_at, .. } = api_key_login().challenge().clone() else {
            panic!("expected an API key challenge");
        };

        assert!(expires_at > SystemTime::now());
    }

    #[test_case(CANARY ; "not_a_redirect")]
    #[test_case(&format!("code={CANARY}&state={CANARY}") ; "foreign_state")]
    #[test_case(&format!("{CANARY}#{CANARY}") ; "foreign_code_and_state")]
    fn a_refused_paste_is_never_echoed(pasted: &str) {
        let login = anthropic_login(false);

        let error = login
            .finish(LoginInput::Pasted(pasted.into()))
            .err()
            .unwrap();

        assert!(error.is_retryable());
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(!text.contains(CANARY), "{text}");
        }
    }

    #[test]
    fn a_login_with_a_notice_needs_it_accepted() {
        let request = LoginRequest::Subscription(Subscription::Anthropic);
        assert_eq!(request.notice(), Some(ANTHROPIC_NOTICE));

        let result = begin(request, &LoginOptions::default());

        assert_eq!(kind(result), LoginErrorKind::NoticeNotAccepted);
    }

    #[test]
    fn debug_never_shows_the_pkce_verifier() {
        let pending = anthropic_login(false);
        let shown = format!("{pending:?}");

        let Phase::Pending(Flow::Anthropic(flow)) = &*pending.phase() else {
            panic!("expected an Anthropic login");
        };
        assert!(!shown.contains(&flow.verifier), "{shown}");
        assert!(matches!(pending.challenge(), Challenge::Paste { .. }));
    }

    #[test]
    fn logins_can_be_shared_across_threads() {
        fn shareable<T: Send + Sync>() {}
        fn movable<T: Send>() {}
        shareable::<PendingLogin>();
        shareable::<LoginError>();
        movable::<LoginInput>();
    }

    #[test_case(LoginInput::Wait ; "wait")]
    #[test_case(LoginInput::Pasted(API_KEY.into()) ; "pasted")]
    fn an_api_key_login_takes_only_a_key(input: LoginInput) {
        let login = api_key_login();

        assert_eq!(kind(login.finish(input)), LoginErrorKind::WrongInput);
        assert_eq!(login.state(), LoginState::Pending);
    }

    #[test]
    fn an_api_key_is_trimmed_and_stored_without_identity() {
        let finished = api_key_login()
            .finish(key(&format!("  {API_KEY}\n")))
            .unwrap();

        assert_eq!(
            finished.credential,
            LoginCredential {
                secret: StoredSecret::ApiKey(ProviderCredentials {
                    api_key: API_KEY.into(),
                    host: None,
                    origin: None,
                }),
                identity: AccountIdentity::default(),
            }
        );
        assert!(finished.catalog.is_none());
    }

    #[test_case(" \n", LoginErrorKind::EmptyApiKey ; "blank")]
    #[test_case("sk-\u{7}bell", LoginErrorKind::ApiKeyControlCharacter ; "control_character")]
    #[test_case("sk-two\nlines", LoginErrorKind::ApiKeyControlCharacter ; "inner_newline")]
    fn malformed_api_keys_are_refused(key: &str, expected: LoginErrorKind) {
        assert_eq!(kind(api_key_credential(key)), expected);
    }

    #[test]
    fn oversized_api_keys_are_refused() {
        assert_eq!(
            kind(api_key_credential(&"k".repeat(MAX_API_KEY_BYTES + 1))),
            LoginErrorKind::ApiKeyTooLong
        );
    }

    #[test]
    fn api_key_challenge_names_the_variable_it_reads() {
        assert!(matches!(
            api_key_login().challenge(),
            Challenge::ApiKey { env_hint, .. } if env_hint == "OPENROUTER_API_KEY"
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
                    refresh_expires: None,
                    account_id: Some(CANARY.into()),
                }),
                identity: signed_in.clone(),
            },
            LoginCredential {
                secret: StoredSecret::ApiKey(ProviderCredentials {
                    api_key: CANARY.into(),
                    host: None,
                    origin: None,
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
            challenge,
            ..api_key_login_until(Instant::now())
        });
        let finished = credentials.clone().map(|credential| FinishedLogin {
            credential,
            catalog: None,
        });
        let inputs = [key(CANARY), LoginInput::Pasted(CANARY.into())];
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
