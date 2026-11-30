use std::collections::{HashMap, HashSet};
use std::mem;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use crate::agent::shared_queue::PendingPrompt;
use crate::app::tasks::TaskOutcome;
use crate::chat::{
    CANCELLED_TEXT, Chat, DONE_TEXT, ERROR_TEXT, attach_card_decisions, decision_inserts,
    history_to_display, interleaved_history_to_display,
};
use crate::components::rewind_picker::RewindEntry;
use crate::components::session_picker::{OtherCheckout, SessionPickerAction, SessionRow};
use crate::components::session_relocation::SessionRelocationAction;
use crate::components::worktree_picker::{WorktreeAction, WorktreeOverview, WorktreeView};
use crate::components::{
    Action, DisplayMessage, DisplaySource, ForkDraft, ForkedSession, LoadedSession,
};
use crate::input_document::InputDraft;
use crate::loading_screen::{LoadPhase, LoadProgress};
use crate::repaint::{Dirty, Watch};
use caudra_agent::AgentEvent;
use caudra_agent::DoneReason;
use caudra_agent::Envelope;
use caudra_agent::GoalHandle;
use caudra_agent::HistorySnapshot;
use caudra_agent::agent::estimate_message_tokens;
use caudra_agent::context::ContextKey;
use caudra_agent::headless::RewindError;
use caudra_agent::notice::{Conversation, stored_notices};
use caudra_agent::peers::PeerSession;
use caudra_agent::permissions::PermissionManager;
use caudra_agent::recover_session_activity;
use caudra_agent::session::anchor::HistoryAnchor;
use caudra_agent::session::changes::{
    RestoreStep, RevertTarget, files_pending, resolve_anchor_target, resolve_revert_target,
};
use caudra_agent::session::control::{
    BEING_REMOVED, ClientState, ControlError, ControlReply, FORK_WHILE_CANCELLING, ForkInto,
    RecoveredQueue, RestoreOutcome, RestoreRefusal, Restored as RuntimeRestored, SessionCommand,
    SessionControl, TransitionReceipt,
};
pub(crate) use caudra_agent::session::persist::session_has_content;
use caudra_agent::session::persist::{SaveAcknowledgment, SessionRecord};
use caudra_agent::session::scheduler::WakeSuppression;
use caudra_agent::session::{RunningBuffers, SessionSnapshot};
use caudra_agent::session_fork::{
    BeforePrompt, ForkTarget, before_prompt, fork_title, forked_task_runs, history_output_ids,
    last_prompt,
};
use caudra_agent::types::LEARNING_EVENT_RUN_ID;
use caudra_agent::worktree::ClosePlan;
use caudra_config::Feature;
use caudra_providers::{
    AgentError, HistoryItem, HistoryItemKind, HistoryProjectionError, ImageSource, Model,
    TokenUsage, UserOrigin, active_history_items, project_messages,
};
use caudra_storage::engine_decisions::StoredEngineDecision;
use caudra_storage::id::{ItemId, MessageId, SessionId, SessionRef};
use caudra_storage::sessions::{
    SessionArrangement, SessionDatabase, SessionError, SessionLease, SessionLocation, SessionMeta,
    StoredImage, StoredMode, StoredPasteRange, StoredPlanTarget, StoredQueuedDraft, StoredSubagent,
    StoredSubagentOutcome, StoredSubagentTaskSpec, private_sessions,
};
use caudra_storage::worktrees::{self, CheckoutSessions};
use flume::{Receiver, TryRecvError};

use crate::AppSession;

use super::file_revert::SETTLE_FAILED;
use super::mode::PLAN_COPY_FAILED;
use super::permission_editor::{
    ConversationPermissions, GrantRow, PERMISSION_WORKER_BUSY, attach_session_permissions,
};
use super::session_state::SessionState;
use super::step::{Finish, Restore, Restored, Restoring, Step};
use super::{App, Mode, PendingInput, PlanState, RestoreMode, Status};

/// The shortest gap between two writes that carry only UI state.
const SOFT_SAVE_DELAY: Duration = Duration::from_millis(1000);
/// Below this many restored subagents a resume never pays for a thread.
const PARALLEL_RESTORE_MIN_CHATS: usize = 4;
const MAIN_CHAT: usize = 0;
const RENAME_USAGE: &str = "Usage: /rename <title>";
pub(crate) const REVERT_BUSY_MSG: &str = FORK_WHILE_CANCELLING;
pub(crate) const NOTHING_TO_FORK: &str = "Nothing to fork yet";
const REWIND_UNAVAILABLE: &str = "Selected turn is no longer available";

/// The session runtime that keeps a tab's client state in the session's record, what it was
/// last given, and when.
pub(crate) struct ClientStateSink {
    runtime: Arc<dyn SessionControl>,
    offered: Option<(ClientState, Instant)>,
}

impl ClientStateSink {
    pub(crate) fn new(runtime: Arc<dyn SessionControl>) -> Self {
        Self {
            runtime,
            offered: None,
        }
    }

    /// Client state is UI state only, and each save of it costs the runtime a write and an
    /// fsync, so a change reaches the runtime at most once per `soft_delay`, as the App's own
    /// writes of it do.
    fn offer(&mut self, mut state: ClientState, soft_delay: Duration) {
        self.keep_once_kept(&mut state);
        if let Some((offered, at)) = &self.offered
            && (*offered == state || at.elapsed() < soft_delay)
        {
            return;
        }
        self.send(state, ControlReply::ignored());
    }

    /// [`Self::offer`] at once, answered as [`Self::save`] is: `None` when the runtime holds
    /// `state` already.
    fn offer_answered(&mut self, mut state: ClientState) -> Option<SaveAcknowledgment> {
        self.keep_once_kept(&mut state);
        if self
            .offered
            .as_ref()
            .is_some_and(|(offered, _)| *offered == state)
        {
            return None;
        }
        Some(self.save(state))
    }

    /// Hands the runtime `state` at once, answered once a save holding it, and every save the
    /// runtime queued before it, is stored.
    fn save(&mut self, mut state: ClientState) -> SaveAcknowledgment {
        self.keep_once_kept(&mut state);
        let (reply, saved) = ControlReply::channel();
        self.send(state, reply);
        saved.into()
    }

    /// The runtime keeps the record for good once a state asked it to, so every later state
    /// says so too, and a checkpoint after a kept save is the state already sent.
    fn keep_once_kept(&self, state: &mut ClientState) {
        state.keeps_record |= self
            .offered
            .as_ref()
            .is_some_and(|(offered, _)| offered.keeps_record);
    }

    fn send(&mut self, state: ClientState, reply: ControlReply<()>) {
        let command = SessionCommand::SaveClientState {
            state: Box::new(state.clone()),
            reply,
        };
        if let Err(error) = self.runtime.request(command.into()) {
            tracing::warn!(%error, "the session runtime refused the tab's client state");
        }
        self.offered = Some((state, Instant::now()));
    }
}

fn stored_pastes(ranges: &[Range<usize>]) -> Vec<StoredPasteRange> {
    ranges
        .iter()
        .map(|range| StoredPasteRange {
            start: range.start,
            end: range.end,
        })
        .collect()
}

/// A fresh session to take a tab's place, and its lease once taken off
/// the event loop.
pub(crate) struct ResetReservation {
    pub(crate) session: Box<AppSession>,
    pub(crate) lease: ReservedLease,
}

/// The lease of a fresh session, taken off the event loop. One never read
/// is let go of off the loop too, whenever it comes.
pub(crate) struct ReservedLease(Receiver<Result<SessionLease, String>>);

impl ReservedLease {
    pub(crate) fn try_take(&self) -> Result<Result<SessionLease, String>, TryRecvError> {
        self.0.try_recv()
    }

    /// Whether the lease, or why it was not taken, has come.
    #[cfg(all(test, unix))]
    pub(crate) fn landed(&self) -> bool {
        !self.0.is_empty()
    }
}

impl Drop for ReservedLease {
    /// Letting go of a lease takes the lock every lease shares, which
    /// another process may hold, so a lease that came or is still coming
    /// is received and dropped on a thread of its own.
    fn drop(&mut self) {
        if self.0.is_disconnected() && self.0.is_empty() {
            return;
        }
        let unread = self.0.clone();
        smol::unblock(move || drop(unread.recv())).detach();
    }
}

/// A fresh session a reset may put in place, everything that could refuse
/// it already done, so the current session is shut down only once nothing
/// keeps it.
pub(crate) struct PreparedSessionReset {
    session: AppSession,
    lease: Arc<SessionLease>,
    permissions: Arc<PermissionManager>,
    conversation_permissions: ConversationPermissions,
    mode: Mode,
    saved: bool,
}

/// A stored session a load may put in place, checked and its permissions
/// forked, as [`PreparedSessionReset`] is for a fresh one.
pub(crate) struct PreparedLoad {
    session: AppSession,
    permissions: Arc<PermissionManager>,
    conversation_permissions: ConversationPermissions,
}

fn reserve_failed(error: SessionError) -> String {
    format!("Failed to reserve new session: {error}")
}

fn plan_target(plan: &PlanState) -> Option<StoredPlanTarget> {
    plan.path().map_or_else(
        || {
            plan.reference()
                .cloned()
                .map(|reference| StoredPlanTarget::PlanRef { reference })
        },
        |path| {
            Some(StoredPlanTarget::LocalPath {
                path: path.to_string_lossy().into_owned(),
            })
        },
    )
}

fn stored_subagent_outcome(outcome: Option<TaskOutcome>) -> StoredSubagentOutcome {
    match outcome {
        None | Some(TaskOutcome::Unknown) => StoredSubagentOutcome::Unknown,
        Some(TaskOutcome::Done) => StoredSubagentOutcome::Done,
        Some(TaskOutcome::Killed) => StoredSubagentOutcome::Killed,
        Some(TaskOutcome::Error) => StoredSubagentOutcome::Error,
    }
}

fn restored_subagent_outcome(outcome: StoredSubagentOutcome) -> (TaskOutcome, &'static str) {
    match outcome {
        StoredSubagentOutcome::Unknown => (TaskOutcome::Unknown, DONE_TEXT),
        StoredSubagentOutcome::Done => (TaskOutcome::Done, DONE_TEXT),
        StoredSubagentOutcome::Killed => (TaskOutcome::Killed, CANCELLED_TEXT),
        StoredSubagentOutcome::Error => (TaskOutcome::Error, ERROR_TEXT),
    }
}

/// What `App::checkpoint` last handed to the writer: which session, how far
/// along it was, and when. The id is part of it because a session swapped into
/// the tab starts its revisions back at zero and would otherwise look older
/// than the stamp left by the one it replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Sent {
    pub id: SessionId,
    pub revision: u64,
    pub content_revision: u64,
    pub at: Instant,
}

/// The producer snapshot `App::checkpoint` last merged, and the session's
/// messages revision the merge left behind.
///
/// The merge walks the whole history graph, and the event loop checkpoints
/// every frame, so an idle session would pay that walk ten times a second
/// forever. `ArcSwap` publishes a fresh `Arc` per mutation, which makes
/// pointer identity an exact "the producer added nothing" test, and holding
/// the `Arc` is what stops a later snapshot from landing on the same address.
/// The revision covers the other side: a rewind or a compaction moves the
/// session's own messages without the producer publishing anything. It is the
/// messages revision because a tool output or a usage record changes nothing
/// the merge reads, and in a long session each one used to cost a full walk.
pub(super) struct MergedHistory {
    snapshot: Arc<HistorySnapshot>,
    messages_revision: u64,
}

/// How many items `snapshot` shares with `merged` when it only appended to it:
/// the same run, strictly longer, and the same ids up to the old end. The ids
/// matter within one run too, since dropping a run marker and then appending
/// keeps the epoch while replacing the item the next one is parented on.
fn appended_len(merged: &HistorySnapshot, snapshot: &HistorySnapshot) -> Option<usize> {
    let known = merged.messages.len();
    let appended = merged.epoch == snapshot.epoch
        && known > 0
        && snapshot.messages.len() > known
        && merged
            .messages
            .iter()
            .zip(snapshot.messages.iter())
            .all(|(old, new)| old.id == new.id);
    appended.then_some(known)
}

/// Whether `envelope` comes from the session's own run, not a task or subagent's.
fn at_top_level(envelope: &Envelope) -> bool {
    envelope.subagent.is_none() && envelope.task.is_none()
}

impl App {
    pub(crate) fn has_content(&self) -> bool {
        session_has_content(&self.state.session, self.ui_config.default_mode)
    }

    /// The event loop runs this once per frame per session. It syncs whatever
    /// the session mirrors from live state, then writes only if a mutator
    /// really changed something. No dirty flags and no per-event save calls,
    /// so there is nothing left to forget.
    pub(crate) fn checkpoint(&mut self) {
        self.checkpoint_with(SOFT_SAVE_DELAY);
    }

    /// A checkpoint for the paths that get no later frame, so a draft typed a
    /// keystroke ago still reaches disk: shutdown, and swapping the session out
    /// from under the tab.
    pub(crate) fn checkpoint_now(&mut self) {
        self.checkpoint_with(Duration::ZERO);
    }

    pub(super) fn checkpoint_with(&mut self, soft_delay: Duration) {
        if self.update_record() {
            self.store_record(soft_delay);
        }
    }

    /// Hands the record, and the client state kept with it, to whoever writes it.
    fn store_record(&mut self, soft_delay: Duration) {
        self.send_record(soft_delay);
        self.offer_client_state(soft_delay);
    }

    /// Brings the session's record up to date with live state, as headless
    /// does before each save: the history merged, the runtime's meta kept,
    /// the UI's own fields built. `false` when a file revert the merge would
    /// settle failed to, leaving the record as it was.
    pub(super) fn update_record(&mut self) -> bool {
        let snapshot = self.shared_history.as_ref().map(|h| h.load_full());
        let mut meta = self.build_meta();
        if let Some(snapshot) = snapshot.filter(|snapshot| self.history_moved(snapshot)) {
            let appended = self.appended_since_merge(&snapshot);
            let added = appended.is_some() || {
                let known: HashSet<_> = self
                    .state
                    .session
                    .messages()
                    .iter()
                    .map(|item| item.id)
                    .collect();
                snapshot
                    .messages
                    .iter()
                    .any(|item| !known.contains(&item.id))
            };
            let sanitizer_only = added
                && match appended {
                    Some(known) => is_sanitizer_only_unavailable_extension(
                        &snapshot.messages[..known],
                        &snapshot.messages,
                    ),
                    None => {
                        crate::active_session_history(&self.state.session).is_ok_and(|active| {
                            is_sanitizer_only_unavailable_extension(&active, &snapshot.messages)
                        })
                    }
                };
            let actual_work_added = added && !sanitizer_only;
            let settles_file_revert = actual_work_added
                && !self.runtime_records_events()
                && meta.pending_revert.as_ref().is_some_and(files_pending);
            if settles_file_revert && let Err(error) = self.acknowledge_reverts() {
                self.status_bar.flash(format!("{SETTLE_FAILED}: {error}"));
                return false;
            }
            match self.merge_snapshot(&snapshot, appended) {
                Ok(()) => {
                    meta.history_head = snapshot.messages.last().map(|item| item.id);
                    if actual_work_added {
                        meta.pending_revert = None;
                    }
                    if added {
                        self.bind_main_chat_sources_to(&snapshot.messages);
                    }
                    // Only a merge that reached a consistent graph may be
                    // remembered. A failed one has to be retried, and its
                    // flash re-raised, on the next frame.
                    self.merged_history = Some(MergedHistory {
                        snapshot,
                        messages_revision: self.state.session.messages_revision(),
                    });
                }
                Err(error) => {
                    tracing::error!(%error, "refusing to checkpoint invalid history graph");
                    self.status_bar
                        .flash(format!("Failed to save session history: {error}"));
                }
            }
        }
        AppSession::checkpoint(&mut self.state.session, None, meta, self.state.token_usage);
        true
    }

    fn send_record(&mut self, soft_delay: Duration) {
        if !self.has_content() {
            // A published session is fenced against its own row, so the row
            // outlives whatever emptied the session.
            if self.conversation_permissions.is_published() {
                return;
            }
            // A draft typed and then deleted is already on disk, and a file with
            // nothing in it is a session the picker still offers to resume. Idle
            // only: submitting empties the draft a frame before the agent mirrors
            // the prompt back, and that gap is not an abandoned session.
            let id = self.state.session.id;
            if self.status == Status::Idle && self.last_sent.take_if(|last| last.id == id).is_some()
            {
                self.storage_writer.delete(id, |_| {});
            }
            return;
        }
        // A runtime that writes the record saves it, and the client state offered with it.
        let Some(writer) = &self.record_writer else {
            return;
        };
        let session = &self.state.session;
        let sent = Sent {
            id: session.id,
            revision: session.revision(),
            content_revision: session.content_revision(),
            at: Instant::now(),
        };
        if let Some(last) = &self.last_sent
            && last.id == sent.id
        {
            if last.revision == sent.revision {
                return;
            }
            // Only UI state moved: a keystroke in the draft, the queue or a
            // session rule. Each one costs a meta record plus an fsync, so they
            // land at most once per `soft_delay`, which bounds what a crash
            // takes with it. Anything the agent produced skips the wait.
            if last.content_revision == sent.content_revision && last.at.elapsed() < soft_delay {
                return;
            }
        }

        writer.send(Arc::clone(&self.state.session));
        self.last_sent = Some(sent);
    }

    /// A merge binds only the rows drawn by then, and the reply a run ends on
    /// is flushed when `Done` arrives, which can be after the merge that
    /// carried its item. No later merge adds anything, so the end of a run
    /// binds again against the history already merged. A history that is not
    /// merged yet is left to the checkpoint that merges it.
    pub(super) fn bind_main_chat_sources(&mut self) {
        let Some(snapshot) = self
            .merged_history
            .as_ref()
            .map(|merged| Arc::clone(&merged.snapshot))
        else {
            return;
        };
        self.bind_main_chat_sources_to(&snapshot.messages);
    }

    fn bind_main_chat_sources_to(&mut self, items: &[HistoryItem]) {
        let (messages, _) = history_to_display(
            items,
            self.state.session.tool_outputs(),
            &self.ui_config.tool_output_lines,
            self.ui_config.show_reminders,
            Path::new(&self.state.session.cwd),
        );
        self.main_chat().bind_sources(&messages);
    }

    /// The epoch the agent produced `event` in, taken in the order it sent
    /// its events: a compaction it reports carries it on from that event.
    pub(crate) fn produced_in(&mut self, event: &AgentEvent) -> u64 {
        if let AgentEvent::CompactionDone { rewrite_generation } = event {
            self.agent_rewrite_generation = *rewrite_generation;
        }
        self.agent_rewrite_generation
    }

    /// Drops the merge memo so the next checkpoint walks the graph again.
    /// Called wherever a different history is installed, which is the one
    /// thing pointer identity cannot notice on its own.
    pub(crate) fn forget_merged_history(&mut self) {
        self.merged_history = None;
    }

    /// Mirrors the boundary the session's loop opened in place: the runs
    /// before it are over, and the next one takes its id.
    pub(crate) fn mirror_boundary(&mut self, receipt: &TransitionReceipt) {
        self.run_id = receipt.boundary_run_id;
        self.run_id_issued = true;
        self.agent_first_run_id = receipt.boundary_run_id;
        self.agent_rewrite_generation = receipt.rewrite_generation;
        self.forget_merged_history();
        self.background_delivery.invalidate();
    }

    /// Takes in what `envelope` says about the session's runs before anything reads it. The tab
    /// calls it before its notifications read the event, and the app again as it reads it,
    /// which changes nothing the second time.
    pub(crate) fn follow_runs(&mut self, envelope: &mut Envelope) {
        self.follow_run_starts();
        self.follow_run_id(envelope);
        self.settle_cancelled_compaction(envelope);
    }

    /// Takes in the runs the session started, each before any event of it. A run the app did
    /// not start itself begins here as the app begins the runs it starts, whoever prompted it. A
    /// start below the app's current run is one the app already moved past.
    fn follow_run_starts(&mut self) {
        while let Some(run) = self
            .run_starts
            .as_ref()
            .and_then(|starts| starts.try_recv().ok())
        {
            self.last_run_start = self.last_run_start.max(Some(run.run_id));
            if !(self.run_id..LEARNING_EVENT_RUN_ID).contains(&run.run_id) {
                continue;
            }
            if let Some(started_by) = run.started_by.filter(|_| self.own_run != Some(run.run_id)) {
                self.begin_session_run(run.run_id, started_by);
            }
        }
    }

    /// Follows the run ids the session's runtime hands out: a top-level event of the run the
    /// app issued shows a run took that id, and one of a later run, which the session started
    /// on its own, makes that run the app's current one.
    fn follow_run_id(&mut self, envelope: &Envelope) {
        if at_top_level(envelope) && (self.run_id..LEARNING_EVENT_RUN_ID).contains(&envelope.run_id)
        {
            if self.run_id_issued || envelope.run_id != self.run_id {
                self.drop_remote_switch();
            }
            self.run_id = envelope.run_id;
            self.run_id_issued = false;
        }
    }

    /// Ends a compaction between runs that something other than the app called off on an error,
    /// as the tab always saw it end, so its notifications, automations and `TurnError` handlers
    /// see a failure rather than a stop the user asked for.
    fn settle_cancelled_compaction(&mut self, envelope: &mut Envelope) {
        if !at_top_level(envelope) || envelope.run_id != self.run_id {
            return;
        }
        let compacting = match self.heard_run {
            Some((run_id, compacting)) if run_id == envelope.run_id => compacting,
            _ => {
                let compacting = matches!(
                    envelope.event,
                    AgentEvent::Compacting | AgentEvent::QueueCompactStarted { .. }
                );
                self.heard_run = Some((envelope.run_id, compacting));
                compacting
            }
        };
        if compacting
            && matches!(
                envelope.event,
                AgentEvent::Done {
                    reason: DoneReason::Cancelled,
                    ..
                }
            )
        {
            envelope.event = AgentEvent::Error {
                message: AgentError::Cancelled.user_message(),
            };
        }
    }

    /// Whether either side of the history merge moved since the last one.
    ///
    /// Both comparisons are `u64`-cheap, which is the point: the merge they
    /// guard allocates a set of every message id, deep-clones the whole
    /// message vector and deep-compares it, and an idle session runs this ten
    /// times a second.
    pub(super) fn history_moved(&self, snapshot: &Arc<HistorySnapshot>) -> bool {
        self.merged_history.as_ref().is_none_or(|merged| {
            !Arc::ptr_eq(&merged.snapshot, snapshot)
                || merged.messages_revision != self.state.session.messages_revision()
        })
    }

    /// The fast path's starting point: how many items of `snapshot` the store
    /// already holds exactly as the last merge left them. That needs the
    /// producer to have only appended since, and the session to have kept its
    /// messages and its head, so the stored active chain is still the old
    /// snapshot.
    pub(super) fn appended_since_merge(&self, snapshot: &HistorySnapshot) -> Option<usize> {
        let session = &self.state.session;
        let merged = self.merged_history.as_ref().filter(|merged| {
            merged.messages_revision == session.messages_revision()
                && crate::session_history_head(session)
                    == merged.snapshot.messages.last().map(|item| item.id)
        })?;
        appended_len(&merged.snapshot, snapshot)
    }

    /// Brings the producer's snapshot into the stored graph, through the one
    /// merge headless saves with. The session is copied only for a change.
    fn merge_snapshot(
        &mut self,
        snapshot: &HistorySnapshot,
        appended: Option<usize>,
    ) -> Result<(), HistoryProjectionError> {
        if let Some(merge) = SessionRecord::new(&self.state.session).merge(snapshot, appended)? {
            merge.apply(self.state.session_mut(), snapshot);
        }
        Ok(())
    }

    /// Everything the session mirrors from live state, built field by field so
    /// a new `SessionMeta` field forces a decision here. Every frame calls it,
    /// so it stays cheap: an idle UI has an empty draft, queue and rule list,
    /// and an empty `Vec` does not allocate.
    fn build_meta(&self) -> SessionMeta {
        let state = &self.state;
        let peer = self
            .features
            .enabled(Feature::AgentMessaging)
            .then(|| PeerSession::lookup(state.session.id))
            .flatten();
        let ClientState {
            draft,
            draft_images,
            draft_pastes,
            unsent_steers,
            recovered_queue,
            mode,
            keeps_record: _,
        } = self.client_state();
        let queued = recovered_queue.unwrap_or_else(|| {
            let prompts = self.queue.pending_prompts();
            RecoveredQueue {
                prompts: prompts.iter().map(PendingPrompt::stored).collect(),
                admissions: prompts
                    .iter()
                    .map(PendingPrompt::stored_admission)
                    .collect(),
                together: self.queue.delivery() == caudra_agent::QueueDelivery::TogetherNextTurn,
            }
        });
        let mut meta = SessionMeta {
            system_prompt_profile: if state.system_prompt_profile_override {
                state.session.meta.system_prompt_profile.clone()
            } else {
                Some(state.system_prompt_profile_name.clone())
            },
            history_head: state.session.meta.history_head,
            pending_revert: state.session.meta.pending_revert.clone(),
            rewrite_generation: state.session.meta.rewrite_generation,
            mode: Some(mode.unwrap_or_else(|| state.mode.into())),
            execution_mode: Some(if self.execution_agent_mode().is_planning() {
                StoredMode::Plan
            } else {
                StoredMode::Build
            }),
            plan_path: state.plan.path().map(|p| p.to_string_lossy().into_owned()),
            plan_target: plan_target(&state.plan),
            plan_written: state.plan.is_ready(),
            structured_permission_rules: state.session.meta.structured_permission_rules.clone(),
            permission_generation: state.session.meta.permission_generation,
            context_size: state.context_size,
            turns: state.session.meta.turns,
            activity: state.session.meta.activity.clone(),
            input_draft: draft,
            input_draft_images: draft_images,
            input_draft_pastes: draft_pastes,
            queued_messages: queued.prompts,
            queued_message_admissions: queued.admissions,
            queued_messages_together: queued.together,
            held_queued_messages: self
                .queue
                .held_prompts()
                .map(|prompt| prompt.stored())
                .collect(),
            unsent_subagent_messages: unsent_steers,
            thinking: Some(state.thinking.clone().into()),
            fast: state.fast,
            // `SessionRecord::keep_runtime` fills these four and the automations.
            active_goal: None,
            goal_result: None,
            goal_continuation_limit: None,
            goal_log: None,
            autopilot: self.stored_autopilot(),
            automatic_wakes_suppressed: self.wakes_held()
                || peer.as_ref().is_some_and(PeerSession::wakes_suppressed),
            wakes_suppressed_reason: match self.automatic_wakes_suppressed {
                true => self.wakes_suppressed_reason.clone(),
                false => self.runtime_wakes.reason().map(str::to_owned),
            },
            permission_mode: self.permissions.persisted_mode(),
            peer_controls: peer
                .map(|peer| peer.controls())
                .or_else(|| state.session.meta.peer_controls.clone()),
            automations: state.session.meta.automations.clone(),
            unrecorded: state.session.meta.unrecorded.clone(),
            record_coverage: state.session.meta.record_coverage.clone(),
            open_run: state.session.meta.open_run.clone(),
            sheet_seen: state.session.meta.sheet_seen.clone(),
            drawing_seen: state.session.meta.drawing_seen.clone(),
        };
        SessionRecord::keep_runtime(&mut meta, &state.goal, self.automation_handle());
        if let Some(snapshot) = self.conversation_permissions.published() {
            let snapshot = snapshot.load();
            if let Err(error) = snapshot.apply_to_meta(state.session.id, &mut meta) {
                tracing::error!(%error, session_id = %state.session.id, "permission snapshot owner mismatch");
            }
        } else {
            meta.structured_permission_rules =
                self.permissions.structured_conversation_rules_snapshot();
        }
        meta
    }

    /// What this tab keeps that its session's runtime does not: the composer's draft, the
    /// guidance it has not sent a task yet, a mode it picked that no run has taken yet, and the
    /// prompts it recovered from a runtime that let them go.
    pub(crate) fn client_state(&self) -> ClientState {
        let draft = self.input_box.draft();
        ClientState {
            draft_pastes: stored_pastes(&draft.paste_ranges),
            draft: (!draft.is_empty()).then_some(draft.text),
            draft_images: self
                .input_box
                .pending_images()
                .iter()
                .map(StoredImage::from)
                .collect(),
            unsent_steers: self
                .unsent_subagent_steers
                .iter()
                .map(|(task_id, items)| {
                    (
                        task_id.clone(),
                        items
                            .iter()
                            .map(|item| StoredQueuedDraft {
                                text: item.draft.text.clone(),
                                paste_ranges: stored_pastes(&item.draft.paste_ranges),
                            })
                            .collect(),
                    )
                })
                .collect(),
            recovered_queue: (!self.recoverable_queue.is_empty()).then(|| RecoveredQueue {
                prompts: self
                    .recoverable_queue
                    .iter()
                    .map(PendingPrompt::stored)
                    .collect(),
                admissions: self
                    .recoverable_queue
                    .iter()
                    .map(PendingPrompt::stored_admission)
                    .collect(),
                together: self.recoverable_queue_together,
            }),
            mode: (self.state.mode != self.state.applied_mode).then(|| self.state.mode.into()),
            keeps_record: self.conversation_permissions.is_published(),
        }
    }

    /// Saves the session as it stands, answered once it is stored. A runtime that writes the
    /// record saves it with the tab's client state, behind every save it queued, since a write
    /// of the tab's own would collide with the runtime's. The tab waits on this save before it
    /// publishes, moves or hands the session off, so the record is stored whatever it holds
    /// and kept from then on, as the tab's own writer stores it. A tab joined to a session
    /// another host runs keeps nothing in its record, so its save is answered at once.
    pub(crate) fn save_answered(&mut self) -> SaveAcknowledgment {
        self.save_answered_as(Arc::clone(&self.state.session))
    }

    /// [`Self::save_answered`], with `session` what the tab's own writer saves. A runtime that
    /// writes the record saves its own, which took the change `session` holds already.
    pub(crate) fn save_answered_as(&mut self, session: Arc<AppSession>) -> SaveAcknowledgment {
        self.store_answered(session, true)
    }

    /// [`Self::save_answered`] with the client state a checkpoint offers: a runtime that drops
    /// an empty record drops this one.
    #[cfg(test)]
    pub(crate) fn offer_answered(&mut self) -> SaveAcknowledgment {
        self.store_answered(Arc::clone(&self.state.session), false)
    }

    /// The client state a checkpoint offers, handed to a runtime that writes the record at
    /// once and answered once stored: `None` when the runtime holds it already, or writes no
    /// record. An exit waits on it, since the runtime's last save takes the state offered last.
    pub(crate) fn offer_final_state(&mut self) -> Option<SaveAcknowledgment> {
        if !self.update_record() {
            return None;
        }
        let state = self.client_state();
        self.client_state_sink.as_mut()?.offer_answered(state)
    }

    fn store_answered(
        &mut self,
        session: Arc<AppSession>,
        keeps_record: bool,
    ) -> SaveAcknowledgment {
        if let Some(writer) = &self.record_writer {
            return writer.save_acked(session);
        }
        if !self.runtime_in_process {
            let (reply, answer) = ControlReply::channel();
            reply.send(Ok(()));
            return answer.into();
        }
        let mut state = self.client_state();
        state.keeps_record |= keeps_record;
        match &mut self.client_state_sink {
            Some(sink) => sink.save(state),
            None => ControlReply::<()>::channel().1.into(),
        }
    }

    /// Hands the session's runtime this tab's client state once it changed, when the runtime
    /// keeps it in the session's record.
    fn offer_client_state(&mut self, soft_delay: Duration) {
        if self.client_state_sink.is_none() {
            return;
        }
        let state = self.client_state();
        if let Some(sink) = &mut self.client_state_sink {
            sink.offer(state, soft_delay);
        }
    }

    pub(super) fn push_restored_subagent(
        &mut self,
        sa: StoredSubagent,
        display: Vec<DisplayMessage>,
        items: Vec<caudra_lua::RestoreItem>,
        (outcome, text): (TaskOutcome, &'static str),
    ) {
        self.chat_index
            .insert(sa.tool_use_id.clone(), self.chats.len());
        let mut chat = Chat::subagent(
            &sa.tool_use_id,
            sa.name,
            Path::new(&self.state.session.cwd),
            self.ui_config.clone(),
            self.lua_event_handle.clone(),
        );
        if let Some(parent_tool_use_id) = sa.parent_tool_use_id {
            if let Some(model) = &sa.model {
                self.main_chat()
                    .set_tool_model(&parent_tool_use_id, model, sa.thinking.as_deref());
            }
            chat.set_parent_tool_use_id(parent_tool_use_id);
        }
        chat.set_restore_channel(self.restore_event_tx.clone());
        chat.model_id = sa.model;
        chat.thinking = sa.thinking;
        chat.fast = sa.fast;
        chat.load_messages(display);
        chat.mark_finished(outcome, text);
        self.fire_restore_items(items);
        self.chats.push(chat);
    }

    pub(super) fn sync_subagents(&mut self) {
        let histories = self.state.session.subagent_messages();
        let roots: HashMap<&str, Option<String>> = self
            .state
            .session
            .subagents()
            .iter()
            .map(|subagent| {
                (
                    subagent.tool_use_id.as_str(),
                    subagent.root_tool_use_id.clone(),
                )
            })
            .collect();
        let subagents = self
            .chats
            .iter()
            .skip(1)
            .filter_map(|chat| {
                let task_id = chat.task_id()?;
                if !histories.contains_key(task_id.as_ref())
                    && !self.chat_index.contains_key(task_id.as_ref())
                {
                    return None;
                }
                Some(StoredSubagent {
                    tool_use_id: task_id.to_string(),
                    parent_tool_use_id: chat.parent_tool_use_id().map(ToString::to_string),
                    root_tool_use_id: roots.get(task_id.as_ref()).cloned().flatten(),
                    name: chat.name.clone(),
                    model: chat.model_id.clone(),
                    thinking: chat.thinking.clone(),
                    fast: chat.fast,
                    outcome: stored_subagent_outcome(chat.task_outcome()),
                })
            })
            .collect();
        self.state.session_mut().set_subagents(subagents);
    }

    pub(super) fn save_input_history(&self) {
        if let Err(e) = self.input_box.history().save(&self.storage) {
            tracing::warn!(error = %e, "input history save failed");
        }
    }

    pub(super) fn reset_ui_chrome(&mut self) {
        self.execution_mode = None;
        self.task_host = None;
        self.task_continuation = None;
        self.background_delivery.invalidate();
        self.task_interactions = super::tasks::TaskInteractions::default();
        self.automatic_wakes_suppressed = true;
        self.cancel_queue_edit();
        self.review.discard();
        self.chats.clear();
        let mut main = Chat::new(
            "Main".into(),
            Path::new(&self.state.session.cwd),
            self.ui_config.clone(),
            self.lua_event_handle.clone(),
        );
        main.set_restore_channel(self.restore_event_tx.clone());
        self.chats.push(main);
        self.active_chat = 0;
        self.chat_index.clear();
        self.subagent_controls.clear();
        self.unsent_subagent_steers.clear();
        self.parent_task_ids.clear();
        self.subagent_input_box.discard();
        self.subagent_input_task = None;
        self.subagent_drafts.clear();
        self.status = super::Status::Idle;
        self.clear_exit_request();
        self.queue.clear();
        self.queue.discard_held();
        self.task_queue_selection = None;
        self.task_queue_viewport = 0;
        self.queue_hits.clear();
        self.queue_cut_rows.clear();
        self.queue_mouse_down = None;
        self.queue_hover = None;
        self.todo_panel.reset();
        self.admission_hits.clear();
        self.admission_mouse_down = None;
        self.admission_hover = None;
        self.chord_hint_hit = None;
        self.chord_hint_down = None;
        self.chord_hint_hover = None;
        self.key_focus = super::KeyFocus::Composer;
        self.recoverable_queue.clear();
        self.recoverable_queue_together = false;
        self.drop_questions();
        self.close_all_overlays();
        self.discard_btw_threads();
        self.pending_input = PendingInput::None;
        self.cancelling_run = None;
        self.replacement_item = None;
        self.goal_replaces_run = false;
        self.status_bar.clear_flash();
        self.last_esc = None;
        self.last_exit = None;
        self.restoring = Arc::new(AtomicBool::new(false));
        self.plan_form.reset();
        self.autopilot_plan_escalation = None;
    }

    pub(crate) fn restore_display(&mut self) {
        let restore_started = Instant::now();
        self.queue.hold_next_restore();
        let restoring = Arc::new(AtomicBool::new(true));
        self.restoring = restoring.clone();

        // The transcript, not the request: a compaction leaves the turns it
        // summarized in the store, and this is the reader's only way back to
        // them. The subagent and tool-output reachability below reads the same
        // path on purpose, so a card drawn above the border keeps its output.
        let phase_started = Instant::now();
        let active_history = self.read_transcript();
        let transcript_elapsed = phase_started.elapsed();
        let phase_started = Instant::now();
        let decisions = self.stored_engine_decisions();
        let (display_msgs, restore_items) = self.main_display(&active_history, &decisions);
        let main_display_elapsed = phase_started.elapsed();
        let phase_started = Instant::now();
        let mut reachable_subagents = reachable_subagent_ids(
            &active_history,
            self.state.session.subagent_messages(),
            self.state.session.tool_outputs(),
            self.state.session.subagents(),
        );
        let legacy_fallback = reachable_subagents.is_empty();
        let mut active_calls = caudra_agent::history_tool_call_ids(&active_history);
        for task_id in &reachable_subagents {
            if let Some(history) = self.state.session.subagent_messages().get(task_id) {
                active_calls.extend(caudra_agent::history_tool_call_ids(history));
            }
        }
        reachable_subagents.extend(
            self.state
                .session
                .subagent_task_specs()
                .iter()
                .filter(|(task_id, spec)| {
                    if !spec.is_generic() {
                        return false;
                    }
                    let descriptor = self
                        .state
                        .session
                        .subagents()
                        .iter()
                        .find(|subagent| subagent.tool_use_id == **task_id);
                    descriptor.is_none()
                        || active_calls.contains(*task_id)
                        || descriptor
                            .and_then(|subagent| subagent.root_tool_use_id.as_ref())
                            .is_some_and(|root| active_calls.contains(root))
                })
                .map(|(task_id, _)| task_id.clone()),
        );
        if legacy_fallback {
            reachable_subagents.extend(
                self.state
                    .session
                    .subagent_messages()
                    .keys()
                    .filter(|task_id| {
                        !self
                            .state
                            .session
                            .subagent_task_specs()
                            .contains_key(*task_id)
                    })
                    .filter(|task_id| {
                        !self.state.session.subagents().iter().any(|subagent| {
                            subagent.tool_use_id.as_str() != task_id.as_str()
                                && subagent.parent_tool_use_id.as_ref() == Some(*task_id)
                        })
                    })
                    .cloned(),
            );
        }
        let mut subagent_versions =
            caudra_agent::active_task_history_versions_with_outputs(&active_history, |call_id| {
                self.state
                    .session
                    .tool_outputs()
                    .get(call_id)
                    .map(AsRef::as_ref)
            });
        for subagent in self.state.session.subagents() {
            if reachable_subagents.contains(&subagent.tool_use_id)
                && !subagent_versions.contains_key(&subagent.tool_use_id)
                && let Some(version_id) = &subagent.parent_tool_use_id
            {
                subagent_versions.insert(subagent.tool_use_id.clone(), version_id.clone());
            }
        }
        let reachability_elapsed = phase_started.elapsed();
        let phase_started = Instant::now();
        self.main_chat().load_messages(display_msgs);
        self.sync_todo_panel();
        let cost = self.state.cost;
        let subscription_cost = self.state.subscription_cost;
        let context_size = self.state.context_size;
        let main = self.main_chat();
        main.cost = cost;
        main.subscription_cost = subscription_cost;
        main.context_size = context_size;
        let draft = InputDraft {
            text: self
                .state
                .session
                .meta
                .input_draft
                .clone()
                .unwrap_or_default(),
            paste_ranges: self
                .state
                .session
                .meta
                .input_draft_pastes
                .iter()
                .map(|range| range.start..range.end)
                .collect(),
        };
        self.input_box.set_draft(draft);
        for image in &self.state.session.meta.input_draft_images {
            match ImageSource::try_from(image.clone()) {
                Ok(image) => self.input_box.attach_image(image),
                Err(error) => tracing::warn!(%error, "skipping stored draft image"),
            }
        }
        self.input_box.move_to_end();
        self.unsent_subagent_steers = self
            .state
            .session
            .meta
            .unsent_subagent_messages
            .iter()
            .map(|(task_id, items)| {
                (
                    task_id.clone(),
                    items
                        .iter()
                        .map(|item| super::PendingSteer {
                            id: caudra_agent::QueueItemId::new(),
                            text: item.text.clone(),
                            draft: InputDraft {
                                text: item.text.clone(),
                                paste_ranges: item
                                    .paste_ranges
                                    .iter()
                                    .map(|range| range.start..range.end)
                                    .collect(),
                            },
                        })
                        .collect(),
                )
            })
            .collect();

        self.fire_restore_items(restore_items);
        let installation_elapsed = phase_started.elapsed();
        let phase_started = Instant::now();

        // Read, not taken: the live chats below are the source `sync_subagents`
        // mirrors back, so emptying the session here would only make the next
        // checkpoint write the same list again.
        // A subagent reaches disk when it spawns but its transcript only when
        // it ends, so one without an entry here never got to finish: leftovers
        // from a kill mid-turn. It has nothing to show, and restoring it would
        // park a task no agent backs at the top of the picker, running forever.
        // `sync_subagents` below drops it for good.
        let restorable: Vec<_> = self
            .state
            .session
            .subagents()
            .iter()
            .filter(|subagent| reachable_subagents.contains(&subagent.tool_use_id))
            .filter_map(|subagent| {
                let version_id = subagent_versions
                    .get(&subagent.tool_use_id)
                    .unwrap_or(&subagent.tool_use_id);
                let messages = self.state.session.subagent_messages().get(version_id)?;
                Some((subagent.clone(), Arc::clone(messages)))
            })
            .collect();
        let rendered = render_subagent_displays(
            &restorable,
            &decisions,
            self.state.session.tool_outputs(),
            &self.ui_config.tool_output_lines,
            self.ui_config.show_reminders,
            Path::new(&self.state.session.cwd),
        );
        for ((sa, _), (display, items)) in restorable.into_iter().zip(rendered) {
            let finished = restored_subagent_outcome(sa.outcome);
            self.push_restored_subagent(sa, display, items, finished);
        }
        let subagent_display_elapsed = phase_started.elapsed();

        let phase_started = Instant::now();
        self.sync_subagents();
        let sync_elapsed = phase_started.elapsed();

        let eh = &self.lua_event_handle;
        if eh.is_disconnected() {
            self.restoring
                .store(false, std::sync::atomic::Ordering::Relaxed);
        } else {
            eh.send_restore_complete(restoring);
        }
        tracing::info!(
            session_id = %self.state.session.id,
            history_items = active_history.len(),
            restored_subagents = self.chats.len().saturating_sub(1),
            transcript_us = transcript_elapsed.as_micros() as u64,
            main_display_us = main_display_elapsed.as_micros() as u64,
            reachability_us = reachability_elapsed.as_micros() as u64,
            installation_us = installation_elapsed.as_micros() as u64,
            subagent_display_us = subagent_display_elapsed.as_micros() as u64,
            sync_us = sync_elapsed.as_micros() as u64,
            total_us = restore_started.elapsed().as_micros() as u64,
            "session display restored"
        );
    }

    /// Reloads the tab once its session cut the events the tab fell too far behind on: the
    /// transcript and each open task's from the session's live histories, then the live
    /// buffers, questions and permission prompts as `snapshot` has them.
    pub(crate) fn reload_after_cut(&mut self, snapshot: &SessionSnapshot) -> Vec<Action> {
        self.follow_run_starts();
        self.update_record();
        let active_history = self.read_transcript();
        let decisions = self.stored_engine_decisions();
        let (display_msgs, restore_items) = self.main_display(&active_history, &decisions);
        self.main_chat().reload_messages(display_msgs);
        self.fire_restore_items(restore_items);
        self.reload_open_tasks(&decisions);
        self.sync_todo_panel();
        self.runtime_wakes.clone_from(&snapshot.state.wakes);
        self.follow_running_buffers(&snapshot.state.running_buffers);
        self.reconcile_asks(&snapshot.state.pending_asks)
    }

    /// Shows each live buffer in `running` in the main chat or the task chat whose call
    /// writes it. A call the chat no longer runs takes none.
    fn follow_running_buffers(&mut self, running: &RunningBuffers) {
        for envelope in running.envelopes() {
            let chat = match &envelope.task {
                Some(task) => self.chat_for_task(&task.task_id),
                None => (envelope.subagent.is_none()).then_some(MAIN_CHAT),
            };
            if let Some(chat) = chat {
                let _ = self.chats[chat].handle_event(envelope.event, None);
            }
        }
    }

    /// Rebuilds the chat of each task still running from the transcript it commits to.
    fn reload_open_tasks(&mut self, decisions: &[StoredEngineDecision]) {
        let Some(store) = self.context_store.clone() else {
            return;
        };
        for index in 1..self.chats.len() {
            let chat = &self.chats[index];
            let Some(task_id) = chat.task_id().filter(|_| !chat.is_finished()).cloned() else {
                continue;
            };
            let Some(history) = store.live_history(&ContextKey::task(Arc::clone(&task_id))) else {
                continue;
            };
            let (display, restore_items) = subagent_display(
                &task_id,
                &history.load().messages,
                decisions,
                self.state.session.tool_outputs(),
                &self.ui_config.tool_output_lines,
                self.ui_config.show_reminders,
                Path::new(&self.state.session.cwd),
            );
            self.chats[index].reload_messages(display);
            self.fire_restore_items(restore_items);
        }
    }

    fn read_transcript(&mut self) -> Vec<HistoryItem> {
        crate::transcript_session_history(&self.state.session).unwrap_or_else(|error| {
            self.status_bar
                .flash(format!("Failed to read session history: {error}"));
            Vec::new()
        })
    }

    /// The main chat's rows for `active_history`, with its log and decision rows in place.
    fn main_display(
        &self,
        active_history: &[HistoryItem],
        decisions: &[StoredEngineDecision],
    ) -> (Vec<DisplayMessage>, Vec<caudra_lua::RestoreItem>) {
        let mut inserts: Vec<_> =
            stored_notices(&self.storage, self.state.session.id, active_history)
                .into_iter()
                .map(|stored| (stored.position, DisplayMessage::notice(stored.notice)))
                .collect();
        let restored = decision_inserts(
            active_history,
            decisions.iter().filter(|row| row.agent.is_none()),
        );
        inserts.extend(restored.rows);
        let (mut display_msgs, restore_items) = interleaved_history_to_display(
            active_history,
            self.state.session.tool_outputs(),
            &self.ui_config.tool_output_lines,
            self.ui_config.show_reminders,
            Conversation::Main,
            inserts,
            restored.turns,
            Path::new(&self.state.session.cwd),
        );
        attach_card_decisions(&mut display_msgs, restored.cards);
        (display_msgs, restore_items)
    }

    pub(super) fn fire_restore_items(&self, items: Vec<caudra_lua::RestoreItem>) {
        let Some(tx) = &self.restore_event_tx else {
            return;
        };
        let eh = &self.lua_event_handle;
        let theme_gen = crate::theme::generation();
        for mut item in items {
            item.theme_gen = Some(theme_gen);
            eh.request_restore(item, tx.clone());
        }
    }

    fn apply_stored_permission_mode(&self, meta: &SessionMeta) {
        self.permissions
            .set_session_mode(meta.permission_mode.clone());
    }

    /// Resume at process start: the agent was already spawned with this
    /// history, so no respawn follows and the restored queue must be
    /// flushed here.
    pub(crate) fn restore_resumed_session(&mut self) {
        self.runtime_wakes = WakeSuppression::restored(&self.state.session.meta);
        if !self.conversation_permissions.is_published() {
            self.permissions.load_structured_conversation_rules(
                self.state.session.meta.structured_permission_rules.clone(),
            );
        }
        self.apply_stored_permission_mode(&self.state.session.meta);
        self.restore_display();
        self.flush_restored_queue();
        for w in self.state.warnings.drain(..) {
            self.status_bar.flash(w);
        }
    }

    /// The one funnel for handing a history over. When the UI installs one the
    /// agent did not give it (rewind, load, new session), the mirror handle
    /// goes away in the same breath, so no later checkpoint can bring the
    /// agent's stale copy back. Only `open_session` hands a live mirror in.
    fn install_local_history(&mut self) -> LoadedSession {
        self.shared_history = None;
        self.merged_history = None;
        let messages = match crate::active_session_history(&self.state.session) {
            Ok(history) => history,
            Err(error) => {
                self.status_bar
                    .flash(format!("Failed to read session history: {error}"));
                Vec::new()
            }
        };
        LoadedSession {
            messages,
            model_spec: self.state.session.model.clone(),
        }
    }

    #[cfg(test)]
    pub(crate) fn reset_session(&mut self) -> Vec<Action> {
        self.try_reset_session().unwrap_or_else(|error| {
            self.flash(error);
            Vec::new()
        })
    }

    /// `/new` in place, as the tab's `replace_session` runs it.
    #[cfg(test)]
    pub(crate) fn try_reset_session(&mut self) -> Result<Vec<Action>, String> {
        let prepared = self.prepare_session_reset()?;
        self.deliver_btw_harness();
        self.commit_session_reset(prepared)
    }

    #[cfg(test)]
    pub(crate) fn reset_session_for_plan(&mut self) -> Result<Vec<Action>, String> {
        self.prepare_plan_reset()
            .and_then(|prepared| self.commit_plan_reset(prepared))
    }

    /// The fresh session the work of the plan runs in, refused as a run
    /// would be. It starts with its conversation permissions published.
    pub(crate) fn prepare_plan_reset(&self) -> Result<PreparedSessionReset, String> {
        self.check_run_admission()?;
        let mut prepared = self.prepare_session_reset()?;
        prepared.mode = Mode::Build;
        if matches!(
            prepared.conversation_permissions,
            ConversationPermissions::Pending
        ) {
            match attach_session_permissions(
                &self.storage,
                &self.storage_writer,
                GrantRow::Tab,
                &mut prepared.session,
                &prepared.permissions,
            ) {
                Ok(published) => prepared.conversation_permissions = published,
                Err(error) => {
                    self.discard_unstarted_session(prepared.session.id);
                    return Err(error);
                }
            }
        }
        Ok(prepared)
    }

    /// The plan goes with the work, so the session left behind is saved
    /// without it, and keeps it only if it is not left behind after all.
    pub(crate) fn commit_plan_reset(
        &mut self,
        prepared: PreparedSessionReset,
    ) -> Result<Vec<Action>, String> {
        let plan = mem::take(&mut self.state.plan);
        self.commit_session_reset(prepared)
            .inspect_err(|_| self.state.plan = plan)
    }

    pub(crate) fn discard_unstarted_session(&self, id: SessionId) {
        if let Err(error) = self.storage_writer.delete_sync(id) {
            tracing::warn!(%error, session_id = %id, "failed to discard unstarted session");
        }
    }

    pub(crate) fn prepare_session_reset(&self) -> Result<PreparedSessionReset, String> {
        let replacement = self.replacement_session()?;
        let private = private_sessions(&self.storage)
            .map_err(reserve_failed)?
            .contains(&self.state.session.id);
        let lease = SessionLease::acquire_private(&self.storage, replacement.id, private)
            .map_err(reserve_failed)?;
        Ok(self.prepared_reset(replacement, lease, false))
    }

    /// Starts reserving a fresh session to take this one's place, taking
    /// its lease off the event loop, so a lock held elsewhere holds up
    /// nothing here, and waiting for that lock `within` at most, so no
    /// thread is left waiting on it.
    pub(crate) fn reserve_reset(&self, within: Duration) -> Result<ResetReservation, String> {
        let session = self.replacement_session()?;
        let (sender, lease) = flume::bounded(1);
        let (storage, id) = (self.storage.clone(), session.id);
        smol::unblock(move || {
            let reserved = SessionLease::acquire_within(&storage, id, within);
            let _ = sender.send(reserved.map_err(reserve_failed));
        })
        .detach();
        Ok(ResetReservation {
            session: Box::new(session),
            lease: ReservedLease(lease),
        })
    }

    /// A reset onto `session`, reserved under `lease`, for a session saved
    /// a moment ago, which leaves it as stored rather than waiting on the
    /// storage writer again.
    pub(crate) fn prepare_reserved_reset(
        &self,
        session: AppSession,
        lease: SessionLease,
    ) -> PreparedSessionReset {
        self.prepared_reset(session, lease, true)
    }

    /// The fresh session a reset puts in place, refused while a change that
    /// a reset would cut short is under way.
    fn replacement_session(&self) -> Result<AppSession, String> {
        if self.being_removed {
            return Err(BEING_REMOVED.into());
        }
        if self.permission_mutation_pending() {
            return Err(PERMISSION_WORKER_BUSY.into());
        }
        if self.cancelling_run.is_some() {
            return Err(REVERT_BUSY_MSG.into());
        }
        Ok(self.state.session.workspace_binding().map_or_else(
            || AppSession::new(&self.state.session.model, &self.state.session.cwd),
            |binding| {
                AppSession::new_with_workspace(
                    &self.state.session.model,
                    &self.state.session.cwd,
                    binding.clone(),
                )
            },
        ))
    }

    fn prepared_reset(
        &self,
        session: AppSession,
        lease: SessionLease,
        saved: bool,
    ) -> PreparedSessionReset {
        PreparedSessionReset {
            permissions: Arc::new(self.permissions.fork_session(session.id)),
            session,
            lease: Arc::new(lease),
            conversation_permissions: self.conversation_permissions.deferred(),
            mode: self.state.mode,
            saved,
        }
    }

    pub(crate) fn commit_session_reset(
        &mut self,
        prepared: PreparedSessionReset,
    ) -> Result<Vec<Action>, String> {
        let retired = if prepared.saved {
            self.close_current_session();
            Ok(())
        } else {
            self.retire_current_session()
        };
        if let Err(error) = retired {
            if prepared.conversation_permissions.is_published() {
                self.discard_unstarted_session(prepared.session.id);
            }
            return Err(format!("Failed to retire current session: {error}"));
        }
        self.suspend_permission_editor();
        self.permissions = prepared.permissions;
        self.conversation_permissions = prepared.conversation_permissions;
        self.reset_ui_chrome();
        self.state.token_usage = TokenUsage::default();
        self.state.cost = None;
        self.state.subscription_cost = None;
        self.state.context_size = 0;
        self.state.goal = GoalHandle::default();
        self.goal_deferred = false;
        self.state.plan = PlanState::None;
        self.state.mode = prepared.mode;
        self.state.applied_mode = prepared.mode;
        self.permissions.set_session_mode(None);
        // Fire before the swap. A handler cleaning up after the session
        // that just ended needs its id, and the stamp always reads
        // whichever session is current.
        self.fire_session_autocmd("SessionReset", serde_json::json!({}));
        self.state.session = Arc::new(prepared.session);
        self.restore_autopilot(self.state.autopilot.limits());
        self.automatic_wakes_suppressed = false;
        self.wakes_suppressed_reason = None;
        self.runtime_wakes = WakeSuppression::restored(&self.state.session.meta);
        // After the swap: a remote plan document is filed under the session id
        // that will own it, and the retiring session must not be handed one.
        if self.state.mode == Mode::Plan {
            self.enter_plan();
        }
        self.bind_change_recorder();
        self.refresh_record_index();
        caudra_otel::emit::session_started(
            caudra_otel::emit::START_FRESH,
            Some(&self.state.session.id.to_string()),
        );
        self.install_local_history();
        Ok(vec![Action::NewSession(prepared.lease)])
    }

    pub(super) fn open_rewind_picker(&mut self) -> Vec<Action> {
        let history = match crate::active_session_history(&self.state.session) {
            Ok(history) => history,
            Err(error) => {
                self.status_bar
                    .flash(format!("Failed to read session history: {error}"));
                return vec![];
            }
        };
        match self.rewind_picker.open(&history) {
            Ok(()) => vec![],
            Err(msg) => {
                self.status_bar.flash(msg);
                vec![]
            }
        }
    }

    pub(crate) fn rewind_message(&self, entry: &RewindEntry) -> Result<MessageId, String> {
        let history = crate::active_session_history(&self.state.session)
            .map_err(|error| format!("Failed to read session history: {error}"))?;
        history
            .get(entry.turn_index)
            .map(|item| item.group_id)
            .ok_or_else(|| REWIND_UNAVAILABLE.into())
    }

    #[cfg(test)]
    pub(crate) fn rewind_to(&mut self, entry: RewindEntry) {
        match self.rewind_message(&entry) {
            Ok(message) => self.restore_natively(Restore::Rewind {
                message: Some(message),
            }),
            Err(error) => self.flash(error),
        }
    }

    fn rewind_prompt(&self, message: Option<MessageId>) -> Result<BeforePrompt, RewindError> {
        let history = crate::active_session_history(&self.state.session)?;
        let message = message
            .or_else(|| last_prompt(&history))
            .ok_or(RewindError::NoPrompt)?;
        before_prompt(&history, message).ok_or(RewindError::UnknownPrompt(message))
    }

    /// Reverts to `item_id` once the step it starts lands. A file revert previews first and
    /// runs when the same action is repeated; a conflict aborts both halves.
    pub fn revert_to(&mut self, item_id: ItemId, mode: RestoreMode) {
        self.restore_natively(Restore::Revert {
            at: item_id.into(),
            mode,
        });
    }

    pub fn unrevert(&mut self) {
        self.restore_natively(Restore::Unrevert);
    }

    fn restore_natively(&mut self, restore: Restore) {
        if let Some(Restoring {
            ended: Err(error), ..
        }) = self.start_restore(restore, Finish::Native)
        {
            self.flash(error.to_string());
        }
    }

    /// Starts `restore` on the change service off this thread, as the tab's step, or on the
    /// runtime that writes the session's record. Answers at once when it is refused before it
    /// starts.
    pub(crate) fn start_restore(&mut self, restore: Restore, finish: Finish) -> Option<Restoring> {
        let rewound = match restore {
            Restore::Rewind { message } => match self.rewind_prompt(message) {
                Ok(prompt) => Some(Box::new(prompt)),
                Err(error) => {
                    return Some(Restoring {
                        finish,
                        ended: Err(ControlError::Rewind(error)),
                    });
                }
            },
            Restore::Revert { .. } | Restore::Unrevert => None,
        };
        if self.is_reverting_blocked() {
            self.status_bar.flash(REVERT_BUSY_MSG.into());
            return Some(Restoring {
                finish,
                ended: Ok((RestoreOutcome::Refused(RestoreRefusal::Busy), Vec::new())),
            });
        }
        let unrevert = matches!(restore, Restore::Unrevert);
        if !unrevert {
            self.checkpoint_now();
        }
        let previous_head = crate::session_history_head(&self.state.session);
        if self.runtime_records_events() {
            return self.ask_runtime_to_restore(restore, previous_head, finish);
        }
        let target = match restore {
            Restore::Rewind { .. } => rewound
                .as_ref()
                .map(|prompt| (HistoryAnchor::from(prompt.first), RestoreMode::Conversation)),
            Restore::Revert { at, mode } => Some((at, mode)),
            Restore::Unrevert => None,
        };
        let mut changes = self.changes.detach();
        let mut session = AppSession::clone(&self.state.session);
        let workspace = self.workspace_session.clone();
        let config = self.snapshots_config;
        let (answer, restored) = flume::bounded(1);
        smol::spawn(async move {
            let step = match target {
                Some((at, mode)) => {
                    changes
                        .revert_session(&mut session, workspace.as_ref(), &at, mode, &config)
                        .await
                }
                None => {
                    changes
                        .unrevert_session(&mut session, workspace.as_ref())
                        .await
                }
            };
            let _ = answer.send(Box::new(Restored {
                changes,
                history_head: session.meta.history_head,
                pending_revert: session.meta.pending_revert,
                step,
            }));
        })
        .detach();
        self.step = Some(Step::Restore {
            previous_head,
            unrevert,
            rewound,
            finish,
            restored,
        });
        None
    }

    /// Takes up the restore the change service answered: its changes and conversation come
    /// back to the tab, which follows. `None` while no restore waits.
    pub(crate) fn restore_landed(&mut self, restored: Option<Box<Restored>>) -> Option<Restoring> {
        let Some(Step::Restore {
            previous_head,
            unrevert,
            rewound,
            finish,
            ..
        }) = self
            .step
            .take_if(|step| matches!(step, Step::Restore { .. }))
        else {
            return None;
        };
        let Some(restored) = restored else {
            return Some(Restoring {
                finish,
                ended: Err(ControlError::Closed),
            });
        };
        let Restored {
            changes,
            history_head,
            pending_revert,
            step,
        } = *restored;
        self.changes.rejoin(changes);
        self.state
            .session_mut()
            .set_conversation_state(history_head, pending_revert);
        let (outcome, actions) = self.finish_restore(step, previous_head, unrevert);
        let outcome = match (outcome, rewound) {
            (RestoreOutcome::Applied, Some(prompt)) => RestoreOutcome::Rewound(prompt),
            (outcome, _) => outcome,
        };
        Some(Restoring {
            finish,
            ended: Ok((outcome, actions)),
        })
    }

    /// Has the session's runtime run `restore` and store what it moved, as the tab's step.
    fn ask_runtime_to_restore(
        &mut self,
        restore: Restore,
        previous_head: Option<ItemId>,
        finish: Finish,
    ) -> Option<Restoring> {
        let unrevert = matches!(restore, Restore::Unrevert);
        let (reply, answered) = ControlReply::channel();
        let command = match restore {
            Restore::Rewind { message } => SessionCommand::Rewind { message, reply },
            Restore::Revert { at, mode } => SessionCommand::Revert { at, mode, reply },
            Restore::Unrevert => SessionCommand::Unrevert { reply },
        };
        let asked = self
            .session_runtime
            .as_ref()
            .ok_or(ControlError::Closed)
            .and_then(|runtime| runtime.request(command.into()));
        if let Err(error) = asked {
            return Some(Restoring {
                finish,
                ended: Err(error),
            });
        }
        self.step = Some(Step::RuntimeRestore {
            previous_head,
            unrevert,
            finish,
            answered,
            refused_by: None,
        });
        None
    }

    /// Takes up the restore the session's runtime answered, following the conversation where
    /// its `report` says the runtime left it. `None` while no such restore waits.
    pub(crate) fn runtime_restore_landed(
        &mut self,
        answered: Result<RuntimeRestored, ControlError>,
    ) -> Option<Restoring> {
        let Some(Step::RuntimeRestore {
            previous_head,
            unrevert,
            finish,
            refused_by,
            ..
        }) = self
            .step
            .take_if(|step| matches!(step, Step::RuntimeRestore { .. }))
        else {
            return None;
        };
        if let (
            Ok(RuntimeRestored {
                outcome: RestoreOutcome::Refused(RestoreRefusal::Busy),
                report: None,
            }),
            Some(session_id),
        ) = (&answered, refused_by)
        {
            return Some(Restoring {
                finish,
                ended: Err(ControlError::Busy { session_id }),
            });
        }
        let ended = answered.map(|RuntimeRestored { outcome, report }| match report {
            Some(report) => {
                self.state
                    .session_mut()
                    .set_conversation_state(report.history_head, report.pending_revert);
                let step = RestoreStep {
                    outcome,
                    notice: report.notice,
                    files_moved: report.files_moved,
                    conversation: report.conversation,
                };
                self.finish_restore(step, previous_head, unrevert)
            }
            None => {
                if outcome == RestoreOutcome::Refused(RestoreRefusal::Busy) {
                    self.status_bar.flash(REVERT_BUSY_MSG.into());
                }
                (outcome, Vec::new())
            }
        });
        Some(Restoring { finish, ended })
    }

    fn is_reverting_blocked(&self) -> bool {
        self.status == Status::Streaming || self.awaiting_input() || self.cancelling_run.is_some()
    }

    /// Saves what a revert or unrevert moved, takes the conversation where
    /// it goes, and tells the user. An unrevert saves the conversation at
    /// once, since nothing after it would.
    fn finish_restore(
        &mut self,
        step: RestoreStep,
        previous_head: Option<ItemId>,
        save_conversation: bool,
    ) -> (RestoreOutcome, Vec<Action>) {
        if step.files_moved {
            self.save_reverted_state();
        }
        let actions = step.conversation.map_or_else(Vec::new, |conversation| {
            self.state
                .session_mut()
                .set_conversation_state(conversation.head, conversation.pending);
            if save_conversation {
                self.update_context_for_head(previous_head);
                if let Err(error) = self.save_session_barrier() {
                    self.status_bar
                        .flash(format!("Failed to save the unreverted session: {error}"));
                }
                self.refresh_record_index();
                self.reset_ui_chrome();
                self.restore_display();
                self.input_box.discard();
                self.load_restored_history()
            } else {
                self.finish_conversation_restore(previous_head, conversation.draft)
            }
        });
        if let Some(notice) = step.notice {
            self.status_bar.flash(notice);
        }
        (step.outcome, actions)
    }

    pub fn revert_at(&mut self, source: DisplaySource, mode: RestoreMode) {
        self.revert_to(source_target_id(source), mode);
    }

    fn finish_conversation_restore(
        &mut self,
        previous_head: Option<ItemId>,
        draft: Option<(String, Vec<ImageSource>)>,
    ) -> Vec<Action> {
        self.update_context_for_head(previous_head);
        self.reset_ui_chrome();
        self.restore_display();
        self.input_box.discard();
        if let Some((text, images)) = draft {
            self.input_box.set_input(text);
            for image in images {
                self.input_box.attach_image(image);
            }
            self.input_box.buffer.move_to_end();
        }
        self.load_restored_history()
    }

    /// Hands the restored conversation to the session's runtime to take up, unless the
    /// runtime restored and stored it itself.
    fn load_restored_history(&mut self) -> Vec<Action> {
        if self.runtime_records_events() {
            self.checkpoint_now();
            return Vec::new();
        }
        let loaded = self.install_local_history();
        self.checkpoint_now();
        vec![Action::LoadSession(Box::new(loaded))]
    }

    /// Stores the session before the caller goes on, unless its runtime writes it.
    pub(super) fn save_session_barrier(&mut self) -> Result<(), String> {
        let Some(writer) = &self.record_writer else {
            return Ok(());
        };
        writer
            .save_sync(Arc::clone(&self.state.session))
            .map_err(|error| error.to_string())?;
        let session = &self.state.session;
        self.last_sent = Some(Sent {
            id: session.id,
            revision: session.revision(),
            content_revision: session.content_revision(),
            at: Instant::now(),
        });
        Ok(())
    }

    pub fn fork_at(&self, source: DisplaySource) -> Result<ForkedSession, String> {
        let current_head = crate::session_history_head(&self.state.session);
        let target = resolve_revert_target(
            self.state.session.messages(),
            current_head,
            source_target_id(source),
        )?;
        self.fork_to(target, None)
    }

    /// `/fork`: the whole visible conversation when idle, else everything
    /// before the prompt that started the running turn, with that prompt
    /// drafted into the child's composer.
    pub(super) fn fork_latest(&mut self) -> Vec<Action> {
        vec![Action::RequestFork(None)]
    }

    /// Forks into `into` when the caller reserved the session, else into a
    /// fresh one in this session's directory and workspace.
    pub(crate) fn control_fork(
        &mut self,
        at: Option<HistoryAnchor>,
        into: Option<ForkInto>,
    ) -> Result<ForkedSession, ControlError> {
        let messages = self.state.session.messages();
        let current_head = crate::session_history_head(&self.state.session);
        let target = match at {
            Some(at) => resolve_anchor_target(messages, current_head, &at)
                .map_err(|error| ControlError::Rewind(error.into()))?,
            None => {
                let item = if self.status == Status::Streaming || self.awaiting_input() {
                    crate::active_session_history(&self.state.session)
                        .ok()
                        .and_then(|history| {
                            history
                                .iter()
                                .rev()
                                .find(|item| starts_run(&item.kind))
                                .map(|item| item.id)
                        })
                } else {
                    current_head
                };
                let item = item.ok_or_else(|| ControlError::Failed(NOTHING_TO_FORK.into()))?;
                resolve_revert_target(messages, current_head, item).map_err(ControlError::Failed)?
            }
        };
        let mut forked = self.fork_to(target, into).map_err(ControlError::Failed)?;
        if let Some(draft) = &forked.draft {
            forked.session.meta.input_draft = Some(draft.text.clone());
            forked.session.meta.input_draft_images =
                draft.images.iter().map(StoredImage::from).collect();
        }
        self.storage_writer
            .save_sync(Arc::new(forked.session.clone()))
            .map_err(|error| ControlError::Failed(error.to_string()))?;
        Ok(forked)
    }

    /// Forks into what `target` keeps of the conversation.
    fn fork_to(
        &self,
        target: RevertTarget,
        into: Option<ForkInto>,
    ) -> Result<ForkedSession, String> {
        if self.cancelling_run.is_some() {
            return Err(REVERT_BUSY_MSG.into());
        }
        let ancestor = active_history_items(self.state.session.messages(), target.head)
            .map_err(|error| format!("Failed to read session history: {error}"))?;
        let ForkInto {
            session: fork,
            lease,
            place,
        } = match into {
            Some(into) => into,
            None => {
                let session = SessionRef::generate();
                let lease = SessionLease::acquire(&self.storage, session.id())
                    .map_err(|error| format!("Failed to reserve fork session: {error}"))?;
                ForkInto {
                    session,
                    lease: Arc::new(lease),
                    place: None,
                }
            }
        };
        let placed = ForkTarget::placed(&fork, &self.state.session, place.as_ref(), None);
        let mut child = placed.workspace_binding.map_or_else(
            || AppSession::new(&self.state.session.model, placed.cwd),
            |binding| {
                AppSession::new_with_workspace(
                    &self.state.session.model,
                    placed.cwd,
                    binding.clone(),
                )
            },
        );
        child.id = fork.id();
        child.meta = SessionMeta {
            system_prompt_profile: if self.state.system_prompt_profile_override {
                self.state.session.meta.system_prompt_profile.clone()
            } else {
                Some(self.state.system_prompt_profile_name.clone())
            },
            mode: Some(self.state.mode.into()),
            thinking: Some(self.state.thinking.clone().into()),
            fast: self.state.fast,
            permission_mode: Some(self.permissions.mode()),
            unrecorded: self.state.session.meta.unrecorded.clone(),
            record_coverage: self.state.session.meta.record_coverage.clone(),
            ..SessionMeta::default()
        };
        child.replace_messages(ancestor.clone());
        let kept_turns: HashSet<_> = ancestor.iter().map(|item| item.group_id).collect();
        for (prompt, totals) in self.state.session.turn_totals() {
            if kept_turns.contains(prompt) {
                child.set_turn_totals(*prompt, totals.clone());
            }
        }
        child.set_title(self.next_fork_title()?);

        let mut output_histories = vec![ancestor.as_slice()];
        let mut stored_tool_ids = all_tool_call_ids(&ancestor);
        let mut reachable = reachable_subagent_ids(
            &ancestor,
            self.state.session.subagent_messages(),
            self.state.session.tool_outputs(),
            self.state.session.subagents(),
        );
        let mut versions =
            caudra_agent::active_task_history_versions_with_outputs(&ancestor, |call_id| {
                self.state
                    .session
                    .tool_outputs()
                    .get(call_id)
                    .map(AsRef::as_ref)
            });
        reachable.extend(
            versions
                .iter()
                .filter(|(_, version_id)| {
                    self.state
                        .session
                        .subagent_messages()
                        .contains_key(*version_id)
                })
                .map(|(task_id, _)| task_id.clone()),
        );
        let legacy_fallback = reachable.is_empty()
            || ancestor.iter().any(|item| {
                matches!(
                    &item.kind,
                    HistoryItemKind::AssistantText {
                        retained_subagent_ids,
                        is_compaction_summary: true,
                        ..
                    } if retained_subagent_ids.is_empty()
                )
            });
        let mut active_calls = caudra_agent::history_tool_call_ids(&ancestor);
        for task_id in &reachable {
            if let Some(history) = self.state.session.subagent_messages().get(task_id) {
                active_calls.extend(caudra_agent::history_tool_call_ids(history));
            }
        }
        reachable.extend(
            self.state
                .session
                .subagent_task_specs()
                .iter()
                .filter(|(task_id, spec)| {
                    if !spec.is_generic() {
                        return false;
                    }
                    let descriptor = self
                        .state
                        .session
                        .subagents()
                        .iter()
                        .find(|subagent| subagent.tool_use_id == **task_id);
                    descriptor.is_none()
                        || active_calls.contains(*task_id)
                        || descriptor
                            .and_then(|subagent| subagent.root_tool_use_id.as_ref())
                            .is_some_and(|root| active_calls.contains(root))
                })
                .map(|(task_id, _)| task_id.clone()),
        );
        if legacy_fallback {
            reachable.extend(
                self.state
                    .session
                    .subagent_messages()
                    .keys()
                    .filter(|task_id| {
                        !self
                            .state
                            .session
                            .subagent_task_specs()
                            .contains_key(*task_id)
                    })
                    .cloned(),
            );
        }
        for subagent in self.state.session.subagents() {
            if reachable.contains(&subagent.tool_use_id)
                && !versions.contains_key(&subagent.tool_use_id)
                && let Some(version_id) = &subagent.parent_tool_use_id
            {
                versions.insert(subagent.tool_use_id.clone(), version_id.clone());
            }
        }
        let version_ids: HashSet<&str> = versions
            .iter()
            .filter_map(|(task_id, version_id)| {
                (task_id != version_id
                    && self
                        .state
                        .session
                        .subagent_messages()
                        .contains_key(version_id))
                .then_some(version_id.as_str())
            })
            .collect();
        for task_id in reachable
            .iter()
            .filter(|task_id| !version_ids.contains(task_id.as_str()))
        {
            let version_id = versions.get(task_id).unwrap_or(task_id);
            let Some(history) = self.state.session.subagent_messages().get(version_id) else {
                continue;
            };
            output_histories.push(history);
            stored_tool_ids.extend(all_tool_call_ids(history));
            child.set_subagent_history(
                task_id.clone(),
                history.to_vec(),
                self.state
                    .session
                    .subagent_task_specs()
                    .get(task_id)
                    .cloned(),
            );
            if version_id != task_id {
                child.set_subagent_history(
                    version_id.clone(),
                    history.to_vec(),
                    Some(StoredSubagentTaskSpec::version()),
                );
            }
        }
        for tool_id in &stored_tool_ids {
            if let Some(record) = self.state.session.tool_records().get(tool_id) {
                child.amend_tool_record(tool_id, |kept| kept.clone_from(record));
            }
            if let Some(output) = self.state.session.tool_outputs().get(tool_id) {
                child.insert_tool_output(tool_id.clone(), output.as_ref().clone());
            }
        }
        child.set_subagents(
            self.state
                .session
                .subagents()
                .iter()
                .filter(|subagent| reachable.contains(&subagent.tool_use_id))
                .cloned()
                .collect(),
        );
        let source = self.state.session.id;
        child.copy_background_tasks_from(
            source,
            forked_task_runs(&self.storage, source, &reachable, &stored_tool_ids)
                .map_err(|error| format!("Failed to read the session's tasks: {error}"))?,
        );
        child.meta.activity = Some(recover_session_activity(&child));

        child.copy_saved_outputs_from(self.state.session.id, history_output_ids(output_histories));

        let (plan, warning) = match self.copy_plan(child.id) {
            Ok(plan) => (plan, None),
            Err(error) => (
                PlanState::None,
                Some(format!("{PLAN_COPY_FAILED}: {error}")),
            ),
        };
        child.meta.plan_path = plan.path().map(|path| path.to_string_lossy().into_owned());
        child.meta.plan_target = plan_target(&plan);
        child.meta.plan_written = plan.is_ready();

        self.hold_records_for(child.id);

        Ok(ForkedSession {
            session: child,
            lease,
            draft: target
                .draft
                .map(|(text, images)| ForkDraft { text, images }),
            warning,
        })
    }

    fn next_fork_title(&self) -> Result<String, String> {
        let sessions = if self.workspace_session.is_some() {
            let binding = self
                .state
                .session
                .workspace_binding()
                .ok_or_else(|| "Remote session workspace identity is unavailable".to_owned())?;
            SessionDatabase::open_state(&self.storage)
                .and_then(|database| database.list_for_workspace(binding))
        } else {
            AppSession::list(&self.state.session.cwd, &self.storage)
        }
        .map_err(|error| format!("Failed to number fork: {error}"))?;
        Ok(fork_title(
            &self.state.session.title,
            sessions.iter().map(|session| session.title.as_str()),
        ))
    }

    fn update_context_for_head(&mut self, previous_head: Option<ItemId>) {
        let previous = history_tokens(self.state.session.messages(), previous_head);
        let baseline = self.state.context_size.saturating_sub(previous);
        let current = crate::active_session_history(&self.state.session)
            .and_then(|history| project_messages(&history))
            .map(|messages| estimate_message_tokens(&messages))
            .unwrap_or_default();
        self.state.context_size = if current == 0 { 0 } else { baseline + current };
    }

    /// A load in place, as the tab's `replace_session` runs it.
    #[cfg(test)]
    pub(crate) fn apply_loaded_session(
        &mut self,
        session: AppSession,
        fallback_model: &Model,
    ) -> Result<LoadedSession, String> {
        let prepared = self.prepare_load(session, LoadProgress::SILENT)?;
        self.deliver_btw_harness();
        self.commit_load(prepared, fallback_model, LoadProgress::SILENT)
    }

    pub(crate) fn prepare_load(
        &self,
        mut session: AppSession,
        progress: LoadProgress<'_>,
    ) -> Result<PreparedLoad, String> {
        if self.permission_mutation_pending() {
            return Err(PERMISSION_WORKER_BUSY.into());
        }
        self.features
            .require_source(session.workspace_binding())
            .map_err(|disabled| disabled.to_string())?;
        if self.workspace_session.is_none() {
            caudra_storage::workspace_binding::StoredWorkspaceBinding::validate_resume(
                session.workspace_binding(),
                None,
            )
            .map_err(|error| error.to_string())?;
        }
        let remote_binding = self
            .workspace_session
            .as_ref()
            .map(|workspace| {
                let binding =
                    caudra_storage::workspace_binding::StoredWorkspaceBinding::new_with_cursor(
                        workspace.binding().clone(),
                        workspace.cursor().clone(),
                        session
                            .workspace_binding()
                            .and_then(|binding| binding.cursor_label().map(str::to_owned)),
                    )
                    .map_err(|error| format!("Remote workspace identity is invalid: {error}"))?;
                if session
                    .workspace_binding()
                    .is_none_or(|stored| !stored.exact_scope_eq(&binding))
                {
                    return Err("Session belongs to a different remote workspace cursor".to_owned());
                }
                Ok(binding)
            })
            .transpose()?;
        if let Some(binding) = remote_binding {
            session
                .replace_workspace_cursor(binding)
                .map_err(|error| error.to_string())?;
        }
        progress.phase(LoadPhase::Permissions);
        let permissions = Arc::new(self.permissions.fork_session(session.id));
        // A loaded session that holds nothing owns no row worth publishing
        // against, so it waits for its first run like a fresh one.
        let conversation_permissions = match self.conversation_permissions.deferred() {
            ConversationPermissions::Pending
                if session_has_content(&session, self.ui_config.default_mode) =>
            {
                attach_session_permissions(
                    &self.storage,
                    &self.storage_writer,
                    GrantRow::Tab,
                    &mut session,
                    &permissions,
                )?
            }
            deferred => {
                permissions.load_structured_conversation_rules(
                    session.meta.structured_permission_rules.clone(),
                );
                deferred
            }
        };
        Ok(PreparedLoad {
            session,
            permissions,
            conversation_permissions,
        })
    }

    pub(crate) fn commit_load(
        &mut self,
        prepared: PreparedLoad,
        fallback_model: &Model,
        progress: LoadProgress<'_>,
    ) -> Result<LoadedSession, String> {
        let PreparedLoad {
            session,
            permissions,
            conversation_permissions,
        } = prepared;
        let kept_suppression =
            session.id == self.state.session.id && self.automatic_wakes_suppressed;
        let kept_reason = kept_suppression
            .then(|| self.wakes_suppressed_reason.clone())
            .flatten();
        self.retire_current_session()
            .map_err(|error| format!("Failed to retire current session: {error}"))?;
        self.suspend_permission_editor();
        self.permissions = permissions;
        self.conversation_permissions = conversation_permissions;
        self.apply_stored_permission_mode(&session.meta);
        let autopilot_limits = self.state.autopilot.limits();
        self.state = SessionState::from_session(
            session,
            fallback_model,
            &self.storage,
            &self.model_policy,
            self.ui_config.default_mode.into(),
        );
        self.restore_autopilot(autopilot_limits);
        let coverage = self.state.session.meta.record_coverage.clone();
        let first = self.bind_change_recorder();
        let covered_anew = self.state.session.meta.record_coverage != coverage;
        if !self.runtime_records_events() {
            self.reconcile_loaded_session(first, covered_anew);
        }
        self.refresh_record_index();
        self.reconcile_plan_target();
        for w in self.state.warnings.drain(..) {
            self.status_bar.flash(w);
        }
        self.reset_ui_chrome();
        self.automatic_wakes_suppressed = kept_suppression;
        self.wakes_suppressed_reason = kept_reason;
        self.runtime_wakes = WakeSuppression::restored(&self.state.session.meta);
        progress.phase(LoadPhase::Transcript);
        self.restore_display();

        self.request_pattern_suggestions();
        Ok(self.install_local_history())
    }

    /// Leaves the session for another. One with nothing in it is deleted, and its runtime is
    /// handed no client state first: that save could land after the delete and write the row
    /// back, failing the delete.
    fn retire_current_session(&mut self) -> Result<(), caudra_storage::sessions::SessionError> {
        self.leave_current_session();
        let current = self.update_record();
        if !self.has_content() {
            return self.storage_writer.delete_sync(self.state.session.id);
        }
        if current {
            self.store_record(Duration::ZERO);
        }
        self.record_writer.as_ref().map_or(Ok(()), |writer| {
            writer.save_sync(Arc::clone(&self.state.session))
        })
    }

    fn close_current_session(&mut self) {
        self.leave_current_session();
        self.checkpoint_now();
    }

    fn leave_current_session(&mut self) {
        self.release_revert_confirmation();
        self.close_extract();
        self.discard_btw_threads();
        self.flush_goal_log();
    }

    #[cfg(test)]
    pub(crate) fn load_session(&mut self, session_id: SessionId) -> Vec<Action> {
        let session = match crate::load_app_session(session_id, &self.storage) {
            Ok(s) => s,
            Err(e) => {
                self.status_bar
                    .flash(format!("Failed to load session: {e}"));
                return vec![];
            }
        };
        match self.apply_loaded_session(session, &self.state.model.clone()) {
            Ok(loaded) => vec![Action::LoadSession(Box::new(loaded))],
            Err(error) => {
                self.status_bar.flash(error);
                Vec::new()
            }
        }
    }
}

fn starts_run(kind: &HistoryItemKind) -> bool {
    matches!(
        kind,
        HistoryItemKind::User {
            origin: UserOrigin::Turn | UserOrigin::Observation,
            ..
        }
    )
}

pub(crate) fn source_target_id(source: DisplaySource) -> ItemId {
    match source {
        DisplaySource::User(id)
        | DisplaySource::AssistantText(id)
        | DisplaySource::Reasoning(id)
        | DisplaySource::ToolResult(id) => id,
        DisplaySource::ToolCall { id, result_id } => result_id.unwrap_or(id),
    }
}

/// The rows of the chat of task `task_id`, whose transcript is `messages`, with the decision
/// rows made for it.
fn subagent_display(
    task_id: &str,
    messages: &[HistoryItem],
    decisions: &[StoredEngineDecision],
    tool_outputs: &HashMap<String, Arc<caudra_agent::ToolOutput>>,
    tool_output_lines: &caudra_config::ToolOutputLines,
    show_reminders: bool,
    root: &Path,
) -> (Vec<DisplayMessage>, Vec<caudra_lua::RestoreItem>) {
    let rows = decisions
        .iter()
        .filter(|row| row.agent.as_deref() == Some(task_id));
    let restored = decision_inserts(messages, rows);
    let (mut display, restore) = interleaved_history_to_display(
        messages,
        tool_outputs,
        tool_output_lines,
        show_reminders,
        Conversation::Task,
        restored.rows,
        restored.turns,
        root,
    );
    attach_card_decisions(&mut display, restored.cards);
    (display, restore)
}

/// Renders each restored subagent's transcript on its own core. The work is
/// per-chat, independent, and reads nothing but shared state, and a long-lived
/// session carries enough subagents that doing it serially is the largest
/// remaining cost of a resume. Each gets the decision rows made for it.
pub(super) fn render_subagent_displays(
    restorable: &[(StoredSubagent, Arc<Vec<HistoryItem>>)],
    decisions: &[StoredEngineDecision],
    tool_outputs: &HashMap<String, Arc<caudra_agent::ToolOutput>>,
    tool_output_lines: &caudra_config::ToolOutputLines,
    show_reminders: bool,
    root: &Path,
) -> Vec<(Vec<DisplayMessage>, Vec<caudra_lua::RestoreItem>)> {
    let render = |(subagent, messages): &(StoredSubagent, Arc<Vec<HistoryItem>>)| {
        subagent_display(
            &subagent.tool_use_id,
            messages,
            decisions,
            tool_outputs,
            tool_output_lines,
            show_reminders,
            root,
        )
    };
    let workers = restore_workers(restorable.len());
    if workers == 1 {
        return restorable.iter().map(render).collect();
    }
    let chunk = restorable.len().div_ceil(workers);
    std::thread::scope(|scope| {
        let handles: Vec<_> = restorable
            .chunks(chunk)
            .map(|chunk| scope.spawn(move || chunk.iter().map(render).collect::<Vec<_>>()))
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|payload| std::panic::resume_unwind(payload))
            })
            .collect::<Vec<_>>()
    })
}

fn restore_workers(chats: usize) -> usize {
    if chats < PARALLEL_RESTORE_MIN_CHATS {
        return 1;
    }
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .min(chats.div_ceil(PARALLEL_RESTORE_MIN_CHATS))
}

fn tool_call_ids(items: &[HistoryItem]) -> HashSet<String> {
    let mut ids = HashSet::new();
    for item in items {
        match &item.kind {
            HistoryItemKind::ToolCall { call_id, name, .. }
                if caudra_agent::tools::is_container_tool(name) =>
            {
                ids.insert(call_id.clone());
            }
            HistoryItemKind::AssistantText {
                retained_subagent_ids,
                ..
            } => ids.extend(retained_subagent_ids.iter().cloned()),
            _ => {}
        }
    }
    ids
}

fn all_tool_call_ids(items: &[HistoryItem]) -> HashSet<String> {
    items
        .iter()
        .filter_map(|item| match &item.kind {
            HistoryItemKind::ToolCall { call_id, .. } => Some(call_id.clone()),
            _ => None,
        })
        .collect()
}

pub(crate) fn reachable_subagent_ids(
    items: &[HistoryItem],
    histories: &HashMap<String, Arc<Vec<HistoryItem>>>,
    tool_outputs: &HashMap<String, Arc<caudra_agent::ToolOutput>>,
    subagents: &[StoredSubagent],
) -> HashSet<String> {
    let mut children_by_parent: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut children_by_root: HashMap<&str, Vec<&str>> = HashMap::new();
    for subagent in subagents {
        if let Some(parent) = &subagent.parent_tool_use_id {
            children_by_parent
                .entry(parent)
                .or_default()
                .push(&subagent.tool_use_id);
        }
        if let Some(root) = &subagent.root_tool_use_id {
            children_by_root
                .entry(root)
                .or_default()
                .push(&subagent.tool_use_id);
        }
    }
    let mut reachable = tool_call_ids(items);
    reachable.extend(
        caudra_agent::active_task_history_versions_with_outputs(items, |call_id| {
            tool_outputs.get(call_id).map(AsRef::as_ref)
        })
        .into_keys(),
    );
    let mut pending: Vec<_> = reachable.iter().cloned().map(|id| (id, false)).collect();
    pending.extend(
        caudra_agent::history_tool_call_ids(items)
            .into_iter()
            .map(|id| (id, true)),
    );
    while let Some((task_id, is_active_call)) = pending.pop() {
        let children = children_by_parent.remove(task_id.as_str());
        let rooted = if is_active_call {
            children_by_root.remove(task_id.as_str())
        } else {
            None
        };
        for child in children
            .into_iter()
            .flatten()
            .chain(rooted.into_iter().flatten())
        {
            if reachable.insert(child.to_owned()) {
                pending.push((child.to_owned(), false));
            }
        }
        if is_active_call {
            continue;
        }
        if let Some(history) = histories.get(&task_id) {
            let mut discovered = tool_call_ids(history);
            discovered.extend(
                caudra_agent::active_task_history_versions_with_outputs(history, |call_id| {
                    tool_outputs.get(call_id).map(AsRef::as_ref)
                })
                .into_keys(),
            );
            for id in discovered {
                if reachable.insert(id.clone()) {
                    pending.push((id, false));
                }
            }
            pending.extend(
                caudra_agent::history_tool_call_ids(history)
                    .into_iter()
                    .map(|id| (id, true)),
            );
        }
    }
    reachable
}

fn is_sanitizer_only_unavailable_extension(
    original: &[HistoryItem],
    candidate: &[HistoryItem],
) -> bool {
    let Some(last) = original.last() else {
        return false;
    };
    if candidate.len() <= original.len() {
        return false;
    }

    let call_group_id = last.group_id;
    let mut call_ids: HashSet<_> = original
        .iter()
        .rev()
        .take_while(|item| item.group_id == call_group_id)
        .filter_map(|item| match &item.kind {
            HistoryItemKind::ToolCall { call_id, .. } => Some(call_id.as_str()),
            _ => None,
        })
        .collect();
    if call_ids.is_empty() {
        return false;
    }

    let additions = &candidate[original.len()..];
    let result_group_id = additions[0].group_id;
    additions.iter().all(|item| {
        item.group_id == result_group_id
            && matches!(
                &item.kind,
                HistoryItemKind::ToolResult {
                    call_id,
                    content,
                    is_error: true,
                    images,
                    ..
                } if content == caudra_agent::UNAVAILABLE_RESULT
                    && images.is_empty()
                    && call_ids.remove(call_id.as_str())
            )
    }) && call_ids.is_empty()
        // Last because it deep-compares the whole chain, and the additions
        // rule out nearly every append on their own.
        && candidate.starts_with(original)
}

fn history_tokens(items: &[HistoryItem], head: Option<ItemId>) -> u32 {
    let Ok(history) = active_history_items(items, head) else {
        return 0;
    };
    let messages = project_messages(&history)
        .or_else(|_| caudra_agent::History::restored(history).map(caudra_agent::History::into_vec));
    messages
        .map(|messages| estimate_message_tokens(&messages))
        .unwrap_or_default()
}

/// The picker merges two sources: sessions this process has open (which the
/// event loop publishes, and only it can see) and everything else on disk.
/// Live rows win, because a session mid-turn has state the store has not
/// caught up with yet.
impl App {
    pub(super) fn sessions_browse(&mut self) -> Vec<Action> {
        self.move_back_from_removed_worktrees();
        let rows = self.session_rows();
        // Both halves are read here, so both watches start from what the
        // picker is already showing rather than reporting their own birth as
        // an arrival and rebuilding the list on the very next tick.
        self.stored_session_generation = self.storage_writer.generation();
        self.live_session_watch = Watch::seeded(self.live_sessions.load_full());
        self.session_picker.open(rows, now_secs());
        Vec::new()
    }

    /// Both halves are polled, because each moves on its own: renaming or
    /// deleting a session the event loop has not got open touches only the
    /// store, and the writer thread is what finishes it, so the picker used
    /// to keep showing a row that no longer existed.
    pub(crate) fn refresh_session_picker(&mut self) -> Dirty {
        if !self.session_picker.is_open() {
            return Dirty::NO;
        }
        let generation = self.storage_writer.generation();
        // `|` never short-circuits: the live watch must poll either way, or it
        // reports the arrival it missed on some later, unrelated tick.
        let changed = self.live_session_watch.poll(self.live_sessions.load_full())
            | Dirty::from(generation != self.stored_session_generation);
        self.stored_session_generation = generation;
        if changed == Dirty::NO {
            return Dirty::NO;
        }
        let rows = self.session_rows();
        self.session_picker.refresh(rows, now_secs());
        Dirty::YES
    }

    pub(super) fn handle_session_picker_action(
        &mut self,
        action: SessionPickerAction,
    ) -> Vec<Action> {
        match action {
            SessionPickerAction::Consumed | SessionPickerAction::Closed => Vec::new(),
            SessionPickerAction::Copy(text) => {
                self.copy_to_clipboard(&text);
                Vec::new()
            }
            SessionPickerAction::Focus(id) => vec![Action::FocusSession(id)],
            SessionPickerAction::FocusElsewhere { id, cwd } => {
                vec![Action::OpenSessionElsewhere { id, cwd }]
            }
            SessionPickerAction::Delete(id) => vec![Action::DeleteSession(id)],
            SessionPickerAction::Rename { id, title } => {
                vec![Action::SetSessionTitle { id, title }]
            }
            SessionPickerAction::Generate(id) => vec![Action::GenerateSessionTitle(id)],
            SessionPickerAction::New => vec![Action::RequestNewSession],
            SessionPickerAction::MoveCurrent => vec![Action::OpenSessionRelocation {
                bulk: false,
                destination: None,
            }],
            SessionPickerAction::MigrateDirectory => vec![Action::OpenSessionRelocation {
                bulk: true,
                destination: None,
            }],
        }
    }

    pub(crate) fn open_session_relocation(
        &mut self,
        locations: Vec<SessionLocation>,
        bulk: bool,
        destination: Option<String>,
        other_open_count: usize,
    ) {
        self.session_relocation_picker.open(
            self.state.session.id,
            self.state.session.cwd.clone(),
            locations,
            bulk,
            destination,
            other_open_count,
        );
    }

    pub(super) fn handle_session_relocation_action(
        &mut self,
        action: SessionRelocationAction,
    ) -> Vec<Action> {
        match action {
            SessionRelocationAction::Consumed | SessionRelocationAction::Closed => Vec::new(),
            SessionRelocationAction::Copy(text) => {
                self.copy_to_clipboard(&text);
                Vec::new()
            }
            SessionRelocationAction::Confirm(request, donor) => {
                vec![Action::RelocateSessions { request, donor }]
            }
        }
    }

    pub(crate) fn open_worktrees(&mut self, overview: WorktreeOverview, view: WorktreeView) {
        self.worktree_picker.open(overview, view);
    }

    pub(crate) fn show_worktree_removal(
        &mut self,
        root: PathBuf,
        dirty: bool,
        close: Result<ClosePlan, String>,
    ) {
        self.worktree_picker.show_removal(root, dirty, close);
    }

    pub(super) fn handle_worktree_action(&mut self, action: WorktreeAction) -> Vec<Action> {
        match action {
            WorktreeAction::Consumed | WorktreeAction::Closed => Vec::new(),
            WorktreeAction::Copy(text) => {
                self.copy_to_clipboard(&text);
                Vec::new()
            }
            WorktreeAction::Refresh => vec![Action::OpenWorktrees(WorktreeView::List)],
            WorktreeAction::Open(root) => vec![Action::OpenWorktree(root)],
            WorktreeAction::InspectRemoval(root) => vec![Action::InspectWorktreeRemoval(root)],
            WorktreeAction::Run(request) => vec![Action::RunWorktree(request)],
        }
    }

    pub(super) fn rename_session(&mut self, args: &str) -> Vec<Action> {
        let title = args.trim();
        if title.is_empty() {
            self.flash(RENAME_USAGE.into());
            return Vec::new();
        }
        vec![Action::SetSessionTitle {
            id: self.state.session.id,
            title: title.to_owned(),
        }]
    }

    /// Catches a worktree removed while Caudra runs, so its sessions are
    /// listed where they now live.
    pub(crate) fn move_back_from_removed_worktrees(&mut self) {
        if self.workspace_session.is_some() {
            return;
        }
        match worktrees::reconcile(&self.storage, Path::new(&self.state.session.cwd)) {
            Ok(moved) if moved.is_empty() => {}
            Ok(moved) => self.flash(
                moved
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; "),
            ),
            Err(error) => {
                tracing::warn!(%error, "failed to move sessions back from removed worktrees");
            }
        }
    }

    fn session_rows(&self) -> Vec<SessionRow> {
        let live = self.live_sessions.load();
        let seen: HashSet<SessionId> = live.iter().map(|row| row.id).collect();
        let stored = if self.workspace_session.is_some() {
            let Some(binding) = self.state.session.workspace_binding() else {
                tracing::warn!("failed to list remote sessions without a workspace identity");
                return live.iter().cloned().collect();
            };
            SessionDatabase::open_state(&self.storage)
                .and_then(|database| database.list_for_workspace_identity(binding))
        } else {
            AppSession::list(&self.state.session.cwd, &self.storage)
        }
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "failed to list stored sessions");
            Vec::new()
        });
        let elsewhere = if self.workspace_session.is_some() {
            Vec::new()
        } else {
            self.other_checkout_rows(&seen)
        };
        let mut arrangements = SessionDatabase::open_state(&self.storage)
            .and_then(|database| database.arrangements())
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "failed to read which sessions are pinned or archived");
                HashMap::new()
            });
        live.iter()
            .cloned()
            .chain(
                stored
                    .into_iter()
                    .filter(|summary| !seen.contains(&summary.id))
                    .map(|summary| SessionRow {
                        id: summary.id,
                        title: summary.title,
                        updated_at: summary.updated_at,
                        activity: None,
                        focused: false,
                        checkout: None,
                        arrangement: SessionArrangement::default(),
                    }),
            )
            .chain(elsewhere)
            .map(|row| SessionRow {
                arrangement: arrangements.remove(&row.id).unwrap_or_default(),
                ..row
            })
            .collect()
    }

    fn other_checkout_rows(&self, seen: &HashSet<SessionId>) -> Vec<SessionRow> {
        worktrees::sibling_sessions(&self.storage, Path::new(&self.state.session.cwd))
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "failed to list sessions of other checkouts");
                Vec::new()
            })
            .into_iter()
            .flat_map(
                |CheckoutSessions {
                     root,
                     branch,
                     sessions,
                     ..
                 }| {
                    sessions.into_iter().map(move |session| SessionRow {
                        id: session.id,
                        title: session.title,
                        updated_at: session.updated_at,
                        activity: None,
                        focused: false,
                        checkout: Some(OtherCheckout {
                            root: root.clone(),
                            branch: branch.clone(),
                            cwd: PathBuf::from(session.cwd),
                        }),
                        arrangement: SessionArrangement::default(),
                    })
                },
            )
            .filter(|row| !seen.contains(&row.id))
            .collect()
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[cfg(test)]
mod tests {
    use super::{ClientStateSink, appended_len, reachable_subagent_ids, tool_call_ids};
    use caudra_agent::session::control::{
        ClientState, ControlCapabilities, SessionCommand, SessionController, SessionRequest,
    };
    use caudra_agent::{HistorySnapshot, ToolOutput};
    use caudra_providers::{ContentBlock, HistoryItem, Message, Role, expand_message};
    use caudra_storage::sessions::{StoredSubagent, StoredSubagentOutcome};
    use serde_json::{Value, json};
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use test_case::test_case;

    const MERGED_LEN: usize = 2;
    const DRAFT: &str = "a draft typed after the kept save";
    const ONLY_CLIENT_STATE: &str = "the sink sends the runtime only client state";
    const REDUNDANT_SAVE: &str =
        "a checkpoint equal to the kept save but for the keep must not send another save";
    const RECORD_DROPPED: &str = "every state after a kept save must keep the record";
    const APPENDED_LEN_MSG: &str =
        "only a same-run extension of the merged ids may skip the full merge";
    const CHAIN_LENGTH: usize = 128;
    const SCALING_SIZES: [usize; 3] = [1_000, 2_000, 4_000];

    fn call_history(call_id: &str, name: &str, input: Value) -> Vec<HistoryItem> {
        expand_message(
            &Message {
                role: Role::Assistant,
                content: vec![ContentBlock::tool_use(call_id, name, input)],
                ..Default::default()
            },
            None,
        )
    }

    fn subagent(id: &str, parent: Option<&str>, root: Option<&str>) -> StoredSubagent {
        StoredSubagent {
            tool_use_id: id.into(),
            parent_tool_use_id: parent.map(str::to_owned),
            root_tool_use_id: root.map(str::to_owned),
            name: id.into(),
            model: None,
            thinking: None,
            fast: false,
            outcome: StoredSubagentOutcome::Done,
        }
    }

    fn id_set(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    fn parent_chain(len: usize) -> Vec<StoredSubagent> {
        (0..len)
            .map(|index| {
                let parent = if index == 0 {
                    "launch".into()
                } else {
                    format!("task-{}", index - 1)
                };
                subagent(&format!("task-{index}"), Some(&parent), None)
            })
            .collect()
    }

    #[test_case(false; "forward_order")]
    #[test_case(true; "reverse_order")]
    fn reachability_follows_parent_chains_in_any_order(reverse: bool) {
        let items = call_history("launch", "task", json!({}));
        let mut subagents = parent_chain(CHAIN_LENGTH);
        let mut expected: HashSet<_> = subagents.iter().map(|sa| sa.tool_use_id.clone()).collect();
        expected.insert("launch".into());
        subagents.push(subagent("orphan", Some("missing"), None));
        if reverse {
            subagents.reverse();
        }
        let histories = HashMap::from([(
            "orphan".into(),
            Arc::new(call_history("hidden", "task", json!({}))),
        )]);
        let outputs = HashMap::new();
        assert_eq!(
            reachable_subagent_ids(&items, &histories, &outputs, &subagents),
            expected
        );
        assert_eq!(
            scanned_reachable_subagent_ids(&items, &histories, &outputs, &subagents),
            expected
        );
    }

    #[test_case("shell"; "non_container_call")]
    #[test_case("task"; "container_call")]
    fn reachability_distinguishes_active_roots_from_reachable_parents(name: &str) {
        let items = call_history("launch", name, json!({}));
        let subagents = [
            subagent("parent-child", Some("launch"), None),
            subagent("root-child", None, Some("launch")),
            subagent("descendant", Some("parent-child"), None),
            subagent("inactive-root", None, Some("parent-child")),
            subagent("disconnected", None, None),
        ];
        let mut expected = id_set(&["parent-child", "root-child", "descendant"]);
        if name == "task" {
            expected.insert("launch".into());
        }
        assert_eq!(
            reachable_subagent_ids(&items, &HashMap::new(), &HashMap::new(), &subagents),
            expected
        );
    }

    #[test_case(false; "inactive_reachable_root")]
    #[test_case(true; "root_activated_by_descendant_history")]
    fn reachability_activates_non_container_calls_discovered_inside_children(activate: bool) {
        let items = call_history("launch", "task", json!({}));
        let subagents = [
            subagent("late", Some("launch"), None),
            subagent("root-child", None, Some("late")),
            subagent("parent-child", Some("nested-shell"), None),
            subagent("nested-root-child", None, Some("nested-shell")),
        ];
        let mut histories = HashMap::from([
            (
                "late".into(),
                Arc::new(call_history("discoverer", "task", json!({}))),
            ),
            (
                "discoverer".into(),
                Arc::new(call_history("nested-shell", "shell", json!({}))),
            ),
        ]);
        let mut expected = id_set(&[
            "launch",
            "late",
            "discoverer",
            "parent-child",
            "nested-root-child",
        ]);
        if activate {
            Arc::make_mut(histories.get_mut("discoverer").unwrap()).extend(call_history(
                "late",
                "shell",
                json!({}),
            ));
            expected.insert("root-child".into());
        }
        assert_eq!(
            reachable_subagent_ids(&items, &histories, &HashMap::new(), &subagents),
            expected
        );
    }

    #[test_case(false; "descriptor_cycles")]
    #[test_case(true; "descriptor_and_history_cycles")]
    fn reachability_terminates_cycles_without_visiting_disconnected_histories(history_cycle: bool) {
        let items = call_history("a", "task", json!({}));
        let subagents = [
            subagent("a", Some("c"), None),
            subagent("b", Some("a"), Some("a")),
            subagent("c", Some("b"), None),
            subagent("x", Some("y"), None),
            subagent("y", Some("x"), None),
            subagent("self", Some("self"), Some("self")),
        ];
        let mut histories = HashMap::from([(
            "x".into(),
            Arc::new(call_history("hidden", "task", json!({}))),
        )]);
        if history_cycle {
            histories.insert("a".into(), Arc::new(call_history("b", "task", json!({}))));
            histories.insert("b".into(), Arc::new(call_history("a", "task", json!({}))));
        }
        assert_eq!(
            reachable_subagent_ids(&items, &histories, &HashMap::new(), &subagents),
            id_set(&["a", "b", "c"])
        );
    }

    #[test_case(false; "retained_in_main_history")]
    #[test_case(true; "retained_in_child_history")]
    fn reachability_preserves_compaction_retained_ids(nested: bool) {
        let retained = expand_message(
            &Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: "summary".into(),
                }],
                retained_subagent_ids: vec!["retained".into()],
                is_compaction_summary: true,
                ..Default::default()
            },
            None,
        );
        let subagents = [subagent("root-child", None, Some("retained"))];
        let mut histories = HashMap::from([(
            "retained".into(),
            Arc::new(call_history("tail", "task", json!({}))),
        )]);
        let mut expected = id_set(&["retained", "root-child", "tail"]);
        let items = if nested {
            histories.insert("launch".into(), Arc::new(retained));
            expected.insert("launch".into());
            call_history("launch", "task", json!({}))
        } else {
            retained
        };
        assert_eq!(
            reachable_subagent_ids(&items, &histories, &HashMap::new(), &subagents),
            expected
        );
    }

    #[test_case("task", false; "task_input")]
    #[test_case("task", true; "typed_task_output")]
    #[test_case("batch", true; "typed_batch_output")]
    fn reachability_preserves_stable_task_ids_from_child_history_versions(name: &str, typed: bool) {
        let items = call_history("launch", "task", json!({}));
        let histories = HashMap::from([
            (
                "launch".into(),
                Arc::new(call_history(
                    "version",
                    name,
                    json!({"task_id": if typed { "stale" } else { "stable" }}),
                )),
            ),
            (
                "stable".into(),
                Arc::new(call_history("tail", "task", json!({}))),
            ),
        ]);
        let mut outputs = HashMap::new();
        if typed {
            let card = json!({"Tasks": [{
                "task_id": "stable", "call_id": "version", "invocation_id": "runtime",
                "root_call_id": "launch", "label": "task", "state": "succeeded", "mode": "build",
                "background": true, "generation": 1, "created_at": 0, "updated_at": 0,
                "result": null, "result_preview": null, "result_truncated": false,
                "reports": [], "reports_truncated": false
            }]});
            let output = if name == "batch" {
                json!({"Batch": {"entries": [{"tool": "task", "summary": "task", "status": "Success", "output": card}], "text": ""}})
            } else {
                card
            };
            outputs.insert(
                "version".into(),
                Arc::new(serde_json::from_value(output).unwrap()),
            );
        }
        assert_eq!(
            reachable_subagent_ids(&items, &histories, &outputs, &[]),
            id_set(&["launch", "version", "stable", "tail"])
        );
    }

    fn scanned_reachable_subagent_ids(
        items: &[HistoryItem],
        histories: &HashMap<String, Arc<Vec<HistoryItem>>>,
        tool_outputs: &HashMap<String, Arc<ToolOutput>>,
        subagents: &[StoredSubagent],
    ) -> HashSet<String> {
        let discover = |history: &[HistoryItem]| {
            let mut ids = tool_call_ids(history);
            ids.extend(
                caudra_agent::active_task_history_versions_with_outputs(history, |id| {
                    tool_outputs.get(id).map(AsRef::as_ref)
                })
                .into_keys(),
            );
            ids
        };
        let mut reachable = discover(items);
        let mut active_calls = caudra_agent::history_tool_call_ids(items);
        let mut pending: Vec<_> = reachable.iter().cloned().collect();
        loop {
            for subagent in subagents {
                let linked = subagent.parent_tool_use_id.as_ref().is_some_and(|parent| {
                    reachable.contains(parent) || active_calls.contains(parent)
                }) || subagent
                    .root_tool_use_id
                    .as_ref()
                    .is_some_and(|root| active_calls.contains(root));
                if linked && reachable.insert(subagent.tool_use_id.clone()) {
                    pending.push(subagent.tool_use_id.clone());
                }
            }
            let Some(task_id) = pending.pop() else {
                break;
            };
            if let Some(history) = histories.get(&task_id) {
                for id in discover(history) {
                    if reachable.insert(id.clone()) {
                        pending.push(id);
                    }
                }
                active_calls.extend(caudra_agent::history_tool_call_ids(history));
            }
        }
        reachable
    }

    #[test_case(false; "forward_chain")]
    #[test_case(true; "reverse_chain")]
    #[ignore = "manual reachability scaling comparison"]
    fn reachability_scaling(reverse: bool) {
        let items = call_history("launch", "task", json!({}));
        let histories = HashMap::new();
        let outputs = HashMap::new();
        for size in SCALING_SIZES {
            let mut subagents = parent_chain(size);
            if reverse {
                subagents.reverse();
            }
            let started = Instant::now();
            let reference =
                scanned_reachable_subagent_ids(&items, &histories, &outputs, &subagents);
            let scanned = started.elapsed();
            let started = Instant::now();
            let indexed = reachable_subagent_ids(&items, &histories, &outputs, &subagents);
            let elapsed = started.elapsed();
            assert_eq!(indexed, reference);
            assert_eq!(indexed.len(), size + 1);
            eprintln!(
                "reachability size={size} reverse={reverse} scanned={scanned:?} indexed={elapsed:?}"
            );
        }
    }

    /// `turns` more prompts chained onto `items`, the way a producer appends.
    fn with_turns(items: &[HistoryItem], turns: usize) -> Vec<HistoryItem> {
        let mut items = items.to_vec();
        for turn in 0..turns {
            let parent = items.last().map(|item| item.id);
            items.extend(expand_message(&Message::user(turn.to_string()), parent));
        }
        items
    }

    fn same_run(merged: &HistorySnapshot, messages: Vec<HistoryItem>) -> HistorySnapshot {
        HistorySnapshot {
            epoch: merged.epoch,
            messages: Arc::new(messages),
            rewrite_generation: merged.rewrite_generation,
            archived: Arc::default(),
        }
    }

    #[test_case(MERGED_LEN, |merged| same_run(merged, with_turns(&merged.messages, 1)), Some(MERGED_LEN) ; "a_pure_append")]
    #[test_case(MERGED_LEN, |merged| HistorySnapshot::new(with_turns(&merged.messages, 1)), None ; "another_run")]
    #[test_case(MERGED_LEN, |merged| same_run(merged, merged.messages[..1].to_vec()), None ; "a_shorter_run")]
    #[test_case(MERGED_LEN, |merged| same_run(merged, merged.messages.to_vec()), None ; "the_same_length")]
    #[test_case(0, |merged| same_run(merged, with_turns(&[], 1)), None ; "nothing_merged_yet")]
    #[test_case(MERGED_LEN, |merged| same_run(merged, with_turns(&merged.messages[..1], 2)), None ; "a_replaced_boundary")]
    fn only_an_append_to_the_merged_run_skips_the_full_merge(
        merged_len: usize,
        candidate: fn(&HistorySnapshot) -> HistorySnapshot,
        expected: Option<usize>,
    ) {
        let merged = HistorySnapshot::new(with_turns(&[], merged_len));
        assert_eq!(
            appended_len(&merged, &candidate(&merged)),
            expected,
            "{APPENDED_LEN_MSG}"
        );
    }

    #[test]
    fn a_checkpoint_after_a_kept_save_sends_nothing_new_and_keeps_the_record() {
        let (control, requests) = SessionController::channel(ControlCapabilities::all());
        let mut sink = ClientStateSink::new(Arc::new(control));
        drop(sink.save(ClientState {
            keeps_record: true,
            ..ClientState::default()
        }));

        sink.offer(ClientState::default(), Duration::ZERO);
        sink.offer(
            ClientState {
                draft: Some(DRAFT.into()),
                ..ClientState::default()
            },
            Duration::ZERO,
        );

        let sent: Vec<ClientState> = requests
            .try_iter()
            .map(|request| match request {
                SessionRequest::Command(SessionCommand::SaveClientState { state, .. }) => *state,
                _ => panic!("{ONLY_CLIENT_STATE}"),
            })
            .collect();
        assert_eq!(sent.len(), 2, "{REDUNDANT_SAVE}");
        assert!(
            sent.iter().all(|state| state.keeps_record),
            "{RECORD_DROPPED}"
        );
    }
}
