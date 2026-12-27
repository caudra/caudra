//! What `ctx.decisions` and `ctx.embeddings` share: who asks, and why the endpoint the user set
//! up gave no answer.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::engine::ErrorKind;
use crate::host::HostFailure;
use crate::http::Refusal;

pub const UNKNOWN_OPTION: &str = "is not an option of";

/// Who asks, for the decision log and the spend it books.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub app: String,
    /// The tool running, or the trigger whose handler runs.
    pub runner: String,
    pub handler: bool,
}

/// Why the endpoint gave no answer, when the host knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointCause {
    /// None is set up.
    NotConfigured,
    /// It needs a key and none is saved.
    Credential,
    /// It refused the key (HTTP 401).
    Refused,
    /// It took the key and refused access to the model, for its plan or region (HTTP 403).
    Forbidden,
    /// Its quota or rate limit is spent.
    Budget,
}

/// A call that has no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointFailure {
    pub failure: HostFailure,
    pub cause: Option<EndpointCause>,
}

impl From<HostFailure> for EndpointFailure {
    fn from(failure: HostFailure) -> Self {
        Self {
            failure,
            cause: None,
        }
    }
}

/// How a call is written: its name, what its map may hold, and which of that is the list it
/// counts.
pub(crate) struct Signature {
    pub(crate) call: String,
    pub(crate) arguments: &'static [&'static str],
    pub(crate) options: &'static [&'static str],
    pub(crate) items: &'static str,
}

/// Stops a run that did not declare its calls, or made the last of the `max` it may make.
pub(crate) fn admit(
    declared: bool,
    undeclared: &str,
    made: u32,
    max: u32,
    calls: &str,
) -> Result<(), Refusal> {
    if !declared {
        return Err(Refusal::Stop(ErrorKind::Capability, undeclared.to_owned()));
    }
    if made >= max {
        return Err(Refusal::Stop(
            ErrorKind::Limit,
            format!("a run makes at most {max} {calls} calls"),
        ));
    }
    Ok(())
}

impl Signature {
    /// The call's map and the length of its list, refused when a key is none of the call's.
    pub(crate) fn read(&self, arguments: Value) -> Result<(Map<String, Value>, usize), Refusal> {
        let Value::Object(arguments) = arguments else {
            return Err(Refusal::Invalid(format!(
                "{} options must be an object",
                self.call
            )));
        };
        if let Some(unknown) = arguments.keys().find(|key| {
            !self.arguments.contains(&key.as_str()) && !self.options.contains(&key.as_str())
        }) {
            return Err(Refusal::Invalid(format!(
                "{unknown} {UNKNOWN_OPTION} {}",
                self.call
            )));
        }
        let items = arguments
            .get(self.items)
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        Ok((arguments, items))
    }
}
