//! What crosses between the guest and the gateway: the synchronous calls the prelude makes, the
//! host calls it starts, and the values and errors that answer them.
//!
//! Only JSON crosses. The guest's `JSON.stringify` already turns `NaN` and `Infinity` into `null`
//! and drops `undefined` members, and the prelude refuses a `BigInt` or a cycle with a
//! `TypeError`. Replies follow [`safe_integers`].

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use workcell_js_runtime::{HostCall, Stop, safe_integers};

use super::store::{SharedState, lock};
use crate::code::names::HELP;
use crate::code::runner::{
    ErrorCode, ScriptCall, ScriptError, ScriptErrorKind, ScriptHost, ScriptReply,
};

const NAMESPACES: &str = "namespaces";
const PRINT: &str = "print";
const STORE: &str = "store";
const LOAD: &str = "load";
const STDERR_STREAMS: &[&str] = &["warn", "error"];
const MEMBER_SEPARATOR: char = '.';
const NOT_JSON: &str = "the call did not arrive as its JSON request";
pub(super) const GONE: &str =
    "existed when this run started and is gone or bound elsewhere now, so the call was not made";
pub(super) const UNSTARTED: &str =
    "was not connected when this run started, so the call was not made";

/// The synchronous calls the prelude makes, answered `{"ok": …}` or `{"err": "…"}`. `namespaces`
/// are the ones the run started with, so a resume sees the globals the run first saw.
pub(super) fn sync_host(
    namespaces: Vec<String>,
    shared: SharedState,
) -> impl FnMut(&str, &str) -> Result<String, Stop> + Send + 'static {
    move |name: &str, args: &str| {
        let args: Vec<Value> = serde_json::from_str(args).map_err(|error| Stop {
            reason: format!("the prelude sent {name} arguments that are not JSON: {error}"),
        })?;
        let text = |index: usize| args.get(index).and_then(Value::as_str);
        let reply = match (name, text(0)) {
            (NAMESPACES, _) => Ok(json!(namespaces)),
            (PRINT, Some(stream)) => {
                let mut shared = lock(&shared);
                let capture = match STDERR_STREAMS.contains(&stream) {
                    true => &mut shared.stderr,
                    false => &mut shared.stdout,
                };
                capture.push_line(text(1).unwrap_or_default());
                Ok(Value::Null)
            }
            (STORE, Some(key)) => lock(&shared)
                .store(key, text(1).map(str::to_owned))
                .map(|()| Value::Null),
            (LOAD, Some(key)) => Ok(json!(lock(&shared).load(key))),
            _ => {
                return Err(Stop {
                    reason: format!("the prelude made an unknown synchronous call {name}"),
                });
            }
        };
        Ok(match reply {
            Ok(value) => json!({ "ok": value }),
            Err(message) => json!({ "err": message }),
        }
        .to_string())
    }
}

/// What the prelude sends for one host call: its arguments, and the smallest `withTimeout()`
/// around it.
#[derive(Deserialize)]
struct Request {
    args: Vec<Value>,
    timeout_ms: Option<u64>,
}

#[derive(Serialize)]
struct Rejection<'a> {
    name: &'static str,
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<&'static str>,
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    suggestions: &'a [String],
}

/// The gateway call a guest host call of run `run_id` stands for: `help`, or `namespace.member`.
pub(super) fn script_call(
    host: &dyn ScriptHost,
    run_id: &str,
    call: &HostCall,
) -> Result<ScriptCall, ScriptError> {
    let Request { args, timeout_ms } = serde_json::from_str(&call.args).map_err(|_| {
        ScriptError::new(ScriptErrorKind::Type, NOT_JSON).with_code(ErrorCode::InvalidInput)
    })?;
    let (namespace, name) = match call.name.split_once(MEMBER_SEPARATOR) {
        Some((namespace, member)) => (Some(namespace), member),
        None => (None, call.name.as_str()),
    };
    Ok(ScriptCall {
        timeout: timeout_ms.map(Duration::from_millis),
        key: Some(format!("{run_id}:{}", call.id.0)),
        ..host.javascript_call(namespace, name, args)
    })
}

/// Why a call on `namespace`, which the run started with and the host no longer defines or binds
/// otherwise, was not made.
pub(super) fn gone(namespace: &str) -> ScriptError {
    ScriptError::new(ScriptErrorKind::Runtime, format!("`{namespace}` {GONE}"))
        .with_code(ErrorCode::Unavailable)
}

/// Why a call reaching `namespace`, which the run did not start with, was not made.
pub(super) fn unstarted(namespace: &str) -> ScriptError {
    ScriptError::new(
        ScriptErrorKind::Runtime,
        format!("`{namespace}` {UNSTARTED}"),
    )
    .with_code(ErrorCode::Unavailable)
}

pub(super) fn is_help(call: &HostCall) -> bool {
    call.name == HELP
}

/// How a reply settles the guest's promise: the JSON of a value, or the [`rejection`] of an error.
pub(super) fn settlement(reply: ScriptReply) -> Result<String, String> {
    match reply {
        Ok(value) => Ok(safe_integers(value).to_string()),
        Err(error) => Err(rejection(&error)),
    }
}

/// The JSON the prelude's `reject` hook builds an error from.
pub(super) fn rejection(error: &ScriptError) -> String {
    let rejection = Rejection {
        name: error_name(error.kind),
        message: &error.message,
        code: error.code.map(ErrorCode::as_str),
        suggestions: &error.suggestions,
    };
    serde_json::to_string(&rejection).unwrap_or_else(|_| unreachable!("strings serialize"))
}

fn error_name(kind: ScriptErrorKind) -> &'static str {
    match kind {
        ScriptErrorKind::Runtime => "Error",
        ScriptErrorKind::Permission => "PermissionError",
        ScriptErrorKind::Type | ScriptErrorKind::Attribute => "TypeError",
        ScriptErrorKind::Value => "RangeError",
        ScriptErrorKind::Name => "ReferenceError",
    }
}
