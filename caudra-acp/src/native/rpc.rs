//! The control RPC's wire types: what a native client asks of a session, and what the host
//! answers.
//!
//! A request carries intent only: ids, names, paths, expected revisions and the text a person
//! wrote. It never carries a provider, a model, an MCP handle, a lease, an `Instant` or a
//! channel; the host resolves those from its own config. Who asks is never on the wire either:
//! the host stamps the attachment's controller on every request that names one.
//!
//! Every request has an [`OperationId`] its client picked, which the reply repeats. Ids only
//! grow, so the host refuses one it has seen and never runs an operation twice.

use std::ops::Range;
use std::path::PathBuf;

use caudra_agent::agent::aside::SuggestForm;
use caudra_agent::headless::{GuideError, RewindError, TitleError};
use caudra_agent::native::{
    Project, WireBoundPrefix, WireContextSnapshot, WireLarge, WireMessage, WirePeerAnswer,
    WirePeerCommand, WirePeerRead, WireSelectedMode, WireShellOutput, WireSubagentHistory,
    WireTaskPage, WireTranscriptChunk, WireTranscriptRef, WireValueChunk, WireValueRef,
};
use caudra_agent::permissions::{
    ComposedRow, PermissionAnswer, PermissionRequest, PermissionRowGrant,
};
use caudra_agent::session::anchor::HistoryAnchor;
use caudra_agent::session::changes::{ConversationMove, RestoreReport};
use caudra_agent::session::control::{
    AsideAdmission, AsideRefusal, CancelOutcome, ControlError, ForkDraft, GoalAdmission,
    ModeSelected, PlanChoice, QueueDraft, QueueOutcome, QueueReceipt, QueueRefusal, QueueRemoval,
    QueueWithdrawal, RestoreMode, RestoreOutcome, RestoreRefusal, SessionModel, TaskOperation,
    TaskSwitched, TaskTarget,
};
use caudra_agent::session::query::{QueryAnswer, Revisioned};
use caudra_agent::session::snapshot::SelectedMode;
use caudra_agent::session_fork::BeforePrompt;
use caudra_agent::tools::native::plan::PlanTarget;
use caudra_agent::{CommitRef, McpPromptRef, Mention, PromptAdmission, QueueItemId, TaskCard};
use caudra_config::CacheWarmingMode;
use caudra_hooks::request::{HookError, HookRequest, HookResponse};
use caudra_providers::{Billing, DocumentSource, ImageSource, TokenUsage};
use caudra_storage::autopilot::{AutopilotStopper, DecisionOutcome};
use caudra_storage::background::BackgroundCursor;
use caudra_storage::id::{ItemId, MessageId, SessionId};
use caudra_storage::permission_patterns::PatternDefinition;
use caudra_storage::permission_state::PermissionLifetime;
use caudra_storage::sessions::{PendingConversationRevert, StoredMode, StoredSubagentTaskSpec};
use caudra_storage::usage_ledger::LedgerPurpose;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use strum::VariantNames;

/// The id a client gives a request, unique and growing over every link it opens to the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OperationId(pub u64);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireRequest {
    pub op: OperationId,
    pub operation: WireOperation,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireReply {
    pub op: OperationId,
    pub result: WireResult,
}

pub type WireResult = Result<WireOutcome, WireControlError>;

fn is_false(flag: &bool) -> bool {
    !flag
}

/// What a controller composed, which the host resolves against its own workspace.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WirePrompt {
    pub text: String,
    pub message_id: Option<MessageId>,
    pub images: Vec<ImageSource>,
    pub documents: Vec<WireDocument>,
    pub mentions: Vec<Mention>,
    pub commits: Vec<CommitRef>,
    pub paste_ranges: Vec<Range<usize>>,
    /// The plan the controller drafted the prompt in, which the host resolves as it resolves
    /// the session's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<PlanTarget>,
    /// What the controller ran before the prompt, such as a `!` command and its output, which
    /// the host puts before it as the controller's own front end would.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preamble: Vec<WireMessage>,
    /// The MCP prompt the controller picked, which the host's own servers expand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<McpPromptRef>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub resume: bool,
}

/// A PDF a controller attached, with its bytes as base64, which the host keeps for the run
/// (S5). The controller's media store means nothing on the host, so it never comes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireDocument {
    pub url: String,
    pub filename: Option<String>,
    pub page_count: usize,
    pub data: Option<String>,
}

impl From<&DocumentSource> for WireDocument {
    fn from(document: &DocumentSource) -> Self {
        let DocumentSource {
            url,
            filename,
            page_count,
            stored: _,
            data,
        } = document;
        Self {
            url: url.clone(),
            filename: filename.clone(),
            page_count: *page_count,
            data: data.as_deref().map(str::to_owned),
        }
    }
}

/// The background task a task operation names, as one run of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTaskTarget {
    pub task_id: String,
    pub invocation_id: String,
    pub generation: u64,
}

impl From<TaskTarget> for WireTaskTarget {
    fn from(target: TaskTarget) -> Self {
        let TaskTarget {
            task_id,
            invocation_id,
            generation,
        } = target;
        Self {
            task_id,
            invocation_id,
            generation,
        }
    }
}

impl From<WireTaskTarget> for TaskTarget {
    fn from(target: WireTaskTarget) -> Self {
        let WireTaskTarget {
            task_id,
            invocation_id,
            generation,
        } = target;
        Self {
            task_id,
            invocation_id,
            generation,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireTaskOperation {
    Kill,
    Promote,
}

impl From<TaskOperation> for WireTaskOperation {
    fn from(operation: TaskOperation) -> Self {
        match operation {
            TaskOperation::Kill => Self::Kill,
            TaskOperation::Promote => Self::Promote,
        }
    }
}

impl From<WireTaskOperation> for TaskOperation {
    fn from(operation: WireTaskOperation) -> Self {
        match operation {
            WireTaskOperation::Kill => Self::Kill,
            WireTaskOperation::Promote => Self::Promote,
        }
    }
}

/// A controller's answer to a permission request, as the host's own prompt gives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WirePermissionAnswer {
    AllowOnce,
    AllowSession,
    AllowAlwaysLocal,
    AllowAlwaysGlobal,
    AllowOption {
        option_id: String,
        lifetime: PermissionLifetime,
    },
    AllowComposed {
        rows: Vec<Option<WireComposedRow>>,
    },
    Deny,
    DenyWithGuidance {
        guidance: String,
    },
    DenyAlwaysLocal,
    DenyAlwaysGlobal,
}

/// One remembered row of a composed answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireComposedRow {
    pub grant: WireRowGrant,
    pub lifetime: PermissionLifetime,
}

/// What one resource row of a composed answer grants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireRowGrant {
    Offered {
        option_id: String,
    },
    Written {
        pattern: String,
    },
    Pattern {
        option_id: String,
        definition: Box<PatternDefinition>,
    },
}

impl From<PermissionAnswer> for WirePermissionAnswer {
    fn from(answer: PermissionAnswer) -> Self {
        match answer {
            PermissionAnswer::AllowOnce => Self::AllowOnce,
            PermissionAnswer::AllowSession => Self::AllowSession,
            PermissionAnswer::AllowAlwaysLocal => Self::AllowAlwaysLocal,
            PermissionAnswer::AllowAlwaysGlobal => Self::AllowAlwaysGlobal,
            PermissionAnswer::AllowOption {
                option_id,
                lifetime,
            } => Self::AllowOption {
                option_id,
                lifetime,
            },
            PermissionAnswer::AllowComposed { rows } => Self::AllowComposed {
                rows: rows.into_iter().map(|row| row.map(Into::into)).collect(),
            },
            PermissionAnswer::Deny => Self::Deny,
            PermissionAnswer::DenyWithGuidance(guidance) => Self::DenyWithGuidance { guidance },
            PermissionAnswer::DenyAlwaysLocal => Self::DenyAlwaysLocal,
            PermissionAnswer::DenyAlwaysGlobal => Self::DenyAlwaysGlobal,
        }
    }
}

impl From<WirePermissionAnswer> for PermissionAnswer {
    fn from(answer: WirePermissionAnswer) -> Self {
        match answer {
            WirePermissionAnswer::AllowOnce => Self::AllowOnce,
            WirePermissionAnswer::AllowSession => Self::AllowSession,
            WirePermissionAnswer::AllowAlwaysLocal => Self::AllowAlwaysLocal,
            WirePermissionAnswer::AllowAlwaysGlobal => Self::AllowAlwaysGlobal,
            WirePermissionAnswer::AllowOption {
                option_id,
                lifetime,
            } => Self::AllowOption {
                option_id,
                lifetime,
            },
            WirePermissionAnswer::AllowComposed { rows } => Self::AllowComposed {
                rows: rows.into_iter().map(|row| row.map(Into::into)).collect(),
            },
            WirePermissionAnswer::Deny => Self::Deny,
            WirePermissionAnswer::DenyWithGuidance { guidance } => Self::DenyWithGuidance(guidance),
            WirePermissionAnswer::DenyAlwaysLocal => Self::DenyAlwaysLocal,
            WirePermissionAnswer::DenyAlwaysGlobal => Self::DenyAlwaysGlobal,
        }
    }
}

impl From<ComposedRow> for WireComposedRow {
    fn from(row: ComposedRow) -> Self {
        let ComposedRow { grant, lifetime } = row;
        let grant = match grant {
            PermissionRowGrant::Offered(option_id) => WireRowGrant::Offered { option_id },
            PermissionRowGrant::Written(pattern) => WireRowGrant::Written { pattern },
            PermissionRowGrant::Pattern {
                option_id,
                definition,
            } => WireRowGrant::Pattern {
                option_id,
                definition,
            },
        };
        Self { grant, lifetime }
    }
}

impl From<WireComposedRow> for ComposedRow {
    fn from(row: WireComposedRow) -> Self {
        let WireComposedRow { grant, lifetime } = row;
        let grant = match grant {
            WireRowGrant::Offered { option_id } => PermissionRowGrant::Offered(option_id),
            WireRowGrant::Written { pattern } => PermissionRowGrant::Written(pattern),
            WireRowGrant::Pattern {
                option_id,
                definition,
            } => PermissionRowGrant::Pattern {
                option_id,
                definition,
            },
        };
        Self { grant, lifetime }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireOperation {
    /// How an operation a dropped link left unanswered ended, answered once it has.
    Status {
        of: OperationId,
    },
    SetModel {
        spec: String,
    },
    SetMode {
        mode: StoredMode,
        /// Leaves the session on the model in force, as a tab moving the model itself does,
        /// rather than the one the mode was last left on.
        #[serde(default, skip_serializing_if = "is_false")]
        kept: bool,
        /// The plan the controller plans in, which runs nobody prompted read too.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan: Option<PlanTarget>,
    },
    SetThinking {
        thinking: String,
    },
    SetFast {
        fast: bool,
    },
    Rewind {
        message: Option<MessageId>,
    },
    Revert {
        at: HistoryAnchor,
        mode: WireRestoreMode,
    },
    Unrevert,
    /// Forks the session into one the host runs, whole or as far as `at` reaches.
    Fork {
        at: Option<HistoryAnchor>,
    },
    /// Starts the plan `target` names in a fresh session the host runs, as a tab's Clear and
    /// implement does in process. The session keeps running.
    ClearAndImplement {
        target: PlanTarget,
        content: String,
        header: String,
    },
    Transition {
        transition: WireTransition,
    },
    AsideStart {
        task_id: Option<String>,
        kind: WireAsideKind,
        header: String,
        prompt: WirePrompt,
    },
    AsideStop {
        run_id: u64,
    },
    AsideForget {
        task_id: Option<String>,
        clarifying: bool,
    },
    GoalSet {
        condition: String,
    },
    GoalClear,
    GoalLimit {
        limit: u32,
    },
    Autopilot {
        request: WireAutopilotRequest,
    },
    GuideTask {
        task_id: String,
        prompt: WirePrompt,
        interrupt: bool,
    },
    RunLearner,
    RetryNow {
        task_id: Option<String>,
    },
    SwitchConversation {
        task_id: Option<String>,
        model: Option<String>,
        thinking: Option<String>,
    },
    SwitchTask {
        task_id: String,
        model: Option<String>,
        thinking: Option<String>,
    },
    Compact,
    Run {
        command: WireAgentCommand,
    },
    CancelRun {
        run_id: Option<u64>,
    },
    SetTitle {
        title: String,
    },
    Answer {
        request_id: String,
        payload: String,
    },
    PermissionAnswer {
        request_id: String,
        answer: WirePermissionAnswer,
    },
    /// Has the session take up the host's settings as they stand.
    ReloadSettings,
    CommitSelection {
        spec: String,
        thinking: String,
        fast: bool,
    },
    Mcp {
        command: WireMcpCommand,
    },
    HookSignal {
        signal: WireHookSignal,
    },
    ClientSpend {
        spend: WireClientSpend,
    },
    /// Runs the action a live tool buffer offers, on the host.
    BufferAction {
        buffer_id: u64,
        action: String,
        row: usize,
    },
    QueueWithdraw,
    QueueSubmit {
        prompt: WirePrompt,
        admission: PromptAdmission,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan_choice: Option<PlanChoice>,
        /// The client shows the prompt already, so it runs alone and unannounced.
        #[serde(default, skip_serializing_if = "is_false")]
        displayed: bool,
    },
    QueueCompact {
        message_id: MessageId,
    },
    QueueEdit {
        id: QueueItemId,
        expected_revision: Option<u64>,
        prompt: WirePrompt,
    },
    QueueBeginEdit {
        id: QueueItemId,
        expected_revision: Option<u64>,
        /// The running task whose guidance this and the other queue operations naming one
        /// change, in place of the session's queue. Their `expected_revision` is not checked.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
    },
    QueueFinishEdit {
        id: QueueItemId,
        expected_revision: Option<u64>,
        prompt: WirePrompt,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
    },
    QueueCancelEdit {
        id: QueueItemId,
        expected_revision: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
    },
    QueueMove {
        id: QueueItemId,
        expected_revision: Option<u64>,
        up: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
    },
    QueueRemove {
        id: QueueItemId,
        expected_revision: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
    },
    QueueSetAdmission {
        id: QueueItemId,
        expected_revision: Option<u64>,
        admission: PromptAdmission,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
    },
    QueuePause {
        paused: bool,
    },
    QueueSetDelivery {
        together: bool,
        expected_revision: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
    },
    QueueHold {
        id: QueueItemId,
        expected_revision: Option<u64>,
    },
    /// Sends a held prompt to wait in the queue (native only).
    QueueRelease {
        id: QueueItemId,
        expected_revision: Option<u64>,
    },
    /// Changes what the attachment holds of the session, until it changes it again or the
    /// attachment ends.
    ControllerHold {
        hold: WireHold,
    },
    /// Reads what the session's runtime holds, answered with the revision it read.
    Query {
        query: WireQuery,
    },
    /// Reads a chunk of what this link was sent a reference to. The link answers it from what
    /// it holds, so it never reaches the session.
    Read {
        read: WireRead,
    },
    /// Reads the session's peer registration as the host's own tab reads it.
    PeerRead {
        read: WirePeerRead,
    },
    /// Acts on the session's peer registration as the host's own tab does, answered with what
    /// the registration made of it or why it refused.
    Peer {
        command: WirePeerCommand,
    },
    /// Kills or promotes a run of one of the session's background tasks.
    Task {
        target: WireTaskTarget,
        operation: WireTaskOperation,
    },
    /// Stops one foreground shell command, under the gate a task's kill takes.
    ShellStop {
        execution_id: String,
    },
    /// Resumes what the session's reopening found cut off and left to a tab's `/continue`,
    /// under the gate a task's kill takes.
    ResumeInterrupted,
    /// What the hook runtime's public request carries, as an SDK sends it.
    Hook {
        request: HookRequest,
    },
    /// Hides the session from the host's other clients while `private`, or shows it again, as
    /// the tab that opened it does with its own publication.
    SetPrivate {
        private: bool,
    },
    /// Holds the runs the session starts on its own account while the tab's removal of
    /// `worktree` decides whether it leaves, answered with whether a run was current or picked
    /// before the hold. `None` lets them go, as the link ending does.
    Vacate {
        worktree: Option<PathBuf>,
    },
    /// Holds the session's background tasks still for a workspace transition the tab runs,
    /// answered once they are. Without `hold` it lets them go, as the link ending does and as a
    /// move the link asks of the session does.
    HoldTransition {
        hold: bool,
    },
}

impl WireOperation {
    /// Whether the operation only reads, which an observing link may still ask.
    pub fn reads(&self) -> bool {
        matches!(
            self,
            Self::Status { .. } | Self::Query { .. } | Self::Read { .. } | Self::PeerRead { .. }
        )
    }
}

/// A chunk of a reference this link was sent, from `start`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireRead {
    /// Transcript items from item `start` of the transcript a snapshot names.
    Transcript {
        reference: WireTranscriptRef,
        start: usize,
    },
    /// The JSON of a held value or frame from byte `start`.
    Value {
        reference: WireValueRef,
        start: usize,
    },
}

/// What a [`WireRead`] read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireChunk {
    Transcript(WireTranscriptChunk),
    Value(WireValueChunk),
}

/// What a controller holds of a session on facts only it knows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireHold {
    NextTurn {
        ready: bool,
    },
    AutomaticRuns {
        ready: bool,
        heard: Option<u64>,
    },
    HookDelivery {
        ready: bool,
    },
    Peer {
        blocked: bool,
        paused: bool,
    },
    Submissions {
        prompt: Option<String>,
        goal: Option<String>,
    },
    Dispatch {
        allowed: bool,
    },
    DecidesImplement {
        decides: bool,
    },
    /// The reply on the plan run `chosen_by` chose to implement. No opening leaves the plan to
    /// the person.
    Implement {
        chosen_by: u64,
        opening: Option<WireImplementOpening>,
    },
}

/// The opening of a run that implements a plan, as the controller that decided it wrote it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireImplementOpening {
    /// The autopilot decision the run carries out.
    pub seq: u32,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireRestoreMode {
    Conversation,
    Files,
    Both,
}

impl From<WireRestoreMode> for RestoreMode {
    fn from(mode: WireRestoreMode) -> Self {
        match mode {
            WireRestoreMode::Conversation => Self::Conversation,
            WireRestoreMode::Files => Self::Files,
            WireRestoreMode::Both => Self::Both,
        }
    }
}

/// A move in place, by what the host resolves it from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireTransition {
    Profile { name: String },
    Rebind { cwd: PathBuf },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireAsideKind {
    Question,
    NewThread,
    CatchUp,
    /// A question about the question form waiting on an answer, with the form as `context`.
    Clarify {
        context: String,
    },
    /// A suggested answer to the form `context` shows, whose reply must match the schema
    /// `form` gives.
    Suggest {
        context: String,
        form: SuggestForm,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireAutopilotRequest {
    Engage { goal: Option<String> },
    EngageOwningGoal,
    Stop { by: AutopilotStopper },
    Settle { seq: u32, outcome: DecisionOutcome },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireAgentCommand {
    Cancel { run_id: u64 },
    CancelAll,
    CancelSubagent { tool_use_id: String },
    RetryNow,
    CacheWarming { mode: CacheWarmingMode },
    PrefixChanged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireMcpCommand {
    Toggle { server: String, enabled: bool },
    Reconnect { server: String },
    TrustOnce { server: String },
    TrustProject { server: String },
    Reject { server: String },
}

/// What a person at a controller tells the session's hooks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireHookSignal {
    HumanInput,
    Pause,
}

/// What a controller spent for the session outside its runs, as `/extract` does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireClientSpend {
    pub provider: String,
    #[serde(rename = "account")]
    pub provider_account: Option<String>,
    pub model: String,
    pub usage: TokenUsage,
    pub cost: Option<f64>,
    pub billing: Billing,
    /// The [`LedgerPurpose`] storage name. A peer from before it was sent
    /// spent only on `/extract`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
}

impl WireClientSpend {
    /// What the spend was for, `/extract` when the peer did not say or named
    /// a purpose this build does not know.
    pub fn ledger_purpose(&self) -> LedgerPurpose {
        self.purpose
            .as_deref()
            .and_then(LedgerPurpose::from_storage_name)
            .unwrap_or(LedgerPurpose::Extract)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireOutcome {
    Done,
    Flag {
        value: bool,
    },
    Status {
        status: WireOperationStatus,
    },
    Model {
        model: WireSessionModel,
    },
    ModeSelected {
        mode: WireSelectedMode,
        model: WireSessionModel,
    },
    Thinking {
        thinking: String,
    },
    Restored(Box<WireRestored>),
    Forked {
        session: SessionId,
        draft: Option<WireDraft>,
        warning: Option<String>,
    },
    Implemented {
        session: SessionId,
        warning: Option<String>,
    },
    Transitioned {
        boundary_run_id: u64,
        rewrite_generation: u64,
    },
    Aside {
        admission: WireAsideAdmission,
    },
    Goal {
        admission: WireGoalAdmission,
    },
    GoalCleared {
        condition: Option<String>,
    },
    Autopilot {
        engaged: bool,
        goal: Option<WireGoalAdmission>,
    },
    TaskGuided {
        task_id: String,
        state: WireTaskGuideState,
    },
    TaskSwitched {
        switched: WireTaskSwitched,
    },
    Cancel {
        outcome: WireCancelOutcome,
    },
    QueueAdmission {
        outcome: WireQueueOutcome,
        sequence: u64,
    },
    QueueWithdrawal {
        revision: u64,
        removed: Vec<WireQueueRemoval>,
    },
    QueueDraft {
        draft: Option<WireDraft>,
    },
    QueueRemoved {
        removed: Option<WireQueueRemoval>,
    },
    Query {
        revision: u64,
        answer: Box<WireQueryAnswer>,
    },
    /// What a read read: `None` once the link released the value it names, or the transcript
    /// was rewritten since the reference was taken.
    Chunk {
        chunk: Option<WireChunk>,
    },
    Task {
        card: Box<TaskCard>,
    },
    /// The hook runtime's answer, its refusal included, as its public contract says.
    Hook {
        result: Result<HookResponse, HookError>,
    },
    /// What the session's peer registration answered, its refusal included.
    Peer {
        result: Result<Box<WirePeerAnswer>, String>,
    },
}

/// A read a controller asks of the session's runtime. The host resolves a preview's models and
/// thinking from its own config.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireQuery {
    ToolsPreview {
        profile: String,
        model: String,
        chat_model: String,
        thinking: String,
        mode: WireSelectedMode,
        session_plan: bool,
        cwd: String,
    },
    /// The context the main conversation's request captured, or a task's.
    Context {
        task_id: Option<String>,
    },
    SubagentHistory,
    RequestPrefix {
        task_id: Option<String>,
    },
    PendingRequest {
        request_id: String,
    },
    /// A page of the task archive, older than `before` or from the newest.
    TaskHistory {
        before: Option<BackgroundCursor>,
    },
    /// A task's latest invocation, archived or not.
    TaskStatus {
        id: String,
    },
    /// The transcript an invocation last saved.
    TaskTranscript {
        invocation: String,
    },
    /// The transcript an interrupted task saved before the session's reopening, as its chat
    /// shows it, answered as a [`WireQueryAnswer::TaskTranscript`].
    InterruptedTranscript {
        task_id: String,
    },
    /// A shell command's output, live or kept, or a background shell job's live output.
    ShellOutput {
        execution_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireQueryAnswer {
    ToolsPreview {
        snapshot: Option<WireContextSnapshot>,
    },
    Context {
        snapshot: Option<WireContextSnapshot>,
    },
    SubagentHistory {
        history: WireSubagentHistory,
    },
    RequestPrefix {
        prefix: WireBoundPrefix,
    },
    PendingRequest {
        request: Option<Box<PermissionRequest>>,
    },
    TaskHistory {
        page: WireTaskPage,
    },
    TaskStatus {
        card: Box<TaskCard>,
    },
    TaskTranscript {
        transcript: Option<WireLarge<Vec<WireMessage>>>,
    },
    ShellOutput {
        output: WireShellOutput,
    },
}

impl From<QueryAnswer> for WireQueryAnswer {
    fn from(answer: QueryAnswer) -> Self {
        match answer {
            QueryAnswer::ToolsPreview(snapshot) => Self::ToolsPreview {
                snapshot: snapshot.project(),
            },
            QueryAnswer::Context(snapshot) => Self::Context {
                snapshot: snapshot.project(),
            },
            QueryAnswer::SubagentHistory(history) => Self::SubagentHistory {
                history: history.project(),
            },
            QueryAnswer::RequestPrefix(prefix) => Self::RequestPrefix {
                prefix: prefix.project(),
            },
            QueryAnswer::PendingRequest(request) => Self::PendingRequest { request },
        }
    }
}

impl From<Revisioned<QueryAnswer>> for WireOutcome {
    fn from(Revisioned { revision, value }: Revisioned<QueryAnswer>) -> Self {
        Self::Query {
            revision,
            answer: Box::new(value.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireOperationStatus {
    Settled {
        result: Box<WireResult>,
    },
    /// The host holds no record of it: it never arrived, or was settled so long ago that the
    /// host forgot it.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireSessionModel {
    pub spec: String,
    pub thinking: String,
    pub fast: bool,
}

impl From<SessionModel> for WireSessionModel {
    fn from(model: SessionModel) -> Self {
        let SessionModel {
            model,
            thinking,
            fast,
        } = model;
        Self {
            spec: model.spec(),
            thinking: thinking.to_string(),
            fast,
        }
    }
}

impl From<ModeSelected> for WireOutcome {
    fn from(selected: ModeSelected) -> Self {
        let ModeSelected { mode, model } = selected;
        Self::ModeSelected {
            mode: SelectedMode::from(&mode).project(),
            model: model.into(),
        }
    }
}

/// A restore's answer, with what it left for the controller that asked to follow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireRestored {
    pub outcome: WireRestoreOutcome,
    pub report: Option<WireRestoreReport>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireRestoreOutcome {
    Applied,
    Rewound { before: WireBeforePrompt },
    Preview,
    Unchanged,
    Refused { refusal: WireRestoreRefusal },
}

impl From<RestoreOutcome> for WireRestoreOutcome {
    fn from(outcome: RestoreOutcome) -> Self {
        match outcome {
            RestoreOutcome::Applied => Self::Applied,
            RestoreOutcome::Rewound(before) => Self::Rewound {
                before: (*before).into(),
            },
            RestoreOutcome::Preview => Self::Preview,
            RestoreOutcome::Unchanged => Self::Unchanged,
            RestoreOutcome::Refused(refusal) => Self::Refused {
                refusal: refusal.into(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireBeforePrompt {
    pub message: MessageId,
    pub head: Option<ItemId>,
    pub first: ItemId,
    pub text: String,
    pub images: Vec<ImageSource>,
    pub documents: Vec<DocumentSource>,
}

impl From<BeforePrompt> for WireBeforePrompt {
    fn from(before: BeforePrompt) -> Self {
        let BeforePrompt {
            message,
            head,
            first,
            text,
            images,
            documents,
        } = before;
        Self {
            message,
            head,
            first,
            text,
            images,
            documents,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireRestoreRefusal {
    Busy,
    Target { detail: String },
    Files { detail: String },
    Unsettled { detail: String },
    History { detail: String },
}

impl From<RestoreRefusal> for WireRestoreRefusal {
    fn from(refusal: RestoreRefusal) -> Self {
        match refusal {
            RestoreRefusal::Busy => Self::Busy,
            RestoreRefusal::Target(detail) => Self::Target { detail },
            RestoreRefusal::Files(detail) => Self::Files { detail },
            RestoreRefusal::Unsettled(detail) => Self::Unsettled { detail },
            RestoreRefusal::History(detail) => Self::History { detail },
        }
    }
}

/// What a restore left for the controller that asked for it to follow: where the conversation
/// stands, the revert it stands in, and what the person is told.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireRestoreReport {
    pub notice: Option<String>,
    pub files_moved: bool,
    pub history_head: Option<ItemId>,
    pub pending_revert: Option<PendingConversationRevert>,
    pub conversation: Option<WireConversationMove>,
}

impl From<RestoreReport> for WireRestoreReport {
    fn from(report: RestoreReport) -> Self {
        let RestoreReport {
            notice,
            files_moved,
            history_head,
            pending_revert,
            conversation,
        } = report;
        Self {
            notice,
            files_moved,
            history_head,
            pending_revert,
            conversation: conversation.map(Into::into),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireConversationMove {
    pub head: Option<ItemId>,
    pub pending: Option<PendingConversationRevert>,
    pub draft: Option<WireDraft>,
}

impl From<ConversationMove> for WireConversationMove {
    fn from(moved: ConversationMove) -> Self {
        let ConversationMove {
            head,
            pending,
            draft,
        } = moved;
        Self {
            head,
            pending,
            draft: draft.map(|(text, images)| WireDraft {
                text,
                images,
                paste_ranges: Vec::new(),
            }),
        }
    }
}

/// A prompt handed back to the composer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireDraft {
    pub text: String,
    pub images: Vec<ImageSource>,
    pub paste_ranges: Vec<Range<usize>>,
}

impl From<ForkDraft> for WireDraft {
    fn from(draft: ForkDraft) -> Self {
        let ForkDraft { text, images } = draft;
        Self {
            text,
            images,
            paste_ranges: Vec::new(),
        }
    }
}

impl From<QueueDraft> for WireDraft {
    fn from(draft: QueueDraft) -> Self {
        let QueueDraft {
            text,
            images,
            paste_ranges,
        } = draft;
        Self {
            text,
            images,
            paste_ranges,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireAsideAdmission {
    /// The answer streams as the session's aside events for `run_id`.
    Started {
        run_id: u64,
    },
    Busy,
    Unready,
    Refused {
        refusal: WireAsideRefusal,
    },
}

impl From<AsideAdmission> for WireAsideAdmission {
    fn from(admission: AsideAdmission) -> Self {
        match admission {
            AsideAdmission::Started { run_id, .. } => Self::Started { run_id },
            AsideAdmission::Busy => Self::Busy,
            AsideAdmission::Unready => Self::Unready,
            AsideAdmission::Refused(refusal) => Self::Refused {
                refusal: refusal.into(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireAsideRefusal {
    NoConversation,
    Unreadable { detail: String },
    NothingToCatchUp,
}

impl From<AsideRefusal> for WireAsideRefusal {
    fn from(refusal: AsideRefusal) -> Self {
        match refusal {
            AsideRefusal::NoConversation => Self::NoConversation,
            AsideRefusal::Unreadable(detail) => Self::Unreadable { detail },
            AsideRefusal::NothingToCatchUp => Self::NothingToCatchUp,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireGoalAdmission {
    Started { run_id: u64 },
    Pending,
    Refused { refusal: WireQueueRefusal },
}

impl From<GoalAdmission> for WireGoalAdmission {
    fn from(admission: GoalAdmission) -> Self {
        match admission {
            GoalAdmission::Started { run_id } => Self::Started { run_id },
            GoalAdmission::Pending => Self::Pending,
            GoalAdmission::Refused(refusal) => Self::Refused {
                refusal: refusal.into(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireQueueRefusal {
    PlanChoice,
    Closed,
    Held,
    Busy,
    AdmissionBlocked { reason: String },
}

impl From<QueueRefusal> for WireQueueRefusal {
    fn from(refusal: QueueRefusal) -> Self {
        match refusal {
            QueueRefusal::PlanChoice => Self::PlanChoice,
            QueueRefusal::Closed => Self::Closed,
            QueueRefusal::Held => Self::Held,
            QueueRefusal::Busy => Self::Busy,
            QueueRefusal::AdmissionBlocked(reason) => Self::AdmissionBlocked { reason },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireQueueOutcome {
    Started { id: QueueItemId, run_id: u64 },
    Queued { id: QueueItemId, position: usize },
    Steered { id: QueueItemId, position: usize },
    Replaced { id: QueueItemId, run_id: u64 },
    Refused { refusal: WireQueueRefusal },
}

impl From<QueueOutcome> for WireQueueOutcome {
    fn from(outcome: QueueOutcome) -> Self {
        match outcome {
            QueueOutcome::Started { id, run_id } => Self::Started { id, run_id },
            QueueOutcome::Queued(QueueReceipt { id, position }) => Self::Queued { id, position },
            QueueOutcome::Steered(QueueReceipt { id, position }) => Self::Steered { id, position },
            QueueOutcome::Replaced { id, run_id } => Self::Replaced { id, run_id },
            QueueOutcome::Refused(refusal) => Self::Refused {
                refusal: refusal.into(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireQueueRemoval {
    pub id: QueueItemId,
    pub message_id: Option<MessageId>,
}

impl From<QueueRemoval> for WireQueueRemoval {
    fn from(removal: QueueRemoval) -> Self {
        let QueueRemoval { id, message_id } = removal;
        Self { id, message_id }
    }
}

impl From<QueueWithdrawal> for WireOutcome {
    fn from(withdrawal: QueueWithdrawal) -> Self {
        let QueueWithdrawal { revision, removed } = withdrawal;
        Self::QueueWithdrawal {
            revision,
            removed: removed.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireTaskGuideState {
    Managed {
        state: String,
    },
    LiveSubagent,
    /// The guidance continues a stopped task under `call_id`, its admission settled.
    Continuing {
        call_id: String,
        admitted: Result<Box<TaskCard>, String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireTaskSwitched {
    Live,
    Retargeted { spec: Box<StoredSubagentTaskSpec> },
}

impl From<TaskSwitched> for WireTaskSwitched {
    fn from(switched: TaskSwitched) -> Self {
        match switched {
            TaskSwitched::Live => Self::Live,
            TaskSwitched::Retargeted(spec) => Self::Retargeted {
                spec: Box::new(spec),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireCancelOutcome {
    Cancelled { run_id: u64 },
    Stale { current: Option<u64> },
    NotIssued,
    Idle,
}

impl From<CancelOutcome> for WireCancelOutcome {
    fn from(outcome: CancelOutcome) -> Self {
        match outcome {
            CancelOutcome::Cancelled { run_id } => Self::Cancelled { run_id },
            CancelOutcome::Stale { current } => Self::Stale { current },
            CancelOutcome::NotIssued => Self::NotIssued,
            CancelOutcome::Idle => Self::Idle,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireControlError {
    #[error("The session has ended")]
    Closed,
    #[error("This session runtime cannot {capability}")]
    Unsupported { capability: String },
    #[error("A session request is already being handled")]
    Reentrant,
    #[error("session {session_id} has active or queued work")]
    Busy { session_id: SessionId },
    #[error("The worktree this session works in is being removed")]
    BeingRemoved,
    #[error("The session changed before task control began")]
    StaleTask,
    #[error("The queue changed from revision {expected} to {actual}")]
    StaleQueue { expected: u64, actual: u64 },
    #[error("Queued prompt {id} is being edited")]
    QueueEditing { id: QueueItemId },
    #[error("{message}")]
    Failed { message: String },
    /// The host refused the request before the session saw it.
    #[error("{message}")]
    Refused { message: String },
    /// The request reused an id the host already took, so it did not run again.
    #[error("operation {} was already taken", op.0)]
    Duplicate { op: OperationId },
    /// A refusal whose kind the front end acts on, as the session's own typed error names it.
    #[error("{}", ControlError::from(error.clone()))]
    Invalid { error: WireInvalid },
}

/// The typed refusals of a title, guidance or rewind, but for the ones that carry an error of
/// storage or history, which reach the front end as their text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireInvalid {
    TitleEnded,
    TitleUnstored,
    TitleTooLong,
    GuideEmpty,
    GuideTooLarge,
    GuideUnknownTask { task: String },
    GuideRefused { message: String },
    RewindUnknownPrompt { prompt: MessageId },
    RewindNoPrompt,
    RewindPromptsWaiting,
    RewindBusy,
    RewindEnded,
    RewindUnstored,
    RewindUnknownAnchor { message: String },
}

impl WireInvalid {
    fn of(error: &ControlError) -> Option<Self> {
        Some(match error {
            ControlError::Title(TitleError::Ended) => Self::TitleEnded,
            ControlError::Title(TitleError::Unstored) => Self::TitleUnstored,
            ControlError::Title(TitleError::TooLong) => Self::TitleTooLong,
            ControlError::Guide(GuideError::Empty) => Self::GuideEmpty,
            ControlError::Guide(GuideError::TooLarge) => Self::GuideTooLarge,
            ControlError::Guide(GuideError::UnknownTask(task)) => {
                Self::GuideUnknownTask { task: task.clone() }
            }
            ControlError::Guide(GuideError::Refused(message)) => Self::GuideRefused {
                message: message.clone(),
            },
            ControlError::Rewind(RewindError::UnknownPrompt(prompt)) => {
                Self::RewindUnknownPrompt { prompt: *prompt }
            }
            ControlError::Rewind(RewindError::NoPrompt) => Self::RewindNoPrompt,
            ControlError::Rewind(RewindError::PromptsWaiting) => Self::RewindPromptsWaiting,
            ControlError::Rewind(RewindError::Busy) => Self::RewindBusy,
            ControlError::Rewind(RewindError::Ended) => Self::RewindEnded,
            ControlError::Rewind(RewindError::Unstored) => Self::RewindUnstored,
            ControlError::Rewind(RewindError::UnknownAnchor(error)) => Self::RewindUnknownAnchor {
                message: error.to_string(),
            },
            _ => return None,
        })
    }
}

impl From<ControlError> for WireControlError {
    fn from(error: ControlError) -> Self {
        if let Some(error) = WireInvalid::of(&error) {
            return Self::Invalid { error };
        }
        match error {
            ControlError::Closed => Self::Closed,
            ControlError::Unsupported(capability) => Self::Unsupported {
                capability: capability.to_string(),
            },
            ControlError::Reentrant => Self::Reentrant,
            ControlError::Busy { session_id } => Self::Busy { session_id },
            ControlError::BeingRemoved => Self::BeingRemoved,
            ControlError::StaleTask => Self::StaleTask,
            ControlError::StaleQueue { expected, actual } => Self::StaleQueue { expected, actual },
            ControlError::QueueEditing { id } => Self::QueueEditing { id },
            error @ (ControlError::OutcomeUnknown { .. }
            | ControlError::Failed(_)
            | ControlError::Title(_)
            | ControlError::Guide(_)
            | ControlError::Rewind(_)
            | ControlError::QueueRefused(_)
            | ControlError::Hook(_)) => Self::Failed {
                message: error.to_string(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    const NOTICE: &str = "Reverted 2 files";
    const DRAFT: &str = "the prompt handed back";
    const SPEND_PROVIDER: &str = "anthropic";
    const SPEND_MODEL: &str = "claude-haiku-4-5";
    const UNKNOWN_PURPOSE: &str = "a_purpose_from_a_newer_peer";

    /// A side spend keeps the purpose its peer named, and one from a peer
    /// that names none, or none this build knows, files as `/extract`.
    #[test_case(Some(LedgerPurpose::ChangeRequest.storage_name()), LedgerPurpose::ChangeRequest ; "named_purpose")]
    #[test_case(None, LedgerPurpose::Extract ; "older_peer")]
    #[test_case(Some(UNKNOWN_PURPOSE), LedgerPurpose::Extract ; "unknown_purpose")]
    fn a_client_spend_reads_its_purpose(purpose: Option<&str>, expected: LedgerPurpose) {
        let mut sent = json!({
            "provider": SPEND_PROVIDER,
            "account": null,
            "model": SPEND_MODEL,
            "usage": TokenUsage::default(),
            "cost": null,
            "billing": Billing::Api,
        });
        if let Some(purpose) = purpose {
            sent["purpose"] = purpose.into();
        }

        let spend: WireClientSpend = serde_json::from_value(sent).expect("a spend deserializes");

        assert_eq!(spend.ledger_purpose(), expected);
    }

    fn pending() -> PendingConversationRevert {
        PendingConversationRevert {
            original_head: Some(ItemId::generate()),
            target_head: Some(ItemId::generate()),
            file_status: Some(json!({ "pending": 1 })),
        }
    }

    /// Every field of a restore report reaches the wire, and reads back as sent.
    #[test]
    fn a_restore_report_projects_every_field() {
        let (head, moved_head) = (ItemId::generate(), ItemId::generate());
        let report = RestoreReport {
            notice: Some(NOTICE.into()),
            files_moved: true,
            history_head: Some(head),
            pending_revert: Some(pending()),
            conversation: Some(ConversationMove {
                head: Some(moved_head),
                pending: Some(pending()),
                draft: Some((DRAFT.into(), Vec::new())),
            }),
        };
        let expected = WireRestoreReport {
            notice: report.notice.clone(),
            files_moved: true,
            history_head: Some(head),
            pending_revert: report.pending_revert.clone(),
            conversation: Some(WireConversationMove {
                head: Some(moved_head),
                pending: report
                    .conversation
                    .as_ref()
                    .and_then(|moved| moved.pending.clone()),
                draft: Some(WireDraft {
                    text: DRAFT.into(),
                    images: Vec::new(),
                    paste_ranges: Vec::new(),
                }),
            }),
        };

        let wire = WireRestoreReport::from(report);
        assert_eq!(wire, expected);
        let sent = serde_json::to_vec(&wire).expect("a report serializes");
        let read: WireRestoreReport = serde_json::from_slice(&sent).expect("a report decodes");
        assert_eq!(read, expected);
    }
}
