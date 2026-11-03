//! What a session's events add to the spend and tool ledgers, worked out the
//! same way for every front end that records them.

use caudra_providers::{Billing, TokenUsage};
use caudra_storage::tool_ledger::ToolCall;
use caudra_storage::usage_ledger::{LedgerPurpose, TurnUsage};

use crate::{AgentEvent, ToolDoneEvent, ToolOutput};

/// Who answered a request and what it cost, before it becomes a ledger row.
struct Spend<'a> {
    provider: &'a str,
    account: Option<&'a str>,
    model: &'a str,
    purpose: LedgerPurpose,
    usage: TokenUsage,
    cost: Option<f64>,
    billing: Billing,
}

/// The spend ledger's row for `event`, or `None` when it spent nothing the
/// ledger keeps here: no spend, or a purpose its maker records at the source.
/// `chat_provider` stands for a goal check whose spec names no provider.
pub fn turn_usage(event: &AgentEvent, cwd: &str, chat_provider: &str) -> Option<TurnUsage> {
    let spend = match event {
        AgentEvent::TurnComplete(turn) => Spend {
            provider: &turn.provider,
            account: turn.account.as_deref(),
            model: &turn.model,
            purpose: turn.purpose,
            usage: turn.usage,
            cost: turn.cost,
            billing: turn.billing,
        },
        AgentEvent::ModelUsage {
            usage,
            cost,
            billing,
            provider,
            model,
            purpose,
            account,
        } => Spend {
            provider,
            account: account.as_deref(),
            model,
            purpose: *purpose,
            usage: *usage,
            cost: *cost,
            billing: *billing,
        },
        AgentEvent::SessionTitle {
            usage,
            cost,
            billing,
            model,
            provider,
            ..
        } => Spend {
            provider,
            account: None,
            model,
            purpose: LedgerPurpose::Title,
            usage: *usage,
            cost: *cost,
            billing: *billing,
        },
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
        } => {
            // A resolution that failed before reaching a model spent nothing.
            if usage.context_tokens() == 0 && cost.is_none() {
                return None;
            }
            let (provider, model) = model
                .split_once('/')
                .unwrap_or((chat_provider, model.as_str()));
            Spend {
                provider,
                account: None,
                model,
                purpose: LedgerPurpose::Goal,
                usage: *usage,
                cost: *cost,
                billing: *billing,
            }
        }
        _ => return None,
    };
    if spend.purpose.ledgered_at_source() {
        return None;
    }
    Some(TurnUsage {
        provider: spend.provider.to_owned(),
        account: spend.account.unwrap_or_default().to_owned(),
        model: spend.model.to_owned(),
        cwd: cwd.to_owned(),
        purpose: spend.purpose,
        input: spend.usage.input,
        output: spend.usage.output,
        cache_creation: spend.usage.cache_creation,
        cache_read: spend.usage.cache_read,
        cost: spend.cost,
        subscription: spend.billing.is_subscription(),
    })
}

/// The tool ledger's rows for one finished call. Each child a batch ran is a
/// call of its own and takes its share of the tokens the model read of the
/// whole answer, the batch keeping the remainder, so the rows still add up to
/// what the context window was charged. A code run's own calls follow it.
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
