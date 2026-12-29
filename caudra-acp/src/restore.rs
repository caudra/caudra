use std::cell::Cell;
use std::collections::HashMap;
use std::io::{self, Write};
use std::mem;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_client_protocol_schema::v1::{Error as AcpError, SessionInfoUpdate, SessionUpdate};
use caudra_agent::agent::estimate_message_tokens;
use caudra_agent::headless::{HandedSession, HistoryWalk, OpenedSession, walk_history};
use caudra_agent::notice::NoticeLogs;
use caudra_agent::tools::native::batch::{child_calls, child_parent};
use caudra_agent::tools::native::plan::PlanTarget;
use caudra_agent::tools::native::todo_write;
use caudra_agent::tools::{BATCH_TOOL_NAME, ToolRegistry};
use caudra_agent::types::TodoItem;
use caudra_agent::{
    AgentMode, History, StoredSession, ToolOutput, open_stored_session_shown, stored_todos,
};
use caudra_config::ModelPolicy;
use caudra_providers::model::Model;
use caudra_providers::provider::available_default;
use caudra_providers::{
    ContentBlock, HistoryItem, HistoryItemKind, Message, Role, TokenUsage, settle_session,
};
use caudra_storage::commission_spans::{self, CommissionSpan};
use caudra_storage::engine_decisions::{StoredDecisionAnchor, StoredEngineDecision};
use caudra_storage::id::{CommissionId, MessageId, SessionId};
use caudra_storage::media::MediaStore;
use caudra_storage::permission_state::PermissionRuleRecord;
use caudra_storage::sessions::{
    PermissionMode, SessionDatabase, SessionError, ShownOutputs, StoredMode, StoredPlanTarget,
    StoredTokenUsage,
};
use caudra_storage::thinking::StoredThinking;
use caudra_storage::tool_calls::ToolCallRecord;
use caudra_storage::turn_totals::TurnTotals;
use caudra_storage::{StateDir, StorageError, paths};
use serde::Serialize;
use serde_json::{Value, json};
use tracing::{debug, warn};

use crate::errors::{internal, json_str};
use crate::listing::rfc3339;
use crate::notices::replayed_notices;
use crate::transcript::{ReplayExtent, Showing, Transcript, TranscriptSpan};
use crate::translate::Media;
use crate::turn::META_DURATION_MS;
use crate::{structured, translate};

#[derive(Debug)]
pub(crate) struct Restored {
    pub(crate) outputs: HashMap<String, Arc<ToolOutput>>,
    /// How each stored call went, for the calls stored since that was kept.
    pub(crate) records: HashMap<String, ToolCallRecord>,
    /// What each user turn spent, by its prompt, for the turns that made a
    /// request since that was kept.
    pub(crate) turn_totals: HashMap<MessageId, TurnTotals>,
    /// What the decision engine decided for the main agent, oldest first.
    pub(crate) decisions: Vec<StoredEngineDecision>,
    /// The logs whose rows draw the session's notices.
    pub(crate) notices: NoticeLogs,
    /// Where the session worked on commissions, oldest first.
    pub(crate) spans: Vec<CommissionSpan>,
    /// The transcript items a compaction left out of `history`, which a
    /// decision's and a notice's place in the transcript counts.
    pub(crate) archived: usize,
    pub(crate) history: Vec<HistoryItem>,
    /// The todo list the transcript last committed, read across its
    /// compaction seams. `None` where it never wrote one.
    pub(crate) todos: Option<Vec<TodoItem>>,
    /// Only set when the session recorded an absolute cwd.
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) usage: TokenUsage,
    pub(crate) by_model: HashMap<String, StoredTokenUsage>,
    pub(crate) model: String,
    pub(crate) structured_permission_rules: Vec<PermissionRuleRecord>,
    pub(crate) permission_mode: Option<PermissionMode>,
    pub(crate) system_prompt_profile: Option<String>,
    pub(crate) write_version: Option<i64>,
    pub(crate) mode: Option<StoredMode>,
    /// The mode the session's last run executed in.
    pub(crate) execution_mode: Option<StoredMode>,
    pub(crate) plan_target: Option<StoredPlanTarget>,
    pub(crate) plan_path: Option<String>,
    pub(crate) thinking: Option<StoredThinking>,
    pub(crate) fast: bool,
    pub(crate) title: String,
    /// Unix seconds.
    pub(crate) updated_at: u64,
}

/// What storage keeps beside a conversation, which its replay shows with it.
pub(crate) struct Kept<'a> {
    pub(crate) outputs: &'a HashMap<String, Arc<ToolOutput>>,
    pub(crate) records: &'a HashMap<String, ToolCallRecord>,
    pub(crate) turn_totals: &'a HashMap<MessageId, TurnTotals>,
    pub(crate) decisions: &'a [StoredEngineDecision],
    pub(crate) notices: &'a NoticeLogs,
    pub(crate) spans: &'a [CommissionSpan],
    pub(crate) archived: usize,
}

impl Restored {
    pub(crate) fn kept(&self) -> Kept<'_> {
        Kept {
            outputs: &self.outputs,
            records: &self.records,
            turn_totals: &self.turn_totals,
            decisions: &self.decisions,
            notices: &self.notices,
            spans: &self.spans,
            archived: self.archived,
        }
    }

    /// The stored name the client is told once the session is open, unless
    /// the session was never named.
    pub(crate) fn info(&self) -> Option<SessionInfoUpdate> {
        let title = self.title.trim();
        (!title.is_empty())
            .then(|| translate::session_info(title.to_owned(), rfc3339(self.updated_at)))
    }

    /// The bytes the conversation takes as stored, about as many as its
    /// replay takes.
    pub(crate) fn history_bytes(&self) -> Result<usize, AcpError> {
        json_bytes(&self.history)
    }
}

/// The bytes `value` takes as JSON, counted without writing it out.
pub(crate) fn json_bytes(value: &impl Serialize) -> Result<usize, AcpError> {
    let mut counted = ByteCount(0);
    serde_json::to_writer(&mut counted, value).map_err(|e| internal(&e))?;
    Ok(counted.0)
}

struct ByteCount(usize);

impl Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// What the stored conversation of `session_id` holds, unless storage
/// cannot say at once without loading the conversation: it waits on no
/// lock and no writer.
pub(crate) fn stored_bytes(storage: &StateDir, session_id: SessionId) -> Option<usize> {
    SessionDatabase::open_read_only_nonblocking(storage)
        .and_then(|database| database.logical_bytes(session_id))
        .inspect_err(|error| debug!(%session_id, %error, "stored conversation size not read"))
        .ok()
}

fn stored_not_found(session_id: SessionId, error: &SessionError) -> AcpError {
    AcpError::resource_not_found(Some(format!("session/{session_id}"))).data(json_str(error))
}

/// A stored session opened for its agent to start from.
pub(crate) struct StartRead {
    pub(crate) restored: Restored,
    /// The items of the transcript a load whose client pages it replays the tail of.
    pub(crate) transcript: Option<Vec<HistoryItem>>,
    /// The read the agent starts from, none where the session could only be read to show.
    pub(crate) handed: Option<HandedSession>,
}

/// Opens a stored session as the user opening it, which records the activity retention keys
/// on, reading it once for both its replay and its agent where it can, and with the transcript
/// where `paged`.
pub(crate) fn open_for_start(
    storage: &StateDir,
    session_id: SessionId,
    paged: bool,
) -> Result<StartRead, AcpError> {
    match OpenedSession::read(session_id, storage, shown_calls) {
        Ok((opened, shown)) => {
            let (session, walked) = (opened.session(), opened.walked());
            let (decisions, notices) = stored_logs(storage, session_id);
            let spans = stored_spans(storage, session_id);
            Ok(StartRead {
                restored: restored_showing(session, walked, shown, decisions, notices, spans)?,
                transcript: paged.then(|| transcript_items(session, walked)),
                handed: Some(HandedSession::Read(Box::new(opened))),
            })
        }
        Err(error) => {
            debug!(%session_id, %error, "session not read for its agent; reading it to show");
            let (restored, session, walked) = opened(storage, session_id)?;
            Ok(StartRead {
                restored,
                transcript: paged.then(|| transcript_items(&session, &walked)),
                handed: None,
            })
        }
    }
}

/// The items of the transcript `walked` found over the history of `session`, none where its
/// history could not be walked.
fn transcript_items(session: &StoredSession, walked: &HistoryWalk) -> Vec<HistoryItem> {
    walked.as_ref().map_or_else(
        |_| Vec::new(),
        |path| {
            path.items(session.messages())
                .into_iter()
                .cloned()
                .collect()
        },
    )
}

#[cfg(test)]
pub(crate) fn load_history_from(
    storage: &StateDir,
    session_id: SessionId,
) -> Result<Restored, AcpError> {
    open_for_start(storage, session_id, false).map(|read| read.restored)
}

fn opened(
    storage: &StateDir,
    session_id: SessionId,
) -> Result<(Restored, StoredSession, HistoryWalk), AcpError> {
    let walk = Walk::default();
    let session = open_stored_session_shown(session_id, storage, walk.shown_by(shown_calls))
        .map_err(|error| stored_not_found(session_id, &error))?;
    let walked = walk.of(&session);
    let (decisions, notices) = stored_logs(storage, session_id);
    let restored = restored(
        &session,
        &walked,
        decisions,
        notices,
        stored_spans(storage, session_id),
    )?;
    Ok((restored, session, walked))
}

/// The main agent's decisions storage keeps for `session_id`, and the logs
/// its notices are drawn from.
pub(crate) fn stored_logs(
    storage: &StateDir,
    session_id: SessionId,
) -> (Vec<StoredEngineDecision>, NoticeLogs) {
    match SessionDatabase::open_read_only(storage) {
        Ok(database) => (
            agent_decisions(database.load_engine_decisions(session_id), session_id, None),
            NoticeLogs::read(&database, session_id),
        ),
        Err(error) => (
            agent_decisions(Err(error), session_id, None),
            NoticeLogs::default(),
        ),
    }
}

/// The commission markers storage keeps for `session_id`.
pub(crate) fn stored_spans(storage: &StateDir, session_id: SessionId) -> Vec<CommissionSpan> {
    let stored = SessionDatabase::open_read_only(storage)
        .and_then(|database| database.load_commission_spans(session_id));
    readable_spans(stored, session_id)
}

/// The markers, or none when they cannot be read: they are for display
/// alone, so a restore goes on without them.
pub(crate) fn readable_spans(stored: StoredSpans, session_id: SessionId) -> Vec<CommissionSpan> {
    stored.unwrap_or_else(|error| {
        warn!(%error, %session_id, "commission markers unreadable; restoring without them");
        Vec::new()
    })
}

/// Reads a stored session on a read-only connection, recording nothing, so
/// a read never writes to a session another process holds. Only a session
/// or store that is not there is not found; a store that cannot be read is
/// an internal error.
pub(crate) fn read_history_from(
    storage: &StateDir,
    session_id: SessionId,
) -> Result<Restored, AcpError> {
    let walk = Walk::default();
    let read = read_stored(storage, session_id, walk.shown_by(shown_calls))
        .map_err(|error| unread(session_id, &error))?;
    restored(
        &read.session,
        &walk.of(&read.session),
        agent_decisions(read.decisions, session_id, None),
        read.notices,
        readable_spans(read.spans, session_id),
    )
}

/// Only a session or store that is not there is not found; a store that cannot
/// be read is an internal error.
pub(crate) fn unread(session_id: SessionId, error: &SessionError) -> AcpError {
    match error {
        SessionError::Storage(StorageError::NotFound(_)) => stored_not_found(session_id, error),
        error => internal(error),
    }
}

/// A stored session read on a read-only connection, with the outputs of the
/// calls `shown` names, and the decisions, notice logs and commission markers
/// kept beside it, which a restore goes on without when they cannot be read.
pub(crate) struct StoredRead {
    pub(crate) session: StoredSession,
    pub(crate) decisions: StoredDecisions,
    pub(crate) notices: NoticeLogs,
    pub(crate) spans: StoredSpans,
}

pub(crate) fn read_stored(
    storage: &StateDir,
    session_id: SessionId,
    shown: impl FnOnce(&StoredSession) -> Vec<String>,
) -> Result<StoredRead, SessionError> {
    let database = SessionDatabase::open_read_only(storage)?;
    let session = database.load_shown(session_id, shown)?;
    Ok(StoredRead {
        session,
        decisions: database.load_engine_decisions(session_id),
        notices: NoticeLogs::read(&database, session_id),
        spans: database.load_commission_spans(session_id),
    })
}

/// Walks the history of `session` from the head it selects.
pub(crate) fn walked(session: &StoredSession) -> HistoryWalk {
    walk_history(session)
        .inspect_err(|error| warn!(%error, session = %session.id, "history not walked"))
}

/// The walk a read of a stored session made of its history, for what reads the session after.
#[derive(Default)]
pub(crate) struct Walk(Cell<Option<HistoryWalk>>);

impl Walk {
    /// What a read shows of the session it reads: the calls `calls` names of it, given the walk
    /// of its history. A read that retries keeps the walk of the session it answers, which it
    /// walks last.
    pub(crate) fn shown_by<'a>(
        &'a self,
        calls: impl Fn(&StoredSession, &HistoryWalk) -> Vec<String> + 'a,
    ) -> impl Fn(&StoredSession) -> Vec<String> + 'a {
        move |session| {
            let walked = walked(session);
            let shown = calls(session, &walked);
            self.0.set(Some(walked));
            shown
        }
    }

    /// The walk of `session`, the session read, walked again only where its read made none.
    pub(crate) fn of(self, session: &StoredSession) -> HistoryWalk {
        self.0.into_inner().unwrap_or_else(|| walked(session))
    }
}

/// The calls whose outputs a restore shows: each call of the active history,
/// and each stored one that may have set the todo list.
fn shown_calls(session: &StoredSession, walked: &HistoryWalk) -> Vec<String> {
    let active = walked
        .as_ref()
        .ok()
        .and_then(|path| path.active(session.messages()).ok())
        .map(|history| calls_in(history, false))
        .unwrap_or_default();
    with_todo_calls(active, session)
}

/// `shown` and each stored call that may have set the todo list, once each.
fn with_todo_calls(mut shown: Vec<String>, session: &StoredSession) -> Vec<String> {
    shown.extend(calls_in(session.messages(), true));
    shown.sort_unstable();
    shown.dedup();
    shown
}

fn calls_in<'a>(items: impl IntoIterator<Item = &'a HistoryItem>, todo_only: bool) -> Vec<String> {
    items
        .into_iter()
        .filter_map(|item| match &item.kind {
            HistoryItemKind::ToolCall {
                call_id,
                name,
                input,
                ..
            } if !todo_only || sets_todos(name, input) => Some(call_id.clone()),
            _ => None,
        })
        .collect()
}

fn sets_todos(name: &str, input: &Value) -> bool {
    todo_write::is_stored_name(name)
        || name == BATCH_TOOL_NAME
            && child_calls(input)
                .iter()
                .any(|(tool, _)| todo_write::is_stored_name(tool))
}

type StoredDecisions = Result<Vec<StoredEngineDecision>, SessionError>;
type StoredSpans = Result<Vec<CommissionSpan>, SessionError>;

/// The decisions made for `agent`, the subagent of that task id or `None`
/// for the main agent, or none when they cannot be read: they are for
/// display alone, so a restore goes on without them.
pub(crate) fn agent_decisions(
    stored: StoredDecisions,
    session_id: SessionId,
    agent: Option<&str>,
) -> Vec<StoredEngineDecision> {
    stored
        .map(|rows| {
            rows.into_iter()
                .filter(|row| row.agent.as_deref() == agent)
                .collect()
        })
        .unwrap_or_else(|error| {
            warn!(%error, %session_id, agent, "decision rows unreadable; restoring without them");
            Vec::new()
        })
}

/// What `session` holds as it would be restored, read from the walk of its history `walked`.
/// Legacy relative recordings fall back to the caller's cwd when replayed.
pub(crate) fn restored(
    session: &StoredSession,
    walked: &HistoryWalk,
    decisions: Vec<StoredEngineDecision>,
    notices: NoticeLogs,
    spans: Vec<CommissionSpan>,
) -> Result<Restored, AcpError> {
    restored_showing(session, walked, held(session), decisions, notices, spans)
}

/// The outputs and records `session` holds.
fn held(session: &StoredSession) -> ShownOutputs<ToolOutput> {
    ShownOutputs {
        outputs: session.tool_outputs().clone(),
        records: session.tool_records().clone(),
    }
}

/// [`restored`] showing the calls whose outputs and records `shown` holds, in place of those
/// `session` holds.
fn restored_showing(
    session: &StoredSession,
    walked: &HistoryWalk,
    shown: ShownOutputs<ToolOutput>,
    decisions: Vec<StoredEngineDecision>,
    notices: NoticeLogs,
    spans: Vec<CommissionSpan>,
) -> Result<Restored, AcpError> {
    let (mut restored, active) =
        restored_beside(session, walked, shown, decisions, notices, spans)?;
    restored.history = active.into_iter().cloned().collect();
    Ok(restored)
}

/// [`restored_showing`] without the active history, which it answers beside, borrowed from
/// `session`, for a replay that keeps none of it.
fn restored_beside<'a>(
    session: &'a StoredSession,
    walked: &HistoryWalk,
    shown: ShownOutputs<ToolOutput>,
    decisions: Vec<StoredEngineDecision>,
    notices: NoticeLogs,
    spans: Vec<CommissionSpan>,
) -> Result<(Restored, Vec<&'a HistoryItem>), AcpError> {
    let recorded = Path::new(&session.cwd)
        .is_absolute()
        .then(|| PathBuf::from(&session.cwd));
    let path = walked.as_ref().map_err(internal)?;
    let active = path.active(session.messages()).map_err(|e| internal(&e))?;
    let todos = stored_todos(path.items(session.messages()).into_iter(), |call_id| {
        shown.outputs.get(call_id).map(Arc::as_ref)
    });
    let archived = if !notices.is_empty()
        || decisions
            .iter()
            .any(|row| matches!(row.anchor, StoredDecisionAnchor::History(_)))
    {
        path.archived()
    } else {
        0
    };
    let restored = Restored {
        todos,
        outputs: shown.outputs,
        records: shown.records,
        turn_totals: session.turn_totals().clone(),
        decisions,
        notices,
        spans,
        archived,
        cwd: recorded,
        usage: session.token_usage,
        by_model: session.usage_by_model().clone(),
        model: session.model.clone(),
        structured_permission_rules: session.meta.structured_permission_rules.clone(),
        permission_mode: session.meta.permission_mode.clone(),
        system_prompt_profile: session.meta.system_prompt_profile.clone(),
        write_version: session.persisted_write_version(),
        mode: session.meta.mode,
        execution_mode: session.meta.execution_mode,
        plan_target: session.meta.plan_target.clone(),
        plan_path: session.meta.plan_path.clone(),
        thinking: session.meta.thinking.clone(),
        fast: session.meta.fast,
        title: session.title.clone(),
        updated_at: session.updated_at,
        history: Vec::new(),
    };
    Ok((restored, active))
}

/// What shows a stored conversation to the client that just opened it.
/// Relative paths resolve against `cwd`.
pub(crate) fn replay(
    registry: &ToolRegistry,
    history: &History,
    cwd: &Path,
    storage: &StateDir,
    kept: &Kept<'_>,
    media: Media,
) -> Vec<SessionUpdate> {
    replay_span(
        registry,
        history,
        cwd,
        storage,
        kept,
        media,
        0..history.len(),
    )
    .0
}

/// What [`replay`] shows of the messages `shown`, with what storage keeps beside
/// them, and how many of its updates are shown once each message up to the end of
/// `shown` is.
pub(crate) fn replay_span(
    registry: &ToolRegistry,
    history: &History,
    cwd: &Path,
    storage: &StateDir,
    kept: &Kept<'_>,
    media: Media,
    shown: Range<usize>,
) -> (Vec<SessionUpdate>, Vec<usize>) {
    let (mut updates, ends) = translate::replay_history_ends(
        registry,
        history,
        cwd,
        paths::home().as_deref(),
        Some(&MediaStore::new(storage)),
        media,
        shown.clone(),
    );
    carry_decisions(
        &mut updates,
        &ends,
        history,
        kept.decisions,
        Some(kept.archived),
        shown.start,
    );
    carry_notices(&mut updates, &ends, history, kept, shown.start);
    carry_commissions(&mut updates, &ends, history, kept.spans);
    structured::replay(
        &mut updates,
        kept.outputs,
        kept.records,
        history,
        registry,
        &structured::policy(cwd),
    );
    let messages = history.as_slice();
    let closes = messages.get(shown.end).is_none_or(shows_prompt);
    carry_turn_totals(
        &mut updates,
        kept.turn_totals,
        open_turn(history, shown.start),
        closes,
    );
    (updates, ends)
}

/// The prompt whose turn the messages from `from` on continue: the last message
/// before them that shows what the user said.
fn open_turn(history: &History, from: usize) -> Option<String> {
    let before = history
        .as_slice()
        .get(..from)
        .filter(|before| !before.is_empty())?;
    let spans = translate::message_spans(history)?;
    before
        .iter()
        .zip(&spans)
        .rev()
        .find(|(message, _)| shows_prompt(message))
        .map(|(_, (id, _))| id.to_string())
}

/// Whether a replay shows `message` as the user's, which starts a turn.
fn shows_prompt(message: &Message) -> bool {
    message.role == Role::User
        && !message.is_observation()
        && (message.user_text().is_some()
            || !message.documents.is_empty()
            || message
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Image { .. })))
}

/// Puts each stored decision on the update it follows: a call's on the
/// update that starts the call, a batch child's on its batch's, and a turn's
/// on the last update shown of the messages before the transcript item it
/// was made at, or on the first update when none is. One whose call or turn
/// the replay does not show, or whose feature this build cannot name, is left
/// out. `ends` counts the updates shown once each message is, from message
/// `from` on up to the last message it counts, and `archived` the transcript
/// items before `history`.
/// Where that is unknown, as once a compaction archived what a subagent's
/// transcript no longer holds, no turn's decision can be placed, so none is.
/// A turn's decision made by the end of the messages before `from` is shown
/// with them, not here.
pub(crate) fn carry_decisions(
    updates: &mut [SessionUpdate],
    ends: &[usize],
    history: &History,
    decisions: &[StoredEngineDecision],
    archived: Option<usize>,
    from: usize,
) {
    if decisions.is_empty() {
        return;
    }
    let mut calls = HashMap::new();
    for (at, update) in updates.iter().enumerate() {
        if let SessionUpdate::ToolCall(call) = update {
            calls.entry(call.tool_call_id.to_string()).or_insert(at);
        }
    }
    let item_ends = item_ends(history).map(|mut item_ends| {
        item_ends.truncate(ends.len());
        item_ends
    });
    for row in decisions {
        let Some(event) = structured::stored_decision(row) else {
            continue;
        };
        let shown = match &row.anchor {
            StoredDecisionAnchor::Tool(id) => call_update(&calls, id).map(|at| at + 1),
            StoredDecisionAnchor::History(len) => item_ends
                .as_ref()
                .zip(archived.and_then(|archived| len.checked_sub(archived)))
                .filter(|(item_ends, items)| {
                    item_ends.last().is_some_and(|all| items <= all)
                        && from
                            .checked_sub(1)
                            .and_then(|last| item_ends.get(last))
                            .is_none_or(|before| items > before)
                })
                .map(|(item_ends, items)| shown_after(item_ends, ends, items)),
        };
        let Some(shown) = shown else {
            continue;
        };
        let (before, after) = updates.split_at_mut(shown);
        let carried = before
            .iter_mut()
            .rev()
            .chain(after)
            .any(|update| structured::carry_decision(update, event.clone()));
        debug_assert!(
            carried,
            "a replay with a decision's place has an update to carry it"
        );
    }
}

/// Names on each replayed update the commission its message belongs to: the
/// one whose stretch its first item falls in, or the one a peer's message
/// requests or reports on. `ends` counts the updates shown once each message is.
fn carry_commissions(
    updates: &mut [SessionUpdate],
    ends: &[usize],
    history: &History,
    spans: &[CommissionSpan],
) {
    let firsts: Vec<_> = history
        .active_items()
        .chunk_by(|a, b| a.group_id == b.group_id)
        .map(|group| group[0].id)
        .collect();
    if firsts.len() != history.len() {
        return;
    }
    let mut stretches: Vec<(CommissionId, Vec<_>)> = Vec::new();
    for span in spans {
        if !stretches.iter().any(|(id, _)| *id == span.commission) {
            stretches.push((
                span.commission,
                commission_spans::stretches(spans, span.commission),
            ));
        }
    }
    let mut start = 0;
    for ((message, first), end) in history.as_slice().iter().zip(firsts).zip(ends) {
        let commission = stretches
            .iter()
            .find(|(_, stretches)| commission_spans::within(stretches, first))
            .map(|(id, _)| id.to_string())
            .or_else(|| Some(message.peer_event.as_ref()?.commission.as_ref()?.id.clone()));
        if let Some(commission) = commission {
            for update in &mut updates[start..*end] {
                structured::extend(update, json!({ translate::META_COMMISSION: commission }));
            }
        }
        start = *end;
    }
}

/// Where the update that starts `call_id` stands, a batch child's being its
/// batch's.
fn call_update(calls: &HashMap<String, usize>, mut call_id: &str) -> Option<usize> {
    loop {
        if let Some(at) = calls.get(call_id) {
            return Some(*at);
        }
        call_id = child_parent(call_id)?;
    }
}

/// How many transcript items `history` holds once each of its messages is,
/// unless its items do not line up with its messages.
fn item_ends(history: &History) -> Option<Vec<usize>> {
    translate::message_spans(history).map(|spans| {
        spans
            .iter()
            .scan(0, |items, (_, len)| {
                *items += len;
                Some(*items)
            })
            .collect()
    })
}

/// How many updates are shown once every message within the first `items`
/// transcript items is.
fn shown_after(item_ends: &[usize], ends: &[usize], items: usize) -> usize {
    let messages = item_ends.partition_point(|end| *end <= items);
    messages.checked_sub(1).map_or(0, |last| ends[last])
}

/// Puts each notice the replay tells on the last update shown of the messages
/// before it, or on the first update when none is: what the harness wrote
/// into the conversation after its item, and a logged row at the item its log
/// counted. A replay with no update to carry one tells none. `ends` counts the
/// updates shown once each message is, from message `from` on up to the last
/// message it counts, and the notices among those messages alone are told.
fn carry_notices(
    updates: &mut [SessionUpdate],
    ends: &[usize],
    history: &History,
    kept: &Kept<'_>,
    from: usize,
) {
    let Some(mut item_ends) = item_ends(history) else {
        return;
    };
    item_ends.truncate(ends.len());
    let earlier = from
        .checked_sub(1)
        .and_then(|last| item_ends.get(last).copied());
    let through = item_ends.last().copied().unwrap_or(0);
    for notice in replayed_notices(history.active_items(), kept.notices, kept.archived)
        .into_iter()
        .filter(|notice| {
            notice.position <= through && earlier.is_none_or(|earlier| notice.position > earlier)
        })
    {
        let (before, after) = updates.split_at_mut(shown_after(&item_ends, ends, notice.position));
        before
            .iter_mut()
            .rev()
            .chain(after)
            .any(|update| structured::carry_notice(update, &notice));
    }
}

/// Puts on the last update of each replayed user turn the totals storage
/// kept of it. A turn stored before totals were kept, or one that made no
/// request, states none. The updates before the first prompt they show belong
/// to the turn of prompt `open`, and the last turn they show ends with them
/// only where they `close` it.
pub(crate) fn carry_turn_totals(
    updates: &mut [SessionUpdate],
    kept: &HashMap<MessageId, TurnTotals>,
    open: Option<String>,
    close: bool,
) {
    if kept.is_empty() {
        return;
    }
    let kept: HashMap<_, _> = kept
        .iter()
        .map(|(prompt, totals)| (prompt.to_string(), totals))
        .collect();
    let mut turns: Vec<(usize, String)> = open.map(|prompt| (0, prompt)).into_iter().collect();
    for (at, update) in updates.iter().enumerate() {
        if let SessionUpdate::UserMessageChunk(chunk) = update
            && let Some(id) = &chunk.message_id
        {
            let id = id.to_string();
            if turns.last().is_none_or(|(_, last)| *last != id) {
                turns.push((at, id));
            }
        }
    }
    let ends: Vec<_> = turns
        .iter()
        .skip(1)
        .map(|(at, _)| *at)
        .chain([updates.len()])
        .collect();
    let closed = turns.len().saturating_sub(usize::from(!close));
    for ((start, prompt), end) in turns
        .iter()
        .zip(ends)
        .take(closed)
        .filter(|((start, _), end)| start < end)
    {
        let Some(totals) = kept.get(prompt) else {
            continue;
        };
        let event = turn_totals(prompt, totals);
        let carried = updates[*start..end]
            .iter_mut()
            .rev()
            .any(|update| structured::carry_turn_totals(update, &event));
        debug_assert!(
            carried,
            "a replayed turn has an update that carries its totals"
        );
    }
}

/// The `turnTotals` event of the turn whose prompt is `message_id`, as
/// storage kept it.
fn turn_totals(message_id: &str, totals: &TurnTotals) -> Value {
    let usage = TokenUsage {
        input: totals.input_tokens,
        output: totals.output_tokens,
        cache_creation: totals.cache_creation_input_tokens,
        cache_read: totals.cache_read_input_tokens,
        reasoning: 0,
    };
    json!({
        "type": structured::TURN_TOTALS,
        "messageId": message_id,
        "usage": usage,
        "costUsd": totals.cost_usd,
        "model": totals.model,
        "provider": totals.provider,
        META_DURATION_MS: totals.duration_ms,
    })
}

/// Replays a session this process already runs, from what it has stored so far. A tab's
/// session stores nothing while it is empty, so for a tab nothing stored replays as nothing.
#[cfg(test)]
pub(crate) fn replay_stored(
    registry: &ToolRegistry,
    storage: &StateDir,
    session: SessionId,
    request_cwd: &Path,
    tab: bool,
) -> Result<Vec<SessionUpdate>, AcpError> {
    read_replay(storage, session, tab, ReplayExtent::Active)?
        .replay(registry, storage, request_cwd, Media::Inline)
        .map(|translated| translated.updates)
}

/// What storage holds of a session this process already runs, read and not yet
/// translated, so a read that must not race a save is no longer than the read.
pub(crate) struct StoredReplay {
    session: SessionId,
    /// What storage holds, with the walk of its history, none for a tab that stored nothing.
    read: Option<(StoredRead, HistoryWalk)>,
    extent: ReplayExtent,
}

/// A replay's translation, with what it was made of.
pub(crate) struct TranslatedReplay {
    pub(crate) updates: Vec<SessionUpdate>,
    /// The items storage holds, every branch and every compacted stretch counted.
    pub(crate) stored_items: usize,
    pub(crate) replayed_messages: usize,
    pub(crate) tool_outputs: usize,
    /// Which units of the transcript a tail showed.
    pub(crate) transcript: Option<TranscriptSpan>,
}

/// Reads what the replay of a session this process runs shows, the outputs of
/// the calls it shows alone. A tab's session stores nothing while it is empty,
/// so it reads as nothing.
pub(crate) fn read_replay(
    storage: &StateDir,
    session: SessionId,
    tab: bool,
    extent: ReplayExtent,
) -> Result<StoredReplay, AcpError> {
    let walk = Walk::default();
    let stored = read_stored(
        storage,
        session,
        walk.shown_by(|stored, walked| match extent {
            ReplayExtent::Active => shown_calls(stored, walked),
            ReplayExtent::Tail => {
                let transcript = Transcript::of(stored, walked);
                let calls = transcript.calls(transcript.tail_candidate()..transcript.total());
                with_todo_calls(calls, stored)
            }
        }),
    );
    let read = match stored {
        Err(SessionError::Storage(StorageError::NotFound(_))) if tab => None,
        stored => {
            let read = stored.map_err(|error| internal(&error))?;
            let walked = walk.of(&read.session);
            Some((read, walked))
        }
    };
    Ok(StoredReplay {
        session,
        read,
        extent,
    })
}

impl StoredReplay {
    pub(crate) fn replay(
        self,
        registry: &ToolRegistry,
        storage: &StateDir,
        request_cwd: &Path,
        media: Media,
    ) -> Result<TranslatedReplay, AcpError> {
        let Some((read, walked)) = self.read else {
            return Ok(TranslatedReplay {
                updates: Vec::new(),
                stored_items: 0,
                replayed_messages: 0,
                tool_outputs: 0,
                transcript: (self.extent == ReplayExtent::Tail)
                    .then(|| Transcript::default().whole()),
            });
        };
        let (restored, active) = restored_beside(
            &read.session,
            &walked,
            held(&read.session),
            agent_decisions(read.decisions, self.session, None),
            read.notices,
            readable_spans(read.spans, self.session),
        )?;
        let cwd = restored.cwd.as_deref().unwrap_or(request_cwd);
        let (updates, replayed_messages, transcript) = match self.extent {
            ReplayExtent::Tail => {
                let tail = Transcript::of(&read.session, &walked).tail(&Showing {
                    registry,
                    cwd,
                    storage,
                    kept: restored.kept(),
                    media,
                })?;
                (
                    tail.updates,
                    tail.span.end - tail.span.start,
                    Some(tail.span),
                )
            }
            ReplayExtent::Active => {
                let history = History::restored(active.into_iter().cloned().collect())
                    .map_err(|e| internal(&e))?;
                let updates = replay(registry, &history, cwd, storage, &restored.kept(), media);
                (updates, history.len(), None)
            }
        };
        Ok(TranslatedReplay {
            updates,
            stored_items: read.session.messages().len(),
            replayed_messages,
            tool_outputs: restored.outputs.len(),
            transcript,
        })
    }
}

/// The updates replaying session `session` as stored, read without starting it or recording
/// that it was opened, with the commission markers it holds. No runtime names its tools, so
/// their calls show as any tool's do.
pub(crate) fn observe_stored(
    storage: &StateDir,
    session: SessionId,
) -> Result<(Vec<SessionUpdate>, Vec<CommissionSpan>), AcpError> {
    let mut restored = read_history_from(storage, session)?;
    let history = History::restored(mem::take(&mut restored.history)).map_err(|e| internal(&e))?;
    let updates = replay(
        &ToolRegistry::default(),
        &history,
        restored.cwd.as_deref().unwrap_or(Path::new("")),
        storage,
        &restored.kept(),
        Media::Inline,
    );
    Ok((updates, restored.spans))
}

/// The model the session was recorded on, unless policy now forbids it or it
/// no longer resolves; then the server's own model carries the session on.
pub(crate) fn stored_model(policy: &ModelPolicy, recorded: &str, default: &Model) -> Model {
    if policy.allows(recorded)
        && let Ok(model) = Model::from_spec(recorded)
    {
        return model;
    }
    let fallback = allowed_default(policy, default);
    warn!(
        recorded,
        fallback = %fallback.spec(),
        "stored session model is unavailable; loading on the default model"
    );
    fallback
}

/// The server's `default` model, unless `policy` forbids it and allows
/// another one a provider account serves.
pub(crate) fn allowed_default(policy: &ModelPolicy, default: &Model) -> Model {
    if policy.allows(&default.spec()) {
        return default.clone();
    }
    available_default(policy).unwrap_or_else(|| default.clone())
}

/// Priced against the model the session recorded, not the one selected now
/// (which may cost 10x more or less). Later turns add their own exact cost.
pub(crate) fn restored_cost(restored: &mut Restored, fallback: &Model) -> Option<f64> {
    let recorded = Model::from_spec(&restored.model).unwrap_or_else(|_| fallback.clone());
    let fast = restored.fast && recorded.supports_fast();
    settle_session(&restored.usage, &mut restored.by_model, &recorded, fast).billed
}

/// The gauge and spend a reopened session starts from. Nothing stores the
/// last measured context, so it is estimated from the history, as the TUI does.
pub(crate) fn restored_usage(history: &History, model: &Model, cost: Option<f64>) -> SessionUpdate {
    translate::context_usage(
        estimate_message_tokens(history.as_slice()),
        model.context_window,
        cost,
    )
}

/// The stored plan if this session can still use it, whatever mode it was
/// saved in: a plan file that exists.
pub(crate) fn restored_plan(
    target: Option<&StoredPlanTarget>,
    legacy_path: Option<&str>,
) -> Option<PlanTarget> {
    let path = match target {
        Some(StoredPlanTarget::LocalPath { path }) => Path::new(path),
        None => Path::new(legacy_path?),
    };
    path.is_file()
        .then(|| PlanTarget::Local(path.to_path_buf()))
}

pub(crate) fn restored_mode(stored: Option<StoredMode>, plan: Option<&PlanTarget>) -> AgentMode {
    match (stored, plan) {
        (Some(StoredMode::Plan), Some(plan)) => AgentMode::planning(plan.clone()),
        _ => AgentMode::Build,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs::File;
    use std::thread;

    use agent_client_protocol_schema::v1::SessionId as AcpSessionId;
    use caudra_agent::decisions::{DecisionFeature, DecisionNote, NoteAnchor, NoteOutcome};
    use caudra_agent::permissions::PermissionRequest;
    use caudra_agent::tools::{TODOWRITE_TOOL_NAME, ToolEffect};
    use caudra_agent::types::{TodoPriority, TodoStatus};
    use caudra_agent::{
        AgentEvent, BatchToolEntry, BatchToolStatus, EMPTY_RESPONSE_RULE, GoalVerdict, PatchedFile,
        ToolAccounting, ToolOutput,
    };
    use caudra_config::decisions::FeatureMode;
    use caudra_providers::{
        ContentBlock as MsgBlock, Message, ReasoningSource, ReasoningTransport, Role, SteeringKind,
        expand_message,
    };
    use caudra_storage::auth::now_millis;
    use caudra_storage::autopilot::StoredAutopilotEngagement;
    use caudra_storage::commission_spans::SpanKind;
    use caudra_storage::goal_log::{GoalEvaluationOutcome, StoredGoalEvaluation};
    use caudra_storage::provider_account_switches::StoredProviderAccountSwitch;
    use caudra_storage::sessions::{SESSIONS_DB_LOCK_FILE, Session};
    use caudra_storage::tool_calls::{AbandonReason, Abandonment, Provenance};
    use caudra_storage::tool_ledger::ToolOutcome;
    use caudra_storage::usage_ledger::LedgerPurpose;
    use serde_json::Map;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::outbound::{ConnectionId, Frame, Outbound};
    use crate::test_support::{
        FRAME_TIMEOUT, OFFLINE_SPEC, PLAN_FILE, SELECTED_SPEC, history_items, stored_local_plan,
    };
    use crate::translate::META_NAMESPACE;

    /// Neither resolves in the price tables, so nothing can re-price a restored
    /// session back onto the recorded number by luck.
    const RETIRED_SPEC: &str = "retired-vendor/retired-model-9000";
    const RETIRED_MODEL_ID: &str = "retired-model-9000";
    const RECORDED_COST: f64 = 1.25;
    const RESTORED_PROMPT: &str = "rename foo to bar";
    const PROJECT: &str = "/project";
    const RECORDED_CALL: &str = "recorded-call";
    const RECORDED_TOOL: &str = "shell";
    const RECORDED_OUTPUT: &str = "ok";
    const RECORDED_MS: u64 = 42;
    const PATCH_TOOL: &str = "file_edit";
    const PATCHED_FILE: &str = "src/lib.rs";
    const PATCHED_HUNK: &str = "@@ -1 +1 @@\n-old\n+new\n";
    /// What a replayed call says of how it went. A call stored before its
    /// record was kept states only that it has no annotation, as a live call
    /// that settled without one does.
    const RECORD_FIELDS: [&str; 7] = [
        structured::OUTCOME,
        META_DURATION_MS,
        structured::PROVENANCE,
        structured::REVISED,
        structured::ABANDONED,
        structured::ANNOTATION,
        structured::RESULT_TOKENS,
    ];
    const RECORDED_ANNOTATION: &str = "2 files · ~9 tokens";
    const RECORDED_TOKENS: u32 = 9;
    const TURN_PROVIDER: &str = "anthropic";
    const TURN_MODEL: &str = "test-model";
    const FOLLOW_UP: &str = "and baz to qux";
    const REPLY: &str = "done";
    const TURN_INPUT_TOKENS: u64 = 120;
    const TURN_OUTPUT_TOKENS: u64 = 30;
    const EACH_TURN_ENDS_WITH_ITS_TOTALS: &str =
        "the last update of each turn carries that turn's totals, and no other update any";
    const TODO_CALL: &str = "todo-call";
    const BATCH_CALL: &str = "batch-call";
    const BATCHED_CALL: &str = "batch-call:0";
    const STRAY_CALL: &str = "stray-call";
    const READ_ONCE: &str = "a stored session must be read once for its replay and its agent";
    const REPLAYED_AS_BEFORE: &str =
        "a start that reads once must replay what a separate read replayed";

    fn ended(outcome: ToolOutcome) -> ToolCallRecord {
        ToolCallRecord {
            duration_ms: Some(RECORDED_MS),
            outcome: Some(outcome),
            ..ToolCallRecord::default()
        }
    }

    fn adopted(revised: bool) -> ToolCallRecord {
        let mut record = ended(ToolOutcome::Ok);
        record.adopt(revised);
        record
    }

    fn left_behind(reason: AbandonReason) -> ToolCallRecord {
        let mut record = ended(ToolOutcome::Ok);
        record.abandon(Abandonment {
            reason,
            finished: true,
        });
        record
    }

    fn annotated() -> ToolCallRecord {
        ToolCallRecord {
            annotation: Some(RECORDED_ANNOTATION.to_owned()),
            result_tokens: Some(RECORDED_TOKENS),
            ..ended(ToolOutcome::Ok)
        }
    }

    fn started_early() -> ToolCallRecord {
        ToolCallRecord {
            provenance: Some(Provenance::Early),
            ..ended(ToolOutcome::Ok)
        }
    }

    #[test_case(ToolCallRecord::default(), json!({"annotation": null}) ; "a_call_stored_before_its_record_was_kept")]
    #[test_case(ended(ToolOutcome::Ok), json!({"annotation": null, META_DURATION_MS: RECORDED_MS}) ; "a_call_that_ran")]
    #[test_case(ended(ToolOutcome::Timeout), json!({"annotation": null, "outcome": "timeout", META_DURATION_MS: RECORDED_MS}) ; "a_call_that_timed_out")]
    #[test_case(started_early(), json!({"annotation": null, META_DURATION_MS: RECORDED_MS}) ; "an_early_call_no_dispatch_settled")]
    #[test_case(annotated(), json!({META_DURATION_MS: RECORDED_MS, "annotation": RECORDED_ANNOTATION, "resultTokens": RECORDED_TOKENS}) ; "a_call_whose_card_quoted_an_estimate")]
    #[test_case(adopted(false), json!({"annotation": null, META_DURATION_MS: RECORDED_MS, "provenance": "adopted"}) ; "an_early_call_its_dispatch_adopted")]
    #[test_case(adopted(true), json!({"annotation": null, META_DURATION_MS: RECORDED_MS, "provenance": "adopted", "revised": true}) ; "an_adopted_call_with_revised_arguments")]
    #[test_case(
        left_behind(AbandonReason::NotClaimed),
        json!({"annotation": null, META_DURATION_MS: RECORDED_MS, "provenance": "abandoned", "abandoned": {"reason": "not_claimed", "finished": true}})
        ; "a_call_nothing_claimed"
    )]
    #[test_case(
        left_behind(AbandonReason::Other),
        json!({"annotation": null, META_DURATION_MS: RECORDED_MS, "provenance": "abandoned", "abandoned": {"reason": "other", "finished": true}})
        ; "a_call_left_behind_for_a_reason_from_a_newer_build"
    )]
    fn a_replayed_call_states_what_was_recorded_of_it(record: ToolCallRecord, expected: Value) {
        let ended = replayed_call(
            RECORDED_TOOL,
            ToolOutput::Plain(RECORDED_OUTPUT.into()),
            record,
        );
        let caudra = &ended["_meta"][META_NAMESPACE];
        assert!(caudra.get("output").is_some(), "{ended}");
        let stated: Map<_, _> = RECORD_FIELDS
            .iter()
            .filter_map(|field| Some(((*field).to_owned(), caudra.get(field)?.clone())))
            .collect();
        assert_eq!(Value::Object(stated), expected);
    }

    fn patched(applied: Option<bool>) -> ToolOutput {
        ToolOutput::Patch {
            files: vec![PatchedFile {
                path: PATCHED_FILE.into(),
                patch: PATCHED_HUNK.into(),
                additions: 1,
                deletions: 1,
                truncated: false,
            }],
            applied,
        }
    }

    fn batched(applied: Option<bool>) -> ToolOutput {
        batch_with(PATCH_TOOL, patched(applied))
    }

    fn batch_with(tool: &str, output: ToolOutput) -> ToolOutput {
        ToolOutput::Batch {
            entries: vec![BatchToolEntry {
                tool: tool.into(),
                effect: ToolEffect::default(),
                summary: tool.into(),
                status: BatchToolStatus::Success,
                input: None,
                raw_input: None,
                output: Some(output),
                annotation: None,
                model_suffix: None,
                refused: false,
                accounting: ToolAccounting::default(),
                provenance: None,
                revised: false,
            }],
            text: RECORDED_OUTPUT.into(),
        }
    }

    /// A stored change replays saying whether it landed, and one stored before
    /// the flag existed says nothing, which a client reads as unknown.
    #[test_case(patched(Some(true)), "/Patch/applied", Some(true) ; "a_change_that_landed")]
    #[test_case(patched(Some(false)), "/Patch/applied", Some(false) ; "a_change_that_did_not_land")]
    #[test_case(patched(None), "/Patch/applied", None ; "a_change_stored_before_the_flag")]
    #[test_case(batched(Some(false)), "/Batch/entries/0/output/Patch/applied", Some(false) ; "a_batched_change_that_did_not_land")]
    #[test_case(batched(None), "/Batch/entries/0/output/Patch/applied", None ; "a_batched_change_stored_before_the_flag")]
    fn a_replayed_change_states_whether_it_landed(
        output: ToolOutput,
        pointer: &str,
        expected: Option<bool>,
    ) {
        let ended = replayed_call(PATCH_TOOL, output, ended(ToolOutcome::Ok));
        let output = &ended["_meta"][META_NAMESPACE]["output"];
        assert_eq!(
            output.pointer(pointer).map(|flag| flag.as_bool()),
            expected.map(Some),
            "{output}"
        );
    }

    /// The last update a stored session replays for its one call to `tool`,
    /// which ended with `output` and was recorded as `record`.
    fn replayed_call(tool: &str, output: ToolOutput, record: ToolCallRecord) -> Value {
        let tmp = TempDir::new().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let mut session = stored_call(tool, output);
        session.amend_tool_record(RECORDED_CALL, |kept| *kept = record);
        session.save(&storage).unwrap();

        replay_stored(
            &ToolRegistry::default(),
            &storage,
            session.id,
            Path::new(PROJECT),
            false,
        )
        .unwrap()
        .iter()
        .map(|update| serde_json::to_value(update).unwrap())
        .rfind(|update| update["toolCallId"] == RECORDED_CALL)
        .unwrap()
    }

    /// A session whose one call to `tool` ended with `output`.
    fn stored_call(tool: &str, output: ToolOutput) -> StoredSession {
        let mut session = StoredSession::new(SELECTED_SPEC, PROJECT);
        session.replace_messages(history_items(&[
            Message::user(RESTORED_PROMPT.into()),
            Message {
                role: Role::Assistant,
                content: vec![MsgBlock::ToolUse {
                    id: RECORDED_CALL.into(),
                    name: tool.into(),
                    input: json!({}),
                    thought_signature: None,
                }],
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![MsgBlock::ToolResult {
                    tool_use_id: RECORDED_CALL.into(),
                    content: RECORDED_OUTPUT.into(),
                    is_error: false,
                    output_ref: None,
                }],
                ..Default::default()
            },
        ]));
        session.insert_tool_output(RECORDED_CALL.into(), output);
        session
    }

    fn called(call_id: &str, tool: &str, input: Value) -> [Message; 2] {
        [
            Message {
                role: Role::Assistant,
                content: vec![MsgBlock::ToolUse {
                    id: call_id.into(),
                    name: tool.into(),
                    input,
                    thought_signature: None,
                }],
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![MsgBlock::ToolResult {
                    tool_use_id: call_id.into(),
                    content: RECORDED_OUTPUT.into(),
                    is_error: false,
                    output_ref: None,
                }],
                ..Default::default()
            },
        ]
    }

    /// A session whose rewind left a todo list on the branch it abandoned, and whose active
    /// branch made a batched change and a recorded call, beside an output nothing names.
    fn branched_session() -> StoredSession {
        let root = history_items(&[Message::user(RESTORED_PROMPT.into())]);
        let mut items = root.clone();
        let branches = [
            (FOLLOW_UP, vec![(TODO_CALL, TODOWRITE_TOOL_NAME)]),
            (
                REPLY,
                vec![
                    (BATCH_CALL, BATCH_TOOL_NAME),
                    (RECORDED_CALL, RECORDED_TOOL),
                ],
            ),
        ];
        for (ask, calls) in branches {
            let mut parent = root.last().map(|item| item.id);
            let made = calls
                .iter()
                .flat_map(|(call_id, tool)| called(call_id, tool, json!({})));
            for message in [Message::user(ask.into())].into_iter().chain(made) {
                let expanded = expand_message(&message, parent);
                parent = expanded.last().map(|item| item.id);
                items.extend(expanded);
            }
        }
        let mut session = StoredSession::new(SELECTED_SPEC, PROJECT);
        session.meta.history_head = items.last().map(|item| item.id);
        session.replace_messages(items);
        let todos = vec![TodoItem {
            content: RESTORED_PROMPT.into(),
            status: TodoStatus::InProgress,
            priority: TodoPriority::default(),
        }];
        let outputs = [
            (TODO_CALL, ToolOutput::TodoList(todos)),
            (BATCH_CALL, batched(Some(true))),
            (BATCHED_CALL, patched(Some(true))),
            (RECORDED_CALL, ToolOutput::Plain(RECORDED_OUTPUT.into())),
            (STRAY_CALL, ToolOutput::Plain(RECORDED_OUTPUT.into())),
        ];
        for (call_id, output) in outputs {
            session.insert_tool_output(call_id.into(), output);
            session.amend_tool_record(call_id, |record| *record = ended(ToolOutcome::Ok));
        }
        session
    }

    /// What a client is replayed of `restored`, and what its agent starts from.
    fn replayed(restored: &Restored, storage: &StateDir) -> Value {
        let history = History::restored(restored.history.clone()).unwrap();
        let updates = replay(
            &ToolRegistry::default(),
            &history,
            Path::new(PROJECT),
            storage,
            &restored.kept(),
            Media::Inline,
        );
        let outputs: BTreeMap<_, _> = restored
            .outputs
            .iter()
            .map(|(call_id, output)| (call_id, output.as_ref()))
            .collect();
        json!({
            "updates": updates,
            "outputs": outputs,
            "records": restored.records.iter().collect::<BTreeMap<_, _>>(),
            "todos": restored.todos,
            "history": restored.history,
            "archived": restored.archived,
            "write_version": restored.write_version,
        })
    }

    #[test]
    fn a_start_that_reads_once_replays_what_a_separate_read_replayed() {
        let tmp = TempDir::new().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let mut session = branched_session();
        session.save(&storage).unwrap();

        let (separate, ..) = opened(&storage, session.id).unwrap();
        let once = open_for_start(&storage, session.id, false).unwrap();

        assert!(once.handed.is_some(), "{READ_ONCE}");
        assert_eq!(
            replayed(&once.restored, &storage),
            replayed(&separate, &storage),
            "{REPLAYED_AS_BEFORE}"
        );
        for call_id in [TODO_CALL, BATCHED_CALL] {
            assert!(separate.outputs.contains_key(call_id));
        }
        assert!(!separate.outputs.contains_key(STRAY_CALL));
    }

    /// A loaded session starts from the todo list its transcript last
    /// committed, and from none where it never wrote one.
    #[test_case(Some(TodoStatus::InProgress) ; "a_written_list")]
    #[test_case(None ; "no_list")]
    fn a_loaded_session_reads_the_todo_list_it_committed(written: Option<TodoStatus>) {
        let tmp = TempDir::new().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let todos = written.map(|status| {
            vec![TodoItem {
                content: RESTORED_PROMPT.into(),
                status,
                priority: TodoPriority::default(),
            }]
        });
        let output = todos.clone().map_or_else(
            || ToolOutput::Plain(RECORDED_OUTPUT.into()),
            ToolOutput::TodoList,
        );
        let mut session = stored_call(TODOWRITE_TOOL_NAME, output);
        session.save(&storage).unwrap();

        let restored = load_history_from(&storage, session.id).unwrap();

        assert_eq!(restored.todos, todos);
    }

    #[test_case(TODOWRITE_TOOL_NAME ; "canonical_name")]
    #[test_case("mcp_Todo_write" ; "claude_subscription_name")]
    fn a_loaded_session_recovers_the_todo_list_from_an_archived_batch(child: &str) {
        let tmp = TempDir::new().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let todos = vec![TodoItem {
            content: RESTORED_PROMPT.into(),
            status: TodoStatus::InProgress,
            priority: TodoPriority::default(),
        }];
        let input = json!({"tool_calls": [{"tool": child, "parameters": {"todos": todos}}]});
        let mut items = history_items(&called(BATCH_CALL, BATCH_TOOL_NAME, input));
        let mut after = history_items(&[Message::user(FOLLOW_UP.into())]);
        after[0].supersedes = items.last().map(|item| item.id);
        items.append(&mut after);
        let mut session = StoredSession::new(SELECTED_SPEC, PROJECT);
        session.meta.history_head = items.last().map(|item| item.id);
        session.replace_messages(items);
        session.insert_tool_output(
            BATCH_CALL.into(),
            batch_with(TODOWRITE_TOOL_NAME, ToolOutput::TodoList(todos.clone())),
        );
        session.save(&storage).unwrap();

        let restored = load_history_from(&storage, session.id).unwrap();
        assert_eq!(restored.todos, Some(todos));
    }

    fn replied() -> Message {
        Message {
            role: Role::Assistant,
            content: vec![MsgBlock::Text { text: REPLY.into() }],
            reasoning_source: Some(ReasoningSource {
                provider: TURN_PROVIDER.into(),
                model: TURN_MODEL.into(),
                transport: ReasoningTransport::Other,
                thinking: None,
            }),
            ..Default::default()
        }
    }

    fn kept_totals(cost_usd: Option<f64>, duration_ms: Option<u64>) -> TurnTotals {
        TurnTotals {
            input_tokens: TURN_INPUT_TOKENS,
            output_tokens: TURN_OUTPUT_TOKENS,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cost_usd,
            model: TURN_MODEL.into(),
            provider: TURN_PROVIDER.into(),
            duration_ms,
        }
    }

    /// Of three stored turns, the first ended, the second was stored before
    /// totals were kept, and the third still runs.
    #[test]
    fn each_replayed_turn_ends_with_the_totals_storage_keeps_of_it() {
        let tmp = TempDir::new().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let items = history_items(&[
            Message::user(RESTORED_PROMPT.into()),
            replied(),
            Message::user(FOLLOW_UP.into()),
            replied(),
            Message::user(RESTORED_PROMPT.into()),
            replied(),
        ]);
        let [ended, _, running] = [items[0].group_id, items[2].group_id, items[4].group_id];
        let kept = HashMap::from([
            (ended, kept_totals(Some(RECORDED_COST), Some(RECORDED_MS))),
            (running, kept_totals(None, None)),
        ]);
        let history = History::restored(items).unwrap();

        let mut updates = replay(
            &ToolRegistry::default(),
            &history,
            Path::new(PROJECT),
            &storage,
            &Kept {
                outputs: &HashMap::new(),
                records: &HashMap::new(),
                turn_totals: &kept,
                decisions: &[],
                notices: &NoticeLogs::default(),
                spans: &[],
                archived: 0,
            },
            Media::Inline,
        );

        let carried: Vec<_> = updates
            .iter_mut()
            .map(|update| {
                structured::take_carried(update)
                    .pop()
                    .map(|carried| carried.event)
            })
            .collect();
        let totals = |prompt: MessageId, cost_usd: Option<f64>, duration_ms: Option<u64>| {
            Some(json!({
                "type": structured::TURN_TOTALS,
                "messageId": prompt.to_string(),
                "usage": {
                    "input_tokens": TURN_INPUT_TOKENS,
                    "output_tokens": TURN_OUTPUT_TOKENS,
                    "cache_creation_input_tokens": 0,
                    "cache_read_input_tokens": 0,
                },
                "costUsd": cost_usd,
                "model": TURN_MODEL,
                "provider": TURN_PROVIDER,
                META_DURATION_MS: duration_ms,
            }))
        };
        assert_eq!(
            carried,
            [
                None,
                totals(ended, Some(RECORDED_COST), Some(RECORDED_MS)),
                None,
                None,
                None,
                totals(running, None, None),
            ],
            "{EACH_TURN_ENDS_WITH_ITS_TOTALS}"
        );
    }

    const REQUESTING_PEER: &str = "planner";
    const PEER_MESSAGE: &str = "pmsg_brisk-calm-otter";
    const NAMED_EACH_COMMISSION: &str =
        "a replayed update names the commission its message worked on, and no other update any";

    /// An observer reading a stored session reads, without starting it, each update named for
    /// the commission whose span its message falls in or whose request it is, and the markers.
    #[test]
    fn an_observed_stored_session_names_the_commission_each_update_worked_on() {
        let tmp = TempDir::new().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let commission = CommissionId::generate();
        let mut requested = Message::user(FOLLOW_UP.into());
        requested.peer_event = Some(
            serde_json::from_value(json!({
                "message_id": PEER_MESSAGE,
                "sender_name": REQUESTING_PEER,
                "reply_target": REQUESTING_PEER,
                "reply_to": null,
                "commission": { "id": commission },
            }))
            .unwrap(),
        );
        let items = history_items(&[
            Message::user(RESTORED_PROMPT.into()),
            replied(),
            requested,
            replied(),
            Message::user(RESTORED_PROMPT.into()),
            replied(),
        ]);
        let marker = |at: usize, kind| CommissionSpan {
            anchor: items[at].id,
            commission,
            attempt: 1,
            kind,
            at_ms: DECIDED_AT_MS,
        };
        let spans = vec![marker(2, SpanKind::Claim), marker(4, SpanKind::Finish)];
        let mut session = StoredSession::new(SELECTED_SPEC, PROJECT);
        session.replace_messages(items);
        session.save(&storage).unwrap();
        SessionDatabase::open(&storage)
            .unwrap()
            .insert_commission_spans(session.id, &spans)
            .unwrap();

        let (updates, read) = observe_stored(&storage, session.id).unwrap();

        let named: Vec<_> = updates
            .iter()
            .map(|update| structured::commission_of(update).map(str::to_owned))
            .collect();
        let ours = Some(commission.to_string());
        assert_eq!(
            named,
            [None, None, ours.clone(), ours, None, None],
            "{NAMED_EACH_COMMISSION}"
        );
        assert_eq!(read, spans);
    }

    const DECIDED_AT_MS: u64 = 1_767_225_600_000;
    const SUBAGENT: &str = "task-1";
    const GONE_CALL: &str = "gone-call";
    const AT_THE_START: &str = "checked the goal";
    const ON_THE_CALL: &str = "warned of writes";
    const ON_A_CHILD: &str = "reranked a child's results";
    const ON_THE_TURN: &str = "recalled 2 notes";
    const ON_A_GONE_CALL: &str = "pointed at omitted lines";
    const FOR_A_SUBAGENT: &str = "routed the task";
    const ON_AN_UNSAVED_TURN: &str = "recalled for a turn not saved yet";
    const USER_CHUNK: &str = "user_message_chunk";
    const AGENT_CHUNK: &str = "agent_message_chunk";
    const CALL_STARTED: &str = "tool_call";
    const CALL_UPDATED: &str = "tool_call_update";
    const REPLAYED_SESSION: &str = "replayed";
    const SWITCHED: &str = "Switched Anthropic account personal → work: you selected work.";
    const NOT_MET: &str = "the suite still fails";
    const STALL_PROMPT: &str = "Your last response was empty. Continue.";
    const FIRST_STALL: &str = "stall:1";
    const SWITCH_SEQ: u64 = 4;
    const ENGAGEMENT: u32 = 2;
    const CHECK_SEQ: u64 = 7;
    const UNSAVED_CHECK_SEQ: u64 = 8;

    fn decided(feature: DecisionFeature, summary: &str, anchor: NoteAnchor) -> DecisionNote {
        DecisionNote::new(
            feature,
            FeatureMode::Enforce,
            NoteOutcome::Acted,
            summary,
            Vec::new(),
            anchor,
        )
    }

    /// Every line a client, `structured` or not, is replayed of `session`.
    fn replay_lines(storage: &StateDir, session: SessionId, structured: bool) -> Vec<Value> {
        let updates = replay_stored(
            &ToolRegistry::default(),
            storage,
            session,
            Path::new(PROJECT),
            false,
        )
        .unwrap();
        framed(updates, structured)
    }

    /// Every line a client, `structured` or not, is replayed of `updates`.
    fn framed(updates: Vec<SessionUpdate>, structured: bool) -> Vec<Value> {
        let (loader, frames) = Outbound::connection(ConnectionId::next(), usize::MAX, usize::MAX);
        loader.structured(structured);
        let mut replay = loader.reserve_load().unwrap();
        replay.hold(&AcpSessionId::from(REPLAYED_SESSION), updates);
        replay.send();
        frames
            .queue
            .drain()
            .filter_map(|frame| match frame {
                Frame::Replay(line) => Some(serde_json::from_str(&line).unwrap()),
                Frame::Line { .. } | Frame::End => None,
            })
            .collect()
    }

    /// A line as the update kind it sends or the summary of the decision it
    /// tells.
    fn told(line: &Value) -> String {
        let params = &line["params"];
        params["update"]["sessionUpdate"]
            .as_str()
            .or_else(|| params["event"]["summary"].as_str())
            .unwrap_or_else(|| panic!("{line}"))
            .to_owned()
    }

    /// Each stored decision follows the update that hosts it, as the event
    /// its note sent live: a call's and its batch children's the call's
    /// start, a turn's the last update before the item it was made at, and
    /// one made before anything the first update. One whose call is gone, one
    /// made in a turn storage does not hold yet, which the running turn tells,
    /// and a subagent's are left out, and a plain client is replayed as before.
    #[test]
    fn a_replay_tells_each_stored_decision_after_the_update_that_hosts_it() {
        let tmp = TempDir::new().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let mut session = StoredSession::new(SELECTED_SPEC, PROJECT);
        let items = history_items(&[
            Message::user(RESTORED_PROMPT.into()),
            Message {
                role: Role::Assistant,
                content: vec![MsgBlock::ToolUse {
                    id: RECORDED_CALL.into(),
                    name: RECORDED_TOOL.into(),
                    input: json!({}),
                    thought_signature: None,
                }],
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![MsgBlock::ToolResult {
                    tool_use_id: RECORDED_CALL.into(),
                    content: RECORDED_OUTPUT.into(),
                    is_error: false,
                    output_ref: None,
                }],
                ..Default::default()
            },
            replied(),
        ]);
        let reply = items.last().unwrap().group_id;
        let before_reply = items
            .iter()
            .position(|item| item.group_id == reply)
            .unwrap();
        let unsaved_turn = items.len() + 1;
        session.replace_messages(items);
        session.save(&storage).unwrap();
        let plain = replay_lines(&storage, session.id, false);
        let child = format!("{RECORDED_CALL}:0");
        let shown = [
            decided(
                DecisionFeature::GoalPrescreen,
                AT_THE_START,
                NoteAnchor::History(0),
            ),
            decided(
                DecisionFeature::ShellEffect,
                ON_THE_CALL,
                NoteAnchor::Tool(RECORDED_CALL.into()),
            ),
            decided(
                DecisionFeature::SourceCodeContext,
                ON_A_CHILD,
                NoteAnchor::Tool(child),
            ),
            decided(
                DecisionFeature::MemoryRecall,
                ON_THE_TURN,
                NoteAnchor::History(before_reply),
            ),
        ];
        let gone = decided(
            DecisionFeature::OutputPointers,
            ON_A_GONE_CALL,
            NoteAnchor::Tool(GONE_CALL.into()),
        );
        let unsaved = decided(
            DecisionFeature::MemoryRecall,
            ON_AN_UNSAVED_TURN,
            NoteAnchor::History(unsaved_turn),
        );
        let subagents = decided(
            DecisionFeature::SubagentRouting,
            FOR_A_SUBAGENT,
            NoteAnchor::Tool(RECORDED_CALL.into()),
        );
        let rows: Vec<_> = shown
            .iter()
            .chain([&gone, &unsaved])
            .map(|note| note.stored(DECIDED_AT_MS, None))
            .chain([subagents.stored(DECIDED_AT_MS, Some(SUBAGENT.into()))])
            .collect();
        SessionDatabase::open(&storage)
            .unwrap()
            .insert_engine_decisions(session.id, &rows)
            .unwrap();

        let lines = replay_lines(&storage, session.id, true);

        assert_eq!(
            lines.iter().map(told).collect::<Vec<_>>(),
            [
                USER_CHUNK,
                AT_THE_START,
                CALL_STARTED,
                ON_THE_CALL,
                ON_A_CHILD,
                CALL_UPDATED,
                ON_THE_TURN,
                AGENT_CHUNK,
            ]
        );
        let replayed: Vec<_> = lines
            .iter()
            .filter(|line| line["method"] == structured::EVENT_METHOD)
            .map(|line| line["params"]["event"].clone())
            .collect();
        let live: Vec<_> = shown
            .into_iter()
            .map(|note| structured::event(&AgentEvent::from(note)).unwrap())
            .collect();
        assert_eq!(replayed, live);
        assert_eq!(replay_lines(&storage, session.id, false), plain);
    }

    fn switch(history_len: usize, at_ms: u64) -> StoredProviderAccountSwitch {
        StoredProviderAccountSwitch {
            seq: SWITCH_SEQ,
            at_ms,
            history_len,
            provider: String::new(),
            from_provider_account: String::new(),
            to_provider_account: String::new(),
            summary: SWITCHED.into(),
        }
    }

    fn engaged(history_len: usize, at_ms: u64) -> StoredAutopilotEngagement {
        StoredAutopilotEngagement {
            engagement: ENGAGEMENT,
            engaged_at_ms: at_ms,
            engaged_history_len: history_len,
            goal: None,
            owns_goal: false,
            ended_at_ms: None,
            ended_history_len: None,
            end: None,
            continuations: 0,
            cost_usd: 0.0,
            subscription_cost_usd: 0.0,
            elapsed_ms: 0,
            retries: 0,
        }
    }

    fn not_met(seq: u64, history_len: usize, at_ms: u64) -> StoredGoalEvaluation {
        StoredGoalEvaluation {
            seq,
            goal: 1,
            evaluation: 1,
            started_at_ms: at_ms,
            at_ms,
            history_len,
            verdict: Some(GoalVerdict::NotMet.to_string()),
            reason: NOT_MET.into(),
            outcome: GoalEvaluationOutcome::Applied,
            model: None,
            usage: None,
            cost: None,
        }
    }

    /// A line as the update kind it sends or the id of the event it tells.
    fn told_id(line: &Value) -> String {
        let params = &line["params"];
        params["update"]["sessionUpdate"]
            .as_str()
            .or_else(|| params["eventId"].as_str())
            .unwrap_or_else(|| panic!("{line}"))
            .to_owned()
    }

    /// Each notice follows the last update shown before it: a provider account switch, a stall prompt
    /// the harness wrote, an engagement and a goal check where their logs counted them, and a
    /// check logged in a run storage does not hold yet left to that run. A plain client is
    /// replayed none.
    #[test]
    fn a_replay_tells_each_notice_after_the_item_it_follows() {
        let tmp = TempDir::new().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let items = history_items(&[
            Message::user(RESTORED_PROMPT.into()),
            Message::steering(
                STALL_PROMPT.into(),
                EMPTY_RESPONSE_RULE,
                SteeringKind::Recovery,
            ),
            replied(),
            Message::user(FOLLOW_UP.into()),
            replied(),
        ]);
        let stall = items[1].id;
        let unsaved = items.len() + 1;
        let at_ms = now_millis();
        let logs = NoticeLogs {
            switches: vec![switch(1, at_ms)],
            engagements: vec![engaged(3, at_ms)],
            evaluations: vec![
                not_met(CHECK_SEQ, 3, at_ms + 1),
                not_met(UNSAVED_CHECK_SEQ, unsaved, at_ms + 1),
            ],
            ..NoticeLogs::default()
        };
        let history = History::restored(items).unwrap();
        let replay = |structured| {
            framed(
                replay(
                    &ToolRegistry::default(),
                    &history,
                    Path::new(PROJECT),
                    &storage,
                    &Kept {
                        outputs: &HashMap::new(),
                        records: &HashMap::new(),
                        turn_totals: &HashMap::new(),
                        decisions: &[],
                        notices: &logs,
                        spans: &[],
                        archived: 0,
                    },
                    Media::Inline,
                ),
                structured,
            )
        };

        let lines = replay(true);

        assert_eq!(
            lines.iter().map(told_id).collect::<Vec<_>>(),
            [
                USER_CHUNK.to_owned(),
                format!("stored:account_switch:{SWITCH_SEQ}"),
                format!("history:{stall}"),
                AGENT_CHUNK.to_owned(),
                format!("stored:autopilot:{ENGAGEMENT}:engaged"),
                format!("stored:goal:{CHECK_SEQ}"),
                USER_CHUNK.to_owned(),
                AGENT_CHUNK.to_owned(),
            ]
        );
        let stalled = &lines[2]["params"];
        assert_eq!(
            (
                &stalled["runId"],
                &stalled["event"]["slot"],
                &stalled["event"]["observation"]
            ),
            (&Value::Null, &json!(FIRST_STALL), &json!(true))
        );
        assert!(
            replay(false)
                .iter()
                .all(|line| line["method"] != structured::EVENT_METHOD)
        );
    }

    #[test]
    fn a_missing_stored_plan_is_not_bound() {
        let temp = TempDir::new().unwrap();
        let target = stored_local_plan(&temp.path().join(PLAN_FILE));
        let plan = restored_plan(Some(&target), None);
        assert_eq!(plan, None);
        assert_eq!(
            restored_mode(Some(StoredMode::Plan), None),
            AgentMode::Build
        );
    }

    #[test_case(OFFLINE_SPEC, OFFLINE_SPEC ; "recorded_model_resumes")]
    #[test_case(RETIRED_SPEC, SELECTED_SPEC ; "unresolvable_model_falls_back")]
    fn a_loaded_session_starts_on_its_recorded_model(recorded: &str, expected: &str) {
        let fallback = Model::from_spec(SELECTED_SPEC).unwrap();
        let model = stored_model(&ModelPolicy::default(), recorded, &fallback);
        assert_eq!(model.spec(), expected);
    }

    #[test_case(Some(RECORDED_COST) ; "with_spend")]
    #[test_case(None ; "without_spend")]
    fn a_reopened_session_reports_its_estimated_context_and_spend(cost: Option<f64>) {
        let history = History::new(vec![Message::user(RESTORED_PROMPT.into())]);
        let model = Model::from_spec(OFFLINE_SPEC).unwrap();

        let SessionUpdate::UsageUpdate(usage) = restored_usage(&history, &model, cost) else {
            panic!("a reopened session reports usage");
        };

        assert_eq!(
            usage.used,
            u64::from(estimate_message_tokens(history.as_slice()))
        );
        assert_eq!(usage.size, u64::from(model.context_window));
        assert_eq!(usage.cost.map(|cost| cost.amount), cost);
    }

    #[test]
    fn load_history_round_trips_stored_items() {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let messages = vec![
            Message::user("rename foo to bar".into()),
            Message {
                role: Role::Assistant,
                content: vec![MsgBlock::Text {
                    text: "done".into(),
                }],
                display_text: None,
                ..Default::default()
            },
        ];
        let items = history_items(&messages);
        let mut session: Session<HistoryItem, TokenUsage, ToolOutput> =
            Session::new("anthropic/test-model", "/project");
        session.replace_messages(items.clone());
        session.token_usage = TokenUsage {
            input: 1_000,
            output: 200,
            ..Default::default()
        };
        let request = PermissionRequest::from_legacy(
            "stored-structured".into(),
            caudra_config::ToolKey::native("bash"),
            vec!["cargo test".into()],
            serde_json::json!({"command": "cargo test"}),
            Path::new("/project"),
            false,
        );
        session.meta.structured_permission_rules = vec![
            PermissionRuleRecord::conversation(
                request
                    .option_rule(
                        "allow_exact",
                        caudra_agent::permissions::PermissionLifetime::Conversation,
                    )
                    .unwrap(),
            )
            .unwrap(),
        ];
        session.meta.permission_mode = Some(PermissionMode::Yolo);
        session.meta.system_prompt_profile = Some("review".into());
        session.save(&dir).unwrap();

        let id: SessionId = session.id;
        let restored = load_history_from(&dir, id).unwrap();
        assert_eq!(restored.model, "anthropic/test-model");
        assert_eq!(restored.history, items);
        assert_eq!(restored.cwd, Some(PathBuf::from("/project")));
        assert_eq!(restored.usage, session.token_usage);
        assert_eq!(
            restored.structured_permission_rules,
            session.meta.structured_permission_rules
        );
        assert_eq!(restored.permission_mode, Some(PermissionMode::Yolo));
        assert_eq!(restored.system_prompt_profile.as_deref(), Some("review"));
    }

    #[test_case(None; "unset")]
    #[test_case(Some(PermissionMode::Ask); "ask")]
    #[test_case(Some(PermissionMode::Auto); "auto")]
    #[test_case(Some(PermissionMode::Yolo); "yolo")]
    fn restored_permission_mode_preserves_stored_values(mode: Option<PermissionMode>) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let mut session: Session<HistoryItem, TokenUsage, ToolOutput> =
            Session::new(OFFLINE_SPEC, "/project");
        session.meta.permission_mode = mode.clone();
        session.save(&storage).unwrap();
        assert_eq!(
            load_history_from(&storage, session.id)
                .unwrap()
                .permission_mode,
            mode
        );
    }

    #[test]
    fn load_history_returns_only_the_persisted_active_path() {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let root = history_items(&[Message::user("root".into())])[0].clone();
        let abandoned =
            expand_message(&Message::user("abandoned".into()), Some(root.id))[0].clone();
        let branch = expand_message(&Message::user("branch".into()), Some(root.id))[0].clone();
        let mut session: Session<HistoryItem, TokenUsage, ToolOutput> =
            Session::new("anthropic/test-model", "/project");
        session.replace_messages(vec![root.clone(), abandoned, branch.clone()]);
        session.meta.history_head = Some(branch.id);
        session.save(&dir).unwrap();

        let restored = load_history_from(&dir, session.id).unwrap();

        assert_eq!(restored.history, [root, branch]);
    }

    /// Resuming must bill what the session actually paid. If `by_model` came
    /// back empty or lost its recorded costs, ACP would re-price the restored
    /// total against today's table and disagree with the TUI.
    #[test]
    fn load_history_prices_a_resumed_session_at_what_it_paid() {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let mut session: Session<HistoryItem, TokenUsage, ToolOutput> =
            Session::new(RETIRED_SPEC, "/project");
        session.token_usage = TokenUsage {
            input: 1_000_000,
            output: 200_000,
            ..Default::default()
        };
        session.add_model_usage(
            RETIRED_MODEL_ID,
            LedgerPurpose::Chat,
            StoredTokenUsage {
                input: 1_000_000,
                output: 200_000,
                cost: Some(RECORDED_COST),
                ..Default::default()
            },
        );
        session.save(&dir).unwrap();

        let mut restored = load_history_from(&dir, session.id).unwrap();
        assert_eq!(
            restored.by_model[RETIRED_MODEL_ID].cost,
            Some(RECORDED_COST),
            "the per-model breakdown survives the file"
        );

        // The recorded spec no longer parses, so the selected model stands
        // in, and that must not change the bill.
        let selected = Model::from_spec(SELECTED_SPEC).expect("a shipped model");
        assert_eq!(restored_cost(&mut restored, &selected), Some(RECORDED_COST));
    }

    #[test]
    fn load_history_records_absolute_cwd_only() {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let mut session: Session<HistoryItem, TokenUsage, ToolOutput> =
            Session::new("anthropic/test-model", "relative/project");
        session.save(&dir).unwrap();
        assert_eq!(load_history_from(&dir, session.id).unwrap().cwd, None);
    }

    #[test]
    fn load_missing_session_is_resource_not_found() {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let err = load_history_from(&dir, SessionId::generate()).unwrap_err();
        assert_eq!(err.code, AcpError::resource_not_found(None).code);
    }

    /// Storage held for itself, as a migration or a backup holds it, leaves
    /// a stored size unread at once instead of waited for.
    #[test]
    fn a_stored_size_is_not_waited_for_while_storage_is_held_for_itself() {
        let tmp = TempDir::new().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let mut session: Session<HistoryItem, TokenUsage, ToolOutput> =
            Session::new(OFFLINE_SPEC, "/project");
        session.save(&storage).unwrap();
        let held = File::open(storage.path().join(SESSIONS_DB_LOCK_FILE)).unwrap();
        held.lock().unwrap();
        let (read_tx, read) = flume::unbounded();

        let while_held = thread::scope(|scope| {
            scope.spawn(|| {
                let _ = read_tx.send(stored_bytes(&storage, session.id));
            });
            let answer = read.recv_timeout(FRAME_TIMEOUT);
            held.unlock().unwrap();
            answer
        });

        assert_eq!(while_held, Ok(None));
        assert!(
            stored_bytes(&storage, session.id).is_some(),
            "free storage says"
        );
    }
}
