//! What a client reads of a session's tasks and how it guides one, beside
//! `_caudra/task/kill`.

use std::collections::{HashMap, HashSet};
use std::ops::Not;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_client_protocol_schema::v1::{Error as AcpError, SessionId, SessionUpdate};
use caudra_agent::background::transcript::{self, TranscriptMessage};
use caudra_agent::background::{TRANSCRIPT_DROPPED_FIELD, TranscriptSave};
use caudra_agent::headless::GuideError;
use caudra_agent::session::control::{TaskGuideReceipt, TaskGuideState};
use caudra_agent::tools::ToolRegistry;
use caudra_agent::{History, TaskCard};
use caudra_providers::transcript_pages::{TRANSCRIPT_PAGE_MESSAGES, page_start};
use caudra_providers::{ContentBlock, Message};
use caudra_storage::id::{GenerationId, MessageId, SessionId as CaudraSessionId};
use caudra_storage::media::MediaStore;
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::{StateDir, paths};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::child_work::{ChildView, META_SUBAGENT_ID, unknown_task};
use crate::dispatch::ext_response;
use crate::errors::{internal, invalid_params, invalid_target, params, parse_params};
use crate::notices::{self, PageNotice};
use crate::outbound::Caller;
use crate::server::Server;
use crate::{restore, structured, translate};

/// Sends a running agent task a message, or with `interrupt` replaces its
/// current turn with one, as the `task_control` tool's guide does.
pub(crate) const TASK_GUIDE: &str = "_caudra/task/guide";
pub(crate) const TASK_LIST: &str = "_caudra/task/list";
pub(crate) const TASK_TRANSCRIPT: &str = "_caudra/task/transcript";
pub(crate) const CURSOR_PAST_END: &str = "cursor is past the end of the task's transcript";
pub(crate) const CURSOR_AND_END: &str = "name a cursor or read from the end, not both";
/// A running task's transcript saves reach a structured client at most this
/// often per invocation. A save inside the wait is told when it ends, or at
/// once when the invocation does.
pub(crate) const TRANSCRIPT_SAVED_INTERVAL: Duration = Duration::from_secs(1);
const LIVE_SUBAGENT_STATE: &str = "running";
/// A stopped task the guidance continues waits to run again on it.
const CONTINUING_STATE: &str = "queued";
const MAX_RECONCILE_IDS: usize = 256;
const MAX_RECONCILE_ID_BYTES: usize = 256;
const HAVE_FIELD: &str = "have";
const EVENT_FIELD: &str = "event";
const INVOCATION_ID_FIELD: &str = "invocationId";
pub(crate) const SNAPSHOT_ID_FIELD: &str = "snapshotId";
const REWRITTEN_FIELD: &str = "rewritten";
const UNDELIVERED_GUIDANCE_FIELD: &str = "undelivered_guidance";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Guide {
    session_id: SessionId,
    task_id: String,
    message: String,
    #[serde(default)]
    interrupt: bool,
}

/// What a guide answers: the task as it stood, and whether the guidance
/// waits for its next step or replaces its current turn.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Guided {
    task_id: String,
    state: String,
    guidance: Guidance,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Guidance {
    Queued,
    Replacing,
}

impl Guided {
    fn new(receipt: TaskGuideReceipt, interrupt: bool) -> Self {
        Self {
            task_id: receipt.task_id,
            state: match receipt.state {
                TaskGuideState::Managed(state) => state,
                TaskGuideState::LiveSubagent => LIVE_SUBAGENT_STATE.into(),
                TaskGuideState::Continuing { .. } => CONTINUING_STATE.into(),
            },
            guidance: match interrupt {
                true => Guidance::Replacing,
                false => Guidance::Queued,
            },
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionTasks {
    session_id: SessionId,
}

/// A session's tasks, running and recently settled, each naming the task
/// that started it in `owner`.
#[derive(Serialize)]
struct TaskList {
    tasks: Vec<TaskCard>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct TranscriptRequest {
    session_id: SessionId,
    task_id: String,
    /// The run of the task to read; its newest when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    invocation_id: Option<String>,
    /// The first message the page shows; the start when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cursor: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    from: Option<ReadFrom>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ReadFrom {
    /// The last page, the one holding the transcript's newest message.
    End,
}

/// Which messages of a transcript of `total` a request shows.
#[derive(Debug, PartialEq, Eq)]
struct PageSpan {
    start: usize,
    end: usize,
    total: usize,
}

impl PageSpan {
    /// A page read from the end starts at a multiple of the page size, so it
    /// holds from one message to a full page, and the pages read back from
    /// it stay the same as the transcript grows.
    fn of(request: &TranscriptRequest, total: usize) -> Result<Self, AcpError> {
        let start = match (request.cursor, request.from) {
            (Some(_), Some(_)) => return Err(invalid_params(CURSOR_AND_END)),
            (Some(cursor), None) if cursor > total => {
                return Err(invalid_params(CURSOR_PAST_END));
            }
            (Some(cursor), None) => cursor,
            (None, None) => 0,
            (None, Some(ReadFrom::End)) => page_start(total.saturating_sub(1)),
        };
        Ok(Self {
            start,
            end: start.saturating_add(TRANSCRIPT_PAGE_MESSAGES).min(total),
            total,
        })
    }

    fn next_cursor(&self) -> Option<usize> {
        (self.end < self.total).then_some(self.end)
    }

    fn prev_cursor(&self) -> Option<usize> {
        (self.start > 0).then(|| self.start.saturating_sub(TRANSCRIPT_PAGE_MESSAGES))
    }
}

/// A page of the transcript the requested invocation last saved, as
/// `session/load` shows a conversation, of the `total` messages it saved.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TranscriptPage {
    task_id: String,
    invocation_id: String,
    updates: Vec<SessionUpdate>,
    next_cursor: Option<usize>,
    prev_cursor: Option<usize>,
    total: usize,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReconcileRequest {
    #[serde(default)]
    snapshot_id: Option<GenerationId>,
    #[serde(default)]
    have: Vec<String>,
    #[serde(default)]
    include_unread_guidance: bool,
}

impl ReconcileRequest {
    fn parse(raw: &Value) -> Result<Self, AcpError> {
        if let Some(have) = params(raw).get(HAVE_FIELD).and_then(Value::as_array)
            && (have.len() > MAX_RECONCILE_IDS
                || have.iter().any(|id| {
                    id.as_str()
                        .is_some_and(|id| id.len() > MAX_RECONCILE_ID_BYTES)
                }))
        {
            return Err(invalid_params(&format!(
                "have must contain at most {MAX_RECONCILE_IDS} ids of at most {MAX_RECONCILE_ID_BYTES} bytes each"
            )));
        }
        parse_params(raw)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ChildTranscriptPage {
    #[serde(flatten)]
    page: TranscriptPage,
    snapshot_id: Option<GenerationId>,
    snapshot_changed: bool,
    stable_ids: bool,
    start: usize,
    end: usize,
    saved: Vec<String>,
    settled: Vec<String>,
    finished: bool,
    dropped: bool,
    #[serde(skip_serializing_if = "Not::not")]
    unread_guidance: bool,
    /// The notices the page's messages told, which a page with no update to follow still holds.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    notices: Vec<PageNotice>,
}

/// What a structured client hears when a running task's transcript saved.
#[derive(Serialize)]
#[serde(
    tag = "type",
    rename = "task_transcript_saved",
    rename_all = "camelCase"
)]
struct TranscriptSaved<'a> {
    task_id: &'a str,
    invocation_id: &'a str,
    messages: usize,
}

/// When each invocation's save was last told, and which save that was, so
/// no running invocation is told more often than [`TRANSCRIPT_SAVED_INTERVAL`].
pub(crate) struct TranscriptSaves {
    parent: SessionId,
    told: HashMap<String, (Instant, u64)>,
    snapshots: HashMap<String, GenerationId>,
}

impl TranscriptSaves {
    pub(crate) fn new(parent: SessionId) -> Self {
        Self {
            parent,
            told: HashMap::new(),
            snapshots: HashMap::new(),
        }
    }

    /// [`Self::observe`], each notice naming the snapshot its invocation's
    /// transcript is at and whether it was rewritten, as a client reading
    /// child sessions pages it; [`plain_save`] takes both off for the rest.
    pub(crate) fn observe_snapshots(
        &mut self,
        saves: &HashMap<String, TranscriptSave>,
        snapshots: HashMap<String, GenerationId>,
        now: Instant,
    ) -> (Vec<Value>, Option<Instant>) {
        let rewritten: HashSet<_> = self
            .snapshots
            .iter()
            .filter_map(|(invocation, snapshot)| {
                (saves.contains_key(invocation) && snapshots.get(invocation) != Some(snapshot))
                    .then_some(invocation.clone())
            })
            .collect();
        for invocation in &rewritten {
            self.told.remove(invocation);
        }
        let (mut notices, due) = self.observe(saves, now);
        for notice in &mut notices {
            let invocation = notice[EVENT_FIELD][INVOCATION_ID_FIELD]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            notice[EVENT_FIELD][SNAPSHOT_ID_FIELD] = json!(snapshots.get(&invocation));
            notice[EVENT_FIELD][REWRITTEN_FIELD] = json!(rewritten.contains(&invocation));
        }
        self.snapshots = snapshots;
        (notices, due)
    }

    /// The `_caudra/event` params `saves` call for at `now`, and when the
    /// first save held back for the interval is due.
    pub(crate) fn observe(
        &mut self,
        saves: &HashMap<String, TranscriptSave>,
        now: Instant,
    ) -> (Vec<Value>, Option<Instant>) {
        self.told
            .retain(|invocation, _| saves.contains_key(invocation));
        let mut notices = Vec::new();
        let mut due: Option<Instant> = None;
        for (invocation, save) in saves {
            if let Some(&(at, told)) = self.told.get(invocation) {
                if told == save.saves {
                    continue;
                }
                let next = at + TRANSCRIPT_SAVED_INTERVAL;
                if !save.ended && now < next {
                    due = Some(due.map_or(next, |due| due.min(next)));
                    continue;
                }
            }
            let event = TranscriptSaved {
                task_id: &save.task_id,
                invocation_id: invocation,
                messages: save.messages,
            };
            notices.push(json!({ "sessionId": self.parent, "runId": null, "event": event }));
            self.told.insert(invocation.clone(), (now, save.saves));
        }
        (notices, due)
    }
}

/// A save notice of [`TranscriptSaves::observe_snapshots`] as a client that
/// reads no child sessions pages the transcript, without its snapshot.
pub(crate) fn plain_save(notice: &Value) -> Value {
    let mut plain = notice.clone();
    if let Some(event) = plain.get_mut(EVENT_FIELD).and_then(Value::as_object_mut) {
        event.remove(SNAPSHOT_ID_FIELD);
        event.remove(REWRITTEN_FIELD);
    }
    plain
}

impl Server {
    /// Answered once the task's queue holds the guidance. Every structured
    /// connection attached to the session hears it as `task_guidance_queued`,
    /// as it hears the model's. Guidance the task never reads goes back to this
    /// connection while it is present.
    pub(crate) fn guide_task(&self, caller: Caller, raw: &Value) {
        let guide = match parse_params::<Guide>(raw) {
            Ok(guide) => guide,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let state = match self.attached(&guide.session_id, caller.connection) {
            Ok(state) => state,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let author = state.outbound.controller(caller.connection).id;
        let guiding = state
            .owner
            .guide_task(guide.task_id, guide.message, guide.interrupt, author);
        let outbound = state.outbound.clone();
        state.owner.dispatch(async move {
            let result = guiding
                .await
                .and_then(|receipt| ext_response(&Guided::new(receipt, guide.interrupt)));
            outbound.reply(caller, result);
        });
    }

    pub(crate) fn list_tasks(&self, caller: Caller, raw: &Value) {
        let result = parse_params::<SessionTasks>(raw).and_then(|target| {
            let owner = &self.attached(&target.session_id, caller.connection)?.owner;
            let tasks = owner
                .background()
                .map(|background| background.list())
                .unwrap_or_default();
            ext_response(&TaskList { tasks })
        });
        self.respond(caller, result);
    }

    pub(crate) fn task_transcript(&self, caller: Caller, raw: &Value) {
        let request = match parse_params::<TranscriptRequest>(raw) {
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let state = match self.attached(&request.session_id, caller.connection) {
            Ok(state) => state,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let Some(background) = state.owner.background() else {
            return self.respond(caller, Err(unknown_task(&request.task_id)));
        };
        let registry = Arc::clone(&state.runtime.registry);
        let cwd = state.cwd.clone();
        let storage = state.owner.storage().clone();
        let outbound = state.outbound.clone();
        let sessions = self
            .client(caller.connection)
            .is_some_and(|client| client.child_view == ChildView::Sessions);
        let reconciliation = if sessions {
            match ReconcileRequest::parse(raw) {
                Ok(options) => options,
                Err(error) => return self.respond(caller, Err(error)),
            }
        } else {
            ReconcileRequest::default()
        };
        let session = state.owner.session().id();
        smol::spawn(async move {
            let result = async {
                let card = match &request.invocation_id {
                    Some(invocation) => {
                        background
                            .status_invocation_async(&request.task_id, invocation)
                            .await
                    }
                    None => background.status_async(&request.task_id).await,
                }
                .map_err(|_| unknown_task(&request.task_id))?;
                if sessions {
                    let finished = !card.active();
                    let messages = background
                        .transcript_with_identity(&card.invocation_id)
                        .await
                        .map_err(|error| internal(&error))?
                        .unwrap_or_default();
                    let record = background
                        .record_invocation(&card.invocation_id)
                        .await
                        .map_err(|error| internal(&error))?;
                    let dropped = record.request[TRANSCRIPT_DROPPED_FIELD]
                        .as_bool()
                        .unwrap_or(false);
                    let unread_guidance = reconciliation.include_unread_guidance
                        && record
                            .outcome
                            .as_ref()
                            .and_then(|outcome| outcome[UNDELIVERED_GUIDANCE_FIELD].as_array())
                            .is_some_and(|messages| !messages.is_empty());
                    return smol::unblock(move || {
                        let page = child_transcript_page(
                            &registry,
                            messages,
                            &request,
                            &reconciliation,
                            &cwd,
                            &storage,
                            session,
                        )?;
                        ext_response(&ChildTranscriptPage {
                            page: TranscriptPage {
                                task_id: card.task_id,
                                invocation_id: card.invocation_id,
                                updates: page.updates,
                                next_cursor: page.span.next_cursor(),
                                prev_cursor: page.span.prev_cursor(),
                                total: page.span.total,
                            },
                            snapshot_id: page.snapshot_id,
                            snapshot_changed: page.snapshot_changed,
                            stable_ids: page.stable_ids,
                            start: page.span.start,
                            end: page.span.end,
                            saved: page.saved,
                            settled: page.settled,
                            finished,
                            dropped,
                            unread_guidance,
                            notices: page.notices,
                        })
                    })
                    .await;
                }
                let messages = background
                    .transcript(&card.invocation_id)
                    .await
                    .map_err(|error| internal(&error))?
                    .unwrap_or_default();
                let (updates, span) = smol::unblock(move || {
                    transcript_page(&registry, messages, &request, &cwd, &storage)
                })
                .await?;
                ext_response(&TranscriptPage {
                    task_id: card.task_id,
                    invocation_id: card.invocation_id,
                    updates,
                    next_cursor: span.next_cursor(),
                    prev_cursor: span.prev_cursor(),
                    total: span.total,
                })
            }
            .await;
            outbound.reply(caller, result);
        })
        .detach();
    }
}

pub(crate) fn refusal(error: GuideError) -> AcpError {
    match error {
        GuideError::Empty | GuideError::TooLarge => invalid_params(&error),
        GuideError::UnknownTask(task_id) => unknown_task(&task_id),
        GuideError::Refused(reason) => invalid_target(&reason),
    }
}

/// The updates showing the page of `messages` that `request` asks for, and
/// which messages those are. The messages before the page are replayed but
/// not shown, so a result names the call it answers.
fn transcript_page(
    registry: &ToolRegistry,
    mut messages: Vec<Message>,
    request: &TranscriptRequest,
    cwd: &Path,
    storage: &StateDir,
) -> Result<(Vec<SessionUpdate>, PageSpan), AcpError> {
    let span = PageSpan::of(request, messages.len())?;
    messages.truncate(span.end);
    let updates = translate::replay_task_history_from(
        registry,
        &History::new(messages),
        cwd,
        paths::home().as_deref(),
        Some(&MediaStore::new(storage)),
        span.start,
    );
    Ok((updates, span))
}

struct Reconciled {
    updates: Vec<SessionUpdate>,
    span: PageSpan,
    snapshot_id: Option<GenerationId>,
    snapshot_changed: bool,
    stable_ids: bool,
    saved: Vec<String>,
    settled: Vec<String>,
    notices: Vec<PageNotice>,
}

fn child_transcript_page(
    registry: &ToolRegistry,
    mut messages: Vec<TranscriptMessage>,
    request: &TranscriptRequest,
    options: &ReconcileRequest,
    cwd: &Path,
    storage: &StateDir,
    session: CaudraSessionId,
) -> Result<Reconciled, AcpError> {
    let snapshot_id = transcript::snapshot(&messages);
    let stable_ids = messages
        .iter()
        .all(|message| message.caudra_identity.is_some());
    let snapshot_changed = options.snapshot_id.is_some() && options.snapshot_id != snapshot_id;
    let span = if snapshot_changed {
        PageSpan {
            start: 0,
            end: 0,
            total: messages.len(),
        }
    } else {
        PageSpan::of(request, messages.len())?
    };
    let mut known_messages = HashSet::new();
    let mut known_calls = HashSet::new();
    let mut terminal_calls = HashSet::new();
    for message in &messages {
        if let Some(identity) = &message.caudra_identity {
            known_messages.insert(identity.id.to_string());
        }
        for block in &message.message.content {
            match block {
                ContentBlock::ToolUse { id, .. } => {
                    known_calls.insert(id.clone());
                }
                ContentBlock::ToolResult { tool_use_id, .. } => {
                    known_calls.insert(tool_use_id.clone());
                    terminal_calls.insert(tool_use_id.clone());
                }
                _ => {}
            }
        }
    }
    let saved = options
        .have
        .iter()
        .filter(|id| {
            let owner = id
                .split_once(translate::THOUGHT_ID_INFIX)
                .map_or(id.as_str(), |(owner, _)| owner);
            known_messages.contains(owner) || known_calls.contains(*id)
        })
        .cloned()
        .collect();
    let settled = options
        .have
        .iter()
        .filter(|id| terminal_calls.contains(*id))
        .cloned()
        .collect();
    let archived = (!messages
        .iter()
        .any(|message| message.caudra_compaction_summary))
    .then_some(0);
    messages.truncate(span.end);
    let history = transcript::history(messages);
    let (mut updates, ends) = translate::replay_history_indexed(
        registry,
        &history,
        cwd,
        paths::home().as_deref(),
        Some(&MediaStore::new(storage)),
        span.start,
    );
    let ids: HashSet<_> = updates
        .iter()
        .filter_map(|update| match update {
            SessionUpdate::ToolCall(call) => Some(call.tool_call_id.to_string()),
            SessionUpdate::ToolCallUpdate(call) => Some(call.tool_call_id.to_string()),
            _ => None,
        })
        .collect();
    let prompts: HashSet<MessageId> = updates
        .iter()
        .filter_map(|update| match update {
            SessionUpdate::UserMessageChunk(chunk) => {
                chunk.message_id.as_ref()?.to_string().parse().ok()
            }
            _ => None,
        })
        .collect();
    if !updates.is_empty() {
        let db = SessionDatabase::open_read_only(storage).map_err(|error| internal(&error))?;
        let decisions = restore::agent_decisions(
            db.load_engine_decisions(session),
            session,
            Some(&request.task_id),
        );
        restore::carry_decisions(
            &mut updates,
            &ends,
            &history,
            &decisions,
            archived,
            span.start,
        );
        if !ids.is_empty() {
            let mut outputs = HashMap::new();
            let mut records = HashMap::new();
            for id in ids {
                if let Some(output) = db
                    .tool_output(session, &id)
                    .map_err(|error| internal(&error))?
                {
                    outputs.insert(id.clone(), Arc::new(output));
                }
                if let Some(record) = db
                    .tool_record(session, &id)
                    .map_err(|error| internal(&error))?
                {
                    records.insert(id, record);
                }
            }
            structured::replay(
                &mut updates,
                &outputs,
                &records,
                &history,
                registry,
                &structured::policy(cwd),
            );
            structured::structured_replay(&mut updates);
        }
        let mut totals = HashMap::new();
        for prompt in prompts {
            if let Some(kept) = db
                .subagent_turn_totals(session, prompt)
                .map_err(|error| internal(&error))?
            {
                totals.insert(prompt, kept);
            }
        }
        restore::carry_turn_totals(&mut updates, &totals, None, true);
    }
    for update in &mut updates {
        structured::extend(update, json!({ META_SUBAGENT_ID: request.task_id }));
    }
    Ok(Reconciled {
        updates,
        notices: notices::task_notices(&history, span.start, stable_ids),
        span,
        snapshot_id,
        snapshot_changed,
        stable_ids,
        saved,
        settled,
    })
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use agent_client_protocol_schema::v1::ErrorCode;
    use caudra_agent::background::BackgroundTasks;
    use caudra_agent::decisions::{DecisionFeature, DecisionNote, NoteAnchor, NoteOutcome};
    use caudra_agent::restart::{StopCause, nudge};
    use caudra_agent::session::SessionReadResources;
    use caudra_agent::session::control::{ContinuationOutcome, TaskGuideReceipt};
    use caudra_agent::tools::ToolEffect;
    use caudra_agent::{
        AgentEvent, BatchToolEntry, BatchToolStatus, StoredSession, ToolAccounting, ToolOutput,
    };
    use caudra_config::decisions::FeatureMode;
    use caudra_providers::{ContentBlock, Role};
    use caudra_storage::background::{JobKind, JobOwner, JobPayload, TaskRecord};
    use caudra_storage::tool_calls::Provenance;
    use caudra_storage::tool_ledger::ToolOutcome;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::child_work::UNKNOWN_TASK;
    use crate::notices::{HISTORY_EVENT, POSITION_MARK};
    use crate::test_support::{
        FIXTURE_MESSAGE_ID, FIXTURE_SESSION_ID, FRAME_TIMEOUT, PROMPT_ID, TestServer, web_fixture,
    };
    use crate::turn::META_DURATION_MS;
    use caudra_storage::id::MessageId;
    use caudra_storage::turn_totals::TurnTotals;

    const TASK: &str = "task-7";
    const INVOCATION: &str = "invocation-7";
    const NEWER_INVOCATION: &str = "invocation-8";
    const FOREIGN_INVOCATION: &str = "invocation-9";
    const OTHER_TASK: &str = "task-8";
    const PARENT_INVOCATION: &str = "invocation-3";
    const GUIDANCE: &str = "Also cover the error path.";
    const REPORT: &str = "Found the flaky test.";
    const LABEL: &str = "Fix the flaky test";
    const CALL: &str = "call-7";
    const REPLY: &str = "Done.";
    const RUNNING: &str = "running";
    const QUEUED: &str = "queued";
    const CONTINUED_CALL: &str = "continued-call";
    const MODE: &str = "build";
    const MAX_GUIDANCE_BYTES: usize = 128 * 1024;
    const STORED_MODEL: &str = "test/model";
    const STORED_CWD: &str = "/project";
    const STORED_TOOL: &str = "file_read";
    const STORED_DURATION: u64 = 42;
    const STORED_TURN_DURATION: u64 = 4_200;
    const RECONCILE_FILL: &str = "x";
    const RECONCILE_UNICODE: &str = "é";
    const INVALID_RECONCILE_IDS: &str =
        "have must contain at most 256 ids of at most 256 bytes each";
    const SUCCEEDED: &str = "succeeded";
    const INITIALIZED_CLIENT: &str = "the test connection is initialized";
    const BATCH_CHILD: &str = "call-7:0";
    const TOOL_CALL: &str = "tool_call";
    const TOOL_CALL_UPDATE: &str = "tool_call_update";
    const DECISIONS: &str = "decisions";
    const SUMMARY: &str = "summary";
    const ON_THE_BATCH: &str = "Ran the batch read-only";
    const ON_A_BATCH_CHILD: &str = "Ran the batch's read read-only";
    const ON_THE_TURN: &str = "Recalled a memory for the turn";
    const NOT_OURS: &str = "Decided for another agent";
    const BEFORE_THE_COMPACTION: &str = "Recalled a memory before the compaction";
    const COMPACTION_SUMMARY: &str = "The child read src and found the panic";
    const DECIDED_AT_MS: u64 = 1_700_000_000_000;
    /// The message index of the child's reply, which starts the page after the turn's decision.
    const REPLY_AT: usize = 3;
    const RESUME_AS_PROMPT: &str = "a restarted task's resume reminder is no prompt of its page";
    const PASTED_QUESTION: &str = "why did the build stop?";
    const INJECTED: &str = "injected";
    const NOTICES_HELD: &str = "a page with no update to follow still holds its notices";

    #[test_case(false; "empty_transcript")]
    #[test_case(true; "dropped_final_transcript")]
    fn child_pages_distinguish_dropped_transcripts_from_empty_ones(dropped: bool) {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();
        let temp = TempDir::new().unwrap();
        let background = running_tasks(&test, &sid, &temp);
        sessions_client(&mut test);
        background.insert_record_for_test(settled_run(&background, TASK, INVOCATION, 0, dropped));
        test.server.handle_message(request(
            TASK_TRANSCRIPT,
            json!({ "sessionId": sid, "taskId": TASK }),
        ));
        let response = test.awaited_message();
        assert_eq!(response["result"]["dropped"], dropped);
        assert_eq!(response["result"]["total"], 0);
        assert_eq!(response["result"]["snapshotId"], Value::Null);
        assert_eq!(response["result"]["finished"], true);
        smol::block_on(background.shutdown()).unwrap();
    }

    #[test_case(None, INVOCATION, false; "legacy_request")]
    #[test_case(Some(false), INVOCATION, false; "opted_out")]
    #[test_case(Some(true), INVOCATION, true; "unread_on_older_run")]
    #[test_case(Some(true), NEWER_INVOCATION, false; "empty_on_newer_run")]
    fn child_pages_only_flag_unread_guidance_on_request(
        include: Option<bool>,
        invocation: &str,
        unread: bool,
    ) {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();
        let temp = TempDir::new().unwrap();
        let background = running_tasks(&test, &sid, &temp);
        sessions_client(&mut test);
        let mut older = settled_run(&background, TASK, INVOCATION, 0, false);
        older.outcome = Some(json!({ UNDELIVERED_GUIDANCE_FIELD: [GUIDANCE] }));
        background.insert_record_for_test(older);
        let mut newer = settled_run(&background, TASK, NEWER_INVOCATION, 1, false);
        newer.outcome = Some(json!({ UNDELIVERED_GUIDANCE_FIELD: [] }));
        background.insert_record_for_test(newer);
        let mut params =
            json!({ "sessionId": sid, "taskId": TASK, INVOCATION_ID_FIELD: invocation });
        if let Some(include) = include {
            params["includeUnreadGuidance"] = json!(include);
        }
        test.server.handle_message(request(TASK_TRANSCRIPT, params));
        let page = test.awaited_message()["result"].take();
        assert_eq!(page[INVOCATION_ID_FIELD], invocation);
        assert_eq!(
            page.get("unreadGuidance"),
            unread.then_some(&Value::Bool(true))
        );
        assert!(!page.to_string().contains(GUIDANCE));
        smol::block_on(background.shutdown()).unwrap();
    }

    /// A read naming an invocation shows that run of the task, even once a
    /// newer one started; a read naming none shows the newest.
    #[test_case(Some(INVOCATION), INVOCATION, true; "the_named_older_run")]
    #[test_case(Some(NEWER_INVOCATION), NEWER_INVOCATION, false; "the_named_newer_run")]
    #[test_case(None, NEWER_INVOCATION, false; "the_newest_run")]
    fn a_read_shows_the_invocation_it_names(named: Option<&str>, shown: &str, dropped: bool) {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();
        let temp = TempDir::new().unwrap();
        let background = running_tasks(&test, &sid, &temp);
        sessions_client(&mut test);
        background.insert_record_for_test(settled_run(&background, TASK, INVOCATION, 0, true));
        background.insert_record_for_test(settled_run(
            &background,
            TASK,
            NEWER_INVOCATION,
            1,
            false,
        ));
        let mut params = json!({ "sessionId": sid, "taskId": TASK });
        if let Some(named) = named {
            params[INVOCATION_ID_FIELD] = json!(named);
        }

        test.server.handle_message(request(TASK_TRANSCRIPT, params));

        let page = test.awaited_message()["result"].take();
        assert_eq!(page[INVOCATION_ID_FIELD], shown);
        assert_eq!(page["dropped"], dropped);
        smol::block_on(background.shutdown()).unwrap();
    }

    /// An invocation is read only through the session and task that ran it.
    #[test_case(OTHER_TASK, INVOCATION; "another_task")]
    #[test_case(TASK, FOREIGN_INVOCATION; "another_session")]
    fn an_invocation_outside_the_task_is_unknown(task: &str, invocation: &str) {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();
        let foreign = test.add_session();
        let temp = TempDir::new().unwrap();
        let background = running_tasks(&test, &sid, &temp);
        let foreign_background = running_tasks(&test, &foreign, &temp);
        background.insert_record_for_test(settled_run(&background, TASK, INVOCATION, 0, false));
        background.insert_record_for_test(settled_run(
            &background,
            OTHER_TASK,
            NEWER_INVOCATION,
            1,
            false,
        ));
        foreign_background.insert_record_for_test(settled_run(
            &foreign_background,
            TASK,
            FOREIGN_INVOCATION,
            0,
            false,
        ));

        test.server.handle_message(request(
            TASK_TRANSCRIPT,
            json!({ "sessionId": sid, "taskId": task, INVOCATION_ID_FIELD: invocation }),
        ));

        let refused = test.awaited_message();
        let message = refused["error"]["message"].as_str().unwrap();
        assert!(message.starts_with(UNKNOWN_TASK), "{refused}");
        smol::block_on(background.shutdown()).unwrap();
        smol::block_on(foreign_background.shutdown()).unwrap();
    }

    /// A connection reads no invocation of a session it is not attached to.
    #[test]
    fn a_session_the_connection_is_not_attached_to_is_refused() {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();
        let temp = TempDir::new().unwrap();
        let background = running_tasks(&test, &sid, &temp);
        background.insert_record_for_test(settled_run(&background, TASK, INVOCATION, 0, false));
        let (stranger, frames) = test.connect();

        test.server.server.handle_message(
            stranger,
            request(
                TASK_TRANSCRIPT,
                json!({ "sessionId": sid, "taskId": TASK, INVOCATION_ID_FIELD: INVOCATION }),
            ),
        );

        let refused = frames.recv_timeout(FRAME_TIMEOUT).unwrap().message();
        assert!(refused["error"].is_object(), "{refused}");
        assert!(refused.get("result").is_none(), "{refused}");
        smol::block_on(background.shutdown()).unwrap();
    }

    /// Has the test connection read child work as child sessions.
    fn sessions_client(test: &mut TestServer) {
        test.server
            .client()
            .as_mut()
            .expect(INITIALIZED_CLIENT)
            .child_view = ChildView::Sessions;
    }

    /// Gives session `sid` a task runtime, as a session that ran tasks has.
    fn running_tasks(test: &TestServer, sid: &SessionId, temp: &TempDir) -> BackgroundTasks {
        let storage = StateDir::from_path(temp.path().into());
        let owner = &test.active(sid).owner;
        let mut stored = StoredSession::new(STORED_MODEL, STORED_CWD);
        stored.id = owner.session().id();
        stored.save(&storage).unwrap();
        let background = smol::block_on(BackgroundTasks::spawn(storage, stored.id)).unwrap();
        let resources = owner.handle().resources.clone();
        resources.replace(Arc::new(SessionReadResources {
            background: Some(background.clone()),
            ..(*resources.load()).clone()
        }));
        background
    }

    fn settled_run(
        background: &BackgroundTasks,
        task_id: &str,
        invocation_id: &str,
        sequence: u64,
        dropped: bool,
    ) -> TaskRecord {
        TaskRecord {
            payload: JobPayload::Agent,
            owner: JobOwner::Main,
            created_at: 0,
            updated_at: 0,
            sequence,
            task_id: task_id.into(),
            invocation_id: invocation_id.into(),
            root_call_id: CALL.into(),
            generation: background.generation(),
            state: SUCCEEDED.into(),
            background: true,
            receipt_accepted: true,
            mode: MODE.into(),
            request: json!({ "call_id": CALL, TRANSCRIPT_DROPPED_FIELD: dropped }),
            outcome: Some(json!({})),
            output_ref: None,
            spec: Value::Null,
            events: Vec::new(),
        }
    }

    #[test_case(MAX_RECONCILE_IDS, MAX_RECONCILE_ID_BYTES, true; "at_both_limits")]
    #[test_case(MAX_RECONCILE_IDS + 1, MAX_RECONCILE_ID_BYTES, false; "too_many_ids")]
    #[test_case(MAX_RECONCILE_IDS, MAX_RECONCILE_ID_BYTES + 1, false; "id_too_long")]
    fn reconciliation_bounds_are_checked_before_deserializing(
        count: usize,
        bytes: usize,
        valid: bool,
    ) {
        let raw = request(
            TASK_TRANSCRIPT,
            json!({HAVE_FIELD: vec![RECONCILE_FILL.repeat(bytes); count]}),
        );
        let parsed = ReconcileRequest::parse(&raw);
        assert_eq!(parsed.is_ok(), valid);
        if let Err(error) = parsed {
            assert_eq!(error.data, Some(json!(INVALID_RECONCILE_IDS)));
        }
    }

    #[test_case(false; "unicode_at_byte_limit")]
    #[test_case(true; "unicode_over_byte_limit")]
    fn reconciliation_counts_utf8_bytes(overflow: bool) {
        let mut id = RECONCILE_UNICODE.repeat(MAX_RECONCILE_ID_BYTES / RECONCILE_UNICODE.len());
        if overflow {
            id.push_str(RECONCILE_FILL);
        }
        let parsed = ReconcileRequest::parse(&request(TASK_TRANSCRIPT, json!({HAVE_FIELD: [id]})));
        assert_eq!(parsed.is_ok(), !overflow);
        if let Err(error) = parsed {
            assert_eq!(error.data, Some(json!(INVALID_RECONCILE_IDS)));
        }
    }

    #[test_case(false; "current_ids")]
    #[test_case(true; "legacy_ids_explicitly_unstable")]
    fn child_pages_keep_ids_and_replay_parent_structured_fields(legacy: bool) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().into());
        let mut stored = StoredSession::new(STORED_MODEL, STORED_CWD);
        stored.insert_tool_output(CALL.into(), ToolOutput::Plain(REPLY.into()));
        stored.amend_tool_record(CALL, |record| {
            record.duration_ms = Some(STORED_DURATION);
            record.outcome = Some(ToolOutcome::Cancelled);
            record.adopt(true);
        });
        let prompt = MessageId::generate();
        stored.add_subagent_turn_request(INVOCATION, prompt, TurnTotals::default());
        stored.end_subagent_turn(INVOCATION, prompt, STORED_TURN_DURATION);
        stored.save(&storage).unwrap();
        let mut history = History::default();
        history.push_in(Message::user(GUIDANCE.into()), prompt);
        let id = MessageId::generate();
        history.push_in(
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: CALL.into(),
                    name: STORED_TOOL.into(),
                    input: json!({}),
                    thought_signature: None,
                }],
                ..Message::default()
            },
            id,
        );
        history.push(Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: CALL.into(),
                content: REPLY.into(),
                is_error: true,
                output_ref: None,
            }],
            ..Message::default()
        });
        let messages = if legacy {
            serde_json::from_value(serde_json::to_value(history.as_slice()).unwrap()).unwrap()
        } else {
            transcript::encode(history.active_items()).unwrap()
        };
        let request = TranscriptRequest {
            session_id: SessionId::from(stored.id.to_string()),
            task_id: TASK.into(),
            invocation_id: None,
            cursor: None,
            from: None,
        };
        let options = ReconcileRequest {
            have: vec![id.to_string(), CALL.into()],
            ..Default::default()
        };
        let page = child_transcript_page(
            &ToolRegistry::default(),
            messages,
            &request,
            &options,
            Path::new(STORED_CWD),
            &storage,
            stored.id,
        )
        .unwrap();
        assert_eq!(page.stable_ids, !legacy);
        assert_eq!(page.snapshot_id.is_some(), !legacy);
        assert!(page.saved.contains(&CALL.to_owned()));
        assert_eq!(page.settled, [CALL.to_owned()]);
        assert_eq!(page.saved.contains(&id.to_string()), !legacy);
        let updates = serde_json::to_value(page.updates).unwrap();
        let done = updates
            .as_array()
            .unwrap()
            .iter()
            .find(|update| update["sessionUpdate"] == "tool_call_update")
            .unwrap();
        let fields = &done["_meta"][translate::META_NAMESPACE];
        assert_eq!(fields["durationMs"], STORED_DURATION);
        assert_eq!(fields["outcome"], json!(ToolOutcome::Cancelled));
        assert_eq!(fields["provenance"], json!(Provenance::Adopted));
        assert_eq!(fields["revised"], true);
        assert!(fields["card"].is_object());
        assert!(fields["output"].is_object());
        let durations: Vec<_> = updates
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|update| {
                update["_meta"][translate::META_NAMESPACE][structured::TURN_TOTALS]
                    .get(META_DURATION_MS)?
                    .as_u64()
            })
            .collect();
        let kept = if legacy {
            Vec::new()
        } else {
            vec![STORED_TURN_DURATION]
        };
        assert_eq!(durations, kept);
    }

    fn decided(summary: &str, anchor: NoteAnchor) -> DecisionNote {
        DecisionNote::new(
            DecisionFeature::ShellEffect,
            FeatureMode::Enforce,
            NoteOutcome::Acted,
            summary,
            Vec::new(),
            anchor,
        )
    }

    /// A child's page carries the decisions made for that child on the
    /// updates that host them: a call's and its batch children's on the
    /// call's start, beside the batch's stored output, and a turn's on the
    /// last update before the item it was made at. Neither the main agent's
    /// nor another child's show, and a turn's made by the end of the
    /// messages before a page shows on the page before. Once a compaction
    /// archived what the transcript no longer holds, no turn's decision
    /// shows, made before the compaction or after, for where it was made is
    /// unknown.
    #[test_case(None, false, &[(TOOL_CALL, ON_THE_BATCH), (TOOL_CALL, ON_A_BATCH_CHILD), (TOOL_CALL_UPDATE, ON_THE_TURN)] ; "the_page_with_the_turn")]
    #[test_case(Some(REPLY_AT), false, &[] ; "the_page_after_it")]
    #[test_case(None, true, &[(TOOL_CALL, ON_THE_BATCH), (TOOL_CALL, ON_A_BATCH_CHILD)] ; "a_compacted_transcript")]
    fn child_pages_carry_the_childs_decisions_on_their_hosts(
        cursor: Option<usize>,
        compacted: bool,
        shown: &[(&str, &str)],
    ) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().into());
        let mut stored = StoredSession::new(STORED_MODEL, STORED_CWD);
        let entry = BatchToolEntry {
            tool: STORED_TOOL.into(),
            effect: ToolEffect::default(),
            summary: REPLY.into(),
            status: BatchToolStatus::Success,
            input: None,
            raw_input: None,
            output: None,
            annotation: None,
            model_suffix: None,
            refused: false,
            accounting: ToolAccounting::default(),
            provenance: None,
            revised: false,
        };
        stored.insert_tool_output(
            CALL.into(),
            ToolOutput::Batch {
                entries: vec![entry],
                text: REPLY.into(),
            },
        );
        stored.save(&storage).unwrap();
        let mut history = History::default();
        if compacted {
            history.push(Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: COMPACTION_SUMMARY.into(),
                }],
                is_compaction_summary: true,
                ..Message::default()
            });
        }
        let compaction_ended = history.active_items().len();
        history.push(Message::user(GUIDANCE.into()));
        history.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: CALL.into(),
                name: STORED_TOOL.into(),
                input: json!({}),
                thought_signature: None,
            }],
            ..Message::default()
        });
        history.push(Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: CALL.into(),
                content: REPLY.into(),
                is_error: false,
                output_ref: None,
            }],
            ..Message::default()
        });
        let before_reply = history.active_items().len();
        history.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: REPORT.into(),
            }],
            ..Message::default()
        });
        let made_for = |agent: Option<&str>, summary, anchor| {
            decided(summary, anchor).stored(DECIDED_AT_MS, agent.map(str::to_owned))
        };
        let mut rows = vec![
            made_for(Some(TASK), ON_THE_BATCH, NoteAnchor::Tool(CALL.into())),
            made_for(
                Some(TASK),
                ON_A_BATCH_CHILD,
                NoteAnchor::Tool(BATCH_CHILD.into()),
            ),
            made_for(Some(TASK), ON_THE_TURN, NoteAnchor::History(before_reply)),
            made_for(None, NOT_OURS, NoteAnchor::Tool(CALL.into())),
            made_for(Some(OTHER_TASK), NOT_OURS, NoteAnchor::Tool(CALL.into())),
        ];
        if compacted {
            rows.push(made_for(
                Some(TASK),
                BEFORE_THE_COMPACTION,
                NoteAnchor::History(compaction_ended),
            ));
        }
        SessionDatabase::open(&storage)
            .unwrap()
            .insert_engine_decisions(stored.id, &rows)
            .unwrap();
        let request = TranscriptRequest {
            session_id: SessionId::from(stored.id.to_string()),
            task_id: TASK.into(),
            invocation_id: None,
            cursor,
            from: None,
        };
        let options = ReconcileRequest::default();

        let page = child_transcript_page(
            &ToolRegistry::default(),
            transcript::encode(history.active_items()).unwrap(),
            &request,
            &options,
            Path::new(STORED_CWD),
            &storage,
            stored.id,
        )
        .unwrap();

        let updates = serde_json::to_value(page.updates).unwrap();
        let carried: Vec<(&str, &str)> = updates
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|update| {
                let kind = update["sessionUpdate"].as_str().unwrap();
                update["_meta"][translate::META_NAMESPACE][DECISIONS]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(move |decision| (kind, decision[SUMMARY].as_str().unwrap()))
            })
            .collect();
        assert_eq!(carried, shown);
        let batch_output = updates.as_array().unwrap().iter().any(|update| {
            update["sessionUpdate"] == TOOL_CALL_UPDATE
                && update["_meta"][translate::META_NAMESPACE]["output"].is_object()
        });
        assert_eq!(batch_output, cursor.is_none());
    }

    #[test_case(false; "read_from_end_matches_ids_outside_page")]
    #[test_case(true; "stale_snapshot_refused_before_cursor_validation")]
    fn child_pages_anchor_live_ids_against_the_whole_snapshot(stale: bool) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().into());
        let mut stored = StoredSession::new(STORED_MODEL, STORED_CWD);
        stored.save(&storage).unwrap();
        let mut history = History::default();
        let first = MessageId::generate();
        history.push_in(Message::user(GUIDANCE.into()), first);
        for _ in 0..TRANSCRIPT_PAGE_MESSAGES {
            history.push(Message::user(REPLY.into()));
        }
        let messages = transcript::encode(history.active_items()).unwrap();
        let snapshot = transcript::snapshot(&messages).unwrap();
        let request = TranscriptRequest {
            session_id: SessionId::from(FIXTURE_SESSION_ID),
            task_id: TASK.into(),
            invocation_id: None,
            cursor: stale.then_some(usize::MAX),
            from: (!stale).then_some(ReadFrom::End),
        };
        let options = ReconcileRequest {
            include_unread_guidance: false,
            snapshot_id: Some(if stale {
                GenerationId::generate()
            } else {
                snapshot
            }),
            have: vec![
                first.to_string(),
                format!("{first}{}0", translate::THOUGHT_ID_INFIX),
                CALL.into(),
            ],
        };
        let page = child_transcript_page(
            &ToolRegistry::default(),
            messages,
            &request,
            &options,
            Path::new(STORED_CWD),
            &storage,
            stored.id,
        )
        .unwrap();
        assert_eq!(page.snapshot_changed, stale);
        assert_eq!(page.snapshot_id, Some(snapshot));
        assert_eq!(page.saved, options.have[..options.have.len() - 1]);
        if stale {
            assert!(page.updates.is_empty());
        } else {
            assert_eq!(page.span.start, TRANSCRIPT_PAGE_MESSAGES);
            let update = serde_json::to_value(&page.updates[0]).unwrap();
            assert_eq!(
                update["_meta"][translate::META_NAMESPACE][translate::MESSAGE_INDEX],
                TRANSCRIPT_PAGE_MESSAGES
            );
            assert_ne!(update["messageId"], first.to_string());
        }
    }

    fn quoting_a_reminder(reminder: String) -> Message {
        Message::user(format!("{reminder}\n{PASTED_QUESTION}"))
    }

    /// The page `read` reads of `history`, its messages kept with their ids or, as a
    /// transcript saved before messages kept them, without.
    fn task_page(history: &History, read: &TranscriptRequest, ids: bool) -> Reconciled {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().into());
        let mut stored = StoredSession::new(STORED_MODEL, STORED_CWD);
        stored.save(&storage).unwrap();
        let mut messages = transcript::encode(history.active_items()).unwrap();
        if !ids {
            for message in &mut messages {
                message.caudra_identity = None;
            }
        }
        child_transcript_page(
            &ToolRegistry::default(),
            messages,
            read,
            &ReconcileRequest::default(),
            Path::new(STORED_CWD),
            &storage,
            stored.id,
        )
        .unwrap()
    }

    /// What a page's notices tell: each event id, event, and the message that told it.
    fn told(page: &Reconciled) -> Vec<(String, Value, usize)> {
        page.notices
            .iter()
            .map(|notice| {
                (
                    notice.event_id.clone(),
                    notice.event.clone(),
                    notice.message_index,
                )
            })
            .collect()
    }

    /// A restarted task keeps its resume reminder as an observation, and a task restarted
    /// before it did kept it as its prompt: a page shows neither as one, but holds it as the
    /// `injected` event its live run told, naming the message it is kept under. A transcript
    /// saved before messages kept ids names it by where it stands, which every read keeps. A
    /// prompt that quotes a reminder stays a prompt.
    #[test_case(Message::observation, true, false; "kept_as_an_observation")]
    #[test_case(Message::user, true, false; "kept_as_a_prompt")]
    #[test_case(Message::observation, false, false; "kept_without_an_id")]
    #[test_case(quoting_a_reminder, true, true; "a_prompt_quoting_one")]
    fn a_page_shows_no_resume_reminder_as_a_prompt(
        kept: fn(String) -> Message,
        ids: bool,
        prompt: bool,
    ) {
        let reminder = nudge(StopCause::Shutdown, true, &[], None).unwrap();
        let message = kept(reminder.clone());
        let text = message.first_text_content().unwrap().to_owned();
        let id = MessageId::generate();
        let mut history = History::new(vec![Message::user(GUIDANCE.into()), assistant(REPLY)]);
        let index = history.len();
        history.push_in(message, id);
        history.push(assistant(REPLY));

        let page = task_page(&history, &read(None, None), ids);

        let prompts: Vec<_> = page
            .updates
            .iter()
            .filter(|update| matches!(update, SessionUpdate::UserMessageChunk(_)))
            .filter_map(said)
            .collect();
        let (shown_prompts, shown_notices) = match (prompt, ids) {
            (true, _) => (vec![GUIDANCE, text.as_str()], Vec::new()),
            (false, true) => (
                vec![GUIDANCE],
                vec![(
                    format!("{HISTORY_EVENT}:{id}"),
                    json!({ "type": INJECTED, "text": reminder, "message_id": id }),
                    index,
                )],
            ),
            (false, false) => (
                vec![GUIDANCE],
                vec![(
                    format!("{HISTORY_EVENT}:{POSITION_MARK}{index}"),
                    json!({ "type": INJECTED, "text": reminder }),
                    index,
                )],
            ),
        };
        assert_eq!(prompts, shown_prompts, "{RESUME_AS_PROMPT}");
        assert_eq!(told(&page), shown_notices, "{RESUME_AS_PROMPT}");
    }

    /// A task restarted before its first reply, or a page whose messages are all the harness's,
    /// has no update to follow: the page still holds the notices its messages told.
    #[test_case(Vec::new(), None; "a_restart_before_any_reply")]
    #[test_case(vec![Message::user(GUIDANCE.into()), assistant(REPLY)], Some(2); "a_page_of_observations_alone")]
    fn a_page_with_no_update_holds_its_notices(before: Vec<Message>, cursor: Option<usize>) {
        let reminder = nudge(StopCause::Crash, true, &[], None).unwrap();
        let mut history = History::new(before);
        let index = history.len();
        history.push(Message::observation(reminder.clone()));
        history.push(Message::observation(PASTED_QUESTION.into()));

        let page = task_page(&history, &read(cursor, None), true);

        let texts: Vec<_> = told(&page)
            .into_iter()
            .map(|(_, event, at)| (event["text"].clone(), at))
            .collect();
        assert!(page.updates.is_empty(), "{NOTICES_HELD}");
        assert_eq!(
            texts,
            [
                (json!(reminder), index),
                (json!(PASTED_QUESTION), index + 1)
            ],
            "{NOTICES_HELD}"
        );
    }

    #[test_case(STORED_TOOL; "creation_does_not_supersede_a_later_live_terminal")]
    fn saved_call_membership_is_distinct_from_terminal_membership(tool: &str) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().into());
        let mut stored = StoredSession::new(STORED_MODEL, STORED_CWD);
        stored.save(&storage).unwrap();
        let id = MessageId::generate();
        let mut history = History::default();
        history.push_in(
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: CALL.into(),
                    name: tool.into(),
                    input: json!({}),
                    thought_signature: None,
                }],
                ..Message::default()
            },
            id,
        );
        let request = TranscriptRequest {
            session_id: SessionId::from(stored.id.to_string()),
            task_id: TASK.into(),
            invocation_id: None,
            cursor: None,
            from: None,
        };
        let options = ReconcileRequest {
            have: vec![CALL.into(), id.to_string()],
            ..Default::default()
        };
        let page = child_transcript_page(
            &ToolRegistry::default(),
            transcript::encode(history.active_items()).unwrap(),
            &request,
            &options,
            Path::new(STORED_CWD),
            &storage,
            stored.id,
        )
        .unwrap();
        assert_eq!(page.saved, options.have);
        assert!(page.settled.is_empty());
        let call = serde_json::to_value(&page.updates[0]).unwrap();
        assert_eq!(
            call["_meta"][translate::META_NAMESPACE][translate::MESSAGE_ID],
            id.to_string()
        );
    }

    #[test_case(false; "append_is_throttled")]
    #[test_case(true; "rewrite_is_immediate")]
    fn child_snapshot_rewrites_bypass_the_save_notice_interval(rewritten: bool) {
        let now = Instant::now();
        let old = GenerationId::generate();
        let next = if rewritten {
            GenerationId::generate()
        } else {
            old
        };
        let mut saves = HashMap::from([(
            INVOCATION.to_owned(),
            TranscriptSave {
                task_id: TASK.into(),
                saves: 1,
                messages: 1,
                ended: false,
            },
        )]);
        let mut notices = TranscriptSaves::new(SessionId::from(FIXTURE_SESSION_ID));
        assert_eq!(
            notices
                .observe_snapshots(&saves, HashMap::from([(INVOCATION.to_owned(), old)]), now)
                .0
                .len(),
            1
        );
        saves.get_mut(INVOCATION).unwrap().saves += 1;
        let (sent, _) =
            notices.observe_snapshots(&saves, HashMap::from([(INVOCATION.to_owned(), next)]), now);
        assert_eq!(sent.len(), usize::from(rewritten));
        if rewritten {
            assert_eq!(sent[0]["event"]["snapshotId"], next.to_string());
            assert_eq!(sent[0]["event"]["rewritten"], true);
        }
    }

    #[test_case(0; "dropped_predecessor")]
    #[test_case(1; "legacy_predecessor")]
    fn a_continuation_first_snapshot_is_not_a_rewrite(previous_messages: usize) {
        let now = Instant::now();
        let mut notices = TranscriptSaves::new(SessionId::from(FIXTURE_SESSION_ID));
        let mut saves = HashMap::from([(
            PARENT_INVOCATION.into(),
            TranscriptSave {
                task_id: TASK.into(),
                saves: 1,
                messages: previous_messages,
                ended: true,
            },
        )]);
        notices.observe_snapshots(&saves, HashMap::new(), now);
        saves.insert(
            INVOCATION.into(),
            TranscriptSave {
                task_id: TASK.into(),
                saves: 1,
                messages: 1,
                ended: false,
            },
        );
        let snapshot = GenerationId::generate();
        let (sent, _) =
            notices.observe_snapshots(&saves, HashMap::from([(INVOCATION.into(), snapshot)]), now);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0][EVENT_FIELD][INVOCATION_ID_FIELD], INVOCATION);
        assert_eq!(
            sent[0][EVENT_FIELD][SNAPSHOT_ID_FIELD],
            snapshot.to_string()
        );
        assert_eq!(sent[0][EVENT_FIELD][REWRITTEN_FIELD], false);
    }

    fn request(method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": PROMPT_ID, "method": method, "params": params})
    }

    #[test_case(false; "managed_task")]
    #[test_case(true; "live_subagent")]
    fn guidance_keeps_the_owner_receipt_and_wire_shape(live_subagent: bool) {
        let guided = Guided::new(
            TaskGuideReceipt {
                task_id: TASK.into(),
                state: if live_subagent {
                    TaskGuideState::LiveSubagent
                } else {
                    TaskGuideState::Managed(QUEUED.into())
                },
            },
            false,
        );

        assert_eq!(
            json!(guided),
            json!({
                "taskId": TASK,
                "state": if live_subagent { RUNNING } else { QUEUED },
                "guidance": QUEUED,
            })
        );
    }

    /// Guidance that continues a stopped task answers as guidance queued on
    /// a managed task does, whatever the owner hands back beside it.
    #[test]
    fn a_continuation_answers_as_queued_guidance() {
        let (_admission, outcome) = ContinuationOutcome::channel();
        let guided = Guided::new(
            TaskGuideReceipt {
                task_id: TASK.into(),
                state: TaskGuideState::Continuing {
                    call_id: CONTINUED_CALL.into(),
                    outcome,
                },
            },
            false,
        );

        assert_eq!(
            json!(guided),
            json!({"taskId": TASK, "state": QUEUED, "guidance": QUEUED})
        );
    }

    #[test_case(" \n ", GuideError::Empty.to_string() ; "an_empty_message")]
    #[test_case(&"x".repeat(MAX_GUIDANCE_BYTES + 1), GuideError::TooLarge.to_string() ; "an_oversized_message")]
    fn guidance_without_a_fitting_message_is_refused(message: &str, expected: String) {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();

        test.server.handle_message(request(
            TASK_GUIDE,
            json!({"sessionId": sid, "taskId": TASK, "message": message}),
        ));

        let refused = test.awaited_message();
        assert_eq!(
            refused["error"]["code"],
            json!(i32::from(ErrorCode::InvalidParams))
        );
        assert_eq!(refused["error"]["data"], expected);
    }

    /// A session that runs no tasks knows none of them by id.
    #[test_case(TASK_GUIDE, json!({"taskId": TASK, "message": GUIDANCE}) ; "guide")]
    #[test_case(TASK_TRANSCRIPT, json!({"taskId": TASK}) ; "transcript")]
    fn a_task_the_session_never_ran_is_unknown(method: &str, mut params: Value) {
        let mut test = TestServer::with_session();
        params["sessionId"] = json!(test.sid);

        test.server.handle_message(request(method, params));

        let refused = test.awaited_message();
        let message = refused["error"]["message"].as_str().unwrap();
        assert!(message.starts_with(UNKNOWN_TASK), "{refused}");
    }

    #[test]
    fn a_session_without_tasks_lists_none() {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();

        test.server
            .handle_message(request(TASK_LIST, json!({"sessionId": sid})));

        let listed = test.next_message();
        assert_eq!(listed["result"], json!({"tasks": []}));
    }

    fn assistant(text: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text { text: text.into() }],
            ..Default::default()
        }
    }

    fn said(update: &SessionUpdate) -> Option<String> {
        let value = serde_json::to_value(update).unwrap();
        value["content"]["text"].as_str().map(str::to_owned)
    }

    fn read(cursor: Option<usize>, from: Option<ReadFrom>) -> TranscriptRequest {
        TranscriptRequest {
            session_id: SessionId::from(FIXTURE_SESSION_ID),
            task_id: TASK.into(),
            invocation_id: None,
            cursor,
            from,
        }
    }

    /// What each page shows, from `first` on, every next one at the cursor
    /// `turn` names, until it names none.
    fn read_through(
        messages: &[Message],
        first: TranscriptRequest,
        turn: impl Fn(&PageSpan) -> Option<usize>,
    ) -> Vec<Vec<String>> {
        let registry = ToolRegistry::new();
        let storage = TempDir::new().unwrap();
        let storage = StateDir::from_path(storage.path().to_path_buf());
        let mut request = Some(first);
        let mut pages = Vec::new();
        while let Some(next) = request {
            let (updates, span) = transcript_page(
                &registry,
                messages.to_vec(),
                &next,
                Path::new("/"),
                &storage,
            )
            .unwrap();
            pages.push(updates.iter().filter_map(said).collect());
            request = turn(&span).map(|cursor| read(Some(cursor), None));
        }
        pages
    }

    fn numbered(count: usize) -> Vec<Message> {
        (0..count)
            .map(|index| assistant(&index.to_string()))
            .collect()
    }

    fn numbers(range: Range<usize>) -> Vec<String> {
        range.map(|index| index.to_string()).collect()
    }

    /// A long transcript reads in pages that each start where the last
    /// ended, together showing every message once.
    #[test]
    fn a_long_transcript_reads_in_pages() {
        let total = TRANSCRIPT_PAGE_MESSAGES + 3;

        let pages = read_through(&numbered(total), read(None, None), PageSpan::next_cursor);

        assert_eq!(
            pages,
            [
                numbers(0..TRANSCRIPT_PAGE_MESSAGES),
                numbers(TRANSCRIPT_PAGE_MESSAGES..total)
            ]
        );
    }

    /// Read back from its end, a transcript shows its newest page first,
    /// then each page before it, and every message once.
    #[test]
    fn a_long_transcript_reads_back_from_its_end() {
        let page = TRANSCRIPT_PAGE_MESSAGES;
        let total = 2 * page + 1;

        let pages = read_through(
            &numbered(total),
            read(None, Some(ReadFrom::End)),
            PageSpan::prev_cursor,
        );

        assert_eq!(
            pages,
            [
                numbers(2 * page..total),
                numbers(page..2 * page),
                numbers(0..page)
            ]
        );
    }

    #[test_case(0, None, None, (0, 0), None, None ; "an_empty_transcript_from_its_start")]
    #[test_case(0, None, Some(ReadFrom::End), (0, 0), None, None ; "an_empty_transcript_from_its_end")]
    #[test_case(TRANSCRIPT_PAGE_MESSAGES, None, Some(ReadFrom::End), (0, TRANSCRIPT_PAGE_MESSAGES), None, None ; "one_full_page_from_its_end")]
    #[test_case(TRANSCRIPT_PAGE_MESSAGES + 3, None, Some(ReadFrom::End), (TRANSCRIPT_PAGE_MESSAGES, TRANSCRIPT_PAGE_MESSAGES + 3), None, Some(0) ; "a_partial_last_page_from_its_end")]
    #[test_case(TRANSCRIPT_PAGE_MESSAGES + 3, Some(3), None, (3, TRANSCRIPT_PAGE_MESSAGES + 3), None, Some(0) ; "a_cursor_inside_the_first_page")]
    #[test_case(3 * TRANSCRIPT_PAGE_MESSAGES, Some(TRANSCRIPT_PAGE_MESSAGES), None, (TRANSCRIPT_PAGE_MESSAGES, 2 * TRANSCRIPT_PAGE_MESSAGES), Some(2 * TRANSCRIPT_PAGE_MESSAGES), Some(0) ; "a_middle_page")]
    #[test_case(TRANSCRIPT_PAGE_MESSAGES, Some(TRANSCRIPT_PAGE_MESSAGES), None, (TRANSCRIPT_PAGE_MESSAGES, TRANSCRIPT_PAGE_MESSAGES), None, Some(0) ; "a_cursor_at_the_end")]
    fn a_page_spans_its_messages_and_names_its_neighbours(
        total: usize,
        cursor: Option<usize>,
        from: Option<ReadFrom>,
        (start, end): (usize, usize),
        next: Option<usize>,
        prev: Option<usize>,
    ) {
        let span = PageSpan::of(&read(cursor, from), total).unwrap();

        assert_eq!(span, PageSpan { start, end, total });
        assert_eq!(span.next_cursor(), next);
        assert_eq!(span.prev_cursor(), prev);
    }

    #[test_case(Some(4), None, CURSOR_PAST_END ; "a_cursor_past_the_end")]
    #[test_case(Some(0), Some(ReadFrom::End), CURSOR_AND_END ; "a_cursor_and_the_end")]
    fn a_page_the_transcript_cannot_show_is_refused(
        cursor: Option<usize>,
        from: Option<ReadFrom>,
        refusal: &str,
    ) {
        let refused = PageSpan::of(&read(cursor, from), 3).unwrap_err();

        assert_eq!(refused.data, Some(json!(refusal)));
    }

    fn save(saves: u64, messages: usize) -> HashMap<String, TranscriptSave> {
        saved(saves, messages, false)
    }

    fn saved(saves: u64, messages: usize, ended: bool) -> HashMap<String, TranscriptSave> {
        HashMap::from([(
            INVOCATION.to_owned(),
            TranscriptSave {
                task_id: TASK.into(),
                saves,
                messages,
                ended,
            },
        )])
    }

    fn told_messages(notices: &[Value]) -> Vec<&Value> {
        notices
            .iter()
            .map(|notice| &notice["event"]["messages"])
            .collect()
    }

    /// A running task's first save is told at once, and a save already told
    /// never again. A newer one inside the interval waits for it to end,
    /// then is told as the latest save stands.
    #[test]
    fn transcript_saves_are_told_at_most_once_an_interval() {
        let mut saves = TranscriptSaves::new(SessionId::from(FIXTURE_SESSION_ID));
        let start = Instant::now();
        let due = start + TRANSCRIPT_SAVED_INTERVAL;

        let first = saves.observe(&save(1, 3), start);
        let again = saves.observe(&save(1, 3), start);
        let held = saves.observe(&save(2, 5), start);
        let still = saves.observe(&save(3, 7), due - TRANSCRIPT_SAVED_INTERVAL / 2);
        let released = saves.observe(&save(3, 7), due);
        let ended = saves.observe(&HashMap::new(), due);

        assert_eq!(told_messages(&first.0), [&json!(3)]);
        assert_eq!(first.1, None);
        assert_eq!((again.0.len(), again.1), (0, None));
        assert_eq!((held.0.len(), held.1), (0, Some(due)));
        assert_eq!((still.0.len(), still.1), (0, Some(due)));
        assert_eq!(told_messages(&released.0), [&json!(7)]);
        assert_eq!((ended.0.len(), ended.1), (0, None));
    }

    /// Each `(saves, messages, ended)` is observed inside the interval of the
    /// first, so only an end skips the wait, and only for a save not yet told.
    #[test_case(&[(1, 3, false), (2, 5, false), (2, 5, true)], &[&[3], &[], &[5]] ; "a_save_held_in_the_wait_is_told_when_its_invocation_ends")]
    #[test_case(&[(1, 3, false), (2, 6, true)], &[&[3], &[6]] ; "the_save_an_invocation_ends_with_is_told_at_once")]
    #[test_case(&[(1, 3, false), (1, 3, true)], &[&[3], &[]] ; "an_end_already_told_is_not_told_again")]
    fn an_ended_invocation_is_told_its_last_save_at_once(
        observed: &[(u64, usize, bool)],
        expected: &[&[u64]],
    ) {
        let mut saves = TranscriptSaves::new(SessionId::from(FIXTURE_SESSION_ID));
        let now = Instant::now();

        let told: Vec<Vec<u64>> = observed
            .iter()
            .map(|&(count, messages, ended)| {
                let (notices, _) = saves.observe(&saved(count, messages, ended), now);
                told_messages(&notices)
                    .into_iter()
                    .filter_map(Value::as_u64)
                    .collect()
            })
            .collect();

        assert_eq!(told, expected);
    }

    fn agent_card() -> TaskCard {
        TaskCard {
            kind: JobKind::Agent,
            owner: JobOwner::Child {
                invocation_id: PARENT_INVOCATION.into(),
            },
            shell: None,
            task_id: TASK.into(),
            invocation_id: INVOCATION.into(),
            call_id: CALL.into(),
            root_call_id: CALL.into(),
            label: LABEL.into(),
            state: RUNNING.into(),
            background: true,
            mode: MODE.into(),
            generation: 1,
            created_at: 1_700_000_000,
            updated_at: 1_700_000_060,
            result: None,
            output_ref: None,
            result_preview: None,
            result_truncated: false,
            reports: vec![REPORT.into()],
            reports_truncated: false,
            duration_ms: None,
        }
    }

    /// What the web client parses for each task method: what it sends and
    /// what it is answered.
    #[test]
    fn task_methods_speak_what_the_web_client_reads() {
        let session_id = SessionId::from(FIXTURE_SESSION_ID);
        web_fixture(
            "task-guide",
            &json!(Guide {
                session_id: session_id.clone(),
                task_id: TASK.into(),
                message: GUIDANCE.into(),
                interrupt: true,
            }),
        );
        web_fixture(
            "task-guide-result",
            &json!(Guided {
                task_id: TASK.into(),
                state: RUNNING.into(),
                guidance: Guidance::Replacing,
            }),
        );
        web_fixture(
            "task-list",
            &json!(SessionTasks {
                session_id: session_id.clone(),
            }),
        );
        web_fixture(
            "task-list-result",
            &json!(TaskList {
                tasks: vec![agent_card()],
            }),
        );
        web_fixture(
            "task-transcript",
            &json!(read(Some(TRANSCRIPT_PAGE_MESSAGES), None)),
        );
        let from_end = read(None, Some(ReadFrom::End));
        web_fixture("task-transcript-end", &json!(from_end));
        web_fixture(
            "task-transcript-invocation",
            &json!(TranscriptRequest {
                invocation_id: Some(INVOCATION.into()),
                ..read(None, Some(ReadFrom::End))
            }),
        );
        let registry = ToolRegistry::new();
        let storage = TempDir::new().unwrap();
        let (updates, span) = transcript_page(
            &registry,
            vec![Message::user(GUIDANCE.into()), assistant(REPLY)],
            &from_end,
            Path::new("/"),
            &StateDir::from_path(storage.path().to_path_buf()),
        )
        .unwrap();
        let mut page = json!(TranscriptPage {
            task_id: TASK.into(),
            invocation_id: INVOCATION.into(),
            updates,
            next_cursor: span.next_cursor(),
            prev_cursor: span.prev_cursor(),
            total: span.total,
        });
        for update in page["updates"].as_array_mut().unwrap() {
            update["messageId"] = json!(FIXTURE_MESSAGE_ID);
        }
        web_fixture("task-transcript-result", &page);
        let message_id: MessageId = FIXTURE_MESSAGE_ID.parse().unwrap();
        let reminder = nudge(StopCause::Crash, true, &[], None).unwrap();
        web_fixture(
            "task-transcript-child-result",
            &json!(ChildTranscriptPage {
                page: TranscriptPage {
                    task_id: TASK.into(),
                    invocation_id: INVOCATION.into(),
                    updates: Vec::new(),
                    next_cursor: None,
                    prev_cursor: None,
                    total: 1,
                },
                snapshot_id: None,
                snapshot_changed: false,
                stable_ids: true,
                start: 0,
                end: 1,
                saved: Vec::new(),
                settled: Vec::new(),
                finished: false,
                dropped: false,
                unread_guidance: false,
                notices: vec![PageNotice {
                    event_id: format!("{HISTORY_EVENT}:{message_id}"),
                    event: structured::event(&AgentEvent::Injected {
                        text: reminder,
                        message_id: Some(message_id),
                        task_event: None,
                        peer_event: None,
                        hook_event: None,
                        autopilot_event: None,
                    })
                    .unwrap(),
                    message_index: 0,
                }],
            }),
        );
        let (saved, _) = TranscriptSaves::new(session_id).observe(&save(1, 2), Instant::now());
        web_fixture("task-transcript-saved", &saved[0]);
    }
}
