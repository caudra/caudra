//! Dry runs: a finished firing's event run again against the current script and args and a copy
//! of the current state, with nothing leaving the session. The firing's journal supplies its seed,
//! so tokens come out the same, its clock, which `now()` answers, and its `http` settlements;
//! every other request is recorded, not performed. Capability checks and per-firing limits apply;
//! the automation's limits are only reported.

use std::cell::RefCell;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use workcell_js_runtime::{CallState, Journal, request_digest};

use crate::engine::{Discard, Firing, FiringOutcome, Program, failure_from_json, run_firing};
use crate::event::{Audience, Event};
use crate::host::{
    ActionKind, ActionReply, ActionRequest, AutomationHost, CallSite, Failure, GitCompare, GoalSet,
    HostError, HostResult, HttpResponse, Interruption, PublishReceipt, SendReceipt, SendStatus,
    WorkflowStarted,
};
use crate::limits::LimitRefusal;
use crate::untrusted::{UNTRUSTED_TAG, wrapped};

/// The run id `start_workflow` answers in a dry run.
pub const DRY_RUN_ID: &str = "dry-run";
/// The message id replies, sends and publications answer in a dry run.
pub const DRY_MESSAGE_ID: &str = "dry-run";
/// The status of an `http` request the journal does not hold.
pub const STUB_STATUS: u16 = 0;
const RESPONSE_STATUS: &str = "status";
const RESPONSE_BODY: &str = "body";
const RESPONSE_JSON: &str = "json";

/// An `http` request the original firing made, as its journal recorded the outcome.
#[derive(Debug, Clone, PartialEq)]
pub struct JournalEntry {
    /// [`request_digest`] of the call, as the runtime journaled it.
    pub request: String,
    pub result: Result<HttpResponse, Failure>,
}

/// A finished firing to run again.
pub struct DryRun<'a> {
    pub program: &'a Program,
    pub event: &'a Event,
    /// A copy of the current state, as tagged JSON.
    pub state: &'a Value,
    pub args: &'a Map<String, Value>,
    /// The original firing's seed.
    pub seed: u64,
    /// The original firing's time, in unix milliseconds.
    pub now_ms: i64,
    /// The original firing's `http` requests in call order, as [`journal_entries`] reads them.
    pub journal: &'a [JournalEntry],
    /// What the automation's limits answer now.
    pub admission: Result<(), LimitRefusal>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DryRunReport {
    /// How the firing would end, with the state change it would commit.
    pub outcome: FiringOutcome,
    /// Every request in call order, logs included.
    pub actions: Vec<DryAction>,
    /// The limit that would have refused the firing's first charging action.
    pub limited: Option<LimitRefusal>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DryAction {
    pub site: CallSite,
    pub request: ActionRequest,
    pub answer: Answer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// Not performed. Replies carry the placeholder ids.
    Recorded,
    /// An `http` request answered from the original firing's journal.
    Journal,
    /// An `http` request the journal does not hold, answered with [`STUB_STATUS`], an empty
    /// body and no JSON.
    Stubbed,
}

struct DryRunHost<'a> {
    now_ms: i64,
    comparison: Result<Option<GitCompare>, Failure>,
    /// Entries no request has matched yet, in journal order.
    unmatched: RefCell<Vec<&'a JournalEntry>>,
    actions: RefCell<Vec<DryAction>>,
}

/// Runs the firing again. Nothing is performed or stored.
pub fn dry_run(run: DryRun<'_>) -> DryRunReport {
    dry_run_with_git_compare(run, Ok(None))
}

/// Replays a read-only git query from a scripted answer, without inspecting a repository.
pub fn dry_run_with_git_compare(
    run: DryRun<'_>,
    comparison: Result<Option<GitCompare>, Failure>,
) -> DryRunReport {
    let host = DryRunHost {
        now_ms: run.now_ms,
        comparison,
        unmatched: RefCell::new(run.journal.iter().collect()),
        actions: RefCell::default(),
    };
    let start_unix_ms = u64::try_from(run.now_ms).unwrap_or_default();
    let outcome = run_firing(
        Firing {
            program: run.program,
            event: run.event,
            state: run.state,
            args: run.args,
            host: &host,
        },
        Journal::new(run.program.start_record(run.seed, start_unix_ms)),
        Discard,
    );
    let limited = run.admission.err().filter(|_| outcome.charged);
    DryRunReport {
        outcome,
        actions: host.actions.into_inner(),
        limited,
    }
}

/// The `http` settlements of a firing's journal, which a dry run answers from. A settlement
/// that does not read back is left out, so the dry run stubs its request.
pub fn journal_entries(journal: &Journal) -> Vec<JournalEntry> {
    journal
        .entries()
        .filter(|(_, entry)| entry.name == ActionKind::Http.as_str())
        .filter_map(|(_, entry)| {
            let CallState::Settled(settlement) = &entry.state else {
                return None;
            };
            let json: Value = serde_json::from_str(&settlement.result).ok()?;
            let result = match settlement.ok {
                true => Ok(http_response(&json)?),
                false => Err(failure_from_json(&json)?),
            };
            Some(JournalEntry {
                request: entry.request.clone(),
                result,
            })
        })
        .collect()
}

/// An `http` reply as the engine handed it to the guest.
fn http_response(json: &Value) -> Option<HttpResponse> {
    let untrusted = |key: &str| match json.get(key)? {
        Value::Object(entries) => wrapped(entries, UNTRUSTED_TAG).cloned(),
        _ => None,
    };
    Some(HttpResponse {
        status: u16::try_from(json.get(RESPONSE_STATUS)?.as_u64()?).ok()?,
        body: untrusted(RESPONSE_BODY)?.as_str()?.to_owned(),
        json: untrusted(RESPONSE_JSON),
    })
}

impl AutomationHost for DryRunHost<'_> {
    fn now_ms(&self) -> i64 {
        self.now_ms
    }

    fn git_compare(&self, _base: &str) -> Result<Option<GitCompare>, Failure> {
        self.comparison.clone()
    }

    fn interrupted(&self) -> Option<Interruption> {
        None
    }

    fn admit(&self) -> Result<(), LimitRefusal> {
        Ok(())
    }

    fn act(&self, site: CallSite, request: ActionRequest) -> HostResult<ActionReply> {
        let (answer, reply) = self.answer(&request);
        self.actions.borrow_mut().push(DryAction {
            site,
            request,
            answer,
        });
        reply.map_err(HostError::Failure)
    }
}

impl DryRunHost<'_> {
    fn answer(&self, request: &ActionRequest) -> (Answer, Result<ActionReply, Failure>) {
        let reply = match request {
            ActionRequest::Http(_) => {
                return match self.journaled(request) {
                    Some(Ok(response)) => (Answer::Journal, Ok(ActionReply::Http(response))),
                    Some(Err(failure)) => (Answer::Journal, Err(failure)),
                    None => (Answer::Stubbed, Ok(stub_reply())),
                };
            }
            ActionRequest::SetGoal(goal) => ActionReply::GoalSet(GoalSet {
                condition: goal.condition.clone(),
            }),
            ActionRequest::Reply { .. } | ActionRequest::Send(_) => {
                ActionReply::Sent(SendReceipt {
                    status: SendStatus::Queued,
                    message_id: DRY_MESSAGE_ID.to_owned(),
                    reason: None,
                })
            }
            ActionRequest::Publish { .. } => published(Audience::Topic),
            ActionRequest::Broadcast { .. } => published(Audience::Broadcast),
            ActionRequest::StartWorkflow(run) => ActionReply::WorkflowStarted(WorkflowStarted {
                run_id: DRY_RUN_ID.to_owned(),
                name: run.name.clone(),
            }),
            ActionRequest::Message(_)
            | ActionRequest::Notify { .. }
            | ActionRequest::Pause { .. }
            | ActionRequest::Done { .. }
            | ActionRequest::Log { .. } => ActionReply::Done,
        };
        (Answer::Recorded, Ok(reply))
    }

    /// The first unmatched entry journaled for the same request, which it then answers no more.
    fn journaled(&self, request: &ActionRequest) -> Option<Result<HttpResponse, Failure>> {
        let digest = journal_digest(request);
        let mut unmatched = self.unmatched.borrow_mut();
        let index = unmatched.iter().position(|entry| entry.request == digest)?;
        Some(unmatched.remove(index).result.clone())
    }
}

/// The digest the runtime journals for the host call that carries `request`.
pub fn journal_digest(request: &ActionRequest) -> String {
    journal_digest_of(request.kind(), &request.to_journal())
}

/// [`journal_digest`] of a request as [`ActionRequest::to_journal`] writes it.
pub fn journal_digest_of(kind: ActionKind, journal: &Value) -> String {
    request_digest(kind.as_str(), &json!([journal]).to_string())
}

fn stub_reply() -> ActionReply {
    ActionReply::Http(HttpResponse {
        status: STUB_STATUS,
        body: String::new(),
        json: None,
    })
}

fn published(audience: Audience) -> ActionReply {
    ActionReply::Published(PublishReceipt {
        message_id: DRY_MESSAGE_ID.to_owned(),
        audience,
        recipients: Vec::new(),
        skipped: 0,
        queued: Vec::new(),
    })
}

#[cfg(test)]
mod tests;
