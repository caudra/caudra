//! `ctx.models`: one question to one model of the user's accounts, answered as an object that
//! matches a schema. [`check`] holds a call to what the app declared and to the run's limits, and
//! [`perform`] hands its arguments to the host as JSON, which reads them and asks the model.
//! Neither the effect nor the run ledger keeps the question or the answer.

use std::time::Duration;

use serde_json::{Map, Value};

use crate::engine::{Effect, ErrorKind};
use crate::host::{AppHost, Redactor};
use crate::http::{Performed, Refusal, failed};

/// The most model calls one run may make.
pub const MAX_MODEL_CALLS: u32 = 16;
pub const UNDECLARED_MODELS: &str = "ctx.models needs `models: true` in meta.uses";
pub const TOO_MANY_MODEL_CALLS: &str = "a run makes at most";
pub const NO_MODEL: &str =
    "ctx.models.structured needs `model`, such as \"anthropic/claude-haiku-5-5\"";
const MODEL_ARGUMENT: &str = "model";

/// A checked model call, its arguments as the guest gave them.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelCall {
    /// The `provider/model` the arguments name too.
    pub model: String,
    pub arguments: Map<String, Value>,
    /// What the run's wall time has left.
    pub timeout: Duration,
}

/// A call waiting for its turn.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Pending {
    model: String,
    arguments: Map<String, Value>,
}

/// The call the guest asked for, refused when the app did not declare models, the run made its
/// last one, or it names no model.
pub(crate) fn check(arguments: Value, declared: bool, made: u32) -> Result<Pending, Refusal> {
    if !declared {
        return Err(Refusal::Stop(
            ErrorKind::Capability,
            UNDECLARED_MODELS.to_owned(),
        ));
    }
    if made >= MAX_MODEL_CALLS {
        return Err(Refusal::Stop(
            ErrorKind::Limit,
            format!("{TOO_MANY_MODEL_CALLS} {MAX_MODEL_CALLS} model calls"),
        ));
    }
    let Value::Object(arguments) = arguments else {
        return Err(Refusal::Invalid(NO_MODEL.to_owned()));
    };
    let model = arguments
        .get(MODEL_ARGUMENT)
        .and_then(Value::as_str)
        .ok_or_else(|| Refusal::Invalid(NO_MODEL.to_owned()))?
        .to_owned();
    Ok(Pending { model, arguments })
}

/// Hands the call to the host; the guest gets the model's checked answer or the host's failure.
pub(crate) fn perform(
    pending: Pending,
    host: &dyn AppHost,
    timeout: Duration,
    redactor: &Redactor,
) -> Performed {
    let answer = host.structured(ModelCall {
        model: pending.model.clone(),
        arguments: pending.arguments,
        timeout,
    });
    Performed {
        effect: Effect::Model {
            model: redactor.text(&pending.model),
            error: answer.as_ref().err().map(|failure| failure.kind),
        },
        settlement: match answer {
            Ok(answer) => Ok(redactor.value(answer).to_string()),
            Err(failure) => Err(failed(&failure, redactor)),
        },
        halt: None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    const MODEL: &str = "anthropic/claude-haiku-5-5";

    #[test_case(false, 0, ErrorKind::Capability, UNDECLARED_MODELS ; "undeclared")]
    #[test_case(true, MAX_MODEL_CALLS, ErrorKind::Limit, TOO_MANY_MODEL_CALLS ; "past_the_limit")]
    fn a_call_the_run_may_not_make_stops_it(
        declared: bool,
        made: u32,
        kind: ErrorKind,
        wanted: &str,
    ) {
        let refusal = check(json!({ "model": MODEL }), declared, made).unwrap_err();
        assert!(matches!(
            refusal,
            Refusal::Stop(stopped, reason) if stopped == kind && reason.starts_with(wanted)
        ));
    }

    #[test_case(Value::Null ; "no_arguments")]
    #[test_case(json!({ "input": "x" }) ; "no_model")]
    fn a_call_without_a_model_is_catchable(arguments: Value) {
        let refusal = check(arguments, true, 0).unwrap_err();
        assert!(matches!(refusal, Refusal::Invalid(reason) if reason == NO_MODEL));
    }
}
