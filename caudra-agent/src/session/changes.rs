//! What a session records its file changes through, and the engine that
//! reverts them. A file revert undoes this session's recorded changes made
//! after a message, newest first, and nothing else: the engine decides which
//! records those are, runs the revert in two steps, and settles the session's
//! pending revert against the store when the session opens.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_config::SnapshotsConfig;
use caudra_providers::{
    HistoryItem, HistoryItemKind, ImageSource, active_history_items, resolve_history_head,
};
use caudra_storage::id::{ItemId, SessionId};
use caudra_storage::projects::workspace_key;
use caudra_storage::sessions::change_stores::change_record_holder;
use caudra_storage::sessions::{
    MAX_UNRECORDED_CALLS, PendingConversationRevert, SessionMeta, UnrecordedCall,
};
use caudra_storage::workspace_binding::StoredWorkspaceBinding;
use caudra_workspace::{
    ChangeOperationPreview, ChangeOperationResult, OperationState, PendingRevert,
    PreparedChangeOperation, RecordHolder, RecordState, RevertConflict, RevertConflictKind,
    RevertDirection, RevertId, RevertPreview, RevertState, RevertStatus, UNREVEALED_ROOT,
    WorkspaceChangeService, WorkspaceSession,
};
use flume::{Receiver, Sender, TrySendError};
use serde_json::Value;
use tracing::warn;

use crate::StoredSession;
use crate::agent::change_recording::{
    ChangeRecorder, ChangeSource, RecordClient, RecorderSlot, cover_records,
};
use crate::session::anchor::{AnchorError, HistoryAnchor};
use crate::session::control::{RestoreMode, RestoreOutcome, RestoreRefusal};
use crate::session_fork::before_prompt;

pub const RECORDING_OFF: &str = "File revert is off because change recording is disabled";
pub const NO_CHANGE_RECORDS: &str =
    "File revert is unavailable: this workspace keeps no change records";
pub const UNKNOWN_BOUNDARY: &str =
    "Compaction rewrote this message, so it cannot be matched to file changes";
pub const RECORDS_EVICTED: &str =
    "Retention dropped file changes made after this message, so they cannot be reverted";
pub const RECORDS_UNREACHABLE: &str = "File revert cannot reach this message: earlier \
    file changes were recorded elsewhere or not at all";
pub const NO_RECORDED_CHANGES: &str = "No recorded file changes after this message";
pub const UNREADABLE_RECORD: &str = "a change record could not be read";
pub const OPEN_RECORDS: &str =
    "Tool calls of this session are still changing files; revert once they finish";
pub const UNSETTLED_REVERT: &str = "An earlier file revert did not finish: Unrevert it, \
    or keep working to keep the files as they are";
pub const INTERRUPTED_RECORD: &str = "interrupted before its change record finished";
pub const REVERT_ADOPTED: &str = "A file revert finished after Caudra stopped. The \
    conversation was left as it was; Unrevert puts the files back";
pub const LEGACY_RESTORE_CLEARED: &str = "A file revert saved by an older version was \
    cleared and can no longer be unreverted; if Caudra stopped during it, files may be partly \
    restored";
pub const REPEAT_TO_CONFIRM: &str = "Repeat to confirm";
pub const REVERT_CONFLICTS: &str =
    "Files changed since they were recorded, so nothing was reverted";
pub const UNREVERT_CONFLICTS: &str = "Files changed since the revert, so nothing was unreverted";
pub const REVERT_FAILED: &str = "File revert failed";
pub const UNREVERT_FAILED: &str = "File unrevert failed";
pub const PREVIEW_OUTRUN: &str =
    "A run started after the file revert was previewed, so nothing was reverted";
pub const PARTIAL: &str = "partial";
const FILE_REVERT_UNAVAILABLE: &str = "File revert is unavailable";
const NOT_A_REVERT: &str = "the store answered with something other than a revert";
const PREPARED_EXPIRED: &str = "the prepared revert is no longer known";
const INTERRUPTED: &str = "interrupted";
const STILL_RUNNING: &str = "still running";
const UNCONFIRMED: &str = "unconfirmed";
const INDETERMINATE: &str = "indeterminate";
pub const LISTED_CONFLICTS: usize = 5;
const SESSION_HISTORY_UNREADABLE: &str = "Failed to read session history";

/// The change records of a local session directory, `None` where the runtime
/// keeps none. Doing no I/O, it is called whenever a session or its directory
/// changes.
pub type ChangeServiceFactory =
    Arc<dyn Fn(&Path) -> Option<Arc<dyn WorkspaceChangeService>> + Send + Sync>;

/// The local change stores the sessions of one runtime record in, and the
/// holders that runtime has recorded for. A record of theirs left open may
/// belong to a call still running here, so only the others' are abandoned.
/// Clones share the holders.
#[derive(Clone, Default)]
pub struct ChangeStores {
    factory: Option<ChangeServiceFactory>,
    claimed: Arc<Mutex<HashSet<RecordHolder>>>,
}

impl ChangeStores {
    pub fn new(factory: Option<ChangeServiceFactory>) -> Self {
        Self {
            factory,
            claimed: Arc::default(),
        }
    }

    /// The stores `factory` opens, sharing the holders claimed here, for a
    /// runtime whose sessions may hold the same records as this one's.
    pub fn bound(&self, factory: Option<ChangeServiceFactory>) -> Self {
        Self {
            factory,
            claimed: Arc::clone(&self.claimed),
        }
    }

    fn local(&self, cwd: &Path) -> Option<Arc<dyn WorkspaceChangeService>> {
        self.factory.as_ref().and_then(|factory| factory(cwd))
    }

    /// Whether this is the first time the runtime records for `holder`.
    fn claim(&self, holder: &RecordHolder) -> bool {
        self.claimed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(holder.clone())
    }
}

/// When one of the holder's records was made, which places it before or
/// after a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordMark {
    pub seq: u64,
    pub at: ItemId,
    pub state: RecordState,
}

/// The holder's records, as the store lists them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordIndex {
    pub marks: Vec<RecordMark>,
    /// When the newest record retention evicted was made.
    pub evicted_through: Option<ItemId>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Selection {
    pub seqs: Vec<u64>,
    pub gaps: Gaps,
}

/// The calls after the boundary that ran without a record, whose changes a
/// revert leaves where they are.
#[derive(Debug, PartialEq, Eq)]
pub struct Gaps {
    pub count: usize,
    /// The list dropped older gaps, which may have come after the boundary.
    pub at_least: bool,
}

/// Where a revert at an item takes the conversation.
#[derive(Clone)]
pub struct RevertTarget {
    pub head: Option<ItemId>,
    /// The item a file revert is measured from: the prompt itself for a user
    /// prompt, else the kept head.
    pub boundary: Option<ItemId>,
    /// The prompt a revert before it hands back to the composer.
    pub draft: Option<(String, Vec<ImageSource>)>,
}

impl RevertTarget {
    /// A target that keeps `head` and everything before it.
    fn kept(head: ItemId) -> Self {
        Self {
            head: Some(head),
            boundary: Some(head),
            draft: None,
        }
    }
}

/// What the file half of a revert did.
#[derive(Debug, PartialEq, Eq)]
pub enum FileRevert {
    /// It cannot run, for the reason given; the conversation half may.
    Blocked(String),
    /// It is prepared, as described, and runs when the same revert is asked
    /// again.
    Previewed(String),
    /// Nothing moved and nothing else should: a conflict or a failure.
    Refused(String),
    /// It may have changed files and did not finish. The session's pending
    /// revert says so, and the conversation stays.
    Unsettled(String),
    /// The files moved, and the session's pending revert says so.
    Reverted,
}

/// What putting back the files of the session's pending reverts did.
#[derive(Debug, PartialEq, Eq)]
pub enum FileUnrevert {
    /// The files are back, or none were reverted: the conversation may follow.
    Done,
    /// Nothing moved, for the reason given.
    Refused(String),
    /// It may have changed files and did not finish; the session's pending
    /// revert says how far.
    Unsettled(String),
}

/// What a revert or unrevert left the runtime that asked for it to do: save
/// what moved, take the conversation where it goes, and tell the user.
pub struct RestoreStep {
    pub outcome: RestoreOutcome,
    /// What the user is told, when the outcome alone does not say it all.
    pub notice: Option<String>,
    /// Files moved, so the session is saved whatever comes next.
    pub files_moved: bool,
    pub conversation: Option<ConversationMove>,
}

/// Where a revert or unrevert takes the conversation. The runtime saves it
/// with the session's pending revert and takes it up at a boundary.
pub struct ConversationMove {
    pub head: Option<ItemId>,
    pub pending: Option<PendingConversationRevert>,
    /// The prompt a revert before it hands back to the composer.
    pub draft: Option<(String, Vec<ImageSource>)>,
}

/// What a restore the runtime ran left for the tab that asked for it to follow: where the
/// conversation stands, the revert it stands in, and what the user is told.
pub struct RestoreReport {
    pub notice: Option<String>,
    pub files_moved: bool,
    pub history_head: Option<ItemId>,
    pub pending_revert: Option<PendingConversationRevert>,
    /// Where the conversation went, `None` when it stayed.
    pub conversation: Option<ConversationMove>,
}

/// Whether the session stands in a revert that Unrevert undoes, for readers that cannot read its
/// record: its controllers, and copies of the session on other hosts.
#[derive(Debug, Default)]
pub struct RevertPending(Mutex<PendingState>);

#[derive(Debug, Default)]
struct PendingState {
    pending: bool,
    /// Who hears it move.
    watchers: Vec<Sender<()>>,
}

impl RevertPending {
    pub fn get(&self) -> bool {
        self.state().pending
    }

    /// Holds `pending`, waking every watcher when that moved it.
    pub fn set(&self, pending: bool) {
        let mut state = self.state();
        if state.pending == pending {
            return;
        }
        state.pending = pending;
        state
            .watchers
            .retain(|watcher| !matches!(watcher.try_send(()), Err(TrySendError::Disconnected(_))));
    }

    /// Wakes each time it moves.
    pub fn watch(&self) -> Receiver<()> {
        let (moved, moves) = flume::bounded(1);
        self.state().watchers.push(moved);
        moves
    }

    fn state(&self) -> MutexGuard<'_, PendingState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What reconciling a session's file reverts at start left in its record, for a tab that shows
/// the session and leaves the reconcile to the runtime that writes the record.
#[derive(Clone)]
pub struct ReconcileReport {
    pub notices: Vec<&'static str>,
    pub pending_revert: Option<PendingConversationRevert>,
    pub unrecorded: Vec<UnrecordedCall>,
}

impl RestoreStep {
    fn answered(outcome: RestoreOutcome, notice: Option<String>) -> Self {
        Self {
            outcome,
            notice,
            files_moved: false,
            conversation: None,
        }
    }

    fn refused(refusal: RestoreRefusal) -> Self {
        let notice = refusal.detail().map(str::to_owned);
        Self::answered(RestoreOutcome::Refused(refusal), notice)
    }

    fn unsettled(reason: String) -> Self {
        Self {
            files_moved: true,
            ..Self::refused(RestoreRefusal::Unsettled(reason))
        }
    }
}

enum Settled {
    Done,
    /// It may have changed files and did not finish; the text says how far.
    Unsettled(String),
    /// It changed nothing, for the reason given.
    Unchanged(String),
}

/// A file revert previewed and waiting for the same revert to confirm it.
struct Preview {
    conversation_source: Option<ItemId>,
    target_head: Option<ItemId>,
    mode: RestoreMode,
    /// The session's run count when it was previewed.
    runs: Option<u64>,
    service: Arc<dyn WorkspaceChangeService>,
    prepared: PreparedChangeOperation,
}

#[derive(Default)]
pub struct Reconciled {
    pub changed: bool,
    pub notices: Vec<&'static str>,
}

/// What one session records through, and its file reverts: the local
/// store's handle, which a remote session binds per use instead, the recorder
/// its calls share, and the one revert it holds previewed.
#[derive(Default)]
pub struct SessionChanges {
    pub local: Option<Arc<dyn WorkspaceChangeService>>,
    pub recorder: Option<ChangeRecorder>,
    /// No call of this runtime could have recorded for the session yet, so a
    /// record left open belongs to a process that stopped.
    pub first: bool,
    preview: Option<Preview>,
    /// Disconnects once the release [`Self::release_preview_detached`] started is done.
    releasing: Option<flume::Receiver<()>>,
}

/// The applied records made after `boundary`, or every applied record when
/// there is none, plus the gaps a revert from there leaves in place. Refused
/// when the session's records do not all reach back that far.
pub fn select(
    index: &RecordIndex,
    boundary: Option<&HistoryItem>,
    meta: &SessionMeta,
) -> Result<Selection, &'static str> {
    let after = boundary
        .map(|item| item.happened_at().ok_or(UNKNOWN_BOUNDARY))
        .transpose()?;
    let reached = meta.record_coverage.as_ref().is_some_and(|coverage| {
        coverage
            .since
            .is_none_or(|since| after.is_some_and(|after| since <= after))
    });
    if !reached {
        return Err(RECORDS_UNREACHABLE);
    }
    let unrecorded = &meta.unrecorded;
    let is_after = |at: ItemId| after.is_none_or(|after| at > after);
    if index.evicted_through.is_some_and(is_after) {
        return Err(RECORDS_EVICTED);
    }
    let seqs: Vec<u64> = index
        .marks
        .iter()
        .filter(|mark| mark.state == RecordState::Applied && is_after(mark.at))
        .map(|mark| mark.seq)
        .collect();
    if seqs.is_empty() {
        return Err(NO_RECORDED_CHANGES);
    }
    let gaps = Gaps {
        count: unrecorded.iter().filter(|gap| is_after(gap.at)).count(),
        at_least: unrecorded.len() >= MAX_UNRECORDED_CALLS
            && unrecorded
                .iter()
                .map(|gap| gap.at)
                .min()
                .is_some_and(is_after),
    };
    Ok(Selection { seqs, gaps })
}

/// The item a file revert at `target` is measured from.
pub fn boundary_item<'a>(
    items: &'a [HistoryItem],
    target: &RevertTarget,
) -> Result<Option<&'a HistoryItem>, &'static str> {
    target
        .boundary
        .map(|id| {
            items
                .iter()
                .find(|item| item.id == id)
                .ok_or(UNKNOWN_BOUNDARY)
        })
        .transpose()
}

/// Where a revert at `at` takes a conversation whose head is `current_head`.
pub fn resolve_anchor_target(
    items: &[HistoryItem],
    current_head: Option<ItemId>,
    at: &HistoryAnchor,
) -> Result<RevertTarget, AnchorError> {
    let item_id = at.item(items, current_head)?;
    resolve_revert_target(items, current_head, item_id).map_err(AnchorError::Target)
}

/// Where a revert at `item_id` takes a conversation whose head is
/// `current_head`.
pub fn resolve_revert_target(
    items: &[HistoryItem],
    current_head: Option<ItemId>,
    item_id: ItemId,
) -> Result<RevertTarget, String> {
    let selected = items
        .iter()
        .find(|item| item.id == item_id)
        .ok_or_else(|| format!("History item {item_id} is no longer available"))?;

    match &selected.kind {
        HistoryItemKind::User { .. } => {
            let before = before_prompt(items, selected.group_id)
                .ok_or_else(|| format!("History group {} is empty", selected.group_id))?;
            Ok(RevertTarget {
                head: before.head,
                boundary: Some(before.first),
                draft: Some((before.text, before.images)),
            })
        }
        HistoryItemKind::ToolCall { call_id, .. } => {
            let active = active_history_items(items, current_head)
                .map_err(|error| format!("Failed to read session history: {error}"))?;
            let result = active
                .iter()
                .position(|item| item.id == item_id)
                .and_then(|position| {
                    active[position + 1..].iter().find(|item| {
                        matches!(
                            &item.kind,
                            HistoryItemKind::ToolResult {
                                call_id: result_call_id,
                                ..
                            } if result_call_id == call_id
                        )
                    })
                });
            Ok(RevertTarget::kept(match result {
                Some(result) => complete_tool_result_group_head(items, result.id)?,
                None => complete_group_head(items, selected.id)?,
            }))
        }
        HistoryItemKind::AssistantText { .. } | HistoryItemKind::Reasoning { .. } => {
            Ok(RevertTarget::kept(selected.id))
        }
        HistoryItemKind::ToolResult { .. } => Ok(RevertTarget::kept(
            complete_tool_result_group_head(items, selected.id)?,
        )),
    }
}

fn complete_tool_result_group_head(
    items: &[HistoryItem],
    result_id: ItemId,
) -> Result<ItemId, String> {
    let head_id = complete_group_head(items, result_id)?;
    let path = active_history_items(items, Some(head_id))
        .map_err(|error| format!("Failed to read session history: {error}"))?;
    let mut unresolved = HashSet::new();
    for item in &path {
        match &item.kind {
            HistoryItemKind::ToolCall { call_id, .. } => {
                unresolved.insert(call_id.as_str());
            }
            HistoryItemKind::ToolResult { call_id, .. } => {
                unresolved.remove(call_id.as_str());
            }
            _ => {}
        }
    }
    if !unresolved.is_empty() {
        return Err(format!(
            "Tool result group is incomplete ({} unresolved tool calls)",
            unresolved.len()
        ));
    }
    Ok(head_id)
}

fn complete_group_head(items: &[HistoryItem], item_id: ItemId) -> Result<ItemId, String> {
    let item = items
        .iter()
        .find(|item| item.id == item_id)
        .ok_or_else(|| format!("History item {item_id} is no longer available"))?;
    let mut head = item;
    while let Some(next) = items.iter().find(|candidate| {
        candidate.group_id == item.group_id && candidate.parent_id == Some(head.id)
    }) {
        head = next;
    }
    Ok(head.id)
}

pub async fn fetch_index(
    service: &dyn WorkspaceChangeService,
    holder: &RecordHolder,
) -> Result<RecordIndex, String> {
    let mut index = RecordIndex::default();
    let mut after_seq = None;
    loop {
        let page = service
            .records(holder, after_seq, u32::MAX)
            .await
            .map_err(|error| format!("{FILE_REVERT_UNAVAILABLE}: {error}"))?;
        if let Some(evicted) = page.evicted_through {
            index.evicted_through = index.evicted_through.max(Some(made_at(evicted)?));
        }
        for record in page.records {
            index.marks.push(RecordMark {
                seq: record.seq,
                at: made_at(record.client)?,
                state: record.state,
            });
        }
        match page.next_after_seq {
            Some(next) => after_seq = Some(next),
            None => return Ok(index),
        }
    }
}

fn made_at(client: Value) -> Result<ItemId, String> {
    serde_json::from_value::<RecordClient>(client)
        .map(|client| client.at)
        .map_err(|error| format!("{FILE_REVERT_UNAVAILABLE}: {UNREADABLE_RECORD}: {error}"))
}

pub fn holder_of(session_id: SessionId) -> Option<RecordHolder> {
    change_record_holder(session_id)
        .inspect_err(|error| warn!(%session_id, %error, "session id is not a record holder"))
        .ok()
}

fn history_head(session: &StoredSession) -> Option<ItemId> {
    resolve_history_head(
        session.messages(),
        session.meta.history_head,
        session.meta.pending_revert.is_some(),
    )
}

/// Settles what a stopped process left behind: records it never finished
/// become gaps, and the session's pending revert is brought in line with the
/// store's, which is the truth for the files. Service errors are logged and
/// never fail the load.
pub async fn reconcile_pending_revert(
    session: &mut StoredSession,
    service: &dyn WorkspaceChangeService,
    holder: &RecordHolder,
    abandon: bool,
) -> Reconciled {
    let mut reconciled = Reconciled {
        changed: abandon && gaps_from_open_records(session, service, holder).await,
        notices: Vec::new(),
    };
    let head = history_head(session);
    let mut pending = session.meta.pending_revert.clone();
    if let Some(stale) = pending.take_if(|pending| {
        pending
            .file_status
            .as_ref()
            .is_some_and(|status| parse_status(status).is_none())
    }) {
        pending = without_files(stale, head);
        reconciled.notices.push(LEGACY_RESTORE_CLEARED);
    }
    match service.status(holder).await {
        Ok(status) => {
            let file_status = serde_json::to_value(&status).ok();
            pending = match pending {
                None if !status.pending.is_empty() => {
                    reconciled.notices.push(REVERT_ADOPTED);
                    Some(PendingConversationRevert {
                        original_head: head,
                        target_head: head,
                        file_status,
                    })
                }
                Some(mut pending) if !status.pending.is_empty() => {
                    pending.file_status = file_status;
                    Some(pending)
                }
                Some(pending) if pending.file_status.is_some() => without_files(pending, head),
                unchanged => unchanged,
            };
        }
        Err(error) => warn!(%error, holder = holder.as_str(), "change records unavailable at load"),
    }
    if pending != session.meta.pending_revert {
        session.set_conversation_state(head, pending);
        reconciled.changed = true;
    }
    reconciled
}

async fn gaps_from_open_records(
    session: &mut StoredSession,
    service: &dyn WorkspaceChangeService,
    holder: &RecordHolder,
) -> bool {
    let open = match service.open_records(holder).await {
        Ok(open) => open,
        Err(error) => {
            warn!(%error, "open change records unavailable at load");
            return false;
        }
    };
    if open.is_empty() {
        return false;
    }
    for record in open {
        match serde_json::from_value::<RecordClient>(record.client) {
            Ok(client) => session.meta.push_unrecorded(UnrecordedCall {
                at: client.at,
                call_id: client.call_id,
                reason: INTERRUPTED_RECORD.to_owned(),
            }),
            Err(error) => warn!(%error, "{UNREADABLE_RECORD}"),
        }
    }
    if let Err(error) = service.abandon_open_records(holder).await {
        warn!(%error, "failed to abandon open change records");
    }
    true
}

/// `pending` once the store holds no revert for it. A revert that only moved
/// files has nothing left to undo.
fn without_files(
    mut pending: PendingConversationRevert,
    head: Option<ItemId>,
) -> Option<PendingConversationRevert> {
    pending.file_status = None;
    (pending.original_head != head).then_some(pending)
}

fn parse_status(value: &Value) -> Option<RevertStatus> {
    serde_json::from_value(value.clone()).ok()
}

/// Whether the session's copy of the store's status holds a pending revert.
pub fn files_pending(pending: &PendingConversationRevert) -> bool {
    pending
        .file_status
        .as_ref()
        .and_then(parse_status)
        .is_some_and(|status| !status.pending.is_empty())
}

fn is_unsettled(pending: &PendingRevert) -> bool {
    pending.state != RevertState::Completed || pending.reconciliation_required
}

/// The revert `prepared` previews, unless it prepared something else.
pub fn revert_preview(prepared: &PreparedChangeOperation) -> Option<&RevertPreview> {
    match &prepared.preview {
        ChangeOperationPreview::Revert(preview) => Some(preview),
        ChangeOperationPreview::Cleanup(_) => None,
    }
}

fn settled(
    state: &OperationState<ChangeOperationResult>,
    revert_id: &RevertId,
    direction: RevertDirection,
) -> Settled {
    let unsettled_if = |side_effects_possible: bool, reason: &str| {
        if side_effects_possible {
            Settled::Unsettled(reason.to_owned())
        } else {
            Settled::Unchanged(reason.to_owned())
        }
    };
    match state {
        OperationState::Completed {
            result: ChangeOperationResult::Revert(status),
            ..
        } => match status
            .pending
            .iter()
            .find(|pending| &pending.revert_id == revert_id)
        {
            Some(pending) if !is_unsettled(pending) => Settled::Done,
            Some(pending) => Settled::Unsettled(describe(pending)),
            None if direction == RevertDirection::Unrevert => Settled::Done,
            None => Settled::Unsettled(UNCONFIRMED.to_owned()),
        },
        OperationState::Completed { .. } => Settled::Unchanged(NOT_A_REVERT.to_owned()),
        OperationState::Prepared | OperationState::Running => {
            Settled::Unsettled(STILL_RUNNING.to_owned())
        }
        OperationState::Failed {
            error,
            side_effects_possible,
        } => unsettled_if(*side_effects_possible, &error.message),
        OperationState::Cancelled {
            side_effects_possible,
        }
        | OperationState::Indeterminate {
            side_effects_possible,
        } => unsettled_if(*side_effects_possible, INTERRUPTED),
        OperationState::NeverSeen | OperationState::Forgotten => {
            Settled::Unchanged(PREPARED_EXPIRED.to_owned())
        }
    }
}

fn describe(pending: &PendingRevert) -> String {
    let state = match pending.state {
        RevertState::Publishing => STILL_RUNNING,
        RevertState::Completed => UNCONFIRMED,
        RevertState::Partial => PARTIAL,
        RevertState::Indeterminate => INDETERMINATE,
    };
    match &pending.stopped_at {
        Some(path) => format!("{state}, stopped at {path}"),
        None => state.to_owned(),
    }
}

/// Every conflict as "kind path", the long tail counted.
pub fn list_conflicts(conflicts: &[RevertConflict]) -> String {
    let mut listed: Vec<String> = conflicts
        .iter()
        .take(LISTED_CONFLICTS)
        .map(|conflict| {
            let kind = match conflict.kind {
                RevertConflictKind::ChangedSince => "changed",
                RevertConflictKind::Interleaved => "interleaved",
                RevertConflictKind::Unrecorded => "unrecorded",
            };
            format!("{kind} {}", conflict.path)
        })
        .collect();
    if let Some(more) = conflicts
        .len()
        .checked_sub(LISTED_CONFLICTS)
        .filter(|more| *more > 0)
    {
        listed.push(format!("+{more} more"));
    }
    listed.join(", ")
}

fn describe_preview(preview: &RevertPreview, gaps: &Gaps) -> String {
    let counts = &preview.counts;
    let gaps = match (gaps.count, gaps.at_least) {
        (0, _) => String::new(),
        (count, true) => {
            format!("; at least {count} calls after it ran unrecorded and keep their changes")
        }
        (count, false) => {
            format!("; {count} calls after it ran unrecorded and keep their changes")
        }
    };
    format!(
        "File revert: {} created, {} replaced, {} deleted{gaps}. {REPEAT_TO_CONFIRM}",
        counts.create, counts.replace, counts.delete
    )
}

async fn release(service: &dyn WorkspaceChangeService, prepared: &PreparedChangeOperation) {
    if let Err(error) = service.release_prepared(prepared).await {
        warn!(%error, "failed to release a prepared file revert");
    }
}

async fn fresh_file_status(
    service: &dyn WorkspaceChangeService,
    holder: &RecordHolder,
) -> Option<Value> {
    service
        .status(holder)
        .await
        .inspect_err(|error| warn!(%error, "file revert status unavailable"))
        .ok()
        .and_then(|status| serde_json::to_value(status).ok())
}

/// Reads the records afresh, since any earlier copy is only a hint, and
/// refuses while anything of this session is still moving files.
async fn select_fresh(
    session: &StoredSession,
    service: &dyn WorkspaceChangeService,
    holder: &RecordHolder,
    boundary: Option<&HistoryItem>,
) -> Result<Selection, String> {
    let unavailable = |error| format!("{FILE_REVERT_UNAVAILABLE}: {error}");
    if !service
        .open_records(holder)
        .await
        .map_err(unavailable)?
        .is_empty()
    {
        return Err(OPEN_RECORDS.to_owned());
    }
    let status = service.status(holder).await.map_err(unavailable)?;
    if status.pending.iter().any(is_unsettled) {
        return Err(UNSETTLED_REVERT.to_owned());
    }
    let index = fetch_index(service, holder).await?;
    select(&index, boundary, &session.meta).map_err(str::to_owned)
}

impl SessionChanges {
    /// Builds what `session` records through, and keeps its record coverage
    /// true to it. A local session's records live in its directory's store; a
    /// remote one's on the host, bound per call.
    pub fn open(
        session: &mut StoredSession,
        workspace: Option<&WorkspaceSession>,
        stores: &ChangeStores,
        config: &SnapshotsConfig,
    ) -> Self {
        let mut changes = Self::attach(session, workspace, stores, config);
        changes.first = holder_of(session.id).is_some_and(|holder| stores.claim(&holder));
        changes
    }

    /// [`Self::open`] for a session its front end opened already, which claimed its records
    /// then.
    pub fn attach(
        session: &mut StoredSession,
        workspace: Option<&WorkspaceSession>,
        stores: &ChangeStores,
        config: &SnapshotsConfig,
    ) -> Self {
        let holder = holder_of(session.id);
        let cwd = PathBuf::from(&session.cwd);
        let local = holder
            .as_ref()
            .filter(|_| workspace.is_none())
            .and_then(|_| stores.local(&cwd));
        let (source, store, root) = match (&local, workspace) {
            (Some(service), _) => (
                Some(ChangeSource::Bound(Arc::clone(service))),
                workspace_key(&cwd).ok(),
                cwd,
            ),
            (None, Some(_)) => (
                Some(ChangeSource::Remote),
                session
                    .workspace_binding()
                    .map(StoredWorkspaceBinding::change_store_key),
                PathBuf::from(UNREVEALED_ROOT),
            ),
            (None, None) => (None, None, cwd),
        };
        let recorder = holder
            .clone()
            .zip(source)
            .and_then(|(holder, source)| ChangeRecorder::new(source, holder, root, config));
        cover_records(session, recorder.as_ref().and(store));
        Self {
            recorder,
            local,
            first: false,
            preview: None,
            releasing: None,
        }
    }

    /// The change records of the session's workspace, when it keeps any.
    pub fn service(
        &self,
        workspace: Option<&WorkspaceSession>,
    ) -> Option<Arc<dyn WorkspaceChangeService>> {
        match workspace {
            Some(workspace) => workspace.changes(),
            None => self.local.clone(),
        }
    }

    pub fn has_preview(&self) -> bool {
        self.preview.is_some()
    }

    /// Takes up `slot`'s recorder, the one a front end hands each run of the session, so a
    /// revert previewed here counts the runs that recorder counts.
    pub fn share(&mut self, slot: &RecorderSlot) {
        self.recorder = slot.load_full().as_deref().cloned();
    }

    /// What a revert or unrevert run off the caller's thread works with: the same store and
    /// recorder, and the preview and release this one hands over until [`Self::rejoin`].
    pub fn detach(&mut self) -> Self {
        Self {
            local: self.local.clone(),
            recorder: self.recorder.clone(),
            first: self.first,
            preview: self.preview.take(),
            releasing: self.releasing.take(),
        }
    }

    /// Takes back the preview and release `detached` ended with.
    pub fn rejoin(&mut self, detached: Self) {
        self.preview = detached.preview;
        self.releasing = detached.releasing;
    }

    /// Reconciles a session the moment its records can be reached. A session
    /// with nothing to reconcile is skipped, so a fresh one never opens a
    /// store.
    pub async fn reconcile(
        &self,
        session: &mut StoredSession,
        workspace: Option<&WorkspaceSession>,
        abandon: bool,
        config: &SnapshotsConfig,
    ) -> Reconciled {
        let files_pending = session
            .meta
            .pending_revert
            .as_ref()
            .is_some_and(|pending| pending.file_status.is_some());
        if !files_pending && (!config.enabled || session.messages().is_empty()) {
            return Reconciled::default();
        }
        let (Some(service), Some(holder)) = (self.service(workspace), holder_of(session.id)) else {
            return Reconciled::default();
        };
        reconcile_pending_revert(session, service.as_ref(), &holder, abandon).await
    }

    /// The file half of a revert of `session`, whose conversation stands at
    /// `conversation_source`, to `target`. The first call previews it and
    /// keeps it prepared; the same revert asked again runs it.
    pub async fn revert(
        &mut self,
        session: &mut StoredSession,
        workspace: Option<&WorkspaceSession>,
        conversation_source: Option<ItemId>,
        target: &RevertTarget,
        mode: RestoreMode,
        config: &SnapshotsConfig,
    ) -> FileRevert {
        self.released().await;
        if let Some(preview) = self.preview.take() {
            let asked_again = preview.target_head == target.head && preview.mode == mode;
            let outrun = preview.runs != self.runs();
            if asked_again && !outrun && preview.conversation_source == conversation_source {
                return Self::confirm(session, preview).await;
            }
            release(preview.service.as_ref(), &preview.prepared).await;
            if asked_again && outrun {
                return FileRevert::Refused(PREVIEW_OUTRUN.to_owned());
            }
        }
        if !config.enabled {
            return FileRevert::Blocked(RECORDING_OFF.to_owned());
        }
        let (Some(service), Some(holder)) = (self.service(workspace), holder_of(session.id)) else {
            return FileRevert::Blocked(NO_CHANGE_RECORDS.to_owned());
        };
        let selection = match boundary_item(session.messages(), target) {
            Ok(boundary) => select_fresh(session, service.as_ref(), &holder, boundary).await,
            Err(reason) => Err(reason.to_owned()),
        };
        let selection = match selection {
            Ok(selection) => selection,
            Err(reason) => return FileRevert::Blocked(reason),
        };
        let prepared = match service.prepare_revert(&holder, &selection.seqs).await {
            Ok(prepared) => prepared,
            Err(error) => return FileRevert::Refused(format!("{REVERT_FAILED}: {error}")),
        };
        let Some(preview) = revert_preview(&prepared) else {
            release(service.as_ref(), &prepared).await;
            return FileRevert::Refused(format!("{REVERT_FAILED}: {NOT_A_REVERT}"));
        };
        if !preview.conflicts.is_empty() {
            let conflicts = list_conflicts(&preview.conflicts);
            release(service.as_ref(), &prepared).await;
            return FileRevert::Refused(format!("{REVERT_CONFLICTS}: {conflicts}"));
        }
        let described = describe_preview(preview, &selection.gaps);
        self.preview = Some(Preview {
            conversation_source,
            target_head: target.head,
            mode,
            runs: self.runs(),
            service,
            prepared,
        });
        FileRevert::Previewed(described)
    }

    async fn confirm(session: &mut StoredSession, preview: Preview) -> FileRevert {
        let Preview {
            conversation_source,
            target_head,
            mode,
            service,
            prepared,
            ..
        } = preview;
        let Some(holder) = holder_of(session.id) else {
            release(service.as_ref(), &prepared).await;
            return FileRevert::Blocked(NO_CHANGE_RECORDS.to_owned());
        };
        let Some(revert_id) = revert_preview(&prepared).map(|preview| preview.revert_id.clone())
        else {
            release(service.as_ref(), &prepared).await;
            return FileRevert::Blocked(NOT_A_REVERT.to_owned());
        };
        let settled = match service.execute(&prepared).await {
            Ok(status) => settled(&status.state, &revert_id, RevertDirection::Revert),
            Err(error) => Settled::Unchanged(error.to_string()),
        };
        let original_head = session
            .meta
            .pending_revert
            .as_ref()
            .map_or(conversation_source, |pending| pending.original_head);
        match settled {
            Settled::Unchanged(reason) => FileRevert::Refused(format!("{REVERT_FAILED}: {reason}")),
            Settled::Done => {
                let pending = PendingConversationRevert {
                    original_head,
                    target_head,
                    file_status: fresh_file_status(service.as_ref(), &holder).await,
                };
                let head = if mode.restores_conversation() {
                    target_head
                } else {
                    conversation_source
                };
                session.set_conversation_state(head, Some(pending));
                FileRevert::Reverted
            }
            Settled::Unsettled(state) => {
                let pending = PendingConversationRevert {
                    original_head,
                    target_head: conversation_source,
                    file_status: fresh_file_status(service.as_ref(), &holder).await,
                };
                session.set_conversation_state(conversation_source, Some(pending));
                FileRevert::Unsettled(format!(
                    "File revert is {state}; Unrevert puts back what it changed"
                ))
            }
        }
    }

    /// Puts back the files the session's pending reverts changed.
    pub async fn unrevert(
        &self,
        session: &mut StoredSession,
        workspace: Option<&WorkspaceSession>,
    ) -> FileUnrevert {
        let (Some(service), Some(holder)) = (self.service(workspace), holder_of(session.id)) else {
            return FileUnrevert::Refused(NO_CHANGE_RECORDS.to_owned());
        };
        let pending = match service.status(&holder).await {
            Ok(status) => !status.pending.is_empty(),
            Err(error) => return FileUnrevert::Refused(format!("{UNREVERT_FAILED}: {error}")),
        };
        if !pending {
            return FileUnrevert::Done;
        }
        let prepared = match service.prepare_unrevert(&holder).await {
            Ok(prepared) => prepared,
            Err(error) => return FileUnrevert::Refused(format!("{UNREVERT_FAILED}: {error}")),
        };
        let Some(preview) = revert_preview(&prepared) else {
            release(service.as_ref(), &prepared).await;
            return FileUnrevert::Refused(format!("{UNREVERT_FAILED}: {NOT_A_REVERT}"));
        };
        if !preview.conflicts.is_empty() {
            let conflicts = list_conflicts(&preview.conflicts);
            release(service.as_ref(), &prepared).await;
            return FileUnrevert::Refused(format!("{UNREVERT_CONFLICTS}: {conflicts}"));
        }
        let revert_id = preview.revert_id.clone();
        let settled = match service.execute(&prepared).await {
            Ok(status) => settled(&status.state, &revert_id, RevertDirection::Unrevert),
            Err(error) => Settled::Unchanged(error.to_string()),
        };
        match settled {
            Settled::Done => FileUnrevert::Done,
            Settled::Unchanged(reason) => {
                FileUnrevert::Refused(format!("{UNREVERT_FAILED}: {reason}"))
            }
            Settled::Unsettled(state) => {
                let file_status = fresh_file_status(service.as_ref(), &holder).await;
                if let Some(mut pending) = session.meta.pending_revert.clone() {
                    pending.file_status = file_status;
                    let head = history_head(session);
                    session.set_conversation_state(head, Some(pending));
                }
                FileUnrevert::Unsettled(format!(
                    "File unrevert is {state}; the conversation was not changed"
                ))
            }
        }
    }

    /// Reverts `session` to `at`: a file revert previews first and runs
    /// when the same revert is asked again, and a conflict aborts both
    /// halves. The conversation half is left to the runtime.
    pub async fn revert_session(
        &mut self,
        session: &mut StoredSession,
        workspace: Option<&WorkspaceSession>,
        at: &HistoryAnchor,
        mode: RestoreMode,
        config: &SnapshotsConfig,
    ) -> RestoreStep {
        let source = history_head(session);
        let target = match resolve_anchor_target(session.messages(), source, at) {
            Ok(target) => target,
            Err(error @ AnchorError::History(_)) => {
                return RestoreStep::refused(RestoreRefusal::History(error.to_string()));
            }
            Err(error) => return RestoreStep::refused(RestoreRefusal::Target(error.to_string())),
        };
        let mut notice = None;
        if mode.restores_files() {
            match self
                .revert(session, workspace, source, &target, mode, config)
                .await
            {
                FileRevert::Reverted => {
                    return RestoreStep {
                        outcome: RestoreOutcome::Applied,
                        notice: None,
                        files_moved: true,
                        conversation: mode.restores_conversation().then(|| ConversationMove {
                            head: target.head,
                            pending: session.meta.pending_revert.clone(),
                            draft: target.draft,
                        }),
                    };
                }
                FileRevert::Previewed(preview) => {
                    return RestoreStep::answered(RestoreOutcome::Preview, Some(preview));
                }
                FileRevert::Refused(reason) => {
                    return RestoreStep::refused(RestoreRefusal::Files(reason));
                }
                FileRevert::Unsettled(reason) => return RestoreStep::unsettled(reason),
                FileRevert::Blocked(reason) if mode.restores_conversation() => {
                    notice = Some(reason);
                }
                FileRevert::Blocked(reason) => {
                    return RestoreStep::refused(RestoreRefusal::Files(reason));
                }
            }
        }
        self.release_preview().await;
        let previous = session.meta.pending_revert.clone();
        let pending = PendingConversationRevert {
            original_head: previous
                .as_ref()
                .map_or(source, |pending| pending.original_head),
            target_head: target.head,
            file_status: previous.and_then(|pending| pending.file_status),
        };
        RestoreStep {
            outcome: RestoreOutcome::Applied,
            notice,
            files_moved: false,
            conversation: Some(ConversationMove {
                head: target.head,
                pending: Some(pending),
                draft: target.draft,
            }),
        }
    }

    /// Undoes the session's pending revert: its files first, then the
    /// conversation, which stays when the files cannot follow.
    pub async fn unrevert_session(
        &mut self,
        session: &mut StoredSession,
        workspace: Option<&WorkspaceSession>,
    ) -> RestoreStep {
        let Some(pending) = session.meta.pending_revert.clone() else {
            return RestoreStep::answered(RestoreOutcome::Unchanged, None);
        };
        self.release_preview().await;
        if let Err(error) = active_history_items(session.messages(), pending.original_head) {
            return RestoreStep::refused(RestoreRefusal::History(format!(
                "{SESSION_HISTORY_UNREADABLE}: {error}"
            )));
        }
        if files_pending(&pending) {
            match self.unrevert(session, workspace).await {
                FileUnrevert::Done => {}
                FileUnrevert::Refused(reason) => {
                    return RestoreStep::refused(RestoreRefusal::Files(reason));
                }
                FileUnrevert::Unsettled(reason) => return RestoreStep::unsettled(reason),
            }
        }
        RestoreStep {
            outcome: RestoreOutcome::Applied,
            notice: None,
            files_moved: false,
            conversation: Some(ConversationMove {
                head: pending.original_head,
                pending: None,
                draft: None,
            }),
        }
    }

    /// New work keeps the reverted files as they are, so the store may
    /// forget what the reverts undid.
    pub async fn acknowledge(
        &self,
        session_id: SessionId,
        workspace: Option<&WorkspaceSession>,
    ) -> Result<(), String> {
        let (Some(service), Some(holder)) = (self.service(workspace), holder_of(session_id)) else {
            warn!("no change records to settle reverted files in");
            return Ok(());
        };
        service
            .acknowledge(&holder)
            .await
            .map(drop)
            .map_err(|error| error.to_string())
    }

    /// How many runs the session has started, when it records.
    fn runs(&self) -> Option<u64> {
        self.recorder.as_ref().map(ChangeRecorder::runs)
    }

    /// A run starts in `session`: the reverted files its work keeps are
    /// settled.
    pub async fn run_started(
        &self,
        session: &StoredSession,
        workspace: Option<&WorkspaceSession>,
    ) -> Result<(), String> {
        if session
            .meta
            .pending_revert
            .as_ref()
            .is_some_and(files_pending)
        {
            return self.acknowledge(session.id, workspace).await;
        }
        Ok(())
    }

    /// Lets the fork `child` revert the files its history changed: it holds
    /// every record `parent` holds. Without records the fork simply has no
    /// file history.
    pub async fn hold_records_for(
        &self,
        parent: SessionId,
        child: SessionId,
        workspace: Option<&WorkspaceSession>,
        config: &SnapshotsConfig,
    ) {
        if !config.enabled {
            return;
        }
        let (Some(service), Some(parent), Some(child)) =
            (self.service(workspace), holder_of(parent), holder_of(child))
        else {
            return;
        };
        if let Err(error) = service.hold(&parent, &child).await {
            warn!(%error, "fork inherits no file history");
        }
    }

    pub async fn release_preview(&mut self) {
        self.released().await;
        if let Some(preview) = self.preview.take() {
            release(preview.service.as_ref(), &preview.prepared).await;
        }
    }

    /// [`Self::release_preview`] without waiting for its service, which may be a remote host.
    /// The next revert or release waits for it, so one session's calls keep their order.
    pub fn release_preview_detached(&mut self) {
        let Some(preview) = self.preview.take() else {
            return;
        };
        let (done, released) = flume::bounded::<()>(0);
        smol::spawn(async move {
            release(preview.service.as_ref(), &preview.prepared).await;
            drop(done);
        })
        .detach();
        self.releasing = Some(released);
    }

    async fn released(&mut self) {
        if let Some(releasing) = self.releasing.take() {
            let _ = releasing.recv_async().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_providers::{ContentBlock, Message, Role};
    use test_case::test_case;

    use super::*;

    const MODEL: &str = "test/model";
    const CWD: &str = ".";
    const PROMPT: &str = "fix the build";
    const THOUGHT: &str = "reading";
    const REPLY: &str = "on it";
    const DONE: &str = "fixed";
    const FIRST_CALL: &str = "call-first";
    const SECOND_CALL: &str = "call-second";
    const UNKNOWN_CALL: &str = "call-missing";
    const INCOMPLETE: &str = "Tool result group is incomplete (1 unresolved tool calls)";

    #[test_case(true, [true, false] ; "runtimes_of_one_process_share_the_claim")]
    #[test_case(false, [true, true] ; "runtimes_of_two_processes_each_claim")]
    fn two_runtimes_never_double_claim_a_holder(one_process: bool, first: [bool; 2]) {
        let process = ChangeStores::default();
        let other = if one_process {
            process.bound(None)
        } else {
            ChangeStores::default()
        };
        let mut session = StoredSession::new(MODEL, CWD);

        let claimed = [process.bound(None), other].map(|stores| {
            SessionChanges::open(&mut session, None, &stores, &SnapshotsConfig::default()).first
        });

        assert_eq!(claimed, first);
    }

    fn call(id: &str) -> ContentBlock {
        ContentBlock::ToolUse {
            id: id.into(),
            name: "file_read".into(),
            input: serde_json::json!({}),
            thought_signature: None,
        }
    }

    fn result(id: &str) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: DONE.into(),
            is_error: false,
            output_ref: None,
        }
    }

    /// A prompt, a reply that thinks, writes and calls two tools at once, then the results the
    /// conversation got as `results` names them, and a closing reply once both came back.
    fn conversation(results: &[&str]) -> Vec<HistoryItem> {
        let mut messages = vec![
            Message::user(PROMPT.into()),
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::thinking(THOUGHT.into(), None),
                    ContentBlock::Text { text: REPLY.into() },
                    call(FIRST_CALL),
                    call(SECOND_CALL),
                ],
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: results.iter().map(|id| result(id)).collect(),
                ..Default::default()
            },
        ];
        if results.len() == 2 {
            messages.push(Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text { text: DONE.into() }],
                ..Default::default()
            });
        }
        crate::History::new(messages).into_items()
    }

    fn find(items: &[HistoryItem], matches: fn(&HistoryItemKind) -> bool) -> ItemId {
        items.iter().find(|item| matches(&item.kind)).unwrap().id
    }

    enum Kept {
        Nothing,
        Reply,
        Thought,
        BothResults,
    }

    #[test_case(|items| HistoryAnchor::Prompt { message: items[0].group_id }, Kept::Nothing ; "prompt")]
    #[test_case(|items| HistoryAnchor::Reply { message: items[1].group_id }, Kept::Reply ; "agent")]
    #[test_case(|items| HistoryAnchor::Thought { message: items[1].group_id, part: 0 }, Kept::Thought ; "thought_part")]
    #[test_case(|_| HistoryAnchor::ToolCall { call_id: FIRST_CALL.into() }, Kept::BothResults ; "tool_call")]
    fn a_revert_at_an_anchor_keeps_what_its_row_shows(
        anchor: fn(&[HistoryItem]) -> HistoryAnchor,
        kept: Kept,
    ) {
        let items = conversation(&[FIRST_CALL, SECOND_CALL]);
        let head = items.last().map(|item| item.id);

        let target = resolve_anchor_target(&items, head, &anchor(&items)).unwrap();

        let (expected, draft) = match kept {
            Kept::Nothing => (None, Some(PROMPT)),
            Kept::Reply => (
                Some(find(
                    &items,
                    |kind| matches!(kind, HistoryItemKind::AssistantText { text, .. } if text == REPLY),
                )),
                None,
            ),
            Kept::Thought => (
                Some(find(&items, |kind| {
                    matches!(kind, HistoryItemKind::Reasoning { .. })
                })),
                None,
            ),
            Kept::BothResults => (
                Some(find(
                    &items,
                    |kind| matches!(kind, HistoryItemKind::ToolResult { call_id, .. } if call_id == SECOND_CALL),
                )),
                None,
            ),
        };
        assert_eq!(target.head, expected);
        assert_eq!(target.draft.map(|(text, _)| text).as_deref(), draft);
    }

    /// A call goes back only to its own result with every result of its batch beside it.
    #[test_case(&[], FIRST_CALL, AnchorError::UnresolvedToolCall(FIRST_CALL.into()) ; "a_batch_with_no_results")]
    #[test_case(&[FIRST_CALL], SECOND_CALL, AnchorError::UnresolvedToolCall(SECOND_CALL.into()) ; "the_missing_member_of_a_batch")]
    #[test_case(&[FIRST_CALL], FIRST_CALL, AnchorError::Target(INCOMPLETE.into()) ; "a_call_beside_one_still_unresolved")]
    #[test_case(&[FIRST_CALL, SECOND_CALL], UNKNOWN_CALL, AnchorError::NoToolCall(UNKNOWN_CALL.into()) ; "a_call_the_conversation_lacks")]
    fn a_revert_at_a_call_it_cannot_go_back_to_is_refused(
        results: &[&str],
        call_id: &str,
        expected: AnchorError,
    ) {
        let items = conversation(results);
        let head = items.last().map(|item| item.id);
        let at = HistoryAnchor::ToolCall {
            call_id: call_id.into(),
        };

        assert_eq!(
            resolve_anchor_target(&items, head, &at).err(),
            Some(expected)
        );
    }
}
