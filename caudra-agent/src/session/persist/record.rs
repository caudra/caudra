//! What every front end writes into a session's record: the one merge of a
//! producer's history into the stored graph, the meta the session's runtime
//! keeps, and the spend and tool ledger rows its events add.

use caudra_providers::{
    Billing, HistoryItem, HistoryProjectionError, TokenUsage, merge_history_items,
    validate_history_items,
};
use caudra_storage::sessions::{SessionMeta, StoredMode};
use caudra_storage::tool_ledger::ToolCall;
use caudra_storage::usage_ledger::{LedgerPurpose, TurnUsage};

use crate::automation::frontend::saved_controls;
use crate::automation::handle::AutomationHandle;
use crate::prompt::profile::BUILTIN_PROFILE_NAME;
use crate::{AgentEvent, GoalHandle, HistorySnapshot, StoredSession, ToolDoneEvent, ToolOutput};

/// A session's stored record as a front end brings it up to date before a
/// save. Both front ends merge their producer's history and keep their
/// runtime's meta through it, so a session saves alike whichever runs it.
pub struct SessionRecord<'a> {
    session: &'a StoredSession,
}

/// What a producer's history changes in the stored graph, worked out before
/// the session is touched, so a front end sharing the session copies it only
/// when there is a change.
#[must_use = "a merge changes nothing until it is applied"]
pub enum HistoryMerge {
    /// The producer only appended past the first `known` items.
    Append { known: usize },
    /// The whole graph, the producer's items merged in.
    Replace(Vec<HistoryItem>),
}

impl<'a> SessionRecord<'a> {
    pub fn new(session: &'a StoredSession) -> Self {
        Self { session }
    }

    /// How `snapshot` joins the stored graph; `None` when it changes nothing.
    /// `known`, from a caller that knows the producer only appended since the
    /// last merge, counts the items of `snapshot` the record already holds as
    /// that merge left them, sparing the clone, the graph walk and the deep
    /// compares of everything stored, which grow with the session rather than
    /// with the context window.
    pub fn merge(
        &self,
        snapshot: &HistorySnapshot,
        known: Option<usize>,
    ) -> Result<Option<HistoryMerge>, HistoryProjectionError> {
        if let Some(known) = known {
            validate_history_items(&snapshot.messages)?;
            return Ok(Some(HistoryMerge::Append { known }));
        }
        let mut merged = self.session.messages().to_vec();
        merge_history_items(&mut merged, &snapshot.archived, &snapshot.messages)?;
        Ok((merged.as_slice() != self.session.messages()).then_some(HistoryMerge::Replace(merged)))
    }

    /// Writes into `meta` what the session's runtime keeps there: its goal,
    /// and its automation controls while a booted runtime serves it. Without
    /// one, the stored controls stay as they are.
    pub fn keep_runtime(
        meta: &mut SessionMeta,
        goal: &GoalHandle,
        automations: Option<&AutomationHandle>,
    ) {
        let goal = goal.stored();
        meta.active_goal = goal.active;
        meta.goal_result = goal.result;
        meta.goal_continuation_limit = goal.continuation_limit;
        meta.goal_log = goal.log;
        if let Some(automations) = automations.filter(|automations| automations.is_booted()) {
            meta.automations = Some(saved_controls(automations));
        }
    }
}

/// Whether `session` holds anything worth a record of its own: a tab keeps the record only
/// while this holds, and the TUI's shutdown report reuses it to say which tabs were saved, so
/// the report and the disk can never disagree.
pub fn session_has_content(session: &StoredSession, default_mode: StoredMode) -> bool {
    let meta = &session.meta;
    !session.messages().is_empty()
        || meta.input_draft.is_some()
        || !meta.input_draft_images.is_empty()
        || !meta.queued_messages.is_empty()
        || !meta.held_queued_messages.is_empty()
        || !meta.unsent_subagent_messages.is_empty()
        || meta.active_goal.is_some()
        || meta.goal_result.is_some()
        || meta.pending_revert.is_some()
        || !meta.structured_permission_rules.is_empty()
        || meta
            .system_prompt_profile
            .as_deref()
            .is_some_and(|profile| profile != BUILTIN_PROFILE_NAME)
        // A new session opens in `default_mode`, so only leaving it is a
        // choice worth keeping an otherwise empty session for.
        || meta.mode.is_some_and(|mode| mode != default_mode)
        // A name, a subscription, or a group membership is how peers and scripts
        // reach the session, so it is worth keeping before the first message. An
        // inbound policy is not.
        || meta.peer_controls.as_ref().is_some_and(|controls| {
            controls.handle.is_some()
                || !controls.topics.is_empty()
                || controls.broadcasts
                || !controls.groups.is_empty()
        })
        // An armed schedule fires in a session nobody has typed in yet.
        || meta
            .automations
            .as_ref()
            .is_some_and(|controls| !controls.armed.is_empty())
        // Engaging autopilot is a choice, and its log needs the session's row.
        // An engagement that ended keeps nothing on its own.
        || meta.autopilot.as_ref().is_some_and(|stored| stored.engaged)
}

impl HistoryMerge {
    pub fn apply(self, session: &mut StoredSession, snapshot: &HistorySnapshot) {
        match self {
            Self::Append { known } => session.append_history(snapshot, known),
            Self::Replace(merged) => session.merge_history(snapshot, merged),
        }
        session.update_title_if_default();
    }
}

/// Who answered a request and what it cost, before it becomes a ledger row.
pub struct Spend<'a> {
    pub provider: &'a str,
    pub credential: Option<&'a str>,
    pub model: &'a str,
    pub purpose: LedgerPurpose,
    pub usage: TokenUsage,
    pub cost: Option<f64>,
    pub billing: Billing,
}

impl<'a> Spend<'a> {
    /// What `event` spent, or `None` when it reports no request.
    /// `chat_provider` stands for a goal check whose spec names no provider.
    pub fn of(event: &'a AgentEvent, chat_provider: &'a str) -> Option<Self> {
        match event {
            AgentEvent::TurnComplete(turn) => Some(Self {
                provider: &turn.provider,
                credential: turn.credential.as_deref(),
                model: &turn.model,
                purpose: turn.purpose,
                usage: turn.usage,
                cost: turn.cost,
                billing: turn.billing,
            }),
            AgentEvent::ModelUsage {
                usage,
                cost,
                billing,
                provider,
                model,
                purpose,
                credential,
            } => Some(Self {
                provider,
                credential: credential.as_deref(),
                model,
                purpose: *purpose,
                usage: *usage,
                cost: *cost,
                billing: *billing,
            }),
            AgentEvent::SessionTitle {
                usage,
                cost,
                billing,
                model,
                provider,
                ..
            } => Some(Self {
                provider,
                credential: None,
                model,
                purpose: LedgerPurpose::Title,
                usage: *usage,
                cost: *cost,
                billing: *billing,
            }),
            AgentEvent::GoalEvaluation {
                usage,
                cost,
                billing,
                model,
                ..
            }
            | AgentEvent::GoalEvaluationFailed {
                usage,
                cost,
                billing,
                model,
                ..
            } => Self::goal(model, *usage, *cost, *billing, chat_provider),
            _ => None,
        }
    }

    /// A goal check's spend. The evaluator reports a fully qualified spec,
    /// since a provider the session never chose may have served it; one that
    /// failed before reaching a model reports no spend, and recording zeroes
    /// would invent a request that never happened.
    pub fn goal(
        spec: &'a str,
        usage: TokenUsage,
        cost: Option<f64>,
        billing: Billing,
        chat_provider: &'a str,
    ) -> Option<Self> {
        if usage.context_tokens() == 0 && cost.is_none() {
            return None;
        }
        let (provider, model) = spec.split_once('/').unwrap_or((chat_provider, spec));
        Some(Self {
            provider,
            credential: None,
            model,
            purpose: LedgerPurpose::Goal,
            usage,
            cost,
            billing,
        })
    }

    /// Files the spend in `session`'s per-model and per-purpose breakdowns, which `/usage`
    /// answers from.
    pub fn file_in(&self, session: &mut StoredSession) {
        session.add_model_usage(
            &usage_key(self.provider, self.model),
            self.purpose,
            self.usage.billed(self.cost, self.billing),
        );
    }

    /// The spend ledger's row, or `None` for a purpose its maker records at
    /// the source.
    pub fn ledger_row(&self, cwd: &str) -> Option<TurnUsage> {
        if self.purpose.ledgered_at_source() {
            return None;
        }
        Some(TurnUsage {
            provider: self.provider.to_owned(),
            credential: self.credential.unwrap_or_default().to_owned(),
            model: self.model.to_owned(),
            cwd: cwd.to_owned(),
            purpose: self.purpose,
            input: self.usage.input,
            output: self.usage.output,
            cache_creation: self.usage.cache_creation,
            cache_read: self.usage.cache_read,
            cost: self.cost,
            subscription: self.billing.is_subscription(),
        })
    }
}

/// The key `/usage` groups a session's spend under: always the full spec, so a
/// row names whoever served it even after the conversation moves to another
/// provider, and two providers serving the same model id stay apart. The modal
/// is what drops the prefix when it matches the session's own provider, so the
/// common case still reads as the model alone.
fn usage_key(provider: &str, model: &str) -> String {
    format!("{provider}/{model}")
}

/// Files one finished call in the session's own tool breakdown, so `/tools` can still answer
/// for the session after a resume.
pub fn file_tool_call(session: &mut StoredSession, call: &ToolCall) {
    session.add_tool_usage(
        &call.tool,
        &call.source,
        call.outcome,
        call.duration_ms,
        call.tokens,
    );
}

/// The spend ledger's row for `event`, or `None` when it spent nothing the
/// ledger keeps here: no spend, or a purpose its maker records at the source.
/// `chat_provider` stands for a goal check whose spec names no provider.
pub fn turn_usage(event: &AgentEvent, cwd: &str, chat_provider: &str) -> Option<TurnUsage> {
    Spend::of(event, chat_provider)?.ledger_row(cwd)
}

/// The tool ledger's rows for one finished call. Each child a batch ran is a
/// call of its own and takes its share of the tokens the model read of the
/// whole answer, the batch keeping the remainder, so the rows still add up to
/// what the context window was charged. A code run's own calls follow it.
/// A call with no accounting never reached the dispatch site that fills it
/// in, such as a synthetic cancellation, so it has no rows: a zero would
/// invent activity.
pub fn tool_calls(done: &ToolDoneEvent, cwd: &str) -> Vec<ToolCall> {
    let (Some(outcome), Some(source)) = (done.accounting.outcome, &done.accounting.source) else {
        return Vec::new();
    };
    let mut calls = Vec::new();
    let mut tokens = done.accounting.model_tokens;
    if let ToolOutput::Batch { entries, .. } = &done.output {
        for entry in entries {
            let accounting = &entry.accounting;
            let (Some(outcome), Some(source)) = (accounting.outcome, &accounting.source) else {
                continue;
            };
            let child_tokens = accounting.model_tokens.min(tokens);
            tokens -= child_tokens;
            calls.push(ToolCall {
                tool: entry.tool.clone(),
                source: source.to_string(),
                cwd: cwd.to_owned(),
                outcome,
                duration_ms: accounting.duration_ms,
                tokens: child_tokens,
            });
            if let Some(output) = &entry.output {
                code_calls(output, cwd, &mut calls);
            }
        }
    }
    calls.push(ToolCall {
        tool: done.tool.to_string(),
        source: source.to_string(),
        cwd: cwd.to_owned(),
        outcome,
        duration_ms: done.accounting.duration_ms,
        tokens,
    });
    code_calls(&done.output, cwd, &mut calls);
    calls
}

fn code_calls(output: &ToolOutput, cwd: &str, calls: &mut Vec<ToolCall>) {
    let ToolOutput::Code(run) = output else {
        return;
    };
    calls.extend(run.calls.iter().map(|call| {
        let (tool, source) = call.ledger_name();
        ToolCall {
            tool,
            source,
            cwd: cwd.to_owned(),
            outcome: call.ledger_outcome(),
            duration_ms: call.duration_ms,
            tokens: 0,
        }
    }));
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::usage_key;

    #[test_case("anthropic", "claude-haiku", "anthropic/claude-haiku" ; "own_provider_is_still_named")]
    #[test_case("openrouter", "vendor/model", "openrouter/vendor/model" ; "a_nested_model_id_gains_one_prefix")]
    fn the_session_usage_key_always_names_its_provider(
        provider: &str,
        model: &str,
        expected: &str,
    ) {
        assert_eq!(usage_key(provider, model), expected);
    }
}
