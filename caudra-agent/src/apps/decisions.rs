//! `ctx.decisions` in an agent process: one decision service per state directory for every app
//! call, built from the global `[decisions]` settings and the endpoint active now. No session runs
//! an app call, so the service books its spend as apps' and logs each call with the app and the
//! tool or trigger that asked.
//!
//! The process remembers, per state directory, the endpoint and key the engine last refused
//! (HTTP 401), for [`REFUSAL_MEMORY`]: a call through the same endpoint and key that answers
//! forgets it sooner, and one through another endpoint or key does not count it. [`readiness`]
//! reads it for apps' health, and [`generation`] moves whenever it changes. An engine that took
//! the key and refused access to the model (HTTP 403) fails that call alone.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use caudra_apps::health::{DecisionsCause, DecisionsReadiness};
use caudra_apps::{
    DecisionCall, DecisionCause, DecisionFailure, DecisionKind, FailureKind, HostFailure, Origin,
};
use caudra_config::decisions::{DecisionEndpoint, DecisionsConfig};
use caudra_config::named_endpoint::ApiKey;
use caudra_config::providers::ProvidersConfig;
use caudra_config::spaces::SpaceContext;
use caudra_decision::DecisionError;
use caudra_storage::StateDir;
use caudra_storage::spaces::ItemKind;
use futures_lite::future;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use smol::Timer;

use super::settings;
use crate::cancel::CancelToken;
use crate::decisions::script::{self, CallError, FORBIDDEN, UNAUTHORIZED, over_budget};
use crate::decisions::{
    DecisionContext, Decisions, DecisionsError, endpoint_api_key, resolve_active_decisions,
};

pub const NOT_CONFIGURED: &str = "no decision engine is set up: set one up on the web UI's Models page or with `caudra auth login --decision`; [decisions] in the global config sets how it is used";
pub const NO_STATE: &str = "decisions need the state directory, which this process has none of";
pub const NO_CREDENTIAL: &str =
    "the decision engine needs a key and none is saved: run `caudra auth login --decision`";
pub const KEY_REFUSED: &str =
    "the decision engine refused its key: save another with `caudra auth login --decision`";
pub const ACCESS_REFUSED: &str = "the decision engine took its key but refused access to the model, for the key's plan or region: choose another model or key on the Models page";
pub const OVER_BUDGET: &str = "the decision engine's quota or rate limit is spent";
/// How long the process counts the engine as refusing a key it refused once.
pub const REFUSAL_MEMORY: Duration = Duration::from_secs(10 * 60);
pub const TIMED_OUT: &str = "the decision call ran past the time its run had left";
pub const CANCELLED: &str = "the call was cancelled";
const NOT_CONFIGURED_TARGET: &str = "(not configured)";
const APP_META: &str = "app";
const TOOL_META: &str = "tool";
const TRIGGER_META: &str = "trigger";

static SERVICES: LazyLock<Mutex<HashMap<PathBuf, Built>>> = LazyLock::new(Mutex::default);
static REFUSED: LazyLock<Mutex<Refusals>> = LazyLock::new(Mutex::default);
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// An endpoint and the key it is asked with, digested so no key stays in memory twice.
type KeyPrint = [u8; 32];

/// What the engine of each state directory last refused: the [`KeyPrint`] it was asked with,
/// and when.
#[derive(Default)]
struct Refusals(HashMap<PathBuf, (KeyPrint, Instant)>);

impl Refusals {
    /// Whether the engine of `state` refused `key` within [`REFUSAL_MEMORY`] before `now`.
    fn refuses(&self, state: &PathBuf, key: &KeyPrint, now: Instant) -> bool {
        self.0.get(state).is_some_and(|(refused, at)| {
            refused == key && now.saturating_duration_since(*at) < REFUSAL_MEMORY
        })
    }

    /// Records that a call through `key` at `now` was refused, or answered. Whether what
    /// [`Self::refuses`] says changed.
    fn record(&mut self, state: &PathBuf, key: KeyPrint, refused: bool, now: Instant) -> bool {
        let before = self.refuses(state, &key, now);
        match refused {
            true => {
                self.0.insert(state.clone(), (key, now));
            }
            false
                if self
                    .0
                    .get(state)
                    .is_some_and(|(refused, _)| *refused == key) =>
            {
                self.0.remove(state);
            }
            false => {}
        }
        before != self.refuses(state, &key, now)
    }
}

/// A state directory's service, and the key it was built with.
#[derive(Clone)]
struct Built {
    decisions: Decisions,
    key: KeyPrint,
}

/// The active endpoint's config, and the key it is asked with now.
struct Resolved {
    config: DecisionsConfig,
    key: KeyPrint,
}

/// Where a publish says an app's decisions go: `-> <engine host>`, or `(not configured)`.
pub fn decisions_target() -> String {
    StateDir::resolve()
        .ok()
        .and_then(|state| {
            resolve_active_decisions(&settings().decisions, &state, ProvidersConfig::load).ok()
        })
        .and_then(|config| config.endpoint)
        .map_or_else(
            || NOT_CONFIGURED_TARGET.to_owned(),
            |endpoint| {
                format!(
                    "-> {}",
                    endpoint.base_url.host_str().unwrap_or(&endpoint.name)
                )
            },
        )
}

/// Whether `ctx.decisions` of an app of `state` could answer now, as far as this process knows
/// without asking the engine. Blocks.
pub fn readiness(state: &StateDir) -> DecisionsReadiness {
    match resolve(state) {
        Ok(resolved)
            if lock(&REFUSED).refuses(
                &state.path().to_path_buf(),
                &resolved.key,
                Instant::now(),
            ) =>
        {
            DecisionsReadiness::Unavailable(DecisionsCause::Refused)
        }
        Ok(_) => DecisionsReadiness::Ready,
        Err(failure) => DecisionsReadiness::Unavailable(match failure.cause {
            Some(DecisionCause::Credential) => DecisionsCause::Credential,
            _ => DecisionsCause::NotConfigured,
        }),
    }
}

/// Moves whenever the process learns the engine refused a key, or that it takes one again.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

/// Asks `call` of the apps' service of `state` in the space the app belongs to, remembering
/// whether the engine refused its key. Blocks.
pub(crate) fn decide(
    state: &StateDir,
    call: DecisionCall,
    cancel: &CancelToken,
) -> Result<Value, DecisionFailure> {
    let built = service(state)?;
    let space = SpaceContext::enter_home(state, ItemKind::App, &call.origin.app)
        .map_err(|refusal| HostFailure::new(FailureKind::Refused, refusal.to_string()))?;
    let answer = ask(&built.decisions.in_space(&space), call, cancel);
    let refused = match &answer {
        Ok(_) => false,
        Err(failure) if failure.cause == Some(DecisionCause::Refused) => true,
        Err(_) => return answer,
    };
    let changed = lock(&REFUSED).record(
        &state.path().to_path_buf(),
        built.key,
        refused,
        Instant::now(),
    );
    if changed {
        GENERATION.fetch_add(1, Ordering::Relaxed);
    }
    answer
}

/// The active endpoint of `state` and the key it is asked with now, or why there is none.
fn resolve(state: &StateDir) -> Result<Resolved, DecisionFailure> {
    let config = resolve_active_decisions(&settings().decisions, state, ProvidersConfig::load)
        .map_err(unavailable)?;
    let Some(endpoint) = config.endpoint.as_ref() else {
        return Err(failure(
            FailureKind::Unavailable,
            NOT_CONFIGURED,
            DecisionCause::NotConfigured,
        ));
    };
    let key = endpoint_api_key(endpoint, state).map_err(unavailable)?;
    if endpoint.expects_key() && key.is_none() {
        return Err(failure(
            FailureKind::Unavailable,
            NO_CREDENTIAL,
            DecisionCause::Credential,
        ));
    }
    let key = key_print(endpoint, key.as_ref());
    Ok(Resolved { config, key })
}

fn key_print(endpoint: &DecisionEndpoint, key: Option<&ApiKey>) -> KeyPrint {
    let mut digest = Sha256::new();
    for part in [
        endpoint.name.as_str(),
        endpoint.base_url.as_str(),
        key.map_or("", |key| key.value.as_str()),
    ] {
        digest.update(part.as_bytes());
        digest.update([0]);
    }
    digest.finalize().into()
}

/// The apps' service of `state` on the endpoint active now, built again when it or its key
/// changes.
fn service(state: &StateDir) -> Result<Built, DecisionFailure> {
    let Resolved { config, key } = resolve(state)?;
    let mut services = lock(&SERVICES);
    let path = state.path().to_path_buf();
    if let Some(running) = services
        .get(&path)
        .filter(|running| running.key == key && *running.decisions.config() == config)
    {
        return Ok(running.clone());
    }
    let built = Built {
        decisions: Decisions::new(config, state)
            .map_err(unavailable)?
            .for_apps(),
        key,
    };
    services.insert(path, built.clone());
    Ok(built)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Asks `call` of `decisions`, giving up when its time runs out or `cancel` fires. Blocks.
fn ask(
    decisions: &Decisions,
    call: DecisionCall,
    cancel: &CancelToken,
) -> Result<Value, DecisionFailure> {
    let context = DecisionContext {
        project: None,
        meta: attribution(&call.origin),
    };
    let asking = async {
        match call.kind {
            DecisionKind::Decide => {
                let request = script::decide_request(&call.arguments).map_err(refused)?;
                script::decide(decisions, &context, &request, cancel)
                    .await
                    .map_err(refused)
            }
            DecisionKind::Rerank => {
                let request = script::rerank_request(&call.arguments).map_err(refused)?;
                script::rerank(decisions, &context, &request, cancel)
                    .await
                    .map_err(refused)
            }
        }
    };
    let timed_out = async {
        Timer::after(call.timeout).await;
        Err(HostFailure::new(FailureKind::Timeout, TIMED_OUT).into())
    };
    let cancelled = async {
        cancel.cancelled().await;
        Err(HostFailure::new(FailureKind::Unavailable, CANCELLED).into())
    };
    smol::block_on(future::or(cancelled, future::or(timed_out, asking)))
}

/// What the decision log keeps of who asked: the app and its tool, or the trigger whose
/// handler ran.
fn attribution(origin: &Origin) -> Value {
    let runner = match origin.handler {
        true => TRIGGER_META,
        false => TOOL_META,
    };
    json!({ APP_META: origin.app, runner: origin.runner })
}

fn refused(error: CallError) -> DecisionFailure {
    match error {
        CallError::Type(message) | CallError::Value(message) => {
            HostFailure::new(FailureKind::InvalidArgument, message).into()
        }
        CallError::Failed { message, engine } => {
            let cause = engine.as_ref().and_then(engine_cause);
            let kind = match engine {
                Some(DecisionError::Timeout) => FailureKind::Timeout,
                Some(DecisionError::Blocked(_)) => FailureKind::Refused,
                _ => FailureKind::Unavailable,
            };
            let message = match cause {
                Some(DecisionCause::Refused) => KEY_REFUSED.to_owned(),
                Some(DecisionCause::Forbidden) => ACCESS_REFUSED.to_owned(),
                Some(DecisionCause::Budget) => OVER_BUDGET.to_owned(),
                _ => message,
            };
            DecisionFailure {
                failure: HostFailure::new(kind, message),
                cause,
            }
        }
    }
}

fn engine_cause(error: &DecisionError) -> Option<DecisionCause> {
    match error {
        DecisionError::Http {
            status: UNAUTHORIZED,
            ..
        } => Some(DecisionCause::Refused),
        DecisionError::Http {
            status: FORBIDDEN, ..
        } => Some(DecisionCause::Forbidden),
        error if over_budget(error) => Some(DecisionCause::Budget),
        _ => None,
    }
}

fn unavailable(error: DecisionsError) -> DecisionFailure {
    let cause = matches!(error, DecisionsError::Credential(_)).then_some(DecisionCause::Credential);
    DecisionFailure {
        failure: HostFailure::new(
            FailureKind::Unavailable,
            format!(
                "the decision engine did not start: {error}; check [decisions] in the global config and the active endpoint in providers.toml"
            ),
        ),
        cause,
    }
}

fn failure(kind: FailureKind, message: &str, cause: DecisionCause) -> DecisionFailure {
    DecisionFailure {
        failure: HostFailure::new(kind, message),
        cause: Some(cause),
    }
}

/// The failure a host without a state directory answers.
pub(crate) fn stateless() -> DecisionFailure {
    failure(
        FailureKind::Unavailable,
        NO_STATE,
        DecisionCause::NotConfigured,
    )
}

#[cfg(test)]
mod tests {
    use caudra_decision::DecisionError;
    use test_case::test_case;

    use super::{
        ACCESS_REFUSED, APP_META, CallError, DecisionCause, FailureKind, KEY_REFUSED, KeyPrint,
        OVER_BUDGET, Origin, PathBuf, REFUSAL_MEMORY, Refusals, TOOL_META, TRIGGER_META,
        attribution, refused, stateless,
    };
    use crate::decisions::script::{FORBIDDEN, PAYMENT_REQUIRED, TOO_MANY_REQUESTS, UNAUTHORIZED};
    use std::time::{Duration, Instant};

    const APP: &str = "triage";
    const STATE: &str = "/state";
    const KEY: KeyPrint = [1; 32];
    const OTHER_KEY: KeyPrint = [2; 32];
    const MOMENT: Duration = Duration::from_secs(1);
    const RUNNER: &str = "rank";
    const MALFORMED: &str = "questions missing";

    fn origin(handler: bool) -> Origin {
        Origin {
            app: APP.to_owned(),
            runner: RUNNER.to_owned(),
            handler,
        }
    }

    #[test_case(false, TOOL_META ; "a_tool")]
    #[test_case(true, TRIGGER_META ; "a_trigger")]
    fn a_call_is_logged_with_its_app_and_runner(handler: bool, field: &str) {
        let meta = attribution(&origin(handler));

        assert_eq!(meta[APP_META], APP);
        assert_eq!(meta[field], RUNNER);
    }

    #[test_case(UNAUTHORIZED, Some(DecisionCause::Refused), KEY_REFUSED ; "a_refused_key")]
    #[test_case(FORBIDDEN, Some(DecisionCause::Forbidden), ACCESS_REFUSED ; "a_forbidden_model")]
    #[test_case(PAYMENT_REQUIRED, Some(DecisionCause::Budget), OVER_BUDGET ; "an_unpaid_plan")]
    #[test_case(TOO_MANY_REQUESTS, Some(DecisionCause::Budget), OVER_BUDGET ; "a_spent_quota")]
    fn an_engine_failure_names_its_cause(status: u16, cause: Option<DecisionCause>, message: &str) {
        let failed = refused(CallError::Failed {
            message: String::new(),
            engine: Some(DecisionError::Http {
                status,
                retry_after: None,
                detail: None,
            }),
        });

        assert_eq!(failed.cause, cause);
        assert_eq!(failed.failure.kind, FailureKind::Unavailable);
        assert_eq!(failed.failure.message, message);
    }

    #[test]
    fn a_malformed_call_is_the_apps_to_fix() {
        let failed = refused(CallError::Type(MALFORMED.to_owned()));

        assert_eq!(failed.failure.kind, FailureKind::InvalidArgument);
        assert_eq!(failed.cause, None);
    }

    #[test]
    fn a_refused_key_counts_as_refused_until_its_memory_runs_out() {
        let state = PathBuf::from(STATE);
        let at = Instant::now();
        let mut refusals = Refusals::default();

        assert!(refusals.record(&state, KEY, true, at));

        assert!(refusals.refuses(&state, &KEY, at + REFUSAL_MEMORY - MOMENT));
        assert!(!refusals.refuses(&state, &KEY, at + REFUSAL_MEMORY));
        assert!(!refusals.refuses(&state, &OTHER_KEY, at));
    }

    #[test_case(KEY, false ; "an_answer_through_the_same_key_forgets_it")]
    #[test_case(OTHER_KEY, true ; "an_answer_through_another_key_keeps_it")]
    fn only_an_answer_through_the_refused_key_forgets_its_refusal(answered: KeyPrint, kept: bool) {
        let state = PathBuf::from(STATE);
        let at = Instant::now();
        let mut refusals = Refusals::default();
        refusals.record(&state, KEY, true, at);

        refusals.record(&state, answered, false, at + MOMENT);

        assert_eq!(refusals.refuses(&state, &KEY, at + MOMENT), kept);
    }

    #[test]
    fn a_host_without_state_names_no_engine() {
        assert_eq!(stateless().cause, Some(DecisionCause::NotConfigured));
    }
}
