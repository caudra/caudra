//! Async agent loop with tools.

pub mod agent;
pub mod answers;
pub use answers::AnswerBroker;
pub mod background;
mod background_reminder;
pub use background_reminder::BackgroundReminderContext;
pub(crate) mod browser_run;
pub use caudra_terminal_host::bounded_process;
pub mod cancel;
pub mod card;
pub mod child_guard;
pub mod code;
pub mod engine;
pub mod nudge;
pub use child_guard::ChildGuard;
pub mod headless;
pub mod history;
pub mod learning;
pub mod mailbox;
pub mod mcp;
pub mod media_diff;
mod media;
pub use media::load_stored_media;
pub mod memory;
pub mod origin_capture;
pub mod peers;
pub use mcp::config::{McpConfigError, McpConfigErrors, McpServerInfo, McpServerStatus};
pub use mcp::elicitation::ElicitAction;
pub use mcp::kind::{McpCallFacts, McpServerKind};
pub use mcp::output::{
    DecisionHelper, HistoryHelper, MCP_SUMMARY_PREFIX, McpBlock, McpHelper, McpInteraction,
    McpOutput, mcp_tool_parts, pretty_json,
};
pub use mcp::protocol::PromptRole;
pub use mcp::{
    McpCommand, McpHandle, McpPromptArg, McpPromptInfo, McpSession, McpSnapshot, McpSnapshotReader,
};
pub mod commits;
pub use commits::CommitRef;
pub mod mentions;
pub mod native;
pub use mentions::Mention;
pub mod notice;
pub(crate) mod sigil;
pub mod task_guidance;
pub(crate) mod task_set;
pub use agent::{
    Agent, AgentParams, AgentRunParams, COMPACTION_ANCHOR, ConversationControl,
    DEFAULT_GOAL_CONTINUATION_LIMIT, EMPTY_RESPONSE_RULE, GoalError, GoalHandle, GoalResult,
    GoalSnapshot, GoalStatus, GoalVerdict, History, HistorySnapshot, InstructionBaseline,
    InstructionSource, Instructions, LiveSwitch, LoadedInstructions, MAX_GOAL_CHARS,
    MAX_GOAL_CONTINUATION_LIMIT, ProjectedHistory, SettingsChange, SharedHistory,
    UNAVAILABLE_RESULT, find_subdirectory_instructions, goal_checkin_message, goal_kickoff_message,
    goal_wait_message, is_instruction_file, is_run_failure_marker, project_for_inspection,
    project_request, stored_todos,
};
pub use cancel::{CancelMap, CancelToken, CancelTrigger};
pub use caudra_config::{AgentConfig, PermissionsConfig, ToolOutputLines};
pub use mailbox::{MailboxError, SessionMailbox};
pub use nudge::Nudge;
pub mod command;
pub mod config_watch;
pub mod context;
pub mod decisions;
pub mod diff;
pub mod editable_queue;
pub mod embeddings;
pub mod named_endpoints;
pub mod patch;
pub mod permissions;
pub mod prompt;
pub mod pstack;
pub mod remote_project_context;
pub mod restart;
pub mod scratch;
pub mod script_journal;
pub mod secrets;
pub mod session;
pub mod session_fork;
pub mod shell_environment;
pub mod shell_eta;
mod shell_slots;
pub mod skill_pack;
mod stored_session;
#[cfg(debug_assertions)]
pub use stored_session::testing as resume_testing;
mod subagent_history;
pub mod template;
#[cfg(debug_assertions)]
mod test_gate;
mod tool_output;
pub mod tracked;
pub use tracked::Tracked;
pub mod tools;
pub use tools::ToolFilter;
pub mod automation;
pub mod autopilot;
pub mod types;
pub mod workspace_transfer;
pub mod worktree;
pub use stored_session::{
    OpenTurn, StoredSession, latest_stored_session, load_stored_session,
    load_stored_session_observed, load_stored_session_with_cursor, open_stored_session,
    open_stored_session_with_cursor, open_stored_session_with_cursor_observed, record_tool_call,
    recover_session_activity, resolve_resume_workspace, resume_workspace_session,
    workspace_logical_cwd,
};
pub use subagent_history::{
    SubagentHistoryError, SubagentHistoryLease, SubagentHistoryRecord, SubagentHistorySnapshot,
    SubagentHistoryStore, SubagentTaskMode, SubagentTaskSpec, SubagentTaskSpecCandidate,
    active_task_history_versions, active_task_history_versions_with_batch_state,
    active_task_history_versions_with_outputs, batch_task_history_versions, history_tool_call_ids,
};

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

use caudra_storage::id::MessageId;
use serde::{Deserialize, Serialize};
use tools::native::plan::PlanTarget;

const MODE_BUILD: &str = "build";
const MODE_READ_ONLY: &str = "read_only";
const MODE_PLAN: &str = "plan";

pub use caudra_providers::AgentError;
pub use caudra_providers::{
    ContentBlock, DocumentSource, Message, PDF_DATA_URL_PREFIX, TokenScale,
};
pub use caudra_providers::{EMPTY_RESPONSE_MARKER, ImageMediaType, ImageSource, ThinkingConfig};
pub use editable_queue::{
    EditableQueue, EditableQueueReceiver, PromptAdmission, QueueChangeRefusal, QueueDelivery,
    QueueItemId, QueuePosition, QueueRevision, Replacement, SteeringQueue, SteeringQueueEntry,
    SteeringQueueReceiver, editable_queue, steering_queue,
};
pub use types::{
    ActivityChild, AgentEvent, BatchProgressEvent, BatchToolEntry, BatchToolStatus, BufferSnapshot,
    CallStage, Delegation, DoneReason, ENVIRONMENT_COMMANDS_LABEL, ENVIRONMENT_MISSING_LABEL,
    ENVIRONMENT_NO_VERSION, Envelope, EnvironmentCommand, EnvironmentFact, EventSender,
    GrepFileEntry, GrepLine, GrepMatchGroup, GuidanceOrigin, IMAGE_NOT_VISIBLE_NOTE,
    INDEX_TRUNCATED, IndexDirectoryEntry, IndexDirectoryEntryKind, IndexLine, IndexLineSemantic,
    IndexOutput, IndexSourceRange, InstructionBlock, LuaToolProvenance, MEMORY_DIRECTORY_LABEL,
    MEMORY_REFERENCE_LABEL, MEMORY_REVISION_LABEL, MEMORY_TAG_SEPARATOR, MemoryHit, MemoryLine,
    MemoryNote, MemoryNoteEntry, MemoryOrigin, MemoryOutput, MemoryTagGroup, NO_FILES_FOUND,
    PatchedFile, PeerOutput, QueueConsumedItem, SearchCap, SharedBuf, ShellFilterInfo, ShellOutput,
    SkillOutput, SnapshotLine, SnapshotSpan, SourceCodeGraphRow, SourceCodeGraphSource, SpanStyle,
    SubagentActivity, SubagentEnd, SubagentInfo, SubagentProgress, TaskCard, TaskOutput,
    TaskProvenance, TextOutput, ToolAccounting, ToolDoneEvent, ToolInput, ToolOutput,
    ToolOutputLimits, ToolStartEvent, TurnCompleteEvent,
};
pub use types::{
    ReasoningSummary, counted, format_live_duration, format_settled_duration, reasoning_summary,
    streaming_reasoning_summary, tally, with_context_tokens,
};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum AgentMode {
    #[default]
    Build,
    ReadOnly,
    Plan(PathBuf),
    RemotePlan(caudra_workspace::PlanRef),
}

impl AgentMode {
    pub fn plan_path(&self) -> Option<&Path> {
        match self {
            Self::Plan(p) => Some(p),
            Self::Build | Self::ReadOnly | Self::RemotePlan(_) => None,
        }
    }

    pub fn plan_ref(&self) -> Option<&caudra_workspace::PlanRef> {
        match self {
            Self::RemotePlan(reference) => Some(reference),
            Self::Build | Self::ReadOnly | Self::Plan(_) => None,
        }
    }

    /// The plan a planning mode names, which wins over the session binding
    /// while planning. `None` outside planning.
    pub fn plan_target(&self) -> Option<PlanTarget> {
        match self {
            Self::Plan(path) => Some(PlanTarget::Local(path.clone())),
            Self::RemotePlan(reference) => Some(PlanTarget::Remote(reference.clone())),
            Self::Build | Self::ReadOnly => None,
        }
    }

    pub fn planning(target: PlanTarget) -> Self {
        match target {
            PlanTarget::Local(path) => Self::Plan(path),
            PlanTarget::Remote(reference) => Self::RemotePlan(reference),
        }
    }

    pub fn is_planning(&self) -> bool {
        matches!(self, Self::Plan(_) | Self::RemotePlan(_))
    }

    /// Whether an actor in this mode has a session plan: its planning target
    /// or `binding`.
    pub fn has_session_plan(&self, binding: Option<&PlanTarget>) -> bool {
        self.is_planning() || binding.is_some()
    }

    pub fn is_read_only(&self) -> bool {
        matches!(self, Self::ReadOnly)
    }

    /// `build`, `read_only` or `plan`, as plugins and the shell's environment see it.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Build => MODE_BUILD,
            Self::ReadOnly => MODE_READ_ONLY,
            Self::Plan(_) | Self::RemotePlan(_) => MODE_PLAN,
        }
    }
}

pub enum ExtractedCommand {
    Interrupt(Box<AgentInput>, u64, QueueItemId),
    InterruptBatch(Vec<QueuedInterrupt>),
    Compact {
        run_id: u64,
        id: QueueItemId,
        message_id: Option<MessageId>,
    },
}

pub struct QueuedInterrupt {
    pub id: QueueItemId,
    pub input: AgentInput,
    pub run_id: u64,
}

pub trait InterruptSource: Send + Sync {
    fn poll(&self) -> Option<ExtractedCommand>;

    fn has_pending_input(&self) -> bool {
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpPromptRef {
    pub qualified_name: String,
    pub arguments: HashMap<String, String>,
}

#[derive(Clone)]
pub struct AgentInput {
    pub message: String,
    /// UTF-8 byte ranges of folded pastes in `message`, for queued prompt editors.
    pub paste_ranges: Vec<Range<usize>>,
    /// The id `message` is stored under, for a caller that shows it before
    /// the agent takes it. Without one the agent picks it.
    pub message_id: Option<MessageId>,
    pub mode: AgentMode,
    /// The session's plan, which outlives planning. A planning `mode` names
    /// its own target, and that one wins while planning.
    pub plan: Option<PlanTarget>,
    pub images: Vec<ImageSource>,
    /// PDFs the user attached, which the model reads before `message`.
    pub documents: Vec<DocumentSource>,
    /// Files the caller asked to have inlined, declared rather than parsed out
    /// of `message`: `@` is too common in prose for a scan to be safe here, and
    /// the composer already knows which of them resolved to a real path.
    pub mentions: Vec<Mention>,
    /// Commits the caller asked to have inlined, declared for the same reason
    /// and resolved the same way: the composer already matched each hash
    /// against the log window it searched.
    pub commits: Vec<CommitRef>,
    pub preamble: Vec<Message>,
    pub thinking: ThinkingConfig,
    pub fast: bool,
    /// No `Default` on this struct so adding a field forces every call site to update.
    pub prompt: Option<Box<McpPromptRef>>,
    /// Resume with no turn of the caller's own: the run starts from history as
    /// it stands, and the agent decides what the request tail still needs.
    pub resume: bool,
}

/// Editable text with UTF-8 byte ranges for the pastes a composer folds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputDraft {
    pub text: String,
    pub paste_ranges: Vec<Range<usize>>,
}

impl InputDraft {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
}

impl From<String> for InputDraft {
    fn from(text: String) -> Self {
        Self {
            text,
            paste_ranges: Vec::new(),
        }
    }
}

impl From<&str> for InputDraft {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

impl AgentInput {
    /// Replaces user-authored content without changing admission identity or run settings.
    pub fn replace_content(&mut self, input: Self) {
        self.message = input.message;
        self.paste_ranges = input.paste_ranges;
        self.images = input.images;
        self.documents = input.documents;
        self.mentions = input.mentions;
        self.commits = input.commits;
        self.preamble = input.preamble;
        self.prompt = input.prompt;
    }

    /// Takes over what an edit of `earlier` left out: its images and documents when the edit
    /// attaches none, and each commit and mention whose spelling the edited text still holds.
    pub fn keep_attachments_of(&mut self, earlier: Self) {
        if self.images.is_empty() && self.documents.is_empty() {
            self.images = earlier.images;
            self.documents = earlier.documents;
        }
        self.keep_references_of(earlier.commits, earlier.mentions);
    }

    /// Takes over each of `earlier`'s commits and mentions whose spelling the text still holds,
    /// which a prompt handed back as content blocks has no block for.
    pub fn keep_references_of(&mut self, commits: Vec<CommitRef>, mentions: Vec<Mention>) {
        for commit in commits {
            if self.message.contains(&commit.raw) && !self.commits.contains(&commit) {
                self.commits.push(commit);
            }
        }
        for mention in mentions {
            if self.message.contains(&mention.raw) && !self.mentions.contains(&mention) {
                self.mentions.push(mention);
            }
        }
    }

    /// Whether the caller gave nothing to send: no text, image, document,
    /// preamble or prompt.
    pub fn is_blank(&self) -> bool {
        self.message.trim().is_empty()
            && self.images.is_empty()
            && self.documents.is_empty()
            && self.preamble.is_empty()
            && self.prompt.is_none()
    }

    /// Whether the run this input starts has a session plan to work on.
    pub fn has_session_plan(&self) -> bool {
        self.mode.has_session_plan(self.plan.as_ref())
    }

    /// The plan the run works on: the planning target, else the binding.
    pub fn session_plan(&self) -> Option<PlanTarget> {
        self.mode.plan_target().or_else(|| self.plan.clone())
    }
}
