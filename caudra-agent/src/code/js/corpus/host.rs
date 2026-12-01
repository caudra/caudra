//! The host the code corpus runs against, shared by the crash-point tests and the corpus bench.
//!
//! Every answer follows from the member and its arguments, and the clock is fixed. Ordinary calls
//! answer at once, so they settle in the order they were made. `agents.commission` is durable:
//! its start reports a handle keyed by the call and is safe to make again, and a resume waits on
//! the handle. `files.write` and `issues.comment` are the only calls unsafe to make again.

use std::future::{pending, ready};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};

use super::{
    ErrorCode, ScriptCall, ScriptError, ScriptErrorKind, ScriptHost, ScriptInvocation, ScriptReply,
};

/// Each snippet of the corpus by name.
pub(super) const CORPUS: [(&str, &str); 12] = [
    ("one_call", include_str!("one_call.ts")),
    ("fan_out", include_str!("fan_out.ts")),
    ("all_settled", include_str!("all_settled.ts")),
    (
        "read_transform_write",
        include_str!("read_transform_write.ts"),
    ),
    ("poll_until", include_str!("poll_until.ts")),
    ("catch_by_code", include_str!("catch_by_code.ts")),
    ("with_timeout", include_str!("with_timeout.ts")),
    ("unawaited_failure", include_str!("unawaited_failure.ts")),
    ("near_budget", include_str!("near_budget.ts")),
    ("commission_wait", include_str!("commission_wait.ts")),
    ("large_print", include_str!("large_print.ts")),
    ("structured_result", include_str!("structured_result.ts")),
];
const DECLARATIONS: &str = include_str!("host.d.ts");
const NAMESPACES: [&str; 6] = ["agents", "clock", "files", "issues", "jobs", "net"];
const HELP: &str = "help";
const HELP_TEXT: &str = "agents, clock, files, issues, jobs, net";
const GET: &str = "get";
const COMMENT: &str = "comment";
const READ: &str = "read";
const WRITE: &str = "write";
const STATUS: &str = "status";
const FETCH: &str = "fetch";
const NOW: &str = "now";
const COMMISSION: &str = "commission";
const UNSAFE: [&str; 3] = [WRITE, COMMENT, COMMISSION];
const MISSING_ISSUE: i64 = 404;
const DONE_AFTER: i64 = 3;
const SLOW: &str = "slow:";
const OK_STATUS: u16 = 200;
/// What `clock.now()` always reads: 2026-01-01T00:00:00Z.
const NOW_UNIX_MS: u64 = 1_767_225_600_000;
const HANDLE_FIELD: &str = "commission";

/// One call the host was asked to make, by the key its run gave it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Dispatch {
    pub(super) key: String,
    pub(super) replay_safe: bool,
    /// Waited on again from its handle instead of made.
    pub(super) reattached: bool,
}

pub(super) type Dispatches = Arc<Mutex<Vec<Dispatch>>>;

/// The call, counted from 0, that never settles, and where the host says it was reached, so a
/// run can be stopped there as a crash would stop it.
pub(super) struct Hang {
    pub(super) at: usize,
    pub(super) reached: flume::Sender<()>,
}

pub(super) struct CorpusHost {
    dispatches: Dispatches,
    hang: Option<Hang>,
}

impl CorpusHost {
    pub(super) fn new(dispatches: Dispatches, hang: Option<Hang>) -> Arc<Self> {
        Arc::new(Self { dispatches, hang })
    }

    /// Logs `call` and says whether it is the one to hang on.
    fn log(&self, call: &ScriptCall, reattached: bool) -> bool {
        let mut dispatches = self
            .dispatches
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        dispatches.push(Dispatch {
            key: call.key.clone().unwrap_or_default(),
            replay_safe: self.replay_safe(call),
            reattached,
        });
        let made = dispatches.len() - 1;
        let Some(hang) = self.hang.as_ref().filter(|hang| hang.at == made) else {
            return false;
        };
        let _ = hang.reached.send(());
        true
    }
}

impl ScriptHost for CorpusHost {
    fn call(&self, call: ScriptCall) -> ScriptInvocation {
        if self.log(&call, false) {
            return ScriptInvocation::Deferred(Box::pin(pending()));
        }
        if call.namespace.is_none() && call.name == HELP {
            return ScriptInvocation::Ready(Ok(json!(HELP_TEXT)));
        }
        if call.name != COMMISSION {
            return ScriptInvocation::Ready(answer(&call));
        }
        let handle = json!({ HANDLE_FIELD: call.key });
        ScriptInvocation::Durable(Box::new(move |started| {
            started.report(handle);
            Box::pin(ready(commissioned(&call)))
        }))
    }

    fn reattach(&self, call: ScriptCall, handle: Value) -> ScriptInvocation {
        self.log(&call, true);
        let reply = match handle.get(HANDLE_FIELD) {
            Some(key) if *key == json!(call.key) => commissioned(&call),
            _ => Err(failure(ErrorCode::NotFound, "no such commission")),
        };
        ScriptInvocation::Deferred(Box::pin(ready(reply)))
    }

    fn declarations(&self) -> String {
        DECLARATIONS.to_owned()
    }

    fn namespaces(&self) -> Vec<String> {
        NAMESPACES.map(str::to_owned).to_vec()
    }

    fn replay_safe(&self, call: &ScriptCall) -> bool {
        !UNSAFE.contains(&call.name.as_str())
    }
}

fn answer(call: &ScriptCall) -> ScriptReply {
    let number = |index: usize| call.args.get(index).and_then(Value::as_i64).unwrap_or(0);
    let text = |index: usize| call.args.get(index).and_then(Value::as_str).unwrap_or("");
    match call.name.as_str() {
        GET | COMMENT if number(0) == MISSING_ISSUE => {
            Err(failure(ErrorCode::NotFound, "no such issue"))
        }
        GET => Ok(json!({
            "id": number(0),
            "title": format!("Issue {}", number(0)),
            "open": number(0) % 2 == 1,
        })),
        COMMENT => Ok(json!({ "issue": number(0), "chars": text(1).len() })),
        READ => Ok(json!(format!("{}: buy milk\nfix the parser", text(0)))),
        WRITE => Ok(json!({ "path": text(0), "bytes": text(1).len() })),
        STATUS => Ok(json!({ "done": number(1) >= DONE_AFTER })),
        FETCH if text(0).starts_with(SLOW) && call.timeout.is_some() => {
            Err(failure(ErrorCode::Timeout, "the call ran past its timeout"))
        }
        FETCH => Ok(json!({ "url": text(0), "status": OK_STATUS })),
        NOW => Ok(json!(NOW_UNIX_MS)),
        name => Err(failure(ErrorCode::NotFound, format!("no member {name}"))),
    }
}

fn commissioned(call: &ScriptCall) -> ScriptReply {
    let text = |index: usize| call.args.get(index).and_then(Value::as_str).unwrap_or("");
    Ok(json!({ "target": text(0), "outcome": format!("{} did: {}", text(0), text(1)) }))
}

fn failure(code: ErrorCode, message: impl Into<String>) -> ScriptError {
    ScriptError::new(ScriptErrorKind::Runtime, message).with_code(code)
}
