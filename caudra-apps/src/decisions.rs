//! `ctx.decisions`: the user's decision engine, which judges or ranks what a tool gathered.
//! [`check`] holds a call to what the app declared and to the run's limits, and [`perform`] hands
//! its arguments to the host as JSON, which reads them and asks the engine. Neither the effect nor
//! the run ledger keeps what was judged.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::engine::{Effect, ErrorKind};
use crate::host::{AppHost, HostFailure, Redactor};
use crate::http::{Performed, Refusal, failed};

/// The most decision calls one run may make.
pub const MAX_DECISION_CALLS: u32 = 16;
/// The most candidates one `rerank` call judges, as the `code` tool's `decisions.rerank` does.
pub const MAX_RERANK_CANDIDATES: usize = 256;
pub const UNDECLARED_DECISIONS: &str = "ctx.decisions needs `decisions: true` in meta.uses";
pub const TOO_MANY_DECISIONS: &str = "a run makes at most";
pub const TOO_MANY_CANDIDATES: &str = "ctx.decisions.rerank judges at most";
pub const UNKNOWN_OPTION: &str = "is not an option of";
const DECIDE_ITEMS: &str = "questions";
const RERANK_ITEMS: &str = "candidates";
const DECIDE_OPTIONS: [&str; 2] = ["model", "timeout_ms"];
const RERANK_OPTIONS: [&str; 4] = ["threshold", "top_k", "model", "timeout_ms"];
const DECIDE_ARGUMENTS: [&str; 2] = ["input", DECIDE_ITEMS];
const RERANK_ARGUMENTS: [&str; 2] = ["query", RERANK_ITEMS];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    /// `decide(input, questions, options?)`: answers every question about one input.
    Decide,
    /// `rerank(query, candidates, options?)`: `[{ index, score }]`, best first.
    Rerank,
}

/// A checked decision call, its arguments as the guest gave them in one map: `input`,
/// `questions`, `model` and `timeout_ms` for [`DecisionKind::Decide`], and `query`,
/// `candidates`, `threshold`, `top_k`, `model` and `timeout_ms` for [`DecisionKind::Rerank`].
#[derive(Debug, Clone, PartialEq)]
pub struct DecisionCall {
    pub kind: DecisionKind,
    pub arguments: Map<String, Value>,
    /// What the call's wall time has left.
    pub timeout: Duration,
    pub origin: Origin,
}

/// Who asks, for the decision log and the spend it books.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub app: String,
    /// The tool running, or the trigger whose handler runs.
    pub runner: String,
    pub handler: bool,
}

/// Why the engine gave no answer, when the host knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionCause {
    /// No decision engine is set up.
    NotConfigured,
    /// The engine needs a key and none is saved.
    Credential,
    /// The engine refused the key (HTTP 401).
    Refused,
    /// The engine took the key and refused access to the model, for its plan or region (HTTP
    /// 403).
    Forbidden,
    /// The engine's quota or rate limit is spent.
    Budget,
}

/// A decision call that has no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionFailure {
    pub failure: HostFailure,
    pub cause: Option<DecisionCause>,
}

impl From<HostFailure> for DecisionFailure {
    fn from(failure: HostFailure) -> Self {
        Self {
            failure,
            cause: None,
        }
    }
}

/// A call waiting for its turn, its arguments not yet read beyond their shape.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Pending {
    pub(crate) kind: DecisionKind,
    pub(crate) arguments: Map<String, Value>,
    /// Questions or candidates.
    pub(crate) items: usize,
}

/// The call the guest asked for, refused when the app did not declare decisions, the run made
/// its last one, or an option is not the call's.
pub(crate) fn check(
    kind: DecisionKind,
    arguments: Value,
    declared: bool,
    made: u32,
) -> Result<Pending, Refusal> {
    if !declared {
        return Err(Refusal::Stop(
            ErrorKind::Capability,
            UNDECLARED_DECISIONS.to_owned(),
        ));
    }
    if made >= MAX_DECISION_CALLS {
        return Err(Refusal::Stop(
            ErrorKind::Limit,
            format!("{TOO_MANY_DECISIONS} {MAX_DECISION_CALLS} decision calls"),
        ));
    }
    let Value::Object(arguments) = arguments else {
        return Err(Refusal::Invalid(format!(
            "{} options must be an object",
            kind.call()
        )));
    };
    let (named, options, list) = match kind {
        DecisionKind::Decide => (&DECIDE_ARGUMENTS, &DECIDE_OPTIONS[..], DECIDE_ITEMS),
        DecisionKind::Rerank => (&RERANK_ARGUMENTS, &RERANK_OPTIONS[..], RERANK_ITEMS),
    };
    if let Some(unknown) = arguments
        .keys()
        .find(|key| !named.contains(&key.as_str()) && !options.contains(&key.as_str()))
    {
        return Err(Refusal::Invalid(format!(
            "{unknown} {UNKNOWN_OPTION} {}",
            kind.call()
        )));
    }
    let items = arguments
        .get(list)
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if kind == DecisionKind::Rerank && items > MAX_RERANK_CANDIDATES {
        return Err(Refusal::Invalid(format!(
            "{TOO_MANY_CANDIDATES} {MAX_RERANK_CANDIDATES} candidates; filter the list first or split it"
        )));
    }
    Ok(Pending {
        kind,
        arguments,
        items,
    })
}

/// Hands the call to the host; the guest gets the engine's answer or the host's failure.
pub(crate) fn perform(
    pending: Pending,
    host: &dyn AppHost,
    origin: Origin,
    timeout: Duration,
    redactor: &Redactor,
) -> Performed {
    let answer = host.decide(DecisionCall {
        kind: pending.kind,
        arguments: pending.arguments,
        timeout,
        origin,
    });
    let (error, cause) = match &answer {
        Ok(_) => (None, None),
        Err(failure) => (Some(failure.failure.kind), failure.cause),
    };
    Performed {
        effect: Effect::Decision {
            call: pending.kind,
            items: pending.items,
            error,
            cause,
        },
        settlement: match answer {
            Ok(answer) => Ok(redactor.value(answer).to_string()),
            Err(failure) => Err(failed(&failure.failure, redactor)),
        },
        halt: None,
    }
}

impl DecisionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Decide => "decide",
            Self::Rerank => "rerank",
        }
    }

    fn call(self) -> String {
        format!("ctx.decisions.{}", self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::{
        DecisionKind, ErrorKind, MAX_DECISION_CALLS, MAX_RERANK_CANDIDATES, Refusal,
        TOO_MANY_CANDIDATES, TOO_MANY_DECISIONS, UNDECLARED_DECISIONS, UNKNOWN_OPTION, Value,
        check,
    };

    fn reason(refusal: Refusal) -> String {
        match refusal {
            Refusal::Invalid(reason) | Refusal::Stop(_, reason) => reason,
        }
    }

    #[test_case(false, 0, ErrorKind::Capability, UNDECLARED_DECISIONS ; "undeclared")]
    #[test_case(true, MAX_DECISION_CALLS, ErrorKind::Limit, TOO_MANY_DECISIONS ; "past_the_limit")]
    fn a_call_the_run_may_not_make_stops_it(
        declared: bool,
        made: u32,
        kind: ErrorKind,
        wanted: &str,
    ) {
        let refusal = check(
            DecisionKind::Decide,
            json!({ "input": "x", "questions": [] }),
            declared,
            made,
        )
        .unwrap_err();

        assert!(matches!(&refusal, Refusal::Stop(stopped, _) if *stopped == kind));
        assert!(reason(refusal).starts_with(wanted));
    }

    #[test_case(DecisionKind::Decide, json!({ "input": "x", "questions": [], "top_k": 3 }), UNKNOWN_OPTION ; "a_rerank_option_on_decide")]
    #[test_case(DecisionKind::Rerank, json!({ "query": "q", "candidates": vec!["c"; MAX_RERANK_CANDIDATES + 1] }), TOO_MANY_CANDIDATES ; "too_many_candidates")]
    fn a_call_that_does_not_hold_is_catchable(kind: DecisionKind, arguments: Value, wanted: &str) {
        let refusal = check(kind, arguments, true, 0).unwrap_err();

        assert!(matches!(refusal, Refusal::Invalid(_)));
        assert!(reason(refusal).contains(wanted));
    }

    #[test]
    fn a_call_counts_its_candidates() {
        let Ok(pending) = check(
            DecisionKind::Rerank,
            json!({ "query": "q", "candidates": ["a", "b"], "top_k": 1 }),
            true,
            0,
        ) else {
            panic!("a rerank of two candidates is refused");
        };

        assert_eq!(pending.items, 2);
    }
}
