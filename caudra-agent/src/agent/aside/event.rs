//! What a session tells every attached client of its side questions: each
//! run's start, the steps of its answer, and how it ended, under the run, the
//! thread it asks in, the conversation it reads, and who asked.

use caudra_providers::{Billing, TokenUsage};
use serde::Serialize;

use super::{AsideReply, ConversationMark, Suggestion, final_answer};
use crate::DoneReason;
use crate::session::control::Controller;
use crate::types::{AgentEvent, Envelope, HOST_EVENT_RUN_ID};

/// One change to a side question, published on the session's event stream.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AsideEvent {
    /// The run answering the question, which a stop names.
    pub aside_id: u64,
    /// The thread the run asks in. A cleared thread's successor gets a new id.
    pub thread_id: u64,
    /// The task whose conversation the thread reads, `None` for the main one.
    pub task_id: Option<String>,
    /// Who asked, `None` for the session's own front end. Never saved.
    pub controller: Option<Controller>,
    /// The thread asks about a question form waiting on an answer. Only the
    /// screen showing that form takes a follow-up in it.
    pub clarifying: bool,
    #[serde(flatten)]
    pub change: AsideChange,
}

impl AsideEvent {
    /// The envelope that publishes it beside the conversation's runs.
    pub fn envelope(self) -> Envelope {
        Envelope {
            event: AgentEvent::Aside(Box::new(self)),
            subagent: None,
            run_id: HOST_EVENT_RUN_ID,
            task: None,
        }
    }
}

/// A side question's run as the session's own front ends draw it, beside the
/// [`AsideEvent`] every client gets. It stays in this process: it is never
/// serialized or saved.
#[derive(Clone, Debug)]
pub struct AsideStep {
    pub aside_id: u64,
    pub thread_id: u64,
    pub task_id: Option<String>,
    pub clarifying: bool,
    pub step: AsideStepKind,
}

#[derive(Clone, Debug)]
pub enum AsideStepKind {
    /// Where the thread the run asks in forks, sent right after the start.
    /// `rebased` says the thread caught up with its conversation for it.
    Opened {
        mark: ConversationMark,
        model: String,
        rebased: bool,
    },
    /// One event of the run, moved rather than copied: the run's answer as
    /// it streams, its tool calls, and the approvals it asks for, which go
    /// out whether or not it is still the run answering.
    Event(Box<AgentEvent>),
    /// What one request cost, to show beside the answer. The session bills
    /// it separately, so counting this would count it twice.
    Spent {
        usage: TokenUsage,
        cost: Option<f64>,
        billing: Billing,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum AsideChange {
    /// `question` is what the asker's window heads the exchange with.
    Started {
        question: String,
    },
    Update {
        delta: AsideDelta,
    },
    Ended {
        end: AsideEnd,
    },
}

/// One step of an answer.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum AsideDelta {
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    Tool {
        tool_call_id: String,
        tool: String,
        status: AsideToolStatus,
        #[serde(skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
}

impl AsideDelta {
    /// The step `event` is, `None` for what clients never see.
    pub fn of(event: &AgentEvent) -> Option<Self> {
        Some(match event {
            AgentEvent::TextDelta { text } => Self::Text { text: text.clone() },
            AgentEvent::ThinkingDelta { text } => Self::Thinking { text: text.clone() },
            AgentEvent::ToolStart(start) => Self::Tool {
                tool_call_id: start.id.clone(),
                tool: start.tool.to_string(),
                status: AsideToolStatus::Running,
                summary: Some(start.summary.clone()).filter(|summary| !summary.is_empty()),
            },
            AgentEvent::ToolDone(done) => Self::Tool {
                tool_call_id: done.id.clone(),
                tool: done.tool.to_string(),
                status: match done.is_error {
                    true => AsideToolStatus::Failed,
                    false => AsideToolStatus::Completed,
                },
                summary: None,
            },
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AsideToolStatus {
    Running,
    Completed,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AsideOutcome {
    Answered,
    Cancelled,
    Failed,
}

/// How a run ended.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AsideEnd {
    pub outcome: AsideOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// What a suggested answer's reply proposes, once it matched the form's
    /// schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<Suggestion>,
}

impl AsideEnd {
    pub fn cancelled() -> Self {
        Self::bare(AsideOutcome::Cancelled, None)
    }

    /// What `reply` says of the run.
    pub fn of((messages, done): &AsideReply) -> Self {
        match done {
            Ok(DoneReason::Cancelled) => Self::cancelled(),
            Ok(_) => Self {
                answer: Some(final_answer(messages)),
                ..Self::bare(AsideOutcome::Answered, None)
            },
            Err(error) => Self::bare(AsideOutcome::Failed, Some(error.clone())),
        }
    }

    fn bare(outcome: AsideOutcome, error: Option<String>) -> Self {
        Self {
            outcome,
            answer: None,
            error,
            suggestion: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_providers::{ContentBlock, Message, Role};
    use test_case::test_case;

    use super::*;
    use crate::ToolStartEvent;
    use crate::tools::ToolEffect;

    const ANSWER: &str = "Thirty seconds, doubling from one.";
    const TOOL_CALL_ID: &str = "toolu_01";
    const TOOL: &str = "file_read";
    const SUMMARY: &str = "src/retry.rs";
    const PROVIDER_DOWN: &str = "the provider is unavailable";

    fn tool_start(summary: &str) -> AgentEvent {
        AgentEvent::ToolStart(Box::new(ToolStartEvent {
            id: TOOL_CALL_ID.into(),
            tool: Arc::from(TOOL),
            effect: ToolEffect::Unknown,
            summary: summary.into(),
            render_header: None,
            annotation: None,
            input: None,
            raw_input: None,
            output: None,
            early: false,
        }))
    }

    fn running(summary: Option<&str>) -> AsideDelta {
        AsideDelta::Tool {
            tool_call_id: TOOL_CALL_ID.into(),
            tool: TOOL.into(),
            status: AsideToolStatus::Running,
            summary: summary.map(Into::into),
        }
    }

    fn answered() -> AsideReply {
        let answer = Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: ANSWER.into(),
            }],
            ..Default::default()
        };
        (vec![answer], Ok(DoneReason::EndTurn))
    }

    #[test_case(AgentEvent::TextDelta { text: ANSWER.into() }, Some(AsideDelta::Text { text: ANSWER.into() }) ; "text")]
    #[test_case(AgentEvent::ThinkingDelta { text: ANSWER.into() }, Some(AsideDelta::Thinking { text: ANSWER.into() }) ; "thinking")]
    #[test_case(tool_start(SUMMARY), Some(running(Some(SUMMARY))) ; "tool_start")]
    #[test_case(tool_start(""), Some(running(None)) ; "tool_start_without_summary")]
    #[test_case(AgentEvent::Compacting, None ; "hidden")]
    fn an_event_reaches_clients_as_its_delta(event: AgentEvent, expected: Option<AsideDelta>) {
        assert_eq!(AsideDelta::of(&event), expected);
    }

    #[test]
    fn an_answered_run_reports_its_final_answer() {
        let end = AsideEnd::of(&answered());
        assert_eq!(end.outcome, AsideOutcome::Answered);
        assert_eq!(end.answer.as_deref(), Some(ANSWER));
    }

    #[test_case(Ok(DoneReason::Cancelled), AsideOutcome::Cancelled, None ; "cancelled")]
    #[test_case(Err(PROVIDER_DOWN.into()), AsideOutcome::Failed, Some(PROVIDER_DOWN) ; "failed")]
    fn an_unanswered_run_reports_no_answer(
        done: Result<DoneReason, String>,
        outcome: AsideOutcome,
        error: Option<&str>,
    ) {
        let end = AsideEnd::of(&(answered().0, done));
        assert_eq!(end.outcome, outcome);
        assert_eq!(end.error.as_deref(), error);
        assert_eq!(end.answer, None);
    }
}
