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
use caudra_providers::Billing;
use caudra_storage::StateDir;
use caudra_storage::deferred::{self, DeferredRow};
use caudra_storage::efficiency::{ModelUse, TurnEnd, TurnOrigin, TurnRecord, UsagePurpose};
use caudra_storage::id::{MessageId, SessionId};
use caudra_storage::usage_ledger::LedgerPurpose;

use crate::speed::now_ms;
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
        used.reasoning += turn.usage.reasoning;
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
