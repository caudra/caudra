//! `ctx.models` in an agent process: one structured call on the user's accounts, filed in the usage
//! ledger as the app's.

use caudra_apps::{FailureKind, HostFailure, ModelCall};
use caudra_config::ModelPolicy;
use caudra_config::spaces::SpaceContext;
use caudra_providers::Timeouts;
use caudra_storage::StateDir;
use caudra_storage::usage_ledger::LedgerPurpose;
use futures_lite::future;
use serde_json::Value;
use smol::Timer;

use super::host::CANCELLED;
use super::{refused, settings};
use crate::cancel::CancelToken;
use crate::memory::compactor::Ledger;
use crate::structured::{Caller, Effort, Question, Slot, Target, Verdict, complete};

pub const NO_STATE: &str = "models need the state directory, which this process has none of";
pub const TIMED_OUT: &str = "the model call ran past the time its run had left";

/// The global model policy and timeouts, which hold for apps' calls.
#[derive(Clone, Default)]
pub struct ModelAccess {
    pub policy: ModelPolicy,
    pub timeouts: Timeouts,
}

/// Asks `call` in `space`, giving up when its time runs out or `cancel` fires. Blocks.
pub(crate) fn structured(
    state: &StateDir,
    space: &SpaceContext,
    call: ModelCall,
    cancel: &CancelToken,
) -> Result<Value, HostFailure> {
    let timeout = call.timeout;
    let timed_out = async {
        Timer::after(timeout).await;
        Err(HostFailure::new(FailureKind::Timeout, TIMED_OUT))
    };
    let cancelled = async {
        cancel.cancelled().await;
        Err(HostFailure::new(FailureKind::Unavailable, CANCELLED))
    };
    smol::block_on(future::or(
        cancelled,
        future::or(timed_out, ask(state, space, call, cancel)),
    ))
}

async fn ask(
    state: &StateDir,
    space: &SpaceContext,
    call: ModelCall,
    cancel: &CancelToken,
) -> Result<Value, HostFailure> {
    let invalid = |message: String| HostFailure::new(FailureKind::InvalidArgument, message);
    let failed = |message: String| match space.refusal_in(&message) {
        Some(refusal) => refused(refusal),
        None => HostFailure::new(FailureKind::Unavailable, message),
    };
    let question: Question = serde_json::from_value(Value::Object(call.arguments))
        .map_err(|error| invalid(error.to_string()))?;
    let request = question.request(Effort::default()).map_err(invalid)?;
    let ModelAccess { policy, timeouts } = settings().models;
    let target = Target::load(&call.model, &policy.within(space), timeouts)
        .await
        .map_err(failed)?;
    request.check(&target, space).map_err(invalid)?;
    let slot = Slot::free().await;
    let ledger = Ledger {
        state: state.clone(),
        cwd: String::new(),
    };
    let answer = complete(
        &target,
        &request,
        Caller {
            cache_key: &slot.cache_key(),
            purpose: LedgerPurpose::App,
            space,
            ledger: Some(&ledger),
            progress: None,
            cancel,
        },
    )
    .await
    .map_err(|error| failed(error.user_message()))?;
    serde_json::to_value(Verdict::of(answer)).map_err(|error| failed(error.to_string()))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const HAIKU: &str = "anthropic/claude-haiku-5-5";
    const LEVEL: &str = "scout";
    const TIMEOUT: Duration = Duration::from_secs(60);

    fn failure(space: &SpaceContext, arguments: Value) -> HostFailure {
        let temp = TempDir::new().unwrap();
        let Value::Object(arguments) = arguments else {
            panic!("arguments are an object");
        };
        let call = ModelCall {
            model: HAIKU.to_owned(),
            arguments,
            timeout: TIMEOUT,
        };
        structured(
            &StateDir::from_path(temp.path().to_path_buf()),
            space,
            call,
            &CancelToken::none(),
        )
        .unwrap_err()
    }

    #[test_case(json!({ "model": HAIKU, "input": "x" }) ; "no_schema")]
    #[test_case(json!({ "model": HAIKU, "input": "x", "schema": { "type": "array" } }) ; "no_object_root")]
    #[test_case(json!({ "model": HAIKU, "input": "x", "schema": { "type": "object" }, "tools": [] }) ; "an_unknown_option")]
    fn a_question_that_does_not_hold_is_the_apps_mistake(arguments: Value) {
        let failure = failure(&SpaceContext::detached(), arguments);
        assert_eq!(failure.kind, FailureKind::InvalidArgument);
    }

    #[test]
    fn a_question_to_a_model_the_space_blocks_is_refused() {
        let limits = json!({ "models": { "chat": { "except": [HAIKU] } } });
        let space = SpaceContext::detached()
            .with_limits(LEVEL, serde_json::from_value(limits).unwrap())
            .unwrap();
        let question = json!({ "model": HAIKU, "input": "x", "schema": { "type": "object" } });
        assert_eq!(failure(&space, question).kind, FailureKind::Refused);
    }
}
