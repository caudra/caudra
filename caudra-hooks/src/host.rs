//! The ABI between one firing and the session it runs in. The engine checks capabilities, trust
//! and the per-firing limits before a request reaches the host, so a host performs effects and
//! reports what the outside world did: a [`Failure`] the script may catch, or a refusal or
//! [`Interruption`] that ends the firing.

use std::str::FromStr;
use std::time::Duration;

use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use workcell_js_runtime::{StopHandle, canonical_json, sha256_hex};

use crate::limits::LimitRefusal;
use crate::untrusted::Untrusted;

/// The longest `expires` a `message` or `set_goal` delivery may wait.
pub const MAX_EXPIRES: Duration = Duration::from_hours(7 * 24);
pub const MAX_GIT_COMMITS: u32 = 10_000;
const JOURNAL_JSON: &str = "a request is plain JSON data";
/// Between a [`Failure`]'s kind and its message, in its text.
const FAILURE_SEPARATOR: &str = ": ";

pub type HostResult<T> = Result<T, HostError>;

/// The session a firing runs in. Host calls arrive one at a time, in call order, on the thread
/// that runs the firing.
pub trait HookHost {
    /// Unix milliseconds. A dry run answers the time of the firing it replays.
    fn now_ms(&self) -> i64;
    /// A read-only comparison with a local branch. Queries are not actions or journal entries.
    fn git_compare(&self, base: &str) -> Result<Option<GitCompare>, Failure>;
    /// Polled between host calls, so a pause, disarm or shutdown ends the firing there.
    fn interrupted(&self) -> Option<Interruption>;
    /// Takes the handle that stops the running script at its next interrupt poll, for a pause,
    /// disarm or shutdown that arrives while the script computes.
    fn watch(&self, _stop: StopHandle) {}
    /// Asked before the firing's first action that [`ActionKind::charges`]: cooldown,
    /// `max_per_hour` and the failure backoff. `Ok` charges the firing as acting.
    fn admit(&self) -> Result<(), LimitRefusal>;
    /// Performs one request, journaling it as it starts and as it ends.
    fn act(&self, site: CallSite, request: ActionRequest) -> HostResult<ActionReply>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitCompare {
    pub branch: Option<Untrusted>,
    pub head: String,
    pub base_head: String,
    pub ahead: u32,
    pub behind: u32,
    pub operation: Option<GitOperation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GitOperation {
    Merge,
    Rebase,
    CherryPick,
    Revert,
    Bisect,
}

/// Where a request sits in its firing: its place in call order, and the position of the call
/// in the script when the runtime reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CallSite {
    pub seq: u32,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    Message,
    SetGoal,
    Notify,
    Reply,
    Pause,
    Done,
    Log,
}

/// A host function call after the engine checked it. Serialized, it is the journal's request
/// body, tagged with its `kind`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActionRequest {
    Message(MessageRequest),
    SetGoal(GoalRequest),
    Notify {
        text: String,
    },
    /// Answers the sender of the consumed message the firing handles.
    Reply {
        text: String,
    },
    /// Sets the session's pause latch. Other firings stop, but the calling firing runs on to its
    /// end, so it can still notify about the pause.
    Pause {
        reason: String,
    },
    Done {
        reason: String,
    },
    Log {
        text: String,
    },
}

/// Queues text for this session's model.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MessageRequest {
    /// Trusted: it becomes this session's instructions.
    pub text: String,
    /// Shown to the model only inside a framed, untrusted JSON block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attach: Option<Value>,
    pub delivery: DeliveryMode,
    /// At most [`MAX_EXPIRES`].
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "optional_duration"
    )]
    pub expires: Option<Duration>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    /// Starts a turn once the session settles.
    #[default]
    Next,
    /// Joins a running turn before its next model request, or starts one when idle.
    Guide,
}

/// Sets the session goal and queues its kickoff turn like a `next` message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GoalRequest {
    /// Trusted: it becomes this session's goal.
    pub condition: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub continuation_limit: Option<u32>,
    /// Replaces an active goal instead of failing with [`FailureKind::GoalActive`]. A goal
    /// autopilot owns still fails, with [`FailureKind::GoalOwnedByAutopilot`].
    pub replace: bool,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "optional_duration"
    )]
    pub expires: Option<Duration>,
}

/// What the host answers. Serialized, it is the journal's result body.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ActionReply {
    Done,
    GoalSet(GoalSet),
    Sent(SendReceipt),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalSet {
    /// The condition as the goal stored it.
    pub condition: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendReceipt {
    pub status: SendStatus,
    pub message_id: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendStatus {
    Queued,
    Held,
    /// The delivery may have been accepted before the connection failed: sending again could
    /// deliver it twice.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostError {
    /// The outside world failed: the script may catch it as an `HookError` with `kind` and `message`.
    #[error(transparent)]
    Failure(#[from] Failure),
    /// Policy the host enforces, such as the origin a `url_env` resolved to. Ends the firing.
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Interrupted(#[from] Interruption),
}

/// A failure a script may catch: `catch (err)` binds an `HookError` with `kind` and `message`. Its text, which
/// storage keeps as the action's error, parses back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[error("{}{FAILURE_SEPARATOR}{message}", .kind.as_str())]
pub struct Failure {
    pub kind: FailureKind,
    pub message: String,
}

impl FromStr for Failure {
    type Err = MalformedFailure;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (kind, message) = text.split_once(FAILURE_SEPARATOR).ok_or(MalformedFailure)?;
        let kind =
            serde_json::from_value(Value::String(kind.to_owned())).map_err(|_| MalformedFailure)?;
        Ok(Self::new(kind, message))
    }
}

/// Text that is not a [`Failure`]'s.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a failure's text is a known kind, {FAILURE_SEPARATOR:?}, then its message")]
pub struct MalformedFailure;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    Refused,
    RateLimited,
    Unavailable,
    ReadOnly,
    /// `reply()` to a message a script sent.
    NoReplyTarget,
    /// `set_goal` without `replace: true` while another goal is active.
    GoalActive,
    /// `set_goal` while the active goal is the one autopilot set, even with `replace: true`.
    GoalOwnedByAutopilot,
    InvalidArgument,
    /// An ordinary JavaScript error.
    Script,
}

/// Why a firing stopped from outside. Uncatchable; the firing's state changes are discarded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum Interruption {
    #[error("hooks are paused in this session")]
    Paused,
    #[error("the hook was disarmed")]
    Disarmed,
    #[error("the hook was armed again with another spec or other args")]
    Replaced,
    #[error("the session is closing")]
    Shutdown,
}

impl ActionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::SetGoal => "set_goal",
            Self::Notify => "notify",
            Self::Reply => "reply",
            Self::Pause => "pause",
            Self::Done => "done",
            Self::Log => "log",
        }
    }

    /// The first such action asks [`HookHost::admit`]. A log line costs nothing, and
    /// pausing or finishing must work while a limit holds.
    pub const fn charges(self) -> bool {
        !matches!(self, Self::Log | Self::Pause | Self::Done)
    }

    /// Queues an outbox item for this session's model.
    pub const fn delivers(self) -> bool {
        matches!(self, Self::Message | Self::SetGoal)
    }
}

impl ActionRequest {
    /// The journal's request body, which [`request_hash`] keys: the request tagged with its
    /// kind.
    pub fn to_journal(&self) -> Value {
        serde_json::to_value(self).expect(JOURNAL_JSON)
    }

    pub const fn kind(&self) -> ActionKind {
        match self {
            Self::Message(_) => ActionKind::Message,
            Self::SetGoal(_) => ActionKind::SetGoal,
            Self::Notify { .. } => ActionKind::Notify,
            Self::Reply { .. } => ActionKind::Reply,
            Self::Pause { .. } => ActionKind::Pause,
            Self::Done { .. } => ActionKind::Done,
            Self::Log { .. } => ActionKind::Log,
        }
    }
}

impl FailureKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Refused => "refused",
            Self::RateLimited => "rate_limited",
            Self::Unavailable => "unavailable",
            Self::ReadOnly => "read_only",
            Self::NoReplyTarget => "no_reply_target",
            Self::GoalActive => "goal_active",
            Self::GoalOwnedByAutopilot => "goal_owned_by_autopilot",
            Self::InvalidArgument => "invalid_argument",
            Self::Script => "script",
        }
    }
}

impl Failure {
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

/// Keys a journaled request, so a dry run can answer from the firing it replays.
pub fn request_hash(request: &Value) -> String {
    sha256_hex(&[canonical_json(request).as_bytes()])
}

fn optional_duration<S: Serializer>(
    duration: &Option<Duration>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match duration {
        Some(duration) => serializer.collect_str(&humantime::format_duration(*duration)),
        None => serializer.serialize_none(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    const NUDGE: &str = "Finish the current step.";
    const SEPARATED_MESSAGE: &str = "GitHub said: 502: bad gateway";
    const JOURNAL_SHAPE: &str = "the journal body is the request tagged with its kind";

    #[test_case(
        ActionRequest::Message(MessageRequest {
            text: NUDGE.into(),
            attach: None,
            delivery: DeliveryMode::Guide,
            expires: Some(Duration::from_mins(10)),
        }),
        json!({ "kind": "message", "text": NUDGE, "delivery": "guide", "expires": "10m" });
        "guided_message"
    )]
    #[test_case(
        ActionRequest::Pause { reason: NUDGE.into() },
        json!({ "kind": "pause", "reason": NUDGE });
        "pause"
    )]
    fn requests_journal_as_tagged_json(request: ActionRequest, expected: Value) {
        assert_eq!(request.to_journal(), expected, "{JOURNAL_SHAPE}");
        assert_eq!(
            serde_json::to_value(request.kind()).unwrap(),
            expected["kind"],
            "{JOURNAL_SHAPE}"
        );
    }

    #[test_case(ActionKind::Message => (true, true); "message")]
    #[test_case(ActionKind::SetGoal => (true, true); "set_goal")]
    #[test_case(ActionKind::Reply => (true, false); "reply")]
    #[test_case(ActionKind::Pause => (false, false); "pause")]
    #[test_case(ActionKind::Done => (false, false); "done")]
    #[test_case(ActionKind::Log => (false, false); "log")]
    fn action_kinds_charge_and_deliver(kind: ActionKind) -> (bool, bool) {
        (kind.charges(), kind.delivers())
    }

    #[test_case(FailureKind::NoReplyTarget; "no_reply_target")]
    #[test_case(FailureKind::GoalActive; "goal_active")]
    #[test_case(FailureKind::GoalOwnedByAutopilot; "goal_owned_by_autopilot")]
    fn failure_kinds_serialize_as_their_script_names(kind: FailureKind) {
        assert_eq!(serde_json::to_value(kind).unwrap(), json!(kind.as_str()));
    }

    #[test_case(FailureKind::Refused; "refused")]
    #[test_case(FailureKind::RateLimited; "rate_limited")]
    #[test_case(FailureKind::Unavailable; "unavailable")]
    #[test_case(FailureKind::ReadOnly; "read_only")]
    #[test_case(FailureKind::NoReplyTarget; "no_reply_target")]
    #[test_case(FailureKind::GoalActive; "goal_active")]
    #[test_case(FailureKind::GoalOwnedByAutopilot; "goal_owned_by_autopilot")]
    #[test_case(FailureKind::InvalidArgument; "invalid_argument")]
    #[test_case(FailureKind::Script; "script")]
    fn a_failure_parses_back_from_its_text(kind: FailureKind) {
        let failure = Failure::new(kind, SEPARATED_MESSAGE);
        assert_eq!(failure.to_string().parse::<Failure>(), Ok(failure));
    }

    #[test_case("timeout"; "no_separator")]
    #[test_case("timed_out: the request took too long"; "unknown_kind")]
    #[test_case("Timeout: the request took too long"; "kind_spelled_otherwise")]
    #[test_case(": the request took too long"; "no_kind")]
    fn other_text_is_not_a_failure(text: &str) {
        assert_eq!(text.parse::<Failure>(), Err(MalformedFailure));
    }
}
