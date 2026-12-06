//! The control surface a hook runtime exposes: requests that answer, signals the
//! frontends send without waiting, and what a delivery claim carries. Everything serializes, so
//! an SDK can carry it unchanged.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::event::{GoalFinishedDetail, IdleDetail, InputKind, SessionView, TurnOutcome};
use crate::host::DeliveryMode;
use crate::snapshot::{
    ArmOrigin, FiringDetail, FiringSummary, HookDetail, HookSnapshot, PauseSource,
    SessionControlsView, SettleBlocker, WaitReason,
};
use crate::spec::HookSpec;

pub const UNAVAILABLE: &str = "hooks are unavailable here: the experimental hooks \
     feature is off, or the session's runtime stopped";
pub const LIST_HINT: &str = "list the hooks to see the ones this session registered";
pub const NOT_WAITING: &str = "is no longer waiting: it already ran, was delivered or was dropped";
pub const NOT_SAVED: &str = "is not saved yet, and its hooks persist only with it";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum HookRequest {
    /// Every hook this session registered.
    List,
    /// Registers `spec` under `name` and arms it, replacing an earlier hook of that name; without
    /// `spec`, arms the stored one again. Without args, the stored ones or the defaults apply.
    Arm {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spec: Option<Box<HookSpec>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<Value>,
        origin: ArmOrigin,
    },
    Disarm {
        name: String,
    },
    /// One hook's binding, state and newest firings: this session's, or another session's
    /// when `session_id` names one.
    Inspect {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    /// One firing's trace, from any session.
    Firing {
        fire_id: String,
    },
    Drop(DropTarget),
    Pause {
        by: PauseSource,
    },
    Resume,
    /// This session's newest firings, of one hook or all; or one firing's trace when
    /// `fire_id` names it.
    History {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fire_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
}

/// What a human drops from the queue or the outbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DropTarget {
    /// A queued or deferred firing. A consumed message it holds is released.
    Firing {
        fire_id: String,
    },
    OutboxItem {
        fire_id: String,
        seq: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum HookResponse {
    Hooks(Vec<HookSnapshot>),
    Hook(Box<HookSnapshot>),
    Detail(Box<HookDetail>),
    Firing(Box<FiringDetail>),
    Firings(Vec<FiringSummary>),
    Controls(Box<SessionControlsView>),
    Ack,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum HookError {
    #[error("{UNAVAILABLE}")]
    Unavailable,
    #[error("unknown hook {name:?}; {LIST_HINT}")]
    UnknownHook { name: String },
    #[error("hook {name:?} is invalid: {reason}")]
    Invalid { name: String, reason: String },
    #[error("hook {name:?} rejected its args: {reason}")]
    Args { name: String, reason: String },
    #[error("arming hook {name:?} was refused: {reason}")]
    Refused { name: String, reason: String },
    #[error("unknown hook firing {fire_id:?}")]
    UnknownFiring { fire_id: String },
    #[error("{} {NOT_WAITING}", waiting_label(.fire_id, .seq))]
    NotWaiting {
        fire_id: String,
        /// Names one of the firing's actions, such as an outbox item, rather than the firing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
    },
    /// Bindings, sources and firings belong to the session's saved record and cascade from it.
    #[error("hook storage: session {session_id} {NOT_SAVED}")]
    SessionNotSaved { session_id: String },
    #[error("hook storage: {0}")]
    Storage(String),
    #[error("hook runtime: {0}")]
    Internal(String),
}

/// What the frontends tell the runtime without waiting for an answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum SessionSignal {
    /// The session as events show it, sent at spawn and whenever a field changes. The runtime
    /// keeps the latest and copies it into every event.
    Facts(Box<SessionView>),
    /// The session's record exists now, so the runtime may write.
    Saved,
    /// The session settled after a busy period, with what the period led to.
    Settled(Box<IdleDetail>),
    /// The session is not settled, and why, for the inspector's Overview. An empty list reports
    /// a session that settled with no run behind it, so no `idle` fires.
    Busy {
        blockers: Vec<SettleBlocker>,
    },
    /// The session waits on a person; `tool` names the tool a `permission` prompt is for. The
    /// same `input` and `tool` again is the same wait, and restarts its `after` delays without
    /// firing twice; a different tool is a new wait.
    NeedsInput {
        input: InputKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
    },
    InputResolved,
    GoalFinished(Box<GoalFinishedDetail>),
    /// Human input clears the pause latch; the runtime then fires `armed` with reason
    /// `unpaused`.
    HumanInput,
    Pause {
        by: PauseSource,
    },
    /// A run ended, so the delivery backoff can count an error or reset.
    RunEnded(TurnOutcome),
}

/// What the claimant knows when it asks the outbox for an item. The runtime adds its own latch,
/// turn rate, unattended cap and backoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryGate {
    /// `Next` when a frontend would start a turn; `Guide` when a running turn claims before its
    /// next model request, which only `guide` items join.
    pub mode: DeliveryMode,
    pub settled: bool,
    pub prompt_queued: bool,
    pub modal_open: bool,
    /// Peer messages or group work wait, and go first.
    pub peers_first: bool,
    pub now: i64,
}

/// A delivery handed to the frontend, which turns it into a hook message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxClaim {
    pub hook: String,
    pub fire_id: String,
    pub seq: u64,
    /// Trusted: it becomes the session's instructions.
    pub text: String,
    /// The item's `attach` value, already framed as an untrusted block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attach: Option<String>,
    /// The reason of the `done()` request applied when this firing finalized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_reason: Option<String>,
    /// The goal a `set_goal` item sets before its kickoff turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<GoalClaim>,
}

/// The goal of a `set_goal` item, as its journaled request holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalClaim {
    pub condition: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation_limit: Option<u32>,
    /// Replaces an active goal instead of failing.
    #[serde(default)]
    pub replace: bool,
}

impl DeliveryGate {
    /// Why the claimant cannot take an item now. A running turn takes `guide` items as they
    /// come; anything that starts a turn waits for a settled session with nobody ahead of it.
    pub fn wait_reason(&self) -> Option<WaitReason> {
        if self.mode == DeliveryMode::Guide && !self.settled {
            None
        } else if self.prompt_queued {
            Some(WaitReason::HumanPromptQueued)
        } else if self.modal_open {
            Some(WaitReason::ModalOpen)
        } else if !self.settled {
            Some(WaitReason::Busy)
        } else if self.peers_first {
            Some(WaitReason::PeersFirst)
        } else {
            None
        }
    }
}

fn waiting_label(fire_id: &str, seq: &Option<u64>) -> String {
    match seq {
        Some(seq) => format!("hook action {fire_id}#{seq}"),
        None => format!("hook firing {fire_id:?}"),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::host::{ActionRequest, GoalRequest};

    const NAME: &str = "goal-chain";
    const FIRE_ID: &str = "fire-1";
    const GOAL: &str = "the tests pass";
    const TOOL: &str = "shell";
    const STORAGE_DETAIL: &str = "database is locked";
    const UNKNOWN_PREFIX: &str = "unknown hook \"goal-chain\"; ";
    const FIRING_NOT_WAITING: &str =
        "hook firing \"fire-1\" is no longer waiting: it already ran, was delivered or was dropped";
    const ACTION_NOT_WAITING: &str =
        "hook action fire-1#2 is no longer waiting: it already ran, was delivered or was dropped";
    const STORAGE_MESSAGE: &str = "hook storage: database is locked";
    const SESSION_ID: &str = "JhkVuqgZTbEZ6dQ5uNBnBs";
    const NOT_SAVED_MESSAGE: &str = "hook storage: session JhkVuqgZTbEZ6dQ5uNBnBs is not saved yet, and its hooks persist only with it";

    fn clear_gate(mode: DeliveryMode) -> DeliveryGate {
        DeliveryGate {
            mode,
            settled: true,
            prompt_queued: false,
            modal_open: false,
            peers_first: false,
            now: 0,
        }
    }

    #[test]
    fn requests_are_adjacently_tagged() {
        let request = HookRequest::Arm {
            name: NAME.into(),
            spec: None,
            args: Some(json!({"steps": ["a"]})),
            origin: ArmOrigin::Manual,
        };

        let json = serde_json::to_value(&request).unwrap();

        assert_eq!(json["kind"], "arm");
        assert_eq!(json["detail"]["origin"], "manual");
        let back: HookRequest = serde_json::from_value(json).unwrap();
        assert_eq!(back, request);
        assert_eq!(
            serde_json::to_value(HookRequest::Resume).unwrap(),
            json!({"kind": "resume"})
        );
        let drop = HookRequest::Drop(DropTarget::OutboxItem {
            fire_id: FIRE_ID.into(),
            seq: 2,
        });
        let json = serde_json::to_value(&drop).unwrap();
        assert_eq!(
            json,
            json!({"kind": "drop", "detail": {"kind": "outbox_item", "fire_id": FIRE_ID, "seq": 2}})
        );
        assert_eq!(serde_json::from_value::<HookRequest>(json).unwrap(), drop);
    }

    #[test]
    fn optional_request_fields_may_be_omitted() {
        let history: HookRequest =
            serde_json::from_value(json!({"kind": "history", "detail": {}})).unwrap();
        let inspect: HookRequest =
            serde_json::from_value(json!({"kind": "inspect", "detail": {"name": NAME}})).unwrap();

        assert_eq!(
            history,
            HookRequest::History {
                name: None,
                fire_id: None,
                limit: None,
            }
        );
        assert_eq!(
            inspect,
            HookRequest::Inspect {
                name: NAME.into(),
                session_id: None,
            }
        );
    }

    #[test]
    fn responses_round_trip() {
        let response = HookResponse::Ack;

        let json = serde_json::to_value(&response).unwrap();

        assert_eq!(json, json!({"kind": "ack"}));
        assert_eq!(
            serde_json::from_value::<HookResponse>(json).unwrap(),
            response
        );
    }

    #[test_case(HookError::Unavailable, UNAVAILABLE; "unavailable")]
    #[test_case(HookError::UnknownHook { name: NAME.into() }, &format!("{UNKNOWN_PREFIX}{LIST_HINT}"); "unknown_hook")]
    #[test_case(HookError::NotWaiting { fire_id: FIRE_ID.into(), seq: None }, FIRING_NOT_WAITING; "firing_not_waiting")]
    #[test_case(HookError::NotWaiting { fire_id: FIRE_ID.into(), seq: Some(2) }, ACTION_NOT_WAITING; "action_not_waiting")]
    #[test_case(HookError::SessionNotSaved { session_id: SESSION_ID.into() }, NOT_SAVED_MESSAGE; "session_not_saved")]
    #[test_case(HookError::Storage(STORAGE_DETAIL.into()), STORAGE_MESSAGE; "storage")]
    fn errors_read_well_and_round_trip(error: HookError, message: &str) {
        assert_eq!(error.to_string(), message);
        let json = serde_json::to_value(&error).unwrap();
        assert_eq!(serde_json::from_value::<HookError>(json).unwrap(), error);
    }

    #[test]
    fn a_goal_claim_reads_the_journaled_set_goal_request() {
        let request = ActionRequest::SetGoal(GoalRequest {
            condition: GOAL.into(),
            continuation_limit: Some(5),
            replace: true,
            expires: Some(Duration::from_secs(3600)),
        });

        let journaled = serde_json::to_value(&request).unwrap();
        let claim: GoalClaim = serde_json::from_value(journaled).unwrap();

        assert_eq!(
            claim,
            GoalClaim {
                condition: GOAL.into(),
                continuation_limit: Some(5),
                replace: true,
            }
        );
    }

    #[test_case(clear_gate(DeliveryMode::Settled) => None; "settled_and_clear")]
    #[test_case(DeliveryGate { prompt_queued: true, ..clear_gate(DeliveryMode::Settled) } => Some(WaitReason::HumanPromptQueued); "human_prompt_first")]
    #[test_case(DeliveryGate { modal_open: true, ..clear_gate(DeliveryMode::Settled) } => Some(WaitReason::ModalOpen); "modal_open")]
    #[test_case(DeliveryGate { settled: false, ..clear_gate(DeliveryMode::Settled) } => Some(WaitReason::Busy); "busy")]
    #[test_case(DeliveryGate { peers_first: true, ..clear_gate(DeliveryMode::Settled) } => Some(WaitReason::PeersFirst); "peers_first")]
    #[test_case(DeliveryGate { settled: false, prompt_queued: true, ..clear_gate(DeliveryMode::Guide) } => None; "running_turn_takes_guide")]
    #[test_case(DeliveryGate { modal_open: true, ..clear_gate(DeliveryMode::Guide) } => Some(WaitReason::ModalOpen); "idle_guide_starts_a_turn")]
    fn delivery_gates(gate: DeliveryGate) -> Option<WaitReason> {
        gate.wait_reason()
    }

    #[test_case(SessionSignal::Saved, json!({"kind": "saved"}); "saved")]
    #[test_case(SessionSignal::Busy { blockers: vec![SettleBlocker::PromptQueued] }, json!({"kind": "busy", "detail": {"blockers": [{"kind": "prompt_queued"}]}}); "busy")]
    #[test_case(SessionSignal::NeedsInput { input: InputKind::Permission, tool: Some(TOOL.into()) }, json!({"kind": "needs_input", "detail": {"input": "permission", "tool": TOOL}}); "needs_input_with_its_tool")]
    #[test_case(SessionSignal::NeedsInput { input: InputKind::Question, tool: None }, json!({"kind": "needs_input", "detail": {"input": "question"}}); "needs_input_without_a_tool")]
    fn signals_keep_their_wire_shape(signal: SessionSignal, expected: Value) {
        let json = serde_json::to_value(&signal).unwrap();

        assert_eq!(json, expected);
        assert_eq!(
            serde_json::from_value::<SessionSignal>(json).unwrap(),
            signal
        );
    }
}
