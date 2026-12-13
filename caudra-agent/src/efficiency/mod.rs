//! What each turn spent and how it ended, kept for the Usage page's
//! Efficiency view. Hosts meter their turns as events pass and hand each
//! finished turn to the process's recorder, which writes it off the turn's
//! path.

pub mod judge;
pub mod tasks;

#[cfg(test)]
use std::cell::RefCell;
use std::sync::OnceLock;
use std::time::Instant;

use caudra_config::FILE_WRITE_TOOLS;
use caudra_providers::{Billing, ContentBlock, Message};
use caudra_storage::StateDir;
use caudra_storage::deferred::{self, DeferredRow};
use caudra_storage::efficiency::{ModelUse, TurnEnd, TurnOrigin, TurnRecord, UsagePurpose};
use caudra_storage::id::{MessageId, SessionId};
use caudra_storage::usage_ledger::LedgerPurpose;

use crate::speed::{DEFAULT_BYTES_PER_TOKEN, SpeedModels, hidden_tokens, now_ms};
use crate::types::{AgentEvent, DoneReason, SubagentEnd, TurnCompleteEvent};

static RECORDER: OnceLock<StateDir> = OnceLock::new();

#[cfg(test)]
thread_local! {
    static RECORDED: RefCell<Vec<TurnRecord>> = const { RefCell::new(Vec::new()) };
}

/// Records every turn this process's hosts finish into `storage`. Only the
/// first call in a process takes effect.
pub fn install(storage: StateDir) {
    let _ = RECORDER.set(storage);
}

/// Writes `turn` within a second, when a recorder is installed.
pub fn record(turn: TurnRecord) {
    #[cfg(test)]
    RECORDED.with(|recorded| recorded.borrow_mut().push(turn.clone()));
    if let Some(storage) = RECORDER.get() {
        deferred::hold(storage, DeferredRow::EfficiencyTurn(turn));
    }
}

pub fn recording() -> bool {
    cfg!(test) || RECORDER.get().is_some()
}

/// The turns this test thread recorded since it last asked.
#[cfg(test)]
pub(crate) fn take_recorded() -> Vec<TurnRecord> {
    RECORDED.with(|recorded| recorded.take())
}

/// The reasoning `turn` reported, or, when it reasoned yet counted that only
/// as output, as Anthropic's models do, its output past the visible text and
/// tool calls; and whether it was estimated.
fn reasoning_of(turn: &TurnCompleteEvent) -> (u64, bool) {
    let reasoned = turn.message.content.iter().any(|block| {
        matches!(
            block,
            ContentBlock::Thinking { .. } | ContentBlock::RedactedThinking { .. }
        )
    });
    if turn.usage.reasoning > 0 || !reasoned {
        return (turn.usage.reasoning, false);
    }
    let bytes_per_token = SpeedModels::installed().map_or(DEFAULT_BYTES_PER_TOKEN, |models| {
        models.bytes_per_token(&turn.provider, &turn.model)
    });
    let hidden = hidden_tokens(
        turn.usage.output,
        visible_bytes(&turn.message),
        bytes_per_token,
    );
    (hidden, true)
}

/// Bytes of the text and tool calls `message` shows, counted as the speed
/// models count those a response streams.
fn visible_bytes(message: &Message) -> u64 {
    message
        .content
        .iter()
        .map(|block| match block {
            ContentBlock::Text { text } => text.len(),
            ContentBlock::ToolUse { name, input, .. } => name.len() + input.to_string().len(),
            _ => 0,
        } as u64)
        .sum()
}

/// Counts what one open turn spends, request by request.
#[derive(Debug)]
pub struct TurnMeter {
    started_at_ms: u64,
    admitted: Instant,
    origin: TurnOrigin,
    parent_prompt: Option<MessageId>,
    effort: String,
    tool_calls: u32,
    tool_errors: u32,
    wrote_files: bool,
    models: Vec<ModelUse>,
}

/// Who a finished turn belongs to.
pub struct TurnOwner<'a> {
    pub session_id: SessionId,
    pub prompt_id: MessageId,
    pub invocation_id: Option<&'a str>,
    pub cwd: &'a str,
}

impl TurnMeter {
    pub fn new(origin: TurnOrigin, parent_prompt: Option<MessageId>) -> Self {
        Self {
            started_at_ms: now_ms(),
            admitted: Instant::now(),
            origin,
            parent_prompt,
            effort: String::new(),
            tool_calls: 0,
            tool_errors: 0,
            wrote_files: false,
            models: Vec::new(),
        }
    }

    pub fn admitted(&self) -> Instant {
        self.admitted
    }

    pub fn observe(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::MessageStarted { thinking, .. } => {
                self.effort = thinking.clone().unwrap_or_default();
            }
            AgentEvent::ToolStart(start) => {
                self.tool_calls += 1;
                self.wrote_files |= FILE_WRITE_TOOLS.contains(&start.tool.as_ref());
            }
            AgentEvent::ToolDone(done) if done.is_error => self.tool_errors += 1,
            AgentEvent::TurnComplete(turn) => self.add_request(turn),
            _ => {}
        }
    }

    fn add_request(&mut self, turn: &TurnCompleteEvent) {
        let purpose = match turn.purpose {
            LedgerPurpose::Compaction => UsagePurpose::Compaction,
            _ => UsagePurpose::Chat,
        };
        let subscription = turn.billing == Billing::Subscription;
        let position = self.models.iter().position(|used| {
            used.purpose == purpose
                && used.subscription == subscription
                && used.provider == turn.provider
                && used.model == turn.model
                && used.effort == self.effort
        });
        let index = position.unwrap_or_else(|| {
            self.models.push(ModelUse {
                purpose,
                provider: turn.provider.clone(),
                model: turn.model.clone(),
                effort: self.effort.clone(),
                subscription,
                steps: 0,
                input: 0,
                cache_read: 0,
                cache_write: 0,
                output: 0,
                reasoning: 0,
                reasoning_estimated: Some(false),
                cost: 0.0,
                unpriced: 0,
            });
            self.models.len() - 1
        });
        let used = &mut self.models[index];
        used.steps += 1;
        used.input += turn.usage.input;
        used.cache_read += turn.usage.cache_read;
        used.cache_write += turn.usage.cache_creation;
        used.output += turn.usage.output;
        let (reasoning, estimated) = reasoning_of(turn);
        used.reasoning += reasoning;
        used.reasoning_estimated = used.reasoning_estimated.map(|before| before || estimated);
        match turn.cost {
            Some(cost) => used.cost += cost,
            None => used.unpriced += 1,
        }
    }

    /// The turn as stored. `origin` overrides the one the meter began with,
    /// once the prompt's own item says a person did not write it.
    pub fn finish(self, owner: TurnOwner<'_>, end: TurnEnd, automatic: bool) -> TurnRecord {
        let elapsed = u64::try_from(self.admitted.elapsed().as_millis()).unwrap_or(u64::MAX);
        TurnRecord {
            session_id: owner.session_id,
            prompt_id: owner.prompt_id,
            invocation_id: owner.invocation_id.map(str::to_owned),
            parent_prompt: self.parent_prompt,
            started_at_ms: self.started_at_ms,
            ended_at_ms: self.started_at_ms.saturating_add(elapsed),
            cwd: owner.cwd.to_owned(),
            origin: if automatic {
                TurnOrigin::Automatic
            } else {
                self.origin
            },
            end,
            tool_calls: self.tool_calls,
            tool_errors: self.tool_errors,
            wrote_files: self.wrote_files,
            models: self.models,
        }
    }
}

pub fn done_end(reason: &DoneReason) -> TurnEnd {
    match reason {
        DoneReason::EndTurn => TurnEnd::Finished,
        DoneReason::MaxTokens => TurnEnd::MaxTokens,
        DoneReason::MaxTurns => TurnEnd::MaxSteps,
        DoneReason::Cancelled => TurnEnd::Cancelled,
        DoneReason::Refusal => TurnEnd::Refusal,
    }
}

pub fn subagent_end(end: &SubagentEnd) -> TurnEnd {
    match end {
        SubagentEnd::Completed { .. } => TurnEnd::Finished,
        SubagentEnd::Failed { .. } => TurnEnd::Failed,
        SubagentEnd::Cancelled { .. } => TurnEnd::Cancelled,
    }
}

#[cfg(test)]
mod tests {
    use caudra_providers::TokenUsage;
    use test_case::test_case;

    use super::*;

    const OUTPUT: u64 = 1_000;
    const REPORTED: u64 = 300;
    const ANSWER: &str = "The fix moves the lock out of the loop, so each pass takes it once.";
    const TOOL: &str = "edit";
    const TOOL_INPUT: &str = r#"{"path":"src/lib.rs"}"#;
    const THOUGHT: &str = "Weighing where the lock belongs.";
    const MODEL: &str = "claude-opus-5-5";
    const PROVIDER: &str = "anthropic";
    const CONTEXT_WINDOW: u32 = 200_000;

    fn thought() -> ContentBlock {
        ContentBlock::Thinking {
            thinking: THOUGHT.to_owned(),
            signature: None,
            duration_ms: None,
            interrupted: false,
            responses: None,
        }
    }

    fn answer() -> ContentBlock {
        ContentBlock::Text {
            text: ANSWER.to_owned(),
        }
    }

    fn call() -> ContentBlock {
        ContentBlock::ToolUse {
            id: TOOL.to_owned(),
            name: TOOL.to_owned(),
            input: serde_json::from_str(TOOL_INPUT).unwrap(),
            thought_signature: None,
        }
    }

    fn redacted() -> ContentBlock {
        ContentBlock::RedactedThinking {
            data: THOUGHT.to_owned(),
        }
    }

    fn completed(content: Vec<ContentBlock>, reasoning: u64) -> TurnCompleteEvent {
        TurnCompleteEvent {
            message: Message {
                content,
                ..Message::default()
            },
            usage: TokenUsage {
                output: OUTPUT,
                reasoning,
                ..TokenUsage::default()
            },
            model: MODEL.to_owned(),
            provider: PROVIDER.to_owned(),
            purpose: LedgerPurpose::Chat,
            interrupted: false,
            cost: None,
            billing: Billing::Api,
            provider_account: None,
            context_size: None,
            context_window: CONTEXT_WINDOW,
        }
    }

    fn hidden_past(visible_bytes: usize) -> u64 {
        OUTPUT - (visible_bytes as f64 / DEFAULT_BYTES_PER_TOKEN).round() as u64
    }

    #[test_case(vec![thought(), answer()], REPORTED, (REPORTED, false) ; "reported_reasoning_stands")]
    #[test_case(vec![answer()], 0, (0, false) ; "a_reply_without_reasoning_reasoned_nothing")]
    #[test_case(vec![thought(), answer()], 0, (hidden_past(ANSWER.len()), true) ; "unreported_reasoning_is_the_output_past_the_answer")]
    #[test_case(vec![redacted(), call()], 0, (hidden_past(TOOL.len() + TOOL_INPUT.len()), true) ; "redacted_reasoning_before_a_tool_call")]
    fn reasoning_is_reported_or_estimated_from_the_visible_output(
        content: Vec<ContentBlock>,
        reported: u64,
        expected: (u64, bool),
    ) {
        assert_eq!(reasoning_of(&completed(content, reported)), expected);
    }
}
