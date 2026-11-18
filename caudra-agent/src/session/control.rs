use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::future::Future;
use std::ops::Range;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use caudra_automation::request::{
    AutomationError, AutomationRequest, AutomationResponse, SessionSignal,
};
use caudra_config::{CacheWarmingMode, PermissionsConfig};
use caudra_providers::{Billing, HistoryItem, Message, Model, ThinkingConfig, TokenUsage};
use caudra_storage::autopilot::{AutopilotStopper, DecisionOutcome};
use caudra_storage::id::{ControllerId, MessageId, SessionId, SessionRef};
use caudra_storage::sessions::{
    SessionLease, SessionMeta, StoredImage, StoredMode, StoredPasteRange, StoredPromptAdmission,
    StoredQueuedDraft, StoredQueuedPrompt, StoredSubagentTaskSpec,
};
use caudra_storage::usage_ledger::LedgerPurpose;
use caudra_storage::workspace_binding::StoredWorkspaceBinding;
use caudra_workflow::{WorkflowError, WorkflowRequest, WorkflowResponse};
use caudra_workspace::{WorkspaceCursor, WorkspaceSession};
use flume::TryRecvError;
use serde::{Deserialize, Serialize};
#[cfg(debug_assertions)]
use strum::EnumDiscriminants;
use strum::{EnumIter, IntoEnumIterator};

use crate::agent::aside::{AsideQuestion, AsideReply, catch_up_question};
use crate::automation::handle::AutomationHandle;
use crate::background::{BackgroundTasks, MAX_REQUEST_BYTES};
use crate::headless::{GuideError, RewindError, TitleError};
use crate::peers::{PeerAnswer, PeerCommand};
use crate::permissions::PermissionAnswer;
use crate::prompt::profile::{PromptProfileCatalog, SystemPromptProfile};
use crate::remote_project_context::RemoteProjectContext;
use crate::session::anchor::HistoryAnchor;
use crate::session::changes::RestoreReport;
use crate::session::query::{QueryAnswer, Revisioned, SessionQuery};
use crate::session::transition::TransitionHold;
use crate::session::turn::ModelSlot;
use crate::session_fork::BeforePrompt;
use crate::tools::native::plan::PlanTarget;
use crate::types::Answerer;
use crate::workflow::WorkflowHandle;
use crate::{
    AgentConfig, AgentEvent, AgentInput, AgentMode, CommitRef, ConversationControl, ImageSource,
    McpCommand, McpHandle, Mention, PromptAdmission, QueueChangeRefusal, QueueDelivery,
    QueueItemId, SettingsChange, StoredSession, TaskCard,
};

/// Why a session whose worktree a removal holds takes no new prompt.
pub const BEING_REMOVED: &str = "The worktree this session works in is being removed";
/// Why a request to a session on another host ended without its outcome.
pub const OUTCOME_UNKNOWN: &str = "The connection to the session's host dropped before the host answered, so the request may or may not have run";
/// Why a prompt with nothing to send is refused.
pub const EMPTY_PROMPT_ERR: &str = "prompt is empty";
/// Why a prompt or compaction is refused whose message id the conversation
/// already holds, followed by that id.
pub const STORED_MESSAGE_ERR: &str = "the conversation already holds a message with this id";
/// Why a prompt or compaction is refused whose message id an entry still
/// waiting in the queue has, followed by that id.
pub const PENDING_MESSAGE_ERR: &str = "a waiting prompt already has this id";
/// Why a prompt is refused that plans for another target than the session's.
pub const PLAN_TARGET_ERR: &str = "Plan target is unavailable; select Plan again before submitting";
/// Why a fork is refused while a cancelled run is still ending. The TUI refuses a revert with
/// the same text.
pub const FORK_WHILE_CANCELLING: &str = "Wait for the session to become idle before reverting";
/// Why a tab refuses a system prompt or directory switch while a question waits for an answer.
pub const QUESTION_WAITING: &str =
    "Answer the waiting question before switching the system prompt or directory";
/// Why a task control fails in a session that runs no background tasks.
pub const TASK_UNAVAILABLE: &str = "Background tasks are unavailable in this session";

pub enum AgentCommand {
    Cancel { run_id: u64 },
    CancelAll,
    CancelSubagent { tool_use_id: String },
    RetryNow,
    PrefixChanged,
    CacheWarming(CacheWarmingMode),
}

impl AgentCommand {
    pub fn capability(&self) -> UnsupportedControl {
        match self {
            Self::Cancel { .. } => UnsupportedControl::CancelRun,
            Self::CancelAll => UnsupportedControl::CancelAll,
            Self::CancelSubagent { .. } => UnsupportedControl::CancelSubagent,
            Self::RetryNow => UnsupportedControl::RetryNow,
            Self::PrefixChanged | Self::CacheWarming(_) => UnsupportedControl::CacheWarming,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum CancelTarget {
    Current,
    Run(u64),
}

#[derive(Debug, PartialEq, Eq)]
pub enum CancelOutcome {
    Cancelled {
        run_id: u64,
    },
    Stale {
        current: Option<u64>,
    },
    /// No run has that id yet, so the cancel is dropped rather than left to
    /// wait for whichever run later takes it.
    NotIssued,
    Idle,
}

#[derive(Clone, Debug, EnumIter, PartialEq, Eq, PartialOrd, Ord, thiserror::Error)]
pub enum UnsupportedControl {
    #[error("send a prompt")]
    Input,
    #[error("compact conversation history")]
    Compact,
    #[error("rename the conversation")]
    Title,
    #[error("answer a pending question")]
    Answer,
    #[error("rewind conversation history")]
    Rewind,
    #[error("cancel running work")]
    CancelAll,
    #[error("cancel a subagent")]
    CancelSubagent,
    #[error("control prompt cache warming")]
    CacheWarming,
    #[error("guide a task")]
    TaskGuidance,
    #[error("change goal continuation settings")]
    GoalState,
    #[error("control workflows")]
    Workflow,
    #[error("control automations")]
    Automation,
    #[error("cancel a specific run")]
    CancelRun,
    #[error("retry immediately")]
    RetryNow,
    #[error("change a running conversation's settings")]
    LiveSwitch,
    #[error("run the learner on demand")]
    Learner,
    #[error("control the prompt queue")]
    Queue,
    #[error("place, send on, or read the whole of a queued prompt")]
    QueuedPrompts,
    #[error("hold a prompt for the client's Plan choice")]
    PlanChoice,
    #[error("control background tasks")]
    Tasks,
    #[error("attach images or references to task guidance")]
    TaskAttachments,
    #[error("admit a goal without host prompt context")]
    GoalAdmission,
    #[error("control autopilot")]
    Autopilot,
    #[error("control retained aside threads")]
    AsideThreads,
    #[error("rebind a local workspace")]
    LocalWorkspace,
    #[error("rebind a remote workspace")]
    RemoteWorkspace,
    #[error("revert conversation or files")]
    Revert,
    #[error("restore a reverted conversation or files")]
    Unrevert,
    #[error("fork the current conversation")]
    Fork,
    #[error("replace the session history")]
    ResetHistory,
    #[error("switch the system prompt profile")]
    SwitchProfile,
    #[error("reload live settings")]
    ReloadSettings,
    #[error("select settings managed by the session's host")]
    SelectSettings,
    #[error("change MCP servers")]
    Mcp,
    #[error("leave a worktree being removed")]
    Vacate,
    #[error("save a controller's draft and unsent work")]
    ClientState,
    #[error("count a controller's side spend as the session's")]
    ClientSpend,
    #[error("read what the session's runtime holds")]
    Query,
    #[error("change who sees the session")]
    Privacy,
    #[error("act on the session's peer registration")]
    Peer,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ControlCapabilities(BTreeSet<UnsupportedControl>);

impl ControlCapabilities {
    pub fn all() -> Self {
        Self::matching(|_| true)
    }

    pub fn matching(supported: impl Fn(&UnsupportedControl) -> bool) -> Self {
        Self(UnsupportedControl::iter().filter(supported).collect())
    }

    pub fn supports(&self, capability: &UnsupportedControl) -> bool {
        self.0.contains(capability)
    }

    pub fn iter(&self) -> impl Iterator<Item = &UnsupportedControl> {
        self.0.iter()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    #[error("The session has ended")]
    Closed,
    #[error("This session runtime cannot {0}")]
    Unsupported(UnsupportedControl),
    #[error("A session request is already being handled")]
    Reentrant,
    #[error("session {session_id} has active or queued work")]
    Busy { session_id: SessionId },
    #[error("{BEING_REMOVED}")]
    BeingRemoved,
    #[error("The session changed before task control began")]
    StaleTask,
    #[error("The queue changed from revision {expected} to {actual}")]
    StaleQueue { expected: u64, actual: u64 },
    #[error("Queued prompt {id} is being edited")]
    QueueEditing { id: QueueItemId },
    #[error(transparent)]
    QueueRefused(#[from] QueueChangeRefusal),
    /// The host never answered operation `op` before its link dropped, so the request may have
    /// run there or not. Nothing sends it again.
    #[error("{OUTCOME_UNKNOWN} (operation {op})")]
    OutcomeUnknown { op: u64 },
    #[error("{0}")]
    Failed(String),
    #[error(transparent)]
    Title(#[from] TitleError),
    #[error(transparent)]
    Guide(#[from] GuideError),
    #[error(transparent)]
    Rewind(#[from] RewindError),
    #[error(transparent)]
    Workflow(#[from] WorkflowError),
    #[error(transparent)]
    Automation(#[from] AutomationError),
}

impl ControlError {
    /// This error as a controller's queue change reads it: a session that takes no prompts,
    /// whether it stops or a removal holds it, refuses with [`QueueChangeRefusal::Closed`].
    pub fn as_queue_refusal(self) -> Self {
        match self {
            Self::Closed | Self::BeingRemoved => QueueChangeRefusal::Closed.into(),
            error => error,
        }
    }
}

impl From<ControlError> for WorkflowError {
    fn from(error: ControlError) -> Self {
        match error {
            ControlError::Closed | ControlError::Unsupported(UnsupportedControl::Workflow) => {
                Self::Unavailable
            }
            ControlError::Workflow(error) => error,
            error => Self::Internal(error.to_string()),
        }
    }
}

impl From<ControlError> for AutomationError {
    fn from(error: ControlError) -> Self {
        match error {
            ControlError::Closed | ControlError::Unsupported(UnsupportedControl::Automation) => {
                Self::Unavailable
            }
            ControlError::Automation(error) => error,
            error => Self::Internal(error.to_string()),
        }
    }
}

pub trait RunControl: Send + Sync {
    fn run_command(&self, command: AgentCommand) -> Result<(), ControlError>;
}

pub enum LiveCommand {
    Switch(Box<SettingsChange>),
    RetryNow,
}

pub trait LiveControl: Send + Sync {
    fn live_command(&self, command: LiveCommand);
}

pub trait LearnerControl: Send + Sync {
    /// Bypasses the spacing between runs. False once the learner is gone.
    fn run_now(&self) -> bool;
}

impl LiveControl for ConversationControl {
    fn live_command(&self, command: LiveCommand) {
        match command {
            LiveCommand::Switch(change) => self.live.request(*change),
            LiveCommand::RetryNow => self.retry_now.notify(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskTarget {
    pub task_id: String,
    pub invocation_id: String,
    pub generation: u64,
}

impl From<&TaskCard> for TaskTarget {
    fn from(task: &TaskCard) -> Self {
        Self {
            task_id: task.task_id.clone(),
            invocation_id: task.invocation_id.clone(),
            generation: task.generation,
        }
    }
}

pub enum TaskOperation {
    Kill,
    Promote,
}

pub type TaskFuture = Pin<Box<dyn Future<Output = Result<TaskCard, ControlError>> + Send>>;

pub trait TaskControl: Send + Sync {
    fn task_control(&self, target: TaskTarget, operation: TaskOperation) -> TaskFuture;
}

impl TaskControl for BackgroundTasks {
    fn task_control(&self, target: TaskTarget, operation: TaskOperation) -> TaskFuture {
        let tasks = self.clone();
        Box::pin(async move {
            match operation {
                TaskOperation::Kill => {
                    tasks
                        .cancel_invocation(
                            &target.task_id,
                            &target.invocation_id,
                            target.generation,
                        )
                        .await
                }
                TaskOperation::Promote => {
                    tasks
                        .promote_invocation(
                            &target.task_id,
                            &target.invocation_id,
                            target.generation,
                        )
                        .await
                }
            }
            .map_err(ControlError::Failed)
        })
    }
}

pub type WorkflowFuture =
    Pin<Box<dyn Future<Output = Result<WorkflowResponse, WorkflowError>> + Send>>;

pub trait WorkflowControl: Send + Sync {
    fn workflow_control(&self, request: WorkflowRequest) -> WorkflowFuture;
}

impl WorkflowControl for WorkflowHandle {
    fn workflow_control(&self, request: WorkflowRequest) -> WorkflowFuture {
        let handle = self.clone();
        Box::pin(async move { handle.request(request).await })
    }
}

pub type AutomationFuture =
    Pin<Box<dyn Future<Output = Result<AutomationResponse, AutomationError>> + Send>>;

pub trait AutomationControl: Send + Sync {
    fn automation_control(&self, request: AutomationRequest) -> AutomationFuture;
    fn automation_signal(&self, signal: SessionSignal);
}

impl AutomationControl for AutomationHandle {
    fn automation_control(&self, request: AutomationRequest) -> AutomationFuture {
        let handle = self.clone();
        Box::pin(async move { handle.request(request).await })
    }

    fn automation_signal(&self, signal: SessionSignal) {
        self.signal(signal);
    }
}

#[derive(Clone)]
pub struct RunController(flume::Sender<AgentCommand>);

impl RunController {
    pub fn channel() -> (Self, flume::Receiver<AgentCommand>) {
        let (sender, receiver) = flume::unbounded();
        (Self(sender), receiver)
    }
}

impl RunControl for RunController {
    fn run_command(&self, command: AgentCommand) -> Result<(), ControlError> {
        self.0.try_send(command).map_err(|_| ControlError::Closed)
    }
}

pub struct ControlReply<T>(Option<flume::Sender<Result<T, ControlError>>>);

impl<T> ControlReply<T> {
    pub fn channel() -> (Self, flume::Receiver<Result<T, ControlError>>) {
        let (sender, receiver) = flume::bounded(1);
        (Self(Some(sender)), receiver)
    }

    pub fn ignored() -> Self {
        Self(None)
    }

    pub fn send(self, result: Result<T, ControlError>) {
        if let Some(sender) = self.0 {
            let _ = sender.try_send(result);
        }
    }
}

/// What a removal tells a session that agreed to leave its worktree: to
/// go, answering once it has, or, dropped untold, to stay.
pub struct Leave(flume::Receiver<ControlReply<Departed>>);

/// The removal's side of a [`Leave`].
pub struct LeaveOrder(flume::Sender<ControlReply<Departed>>);

/// How a session told to go left the worktree being removed.
#[derive(Debug, PartialEq, Eq)]
pub enum Departed {
    /// It works on in this directory, its move stored.
    Moved(PathBuf),
    /// It closed, its lease free.
    Closed,
}

/// A removal's [`SessionCommand::Vacate`], handed to the session's [`VacateHook`].
pub struct VacateRequest {
    pub root: PathBuf,
    pub destination: Option<PathBuf>,
    pub deadline: Instant,
    pub leave: Leave,
    pub reply: ControlReply<()>,
}

/// Takes a removal's request that the session leave its worktree in place of the runtime's own
/// rule, under which a session told to go closes. A front end whose sessions can move in place
/// supplies it, and fences and saves the session through its runtime as it decides.
pub trait VacateHook: Send + Sync {
    fn vacate(&self, request: VacateRequest);
}

/// What a session waiting on its [`Leave`] has been told so far.
pub enum Verdict {
    Undecided,
    /// Go, answering on this once gone.
    Go(ControlReply<Departed>),
    Stay,
}

impl Leave {
    pub fn pair() -> (LeaveOrder, Self) {
        let (order, leave) = flume::bounded(1);
        (LeaveOrder(order), Self(leave))
    }

    pub fn verdict(&self) -> Verdict {
        match self.0.try_recv() {
            Ok(answer) => Verdict::Go(answer),
            Err(TryRecvError::Empty) => Verdict::Undecided,
            Err(TryRecvError::Disconnected) => Verdict::Stay,
        }
    }

    /// The removal's word once it comes: how to answer having gone, or
    /// `None` to stay.
    pub async fn decided(self) -> Option<ControlReply<Departed>> {
        self.0.recv_async().await.ok()
    }
}

impl LeaveOrder {
    /// Tells the session to go, the answer coming once it has.
    pub fn go(self) -> impl Future<Output = Result<Departed, ControlError>> + Send + use<> {
        let (reply, answer) = ControlReply::channel();
        let _ = self.0.send(reply);
        async move {
            answer
                .recv_async()
                .await
                .unwrap_or(Err(ControlError::Closed))
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum GoalAdmission {
    Started { run_id: u64 },
    Pending,
    Refused(QueueRefusal),
}

pub enum GoalRequest {
    Set {
        condition: String,
        reply: ControlReply<GoalAdmission>,
    },
    Clear {
        reply: ControlReply<Option<String>>,
    },
    SetContinuationLimit {
        limit: u32,
        reply: ControlReply<()>,
    },
    /// Tells every controller the goal the session pursues now, once a front end that admits
    /// goals itself admitted one.
    Announce {
        reply: ControlReply<()>,
    },
}

impl GoalRequest {
    pub fn reject(self, error: ControlError) {
        match self {
            Self::Set { reply, .. } => reply.send(Err(error)),
            Self::Clear { reply } => reply.send(Err(error)),
            Self::SetContinuationLimit { reply, .. } | Self::Announce { reply } => {
                reply.send(Err(error));
            }
        }
    }
}

pub enum AutopilotRequest {
    Engage {
        goal: Option<String>,
    },
    /// Engages owning the goal the session pursues now, which its client set for autopilot.
    EngageOwningGoal,
    Stop {
        by: AutopilotStopper,
    },
    /// Settles decision `seq` as a controller answered the card autopilot left to it.
    Settle {
        seq: u32,
        outcome: DecisionOutcome,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub struct AutopilotReceipt {
    pub engaged: bool,
    pub goal: Option<GoalAdmission>,
}

/// What a side question asks, with what the composer attached, and the line
/// the asker's window heads it with, which differs from the text asked once a
/// custom command expands.
#[derive(Debug)]
pub struct AsideAsk {
    pub header: String,
    pub question: AsideQuestion,
}

impl From<String> for AsideAsk {
    fn from(text: String) -> Self {
        Self {
            header: text.clone(),
            question: AsideQuestion::text(text),
        }
    }
}

impl From<&str> for AsideAsk {
    fn from(text: &str) -> Self {
        Self::from(text.to_owned())
    }
}

impl AsideAsk {
    /// The canned catch-up narrowed to `focus`, headed by a short label so
    /// the window does not repeat the whole prompt.
    pub fn catch_up(focus: &str) -> Self {
        let (header, question) = catch_up_question(focus);
        Self {
            header,
            question: AsideQuestion::text(question),
        }
    }
}

pub enum AsidePrompt {
    Question(AsideAsk),
    /// A question that leaves the thread its conversation kept and starts
    /// another.
    NewThread(AsideAsk),
    /// A catch-up, as [`AsideAsk::catch_up`] asks it, which needs a prompt in
    /// the conversation to catch up on.
    CatchUp(AsideAsk),
    /// A question about the question form waiting on an answer, with
    /// `context`, the form as it stands. It continues the clarifying thread
    /// its conversation keeps apart from the plain one, and never starts a new
    /// one. Only a front end that shows the form asks one: the session's own,
    /// a native client across a link, or an ACP client shown the form as
    /// `_caudra/question`.
    Clarify {
        ask: AsideAsk,
        context: String,
    },
}

#[derive(Debug)]
pub enum AsideAdmission {
    Started {
        run_id: u64,
        completion: flume::Receiver<AsideReply>,
    },
    /// Another side question is still being answered.
    Busy,
    /// The session has sent no request since it opened, so it has no prefix
    /// to ask over yet.
    Unready,
    Refused(AsideRefusal),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AsideRefusal {
    /// No open or finished task has that id.
    NoConversation,
    /// The conversation could not be read, for the reason given.
    Unreadable(String),
    /// A catch-up over a conversation that holds no prompt yet.
    NothingToCatchUp,
}

pub enum AsideRequest {
    Start {
        task_id: Option<String>,
        prompt: AsidePrompt,
        /// Who asks, `None` for the session's own front end.
        controller: Option<Controller>,
        reply: ControlReply<AsideAdmission>,
    },
    Stop {
        run_id: u64,
        reply: ControlReply<bool>,
    },
    /// Drops the thread over `task_id`'s conversation, or its clarification
    /// thread, stopping its run. True when there was one.
    Forget {
        task_id: Option<String>,
        clarifying: bool,
        reply: ControlReply<bool>,
    },
}

impl AsideRequest {
    pub fn reject(self, error: ControlError) {
        match self {
            Self::Start { reply, .. } => reply.send(Err(error)),
            Self::Stop { reply, .. } | Self::Forget { reply, .. } => reply.send(Err(error)),
        }
    }
}

#[derive(Clone)]
pub struct RemoteDirectoryChange {
    pub workspace: WorkspaceSession,
    pub binding: StoredWorkspaceBinding,
    pub context: Arc<RemoteProjectContext>,
    pub display_path: String,
}

pub enum WorkspaceRebindTarget {
    Local {
        cwd: PathBuf,
        permissions: PermissionsConfig,
    },
    Remote {
        previous: WorkspaceCursor,
        change: Box<RemoteDirectoryChange>,
    },
}

/// What a live session moves to in place, at its next admission boundary:
/// the run that ran stays below the boundary, and the queue, the questions
/// waiting and every host's link carry over.
pub enum Transition {
    /// Takes up `history`, and the model it was saved on when one is given.
    Restore {
        history: Vec<HistoryItem>,
        rewrite_generation: u64,
        model: Option<Arc<ModelSlot>>,
    },
    Rebind(Box<WorkspaceRebindTarget>),
    /// [`Self::Rebind`] the session takes up with what a link already holds still of it, so
    /// nothing runs between the link letting go and the move holding its work.
    HeldRebind {
        target: Box<WorkspaceRebindTarget>,
        held: TransitionHold,
    },
    Profile {
        name: String,
        profile: Option<Arc<SystemPromptProfile>>,
    },
}

impl Transition {
    /// The transition as one without a hold, and the hold it was handed.
    pub fn into_held(self) -> (Self, Option<TransitionHold>) {
        match self {
            Self::HeldRebind { target, held } => (Self::Rebind(target), Some(held)),
            transition => (transition, None),
        }
    }

    pub fn capability(&self) -> UnsupportedControl {
        match self {
            Self::Restore { .. } => UnsupportedControl::ResetHistory,
            Self::Rebind(target) | Self::HeldRebind { target, .. } => match target.as_ref() {
                WorkspaceRebindTarget::Local { .. } => UnsupportedControl::LocalWorkspace,
                WorkspaceRebindTarget::Remote { .. } => UnsupportedControl::RemoteWorkspace,
            },
            Self::Profile { .. } => UnsupportedControl::SwitchProfile,
        }
    }
}

/// Where a transition left the session: every run from `boundary_run_id` on
/// belongs to it, over history in `rewrite_generation`.
#[derive(Debug, PartialEq, Eq)]
pub struct TransitionReceipt {
    pub boundary_run_id: u64,
    pub rewrite_generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreMode {
    Conversation,
    Files,
    Both,
}

impl RestoreMode {
    pub fn restores_conversation(self) -> bool {
        matches!(self, Self::Conversation | Self::Both)
    }

    pub fn restores_files(self) -> bool {
        matches!(self, Self::Files | Self::Both)
    }
}

#[derive(Debug, PartialEq)]
pub enum RestoreOutcome {
    Applied,
    Rewound(Box<BeforePrompt>),
    Preview,
    Unchanged,
    Refused(RestoreRefusal),
}

/// How a revert, unrevert or rewind ended, with what the runtime that ran it left for the tab
/// that asked to follow: `None` when it refused before it restored anything.
pub struct Restored {
    pub outcome: RestoreOutcome,
    pub report: Option<RestoreReport>,
}

impl Restored {
    /// A restore that left nothing to follow.
    pub fn unreported(outcome: RestoreOutcome) -> Self {
        Self {
            outcome,
            report: None,
        }
    }
}

/// Why a revert or unrevert left the session as it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreRefusal {
    /// A run, a question or a cancel is under way.
    Busy,
    /// The item is none the conversation can go back to.
    Target(String),
    /// The file half changed nothing, such as for a conflict or missing
    /// records.
    Files(String),
    /// A file operation stopped part way. The session's pending revert says
    /// how far, and Unrevert puts back what it changed.
    Unsettled(String),
    /// The stored conversation could not be read.
    History(String),
}

impl RestoreRefusal {
    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::Busy => None,
            Self::Target(detail)
            | Self::Files(detail)
            | Self::Unsettled(detail)
            | Self::History(detail) => Some(detail),
        }
    }
}

pub struct ForkedSession {
    pub session: StoredSession,
    pub lease: Arc<SessionLease>,
    pub draft: Option<ForkDraft>,
    pub warning: Option<String>,
}

/// A fork the host of a session that runs in another process made of it and runs itself:
/// the session it became there, and what its tab starts from.
pub struct HostFork {
    pub session: SessionId,
    pub draft: Option<ForkDraft>,
    pub warning: Option<String>,
}

pub type HostForking = Pin<Box<dyn Future<Output = Result<HostFork, ControlError>> + Send>>;

/// A plan a Clear and implement hands to a fresh session, which starts on `header` and
/// `content` in Build and takes over the plan `target` names.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanImplementation {
    pub target: PlanTarget,
    pub content: String,
    pub header: String,
}

/// The session the host of a session that runs in another process started a plan's
/// implementation in, and why the plan did not come over whole, when it did not.
#[derive(Debug, Clone, PartialEq)]
pub struct HostImplemented {
    pub session: SessionId,
    pub warning: Option<String>,
}

pub type HostImplementing =
    Pin<Box<dyn Future<Output = Result<HostImplemented, ControlError>> + Send>>;

/// The session a fork becomes when its caller names it, under the lease the
/// caller holds for it. `place`, when given, is where the fork runs instead
/// of where its source does: the directory and the workspace bound there.
pub struct ForkInto {
    pub session: SessionRef,
    pub lease: Arc<SessionLease>,
    pub place: Option<ForkPlace>,
}

pub struct ForkPlace {
    pub cwd: String,
    pub workspace_binding: Option<StoredWorkspaceBinding>,
}

#[derive(Clone)]
pub struct ForkDraft {
    pub text: String,
    pub images: Vec<ImageSource>,
}

/// What a live switch did to the task it named.
#[derive(Debug, PartialEq)]
pub enum TaskSwitched {
    /// The running task takes the change at its next request.
    Live,
    /// The stopped task carries this spec now, for its next continuation.
    Retargeted(StoredSubagentTaskSpec),
}

#[cfg_attr(
    debug_assertions,
    derive(EnumDiscriminants),
    strum_discriminants(name(SessionCommandKind), derive(EnumIter))
)]
pub enum SessionCommand {
    SetModel {
        spec: String,
        reply: ControlReply<SessionModel>,
    },
    SetMode {
        mode: StoredMode,
        /// The plan a controller that keeps its plan names for the mode, planned in and bound
        /// in place of the one the session would pick.
        plan: Option<PlanTarget>,
        /// The model a move to another mode leaves the session on. An ACP controller's pick
        /// takes the remembered one; a native tab says whether it keeps the one in force.
        model: ModeModel,
        reply: ControlReply<ModeSelected>,
    },
    SetThinking {
        thinking: String,
        reply: ControlReply<ThinkingConfig>,
    },
    SetFast {
        fast: bool,
        reply: ControlReply<()>,
    },
    Rewind {
        message: Option<MessageId>,
        reply: ControlReply<Restored>,
    },
    Revert {
        at: HistoryAnchor,
        mode: RestoreMode,
        reply: ControlReply<Restored>,
    },
    Unrevert {
        reply: ControlReply<Restored>,
    },
    /// Forks the whole conversation, or as far as `at` reaches, which a running turn's
    /// prompt stands for when `at` is `None` and a run goes.
    Fork {
        at: Option<HistoryAnchor>,
        into: Option<Box<ForkInto>>,
        reply: ControlReply<ForkedSession>,
    },
    Transition {
        transition: Transition,
        reply: ControlReply<TransitionReceipt>,
    },
    Aside(AsideRequest),
    Goal(GoalRequest),
    Autopilot {
        request: AutopilotRequest,
        reply: ControlReply<AutopilotReceipt>,
    },
    Queue(QueueRequest),
    GuideTask {
        task_id: String,
        message: QueuedMessage,
        interrupt: bool,
        reply: ControlReply<TaskGuideReceipt>,
    },
    RunLearner {
        reply: ControlReply<bool>,
    },
    Conversation {
        task_id: Option<String>,
        command: LiveCommand,
        reply: ControlReply<()>,
    },
    SwitchConversation {
        task_id: Option<String>,
        model: Option<String>,
        thinking: Option<String>,
        reply: ControlReply<()>,
    },
    /// [`Self::Conversation`]'s switch on a task, answering what it did.
    SwitchTask {
        task_id: String,
        change: Box<SettingsChange>,
        reply: ControlReply<TaskSwitched>,
    },
    SendInput {
        input: Box<AgentInput>,
        reply: ControlReply<()>,
    },
    Compact {
        reply: ControlReply<()>,
    },
    Run {
        command: AgentCommand,
        reply: ControlReply<()>,
    },
    CancelRun {
        target: CancelTarget,
        reply: ControlReply<CancelOutcome>,
    },
    SetTitle {
        title: String,
        reply: ControlReply<()>,
    },
    Answer {
        request_id: String,
        payload: String,
        by: Answerer,
        reply: ControlReply<bool>,
    },
    /// Answers the permission request `request_id` names. False when no such request waits,
    /// an error when it waits on and the answer could not be filed.
    PermissionAnswer {
        request_id: String,
        answer: PermissionAnswer,
        by: Answerer,
        reply: ControlReply<bool>,
    },
    ReloadSettings {
        settings: Box<SessionSettings>,
        reply: ControlReply<()>,
    },
    /// The model, thinking and speed a client that holds the session's model slot picked,
    /// in force as they stand for the runs it prompts next.
    CommitSelection {
        selection: Box<SessionModel>,
        reply: ControlReply<()>,
    },
    /// Puts the session's own selection in force once nothing runs, for a controller whose
    /// copy of the session cannot ask its loop to, as a tab running the session in process does.
    AdoptSelection {
        reply: ControlReply<()>,
    },
    Mcp {
        command: McpCommand,
        reply: ControlReply<()>,
    },
    /// Acts on the session's peer registration as its own tab does, answered with what the
    /// registration made of it or why it refused.
    Peer {
        command: PeerCommand,
        reply: ControlReply<Result<PeerAnswer, String>>,
    },
    AutomationSignal {
        signal: SessionSignal,
        reply: ControlReply<()>,
    },
    /// Agrees to leave the worktree at `root`, which a removal is about to
    /// delete: refused while the session, or another of its host's sessions
    /// there, is busy. Otherwise the session takes no new prompt and saves,
    /// the reply coming once it is stored, then does as `leave` says: a tab
    /// moves in place to its counterpart under `destination`, the main
    /// checkout, and closes when there is none. A save not stored by
    /// `deadline`, when the removal stops waiting for the reply, refuses.
    Vacate {
        root: PathBuf,
        destination: Option<PathBuf>,
        deadline: Instant,
        leave: Leave,
        reply: ControlReply<()>,
    },
    /// Holds the runs the session starts on its own account while a removal of `worktree`
    /// decides whether the tab leaves it, answering whether a run was current or picked
    /// before the hold, as [`SessionQueue::begin_vacate`] does. `None` lets them go. A tab
    /// leaving a session another host runs holds them there.
    ///
    /// [`SessionQueue::begin_vacate`]: crate::session::session_queue::SessionQueue::begin_vacate
    HoldForRemoval {
        worktree: Option<PathBuf>,
        reply: ControlReply<bool>,
    },
    /// Holds the session's background tasks still, and its workflow runtime with `workflow`,
    /// for a workspace transition the tab runs, answering once they are held. Without `hold` it
    /// lets them go. Only a host serving the session across a link takes it: a tab running the
    /// session in process holds its runtimes itself.
    HoldTransition {
        hold: bool,
        workflow: bool,
        reply: ControlReply<()>,
    },
    /// Keeps `state` in the session's record from now on, and answers once it is stored.
    SaveClientState {
        state: Box<ClientState>,
        reply: ControlReply<()>,
    },
    /// Takes what a controller spent for the session outside its runs as the session's own
    /// side spend.
    ClientSpend(Box<ClientSpend>),
    /// Hides the session from its host's other clients while `private`, as the tab that opened
    /// it does with its own publication. Only a host serving the session across a link takes
    /// it; the opener changes its publication itself.
    SetPrivate {
        private: bool,
        reply: ControlReply<()>,
    },
    /// Reads what the session's runtime holds, answered with the revision it read.
    Query {
        query: SessionQuery,
        reply: ControlReply<Revisioned<QueryAnswer>>,
    },
}

/// What a controller spent for its session outside the session's runs, such as `/extract`,
/// which the session records, ledgers and counts toward its goal and an engaged autopilot as
/// it does a side question's spend.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientSpend {
    pub provider: String,
    pub account: Option<String>,
    pub model: String,
    pub purpose: LedgerPurpose,
    pub usage: TokenUsage,
    pub cost: Option<f64>,
    pub billing: Billing,
}

impl From<ClientSpend> for AgentEvent {
    fn from(spend: ClientSpend) -> Self {
        Self::ModelUsage {
            usage: spend.usage,
            cost: spend.cost,
            billing: spend.billing,
            provider: spend.provider,
            model: spend.model,
            purpose: spend.purpose,
            account: spend.account,
        }
    }
}

/// What a controller keeps that its session's runtime does not: the composer's draft, the
/// guidance it has not sent a task yet, a mode it picked that no run has taken yet, and the
/// prompts it recovered from a runtime that let them go, which the record keeps in place of the
/// runtime's own while there are any.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClientState {
    pub draft: Option<String>,
    pub draft_images: Vec<StoredImage>,
    pub draft_pastes: Vec<StoredPasteRange>,
    pub unsent_steers: HashMap<String, Vec<StoredQueuedDraft>>,
    pub recovered_queue: Option<RecoveredQueue>,
    pub mode: Option<StoredMode>,
    /// The controller needs the session's row, whatever the session holds: it published the
    /// session's permissions against it, or waits on this save to move or hand the session
    /// off. A runtime that drops an empty record stores and keeps this one from now on.
    pub keeps_record: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoveredQueue {
    pub prompts: Vec<StoredQueuedPrompt>,
    pub admissions: Vec<StoredPromptAdmission>,
    pub together: bool,
}

impl ClientState {
    /// Writes this state over what `meta` holds, after the runtime wrote its own.
    pub fn apply(&self, meta: &mut SessionMeta) {
        meta.input_draft.clone_from(&self.draft);
        meta.input_draft_images.clone_from(&self.draft_images);
        meta.input_draft_pastes.clone_from(&self.draft_pastes);
        meta.unsent_subagent_messages
            .clone_from(&self.unsent_steers);
        if let Some(recovered) = &self.recovered_queue {
            meta.queued_messages.clone_from(&recovered.prompts);
            meta.queued_message_admissions
                .clone_from(&recovered.admissions);
            meta.queued_messages_together = recovered.together;
        }
        if let Some(mode) = self.mode {
            meta.mode = Some(mode);
        }
    }
}

pub enum SessionRequest {
    Command(SessionCommand),
    Task {
        target: TaskTarget,
        operation: TaskOperation,
        reply: ControlReply<TaskCard>,
    },
    /// Stops one foreground shell command and nothing else, under the gate a task's kill takes.
    ShellStop {
        execution_id: String,
        reply: ControlReply<()>,
    },
    /// Resumes what the session's reopening found cut off and left to a tab's `/continue`,
    /// under the gate a task's kill takes.
    ResumeInterrupted {
        reply: ControlReply<()>,
    },
    Workflow {
        request: WorkflowRequest,
        reply: ControlReply<WorkflowResponse>,
    },
    Automation {
        request: AutomationRequest,
        reply: ControlReply<AutomationResponse>,
    },
}

impl From<SessionCommand> for SessionRequest {
    fn from(command: SessionCommand) -> Self {
        Self::Command(command)
    }
}

#[derive(Clone)]
pub struct SessionSettings {
    pub config: AgentConfig,
    pub prompt_profiles: Arc<PromptProfileCatalog>,
    pub mcp: Option<McpHandle>,
}

#[derive(Clone)]
pub struct SessionModel {
    pub model: Model,
    pub thinking: ThinkingConfig,
    pub fast: bool,
}

/// The model a mode switch leaves the session on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeModel {
    /// The one the new mode was last left on.
    Remembered,
    /// The one in force: the controller moves the model itself, as a tab does.
    Kept,
}

/// What a mode switch leaves the session on: the mode, and the model, level and speed the
/// next run starts with.
pub struct ModeSelected {
    pub mode: AgentMode,
    pub model: SessionModel,
}

#[derive(Debug, PartialEq, Eq)]
pub struct TaskGuideReceipt {
    pub task_id: String,
    pub state: TaskGuideState,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TaskGuideState {
    Managed(String),
    LiveSubagent,
    /// The guidance continues a stopped task under `call_id`, which the
    /// continued run's card carries once `outcome` admits it.
    Continuing {
        call_id: String,
        outcome: ContinuationOutcome,
    },
}

/// How a continuation's admission ended, read without waiting on it.
pub struct ContinuationOutcome(flume::Receiver<Result<TaskCard, String>>);

impl ContinuationOutcome {
    pub fn channel() -> (flume::Sender<Result<TaskCard, String>>, Self) {
        let (sender, receiver) = flume::bounded(1);
        (sender, Self(receiver))
    }

    /// `Disconnected` once the admission ended without an answer.
    pub fn try_recv(&self) -> Result<Result<TaskCard, String>, TryRecvError> {
        self.0.try_recv()
    }

    /// Waits for the admission, which a caller polling a frame never does.
    pub async fn recv(&self) -> Result<Result<TaskCard, String>, flume::RecvError> {
        self.0.recv_async().await
    }
}

impl PartialEq for ContinuationOutcome {
    fn eq(&self, other: &Self) -> bool {
        self.0.same_channel(&other.0)
    }
}

impl Eq for ContinuationOutcome {}

impl fmt::Debug for ContinuationOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ContinuationOutcome").finish_non_exhaustive()
    }
}

impl From<TaskCard> for TaskGuideReceipt {
    fn from(card: TaskCard) -> Self {
        Self {
            task_id: card.task_id,
            state: TaskGuideState::Managed(card.state),
        }
    }
}

impl SessionCommand {
    pub fn capability(&self) -> UnsupportedControl {
        match self {
            Self::SetModel { .. }
            | Self::SetMode { .. }
            | Self::SetThinking { .. }
            | Self::SetFast { .. }
            | Self::CommitSelection { .. }
            | Self::AdoptSelection { .. } => UnsupportedControl::SelectSettings,
            Self::Rewind { .. } => UnsupportedControl::Rewind,
            Self::Revert { .. } => UnsupportedControl::Revert,
            Self::Unrevert { .. } => UnsupportedControl::Unrevert,
            Self::Fork { .. } => UnsupportedControl::Fork,
            Self::Transition { transition, .. } => transition.capability(),
            Self::Aside(_) => UnsupportedControl::AsideThreads,
            Self::Goal(GoalRequest::Set { .. })
            | Self::Autopilot {
                request: AutopilotRequest::Engage { goal: Some(_) },
                ..
            } => UnsupportedControl::GoalAdmission,
            Self::Goal(_) => UnsupportedControl::GoalState,
            Self::Autopilot { .. } => UnsupportedControl::Autopilot,
            Self::Queue(
                QueueRequest::Place { .. }
                | QueueRequest::Release { .. }
                | QueueRequest::Get { .. },
            ) => UnsupportedControl::QueuedPrompts,
            Self::Queue(QueueRequest::Submit {
                plan_choice: Some(_),
                ..
            }) => UnsupportedControl::PlanChoice,
            Self::Queue(_) => UnsupportedControl::Queue,
            Self::GuideTask { message, .. }
                if !message.images.is_empty()
                    || !message.mentions.is_empty()
                    || !message.commits.is_empty() =>
            {
                UnsupportedControl::TaskAttachments
            }
            Self::GuideTask { .. } => UnsupportedControl::TaskGuidance,
            Self::RunLearner { .. } => UnsupportedControl::Learner,
            Self::Conversation {
                command: LiveCommand::Switch(_),
                ..
            }
            | Self::SwitchConversation { .. }
            | Self::SwitchTask { .. } => UnsupportedControl::LiveSwitch,
            Self::Conversation {
                command: LiveCommand::RetryNow,
                ..
            } => UnsupportedControl::RetryNow,
            Self::SendInput { .. } => UnsupportedControl::Input,
            Self::Compact { .. } => UnsupportedControl::Compact,
            Self::Run { command, .. } => command.capability(),
            Self::CancelRun { .. } => UnsupportedControl::CancelRun,
            Self::SetTitle { .. } => UnsupportedControl::Title,
            Self::Answer { .. } | Self::PermissionAnswer { .. } => UnsupportedControl::Answer,
            Self::ReloadSettings { .. } => UnsupportedControl::ReloadSettings,
            Self::Mcp { .. } => UnsupportedControl::Mcp,
            Self::Peer { .. } => UnsupportedControl::Peer,
            Self::AutomationSignal { .. } => UnsupportedControl::Automation,
            Self::Vacate { .. } | Self::HoldForRemoval { .. } => UnsupportedControl::Vacate,
            Self::HoldTransition { .. } => UnsupportedControl::Tasks,
            Self::SaveClientState { .. } => UnsupportedControl::ClientState,
            Self::ClientSpend(_) => UnsupportedControl::ClientSpend,
            Self::Query { .. } => UnsupportedControl::Query,
            Self::SetPrivate { .. } => UnsupportedControl::Privacy,
        }
    }

    pub fn reject(self, error: ControlError) {
        match self {
            Self::SetModel { reply, .. } => reply.send(Err(error)),
            Self::CancelRun { reply, .. } => reply.send(Err(error)),
            Self::SetMode { reply, .. } => reply.send(Err(error)),
            Self::SetThinking { reply, .. } => reply.send(Err(error)),
            Self::Rewind { reply, .. } | Self::Revert { reply, .. } | Self::Unrevert { reply } => {
                reply.send(Err(error))
            }
            Self::Fork { reply, .. } => reply.send(Err(error)),
            Self::Transition { reply, .. } => reply.send(Err(error)),
            Self::Aside(request) => request.reject(error),
            Self::Goal(request) => request.reject(error),
            Self::Autopilot { reply, .. } => reply.send(Err(error)),
            Self::Queue(request) => request.reject(error),
            Self::GuideTask { reply, .. } => reply.send(Err(error)),
            Self::SwitchTask { reply, .. } => reply.send(Err(error)),
            Self::Conversation { reply, .. }
            | Self::SwitchConversation { reply, .. }
            | Self::SendInput { reply, .. }
            | Self::Compact { reply }
            | Self::Run { reply, .. }
            | Self::SetTitle { reply, .. }
            | Self::SetFast { reply, .. }
            | Self::ReloadSettings { reply, .. }
            | Self::CommitSelection { reply, .. }
            | Self::AdoptSelection { reply }
            | Self::Mcp { reply, .. }
            | Self::AutomationSignal { reply, .. }
            | Self::Vacate { reply, .. }
            | Self::HoldTransition { reply, .. }
            | Self::SetPrivate { reply, .. }
            | Self::SaveClientState { reply, .. } => reply.send(Err(error)),
            Self::Answer { reply, .. }
            | Self::PermissionAnswer { reply, .. }
            | Self::RunLearner { reply } => reply.send(Err(error)),
            Self::Query { reply, .. } => reply.send(Err(error)),
            Self::HoldForRemoval { reply, .. } => reply.send(Err(error)),
            Self::Peer { reply, .. } => reply.send(Err(error)),
            Self::ClientSpend(_) => {}
        }
    }

    /// Whether the command would start work in the session, which a removal of its worktree
    /// refuses while the session leaves it.
    pub fn starts_work(&self) -> bool {
        matches!(
            self,
            Self::SendInput { .. }
                | Self::Compact { .. }
                | Self::Run { .. }
                | Self::Goal(_)
                | Self::Autopilot { .. }
                | Self::Aside(_)
                | Self::Queue(QueueRequest::Submit { .. } | QueueRequest::Compact { .. })
        )
    }
}

impl SessionRequest {
    pub fn capability(&self) -> UnsupportedControl {
        match self {
            Self::Command(command) => command.capability(),
            Self::Task { .. } | Self::ShellStop { .. } | Self::ResumeInterrupted { .. } => {
                UnsupportedControl::Tasks
            }
            Self::Workflow { .. } => UnsupportedControl::Workflow,
            Self::Automation { .. } => UnsupportedControl::Automation,
        }
    }

    pub fn reject(self, error: ControlError) {
        match self {
            Self::Command(command) => command.reject(error),
            Self::Task { reply, .. } => reply.send(Err(error)),
            Self::ShellStop { reply, .. } | Self::ResumeInterrupted { reply } => {
                reply.send(Err(error))
            }
            Self::Workflow { reply, .. } => reply.send(Err(error)),
            Self::Automation { reply, .. } => reply.send(Err(error)),
        }
    }
}

pub trait SessionControl: RunControl + TaskControl + WorkflowControl + AutomationControl {
    fn capabilities(&self) -> ControlCapabilities;
    fn request(&self, request: SessionRequest) -> Result<(), ControlError>;
    /// Forks the session on the host that runs it in another process, which runs the fork
    /// too. `None` for a session that runs in this process, where the tab forks it itself.
    fn fork_on_host(&self, _at: Option<HistoryAnchor>) -> Option<HostForking> {
        None
    }
    /// Starts `plan`'s implementation in a fresh session of the host that runs this session in
    /// another process. `None` for a session that runs in this process, where the tab starts
    /// it itself.
    fn implement_on_host(&self, _plan: PlanImplementation) -> Option<HostImplementing> {
        None
    }
}

#[derive(Clone)]
pub struct SessionController {
    sender: flume::Sender<SessionRequest>,
    capabilities: ControlCapabilities,
}

impl SessionController {
    pub fn channel(capabilities: ControlCapabilities) -> (Self, flume::Receiver<SessionRequest>) {
        let (sender, receiver) = flume::unbounded();
        (
            Self {
                sender,
                capabilities,
            },
            receiver,
        )
    }
}

impl RunControl for SessionController {
    fn run_command(&self, command: AgentCommand) -> Result<(), ControlError> {
        let capability = command.capability();
        if !self.capabilities.supports(&capability) {
            return Err(ControlError::Unsupported(capability));
        }
        self.request(
            SessionCommand::Run {
                command,
                reply: ControlReply::ignored(),
            }
            .into(),
        )
    }
}

impl TaskControl for SessionController {
    fn task_control(&self, target: TaskTarget, operation: TaskOperation) -> TaskFuture {
        let controller = self.clone();
        Box::pin(async move {
            let (reply, response) = ControlReply::channel();
            controller.request(SessionRequest::Task {
                target,
                operation,
                reply,
            })?;
            response
                .recv_async()
                .await
                .map_err(|_| ControlError::Closed)?
        })
    }
}

impl WorkflowControl for SessionController {
    fn workflow_control(&self, request: WorkflowRequest) -> WorkflowFuture {
        let controller = self.clone();
        Box::pin(async move {
            let (reply, response) = ControlReply::channel();
            controller.request(SessionRequest::Workflow { request, reply })?;
            response
                .recv_async()
                .await
                .map_err(|_| WorkflowError::Unavailable)?
                .map_err(Into::into)
        })
    }
}

impl AutomationControl for SessionController {
    fn automation_control(&self, request: AutomationRequest) -> AutomationFuture {
        let controller = self.clone();
        Box::pin(async move {
            let (reply, response) = ControlReply::channel();
            controller.request(SessionRequest::Automation { request, reply })?;
            response
                .recv_async()
                .await
                .map_err(|_| AutomationError::Unavailable)?
                .map_err(Into::into)
        })
    }

    fn automation_signal(&self, signal: SessionSignal) {
        let _ = self.request(
            SessionCommand::AutomationSignal {
                signal,
                reply: ControlReply::ignored(),
            }
            .into(),
        );
    }
}

impl SessionControl for SessionController {
    fn capabilities(&self) -> ControlCapabilities {
        self.capabilities.clone()
    }

    fn request(&self, request: SessionRequest) -> Result<(), ControlError> {
        let capability = request.capability();
        if !self.capabilities.supports(&capability) {
            request.reject(ControlError::Unsupported(capability));
            return Ok(());
        }
        self.sender
            .try_send(request)
            .map_err(|_| ControlError::Closed)
    }
}

#[derive(Clone)]
pub struct QueuedMessage {
    pub text: String,
    pub images: Vec<ImageSource>,
    pub mentions: Vec<Mention>,
    pub commits: Vec<CommitRef>,
    pub paste_ranges: Vec<Range<usize>>,
}

impl QueuedMessage {
    /// Refuses guidance that says nothing, or more than a request carries.
    /// An image says something without text.
    pub fn check_guidance(&self) -> Result<(), GuideError> {
        if self.text.trim().is_empty() && self.images.is_empty() {
            return Err(GuideError::Empty);
        }
        if self.text.len() > MAX_REQUEST_BYTES {
            return Err(GuideError::TooLarge);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Controller {
    pub id: ControllerId,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueLane {
    Submitted,
    Queue,
    Steer,
    Interrupt,
    Held,
    Compact,
}

/// The mode a waiting prompt runs in, as it was captured when it was queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuedMode {
    Build,
    Plan,
}

impl From<&AgentMode> for QueuedMode {
    fn from(mode: &AgentMode) -> Self {
        if mode.is_planning() {
            Self::Plan
        } else {
            Self::Build
        }
    }
}

/// How many of each attachment a waiting prompt carries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueAttachments {
    pub images: usize,
    pub documents: usize,
    pub commits: usize,
    pub mentions: usize,
}

impl From<&AgentInput> for QueueAttachments {
    fn from(input: &AgentInput) -> Self {
        Self {
            images: input.images.len(),
            documents: input.documents.len(),
            commits: input.commits.len(),
            mentions: input.mentions.len(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueEntrySnapshot {
    pub id: QueueItemId,
    pub message_id: Option<MessageId>,
    pub lane: QueueLane,
    pub controller: Option<Controller>,
    pub summary: String,
    pub editing: bool,
    /// `None` for a compaction, and for a held prompt saved without one.
    pub mode: Option<QueuedMode>,
    pub attachments: QueueAttachments,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueListing {
    pub revision: u64,
    pub delivery: QueueDelivery,
    pub entries: Vec<QueueEntrySnapshot>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct QueueWithdrawal {
    pub revision: u64,
    pub removed: Vec<QueueRemoval>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueRemoval {
    pub id: QueueItemId,
    pub message_id: Option<MessageId>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct QueueReceipt {
    pub id: QueueItemId,
    pub position: usize,
}

/// How a controller's prompt that would run in Plan behind work running outside Plan goes in,
/// as the TUI's choice dialog asks a person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanChoice {
    /// Refused with [`QueueRefusal::PlanChoice`], so the sender can ask its user.
    Ask,
    /// Waits as the next prompt.
    Queue,
    /// Replaces the running work.
    Stop,
}

impl PlanChoice {
    /// The admission a conflicting prompt takes, or `None` when it is refused for the choice.
    pub fn admission(self) -> Option<PromptAdmission> {
        match self {
            Self::Ask => None,
            Self::Queue => Some(PromptAdmission::Queue),
            Self::Stop => Some(PromptAdmission::Interrupt),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum QueueRefusal {
    PlanChoice,
    Closed,
    Held,
    Busy,
    AdmissionBlocked(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum QueueOutcome {
    Started { id: QueueItemId, run_id: u64 },
    Queued(QueueReceipt),
    Steered(QueueReceipt),
    Replaced { id: QueueItemId, run_id: u64 },
    Refused(QueueRefusal),
}

#[derive(Debug, PartialEq, Eq)]
pub struct QueueAdmission {
    pub outcome: QueueOutcome,
    pub sequence: u64,
}

pub enum QueuePrompt {
    Draft(QueuedMessage),
    Prepared(Box<AgentInput>),
    /// A prompt its client shows already, which runs alone and unannounced, as a tab's own
    /// prompt does.
    Shown(Box<AgentInput>),
}

#[cfg_attr(
    debug_assertions,
    derive(EnumDiscriminants),
    strum_discriminants(name(QueueRequestKind), derive(EnumIter))
)]
pub enum QueueRequest {
    List {
        reply: ControlReply<QueueListing>,
    },
    WithdrawController {
        controller: ControllerId,
        reply: ControlReply<QueueWithdrawal>,
    },
    Submit {
        prompt: QueuePrompt,
        admission: PromptAdmission,
        controller: Option<Controller>,
        /// `None` leaves a conflicting prompt to the host's own rule.
        plan_choice: Option<PlanChoice>,
        reply: ControlReply<QueueAdmission>,
    },
    Compact {
        message_id: MessageId,
        controller: Controller,
        reply: ControlReply<QueueAdmission>,
    },
    Edit {
        id: QueueItemId,
        expected_revision: Option<u64>,
        input: Box<AgentInput>,
        reply: ControlReply<bool>,
    },
    BeginEdit {
        id: QueueItemId,
        expected_revision: Option<u64>,
        reply: ControlReply<Option<QueueDraft>>,
    },
    FinishEdit {
        id: QueueItemId,
        expected_revision: Option<u64>,
        message: QueuedMessage,
        reply: ControlReply<bool>,
    },
    CancelEdit {
        id: QueueItemId,
        expected_revision: Option<u64>,
        reply: ControlReply<bool>,
    },
    Move {
        id: QueueItemId,
        expected_revision: Option<u64>,
        up: bool,
        reply: ControlReply<bool>,
    },
    /// Puts `id` right before `before` in its own lane, or at the end of its lane with `None`,
    /// never past a waiting compaction. The reply says whether it moved. A refusal is a
    /// [`ControlError::QueueRefused`].
    Place {
        id: QueueItemId,
        expected_revision: Option<u64>,
        before: Option<QueueItemId>,
        reply: ControlReply<bool>,
    },
    /// Sends the held prompt `id` on as one queued now, as the TUI's Send now does.
    Release {
        id: QueueItemId,
        expected_revision: Option<u64>,
        reply: ControlReply<()>,
    },
    /// The whole input of the waiting prompt `id`, `None` once it no longer waits.
    Get {
        id: QueueItemId,
        reply: ControlReply<Option<Box<AgentInput>>>,
    },
    Remove {
        id: QueueItemId,
        expected_revision: Option<u64>,
        reply: ControlReply<Option<QueueRemoval>>,
    },
    /// Moves a waiting prompt between the next and guide lanes. An interrupt takes it out of
    /// the queue to replace the running turn, and a refusal leaves it where it waited, as a
    /// [`ControlError::QueueRefused`].
    SetAdmission {
        id: QueueItemId,
        expected_revision: Option<u64>,
        admission: PromptAdmission,
        reply: ControlReply<bool>,
    },
    Pause {
        paused: bool,
        reply: ControlReply<()>,
    },
    SetDelivery {
        delivery: QueueDelivery,
        expected_revision: Option<u64>,
        reply: ControlReply<()>,
    },
    Hold {
        id: QueueItemId,
        expected_revision: Option<u64>,
        reply: ControlReply<bool>,
    },
    /// Changes what `controller`'s attachment `generation` holds of the session. The reply
    /// says whether it took effect: a change from an older attachment of the controller, or
    /// from one that already let go, is ignored.
    ControllerHold {
        controller: ControllerId,
        generation: u64,
        change: HoldChange,
        reply: ControlReply<bool>,
    },
}

/// What a controller holds of a session on facts only it knows, set again whenever they change.
#[derive(Debug, Clone)]
pub enum ControllerHold {
    /// Whether the session's next queued turn may go.
    NextTurn(bool),
    /// Whether a run nobody prompted may go, as of the run start the controller `heard` of last.
    AutomaticRuns { ready: bool, heard: Option<u64> },
    /// Whether a `next` automation delivery may take its turn.
    AutomationDelivery(bool),
    /// Whether the session's peer holds what it is sent, or only starts no turn for it.
    Peer { blocked: bool, paused: bool },
    /// Why the controller refuses a person's prompt or goal now.
    Submissions {
        prompt: Option<String>,
        goal: Option<String>,
    },
    /// Whether the session may start queued work.
    Dispatch(bool),
    /// Whether the controller decides what the session implements: the run that implements a
    /// plan waits for its reply.
    DecidesImplement(bool),
    /// The controller's reply on the plan a run chose to implement.
    Implement(Box<ClientImplement>),
}

/// What a controller made of the plan run `chosen_by` chose to implement.
#[derive(Debug, Clone)]
pub struct ClientImplement {
    pub chosen_by: u64,
    /// The implement run's opening, `None` when the controller leaves the plan to the user.
    pub opening: Option<Message>,
}

#[derive(Debug, Clone)]
pub enum HoldChange {
    Set(ControllerHold),
    /// Lets go of every hold, as the controller detaches or its link drops.
    Release,
}

impl QueueRequest {
    pub fn expected_revision(&self) -> Option<u64> {
        match self {
            Self::Edit {
                expected_revision, ..
            }
            | Self::BeginEdit {
                expected_revision, ..
            }
            | Self::FinishEdit {
                expected_revision, ..
            }
            | Self::CancelEdit {
                expected_revision, ..
            }
            | Self::Move {
                expected_revision, ..
            }
            | Self::Place {
                expected_revision, ..
            }
            | Self::Release {
                expected_revision, ..
            }
            | Self::Remove {
                expected_revision, ..
            }
            | Self::SetAdmission {
                expected_revision, ..
            }
            | Self::Hold {
                expected_revision, ..
            }
            | Self::SetDelivery {
                expected_revision, ..
            } => *expected_revision,
            Self::List { .. }
            | Self::WithdrawController { .. }
            | Self::Submit { .. }
            | Self::Compact { .. }
            | Self::Get { .. }
            | Self::Pause { .. }
            | Self::ControllerHold { .. } => None,
        }
    }

    /// The waiting entry a request with an expected revision changes, which a host refuses
    /// while someone edits it.
    pub fn edited_entry(&self) -> Option<QueueItemId> {
        match self {
            Self::Edit { id, .. }
            | Self::Move { id, .. }
            | Self::Place { id, .. }
            | Self::Release { id, .. }
            | Self::Remove { id, .. }
            | Self::SetAdmission { id, .. }
            | Self::Hold { id, .. } => Some(*id),
            Self::List { .. }
            | Self::WithdrawController { .. }
            | Self::Submit { .. }
            | Self::Compact { .. }
            | Self::BeginEdit { .. }
            | Self::FinishEdit { .. }
            | Self::CancelEdit { .. }
            | Self::Get { .. }
            | Self::Pause { .. }
            | Self::SetDelivery { .. }
            | Self::ControllerHold { .. } => None,
        }
    }

    pub fn reject(self, error: ControlError) {
        match self {
            Self::List { reply } => reply.send(Err(error)),
            Self::WithdrawController { reply, .. } => reply.send(Err(error)),
            Self::Submit { reply, .. } => reply.send(Err(error)),
            Self::Compact { reply, .. } => reply.send(Err(error)),
            Self::BeginEdit { reply, .. } => reply.send(Err(error)),
            Self::Remove { reply, .. } => reply.send(Err(error)),
            Self::Get { reply, .. } => reply.send(Err(error)),
            Self::Edit { reply, .. }
            | Self::Place { reply, .. }
            | Self::FinishEdit { reply, .. }
            | Self::CancelEdit { reply, .. }
            | Self::Move { reply, .. }
            | Self::SetAdmission { reply, .. }
            | Self::Hold { reply, .. }
            | Self::ControllerHold { reply, .. } => reply.send(Err(error)),
            Self::Pause { reply, .. }
            | Self::SetDelivery { reply, .. }
            | Self::Release { reply, .. } => reply.send(Err(error)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPrompt {
    pub text: String,
    pub images: Vec<ImageSource>,
    pub paste_ranges: Vec<Range<usize>>,
    pub admission: PromptAdmission,
    pub mode: Option<StoredMode>,
    pub controller: Option<Controller>,
}

pub struct QueueDraft {
    pub text: String,
    pub images: Vec<ImageSource>,
    pub paste_ranges: Vec<Range<usize>>,
}

pub enum QueueItem {
    Message {
        text: String,
        image_count: usize,
        paste_ranges: Vec<Range<usize>>,
        input: Box<AgentInput>,
        run_id: u64,
        admission: PromptAdmission,
        /// An immediate submission is already visible; a deferred one is drawn when consumed.
        displayed: bool,
        /// Native drafts are rebuilt when sent from hold; prepared inputs keep every field.
        prepared: bool,
        controller: Option<Controller>,
    },
    Compact {
        run_id: u64,
        message_id: Option<MessageId>,
        controller: Option<Controller>,
    },
}

impl QueueItem {
    pub fn compact(run_id: u64) -> Self {
        Self::Compact {
            run_id,
            message_id: None,
            controller: None,
        }
    }

    pub fn message_id(&self) -> Option<MessageId> {
        match self {
            Self::Message { input, .. } => input.message_id,
            Self::Compact { message_id, .. } => *message_id,
        }
    }

    pub fn run_id(&self) -> u64 {
        match self {
            Self::Message { run_id, .. } | Self::Compact { run_id, .. } => *run_id,
        }
    }
}

pub trait QueueControl: Send + Sync {
    fn wake_dispatch(&self);
    fn allow_next_turn(&self, ready: bool);
    fn set_execution_mode(&self, mode: AgentMode);
    fn request_adoption(&self, input: AgentInput);
    fn push(&self, entry: QueueItem) -> QueueItemId;
    fn restore_pending(
        &self,
        entries: &mut dyn Iterator<Item = QueueItem>,
        delivery: QueueDelivery,
        ready: bool,
    );
    fn remove_id(&self, id: QueueItemId) -> Option<QueueItem>;
    fn begin_edit(&self, id: QueueItemId) -> Option<QueueDraft>;
    fn finish_edit(&self, id: QueueItemId, message: QueuedMessage) -> bool;
    fn cancel_edit(&self, id: QueueItemId) -> bool;
    fn set_admission(&self, id: QueueItemId, admission: PromptAdmission) -> bool;
    fn move_up(&self, id: QueueItemId) -> bool;
    fn move_down(&self, id: QueueItemId) -> bool;
    fn clear(&self);
    fn replace(
        &self,
        cancelled_run_id: u64,
        run_id: u64,
        replacement: QueueItem,
    ) -> (QueueItemId, bool);
    fn update_pending_replacement(
        &self,
        run_id: u64,
        replacement: QueueItem,
    ) -> Result<QueueItemId, Box<QueueItem>>;
    fn resume(&self);
    fn set_paused(&self, paused: bool);
    fn set_delivery(&self, delivery: QueueDelivery);
    fn toggle_delivery(&self) -> QueueDelivery;
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use caudra_automation::request::{
        AutomationError, AutomationRequest, AutomationResponse, SessionSignal,
    };
    use caudra_automation::snapshot::PauseSource;
    use caudra_workflow::{WorkflowError, WorkflowRequest, WorkflowResponse};
    use futures_lite::future;
    use smol::Timer;
    use test_case::test_case;

    use super::{
        AgentCommand, AutomationControl, ControlCapabilities, ControlError, ControlReply,
        RunControl, RunController, SessionCommand, SessionControl, SessionController,
        SessionRequest, UnsupportedControl, WorkflowControl,
    };

    const WORKFLOW_RUN: &str = "controlled-workflow";
    const WORKFLOW_STORAGE_ERROR: &str = "workflow storage unavailable";
    const REPLY_DEADLINE: Duration = Duration::from_secs(5);
    const NO_WORKFLOW_REPLY: &str = "workflow control did not reply";
    const AUTOMATION_NAME: &str = "controlled-automation";
    const AUTOMATION_STORAGE_ERROR: &str = "automation storage unavailable";
    const NO_AUTOMATION_REPLY: &str = "automation control did not reply";

    #[test_case(false; "unsupported")]
    #[test_case(true; "supported")]
    fn declared_capabilities_gate_commands_before_the_owner(supported: bool) {
        let capabilities = ControlCapabilities::matching(|capability| {
            supported && *capability == UnsupportedControl::Title
        });
        let (controller, requests) = SessionController::channel(capabilities.clone());
        assert_eq!(controller.capabilities(), capabilities);
        let (reply, response) = ControlReply::channel();
        controller
            .request(
                SessionCommand::SetTitle {
                    title: WORKFLOW_RUN.into(),
                    reply,
                }
                .into(),
            )
            .unwrap();
        if supported {
            let SessionRequest::Command(SessionCommand::SetTitle { title, reply }) =
                requests.try_recv().unwrap()
            else {
                panic!("declared title control did not reach its owner");
            };
            assert_eq!(title, WORKFLOW_RUN);
            assert!(response.is_empty());
            reply.send(Ok(()));
            assert!(matches!(response.try_recv(), Ok(Ok(()))));
        } else {
            assert!(requests.is_empty());
            assert!(matches!(
                response.try_recv(),
                Ok(Err(ControlError::Unsupported(UnsupportedControl::Title)))
            ));
        }
        assert!(matches!(
            controller.run_command(AgentCommand::RetryNow),
            Err(ControlError::Unsupported(UnsupportedControl::RetryNow))
        ));
        assert!(requests.is_empty());
    }

    #[test]
    fn unavailable_runtime_capabilities_keep_their_typed_domain_error() {
        let (controller, requests) = SessionController::channel(ControlCapabilities::default());
        assert_eq!(
            smol::block_on(controller.workflow_control(WorkflowRequest::List)),
            Err(WorkflowError::Unavailable)
        );
        assert_eq!(
            smol::block_on(controller.automation_control(AutomationRequest::List)),
            Err(AutomationError::Unavailable)
        );
        assert!(requests.is_empty());
    }

    #[test]
    fn run_controller_reports_closed_receiver() {
        let (controller, receiver) = RunController::channel();
        drop(receiver);
        let control: &dyn RunControl = &controller;

        assert!(matches!(
            control.run_command(AgentCommand::CancelAll),
            Err(ControlError::Closed)
        ));
    }

    #[test_case(Ok(WorkflowResponse::Ack); "success")]
    #[test_case(Err(WorkflowError::Storage(WORKFLOW_STORAGE_ERROR.into())); "typed_failure")]
    fn workflow_control_keeps_the_request_and_typed_result(
        expected: Result<WorkflowResponse, WorkflowError>,
    ) {
        let (controller, requests) = SessionController::channel(ControlCapabilities::all());
        let control: &dyn SessionControl = &controller;
        let result = smol::block_on(future::race(
            async {
                let (result, ()) = future::zip(
                    control.workflow_control(WorkflowRequest::Stop {
                        run_id: WORKFLOW_RUN.into(),
                    }),
                    async {
                        let SessionRequest::Workflow { request, reply } =
                            requests.recv_async().await.unwrap()
                        else {
                            panic!("workflow request changed its kind");
                        };
                        assert_eq!(
                            request,
                            WorkflowRequest::Stop {
                                run_id: WORKFLOW_RUN.into()
                            }
                        );
                        reply.send(expected.clone().map_err(Into::into));
                    },
                )
                .await;
                result
            },
            async {
                Timer::after(REPLY_DEADLINE).await;
                panic!("{NO_WORKFLOW_REPLY}");
            },
        ));
        assert_eq!(result, expected);
    }

    #[test]
    fn workflow_controller_reports_closed_receiver() {
        let (controller, receiver) = SessionController::channel(ControlCapabilities::all());
        drop(receiver);
        let control: &dyn SessionControl = &controller;

        assert_eq!(
            smol::block_on(control.workflow_control(WorkflowRequest::List)),
            Err(WorkflowError::Unavailable),
        );
    }

    #[test_case(Ok(AutomationResponse::Ack); "success")]
    #[test_case(Err(AutomationError::Storage(AUTOMATION_STORAGE_ERROR.into())); "typed_failure")]
    fn automation_control_keeps_signal_order_and_typed_result(
        expected: Result<AutomationResponse, AutomationError>,
    ) {
        let (controller, requests) = SessionController::channel(ControlCapabilities::all());
        let control: &dyn SessionControl = &controller;
        control.automation_signal(SessionSignal::Pause {
            by: PauseSource::User,
        });
        let result = smol::block_on(future::race(
            async {
                let (result, ()) = future::zip(
                    control.automation_control(AutomationRequest::Disarm {
                        name: AUTOMATION_NAME.into(),
                    }),
                    async {
                        let SessionRequest::Command(SessionCommand::AutomationSignal {
                            signal,
                            reply,
                        }) = requests.recv_async().await.unwrap()
                        else {
                            panic!("automation signal changed its kind");
                        };
                        assert_eq!(
                            signal,
                            SessionSignal::Pause {
                                by: PauseSource::User
                            }
                        );
                        reply.send(Ok(()));
                        let SessionRequest::Automation { request, reply } =
                            requests.recv_async().await.unwrap()
                        else {
                            panic!("automation request changed its kind");
                        };
                        assert_eq!(
                            request,
                            AutomationRequest::Disarm {
                                name: AUTOMATION_NAME.into()
                            }
                        );
                        reply.send(expected.clone().map_err(Into::into));
                    },
                )
                .await;
                result
            },
            async {
                Timer::after(REPLY_DEADLINE).await;
                panic!("{NO_AUTOMATION_REPLY}");
            },
        ));
        assert_eq!(result, expected);
    }

    #[test]
    fn automation_controller_reports_closed_receiver() {
        let (controller, receiver) = SessionController::channel(ControlCapabilities::all());
        drop(receiver);
        let control: &dyn SessionControl = &controller;

        assert_eq!(
            smol::block_on(control.automation_control(AutomationRequest::List)),
            Err(AutomationError::Unavailable),
        );
    }
}
