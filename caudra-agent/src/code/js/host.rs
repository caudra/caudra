//! What crosses between the guest and the gateway: the synchronous calls the prelude makes, the
//! host calls it starts, and the values and errors that answer them.
//!
//! Only JSON crosses. The guest's `JSON.stringify` already turns `NaN` and `Infinity` into `null`
//! and drops `undefined` members, and the prelude refuses a `BigInt` or a cycle with a
//! `TypeError`. A reply's integers past `Number.MAX_SAFE_INTEGER` arrive as decimal strings rather
//! than as numbers JavaScript would silently round.

use std::sync::Arc;

use serde_json::{Number, Value, json};
use workcell_js_runtime::{HostCall, Stop};

use super::store::{SharedState, lock};
use crate::code::names::HELP;
use crate::code::runner::{ScriptCall, ScriptError, ScriptErrorKind, ScriptHost, ScriptReply};

/// `Number.MAX_SAFE_INTEGER`: 2^53 - 1.
pub(super) const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

const NAMESPACES: &str = "namespaces";
const PRINT: &str = "print";
const STORE: &str = "store";
const LOAD: &str = "load";
const STDERR_STREAMS: &[&str] = &["warn", "error"];
const MEMBER_SEPARATOR: char = '.';
const NOT_JSON: &str = "the arguments did not arrive as a JSON list";

/// The synchronous calls the prelude makes, answered `{"ok": …}` or `{"err": "…"}`.
pub(super) fn sync_host(
    host: Arc<dyn ScriptHost>,
    shared: SharedState,
) -> impl FnMut(&str, &str) -> Result<String, Stop> + Send + 'static {
    move |name: &str, args: &str| {
        let args: Vec<Value> = serde_json::from_str(args).map_err(|error| Stop {
            reason: format!("the prelude sent {name} arguments that are not JSON: {error}"),
        })?;
        let text = |index: usize| args.get(index).and_then(Value::as_str);
        let reply = match (name, text(0)) {
            (NAMESPACES, _) => Ok(json!(host.namespaces())),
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

/// The gateway call a guest host call stands for: `help`, or `namespace.member`.
pub(super) fn script_call(
    host: &dyn ScriptHost,
    call: &HostCall,
) -> Result<ScriptCall, ScriptError> {
    let args: Vec<Value> = serde_json::from_str(&call.args)
        .map_err(|_| ScriptError::new(ScriptErrorKind::Type, NOT_JSON))?;
    let (namespace, name) = match call.name.split_once(MEMBER_SEPARATOR) {
        Some((namespace, member)) => (Some(namespace), member),
        None => (None, call.name.as_str()),
    };
    Ok(host.javascript_call(namespace, name, args))
}

pub(super) fn is_help(call: &HostCall) -> bool {
    call.name == HELP
}

/// How a reply settles the guest's promise: the JSON of a value, or the message of an error led by
/// the name the prelude gives it.
pub(super) fn settlement(reply: ScriptReply) -> Result<String, String> {
    match reply {
        Ok(value) => Ok(safe_integers(value).to_string()),
        Err(error) => Err(format!("{}: {}", error_name(error.kind), error.message)),
    }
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

/// `value` with every integer JavaScript cannot hold exactly written as a decimal string.
pub(super) fn safe_integers(value: Value) -> Value {
    match value {
        Value::Number(number) if !is_safe(&number) => Value::String(number.to_string()),
        Value::Array(items) => Value::Array(items.into_iter().map(safe_integers).collect()),
        Value::Object(members) => Value::Object(
            members
                .into_iter()
                .map(|(key, value)| (key, safe_integers(value)))
                .collect(),
        ),
        value => value,
    }
}

fn is_safe(number: &Number) -> bool {
    match (number.as_u64(), number.as_i64()) {
        (Some(unsigned), _) => unsigned <= MAX_SAFE_INTEGER,
        (None, Some(signed)) => signed.unsigned_abs() <= MAX_SAFE_INTEGER,
        (None, None) => true,
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case(json!(MAX_SAFE_INTEGER), json!(MAX_SAFE_INTEGER) ; "the_largest_safe_integer_stays_a_number")]
    #[test_case(json!(MAX_SAFE_INTEGER + 1), json!("9007199254740992") ; "past_it_becomes_a_string")]
    #[test_case(json!(-(MAX_SAFE_INTEGER as i64) - 1), json!("-9007199254740992") ; "a_negative_one_too")]
    #[test_case(json!({"ids": [u64::MAX, 1.5]}), json!({"ids": ["18446744073709551615", 1.5]}) ; "nested_and_beside_floats")]
    fn a_reply_keeps_every_integer_exact(reply: Value, expected: Value) {
        assert_eq!(safe_integers(reply), expected);
    }
}
