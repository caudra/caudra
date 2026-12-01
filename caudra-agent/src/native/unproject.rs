//! [`FromWire`] turns an owned wire value back into the in-process value it was
//! projected from, for a front end that draws a session it reads over a link.
//!
//! It is the inverse of [`Project`]: `wire_struct!`, `wire_unit_enum!` and
//! `carried!` generate both directions, and each hand-written projection has its
//! reverse right below it. Handles that only mean something inside the host
//! come back empty. A [`WireLarge`] reference is read before the reverse, never
//! inside it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use super::frame::NativeError;
use super::payload::WireLarge;
use super::project::Project;

pub trait FromWire: Project + Sized {
    fn from_wire(wire: Self::Wire) -> Result<Self, NativeError>;
}

impl<T: FromWire> FromWire for Vec<T> {
    fn from_wire(wire: Vec<T::Wire>) -> Result<Self, NativeError> {
        wire.into_iter().map(T::from_wire).collect()
    }
}

impl<T: FromWire> FromWire for Option<T> {
    fn from_wire(wire: Option<T::Wire>) -> Result<Self, NativeError> {
        wire.map(T::from_wire).transpose()
    }
}

impl<T: FromWire> FromWire for Box<T> {
    fn from_wire(wire: Box<T::Wire>) -> Result<Self, NativeError> {
        T::from_wire(*wire).map(Box::new)
    }
}

impl<T: FromWire> FromWire for Arc<T> {
    fn from_wire(wire: T::Wire) -> Result<Self, NativeError> {
        T::from_wire(wire).map(Arc::new)
    }
}

impl FromWire for Arc<str> {
    fn from_wire(wire: String) -> Result<Self, NativeError> {
        Ok(wire.into())
    }
}

/// A static string the host named from its own constants, such as a decision's cause. Each
/// distinct value is leaked once and shared by every later copy, so the set stays as small as
/// the host's.
impl FromWire for &'static str {
    fn from_wire(wire: String) -> Result<Self, NativeError> {
        static INTERNED: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
        let mut interned = INTERNED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = interned.get(wire.as_str()) {
            return Ok(known);
        }
        let leaked: &'static str = wire.leak();
        interned.insert(leaked);
        Ok(leaked)
    }
}

impl<V: FromWire> FromWire for BTreeMap<String, V> {
    fn from_wire(wire: BTreeMap<String, V::Wire>) -> Result<Self, NativeError> {
        wire.into_iter()
            .map(|(key, value)| Ok((key, V::from_wire(value)?)))
            .collect()
    }
}

/// The value a [`WireLarge`] carried inline. A reference the front end has not read yet
/// fails: it is read with [`WireLarge::resolve`] before the event is reversed.
pub fn inline<T>(large: WireLarge<T>) -> Result<T, NativeError> {
    match large {
        WireLarge::Inline(value) => Ok(value),
        WireLarge::Reference(reference) => Err(NativeError::Unread { id: reference.id }),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::ptr;

    use caudra_providers::{Billing, ContentBlock, TokenUsage};
    use caudra_storage::autopilot::{AutopilotEnd, DecisionOutcome};
    use caudra_storage::sessions::PermissionMode;
    use caudra_workspace::PlanRef;
    use serde::Serialize;
    use serde_json::{Value, json};

    use super::*;
    use crate::agent::aside::{
        AsideChange, AsideDelta, AsideStepKind, ConversationMark, SuggestedAnswer, Suggestion,
    };
    use crate::autopilot::AutopilotCaveat;
    use crate::code::output::{CodeOutcome, Unobserved, UnobservedRejection};
    use crate::decisions::NoteAnchor;
    use crate::learning::LearnerStep;
    use crate::mcp::output::{DecisionHelper, McpHelper, McpOutput};
    use crate::native::{
        WireActivityChild, WireAsideChange, WireAsideDelta, WireAsideEnd, WireAsideOutcome,
        WireAsideStepKind, WireAsideToolStatus, WireAutopilotCaveat, WireAutopilotEvent,
        WireCallStage, WireCodeOutput, WireCompactOutcome, WireContentBlock, WireConversationMark,
        WireDecisionKind, WireEngagementSpend, WireLearnerStep, WireMcpOutput, WireNoteAnchor,
        WireSelectedMode, WireSessionGoal, WireSessionSelection, WireSessionStateChange,
        WireSubagentActivity, WireSubagentEnd, WireToolOutput, WireWakeSuppression,
    };
    use crate::session::{SelectedMode, SessionStateChange};
    use crate::types::{
        AutopilotEvent, BatchToolStatus, CompactOutcome, SubagentActivity, SubagentEnd, TextOutput,
        ToolOutput,
    };

    const TEXT: &str = "hello";
    const ID: &str = "toolu_1";
    const COUNT: u32 = 3;
    const SMALL: usize = 2;
    const MILLIS: u64 = 5;
    const COST: f64 = 0.5;

    fn json(value: &impl Serialize) -> Value {
        serde_json::to_value(value).expect("a wire value serializes")
    }

    /// Reverses each of `wires` and projects it again, which must give back exactly what was
    /// sent.
    fn each_reverses_to_itself<T: FromWire>(wires: Vec<T::Wire>)
    where
        T::Wire: Serialize + Clone,
    {
        for wire in wires {
            let back = T::from_wire(wire.clone()).expect("a wire value reverses");
            assert_eq!(json(&back.project()), json(&wire));
        }
    }

    #[test]
    fn every_tool_output_form_reverses_to_itself() {
        each_reverses_to_itself::<ToolOutput>(vec![
            WireToolOutput::Card(ToolOutput::Plain(TextOutput::from(TEXT.to_owned()))),
            WireToolOutput::Mcp(WireMcpOutput {
                output: McpOutput {
                    title: Some(TEXT.to_owned()),
                    ..McpOutput::default()
                },
                helper: Some(McpHelper::Decision(DecisionHelper::Rerank)),
            }),
            WireToolOutput::Code(Box::new(WireCodeOutput {
                code: TEXT.to_owned(),
                calls: Vec::new(),
                stdout: TEXT.to_owned(),
                result: Some(TEXT.to_owned()),
                outcome: CodeOutcome::Completed,
                state_note: Some(TEXT.to_owned()),
                printed_repeats: vec![SMALL],
                result_repeats: Some(SMALL),
                duration_ms: Some(MILLIS),
                unobserved: Unobserved {
                    rejections: vec![UnobservedRejection {
                        name: TEXT.to_owned(),
                        message: TEXT.to_owned(),
                        code: Some(TEXT.to_owned()),
                    }],
                    more: SMALL,
                },
                printed_truncated: true,
            })),
        ]);
    }

    #[test]
    fn every_content_block_reverses_to_itself() {
        each_reverses_to_itself::<ContentBlock>(vec![
            WireContentBlock::Text {
                text: TEXT.to_owned(),
            },
            WireContentBlock::Thinking {
                thinking: TEXT.to_owned(),
                signature: Some(TEXT.to_owned()),
                duration_ms: Some(MILLIS),
                interrupted: true,
                responses: None,
            },
            WireContentBlock::RedactedThinking {
                data: TEXT.to_owned(),
            },
            WireContentBlock::ToolUse {
                id: ID.to_owned(),
                name: TEXT.to_owned(),
                input: json!({ "a": 1 }),
                thought_signature: Some(TEXT.to_owned()),
            },
            WireContentBlock::ToolResult {
                tool_use_id: ID.to_owned(),
                content: TEXT.to_owned(),
                is_error: true,
                output_ref: None,
            },
        ]);
    }

    #[test]
    fn every_payload_variant_reverses_to_itself() {
        each_reverses_to_itself::<CompactOutcome>(vec![
            WireCompactOutcome::Done,
            WireCompactOutcome::Failed {
                reason: TEXT.to_owned(),
            },
            WireCompactOutcome::Cancelled,
        ]);
        each_reverses_to_itself::<AutopilotCaveat>(vec![
            WireAutopilotCaveat::NoDecisionEndpoint,
            WireAutopilotCaveat::ContentScreeningOff,
            WireAutopilotCaveat::DelegateUnavailable {
                model: TEXT.to_owned(),
                reason: TEXT.to_owned(),
            },
        ]);
        each_reverses_to_itself::<AutopilotEvent>(vec![
            WireAutopilotEvent::Engaged {
                engagement: COUNT,
                goal: Some(TEXT.to_owned()),
            },
            WireAutopilotEvent::Deciding {
                seq: COUNT,
                kind: WireDecisionKind::Plan,
                subject: TEXT.to_owned(),
            },
            WireAutopilotEvent::Settled {
                seq: COUNT,
                outcome: DecisionOutcome::Applied,
            },
            WireAutopilotEvent::Retrying {
                attempt: COUNT,
                limit: COUNT,
                delay_ms: MILLIS,
                error: TEXT.to_owned(),
            },
            WireAutopilotEvent::ImplementPlan { seq: COUNT },
            WireAutopilotEvent::Caveat {
                engagement: COUNT,
                caveat: WireAutopilotCaveat::ContentScreeningOff,
            },
            WireAutopilotEvent::Ended {
                reason: AutopilotEnd::GoalMet,
                engagement: COUNT,
                spend: WireEngagementSpend {
                    continuations: COUNT,
                    cost_usd: COST,
                    subscription_cost_usd: COST,
                    elapsed_ms: MILLIS,
                    retries: COUNT,
                },
            },
        ]);
        each_reverses_to_itself::<NoteAnchor>(vec![
            WireNoteAnchor::History(SMALL),
            WireNoteAnchor::Tool(ID.to_owned()),
        ]);
        each_reverses_to_itself::<LearnerStep>(vec![
            WireLearnerStep::Started {
                prompt: TEXT.to_owned(),
            },
            WireLearnerStep::Finished {
                outcome: TEXT.to_owned(),
            },
        ]);
        each_reverses_to_itself::<SubagentEnd>(vec![
            WireSubagentEnd::Completed {
                output: TEXT.to_owned(),
            },
            WireSubagentEnd::Failed {
                error: TEXT.to_owned(),
                partial: Some(TEXT.to_owned()),
            },
            WireSubagentEnd::Cancelled {
                partial: Some(TEXT.to_owned()),
            },
        ]);
        each_reverses_to_itself::<SubagentActivity>(vec![
            WireSubagentActivity::Thinking {
                title: Some(TEXT.to_owned()),
            },
            WireSubagentActivity::Responding,
            WireSubagentActivity::Tool {
                name: TEXT.to_owned(),
                summary: TEXT.to_owned(),
                call_id: Some(ID.to_owned()),
                stage: Some(WireCallStage::AwaitingApproval),
                children: vec![WireActivityChild {
                    tool: TEXT.to_owned(),
                    summary: TEXT.to_owned(),
                    status: BatchToolStatus::Running,
                    host_call: true,
                }],
            },
            WireSubagentActivity::Compacting,
            WireSubagentActivity::Retrying,
            WireSubagentActivity::AwaitingPermission,
        ]);
    }

    #[test]
    fn every_session_state_change_reverses_to_itself() {
        let modes = vec![
            WireSelectedMode::Build,
            WireSelectedMode::ReadOnly,
            WireSelectedMode::Plan {
                path: PathBuf::from(TEXT),
            },
            WireSelectedMode::RemotePlan {
                plan: PlanRef::new(TEXT).expect("a plan reference parses"),
            },
        ];
        each_reverses_to_itself::<SelectedMode>(modes.clone());
        each_reverses_to_itself::<crate::AgentMode>(modes);
        each_reverses_to_itself::<SessionStateChange>(vec![
            WireSessionStateChange::Selection(WireSessionSelection {
                mode: Some(WireSelectedMode::ReadOnly),
                model: TEXT.to_owned(),
                thinking: Some(TEXT.to_owned()),
                fast: true,
                in_force: Some(WireSelectedMode::Build),
            }),
            WireSessionStateChange::PermissionMode {
                mode: PermissionMode::Yolo,
            },
            WireSessionStateChange::Goal {
                goal: Some(WireSessionGoal {
                    number: COUNT,
                    condition: TEXT.to_owned(),
                }),
            },
            WireSessionStateChange::Title {
                title: TEXT.to_owned(),
            },
            WireSessionStateChange::Wakes(WireWakeSuppression {
                suppressed: true,
                reason: Some(TEXT.to_owned()),
            }),
        ]);
    }

    #[test]
    fn every_side_question_variant_reverses_to_itself() {
        let ended = WireAsideEnd {
            outcome: WireAsideOutcome::Failed,
            answer: Some(TEXT.to_owned()),
            error: Some(TEXT.to_owned()),
            suggestion: Some(Suggestion {
                answers: vec![SuggestedAnswer {
                    question: 1,
                    pick: vec![TEXT.to_owned()],
                    custom: Some(TEXT.to_owned()),
                }],
                why: Some(TEXT.to_owned()),
            }),
        };
        each_reverses_to_itself::<AsideDelta>(vec![
            WireAsideDelta::Text {
                text: TEXT.to_owned(),
            },
            WireAsideDelta::Thinking {
                text: TEXT.to_owned(),
            },
            WireAsideDelta::Tool {
                tool_call_id: ID.to_owned(),
                tool: TEXT.to_owned(),
                status: WireAsideToolStatus::Completed,
                summary: Some(TEXT.to_owned()),
            },
        ]);
        each_reverses_to_itself::<AsideChange>(vec![
            WireAsideChange::Started {
                question: TEXT.to_owned(),
            },
            WireAsideChange::Update {
                delta: WireAsideDelta::Text {
                    text: TEXT.to_owned(),
                },
            },
            WireAsideChange::Ended { end: ended },
        ]);
        each_reverses_to_itself::<AsideStepKind>(vec![
            WireAsideStepKind::Opened {
                mark: WireConversationMark {
                    epoch: Some(MILLIS),
                    len: SMALL,
                },
                model: TEXT.to_owned(),
                rebased: true,
            },
            WireAsideStepKind::Spent {
                usage: TokenUsage::default(),
                cost: Some(COST),
                billing: Billing::Subscription,
            },
        ]);
        each_reverses_to_itself::<ConversationMark>(vec![WireConversationMark {
            epoch: None,
            len: SMALL,
        }]);
    }

    #[test]
    fn a_static_string_is_leaked_once() {
        let first = <&'static str>::from_wire(TEXT.to_owned()).expect("a string reverses");
        let second = <&'static str>::from_wire(TEXT.to_owned()).expect("a string reverses");
        assert_eq!(first, TEXT);
        assert!(ptr::eq(first, second));
    }
}
