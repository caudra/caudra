//! `ctx.decisions` in an agent process: one decision service per state directory for every app
//! call, built from the global `[decisions]` settings and the endpoint active now. No session runs
//! an app call, so the service books its spend as apps' and logs each call with the app and the
//! tool or trigger that asked.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, PoisonError};

use caudra_apps::{
    DecisionCall, DecisionCause, DecisionFailure, DecisionKind, FailureKind, HostFailure, Origin,
};
use caudra_config::providers::ProvidersConfig;
use caudra_decision::DecisionError;
use caudra_storage::StateDir;
use futures_lite::future;
use serde_json::{Value, json};
use smol::Timer;

use super::settings;
use crate::cancel::CancelToken;
use crate::decisions::script::{self, CallError};
use crate::decisions::{DecisionContext, Decisions, DecisionsError, resolve_active_decisions};

pub const NOT_CONFIGURED: &str = "no decision engine is set up: choose one with `caudra auth login --decision`; [decisions] in the global config sets how it is used";
pub const NO_STATE: &str = "decisions need the state directory, which this process has none of";
pub const NO_CREDENTIAL: &str =
    "the decision engine needs a key and none is saved: run `caudra auth login --decision`";
pub const KEY_REFUSED: &str =
    "the decision engine refused its key: save another with `caudra auth login --decision`";
pub const OVER_BUDGET: &str = "the decision engine's quota or rate limit is spent";
pub const TIMED_OUT: &str = "the decision call ran past the time its run had left";
pub const CANCELLED: &str = "the call was cancelled";
const NOT_CONFIGURED_TARGET: &str = "(not configured)";
const APP_META: &str = "app";
const TOOL_META: &str = "tool";
const TRIGGER_META: &str = "trigger";
const UNAUTHORIZED: u16 = 401;
const FORBIDDEN: u16 = 403;
const PAYMENT_REQUIRED: u16 = 402;
const TOO_MANY_REQUESTS: u16 = 429;

static SERVICES: LazyLock<Mutex<HashMap<PathBuf, Decisions>>> = LazyLock::new(Mutex::default);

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

/// The apps' service of `state` on the endpoint active now, built again when that changes.
pub(crate) fn service(state: &StateDir) -> Result<Decisions, DecisionFailure> {
    let config = resolve_active_decisions(&settings().decisions, state, ProvidersConfig::load)
        .map_err(unavailable)?;
    let Some(endpoint) = config.endpoint.clone() else {
        return Err(failure(
            FailureKind::Unavailable,
            NOT_CONFIGURED,
            DecisionCause::NotConfigured,
        ));
    };
    let mut services = SERVICES.lock().unwrap_or_else(PoisonError::into_inner);
    let key = state.path().to_path_buf();
    let decisions = match services
        .get(&key)
        .filter(|running| *running.config() == config)
    {
        Some(running) => running.clone(),
        None => {
            let built = Decisions::new(config, state)
                .map_err(unavailable)?
                .for_apps();
            services.insert(key, built.clone());
            built
        }
    };
    if endpoint.api_key_env.is_some() && decisions.key_source().is_none() {
        return Err(failure(
            FailureKind::Unavailable,
            NO_CREDENTIAL,
            DecisionCause::Credential,
        ));
    }
    Ok(decisions)
}

/// Asks `call` of `decisions`, giving up when its time runs out or `cancel` fires. Blocks.
pub(crate) fn ask(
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
                _ => FailureKind::Unavailable,
            };
            let message = match cause {
                Some(DecisionCause::Refused) => KEY_REFUSED.to_owned(),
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
        DecisionError::Http { status, .. } => match *status {
            UNAUTHORIZED | FORBIDDEN => Some(DecisionCause::Refused),
            PAYMENT_REQUIRED | TOO_MANY_REQUESTS => Some(DecisionCause::Budget),
            _ => None,
        },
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
    use test_case::test_case;

    use super::*;

    const APP: &str = "triage";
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
    fn a_host_without_state_names_no_engine() {
        assert_eq!(stateless().cause, Some(DecisionCause::NotConfigured));
    }
}
