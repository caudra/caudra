//! Checks a script before anyone arms it: the header, the type check, which also refuses args
//! that `meta.args` does not declare, and one smoke run per declared trigger. A smoke run is a dry
//! run of a canned event that the trigger's options match, with the args' defaults or examples
//! and an empty state, so the capability checks and per-firing limits apply while nothing is
//! performed.

use serde::Serialize;
use serde_json::{Map, Value};

use crate::args::{ArgsError, SMOKE_STRING, resolve, smoke_args};
use crate::engine::{EngineError, FiringEnd, FiringError, Program, called_host_functions};
use crate::event::{
    Admission, ArmedReason, Audience, CommissionFinishedDetail, CommissionOutcome, Delivery,
    Event, EventDetail, GoalFinishedDetail, GoalVerdict, IdleDetail, InputKind, MessageDetail, PauseReason, SenderKind, SessionStatus,
    SessionView, StartedBy, TurnOutcome, WorkFinishedDetail, WorkState, WorkView,
    WorkflowFinishedDetail, WorkflowStatus,
};
use crate::host::GitCompare;
use crate::meta::{AutomationMeta, MessageFilter, NAME_WILDCARD, Trigger, TriggerKind};
use crate::replay::{DryRun, DryRunReport, dry_run_with_git_compare};
use crate::untrusted::Untrusted;

const MILLIS_PER_SECOND: i64 = 1_000;
/// Mints the smoke runs' tokens.
const SMOKE_SEED: u64 = 0;
/// Names the canned session, its firing, its message and its run.
const SMOKE_ID: &str = "smoke";
const SMOKE_NAME: &str = "@smoke";
const SMOKE_PEER: &str = "@smoke-peer";
const SMOKE_MODE: &str = "build";
const SMOKE_TOOL: &str = "shell";
const SMOKE_GROUP: &str = "smoke-group";
const SMOKE_WORK: &str = "smoke-work";
const SMOKE_TOPIC: &str = "smoke.topic";
const SMOKE_WORKFLOW: &str = "smoke-workflow";
const SMOKE_COUNT: u32 = 1;
const SMOKE_HEAD: &str = "1111111111111111111111111111111111111111";
const SMOKE_BASE_HEAD: &str = "2222222222222222222222222222222222222222";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ValidationReport {
    pub meta: AutomationMeta,
    /// The host functions the body calls by name.
    pub calls: Vec<&'static str>,
    /// One per entry of `meta.triggers`, in order.
    pub smoke: Vec<SmokeRun>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SmokeRun {
    pub trigger: TriggerKind,
    pub run: DryRunReport,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ValidationError {
    /// The header, the size or the type check.
    #[error(transparent)]
    Program(#[from] EngineError),
    #[error("the smoke run's args do not resolve: {0}")]
    Args(#[from] ArgsError),
    /// A smoke run failed or was stopped.
    #[error("the smoke run of meta.triggers[{index}] ended with {error}")]
    Smoke { index: usize, error: FiringError },
}

/// Type checks `source` and smoke-runs each of its triggers at `now_ms`.
pub async fn validate(source: &str, now_ms: i64) -> Result<ValidationReport, ValidationError> {
    let program = Program::check(source).await?;
    let source = source.to_owned();
    smol::unblock(move || smoke(&program, &source, now_ms)).await
}

/// Smoke-runs each trigger of a checked program at `now_ms`, blocking the calling thread.
pub fn smoke(
    program: &Program,
    source: &str,
    now_ms: i64,
) -> Result<ValidationReport, ValidationError> {
    let meta = program.meta();
    let args = resolve(&meta.args, &Value::Object(smoke_args(&meta.args)))?;
    let state = Value::Object(Map::new());
    let smoke = meta
        .triggers
        .iter()
        .enumerate()
        .map(|(index, trigger)| {
            let run = dry_run_with_git_compare(
                DryRun {
                    program,
                    event: &canned_event(meta, trigger, now_ms),
                    state: &state,
                    args: &args,
                    seed: SMOKE_SEED,
                    now_ms,
                    journal: &[],
                    admission: Ok(()),
                },
                Ok(Some(GitCompare {
                    branch: Some(Untrusted::text(SMOKE_NAME)),
                    head: SMOKE_HEAD.to_owned(),
                    base_head: SMOKE_BASE_HEAD.to_owned(),
                    ahead: 0,
                    behind: SMOKE_COUNT,
                    operation: None,
                })),
            );
            match &run.outcome.end {
                FiringEnd::Failed(error) | FiringEnd::Stopped(error) => {
                    Err(ValidationError::Smoke {
                        index,
                        error: error.clone(),
                    })
                }
                _ => Ok(SmokeRun {
                    trigger: trigger.kind(),
                    run,
                }),
            }
        })
        .collect::<Result<_, _>>()?;
    Ok(ValidationReport {
        meta: meta.clone(),
        calls: called_host_functions(source),
        smoke,
    })
}

/// An event at `now_ms` that `trigger`'s static options match.
fn canned_event(meta: &AutomationMeta, trigger: &Trigger, now_ms: i64) -> Event {
    let at = now_ms.div_euclid(MILLIS_PER_SECOND);
    let detail = match trigger {
        Trigger::Armed => EventDetail::Armed {
            reason: ArmedReason::Launch,
        },
        Trigger::Idle { .. } => EventDetail::Idle(IdleDetail {
            outcome: TurnOutcome::Completed,
            error_kind: None,
            error: None,
            started_by: StartedBy::Automation {
                automation: meta.name.clone(),
                fire_id: SMOKE_ID.to_owned(),
            },
            automations: vec![meta.name.clone()],
            runs: SMOKE_COUNT,
            busy_s: 0,
            cost: None,
            work: Vec::new(),
            last_response: text(),
        }),
        Trigger::NeedsInput { delay, inputs } => {
            let input = first(inputs, InputKind::Permission);
            EventDetail::NeedsInput {
                input,
                tool: (input == InputKind::Permission).then(|| SMOKE_TOOL.to_owned()),
                waiting_s: delay.as_secs(),
            }
        }
        Trigger::GoalFinished { verdicts } => EventDetail::GoalFinished(GoalFinishedDetail {
            verdict: first(verdicts, GoalVerdict::Met),
            condition: SMOKE_STRING.to_owned(),
            reason: text(),
            evaluations: SMOKE_COUNT,
            duration_s: 0,
            cost: None,
            autopilot: false,
        }),
        Trigger::MessageReceived(filter) => EventDetail::MessageReceived(canned_message(filter)),
        Trigger::WorkFinished { groups, states } => {
            let state = first(states, WorkState::Completed);
            EventDetail::WorkFinished(WorkFinishedDetail {
                group: groups
                    .first()
                    .map_or(SMOKE_GROUP, String::as_str)
                    .to_owned(),
                work: SMOKE_WORK.to_owned(),
                message_id: SMOKE_ID.to_owned(),
                topic: Some(SMOKE_TOPIC.to_owned()),
                state,
                attempts: SMOKE_COUNT,
                max_attempts: SMOKE_COUNT,
                member: Some(SMOKE_PEER.to_owned()),
                pause_reason: (state == WorkState::Paused)
                    .then_some(PauseReason::CompletionRequired),
                detail: Some(text()),
            })
        }
        Trigger::WorkflowFinished {
            workflows,
            statuses,
        } => {
            let workflow = workflows
                .first()
                .or(meta.workflows.first())
                .map_or(SMOKE_WORKFLOW, String::as_str);
            EventDetail::WorkflowFinished(WorkflowFinishedDetail {
                run_id: SMOKE_ID.to_owned(),
                name: workflow.to_owned(),
                workflow: workflow.to_owned(),
                status: first(statuses, WorkflowStatus::Completed),
                report: Some(text()),
                result: None,
                error: None,
                scratch_dir: None,
                agents: SMOKE_COUNT,
                tokens: 0,
            })
        }
        Trigger::CommissionFinished { assignees, states } => {
            let state = first(states, CommissionOutcome::Completed);
            let completed = state == CommissionOutcome::Completed;
            EventDetail::CommissionFinished(CommissionFinishedDetail {
                commission: SMOKE_ID.to_owned(),
                assignee: Some(
                    assignees
                        .first()
                        .map_or_else(|| SMOKE_PEER.to_owned(), |pattern| sender_matching(pattern)),
                ),
                state,
                result: completed.then(text),
                reason: (!completed).then(text),
                evidence: vec![text()],
                chain: Some(SMOKE_ID.to_owned()),
            })
        }
        Trigger::Schedule(_) => EventDetail::Schedule {
            scheduled_for: at,
            late_by_s: 0,
        },
    };
    let status = match trigger.kind() {
        TriggerKind::NeedsInput => SessionStatus::NeedsInput,
        _ => SessionStatus::Idle,
    };
    Event {
        fire_id: SMOKE_ID.to_owned(),
        at,
        session: SessionView {
            id: SMOKE_ID.to_owned(),
            title: text(),
            name: Some(SMOKE_NAME.to_owned()),
            mode: SMOKE_MODE.to_owned(),
            status,
            status_since: at,
            goal: None,
            autopilot: None,
            cost: None,
            groups: Vec::new(),
            work: WorkView::default(),
        },
        detail,
    }
}

/// A message the filter matches: on its first topic when it names topics, and from its first
/// sender, else from its first script.
fn canned_message(filter: &MessageFilter) -> MessageDetail {
    let audience = if filter.topics.is_empty() || !filter.audiences.contains(&Audience::Topic) {
        first(&filter.audiences, Audience::Direct)
    } else {
        Audience::Topic
    };
    let label = filter.scripts.first().filter(|_| filter.senders.is_empty());
    MessageDetail {
        message_id: SMOKE_ID.to_owned(),
        audience,
        topic: (audience == Audience::Topic).then(|| {
            filter
                .topics
                .first()
                .map_or(SMOKE_TOPIC, String::as_str)
                .to_owned()
        }),
        sender_kind: label.map_or(SenderKind::Session, |_| SenderKind::Script),
        sender: label.is_none().then(|| {
            filter
                .senders
                .first()
                .map_or_else(|| SMOKE_PEER.to_owned(), |pattern| sender_matching(pattern))
        }),
        sender_automation: None,
        sender_label: label.map(Untrusted::text),
        sender_title: label.is_none().then(text),
        sender_cwd: None,
        text: text(),
        reply_to: None,
        admission: first(&filter.admissions, Admission::Queued),
        delivery: Delivery::Live,
        consumed: filter.consume,
    }
}

/// An `@name` that a sender pattern matches.
fn sender_matching(pattern: &str) -> String {
    match pattern.strip_suffix(NAME_WILDCARD) {
        Some("") => SMOKE_PEER.to_owned(),
        Some(prefix) => format!("{prefix}{SMOKE_ID}"),
        None => pattern.to_owned(),
    }
}

fn first<T: Copy>(listed: &[T], fallback: T) -> T {
    listed.first().copied().unwrap_or(fallback)
}

fn text() -> Untrusted {
    Untrusted::text(SMOKE_STRING)
}

#[cfg(test)]
mod tests;
