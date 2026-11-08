//! The TUI's side of a file revert: the message menu's view of the session's
//! records, and the flashes and saves around the engine the session runs
//! them through.

use std::sync::Arc;

use caudra_agent::session::changes::{
    NO_CHANGE_RECORDS, RECORDING_OFF, ReconcileReport, RecordIndex, SessionChanges, boundary_item,
    fetch_index, holder_of, resolve_revert_target, select,
};
use caudra_storage::id::CaudraId;
use caudra_workspace::WorkspaceChangeService;
use futures_lite::future;
use jiff::Timestamp;
use ratatui::text::Line;

use super::App;
use super::session::source_target_id;
use crate::components::DisplaySource;
use crate::components::message_actions::{
    ACTIONS_AFTER_SAVE, ACTIONS_MAIN_CHAT_ONLY, Offer, details_lines,
};
use crate::components::messages::MessageActionTarget;
use crate::repaint::Dirty;

pub(crate) const SETTLE_FAILED: &str = "Failed to settle reverted files";

impl App {
    /// The change records of the session's workspace, when it keeps any.
    pub(super) fn change_service(&self) -> Option<Arc<dyn WorkspaceChangeService>> {
        self.changes.service(self.workspace_session.as_ref())
    }

    /// Points recording at the current session and its workspace: load, a
    /// new session, and every directory or workspace change come here.
    /// Answers whether this process records for the session for the first
    /// time. A runtime that writes the session claims its records itself as it opens it.
    pub(crate) fn bind_change_recorder(&mut self) -> bool {
        let bind = if self.runtime_records_events {
            SessionChanges::attach
        } else {
            SessionChanges::open
        };
        self.changes = bind(
            self.state.session_mut(),
            self.workspace_session.as_ref(),
            &self.change_stores,
            &self.snapshots_config,
        );
        self.change_recorder
            .store(self.changes.recorder.clone().map(Arc::new));
        self.record_index = None;
        self.record_index_refresh = None;
        self.changes.first
    }

    /// Reconciles the loaded session with its records and saves what moved,
    /// including record coverage its binding changed when `covered_anew`.
    pub(crate) fn reconcile_loaded_session(&mut self, abandon: bool, covered_anew: bool) {
        let reconciled = smol::block_on(self.changes.reconcile(
            self.state.session_mut(),
            self.workspace_session.as_ref(),
            abandon,
            &self.snapshots_config,
        ));
        if (reconciled.changed || covered_anew)
            && let Err(error) = self.save_session_barrier()
        {
            self.status_bar
                .flash(format!("Failed to save reconciled file reverts: {error}"));
        }
        self.state
            .warnings
            .extend(reconciled.notices.into_iter().map(str::to_owned));
    }

    /// Takes up what the runtime that writes the session left reconciling it at start.
    pub(crate) fn adopt_reconciled(&mut self, report: ReconcileReport) {
        let meta = &mut self.state.session_mut().meta;
        meta.pending_revert = report.pending_revert;
        meta.unrecorded = report.unrecorded;
        self.state
            .warnings
            .extend(report.notices.into_iter().map(str::to_owned));
    }

    /// Re-reads the session's records for the message menu, off the UI
    /// thread. A newer read replaces one still running.
    pub(crate) fn refresh_record_index(&mut self) {
        self.record_index_refresh = None;
        if !self.snapshots_config.enabled {
            self.record_index = Some(Err(RECORDING_OFF.to_owned()));
            return;
        }
        if self.state.session.messages().is_empty() {
            self.record_index = Some(Ok(RecordIndex::default()));
            return;
        }
        let (Some(service), Some(holder)) =
            (self.change_service(), holder_of(self.state.session.id))
        else {
            self.record_index = Some(Err(NO_CHANGE_RECORDS.to_owned()));
            return;
        };
        self.record_index_refresh = Some(smol::spawn(async move {
            fetch_index(service.as_ref(), &holder).await
        }));
    }

    pub(super) fn poll_record_index(&mut self) -> Dirty {
        let Some(refresh) = self.record_index_refresh.as_mut() else {
            return Dirty::NO;
        };
        if let Some(index) = future::block_on(future::poll_once(refresh)) {
            self.record_index_refresh = None;
            self.record_index = Some(index);
        }
        Dirty::NO
    }

    /// Why the last read of the records leaves no file revert anywhere.
    pub(crate) fn record_index_blocker(&self) -> Option<String> {
        self.record_index.as_ref()?.as_ref().err().cloned()
    }

    pub(super) fn open_message_actions(&mut self, target: MessageActionTarget) {
        let details = details_lines(
            &self.chats[self.active_chat].message_details(target),
            self.ui_config.clock_format,
            Timestamp::now(),
        );
        match target.source() {
            _ if self.active_chat != 0 => self
                .message_actions
                .open(Offer::Nothing(ACTIONS_MAIN_CHAT_ONLY), details),
            None => self
                .message_actions
                .open(Offer::Nothing(ACTIONS_AFTER_SAVE), details),
            Some(source) => self.open_message_actions_at(source, details),
        }
    }

    pub(super) fn open_message_actions_at(
        &mut self,
        source: DisplaySource,
        details: Option<Vec<Line<'static>>>,
    ) {
        let withheld = self.file_revert_withheld(source);
        self.message_actions.open(
            Offer::Actions {
                source,
                pending_revert: self.state.session.meta.pending_revert.is_some(),
                files_withheld: withheld.as_deref(),
            },
            details,
        );
    }

    /// Why the message menu leaves the file reverts at `source` out. Before
    /// the first read it offers them, since the revert reads afresh.
    fn file_revert_withheld(&self, source: DisplaySource) -> Option<String> {
        let index = match self.record_index.as_ref()? {
            Ok(index) => index,
            Err(reason) => return Some(reason.clone()),
        };
        let messages = self.state.session.messages();
        let target = match resolve_revert_target(
            messages,
            crate::session_history_head(&self.state.session),
            source_target_id(source),
        ) {
            Ok(target) => target,
            Err(error) => return Some(error),
        };
        boundary_item(messages, &target)
            .and_then(|boundary| select(index, boundary, &self.state.session.meta))
            .err()
            .map(str::to_owned)
    }

    pub(super) fn save_reverted_state(&mut self) {
        if !self.runtime_records_events
            && let Err(error) = self.save_session_barrier()
        {
            self.status_bar.flash(format!(
                "Files were reverted, but saving the session failed: {error}"
            ));
        }
        self.refresh_record_index();
    }

    /// New work keeps the reverted files as they are, so the store may
    /// forget what the reverts undid.
    pub(super) fn acknowledge_reverts(&mut self) -> Result<(), String> {
        smol::block_on(
            self.changes
                .acknowledge(self.state.session.id, self.workspace_session.as_ref()),
        )?;
        self.refresh_record_index();
        Ok(())
    }

    /// Lets the fork revert the files its history changed.
    pub(super) fn hold_records_for(&self, child: CaudraId) {
        smol::block_on(self.changes.hold_records_for(
            self.state.session.id,
            child,
            self.workspace_session.as_ref(),
            &self.snapshots_config,
        ));
    }

    pub(crate) fn release_revert_confirmation(&mut self) {
        self.changes.release_preview_detached();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::MutexGuard;
    use std::thread;
    use std::time::Duration;

    use arc_swap::ArcSwap;
    use async_trait::async_trait;
    use caudra_agent::{History, HistorySnapshot, SharedHistory};
    use caudra_config::PermissionsConfig;
    use caudra_providers::{ContentBlock, Message, Role, expand_message};
    use caudra_storage::StateDir;
    use caudra_storage::sessions::RecordCoverage;
    use caudra_workcell::WorkcellHost;
    use caudra_workspace::{
        CancellationResult, CwdHandle, HolderPage, OpenRecord, OperationHandle, OperationId,
        OperationPhase, OperationStatus, RecordLimits, RecordListing, RecordPage, RecordRequest,
        RecordScope, RecordSummary, RecordTicket, ReleaseResult, ReleaseSelection, ReleaseSummary,
        RevertCounts, SequenceMetadata, WorkspaceCursor, WorkspaceError, WorkspacePath,
    };
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use caudra_agent::agent::change_recording::{ChangeRecorder, RecordClient};
    use caudra_agent::session::changes::{
        ChangeServiceFactory, ChangeStores, Gaps, INTERRUPTED_RECORD, LEGACY_RESTORE_CLEARED,
        LISTED_CONFLICTS, NO_RECORDED_CHANGES, PARTIAL, RECORDS_EVICTED, RECORDS_UNREACHABLE,
        REPEAT_TO_CONFIRM, REVERT_ADOPTED, REVERT_CONFLICTS, Reconciled, RecordMark,
        UNKNOWN_BOUNDARY, UNREVERT_CONFLICTS, files_pending, list_conflicts,
        reconcile_pending_revert, revert_preview,
    };
    use caudra_config::SnapshotsConfig;
    use caudra_providers::HistoryItem;
    use caudra_storage::projects::workspace_key;
    use caudra_storage::sessions::{
        MAX_UNRECORDED_CALLS, PendingConversationRevert, SessionMeta, UnrecordedCall,
    };
    use caudra_storage::workspace_binding::StoredWorkspaceBinding;
    use caudra_workspace::{
        ChangeOperationPreview, ChangeOperationResult, OperationState, PendingRevert,
        PreparedChangeOperation, RecordHolder, RecordState, RevertConflict, RevertConflictKind,
        RevertDirection, RevertId, RevertPreview, RevertState, RevertStatus, UNREVEALED_ROOT,
        WorkspaceSession,
    };
    use serde_json::Value;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use super::*;
    use crate::AppSession;
    use crate::app::tests::{remote_workspace_session, test_app};
    use crate::components::message_actions::MessageActionKind;
    use crate::components::{Action, RestoreMode};

    const MODEL: &str = "test-model";
    pub(crate) const PROMPT: &str = "change the files";
    const REPLY: &str = "changed";
    const NEW_WORK: &str = "keep going";
    const FIRST_CALL: &str = "call-1";
    const SECOND_CALL: &str = "call-2";
    const TOOL: &str = "write";
    const TOOL_OUTPUT: &str = "written";
    const CHANGED: &str = "a.txt";
    const OTHER: &str = "b.txt";
    const USERS: &str = "c.txt";
    const CREATED: &str = "created.txt";
    const DELETED: &str = "deleted.txt";
    const BEFORE: &str = "before";
    const AFTER: &str = "after";
    const LATER: &str = "later";
    const TICKET: &str = "record-ticket";
    const PREPARED: &str = "prepared";
    const REVERT: &str = "revert";
    const LEGACY_FAILURE: &str = "interrupted";
    const MORE_CONFLICTS: usize = 2;
    const CHANGE_RECORDED: &str = "the call changed a recorded file";
    const STORE: &str = "workspace-key";
    const NESTED: &str = "nested";
    const UNUSED: WorkspaceError = WorkspaceError::Unavailable;
    /// How long letting a preview go may hold the screen's thread before it counts as waiting
    /// on the store.
    const STALL_DEADLINE: Duration = Duration::from_secs(5);
    const RELEASE_STALLED: &str = "letting a preview go must not wait on the change store";
    const REVERT_STALLED: &str = "a revert must not wait on the change store";
    const LIMITS: RecordLimits = RecordLimits {
        max_files: 1_000,
        max_file_bytes: 1024 * 1024,
        max_total_bytes: 16 * 1024 * 1024,
    };

    /// What the app asked the store to change, in order.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) enum Call {
        AbandonOpen,
        Hold(RecordHolder),
        PrepareRevert(Vec<u64>),
        PrepareUnrevert,
        Execute,
        Release,
        Acknowledge,
    }

    /// The store's answers, set by a test before it acts.
    struct Script {
        records: Vec<RecordListing>,
        open: Vec<OpenRecord>,
        pending: Vec<PendingRevert>,
        conflicts: Vec<RevertConflict>,
        lands_in: RevertState,
    }

    pub(crate) struct ScriptedChanges {
        script: Mutex<Script>,
        calls: Mutex<Vec<Call>>,
        pub(crate) hold: Hold,
    }

    /// Holds the store's prepares and releases until the test lets them go.
    #[derive(Default)]
    pub(crate) struct Hold(Mutex<Option<flume::Receiver<()>>>);

    impl Hold {
        /// Holds every prepare and release from now until the sender this answers drops.
        pub(crate) fn hold(&self) -> flume::Sender<()> {
            let (release, held) = flume::bounded(0);
            *self.0.lock().unwrap() = Some(held);
            release
        }

        async fn wait(&self) {
            let held = self.0.lock().unwrap().clone();
            if let Some(held) = held {
                let _ = held.recv_async().await;
            }
        }
    }

    impl Default for ScriptedChanges {
        fn default() -> Self {
            Self {
                script: Mutex::new(Script {
                    records: Vec::new(),
                    open: Vec::new(),
                    pending: Vec::new(),
                    conflicts: Vec::new(),
                    lands_in: RevertState::Completed,
                }),
                calls: Mutex::default(),
                hold: Hold::default(),
            }
        }
    }

    impl ScriptedChanges {
        fn script(&self) -> MutexGuard<'_, Script> {
            self.script.lock().unwrap()
        }

        pub(crate) fn calls(&self) -> Vec<Call> {
            self.calls.lock().unwrap().clone()
        }

        /// Leaves what a process that stopped mid-revert leaves: a revert the session does not
        /// know of, and the record of the second call of `turns` still open. Answers when that
        /// call ran.
        pub(crate) fn left_unsettled(&self, turns: &Turns) -> CaudraId {
            let mut script = self.script();
            script.pending = vec![pending_revert(RevertState::Completed)];
            script.open = vec![OpenRecord {
                ticket: RecordTicket::new(TICKET).unwrap(),
                client: client(turns.made[1]),
                opened_at_unix_ms: 0,
            }];
            turns.made[1]
        }

        fn call(&self, call: Call) {
            self.calls.lock().unwrap().push(call);
        }

        fn status(&self) -> RevertStatus {
            RevertStatus {
                pending: self.script().pending.clone(),
            }
        }

        fn prepared(&self, direction: RevertDirection) -> PreparedChangeOperation {
            PreparedChangeOperation {
                operation: handle(),
                preview: ChangeOperationPreview::Revert(RevertPreview {
                    revert_id: RevertId::new(REVERT).unwrap(),
                    direction,
                    records: 1,
                    counts: RevertCounts {
                        replace: 1,
                        ..RevertCounts::default()
                    },
                    planned: Vec::new(),
                    conflicts: self.script().conflicts.clone(),
                    created_directories: Vec::new(),
                }),
            }
        }
    }

    fn handle() -> OperationHandle {
        OperationHandle {
            preparation_id: OperationId::new(PREPARED).unwrap(),
            invocation_id: None,
            execution_id: None,
            expires_at_unix_ms: None,
        }
    }

    fn pending_revert(state: RevertState) -> PendingRevert {
        PendingRevert {
            revert_id: RevertId::new(REVERT).unwrap(),
            direction: RevertDirection::Revert,
            state,
            records: 1,
            applied_files: 1,
            total_files: 1,
            reconciliation_required: false,
            stopped_at: (state == RevertState::Partial)
                .then(|| WorkspacePath::new(CHANGED).unwrap()),
        }
    }

    #[async_trait]
    impl WorkspaceChangeService for ScriptedChanges {
        async fn begin(&self, _request: &RecordRequest) -> Result<RecordTicket, WorkspaceError> {
            Err(UNUSED)
        }

        async fn finish(
            &self,
            _ticket: &RecordTicket,
        ) -> Result<Option<RecordSummary>, WorkspaceError> {
            Err(UNUSED)
        }

        async fn abandon(&self, _ticket: &RecordTicket) -> Result<bool, WorkspaceError> {
            Err(UNUSED)
        }

        async fn open_records(
            &self,
            _holder: &RecordHolder,
        ) -> Result<Vec<OpenRecord>, WorkspaceError> {
            Ok(self.script().open.clone())
        }

        async fn abandon_open_records(
            &self,
            _holder: &RecordHolder,
        ) -> Result<u32, WorkspaceError> {
            self.call(Call::AbandonOpen);
            Ok(u32::try_from(self.script().open.drain(..).count()).unwrap())
        }

        async fn records(
            &self,
            _holder: &RecordHolder,
            _after_seq: Option<u64>,
            _page_size: u32,
        ) -> Result<RecordPage, WorkspaceError> {
            Ok(RecordPage {
                records: self.script().records.clone(),
                next_after_seq: None,
                evicted_through: None,
            })
        }

        async fn holders(
            &self,
            _after: Option<&RecordHolder>,
            _page_size: u32,
        ) -> Result<HolderPage, WorkspaceError> {
            Err(UNUSED)
        }

        async fn hold(
            &self,
            _from: &RecordHolder,
            to: &RecordHolder,
        ) -> Result<u32, WorkspaceError> {
            self.call(Call::Hold(to.clone()));
            Ok(0)
        }

        async fn release(
            &self,
            _holder: &RecordHolder,
            _selection: &ReleaseSelection,
        ) -> Result<ReleaseSummary, WorkspaceError> {
            Err(UNUSED)
        }

        async fn prepare_revert(
            &self,
            _holder: &RecordHolder,
            seqs: &[u64],
        ) -> Result<PreparedChangeOperation, WorkspaceError> {
            self.call(Call::PrepareRevert(seqs.to_vec()));
            self.hold.wait().await;
            Ok(self.prepared(RevertDirection::Revert))
        }

        async fn prepare_unrevert(
            &self,
            _holder: &RecordHolder,
        ) -> Result<PreparedChangeOperation, WorkspaceError> {
            self.call(Call::PrepareUnrevert);
            self.hold.wait().await;
            Ok(self.prepared(RevertDirection::Unrevert))
        }

        async fn acknowledge(
            &self,
            _holder: &RecordHolder,
        ) -> Result<RevertStatus, WorkspaceError> {
            self.call(Call::Acknowledge);
            self.script().pending.clear();
            Ok(self.status())
        }

        async fn status(&self, _holder: &RecordHolder) -> Result<RevertStatus, WorkspaceError> {
            Ok(self.status())
        }

        async fn prepare_cleanup(
            &self,
            _retention_bytes: u64,
        ) -> Result<PreparedChangeOperation, WorkspaceError> {
            Err(UNUSED)
        }

        async fn execute(
            &self,
            prepared: &PreparedChangeOperation,
        ) -> Result<OperationStatus<ChangeOperationResult>, WorkspaceError> {
            self.call(Call::Execute);
            let direction = revert_preview(prepared).map(|preview| preview.direction);
            {
                let mut script = self.script();
                if direction == Some(RevertDirection::Unrevert) {
                    script.pending.clear();
                } else {
                    let state = script.lands_in;
                    script.pending.push(pending_revert(state));
                }
            }
            Ok(OperationStatus {
                handle: handle(),
                state: OperationState::Completed {
                    result: ChangeOperationResult::Revert(self.status()),
                    side_effects_possible: true,
                },
                progress: Vec::new(),
                progress_metadata: SequenceMetadata {
                    first_retained_sequence: None,
                    next_sequence: 0,
                    gap_before_first: false,
                },
            })
        }

        async fn operation_status(
            &self,
            _operation: &OperationHandle,
        ) -> Result<OperationStatus<ChangeOperationResult>, WorkspaceError> {
            Err(UNUSED)
        }

        async fn cancel(
            &self,
            _operation: &OperationHandle,
        ) -> Result<CancellationResult, WorkspaceError> {
            Err(UNUSED)
        }

        async fn release_prepared(
            &self,
            _prepared: &PreparedChangeOperation,
        ) -> Result<ReleaseResult, WorkspaceError> {
            self.call(Call::Release);
            self.hold.wait().await;
            Ok(ReleaseResult {
                state: OperationPhase::Forgotten,
                released: true,
            })
        }
    }

    /// Appends `message` after `parent` and answers its first item.
    fn push_after(
        items: &mut Vec<HistoryItem>,
        parent: Option<CaudraId>,
        message: Message,
    ) -> CaudraId {
        let first = items.len();
        items.extend(expand_message(&message, parent));
        items[first].id
    }

    fn push(items: &mut Vec<HistoryItem>, message: Message) -> CaudraId {
        let parent = items.last().map(|item| item.id);
        push_after(items, parent, message)
    }

    fn reply() -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text { text: REPLY.into() }],
            ..Default::default()
        }
    }

    fn tool_call(call_id: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(call_id, TOOL, json!({}))],
            ..Default::default()
        }
    }

    fn tool_result(call_id: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: call_id.into(),
                content: TOOL_OUTPUT.into(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        }
    }

    fn client(at: CaudraId) -> Value {
        serde_json::to_value(RecordClient {
            call_id: FIRST_CALL.into(),
            root_call_id: FIRST_CALL.into(),
            at,
        })
        .unwrap()
    }

    fn marks(made: &[CaudraId]) -> RecordIndex {
        RecordIndex {
            marks: made
                .iter()
                .zip(1..)
                .map(|(at, seq)| RecordMark {
                    seq,
                    at: *at,
                    state: RecordState::Applied,
                })
                .collect(),
            evicted_through: None,
        }
    }

    /// A store that holds every record the session made.
    fn everything() -> Option<RecordCoverage> {
        Some(RecordCoverage {
            store: STORE.into(),
            since: None,
        })
    }

    fn covered() -> SessionMeta {
        SessionMeta {
            record_coverage: everything(),
            ..SessionMeta::default()
        }
    }

    /// Opens `changes` as the local store of any directory.
    fn factory(changes: &Arc<ScriptedChanges>) -> ChangeServiceFactory {
        let changes = Arc::clone(changes) as Arc<dyn WorkspaceChangeService>;
        Arc::new(move |_: &Path| Some(Arc::clone(&changes)))
    }

    fn conflict() -> RevertConflict {
        RevertConflict {
            path: WorkspacePath::new(CHANGED).unwrap(),
            kind: RevertConflictKind::ChangedSince,
            reason: None,
        }
    }

    fn changed_conflict() -> String {
        format!("changed {CHANGED}")
    }

    /// A turn whose two tool calls each recorded a change, a second turn a
    /// conversation-only revert abandoned with its change left on disk, and
    /// the turn that replaced it. Record `n` is the `n`th change made.
    struct Timeline {
        items: Vec<HistoryItem>,
        first_prompt: CaudraId,
        first_call: CaudraId,
        first_reply: CaudraId,
        new_prompt: CaudraId,
        index: RecordIndex,
    }

    #[derive(Debug, Clone, Copy)]
    enum At {
        FirstPrompt,
        FirstCall,
        FirstReply,
        NewPrompt,
    }

    impl Timeline {
        fn new() -> Self {
            let mut items = Vec::new();
            let mut made = Vec::new();
            let first_prompt = push(&mut items, Message::user(PROMPT.into()));
            let first_call = push(&mut items, tool_call(FIRST_CALL));
            made.push(CaudraId::generate());
            push(&mut items, tool_result(FIRST_CALL));
            push(&mut items, tool_call(SECOND_CALL));
            made.push(CaudraId::generate());
            push(&mut items, tool_result(SECOND_CALL));
            let first_reply = push(&mut items, reply());
            push(&mut items, Message::user(PROMPT.into()));
            made.push(CaudraId::generate());
            push(&mut items, reply());
            let new_prompt =
                push_after(&mut items, Some(first_reply), Message::user(PROMPT.into()));
            made.push(CaudraId::generate());
            push(&mut items, reply());
            Self {
                items,
                first_prompt,
                first_call,
                first_reply,
                new_prompt,
                index: marks(&made),
            }
        }

        fn item(&self, at: At) -> &HistoryItem {
            let id = match at {
                At::FirstPrompt => self.first_prompt,
                At::FirstCall => self.first_call,
                At::FirstReply => self.first_reply,
                At::NewPrompt => self.new_prompt,
            };
            self.items.iter().find(|item| item.id == id).unwrap()
        }

        /// The records a file revert chosen at `at` reaches.
        fn reached(&self, at: At) -> Result<Vec<u64>, String> {
            let head = self.items.last().map(|item| item.id);
            let target = resolve_revert_target(&self.items, head, self.item(at).id)?;
            let boundary = boundary_item(&self.items, &target)?;
            Ok(select(&self.index, boundary, &covered())?.seqs)
        }
    }

    #[test_case(At::FirstCall, &[2, 3, 4] ; "a_tool_row_mid_run_keeps_its_own_change")]
    #[test_case(At::FirstPrompt, &[1, 2, 3, 4] ; "a_user_prompt_reaches_its_whole_turn")]
    #[test_case(At::NewPrompt, &[4] ; "an_abandoned_branch_kept_by_a_conversation_revert_stays")]
    #[test_case(At::FirstReply, &[3, 4] ; "a_revert_from_before_the_branch_reaches_the_kept_change")]
    fn a_file_revert_reaches_the_records_made_after_its_message(at: At, expected: &[u64]) {
        assert_eq!(Timeline::new().reached(at).unwrap(), expected);
    }

    #[test_case(true, Ok(vec![4]) ; "a_mapped_copy_measures_from_its_original")]
    #[test_case(false, Err(UNKNOWN_BOUNDARY) ; "an_unknown_copy_is_refused")]
    fn a_compaction_copy_measures_from_its_original(
        mapped: bool,
        expected: Result<Vec<u64>, &str>,
    ) {
        let timeline = Timeline::new();
        let original = timeline.item(At::NewPrompt);
        let mut copy = original.clone();
        copy.id = CaudraId::generate();
        copy.stands_for = Some(if mapped { original.id } else { copy.id });

        let reached =
            select(&timeline.index, Some(&copy), &covered()).map(|selection| selection.seqs);

        assert_eq!(reached, expected);
    }

    #[test]
    fn with_no_boundary_every_applied_record_is_reached() {
        let mut index = Timeline::new().index;
        index.marks[0].state = RecordState::Reverted;

        let reached = select(&index, None, &covered()).map(|selection| selection.seqs);

        assert_eq!(reached, Ok(vec![2, 3, 4]));
    }

    #[test_case(0, Ok(vec![4]) ; "eviction_before_the_boundary_is_harmless")]
    #[test_case(3, Err(RECORDS_EVICTED) ; "eviction_past_the_boundary_is_refused")]
    fn eviction_past_the_boundary_refuses_the_revert(
        evicted: usize,
        expected: Result<Vec<u64>, &str>,
    ) {
        let timeline = Timeline::new();
        let mut index = timeline.index.clone();
        index.evicted_through = Some(index.marks[evicted].at);

        let reached = select(&index, Some(timeline.item(At::NewPrompt)), &covered())
            .map(|selection| selection.seqs);

        assert_eq!(reached, expected);
    }

    #[test_case(Some(At::FirstReply), Ok(vec![3, 4]) ; "a_message_where_the_store_took_over_is_reached")]
    #[test_case(Some(At::FirstCall), Err(RECORDS_UNREACHABLE) ; "a_message_before_it_is_refused")]
    #[test_case(None, Err(RECORDS_UNREACHABLE) ; "the_whole_session_is_refused")]
    fn a_revert_reaches_back_only_to_where_the_store_took_over(
        at: Option<At>,
        expected: Result<Vec<u64>, &str>,
    ) {
        let timeline = Timeline::new();
        let meta = SessionMeta {
            record_coverage: Some(RecordCoverage {
                store: STORE.into(),
                since: Some(timeline.first_reply),
            }),
            ..SessionMeta::default()
        };

        let reached = select(&timeline.index, at.map(|at| timeline.item(at)), &meta)
            .map(|selection| selection.seqs);

        assert_eq!(reached, expected);
    }

    #[test]
    fn a_session_recording_nowhere_reaches_no_message() {
        let timeline = Timeline::new();

        let reached = select(
            &timeline.index,
            Some(timeline.item(At::NewPrompt)),
            &SessionMeta::default(),
        );

        assert_eq!(reached, Err(RECORDS_UNREACHABLE));
    }

    #[test_case(2, true, Gaps { count: 1, at_least: false } ; "only_gaps_after_the_boundary_count")]
    #[test_case(MAX_UNRECORDED_CALLS, false, Gaps { count: MAX_UNRECORDED_CALLS, at_least: true } ; "a_full_list_after_the_boundary_is_a_floor")]
    #[test_case(MAX_UNRECORDED_CALLS, true, Gaps { count: MAX_UNRECORDED_CALLS - 1, at_least: false } ; "a_full_list_reaching_back_past_it_is_exact")]
    fn gaps_after_the_boundary_are_counted(total: usize, oldest_before: bool, expected: Gaps) {
        let timeline = Timeline::new();
        let unrecorded: Vec<_> = (0..total)
            .map(|gap| UnrecordedCall {
                at: if gap == 0 && oldest_before {
                    timeline.first_prompt
                } else {
                    CaudraId::generate()
                },
                call_id: FIRST_CALL.into(),
                reason: INTERRUPTED_RECORD.into(),
            })
            .collect();

        let selection = select(
            &timeline.index,
            Some(timeline.item(At::NewPrompt)),
            &SessionMeta {
                unrecorded,
                ..covered()
            },
        )
        .unwrap();

        assert_eq!(selection.gaps, expected);
    }

    #[test_case(1 ; "every_conflict_listed")]
    #[test_case(LISTED_CONFLICTS + MORE_CONFLICTS ; "a_long_list_counts_its_tail")]
    fn conflicts_are_listed_as_kind_and_path(count: usize) {
        let mut expected = vec![changed_conflict(); count.min(LISTED_CONFLICTS)];
        if count > LISTED_CONFLICTS {
            expected.push(format!("+{MORE_CONFLICTS} more"));
        }

        assert_eq!(
            list_conflicts(&vec![conflict(); count]),
            expected.join(", ")
        );
    }

    /// Two turns, each of which recorded one change while it ran.
    pub(crate) struct Turns {
        items: Vec<HistoryItem>,
        first_prompt: CaudraId,
        first_reply: CaudraId,
        pub(crate) second_prompt: CaudraId,
        made: [CaudraId; 2],
    }

    pub(crate) fn two_turns() -> Turns {
        let mut items = Vec::new();
        let first_prompt = push(&mut items, Message::user(PROMPT.into()));
        let first_made = CaudraId::generate();
        let first_reply = push(&mut items, reply());
        let second_prompt = push(&mut items, Message::user(PROMPT.into()));
        let second_made = CaudraId::generate();
        push(&mut items, reply());
        Turns {
            items,
            first_prompt,
            first_reply,
            second_prompt,
            made: [first_made, second_made],
        }
    }

    fn scripted_app(turns: &Turns) -> (App, Arc<ScriptedChanges>) {
        let mut app = test_app();
        let changes = script(&mut app, turns);
        (app, changes)
    }

    /// Gives `app` the history of `turns`, its changes recorded in a scripted store.
    pub(crate) fn script(app: &mut App, turns: &Turns) -> Arc<ScriptedChanges> {
        let changes = Arc::new(ScriptedChanges::default());
        changes.script().records = turns
            .made
            .iter()
            .zip(1..)
            .map(|(at, seq)| RecordListing {
                seq,
                client: client(*at),
                state: RecordState::Applied,
                paths: 1,
                unrecorded: 0,
            })
            .collect();
        let session = app.state.session_mut();
        session.replace_messages(turns.items.clone());
        session.meta.record_coverage = everything();
        app.changes.local = Some(Arc::clone(&changes) as Arc<dyn WorkspaceChangeService>);
        changes
    }

    fn head(app: &App) -> Option<CaudraId> {
        crate::session_history_head(&app.state.session)
    }

    fn flash(app: &App) -> &str {
        app.status_bar.flash_text().unwrap_or_default()
    }

    /// The menu's read of the records, waited for.
    fn read_index(app: &mut App) {
        app.refresh_record_index();
        if let Some(refresh) = app.record_index_refresh.take() {
            app.record_index = Some(smol::block_on(refresh));
        }
    }

    #[test_case(2, true ; "offered_while_a_record_follows")]
    #[test_case(1, false ; "withheld_with_the_reason")]
    fn the_menu_offers_file_reverts_only_with_records_after_the_message(
        recorded: usize,
        offered: bool,
    ) {
        let turns = two_turns();
        let (mut app, changes) = scripted_app(&turns);
        changes.script().records.truncate(recorded);
        read_index(&mut app);

        app.open_message_actions_at(DisplaySource::User(turns.second_prompt), None);

        for kind in [
            MessageActionKind::RevertBoth,
            MessageActionKind::RevertFiles,
        ] {
            assert_eq!(app.message_actions.offers(kind), offered, "{kind:?}");
        }
        assert_eq!(
            app.message_actions.title().contains(NO_RECORDED_CHANGES),
            !offered
        );
    }

    #[test_case(true ; "withheld_before_the_store_took_over")]
    #[test_case(false ; "offered_from_where_it_took_over")]
    fn the_menu_offers_file_reverts_only_as_far_back_as_the_records_reach(before: bool) {
        let turns = two_turns();
        let (mut app, _) = scripted_app(&turns);
        app.state.session_mut().meta.record_coverage = Some(RecordCoverage {
            store: STORE.into(),
            since: Some(turns.second_prompt),
        });
        read_index(&mut app);
        let message = if before {
            turns.first_prompt
        } else {
            turns.second_prompt
        };

        app.open_message_actions_at(DisplaySource::User(message), None);

        assert_eq!(
            app.message_actions.offers(MessageActionKind::RevertFiles),
            !before
        );
        assert_eq!(
            app.message_actions.title().contains(RECORDS_UNREACHABLE),
            before
        );
    }

    #[test]
    fn a_revert_from_before_the_store_took_over_prepares_nothing() {
        let turns = two_turns();
        let (mut app, changes) = scripted_app(&turns);
        app.state.session_mut().meta.record_coverage = Some(RecordCoverage {
            store: STORE.into(),
            since: Some(turns.second_prompt),
        });

        app.revert_to(turns.first_prompt, RestoreMode::Files);
        app.restored_actions();

        assert!(changes.calls().is_empty());
        assert_eq!(flash(&app), RECORDS_UNREACHABLE);
    }

    #[test]
    fn the_first_action_previews_and_executes_nothing() {
        let turns = two_turns();
        let (mut app, changes) = scripted_app(&turns);
        let source = head(&app);

        app.revert_to(turns.second_prompt, RestoreMode::Both);
        let actions = app.restored_actions();

        assert!(actions.is_empty());
        assert_eq!(changes.calls(), [Call::PrepareRevert(vec![2])]);
        assert!(flash(&app).ends_with(REPEAT_TO_CONFIRM));
        assert_eq!(head(&app), source);
        assert!(app.state.session.meta.pending_revert.is_none());
    }

    #[test]
    fn repeating_the_action_executes_the_previewed_revert() {
        let turns = two_turns();
        let (mut app, changes) = scripted_app(&turns);
        let source = head(&app);
        app.revert_to(turns.second_prompt, RestoreMode::Both);
        app.restored_actions();

        app.revert_to(turns.second_prompt, RestoreMode::Both);
        let actions = app.restored_actions();

        assert!(matches!(actions.as_slice(), [Action::LoadSession(_)]));
        assert_eq!(
            changes.calls(),
            [Call::PrepareRevert(vec![2]), Call::Execute]
        );
        assert_eq!(head(&app), Some(turns.first_reply));
        let pending = app.state.session.meta.pending_revert.as_ref().unwrap();
        assert_eq!(pending.original_head, source);
        assert!(files_pending(pending));
    }

    #[test_case(RestoreMode::Files, true ; "another_message")]
    #[test_case(RestoreMode::Both, false ; "another_mode")]
    fn a_different_request_releases_the_preview_and_previews_again(
        mode: RestoreMode,
        other_message: bool,
    ) {
        let turns = two_turns();
        let (mut app, changes) = scripted_app(&turns);
        app.revert_to(turns.second_prompt, RestoreMode::Files);
        app.restored_actions();
        let (target, seqs) = if other_message {
            (turns.first_prompt, vec![1, 2])
        } else {
            (turns.second_prompt, vec![2])
        };

        app.revert_to(target, mode);
        app.restored_actions();

        assert_eq!(
            changes.calls(),
            [
                Call::PrepareRevert(vec![2]),
                Call::Release,
                Call::PrepareRevert(seqs)
            ]
        );
    }

    /// A remote store answers a release over the network, and a local one opens its engine
    /// first. The next revert still comes after it.
    #[test]
    fn letting_a_preview_go_never_waits_on_the_change_store() {
        let turns = two_turns();
        let (mut app, changes) = scripted_app(&turns);
        app.revert_to(turns.second_prompt, RestoreMode::Files);
        app.restored_actions();
        let release = changes.hold.hold();
        let (returned, finished) = flume::bounded(1);
        let watchdog = thread::spawn(move || {
            let stalled = finished.recv_timeout(STALL_DEADLINE).is_err();
            drop(release);
            stalled
        });

        app.release_revert_confirmation();
        let _ = returned.send(());

        assert!(!watchdog.join().unwrap(), "{RELEASE_STALLED}");
        app.revert_to(turns.second_prompt, RestoreMode::Files);
        app.restored_actions();
        assert_eq!(
            changes.calls(),
            [
                Call::PrepareRevert(vec![2]),
                Call::Release,
                Call::PrepareRevert(vec![2])
            ]
        );
    }

    /// A remote store prepares over the network, and a local one opens its engine first. The
    /// tab follows once it answered.
    #[test]
    fn a_revert_never_waits_on_the_change_store() {
        let turns = two_turns();
        let (mut app, changes) = scripted_app(&turns);
        let release = changes.hold.hold();
        let (returned, finished) = flume::bounded(1);
        let watchdog = thread::spawn(move || {
            let stalled = finished.recv_timeout(STALL_DEADLINE).is_err();
            drop(release);
            stalled
        });

        app.revert_to(turns.second_prompt, RestoreMode::Files);
        let held = app.stepping();
        let _ = returned.send(());

        assert!(!watchdog.join().unwrap(), "{REVERT_STALLED}");
        assert!(held, "{REVERT_STALLED}");
        assert!(app.restored_actions().is_empty());
        assert_eq!(changes.calls(), [Call::PrepareRevert(vec![2])]);
        assert!(flash(&app).ends_with(REPEAT_TO_CONFIRM));
    }

    #[test]
    fn a_conflict_aborts_both_halves_and_names_the_paths() {
        let turns = two_turns();
        let (mut app, changes) = scripted_app(&turns);
        changes.script().conflicts = vec![conflict()];
        let source = head(&app);

        app.revert_to(turns.second_prompt, RestoreMode::Both);
        app.restored_actions();
        app.revert_to(turns.second_prompt, RestoreMode::Both);
        app.restored_actions();

        assert_eq!(
            changes.calls(),
            [
                Call::PrepareRevert(vec![2]),
                Call::Release,
                Call::PrepareRevert(vec![2]),
                Call::Release
            ]
        );
        assert_eq!(
            flash(&app),
            format!("{REVERT_CONFLICTS}: {}", changed_conflict())
        );
        assert_eq!(head(&app), source);
        assert!(app.state.session.meta.pending_revert.is_none());
    }

    #[test]
    fn a_partial_revert_keeps_the_conversation_and_offers_unrevert() {
        let turns = two_turns();
        let (mut app, changes) = scripted_app(&turns);
        changes.script().lands_in = RevertState::Partial;
        let source = head(&app);

        app.revert_to(turns.second_prompt, RestoreMode::Both);
        app.restored_actions();
        app.revert_to(turns.second_prompt, RestoreMode::Both);
        app.restored_actions();

        assert_eq!(head(&app), source);
        assert!(flash(&app).contains(PARTIAL));
        app.open_message_actions_at(DisplaySource::User(turns.second_prompt), None);
        assert!(app.message_actions.offers(MessageActionKind::Unrevert));
    }

    #[test]
    fn unrevert_puts_the_files_back_then_the_conversation() {
        let turns = two_turns();
        let (mut app, changes) = scripted_app(&turns);
        let source = head(&app);
        app.revert_to(turns.second_prompt, RestoreMode::Both);
        app.restored_actions();
        app.revert_to(turns.second_prompt, RestoreMode::Both);
        app.restored_actions();

        app.unrevert();
        let actions = app.restored_actions();

        assert!(matches!(actions.as_slice(), [Action::LoadSession(_)]));
        assert_eq!(changes.calls()[2..], [Call::PrepareUnrevert, Call::Execute]);
        assert_eq!(head(&app), source);
        assert!(app.state.session.meta.pending_revert.is_none());
    }

    #[test]
    fn an_unrevert_conflict_keeps_the_revert() {
        let turns = two_turns();
        let (mut app, changes) = scripted_app(&turns);
        app.revert_to(turns.second_prompt, RestoreMode::Both);
        app.restored_actions();
        app.revert_to(turns.second_prompt, RestoreMode::Both);
        app.restored_actions();
        changes.script().conflicts = vec![conflict()];

        app.unrevert();
        let actions = app.restored_actions();

        assert!(actions.is_empty());
        assert_eq!(changes.calls()[2..], [Call::PrepareUnrevert, Call::Release]);
        assert_eq!(
            flash(&app),
            format!("{UNREVERT_CONFLICTS}: {}", changed_conflict())
        );
        assert_eq!(head(&app), Some(turns.first_reply));
        assert!(app.state.session.meta.pending_revert.is_some());
    }

    #[test]
    fn new_work_settles_the_reverted_files() {
        let turns = two_turns();
        let (mut app, changes) = scripted_app(&turns);
        app.revert_to(turns.second_prompt, RestoreMode::Files);
        app.restored_actions();
        app.revert_to(turns.second_prompt, RestoreMode::Files);
        app.restored_actions();
        let mirror: SharedHistory = Arc::new(ArcSwap::from_pointee(HistorySnapshot::default()));
        let mut history =
            History::restored(crate::active_session_history(&app.state.session).unwrap())
                .unwrap()
                .with_mirror(Arc::clone(&mirror));
        app.shared_history = Some(mirror);
        app.checkpoint();
        assert!(!changes.calls().contains(&Call::Acknowledge));

        history.push(Message::user(NEW_WORK.into()));
        app.checkpoint();

        assert_eq!(changes.calls().last(), Some(&Call::Acknowledge));
        assert!(app.state.session.meta.pending_revert.is_none());
    }

    /// The runtime that writes a session loaded into the tab claims and reconciles its records
    /// as it opens it, so the tab does neither.
    #[test]
    fn a_session_loaded_for_a_runtime_that_writes_it_is_left_to_that_runtime() {
        let turns = two_turns();
        let (mut app, changes) = scripted_app(&turns);
        changes.left_unsettled(&turns);
        let service: Arc<dyn WorkspaceChangeService> = changes.clone();
        app.change_stores =
            ChangeStores::new(Some(Arc::new(move |_: &Path| Some(Arc::clone(&service)))));
        app.runtime_records_events = true;
        let mut loaded = AppSession::new(MODEL, &app.state.session.cwd);
        loaded.replace_messages(turns.items.clone());
        loaded.meta.record_coverage = everything();
        let model = app.state.model.clone();

        app.apply_loaded_session(loaded, &model).unwrap();

        let mut runtime_copy = AppSession::clone(&app.state.session);
        let runtime_claims = SessionChanges::open(
            &mut runtime_copy,
            None,
            &app.change_stores,
            &SnapshotsConfig::default(),
        )
        .first;
        assert!(app.state.session.meta.pending_revert.is_none());
        assert!(runtime_claims);
    }

    /// The runtime that writes the session settles the reverted files as its run starts, so the
    /// tab only lets the revert go.
    #[test]
    fn new_work_leaves_settling_to_a_runtime_that_writes_the_session() {
        let turns = two_turns();
        let (mut app, changes) = scripted_app(&turns);
        for _ in 0..2 {
            app.revert_to(turns.second_prompt, RestoreMode::Files);
            app.restored_actions();
        }
        let mirror: SharedHistory = Arc::new(ArcSwap::from_pointee(HistorySnapshot::default()));
        let mut history =
            History::restored(crate::active_session_history(&app.state.session).unwrap())
                .unwrap()
                .with_mirror(Arc::clone(&mirror));
        app.shared_history = Some(mirror);
        app.checkpoint();
        app.runtime_records_events = true;

        history.push(Message::user(NEW_WORK.into()));
        app.checkpoint();

        assert!(!changes.calls().contains(&Call::Acknowledge));
        assert!(app.state.session.meta.pending_revert.is_none());
    }

    #[test]
    fn a_fork_holds_the_records_of_its_parent() {
        let turns = two_turns();
        let (app, changes) = scripted_app(&turns);

        let forked = app
            .fork_at(DisplaySource::AssistantText(turns.first_reply))
            .unwrap();

        assert_eq!(
            changes.calls(),
            [Call::Hold(holder_of(forked.session.id).unwrap())]
        );
        assert_eq!(forked.session.meta.record_coverage, everything());
    }

    fn loaded(turns: &Turns) -> (AppSession, RecordHolder) {
        let mut session = AppSession::new(MODEL, "");
        session.replace_messages(turns.items.clone());
        let holder = holder_of(session.id).unwrap();
        (session, holder)
    }

    fn reconcile(
        session: &mut AppSession,
        changes: &ScriptedChanges,
        holder: &RecordHolder,
        abandon: bool,
    ) -> Reconciled {
        smol::block_on(reconcile_pending_revert(session, changes, holder, abandon))
    }

    #[test_case(true ; "a_stopped_process_left_them")]
    #[test_case(false ; "this_process_may_still_own_them")]
    fn load_turns_open_records_into_gaps(abandon: bool) {
        let turns = two_turns();
        let changes = ScriptedChanges::default();
        changes.script().open = vec![OpenRecord {
            ticket: RecordTicket::new(TICKET).unwrap(),
            client: client(turns.made[1]),
            opened_at_unix_ms: 0,
        }];
        let (mut session, holder) = loaded(&turns);

        let reconciled = reconcile(&mut session, &changes, &holder, abandon);

        let gaps: Vec<_> = session
            .meta
            .unrecorded
            .iter()
            .map(|gap| (gap.at, gap.reason.as_str()))
            .collect();
        if abandon {
            assert_eq!(gaps, [(turns.made[1], INTERRUPTED_RECORD)]);
            assert_eq!(changes.calls(), [Call::AbandonOpen]);
        } else {
            assert!(gaps.is_empty());
            assert!(changes.calls().is_empty());
        }
        assert_eq!(reconciled.changed, abandon);
    }

    #[test]
    fn load_adopts_a_revert_the_session_does_not_know() {
        let turns = two_turns();
        let changes = ScriptedChanges::default();
        changes.script().pending = vec![pending_revert(RevertState::Completed)];
        let (mut session, holder) = loaded(&turns);
        let current = crate::session_history_head(&session);

        let reconciled = reconcile(&mut session, &changes, &holder, false);

        assert_eq!(reconciled.notices, [REVERT_ADOPTED]);
        let pending = session.meta.pending_revert.as_ref().unwrap();
        assert_eq!(
            (pending.original_head, pending.target_head),
            (current, current)
        );
        assert!(files_pending(pending));
        assert_eq!(crate::session_history_head(&session), current);
    }

    #[test_case(true ; "a_files_only_revert_is_dropped")]
    #[test_case(false ; "a_conversation_revert_stays")]
    fn load_clears_a_file_status_the_store_no_longer_holds(files_only: bool) {
        let turns = two_turns();
        let changes = ScriptedChanges::default();
        let (mut session, holder) = loaded(&turns);
        let original_head = crate::session_history_head(&session);
        let current = if files_only {
            original_head
        } else {
            Some(turns.first_reply)
        };
        let stale = RevertStatus {
            pending: vec![pending_revert(RevertState::Completed)],
        };
        session.set_conversation_state(
            current,
            Some(PendingConversationRevert {
                original_head,
                target_head: current,
                file_status: serde_json::to_value(stale).ok(),
            }),
        );

        reconcile(&mut session, &changes, &holder, false);

        let pending = session.meta.pending_revert.as_ref();
        assert_eq!(pending.is_some(), !files_only);
        assert!(pending.is_none_or(|pending| pending.file_status.is_none()));
        assert_eq!(crate::session_history_head(&session), current);
    }

    #[test]
    fn old_meta_with_a_legacy_restore_loads_and_is_cleared() {
        let turns = two_turns();
        let changes = ScriptedChanges::default();
        let (mut session, holder) = loaded(&turns);
        let current = crate::session_history_head(&session).unwrap();
        let legacy: PendingConversationRevert = serde_json::from_value(json!({
            "original_head": current.to_string(),
            "target_head": turns.first_reply.to_string(),
            "original_workspace_head": { "head": current.to_string() },
            "workspace_head": { "head": current.to_string() },
            "file_status": { "status": "failed", "kind": "other", "message": LEGACY_FAILURE },
            "restore_operation": { "kind": "revert", "phase": "intent", "overwrite": false },
        }))
        .unwrap();
        session.set_conversation_state(Some(current), Some(legacy));

        let reconciled = reconcile(&mut session, &changes, &holder, false);

        assert_eq!(reconciled.notices, [LEGACY_RESTORE_CLEARED]);
        assert!(session.meta.pending_revert.is_none());
        assert_eq!(crate::session_history_head(&session), Some(current));
    }

    fn recording(enabled: bool) -> SnapshotsConfig {
        SnapshotsConfig {
            enabled,
            ..SnapshotsConfig::default()
        }
    }

    /// A session in `dir`, with the two turns as its history when it has one.
    fn session_in(dir: &Path, history: bool) -> AppSession {
        let mut session = AppSession::new(MODEL, &dir.to_string_lossy());
        if history {
            session.replace_messages(two_turns().items);
        }
        session
    }

    /// Coverage of `dir`'s store from `session`'s last item, which every
    /// fixture here appends as its newest.
    fn covered_from(dir: &Path, session: &AppSession) -> Option<RecordCoverage> {
        Some(RecordCoverage {
            store: workspace_key(dir).unwrap(),
            since: session.messages().last().map(|item| item.id),
        })
    }

    #[test_case(true ; "on_covers_from_the_newest_item")]
    #[test_case(false ; "off_covers_nothing")]
    fn recording_follows_the_setting(enabled: bool) {
        let dir = TempDir::new().unwrap();
        let mut session = session_in(dir.path(), true);
        session.meta.record_coverage = everything();

        let built = SessionChanges::open(
            &mut session,
            None,
            &ChangeStores::new(Some(factory(&Arc::default()))),
            &recording(enabled),
        );

        assert_eq!(built.recorder.is_some(), enabled);
        assert!(built.local.is_some());
        assert_eq!(
            session.meta.record_coverage,
            covered_from(dir.path(), &session).filter(|_| enabled)
        );
    }

    /// `at_head` is what a file revert at the head then answers, with no
    /// records to find.
    #[test_case(true, false, NO_RECORDED_CHANGES ; "a_session_with_history_is_covered_from_its_newest_item")]
    #[test_case(true, true, RECORDS_UNREACHABLE ; "a_rewound_session_is_covered_from_its_newest_branch")]
    #[test_case(false, false, NO_RECORDED_CHANGES ; "a_new_session_is_covered_whole")]
    fn a_session_without_coverage_is_covered_from_its_newest_item(
        history: bool,
        rewound: bool,
        at_head: &str,
    ) {
        let dir = TempDir::new().unwrap();
        let mut session = session_in(dir.path(), history);
        if rewound {
            let first = session.messages()[0].id;
            session.set_conversation_state(Some(first), None);
        }

        SessionChanges::open(
            &mut session,
            None,
            &ChangeStores::new(Some(factory(&Arc::default()))),
            &recording(true),
        );

        assert_eq!(
            session.meta.record_coverage,
            covered_from(dir.path(), &session)
        );
        let head = crate::session_history_head(&session).map(|id| {
            session
                .messages()
                .iter()
                .find(|item| item.id == id)
                .unwrap()
        });
        let reached =
            select(&RecordIndex::default(), head, &session.meta).map(|selection| selection.seqs);
        assert_eq!(reached, Err(at_head));
    }

    /// The conversation was reverted to the first prompt, then compaction
    /// appended a copy of it, which is the session's last item.
    #[test_case(true ; "a_copy_of_an_unknown_original_counts_from_when_it_was_made")]
    #[test_case(false ; "a_copy_counts_from_its_original")]
    fn a_newest_compaction_copy_is_covered_from_what_it_stands_for(unknown: bool) {
        let dir = TempDir::new().unwrap();
        let turns = two_turns();
        let mut items = turns.items;
        let newest = items.last().unwrap().id;
        let mut copy = items[0].clone();
        copy.id = CaudraId::generate();
        copy.stands_for = Some(if unknown { copy.id } else { turns.first_prompt });
        let made = copy.id;
        items.push(copy);
        let mut session = AppSession::new(MODEL, &dir.path().to_string_lossy());
        session.replace_messages(items);
        session.set_conversation_state(Some(turns.first_prompt), None);

        SessionChanges::open(
            &mut session,
            None,
            &ChangeStores::new(Some(factory(&Arc::default()))),
            &recording(true),
        );

        let since = session
            .meta
            .record_coverage
            .and_then(|coverage| coverage.since);
        assert_eq!(since, Some(if unknown { made } else { newest }));
    }

    #[test]
    fn a_local_cd_is_covered_from_the_newest_item() {
        let turns = two_turns();
        let (mut app, changes) = scripted_app(&turns);
        app.change_stores = ChangeStores::new(Some(factory(&changes)));
        let here = PathBuf::from(&app.state.session.cwd);
        app.state.session_mut().meta.record_coverage = Some(RecordCoverage {
            store: workspace_key(&here).unwrap(),
            since: None,
        });
        let there = TempDir::new().unwrap();

        app.install_working_directory(there.path(), PermissionsConfig::default());

        assert_eq!(
            app.state.session.meta.record_coverage,
            covered_from(there.path(), &app.state.session)
        );
    }

    #[test]
    fn a_load_saves_the_coverage_it_stamps() {
        let mut app = test_app();
        app.change_stores = ChangeStores::new(Some(factory(&Arc::default())));
        let cwd = PathBuf::from(&app.state.session.cwd);
        let mut stored = session_in(&cwd, true);
        stored.save(&app.storage).unwrap();

        app.load_session(stored.id);

        let saved = AppSession::load(stored.id, &app.storage).unwrap();
        assert_eq!(saved.meta.record_coverage, covered_from(&cwd, &saved));
    }

    #[test]
    fn a_remote_cd_keeps_the_coverage_of_its_workspace() {
        let workspace = remote_workspace_session();
        let binding = StoredWorkspaceBinding::new_with_cursor(
            workspace.binding().clone(),
            workspace.cursor().clone(),
            None,
        )
        .unwrap();
        let coverage = Some(RecordCoverage {
            store: binding.change_store_key(),
            since: None,
        });
        let mut session = AppSession::new_with_workspace(MODEL, ".", binding.clone());
        session.replace_messages(two_turns().items);
        session.meta.record_coverage = coverage.clone();
        let moved = WorkspaceCursor::new(
            workspace.binding(),
            workspace.cursor().scope().clone(),
            workspace.cursor().generation(),
            CwdHandle::new(NESTED).unwrap(),
        );
        session
            .replace_workspace_cursor(binding.with_cursor(moved.clone()).unwrap())
            .unwrap();
        let workspace = WorkspaceSession::new(
            workspace.workspace().clone(),
            workspace.binding().clone(),
            moved,
        )
        .unwrap();

        SessionChanges::open(
            &mut session,
            Some(&workspace),
            &ChangeStores::default(),
            &recording(true),
        );

        assert_eq!(session.meta.record_coverage, coverage);
    }

    #[test]
    fn a_remote_session_records_on_its_host() {
        let mut session = AppSession::new(MODEL, "");

        let built = SessionChanges::open(
            &mut session,
            Some(&remote_workspace_session()),
            &ChangeStores::default(),
            &SnapshotsConfig::default(),
        );

        assert!(built.local.is_none());
        assert_eq!(
            built.recorder.as_ref().map(ChangeRecorder::root),
            Some(Path::new(UNREVEALED_ROOT))
        );
    }

    #[test]
    fn only_the_first_binding_of_a_session_abandons_its_open_records() {
        let mut session = AppSession::new(MODEL, "");

        let stores = ChangeStores::default();

        let first = [(); 2].map(|()| {
            SessionChanges::open(&mut session, None, &stores, &SnapshotsConfig::default()).first
        });

        assert_eq!(first, [true, false]);
    }

    /// A session whose records live in a real store for its directory.
    struct Recorded {
        app: App,
        service: Arc<dyn WorkspaceChangeService>,
        workspace: PathBuf,
        holder: RecordHolder,
        _state: TempDir,
    }

    impl Recorded {
        fn new() -> Self {
            let mut app = test_app();
            let workspace = PathBuf::from(&app.state.session.cwd);
            let state = TempDir::new().unwrap();
            let service = WorkcellHost::new(&workspace)
                .unwrap()
                .change_service(&workspace, &StateDir::from_path(state.path().to_path_buf()));
            app.changes.local = Some(Arc::clone(&service));
            app.state.session_mut().meta.record_coverage = everything();
            let holder = holder_of(app.state.session.id).unwrap();
            Self {
                app,
                service,
                workspace,
                holder,
                _state: state,
            }
        }

        fn write(&self, name: &str, content: &str) {
            fs::write(self.workspace.join(name), content).unwrap();
        }

        fn read(&self, name: &str) -> Option<String> {
            fs::read_to_string(self.workspace.join(name)).ok()
        }

        /// One agent call that runs `change` under a record of `scope`.
        fn record(&self, scope: RecordScope, change: impl FnOnce()) {
            let request = RecordRequest {
                scope,
                holder: self.holder.clone(),
                client: client(CaudraId::generate()),
                limits: LIMITS,
            };
            let ticket = smol::block_on(self.service.begin(&request)).unwrap();
            change();
            smol::block_on(self.service.finish(&ticket))
                .unwrap()
                .expect(CHANGE_RECORDED);
        }

        fn revert_twice(&mut self, target: CaudraId, mode: RestoreMode) {
            for _ in 0..2 {
                self.app.revert_to(target, mode);
                self.app.restored_actions();
            }
        }
    }

    fn paths(names: &[&str]) -> RecordScope {
        RecordScope::Paths(
            names
                .iter()
                .map(|name| WorkspacePath::new(*name).unwrap())
                .collect(),
        )
    }

    fn contents(recorded: &Recorded, names: &[&str]) -> Vec<Option<String>> {
        names.iter().map(|name| recorded.read(name)).collect()
    }

    fn written(texts: &[&str]) -> Vec<Option<String>> {
        texts.iter().map(|text| Some((*text).to_owned())).collect()
    }

    #[test]
    fn a_revert_undoes_only_what_the_agent_recorded() {
        let mut recorded = Recorded::new();
        for name in [CHANGED, OTHER, USERS] {
            recorded.write(name, BEFORE);
        }
        let mut items = Vec::new();
        let prompt = push(&mut items, Message::user(PROMPT.into()));
        recorded.record(paths(&[CHANGED, OTHER]), || {
            recorded.write(CHANGED, AFTER);
            recorded.write(OTHER, AFTER);
        });
        push(&mut items, reply());
        recorded.write(USERS, AFTER);
        recorded.app.state.session_mut().replace_messages(items);

        recorded.revert_twice(prompt, RestoreMode::Both);

        assert_eq!(
            contents(&recorded, &[CHANGED, OTHER, USERS]),
            written(&[BEFORE, BEFORE, AFTER])
        );
        assert_eq!(head(&recorded.app), None);
    }

    #[test]
    fn a_file_the_user_edited_since_conflicts_and_nothing_is_written() {
        let mut recorded = Recorded::new();
        recorded.write(CHANGED, BEFORE);
        let mut items = Vec::new();
        let prompt = push(&mut items, Message::user(PROMPT.into()));
        recorded.record(paths(&[CHANGED]), || recorded.write(CHANGED, AFTER));
        push(&mut items, reply());
        recorded.write(CHANGED, LATER);
        recorded.app.state.session_mut().replace_messages(items);

        recorded.revert_twice(prompt, RestoreMode::Files);

        assert_eq!(contents(&recorded, &[CHANGED]), written(&[LATER]));
        assert!(flash(&recorded.app).starts_with(REVERT_CONFLICTS));
        assert!(recorded.app.state.session.meta.pending_revert.is_none());
    }

    #[test]
    fn a_workspace_record_undoes_only_the_files_it_created_and_deleted() {
        let mut recorded = Recorded::new();
        recorded.write(DELETED, BEFORE);
        recorded.write(OTHER, BEFORE);
        let mut items = Vec::new();
        let prompt = push(&mut items, Message::user(PROMPT.into()));
        recorded.record(RecordScope::Workspace, || {
            recorded.write(CREATED, AFTER);
            fs::remove_file(recorded.workspace.join(DELETED)).unwrap();
        });
        push(&mut items, reply());
        recorded.write(USERS, LATER);
        recorded.app.state.session_mut().replace_messages(items);

        recorded.revert_twice(prompt, RestoreMode::Files);

        assert_eq!(
            contents(&recorded, &[CREATED, DELETED, OTHER, USERS]),
            [
                None,
                Some(BEFORE.to_owned()),
                Some(BEFORE.to_owned()),
                Some(LATER.to_owned())
            ]
        );
    }

    #[test]
    fn a_revert_across_a_compaction_restores_the_state_before_the_original() {
        let mut recorded = Recorded::new();
        recorded.write(CHANGED, BEFORE);
        recorded.write(OTHER, BEFORE);
        let mut items = Vec::new();
        push(&mut items, Message::user(PROMPT.into()));
        recorded.record(paths(&[CHANGED]), || recorded.write(CHANGED, AFTER));
        push(&mut items, reply());
        let second = push(&mut items, Message::user(PROMPT.into()));
        recorded.record(paths(&[CHANGED, OTHER]), || {
            recorded.write(CHANGED, LATER);
            recorded.write(OTHER, LATER);
        });
        push(&mut items, reply());
        let summary = push_after(&mut items, None, reply());
        let original = items.iter().find(|item| item.id == second).unwrap().clone();
        let copy = HistoryItem {
            id: CaudraId::generate(),
            parent_id: Some(summary),
            stands_for: Some(second),
            group_id: CaudraId::generate(),
            ..original
        };
        let copied = copy.id;
        items.push(copy);
        recorded.app.state.session_mut().replace_messages(items);

        recorded.revert_twice(copied, RestoreMode::Files);

        assert_eq!(
            contents(&recorded, &[CHANGED, OTHER]),
            written(&[AFTER, BEFORE])
        );
    }
}
