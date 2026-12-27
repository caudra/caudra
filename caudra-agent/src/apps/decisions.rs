//! `ctx.decisions` in an agent process: one decision service per state directory for every app
//! call, built from the global `[decisions]` settings and the endpoint active now. No session runs
//! an app call, so the service books its spend as apps' and logs each call with the app and the
//! tool or trigger that asked.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use caudra_apps::health::EndpointReadiness;
use caudra_apps::{
    DecisionCall, DecisionKind, EndpointCause, EndpointFailure, FailureKind, HostFailure, Origin,
};
use caudra_config::decisions::DecisionsConfig;
use caudra_config::providers::ProvidersConfig;
use caudra_config::spaces::SpaceContext;
use caudra_decision::DecisionError;
use caudra_storage::StateDir;
use caudra_storage::endpoint_usage::UsageClass;
use serde_json::{Value, json};

use super::endpoints::{self, KeyPrint, answer_within, key_print};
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
const APP_META: &str = "app";
const TOOL_META: &str = "tool";
const TRIGGER_META: &str = "trigger";

static SERVICES: LazyLock<Mutex<HashMap<PathBuf, Built>>> = LazyLock::new(Mutex::default);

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
    let endpoint = StateDir::resolve()
        .ok()
        .and_then(|state| {
            resolve_active_decisions(&settings().decisions, &state, ProvidersConfig::load).ok()
        })
        .and_then(|config| config.endpoint);
    endpoints::target(
        endpoint
            .as_ref()
            .map(|endpoint| (endpoint.name.as_str(), &endpoint.base_url)),
    )
}

/// Whether `ctx.decisions` of an app of `state` could answer now, as far as this process knows
/// without asking the engine. Blocks.
pub fn readiness(state: &StateDir) -> EndpointReadiness {
    endpoints::readiness(
        state,
        UsageClass::Decisions,
        resolve(state).map(|resolved| resolved.key),
    )
}

/// Asks `call` of the apps' service of `state` in `space`, remembering whether the engine
/// refused its key. Blocks.
pub(crate) fn decide(
    state: &StateDir,
    space: &SpaceContext,
    call: DecisionCall,
    cancel: &CancelToken,
) -> Result<Value, EndpointFailure> {
    let built = service(state)?;
    let answer = ask(&built.decisions.in_space(space), call, cancel);
    endpoints::remember(state, UsageClass::Decisions, built.key, &answer);
    answer
}

/// The active endpoint of `state` and the key it is asked with now, or why there is none.
fn resolve(state: &StateDir) -> Result<Resolved, EndpointFailure> {
    let config = resolve_active_decisions(&settings().decisions, state, ProvidersConfig::load)
        .map_err(unavailable)?;
    let Some(endpoint) = config.endpoint.as_ref() else {
        return Err(endpoints::unavailable(
            NOT_CONFIGURED,
            EndpointCause::NotConfigured,
        ));
    };
    let key = endpoint_api_key(endpoint, state).map_err(unavailable)?;
    if endpoint.expects_key() && key.is_none() {
        return Err(endpoints::unavailable(
            NO_CREDENTIAL,
            EndpointCause::Credential,
        ));
    }
    let key = key_print(&endpoint.name, &endpoint.base_url, key.as_ref());
    Ok(Resolved { config, key })
}

/// The apps' service of `state` on the endpoint active now, built again when it or its key
/// changes.
fn service(state: &StateDir) -> Result<Built, EndpointFailure> {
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
) -> Result<Value, EndpointFailure> {
    let context = DecisionContext {
        project: None,
        meta: attribution(&call.origin),
    };
    answer_within(call.timeout, cancel, async {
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
    })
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

fn refused(error: CallError) -> EndpointFailure {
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
                Some(EndpointCause::Refused) => KEY_REFUSED.to_owned(),
                Some(EndpointCause::Forbidden) => ACCESS_REFUSED.to_owned(),
                Some(EndpointCause::Budget) => OVER_BUDGET.to_owned(),
                _ => message,
            };
            EndpointFailure {
                failure: HostFailure::new(kind, message),
                cause,
            }
        }
    }
}

fn engine_cause(error: &DecisionError) -> Option<EndpointCause> {
    match error {
        DecisionError::Http {
            status: UNAUTHORIZED,
            ..
        } => Some(EndpointCause::Refused),
        DecisionError::Http {
            status: FORBIDDEN, ..
        } => Some(EndpointCause::Forbidden),
        error if over_budget(error) => Some(EndpointCause::Budget),
        _ => None,
    }
}

fn unavailable(error: DecisionsError) -> EndpointFailure {
    let cause = matches!(error, DecisionsError::Credential(_)).then_some(EndpointCause::Credential);
    EndpointFailure {
        failure: HostFailure::new(
            FailureKind::Unavailable,
            format!(
                "the decision engine did not start: {error}; check [decisions] in the global config and the active endpoint in providers.toml"
            ),
        ),
        cause,
    }
}

/// The failure a host without a state directory answers.
pub(crate) fn stateless() -> EndpointFailure {
    endpoints::unavailable(NO_STATE, EndpointCause::NotConfigured)
}

#[cfg(test)]
mod tests {
    use caudra_decision::DecisionError;
    use test_case::test_case;

    use super::{
        ACCESS_REFUSED, APP_META, CallError, EndpointCause, FailureKind, KEY_REFUSED, OVER_BUDGET,
        Origin, TOOL_META, TRIGGER_META, attribution, refused, stateless,
    };
    use crate::decisions::script::{FORBIDDEN, PAYMENT_REQUIRED, TOO_MANY_REQUESTS, UNAUTHORIZED};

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

    #[test_case(UNAUTHORIZED, Some(EndpointCause::Refused), KEY_REFUSED ; "a_refused_key")]
    #[test_case(FORBIDDEN, Some(EndpointCause::Forbidden), ACCESS_REFUSED ; "a_forbidden_model")]
    #[test_case(PAYMENT_REQUIRED, Some(EndpointCause::Budget), OVER_BUDGET ; "an_unpaid_plan")]
    #[test_case(TOO_MANY_REQUESTS, Some(EndpointCause::Budget), OVER_BUDGET ; "a_spent_quota")]
    fn an_engine_failure_names_its_cause(status: u16, cause: Option<EndpointCause>, message: &str) {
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
        assert_eq!(stateless().cause, Some(EndpointCause::NotConfigured));
    }
}
