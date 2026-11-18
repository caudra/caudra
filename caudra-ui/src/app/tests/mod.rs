use super::btw::{
    ASKED_FROM_PREFIX, CATCHUP_FOCUS_PREFIX, CATCHUP_HEADER, CATCHUP_PROMPT, NOTHING_TO_CATCH_UP,
};

use super::*;

use crate::agent::shared_queue::{self, QueueReceiver};

use crate::agent::tools_preview_source;

use crate::app::permission_editor::tests::workbench_workspace;

use crate::app::questions::NOTE_DRAFT_SEPARATOR;

use crate::app::sandbox::attached_sandbox_instance;

use crate::app::tasks::{MAIN_TASK_ID, TaskStatus};

use crate::app::tooltip::ChordTopic;

use crate::chat::{CANCELLED_TEXT, DONE_TEXT, ERROR_TEXT};

use crate::components::audit_log::PanelTab;

use crate::components::changelog_modal::fixture as changelog_fixture;

use crate::components::command::{
    ASIDE_CATCHUP, ASIDE_COMMANDS, ASIDE_NEW, BUILTIN_COMMANDS, CommandPalette, ParsedCommand,
};

use crate::components::context_modal::{
    EXPANDED_TITLE as CONTEXT_EXPANDED_TITLE, TITLE as CONTEXT_TITLE,
};

use crate::components::docs_modal::fixture as docs_fixture;

use crate::components::document_view::COPIED_SELECTION;

use crate::components::env_modal::{EDIT_KEY as ENV_EDIT_KEY, PATTERN_KEY as ENV_PATTERN_KEY};

use crate::components::file_walk::UNREADABLE_DIR_MSG;

use crate::components::goal_panel::{FooterCommand, GOAL_CLEAR, GOAL_MODEL, PanelCommand};

use crate::components::help_modal::HelpTarget;

use crate::components::input::ChordHint;

use crate::components::key_freshness::QUIET_GAP;

use crate::components::keybindings::{Bind, KeybindContext, key as kb, leader as chord};

use crate::components::message_actions::ACTIONS_MAIN_CHAT_ONLY;

use crate::components::messages::{ASSISTANT_LABEL, ReviewTarget};

use crate::components::peer_manager::SubscriptionChange;

use crate::components::plan_form::ASK_HINT_INDEX as PLAN_ASK_HINT;

use crate::components::projection_modal::UNPREPARED as PROJECTION_UNPREPARED;

use crate::components::queue_actions::QueueActionKind;

use crate::components::queue_panel::{QueueAction, QueueHit, QueueHitTarget};

use crate::components::rewind_picker::RewindEntry;

#[cfg(unix)]
use crate::components::sandbox_manager::SandboxAction;

#[cfg(unix)]
use crate::components::sandbox_manager::tests::fixture as sandbox_manager_fixture;

use crate::components::side_transcript::SideTranscript;

use crate::components::status_bar::StatusBarHitTarget;

use crate::components::storage_modal::{
    EXPANDED_TITLE as STORAGE_EXPANDED_TITLE, TITLE as STORAGE_TITLE,
};

use crate::components::tools_modal::ToolsScope;

use crate::components::usage_modal::{SCOPE_KEY, UsageScope};

use crate::components::{
    DisplaySource, ExitRequest, ForkedSession, SubscriptionProvider, ToolProgress, ToolStatus,
    buffer_text, key, test_model,
};

use crate::repaint::expect::{OWED, QUIET};

use crate::sandbox::NETWORK_PENDING;

use crate::selection::{SelectableZone, SelectionState, SelectionZone};

use crate::test_host::{install_asides, reinstall_asides};

use crate::test_pattern_discovery_report;

use arc_swap::ArcSwap;

use caudra_agent::agent::aside::{
    AsideChange, AsideDelta, AsideEnd, AsideEvent, AsideOutcome, AsideQuestion,
};

use caudra_agent::answers::PendingAnswer;

use caudra_agent::command::CustomCommand;

use caudra_agent::commits::repo::CommitSummary;

use caudra_agent::context::{
    ContextBuiltinState, ContextInventory, ContextModel, ContextReadiness, ContextReserve,
    ContextUsage, ContextWindow, RequestPrefix,
};

use caudra_agent::decisions::Decisions;

use caudra_agent::headless::{InteractiveRun, Submitting};

use caudra_agent::mcp::config::{McpConfigSource, McpReviewSummary};

use caudra_agent::permissions::pattern_recognition::{
    CandidateEvidence, InvocationOutcome, ObservationProvenance, PatternCandidate, SupportCount,
};

use caudra_agent::permissions::{
    PermissionAnswer, PermissionLifetime, PermissionManager, PermissionRequest,
    PermissionResourceSelector, PermissionRuleRecord, RuleOrigin,
};

use caudra_agent::secrets::scope::{ForeignEntry, remember};

use caudra_agent::secrets::{SecretScope, SecretValue, SecretVaults};

use caudra_agent::session::changes::NO_CHANGE_RECORDS;

use caudra_agent::session::control::{
    AsideAdmission, AsidePrompt, AsideRequest, ClientState, ControlCapabilities, ControlReply,
    Controller, EMPTY_PROMPT_ERR, QueueControl, RunController, SessionCommand, SessionController,
    SessionRequest, TaskSwitched, TransitionReceipt,
};

use caudra_agent::session::scheduler::WakeSuppression;
use caudra_agent::session::{SessionGoal, SessionSnapshot, SessionStateChange};

use caudra_agent::task_guidance::{GuidanceEnd, TaskGuidance, TaskGuidanceChange};

use caudra_agent::tools::native::plan::{self, PlanTarget, PlanWriteResult};

use caudra_agent::tools::native::secret::SecretReply;

use caudra_agent::tools::profile_policy::PLAN_REQUIRED;

use caudra_agent::tools::registry::{
    ExecFuture, HeaderFuture, HeaderResult, ParseError, Tool, ToolExecResult, ToolInvocation,
};

use caudra_agent::tools::test_support::{MOCK_TOOL_OUTPUT, NamedMock, stub_ctx, stub_ctx_asking};

use caudra_agent::tools::{
    DescriptionContext, FILE_READ_TOOL_NAME, PermissionScopes, SHELL_TOOL_NAME,
    TODOWRITE_TOOL_NAME, ToolContext, ToolEffect, ToolRegistry, VIEW_IMAGE_TOOL_NAME, native,
};

use caudra_agent::types::{
    AnswerKind, AskedQuestion, HOST_EVENT_RUN_ID, QUESTION_DISMISSED_REPLY, QuestionEvent,
    QuestionOption, QuestionReply, QuestionSource, TodoItem, TodoPriority, TodoStatus,
};

use caudra_agent::{
    BatchProgressEvent, BatchToolEntry, BatchToolStatus, CallStage, CancelMap, CancelToken,
    ConversationControl, DoneReason, EventSender, GoalResult, GoalStatus, GoalVerdict,
    HistorySnapshot, ImageMediaType, McpConfigErrors, McpPromptInfo, McpServerInfo,
    McpServerStatus, McpSnapshot, McpSnapshotReader, SettingsChange, SharedBuf, SubagentActivity,
    SubagentProgress, TaskProvenance, TextOutput, ToolAccounting, ToolDoneEvent, ToolOutput,
    ToolStartEvent, TurnCompleteEvent,
};

use caudra_config::decisions::{DecisionEndpoint, DecisionProtocol, DecisionsConfig};

use caudra_config::sandbox::SandboxName;

use caudra_config::{
    Effect, FeatureFlags, InboundPolicy, PermissionReviewCandidate, PermissionReviewKind,
    PermissionRule, PermissionSource, PermissionsConfig, SkillPacks, ToolKey, UiConfig,
};

use caudra_lua::test_support::{HintWriterHandle, hint_writer_pair};

use caudra_lua::{
    BuiltinAction, FloatConfig, HintReader, KeymapReader, LuaCommandInfo, LuaCommandReader,
};

use caudra_providers::model_registry::{self, Binding};

use caudra_providers::provider::{BoxFuture, Provider};

use caudra_providers::{
    AgentError, Billing, ContentBlock, HistoryItem, HistoryItemKind, Message, ProviderEvent,
    RequestOptions, Role, StopReason, StreamResponse, THINKING_USAGE, TaskEventOrigin, TokenUsage,
    UserOrigin, expand_message, merge_history_items, project_messages,
};

use caudra_storage::StateClass;

use caudra_storage::changelog;

use caudra_storage::goal_log::GoalEvaluationOutcome;

use caudra_storage::id::{ControllerId, ItemId, MessageId, SandboxId};

use caudra_storage::local_documents::LocalDocumentStore;

use caudra_storage::permission_patterns::{
    ArgumentRole, PATTERN_SCHEMA_VERSION, PatternContext, PatternDefinition, PatternToken,
    SlotCombinations,
};

use caudra_storage::plans::PlanFile;

use caudra_storage::prompt_stash::{PromptStash, StashEntry};

use caudra_storage::sessions::{
    PermissionMode, SESSIONS_DB_FILE, SessionActivity, SessionArrangement, SessionDatabase,
    SessionLocation, SessionMeta, StoredActiveGoal, StoredAutomationControls, StoredGoalVerdict,
    StoredGoalWait, StoredImage, StoredInboundPolicy, StoredMode, StoredPasteRange,
    StoredPeerControls, StoredPromptAdmission, StoredQueuedDraft, StoredQueuedPrompt,
    StoredSubagent, StoredSubagentOutcome, StoredTokenUsage, UnrecordedCall,
};

use caudra_storage::state::{self as stored_state, SCOPE_GLOBAL, StateKey};

use caudra_storage::thinking::StoredThinking;

use caudra_storage::tool_outputs::{ToolOutputError, ToolOutputStore};

use caudra_storage::usage_ledger::{LedgerPurpose, TurnUsage, UsageLedger, UsageSlice};

use caudra_storage::version::UpdateChannel;

use caudra_storage::view::ViewMode;

use caudra_storage::workspace_binding::StoredWorkspaceBinding;

use caudra_workbench::keys as workbench_keys;

use caudra_workspace::{
    CollectionRevision, LocalDocumentRef, OperationId, PlanRef, ProjectAsset, ProjectAssetContent,
    ProjectAssetManifest, SessionWorkspaceBinding, WorkspaceAssetService, WorkspaceCapabilities,
    WorkspaceCursor, WorkspaceError, WorkspaceHandle, WorkspaceServices, WorkspaceSession,
};

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, ModifierKeyCode, MouseButton,
    MouseEventKind,
};

use ratatui::Terminal;

use ratatui::backend::TestBackend;

use ratatui::buffer::CellDiffOption;

use ratatui::layout::{Position, Rect};

use ratatui::text::Line;

use std::fs;

use std::hash::{DefaultHasher, Hash, Hasher};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use std::path::{Path, PathBuf};

use std::slice::from_ref;

use std::time::{Duration, Instant};

use tempfile::{Builder, TempDir};

use unicode_width::UnicodeWidthStr;

mod asides;
/// The session's side of its automation runtime, against a real runtime of the session.
pub(crate) mod automation_runtime;
/// The App's side of autopilot.
mod autopilot;
mod background_runtime;
mod composer;
/// Questions the main agent asked without waiting, sharing the one docked
/// form with the questions an agent waits on.
mod deferred_questions;
mod engine_decisions;
mod general;
mod goal_log;
mod logs_text_selection;
mod modals;
mod modes;
mod overlay_scrollbar_selection;
mod permissions;
mod question_forms;
mod queueing;
#[cfg(unix)]
mod remote_automations;
#[cfg(unix)]
mod remote_guidance;
#[cfg(unix)]
mod remote_queue;
#[cfg(unix)]
mod remote_restart;
#[cfg(unix)]
mod remote_tab;
#[cfg(unix)]
mod remote_tasks;
mod rendering;
mod sessions;
mod shell_commands;
mod shell_details_scrollbar;
mod status;
mod task_work;
/// Every surface drawn in the theme it shows, then again after the theme
/// switches the way an appearance change switches it. A cell left at
/// `Color::Reset` is painted in the terminal's own colours, so a dark theme on a
/// light terminal shows a light patch there. A cell still in the old theme's
/// colours never switched.
mod theme_colours;

const WRITER_DRAIN_TIMEOUT: Duration = Duration::from_secs(30);

const TODO_MAIN_TEXT: &str = "Review the main implementation";

const TODO_FIRST_ID: &str = "sticky-todo-research";

const TODO_FIRST_NAME: &str = "Research task-local state";

const TODO_FIRST_TEXT: &str = "Inspect task history";

const TODO_SECOND_ID: &str = "sticky-todo-validation";

const TODO_SECOND_NAME: &str = "Validate task-local state";

const TODO_SECOND_TEXT: &str = "Verify isolated progress";

const PROGRAM_STATUS_DECISION: &str = "User decisions must remain distinct from automatic work";

const PROGRAM_STATUS_AUTOMATIC: &str = "Automatic work must not request user intervention";

const QUESTION_BTW_MAIN_DRAFT: &str = "Keep the main composer draft";

const QUESTION_BTW_REPLACEMENT: &str = "Which replacement?";

const QUESTION_BTW_INPUT_TOKENS: u64 = 100;

const LONG_FLASH_DURATION: Duration = Duration::from_secs(60);

const CONFIRMATION_TIMINGS: [(Duration, bool); 4] = [
    (Duration::from_millis(1500), true),
    (Duration::from_secs(2), true),
    (Duration::from_secs(3), false),
    (Duration::from_secs(4), false),
];

const SELECTED_BUILD_TOOLS: &str = "Selected Build · next user message";

const PREVIEW_PLAN_FILE: &str = "preview-only-plan.md";

const PREVIEW_PERMISSION_ID: &str = "preview-permission";

const PREVIEW_PERMISSION_COMMAND: &str = "pwd";

const PREVIEW_VISION_MODEL: &str = "aperture/mistral/mistral-medium-latest";

#[cfg(unix)]
const PRIVATE_TEST_DIRECTORY_MODE: u32 = 0o700;

const HANDOFF_PLAN_FILE: &str = "test-plan.md";

const HANDOFF_PLAN_CONTENT: &str = "# Captured plan\n\nImplement without reading files.";

const HANDOFF_PLAN_CHANGED: &str = "# A later plan revision";

const COMMITTED_PLAN_REF: &str = "plan-committed";

const PEER_CONTROL_PROMPT: &str = "Keep the peer controls across a reload.";

const PEER_HANDLE: &str = "release-agent";

const PEER_TOPIC: &str = "release.**";

const PEER_GROUP: &str = "release-triage";

const PEER_MANAGER_QUESTION_LINES: usize = 48;

const OPENAI_SETUP_MODEL: &str = "openai/gpt-6.1-sol";

const SETUP_HIGH_EFFORT: &str = "high";

const SETUP_OFF: &str = "off";

const DECISIONS_COMMAND: &str = "/decisions";

pub(crate) const DECISIONS_TEST_BASE_URL: &str = "http://127.0.0.1:9";

const PATTERN_TEST_ANALYSIS: &str = "test-analysis/v1";

const PATTERN_TEST_SOURCE: &str = "history-test";

const PATTERN_TEST_COMMAND: &str = "fixture-command";

const PROJECT_PERMISSION_TEST_SCOPE: &str = "cargo check -p caudra-ui";

const REPORTED_PERMISSION_FIRST: &str = "physical-first";

const REPORTED_PERMISSION_COMMAND: &str = "cargo check";

const KEYBOARD_COMMIT: &str = "é東京";

const KEYBOARD_IMAGE_PATH: &str = "/tmp/keyboard-image.png";

const PERMISSION_TITLE: &str = "Allow shell command?";

const PERMISSION_EDITOR_DRAFT: &str = "unsaved editor text";

const REPEAT_FIELD_TEXT: &str = "repeat field";

const REPEAT_WORDS: &str = "alpha beta";

const REPEAT_FIELD_EDITED: &str = "repeat fiel";

const REPEAT_EDITOR_FILE: &str = "repeat-input.txt";

const RELOCATION_DRAFT: &str = "keep this draft";

const PROJECTION_QUESTION: &str = "list the files";

/// What [`test_model`] answers as, so a turn recorded in a test lands under
/// the session's own provider the way a real one does.
const TEST_PROVIDER: &str = "anthropic";

const MISSING_ZONE: &str = "the transcript must have registered a zone";

const BAR_IGNORED: &str = "the pointer moved the view somewhere it should not have";

const ARMING_LEADER_IS_INERT_MSG: &str = "arming the leader waits for a second key, it never acts";

const MENTION_POPUP_LINGERED: &str = "choosing a file must close the popup";

const MENTION_ROW_MISSING: &str = "the popup drew no row for the path under test";

const MENTIONED_FILE: &str = "target.rs";

const MENTION_OPENED: &str = "the workbench opened for a press and release that named nothing";

const COMMIT_ID: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";

const COMMIT_SUBJECT: &str = "Fix login crash";

const COMMIT_AUTHOR: &str = "Ada Lovelace";

const COMMIT_UNIX_SECONDS: i64 = 1_700_003_600;

const COMMIT_POPUP_CLOSED: &str = "typing # over a loaded log must open the popup";

const COMMIT_POPUP_LINGERED: &str = "choosing a commit must close the popup";

const COMMIT_READ_LOCALLY: &str = "a remote log must be read through the workbench";

const OTHER_PROVIDER: &str = "openrouter";

const QUEUE_MENU_MISSING: &str = "the three-dot affordance must open the queue menu";

const QUEUE_MENU_ENTRY_MISSING: &str = "the queue menu did not offer the action under test";

const QUEUE_ROW_MISSING: &str = "the queue panel drew no row";

const RESUME_PROMPT_TEXT: &str = "keep going";

const LEDGER_PROVIDER: &str = "anthropic";

const LEDGER_MODEL: &str = "claude-opus-5";

const LEDGER_COST: f64 = 0.25;

const GOAL_REASON: &str = "lint has not run";

const GOAL_INPUT: u64 = 400;

const GOAL_OUTPUT: u64 = 90;

const GOAL_COST: f64 = 0.125;

const TASK_ID: &str = "task1";

pub(crate) const RESEARCH_NAME: &str = "research";

const SUB_TOOL_ID: &str = "sub_t1";

const RETRY_MESSAGE: &str = "overloaded";

const RETRY_ATTEMPT: u32 = 2;

const RETRY_DELAY_MS: u64 = 604_800_000;

const RETRY_DELAY: Duration = Duration::from_millis(RETRY_DELAY_MS);

const TASK_PICK_LEAKED: &str = "a pick made in a task must go to the task, not the session";

const SWITCHED_LEVEL: &str = "high";

const STOPPED_TASK_PROMPT: &str = "look into it";

const TASK_THINKING: &str = "xhigh";

const CONVERSATION_PERMISSION_PATTERN: &str = "just *";

const FIRST_TURN_PROMPT: &str = "the turn that earns a row";

const SONNET_SPEC: &str = "anthropic/claude-sonnet-4-5";

const GOAL_CONDITION: &str = "all focused tests pass";

const QUEUED_PROMPT: &str = "queued after the reopen";

const GOAL_NOT_QUEUED: &str = "a goal set while busy must owe its kickoff, not queue it";

const GOAL_KICKS_OFF_ONCE: &str = "an owed goal must kick off once, as its condition";

const CONTEXT_COMMAND: &str = "/context";

const DOCS_COMMAND: &str = "/docs";

const CHANGELOG_COMMAND: &str = "/changelog";

const IMAGE_PATH_PASTE: &str = "file:///tmp/nonexistent.png";

const PASTED_IMAGE_FILE: &str = "pasted.png";

const PASTED_IMAGE_INLINE: &str =
    "a pasted image was saved as inline base64, not a media reference";

const CONTEXT_UPPERCASE_COMMAND: &str = "/CONTEXT";

const CONTEXT_ALL_TRAILING_COMMAND: &str = "/context all   ";

const CONTEXT_EXCESS_ARGS_COMMAND: &str = "/context all extra";

const OTHER_MODEL_ID: &str = "other-model";

const OTHER_MODEL_SPEC: &str = "anthropic/other-model";

const MODEL_UNASKED: &str = "a toggle must ask for the model its mode was left on";

const PICK_MISFILED: &str = "a choice must be remembered against the mode it was made in";

const TASK_CONTEXT_SPEC: &str = "test/task-context";

const CHAT_CONTEXT_WINDOW: u32 = 128_000;

fn set_zone(app: &mut App, zone: SelectionZone, area: Rect) {
    app.zones.push(SelectableZone { area, zone });
}

fn build_app(dir: StateDir, writer: Arc<SessionWriter>) -> App {
    build_app_with_lua(dir, writer, LuaCommandReader::empty())
}

fn build_app_with_lua(
    dir: StateDir,
    writer: Arc<SessionWriter>,
    lua_commands: LuaCommandReader,
) -> App {
    let model = test_model();
    let mut session = AppSession::new("test-model", "");
    let workspace = dir
        .path()
        .join("caudra-ui-test-workspaces")
        .join(session.id.to_string());
    std::fs::create_dir_all(&workspace).unwrap();
    #[cfg(unix)]
    for path in [workspace.parent().unwrap(), &workspace] {
        fs::set_permissions(
            path,
            fs::Permissions::from_mode(PRIVATE_TEST_DIRECTORY_MODE),
        )
        .unwrap();
    }
    session.set_cwd(workspace.to_string_lossy().into_owned());
    *App::new(
        &model,
        session,
        dir,
        Arc::new(ArcSwapOption::empty()),
        McpSnapshotReader::empty(),
        McpConfigErrors::new(PathBuf::new()),
        lua_commands,
        KeymapReader::empty(),
        HintReader::empty(),
        writer,
        UiConfig::default(),
        100,
        caudra_storage::log::DEFAULT_MAX_FILES,
        docs_fixture::library,
        changelog_fixture::notes,
        Arc::new(PermissionManager::new_nonpersistent(
            PermissionsConfig {
                rules: vec![],
                ..Default::default()
            },
            PathBuf::from("/tmp"),
            Arc::default(),
        )),
        Arc::from([]),
        caudra_lua::EventHandle::disconnected_for_test(),
        Arc::new(caudra_config::ModelPolicy::default()),
        Arc::new(caudra_agent::prompt::profile::PromptProfileCatalog::default()),
        None,
        FeatureFlags::all(),
    )
}

fn test_writer(dir: StateDir) -> SessionWriter {
    SessionWriter::new(dir, flume::unbounded().0)
}

thread_local! {
    /// Retiring or checkpointing a session writes to `caudra.db` under
    /// the state dir, so pointing every app at `env::temp_dir()` put the whole
    /// suite on one database. Under load the write lock timed out and
    /// `retire_current_session` failed, taking `/new` and session loading down
    /// with it. Tests on one thread still share a dir, which is what a second
    /// app in the same test wants; tests that run at the same time never can.
    static TEST_STATE_DIR: TempDir = private_tempdir();
}

pub(crate) fn private_tempdir() -> TempDir {
    let builder = &mut Builder::new();
    #[cfg(unix)]
    builder.permissions(fs::Permissions::from_mode(PRIVATE_TEST_DIRECTORY_MODE));
    builder
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap()
}

fn test_state_dir() -> StateDir {
    TEST_STATE_DIR.with(|dir| StateDir::from_path(dir.path().to_path_buf()))
}

pub(crate) fn test_app() -> App {
    let dir = test_state_dir();
    let mut app = build_app(dir.clone(), Arc::new(test_writer(dir)));
    app.queue.set_shared(shared_queue::unclaimed_queue());
    app
}

/// A `test_app` past its idle splash, whose animation would mask every
/// other cadence.
pub(crate) fn app_without_splash() -> App {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(agent_msg(AgentEvent::TextDelta { text: "hi".into() }));
    app.update(done_event());
    app
}

pub(crate) fn tempdir_app() -> (TempDir, StateDir, Arc<SessionWriter>, App) {
    let tmp = private_tempdir();
    let dir = StateDir::from_path(tmp.path().to_path_buf());
    let writer = Arc::new(test_writer(dir.clone()));
    let app = build_app(dir.clone(), Arc::clone(&writer));
    (tmp, dir, writer, app)
}

pub(crate) fn mouse_event(kind: MouseEventKind, column: u16, row: u16) -> Msg {
    Msg::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

pub(crate) fn agent_msg(event: AgentEvent) -> Msg {
    agent_msg_with_run_id(event, 1)
}

/// Reports `run_id` started on a queued prompt, as the session reports a run it starts before
/// any event of it.
pub(crate) fn start_queued_run(app: &mut App, run_id: u64) {
    let (starts, run_starts) = flume::unbounded();
    starts.send(queued_run(run_id)).unwrap();
    app.run_starts = Some(run_starts);
}

/// The start of `run_id` on a queued prompt, as the session reports it.
pub(crate) fn queued_run(run_id: u64) -> InteractiveRun {
    InteractiveRun {
        run_id,
        started: Instant::now(),
        automatic: false,
        started_by: Some(StartedBy::User),
        closes_interruption: false,
        task_event_ids: Vec::new(),
        workflow_events: Vec::new(),
        automation_events: Vec::new(),
        mode: AgentMode::Build,
    }
}

fn agent_msg_with_run_id(event: AgentEvent, run_id: u64) -> Msg {
    Msg::Agent(Box::new(Envelope {
        task: None,
        event,
        subagent: None,
        run_id,
        workflow: None,
    }))
}

pub(crate) fn permission_event(id: &str, command: &str) -> AgentEvent {
    AgentEvent::PermissionRequest(Box::new(PermissionRequest::from_legacy(
        id.into(),
        ToolKey::native("bash"),
        vec![command.into()],
        serde_json::json!({"command": command}),
        Path::new("/tmp"),
        true,
    )))
}

fn done() -> AgentEvent {
    AgentEvent::Done {
        usage: TokenUsage::default(),
        num_turns: 1,
        reason: DoneReason::EndTurn,
    }
}

fn done_event() -> Msg {
    agent_msg(done())
}

pub(crate) fn end_turn(app: &mut App) {
    app.update(done_event());
}

fn subagent_info(parent_id: &str, name: &str) -> SubagentInfo {
    SubagentInfo {
        parent_tool_use_id: parent_id.into(),
        task_id: parent_id.into(),
        name: name.into(),
        prompt: None,
        model: None,
        thinking: None,
        fast: false,
        steer_tx: None,
        control: None,
    }
}

fn subagent_msg(event: AgentEvent, parent_id: &str, name: Option<&str>) -> Msg {
    subagent_msg_with_run_id(event, parent_id, name, 1)
}

fn subagent_msg_with_run_id(
    event: AgentEvent,
    parent_id: &str,
    name: Option<&str>,
    run_id: u64,
) -> Msg {
    Msg::Agent(Box::new(Envelope {
        task: None,
        event,
        subagent: Some(subagent_info(parent_id, name.unwrap_or("Agent"))),
        run_id,
        workflow: None,
    }))
}

fn subagent_msg_with_model(event: AgentEvent, parent_id: &str, name: &str, model: &str) -> Msg {
    let mut info = subagent_info(parent_id, name);
    info.model = Some(model.into());
    Msg::Agent(Box::new(Envelope {
        task: None,
        event,
        subagent: Some(info),
        run_id: 1,
        workflow: None,
    }))
}

fn subagent_msg_with_info(event: AgentEvent, subagent: SubagentInfo) -> Msg {
    Msg::Agent(Box::new(Envelope {
        task: None,
        event,
        subagent: Some(subagent),
        run_id: 1,
        workflow: None,
    }))
}

fn tool_start(id: &str, tool: &str) -> AgentEvent {
    AgentEvent::ToolStart(Box::new(ToolStartEvent {
        id: id.into(),
        effect: ToolEffect::Unknown,
        tool: tool.into(),
        summary: id.into(),
        annotation: None,
        input: None,
        raw_input: None,
        output: None,
        render_header: None,
        early: false,
    }))
}

fn turn_complete(usage: TokenUsage, model: &str, cost: Option<f64>) -> AgentEvent {
    turn_complete_from(TEST_PROVIDER, usage, model, cost, LedgerPurpose::Chat, 0)
}

fn turn_complete_from(
    provider: &str,
    usage: TokenUsage,
    model: &str,
    cost: Option<f64>,
    purpose: LedgerPurpose,
    context_window: u32,
) -> AgentEvent {
    AgentEvent::TurnComplete(Box::new(TurnCompleteEvent {
        message: Default::default(),
        usage,
        model: model.into(),
        provider: provider.into(),
        purpose,
        interrupted: false,
        cost,
        billing: Billing::Api,
        account: None,
        context_size: None,
        context_window,
    }))
}

fn context_snapshot(spec: &str, window: u32) -> ContextSnapshot {
    ContextSnapshot {
        readiness: ContextReadiness::PreparedNextRequest,
        mode: AgentMode::Build,
        audience: ToolAudience::MAIN,
        model: ContextModel {
            spec: spec.to_owned(),
            provider_display_name: TEST_PROVIDER.to_owned(),
        },
        window: ContextWindow {
            tokens: window,
            reserve: ContextReserve::Disabled,
        },
        usage: ContextUsage::default(),
        measured: None,
        inventory: ContextInventory::default(),
    }
}

fn current_context_snapshot(app: &App) -> ContextSnapshot {
    let mut snapshot = context_snapshot(&app.state.model.spec(), app.state.model.context_window);
    snapshot.mode = app.execution_agent_mode();
    snapshot
}

fn tools_preview_app() -> App {
    let mut app = test_app();
    app.state.mode = Mode::Build;
    app.state.applied_mode = Mode::Build;
    let policy = serde_json::from_value(serde_json::json!({"overrides":{"plan":"eager"}})).unwrap();
    app.tools_preview_source = Some(Arc::new(tools_preview_source(Default::default(), policy)));
    app.state.plan = PlanState::Drafting(Path::new(&app.state.session.cwd).join(PREVIEW_PLAN_FILE));
    app.execution_mode = Some(Arc::new(ArcSwap::from_pointee(AgentMode::Build)));
    app.shared_history = Some(Arc::new(ArcSwap::from_pointee(HistorySnapshot::default())));
    app
}

fn tool_results_submitted() -> AgentEvent {
    AgentEvent::ToolResultsSubmitted {
        message: Box::new(Message::user(String::new())),
    }
}

fn with_text(app: &mut App) {
    app.update(Msg::Key(key(KeyCode::Char('h'))));
    app.update(Msg::Key(key(KeyCode::Char('i'))));
}

fn with_image(app: &mut App) {
    let img = ImageSource::new(ImageMediaType::Png, Arc::from("dGVzdA=="));
    app.input_box.attach_image(img);
}

const ACTIVITY_TASK: &str = "activity-child";

const ACTIVITY_PROMPT: &str = "count this exchange";

const FIRST_FAVORITE: &str = "zai/glm-5";

const SECOND_FAVORITE: &str = "anthropic/claude-opus-4-6-20260101";

const ADMISSION_WHILE_TASKS_RUN: &str = "fold in the audit finding";

fn streaming_app_without_queue() -> App {
    let dir = test_state_dir();
    let mut app = build_app(dir.clone(), Arc::new(test_writer(dir)));
    app.status = Status::Streaming;
    app
}

fn attach_processing_queue(app: &mut App) -> QueueReceiver {
    let (shared, receiver) = shared_queue::queue();
    app.queue.set_shared(shared);
    receiver.set_active_run(app.queue.generation());
    receiver
}

fn queued_msg(text: &str) -> QueuedMessage {
    QueuedMessage {
        text: text.into(),
        images: vec![],
        mentions: Vec::new(),
        commits: Vec::new(),
        paste_ranges: Vec::new(),
    }
}

fn stored_queued_prompt(text: &str) -> StoredQueuedPrompt {
    StoredQueuedPrompt {
        mode: Some(StoredMode::Plan),
        text: text.into(),
        images: Vec::new(),
        paste_ranges: Vec::new(),
    }
}

fn app_with_queued_message() -> App {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.queue_and_notify(queued_msg("queued"));
    app
}

/// Arms the leader and plays the chord's second key, returning what the chord
/// itself produced. Arming never yields actions of its own.
pub(crate) fn press_chord(app: &mut App, chord: Bind) -> Vec<Action> {
    let armed = app.update(Msg::Key(kb::LEADER.to_key_event()));
    assert!(armed.is_empty(), "{ARMING_LEADER_IS_INERT_MSG}");
    app.update(Msg::Key(chord.to_key_event()))
}

pub(crate) fn type_and_submit(app: &mut App, text: &str) -> Vec<Action> {
    for c in text.chars() {
        app.update(Msg::Key(key(KeyCode::Char(c))));
    }
    app.update(Msg::Key(key(KeyCode::Enter)))
}

pub(crate) fn cancel_app(app: &mut App) {
    app.last_esc = Some(Instant::now());
    app.update(Msg::Key(key(KeyCode::Esc)));
}

pub(crate) fn error_app(app: &mut App) {
    app.update(agent_msg(AgentEvent::Error {
        message: "boom".into(),
    }));
}

pub(crate) fn cmd(line: &str) -> ParsedCommand {
    ParsedCommand::from_line(line)
}

fn type_slash(app: &mut App) {
    app.update(Msg::Key(key(KeyCode::Char('/'))));
}

fn ctrl(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::CONTROL)
}

const DELEGATE_ID: &str = "toolu_delegate";

const DELEGATE_NAME: &str = "Rename the workflow";

const DELEGATE_PROMPT: &str = "Rename it everywhere.";

fn delegation(
    parent_id: &str,
    name: Option<&str>,
    prompt: Option<&str>,
) -> caudra_agent::Delegation {
    caudra_agent::Delegation {
        parent_tool_use_id: parent_id.into(),
        name: name.map(String::from),
        prompt: prompt.map(String::from),
        task_id: None,
    }
}

fn delegation_msg(delegations: Vec<caudra_agent::Delegation>) -> Msg {
    agent_msg(AgentEvent::ToolInputDelta {
        id: DELEGATE_ID.into(),
        name: caudra_agent::tools::TASK_TOOL_NAME.into(),
        delta: String::new(),
        preview: None,
        size: None,
        body: None,
        roster: None,
        todos: None,
        patch: None,
        delegations,
        complete: false,
    })
}

const SUBAGENT_NAME: &str = "research";

const SUB_TOKENS: TokenUsage = TokenUsage {
    input: 1_000,
    output: 200,
    cache_creation: 300,
    cache_read: 400,
};

const SUB_COST: Option<f64> = Some(0.007);

const MAIN_TOKENS: TokenUsage = TokenUsage {
    input: 500,
    output: 100,
    cache_creation: 0,
    cache_read: 0,
};

const MAIN_COST: Option<f64> = Some(0.002);

const MAIN_MODEL: &str = "main-model";

fn main_turn() -> Msg {
    agent_msg(turn_complete(MAIN_TOKENS, MAIN_MODEL, MAIN_COST))
}

fn sub_turn_complete() -> Msg {
    subagent_msg(
        turn_complete(SUB_TOKENS, "child-model", SUB_COST),
        TASK_ID,
        Some(SUBAGENT_NAME),
    )
}

const SIGMA_BAR_WIDTH: u16 = 140;

const THINKING_PICKER_SHUT: &str = "the thinking chip must open the picker";

const SUBSCRIPTION_TURN_COST: f64 = 0.125;

fn billed_turn(cost: f64, billing: Billing) -> Msg {
    agent_msg(AgentEvent::TurnComplete(Box::new(TurnCompleteEvent {
        message: Default::default(),
        usage: MAIN_TOKENS,
        model: MAIN_MODEL.into(),
        provider: TEST_PROVIDER.into(),
        purpose: LedgerPurpose::Chat,
        interrupted: false,
        cost: Some(cost),
        billing,
        account: None,
        context_size: None,
        context_window: 0,
    })))
}

/// What one call cost, who paid, and what it was for.
type Spent = (f64, Billing, LedgerPurpose);

/// Reports spend the way its purpose does: a chat turn completes, while a
/// decision call arrives as usage beside it.
fn spent(&(cost, billing, purpose): &Spent) -> Msg {
    match purpose {
        LedgerPurpose::Chat => billed_turn(cost, billing),
        purpose => agent_msg(AgentEvent::ModelUsage {
            usage: MAIN_TOKENS,
            cost: Some(cost),
            billing,
            provider: TEST_PROVIDER.into(),
            model: MAIN_MODEL.into(),
            purpose,
            account: None,
        }),
    }
}

/// Billed and subscription totals, for the session and for the main chat the
/// status bar draws.
fn spend_shown(app: &App) -> [Option<f64>; 4] {
    [
        app.state.cost,
        app.state.subscription_cost,
        app.chats[0].cost,
        app.chats[0].subscription_cost,
    ]
}

/// Saves the session through the writer, then opens it in a new app the way a
/// restart (`startup`) or `/sessions` does.
fn reopen(
    mut app: App,
    writer: Arc<SessionWriter>,
    dir: &StateDir,
    startup: bool,
) -> (Arc<SessionWriter>, App) {
    app.checkpoint_now();
    let id = app.state.session.id;
    drain_writer(app, writer);
    let loaded = AppSession::load(id, dir).unwrap();
    let writer = Arc::new(test_writer(dir.clone()));
    let mut reopened = build_app(dir.clone(), Arc::clone(&writer));
    if startup {
        reopened.state = SessionState::from_session(
            loaded,
            &test_model(),
            &reopened.storage,
            &reopened.model_policy,
            Mode::Plan,
        );
        reopened.restore_resumed_session();
    } else {
        reopened
            .apply_loaded_session(loaded, &test_model())
            .unwrap();
    }
    reopened.status = Status::Streaming;
    reopened.run_id = 1;
    (writer, reopened)
}

const SUBAGENT_ELAPSED: Duration = Duration::from_millis(63_400);

fn progress_event(activity: SubagentActivity, tools: u32) -> AgentEvent {
    AgentEvent::SubagentProgress {
        progress: SubagentProgress {
            activity,
            tools,
            elapsed: SUBAGENT_ELAPSED,
        },
    }
}

fn parent_progress(app: &App, index: usize) -> Option<(&str, Option<&str>, u32)> {
    let report = &app.chats[0].message_at(index)?.progress.as_ref()?.report;
    Some((
        report.activity.label(),
        report.activity.detail(),
        report.tools,
    ))
}

fn batch_roster(id: &str, children: usize) -> AgentEvent {
    let AgentEvent::ToolStart(mut start) = tool_start(id, "batch") else {
        unreachable!("tool_start builds a ToolStart")
    };
    start.output = Some(ToolOutput::Batch {
        entries: (0..children)
            .map(|_| caudra_agent::BatchToolEntry {
                model_suffix: None,
                tool: "task".into(),
                effect: ToolEffect::Orchestrator,
                summary: "research".into(),
                status: caudra_agent::BatchToolStatus::Running,
                input: None,
                raw_input: None,
                output: None,
                annotation: None,
                refused: false,
                accounting: ToolAccounting::default(),
                provenance: None,
                revised: false,
            })
            .collect(),
        text: String::new(),
    });
    AgentEvent::ToolStart(start)
}

const SCROLL_CARD_BODY_LINES: usize = 40;

const SCROLL_CARD_TOOL: &str = "shell";

/// An app holding one open shell card whose body is long enough to be a
/// window. The command is still running, because only a running one reports
/// which edge its window is pinned to: a settled card has no tail left to
/// follow and its footer reports the counts alone.
fn app_with_scroll_card() -> App {
    let mut app = app_without_splash();
    app.update(agent_msg(tool_start(SCROLL_CARD_ID, SCROLL_CARD_TOOL)));
    app.update(agent_msg(AgentEvent::ToolOutput {
        id: SCROLL_CARD_ID.into(),
        content: (0..SCROLL_CARD_BODY_LINES)
            .map(|line| format!("line {line}\n"))
            .collect::<String>(),
    }));
    app
}

const SCROLL_CARD_ID: &str = "scroll-card";

/// The first cell inside the card's drawn window.
fn card_window_cell(app: &mut App) -> (u16, u16) {
    let area = app.msg_area();
    (area.y..area.bottom())
        .flat_map(|row| (area.x..area.right()).map(move |column| (column, row)))
        .find(|&(column, row)| app.chats[0].card_window_key_at(column, row).is_some())
        .expect("the card drew a window")
}

/// A transcript column past the gutter, whose `⋮` handle takes a press on any
/// row of its message.
const PAST_THE_GUTTER: u16 = 4;

/// Renders, then clicks the roster row `child_id` was drawn on. The row has to
/// be found after the frame it is measured in, since the roster only takes its
/// shape once the card is laid out.
fn click_roster_row(app: &mut App, child_id: &str) {
    let _ = rendered(app);
    let area = app.msg_area();
    let row = (area.y..area.bottom())
        .find(|&row| app.chats[0].dispatched_id_at(row, area).as_deref() == Some(child_id))
        .expect("the roster drew a row for the child");
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        area.x + PAST_THE_GUTTER,
        row,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        area.x + PAST_THE_GUTTER,
        row,
    ));
}

/// What a subagent's own session sends when it closes, which the `task` tool
/// does before it reports success or failure.
pub(crate) fn close_subagent_transcript(app: &mut App, id: &str) {
    observed(app, Msg::Agent(Box::new(subagent_closed(id))));
}

/// The history a live subagent's invocation sends as it closes, which ends its task.
pub(crate) fn subagent_closed(id: &str) -> Envelope {
    Envelope {
        task: None,
        event: AgentEvent::SubagentHistory {
            task_id: id.into(),
            parent_tool_use_id: id.into(),
            root_tool_use_id: id.into(),
            name: "task".into(),
            model: SONNET_SPEC.into(),
            messages: vec![],
            spec: None,
        },
        subagent: None,
        run_id: 1,
        workflow: None,
    }
}

pub(crate) fn finish_subagent(app: &mut App, id: &str, is_error: bool) {
    app.update(agent_msg(AgentEvent::ToolDone(Box::new(ToolDoneEvent {
        id: id.into(),
        tool: "task".into(),
        output: ToolOutput::Plain("result".into()),
        is_error,
        annotation: None,
        written_path: None,
        written_paths: Vec::new(),
        remote_written_paths: false,
        output_ref: None,
        output_limits: None,
        model_suffix: None,
        model_output: None,
        model_output_from_ref: false,
        documents: Vec::new(),
        accounting: ToolAccounting::default(),
    }))));
}

fn finish_subagent_task(app: &mut App, is_error: bool) {
    finish_subagent(app, TASK_ID, is_error);
}

/// A running task focused with its composer live, handing back the child
/// queue so a test can see what the composer actually steered, and the
/// task's end of it, which keeps the task running.
pub(crate) fn focused_task_composer() -> (
    App,
    caudra_agent::SteeringQueue,
    caudra_agent::SteeringQueueReceiver,
) {
    let mut app = test_app();
    app.run_id = 1;
    let (steer_tx, steer_rx) = held_task(&mut app);
    app.active_chat = 1;
    app.sync_subagent_input_target();
    (app, steer_tx, steer_rx)
}

/// Gives `app` the registry a tab's own session keeps in process.
pub(crate) fn with_task_guidance(app: &mut App) -> TaskGuidance {
    let registry = TaskGuidance::new(GuidanceEnd::Withdraw);
    app.task_guidance = Some(registry.clone());
    registry
}

/// Hands `msg` to `app` as a tab whose session runs in process hears it: the session's
/// registry saw it first.
pub(crate) fn observed(app: &mut App, msg: Msg) -> Vec<Action> {
    let changes = app.task_guidance.as_ref().map(TaskGuidance::changes);
    if let (Msg::Agent(envelope), Some(registry)) = (&msg, &app.task_guidance) {
        registry.observe_as_session(envelope);
    }
    let actions = app.update(msg);
    if let Some(changes) = changes {
        hear_guidance(app, &changes);
    }
    actions
}

/// Starts [`TASK_ID`] running in process, the registry holding the queue it reads.
fn held_task(
    app: &mut App,
) -> (
    caudra_agent::SteeringQueue,
    caudra_agent::SteeringQueueReceiver,
) {
    with_task_guidance(app);
    let (steer_tx, steer_rx) = caudra_agent::steering_queue();
    let mut info = subagent_info(TASK_ID, RESEARCH_NAME);
    info.steer_tx = Some(steer_tx.clone());
    observed(
        app,
        subagent_msg_with_info(
            AgentEvent::TextDelta {
                text: "working".into(),
            },
            info,
        ),
    );
    (steer_tx, steer_rx)
}

/// What waits on [`TASK_ID`]'s steering queue, as the registry lists it.
pub(crate) fn task_steers(app: &App) -> Vec<caudra_agent::SteeringQueueEntry> {
    app.task_guidance
        .as_ref()
        .and_then(|registry| registry.listing(TASK_ID))
        .map(|listing| listing.items)
        .unwrap_or_default()
}

/// Hands `app` every change the registry published, as the event loop does.
pub(crate) fn hear_guidance(app: &mut App, changes: &flume::Receiver<TaskGuidanceChange>) {
    for change in changes.try_iter() {
        app.hear_task_guidance(change);
    }
}

const LINK_WIDTH: u16 = 120;

fn linked_app() -> App {
    use crate::components::link_modal::tests::status;

    let mut app = test_app();
    app.features = FeatureFlags::NONE.with(Feature::Serve);
    app.set_link_status(Some(status()));
    app
}

pub(crate) fn remote_binding(sandbox: bool) -> StoredWorkspaceBinding {
    let workspace = remote_workspace_session();
    let binding = StoredWorkspaceBinding::new_with_cursor(
        workspace.binding().clone(),
        workspace.cursor().clone(),
        None,
    )
    .unwrap();
    if sandbox {
        binding.with_sandbox_record(SandboxId::generate()).unwrap()
    } else {
        binding
    }
}

fn with_custom_command(app: &mut App, name: &str, content: &str) {
    app.set_custom_commands(Arc::from([CustomCommand {
        name: name.to_string(),
        description: String::new(),
        content: content.to_string(),
        scope: caudra_agent::command::CommandScope::Project,
        accepts_args: false,
        argument_hint: None,
        source: caudra_agent::command::CommandSource::Local(PathBuf::from(
            "/project/.caudra/commands/custom.md",
        )),
    }]));
}

pub(crate) fn streaming_app() -> App {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app
}

pub(crate) fn start_subagent(app: &mut App, id: &str, name: &str) {
    app.update(subagent_msg(
        AgentEvent::TextDelta { text: "x".into() },
        id,
        Some(name),
    ));
}

pub(crate) fn app_with_subagent_id(id: &str) -> App {
    let mut app = streaming_app();
    start_subagent(&mut app, id, RESEARCH_NAME);
    app
}

fn app_with_subagent() -> App {
    app_with_subagent_id(TASK_ID)
}

fn open_search(app: &mut App) {
    app.search_modal.open(0, true);
}

const TRANSCRIPT_LINES: usize = 50;

const TRANSCRIPT_AREA: Rect = Rect {
    x: 0,
    y: 0,
    width: 80,
    height: 20,
};

const FOCUS_KEPT: &str = "the composer still holds the navigation keys";

const FOCUS_TAKEN: &str = "the transcript holds the navigation keys";

/// The area a zone occupies once the app has actually drawn it.
fn rendered_zone(app: &mut App, zone: SelectionZone) -> Rect {
    let _ = rendered(app);
    app.zones.find(zone).expect("zone was not drawn").area
}

/// A transcript long enough to scroll, drawn once so it has a viewport.
fn fill_transcript(app: &mut App) {
    for i in 0..TRANSCRIPT_LINES {
        app.active_chat()
            .push(DisplayMessage::new(DisplayRole::User, format!("line {i}")));
    }
    let backend = ratatui::backend::TestBackend::new(TRANSCRIPT_AREA.width, TRANSCRIPT_AREA.height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            app.active_chat().view(frame, TRANSCRIPT_AREA, false, false);
        })
        .unwrap();
}

fn main_chat_app() -> App {
    test_app()
}

fn read_only_task_app() -> App {
    let mut app = app_with_subagent();
    app.focus_task(TASK_ID).unwrap();
    app
}

/// A steerable task owns a second input box, the one path a transcript key
/// could still be swallowed by.
fn steerable_task_app() -> (App, caudra_agent::SteeringQueueReceiver) {
    let mut app = streaming_app();
    let (_steer_tx, steer_rx) = held_task(&mut app);
    app.focus_task(TASK_ID).unwrap();
    assert!(app.active_subagent_has_composer());
    (app, steer_rx)
}

const AUTH_REQUEST: &str = "auth-request";

fn pending_answer(app: &mut App) -> PendingAnswer {
    let broker = app.answers.get_or_insert_with(Default::default);
    broker.register(
        &caudra_agent::EventSender::new(flume::unbounded().0, app.run_id),
        |request_id| AgentEvent::AuthRequired { request_id },
    )
}

fn bind_answer(app: &mut App, answer: &PendingAnswer) {
    app.question_form
        .redeliver(answer.request_id().to_owned(), QuestionDelivery::Blocking);
}

const QUESTION_TEXT: &str = "Which one?";

const QUESTION_HEADER: &str = "Pick";

const QUESTION_OPTION: &str = "First";

const QUESTION_ANSWER: &str = "typed answer";

const EXPECT_RUN_LEFT_ALONE: &str = "only a cancel may stop the run that asked";

pub(crate) fn open_question(app: &mut App) {
    app.question_form.open(
        vec![caudra_agent::types::AskedQuestion {
            question: QUESTION_TEXT.into(),
            header: QUESTION_HEADER.into(),
            options: vec![caudra_agent::types::QuestionOption {
                label: QUESTION_OPTION.into(),
                description: String::new(),
            }],
            multiple: false,
            ..Default::default()
        }],
        None,
    );
}

const ELICITING_SERVER: &str = "tracker";

const ELICITING_MESSAGE: &str = "Sign in to continue";

const LOOKALIKE_ADDRESS: &str = "https://xn--pple-43d.com/login";

fn mcp_source(url: Option<&str>) -> QuestionSource {
    QuestionSource::Mcp {
        server: ELICITING_SERVER.into(),
        kind: None,
        message: ELICITING_MESSAGE.into(),
        url: url.map(str::to_owned),
    }
}

/// A server's form with a number to type, left empty and submitted so its
/// problem shows under the box.
fn open_server_form(app: &mut App) {
    let count = AskedQuestion {
        question: QUESTION_TEXT.into(),
        header: QUESTION_HEADER.into(),
        answer: AnswerKind::Number {
            integer: true,
            minimum: None,
            maximum: None,
        },
        ..Default::default()
    };
    app.question_form.open(vec![count], Some(mcp_source(None)));
    app.update(Msg::Key(key(KeyCode::Enter)));
}

/// A server asking for an address to be opened that only looks familiar.
fn open_server_address(app: &mut App) {
    app.question_form
        .open(Vec::new(), Some(mcp_source(Some(LOOKALIKE_ADDRESS))));
}

/// A full transcript with the question form waiting under it.
fn question_app() -> App {
    let mut app = test_app();
    for i in 0..TRANSCRIPT_LINES {
        app.active_chat()
            .push(DisplayMessage::new(DisplayRole::User, format!("line {i}")));
    }
    open_question(&mut app);
    app
}

const QUESTION_NOTE_TEXT: &str = "the staging box is down this week";

/// The main agent's run waiting on its question, with a note written for it
/// and the note box closed again.
fn noted_question_app() -> (App, PendingAnswer) {
    let mut app = question_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    let answers = pending_answer(&mut app);
    let _ = rendered(&mut app);
    app.update(Msg::Key(kb::QUESTION_NOTE.to_key_event()));
    app.update(Msg::Paste(QUESTION_NOTE_TEXT.into()));
    app.update(Msg::Key(key(KeyCode::Esc)));
    bind_answer(&mut app, &answers);
    (app, answers)
}

fn server_question(url: Option<&str>) -> AgentEvent {
    AgentEvent::Question(Box::new(QuestionEvent {
        questions: Vec::new(),
        source: Some(mcp_source(url)),
        ..QuestionEvent::default()
    }))
}

/// The main agent's run, waiting on a server's request for consent.
fn server_request_app() -> (App, PendingAnswer) {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    let answers = pending_answer(&mut app);
    app.update(agent_msg(server_question(Some(LOOKALIKE_ADDRESS))));
    assert!(app.question_form.is_open());
    bind_answer(&mut app, &answers);
    (app, answers)
}

const IMAGE_DATA: &str = "aW1hZ2U=";

const MCP_PROMPT_QUALIFIED_NAME: &str = "review/diff";

const MCP_PROMPT_DESCRIPTION: &str = "Review a diff";

const SENT_MSG: &str = "the submission must send one message to the agent";

fn publish_history(app: &mut App, items: Vec<HistoryItem>) {
    app.shared_history = Some(Arc::new(ArcSwap::from_pointee(HistorySnapshot::new(items))));
}

fn main_chat_sources(app: &mut App) -> Vec<Option<DisplaySource>> {
    let chat = app.main_chat();
    (0..chat.message_count())
        .filter_map(|index| chat.message_at(index))
        .map(|message| message.source)
        .collect()
}

pub(crate) fn sent_input(actions: &[Action]) -> &AgentInput {
    let [Action::SendMessage(input)] = actions else {
        panic!("{SENT_MSG}");
    };
    input
}

/// Nothing wakes the loop when a background thread drops an answer into a
/// shared slot, so `tick` has to go and look. The tick that first sees it is
/// also the only one allowed to claim a frame: `tick` runs on every turn of the
/// loop, so a poller that keeps saying yes never lets it sleep again.
#[track_caller]
fn assert_owes_one_frame(app: &mut App, arrival: impl FnOnce()) {
    assert_eq!(app.tick(), Dirty::NO, "{QUIET}");
    arrival();
    assert_eq!(app.tick(), Dirty::YES, "{OWED}");
    assert_eq!(app.tick(), Dirty::NO, "{QUIET}");
}

fn open_changelog(app: &mut App, args: &str) {
    app.execute_command(
        ParsedCommand {
            name: CHANGELOG_COMMAND.into(),
            args: args.into(),
        },
        0,
    );
}

pub(crate) fn rendered(app: &mut App) -> String {
    rendered_wide(app, 80)
}

fn rendered_wide(app: &mut App, width: u16) -> String {
    let backend = ratatui::backend::TestBackend::new(width, 24);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|frame| app.view(frame)).unwrap();
    buffer_text(terminal.backend().buffer())
}

const UPDATE_VERSION: &str = "99.9.9";

const UPDATE_HEADLINE: &str = "Update available: v99.9.9";

const DISMISS_UPDATE_COMMAND: &str = "/update dismiss";

const BANNER_MISSING: &str = "an available release must be on screen";

const BANNER_RETURNED: &str = "a dismissed release must stay hidden for the rest of the process";

const UPDATE_NOT_ASKED: &str = "the banner's text must ask whether to update";

fn preview_release() -> Available {
    Available {
        version: UPDATE_VERSION.into(),
        channel: UpdateChannel::Preview,
    }
}

/// Shares one notice into `app`, the way the event loop hands the process's
/// notice to every session it spawns.
fn share_notice(app: &mut App) -> Arc<UpdateNotice> {
    let notice = Arc::new(UpdateNotice::default());
    app.update_notice = Arc::clone(&notice);
    notice
}

pub(crate) fn announced(setup: fn() -> App) -> (App, Arc<UpdateNotice>) {
    let mut app = setup();
    let notice = share_notice(&mut app);
    notice.publish(preview_release());
    let _ = app.tick();
    (app, notice)
}

fn message_action_position(app: &mut App) -> (u16, u16) {
    let _ = rendered(app);
    let area = app.msg_area();
    (area.y..area.bottom())
        .flat_map(|row| (area.x..area.right()).map(move |column| (column, row)))
        .find(|&(column, row)| {
            app.chats[app.active_chat]
                .message_action_at(row, column)
                .is_some()
        })
        .expect("message action handle was not rendered")
}

fn click_queue_action(app: &mut App, action: QueueAction) {
    let _ = rendered(app);
    let hit = app
        .queue_hits
        .iter()
        .find(|hit| {
            matches!(
                hit.target,
                QueueHitTarget::Item {
                    action: hit_action,
                    ..
                } if hit_action == action
            )
        })
        .copied()
        .expect("queue action was not rendered");
    let column = hit.area.x + hit.area.width.saturating_sub(1) / 2;
    let row = hit.area.y;
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        column,
        row,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        column,
        row,
    ));
}

fn queue_select_hit(app: &mut App) -> QueueHit {
    let _ = rendered(app);
    app.queue_hits
        .iter()
        .find(|hit| {
            matches!(
                hit.target,
                QueueHitTarget::Item {
                    action: QueueAction::Select,
                    ..
                }
            )
        })
        .copied()
        .expect(QUEUE_ROW_MISSING)
}

fn open_queue_menu(app: &mut App) {
    click_queue_action(app, QueueAction::Menu);
    assert!(app.queue_actions.is_open(), "{QUEUE_MENU_MISSING}");
}

/// Walks the menu to `kind` rather than assuming a row, so a menu that offers
/// fewer entries for a less capable item still drives the same action.
fn pick_queue_action(app: &mut App, kind: QueueActionKind) -> Vec<Action> {
    let index = app
        .queue_actions
        .kinds()
        .iter()
        .position(|offered| *offered == kind)
        .expect(QUEUE_MENU_ENTRY_MISSING);
    for _ in 0..index {
        app.update(Msg::Key(key(KeyCode::Down)));
    }
    app.update(Msg::Key(key(KeyCode::Enter)))
}

fn queue_menu_action(app: &mut App, kind: QueueActionKind) -> Vec<Action> {
    open_queue_menu(app);
    pick_queue_action(app, kind)
}

fn admission_hit(
    app: &mut App,
    admission: caudra_agent::PromptAdmission,
) -> crate::components::input::AdmissionHit {
    let _ = rendered(app);
    app.admission_hits
        .iter()
        .find(|hit| hit.admission == admission)
        .copied()
        .expect("admission control was not rendered")
}

const HINT_MISSING: &str = "the composer drew no chord hint";

fn click_at(app: &mut App, hit: Rect) -> Vec<Action> {
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        hit.x,
        hit.y,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        hit.x,
        hit.y,
    ))
}

/// A listed task that no longer works, so the tasks hint keeps the row: while
/// one works a prompt would queue and the admission controls take it instead.
pub(crate) fn app_with_finished_subagent() -> App {
    let mut app = app_with_subagent();
    finish_subagent_task(&mut app, false);
    app
}

pub(crate) fn app_with_todos() -> App {
    let mut app = test_app();
    app.todo_panel.set_items(vec![TodoItem {
        content: "write the test".into(),
        status: TodoStatus::Pending,
        priority: TodoPriority::default(),
    }]);
    app
}

fn sticky_todo(content: &str, status: TodoStatus) -> Vec<TodoItem> {
    vec![TodoItem {
        content: content.into(),
        status,
        priority: TodoPriority::default(),
    }]
}

fn publish_sticky_todos(app: &mut App, task: Option<(&str, &str)>, items: Vec<TodoItem>) {
    let id = format!(
        "{}-todos-{}",
        task.map_or(MAIN_TASK_ID, |(id, _)| id),
        app.chats.iter().map(Chat::message_count).sum::<usize>()
    );
    for event in [
        tool_start(&id, TODOWRITE_TOOL_NAME),
        todo_done(&id, ToolOutput::TodoList(items), false),
    ] {
        app.update(match task {
            Some((id, name)) => subagent_msg(event, id, Some(name)),
            None => agent_msg(event),
        });
    }
}

fn todo_done(id: &str, output: ToolOutput, is_error: bool) -> AgentEvent {
    AgentEvent::ToolDone(Box::new(ToolDoneEvent {
        id: id.into(),
        tool: TODOWRITE_TOOL_NAME.into(),
        output,
        is_error,
        annotation: None,
        written_path: None,
        written_paths: Vec::new(),
        remote_written_paths: false,
        output_ref: None,
        output_limits: None,
        model_suffix: None,
        model_output: None,
        model_output_from_ref: false,
        documents: Vec::new(),
        accounting: ToolAccounting::default(),
    }))
}

fn sticky_todo_app() -> App {
    let mut app = streaming_app();
    for (task, text, status) in [
        (None, TODO_MAIN_TEXT, TodoStatus::Completed),
        (
            Some((TODO_FIRST_ID, TODO_FIRST_NAME)),
            TODO_FIRST_TEXT,
            TodoStatus::Pending,
        ),
        (
            Some((TODO_SECOND_ID, TODO_SECOND_NAME)),
            TODO_SECOND_TEXT,
            TodoStatus::InProgress,
        ),
    ] {
        publish_sticky_todos(&mut app, task, sticky_todo(text, status));
    }
    app
}

pub(crate) fn status_hit(
    app: &mut App,
    target: StatusBarHitTarget,
) -> crate::components::status_bar::StatusBarHit {
    let _ = rendered(app);
    app.status_hits
        .iter()
        .find(|hit| hit.target == target)
        .copied()
        .expect("status control was not rendered")
}

/// The bar spells the chip `[thinking: xhigh]` or just `[xhigh]` depending on
/// how many columns it has, so tests read the control's own glyphs instead of
/// asserting on one of the two spellings.
fn thinking_chip(app: &mut App) -> String {
    let hit = status_hit(app, StatusBarHitTarget::Thinking);
    let backend = ratatui::backend::TestBackend::new(80, 24);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|frame| app.view(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    (hit.area.x..hit.area.right())
        .filter_map(|column| buffer.cell((column, hit.area.y)))
        .map(ratatui::buffer::Cell::symbol)
        .collect()
}

pub(crate) fn click_status(app: &mut App, target: StatusBarHitTarget) -> Vec<Action> {
    let hit = status_hit(app, target);
    app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        hit.area.x,
        hit.area.y,
    ));
    app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        hit.area.x,
        hit.area.y,
    ))
}

fn bypassing_app() -> App {
    let app = test_app();
    app.permissions.set_session_mode(Some(PermissionMode::Yolo));
    app
}

/// A session bound to a sandbox, `connected` saying whether this runtime's own
/// authenticated connection is up. Both halves are the ones the sandbox manager
/// reads, so the footer cannot call a session attached on weaker evidence.
fn sandboxed_app(connected: bool) -> App {
    let mut app = test_app();
    let workspace = remote_workspace_session();
    let binding = StoredWorkspaceBinding::new_with_cursor(
        workspace.binding().clone(),
        workspace.cursor().clone(),
        None,
    )
    .unwrap()
    .with_sandbox_record(SandboxId::generate())
    .unwrap();
    app.state.session = Arc::new(AppSession::new_with_workspace("test", ".", binding));
    app.workspace_session = Some(workspace);
    app.sandbox_live.readiness = Some(Arc::new(move || connected));
    app
}

fn footer_sandbox(app: &App) -> Option<&str> {
    attached_sandbox_instance(&app.state.session, &app.sandbox_live)
}

/// A task whose subagent resolved a level and a fast flag of its own, neither
/// of which the session is running under.
fn task_app_at_level() -> App {
    let mut app = streaming_app();
    let mut info = subagent_info(TASK_ID, RESEARCH_NAME);
    info.thinking = Some(TASK_THINKING.into());
    info.fast = true;
    app.update(subagent_msg_with_info(
        AgentEvent::TextDelta { text: "x".into() },
        info,
    ));
    app
}

/// A focused task whose own turn has been billed, so the spend figure it owns
/// is drawn and can be clicked.
fn priced_subagent_app() -> App {
    let mut app = app_with_subagent();
    app.chats[1].cost = SUB_COST;
    app.focus_task(TASK_ID).unwrap();
    app
}

fn retry_info() -> RetryInfo {
    RetryInfo {
        attempt: RETRY_ATTEMPT,
        message: RETRY_MESSAGE.into(),
        deadline: Instant::now() + RETRY_DELAY,
    }
}

fn make_pending_copy(app: &mut App) {
    set_zone(app, SelectionZone::Messages, Rect::new(0, 0, 80, 20));
    app.update(mouse_event(MouseEventKind::Down(MouseButton::Left), 5, 5));
    app.update(mouse_event(MouseEventKind::Drag(MouseButton::Left), 10, 10));
    app.update(mouse_event(MouseEventKind::Up(MouseButton::Left), 10, 10));
}

const DRAG_ROW: u16 = 5;

const DRAG_COL: u16 = 5;

const SCROLL_LINES: i32 = 3;

const TASK_GUIDANCE: &str = "also check the cookies";

const TASK_REPLACEMENT: &str = "stop and list the routes";

fn running_task_chat() -> (
    App,
    caudra_agent::SteeringQueue,
    caudra_agent::SteeringQueueReceiver,
) {
    focused_task_composer()
}

fn armed_turn(receiver: &caudra_agent::SteeringQueueReceiver) -> caudra_agent::CancelToken {
    let (trigger, turn) = caudra_agent::CancelToken::new();
    receiver.arm(trigger);
    turn
}

fn task_queue_rows(app: &App) -> Vec<(String, Option<caudra_agent::PromptAdmission>)> {
    app.active_queue_entries()
        .into_iter()
        .map(|entry| (entry.text.into_owned(), entry.admission))
        .collect()
}

fn goal_announced(condition: Option<&str>) -> Msg {
    let goal = condition.map(|condition| SessionGoal {
        number: 1,
        condition: condition.into(),
    });
    agent_msg_with_run_id(SessionStateChange::Goal { goal }.into(), HOST_EVENT_RUN_ID)
}

/// The wakes the session's runtime publishes: held for `reason`, or let go.
fn wakes_published(reason: Option<&str>) -> Msg {
    let mut wakes = WakeSuppression::default();
    if let Some(reason) = reason {
        wakes.suppress(reason);
    }
    agent_msg_with_run_id(SessionStateChange::Wakes(wakes).into(), HOST_EVENT_RUN_ID)
}

fn kickoff_notices(app: &App) -> usize {
    let chat = &app.chats[0];
    (0..chat.message_count())
        .filter(|index| chat.message_at(*index).unwrap().text == queue::GOAL_KICKOFF_NOTICE)
        .count()
}

const AGENT_GUIDANCE: &str = "cover the session cookies too";

const REGISTRY_HELD: &str = "the tab's registry must hold the task";

/// Queues guidance the way `task_control guide` does.
fn agent_guides(app: &mut App, interrupt: bool) -> caudra_agent::QueueItemId {
    let mut input = app.continuation_input();
    input.message = AGENT_GUIDANCE.into();
    app.task_guidance
        .as_ref()
        .and_then(|registry| registry.guide_as_agent(TASK_ID, input, interrupt))
        .expect(REGISTRY_HELD)
        .id
}

fn drain_writer(app: App, writer: Arc<SessionWriter>) {
    drop(app);
    Arc::try_unwrap(writer)
        .ok()
        .expect("app must hold the only other writer reference")
        .shutdown(WRITER_DRAIN_TIMEOUT);
}

fn stored_peer_controls() -> StoredPeerControls {
    StoredPeerControls {
        inbound: Some(StoredInboundPolicy::Hold),
        handle: Some(PEER_HANDLE.into()),
        topics: vec![PEER_TOPIC.into()],
        broadcasts: true,
        groups: vec![PEER_GROUP.into()],
    }
}

fn conversation_permission_record() -> caudra_agent::permissions::PermissionRuleRecord {
    use caudra_agent::permissions::{
        PermissionArgumentConstraint, PermissionExecutorKind, PermissionLifetime,
        PermissionResourceAccess, PermissionResourceConstraint, PermissionResourceKind,
        PermissionResourceSelector, PermissionRuleRecord, PermissionSubject,
        StructuredPermissionEffect, StructuredPermissionRule,
    };
    PermissionRuleRecord::conversation(StructuredPermissionRule {
        subject: PermissionSubject::Native {
            owner: "workcell".into(),
            contract: "shell.execution.v1".into(),
        },
        executor: PermissionExecutorKind::Native,
        resources: vec![PermissionResourceConstraint {
            kind: PermissionResourceKind::Command,
            selector: PermissionResourceSelector::CommandPattern {
                pattern: CONVERSATION_PERMISSION_PATTERN.into(),
            },
            access: Some(PermissionResourceAccess::Execute),
            protected: Some(false),
            attributes: Default::default(),
        }],
        arguments: PermissionArgumentConstraint::Unconstrained,
        lifetime: PermissionLifetime::Conversation,
        effect: StructuredPermissionEffect::Allow,
        family: None,
    })
    .unwrap()
}

/// A tab the way the event loop spawns a fresh one: durable, but owed no row
/// until it holds something.
fn pending_app() -> (TempDir, StateDir, Arc<SessionWriter>, App) {
    let (tmp, dir, writer, mut app) = tempdir_app();
    app.conversation_permissions = ConversationPermissions::Pending;
    (tmp, dir, writer, app)
}

fn saved_sessions(app: &App, dir: &StateDir) -> usize {
    AppSession::list(&app.state.session.cwd, dir).unwrap().len()
}

pub(crate) fn remote_workspace_session() -> caudra_workspace::WorkspaceSession {
    let authority = caudra_workspace::AuthorityIdentity::new(
        caudra_workspace::SourceTrustAnchor::new("test-source").unwrap(),
        "authority",
        "workspace",
        "generation",
        "namespace",
    )
    .unwrap();
    let binding = caudra_workspace::SessionWorkspaceBinding::new(
        caudra_workspace::SessionBindingId::new("tab").unwrap(),
        authority.clone(),
        caudra_workspace::AuthenticatedPrincipalId::new(authority.clone(), "principal").unwrap(),
        caudra_workspace::ProjectIdentity::new(
            authority.clone(),
            caudra_workspace::ProjectKey::new("project").unwrap(),
        ),
    )
    .unwrap();
    let cursor = caudra_workspace::WorkspaceCursor::new(
        &binding,
        caudra_workspace::ResourceScope::root(caudra_workspace::ResourceId::new("root").unwrap()),
        1,
        caudra_workspace::CwdHandle::new("remote-cwd").unwrap(),
    );
    let handle = caudra_workspace::WorkspaceHandle::new(
        authority,
        caudra_workspace::WorkspaceCapabilities::default(),
        caudra_workspace::WorkspaceServices::default(),
    )
    .unwrap();
    caudra_workspace::WorkspaceSession::new(handle, binding, cursor).unwrap()
}

pub(crate) struct EmptyRemoteAssets;

#[async_trait::async_trait]
impl WorkspaceAssetService for EmptyRemoteAssets {
    async fn discover(
        &self,
        _: &SessionWorkspaceBinding,
        _: &WorkspaceCursor,
    ) -> Result<ProjectAssetManifest, WorkspaceError> {
        Ok(ProjectAssetManifest {
            version: OperationId::new("project-assets.v1").unwrap(),
            revision: CollectionRevision::new("empty").unwrap(),
            assets: Vec::new(),
            unreadable: Vec::new(),
        })
    }

    async fn read(
        &self,
        _: &SessionWorkspaceBinding,
        _: &WorkspaceCursor,
        _: &ProjectAsset,
        _: u32,
    ) -> Result<ProjectAssetContent, WorkspaceError> {
        Err(WorkspaceError::Unavailable)
    }
}

fn build_rewind_app() -> App {
    let mut app = test_app();

    app.state
        .session_mut()
        .replace_messages(crate::history_items(&[
            Message::user("first prompt".into()),
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Text {
                        text: "response 1".into(),
                    },
                    ContentBlock::tool_use("tool-1", "bash", serde_json::json!({})),
                ],
                ..Default::default()
            },
            Message::user("second prompt".into()),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: "response 2".into(),
                }],
                ..Default::default()
            },
            Message::user("third prompt".into()),
        ]));
    app.state
        .session_mut()
        .insert_tool_output("tool-1".into(), ToolOutput::Plain("output".into()));
    app
}

fn rewind_to_second_turn() -> RewindEntry {
    RewindEntry {
        turn_index: 3,
        prompt_preview: "2: second".into(),
    }
}

fn assistant_message(text: &str) -> Message {
    Message {
        role: Role::Assistant,
        content: vec![ContentBlock::Text { text: text.into() }],
        ..Default::default()
    }
}

/// A route that never answers, for side requests a test settles by hand.
pub(crate) struct PendingProvider;

impl caudra_providers::provider::Provider for PendingProvider {
    fn stream_message<'a>(
        &'a self,
        _: &'a caudra_providers::Model,
        _: &'a [Message],
        _: &'a str,
        _: &'a serde_json::Value,
        _: &'a flume::Sender<caudra_providers::ProviderEvent>,
        _: caudra_providers::RequestOptions,
        _: Option<&'a caudra_providers::CacheKey>,
    ) -> caudra_providers::provider::BoxFuture<
        'a,
        Result<caudra_providers::StreamResponse, caudra_providers::AgentError>,
    > {
        Box::pin(std::future::pending())
    }

    fn list_models(
        &self,
    ) -> caudra_providers::provider::BoxFuture<
        '_,
        Result<Vec<caudra_providers::ModelInfo>, caudra_providers::AgentError>,
    > {
        Box::pin(async { Ok(Vec::new()) })
    }
}

const FORK_COMMAND: &str = "/fork";

const FORK_FIRST_PROMPT: &str = "first prompt";

const FORK_FIRST_REPLY: &str = "first reply";

const FORK_CALL_ID: &str = "call-1";

fn fork_reply(text: &str) -> Message {
    Message {
        role: Role::Assistant,
        content: vec![ContentBlock::Text { text: text.into() }],
        ..Default::default()
    }
}

fn fork_call() -> Message {
    Message {
        role: Role::Assistant,
        content: vec![ContentBlock::tool_use(
            FORK_CALL_ID,
            "read",
            serde_json::json!({}),
        )],
        ..Default::default()
    }
}

fn ending_on_reply() -> Vec<Message> {
    vec![
        Message::user(FORK_FIRST_PROMPT.into()),
        fork_reply(FORK_FIRST_REPLY),
    ]
}

fn forked_by_command(app: &mut App) -> ForkedSession {
    let actions = app.execute_command(cmd(FORK_COMMAND), 0);
    let mut actions = finish_fork_request(app, actions);
    assert_eq!(actions.len(), 1, "{:?}", app.status_bar.flash_text());
    let Action::ForkSession(forked) = actions.remove(0) else {
        panic!("/fork must fork");
    };
    *forked
}

fn finish_fork_request(app: &mut App, actions: Vec<Action>) -> Vec<Action> {
    let [Action::RequestFork(item_id)] = actions.as_slice() else {
        panic!("expected fork request");
    };
    match app.control_fork(item_id.map(Into::into), None) {
        Ok(forked) => vec![Action::ForkSession(Box::new(forked))],
        Err(error) => {
            app.flash(error.to_string());
            Vec::new()
        }
    }
}

fn open_relocation_picker(app: &mut App) {
    app.open_session_relocation(Vec::new(), false, None, 0);
}

fn retry_event() -> AgentEvent {
    AgentEvent::Retry {
        attempt: RETRY_ATTEMPT,
        message: RETRY_MESSAGE.into(),
        delay_ms: RETRY_DELAY_MS,
    }
}

fn app_with_retrying_subagent() -> App {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.update(subagent_msg(retry_event(), TASK_ID, Some(RESEARCH_NAME)));
    app
}

fn app_with_subagent_tx(id: &str) -> (App, PendingAnswer, PendingAnswer) {
    let mut app = app_with_subagent_id(id);
    app.status = Status::Streaming;
    app.run_id = 1;
    let sub_rx = pending_answer(&mut app);
    let main_rx = pending_answer(&mut app);
    (app, sub_rx, main_rx)
}

fn app_awaiting_permission_config_trust() -> App {
    let mut app = test_app();
    let project = PathBuf::from(&app.state.session.cwd);
    let rule = PermissionRule {
        tool: ToolKey::native("bash"),
        scope: Some(PROJECT_PERMISSION_TEST_SCOPE.into()),
        effect: Effect::Allow,
    };
    app.permissions = Arc::new(PermissionManager::new_persistent_in(
        PermissionsConfig {
            project_allow_rules: vec![rule.clone()],
            review_candidates: vec![PermissionReviewCandidate {
                source: PermissionSource::Project,
                kind: PermissionReviewKind::Rule,
                tool: Some(rule.tool),
                scope: rule.scope,
            }],
            ..Default::default()
        },
        project,
        Arc::default(),
        app.storage.clone(),
    ));
    assert!(app.permissions.needs_project_permission_config_trust());
    app
}

fn awaiting_mcp_picker() -> McpPicker {
    McpPicker::new(
        McpSnapshotReader::from_snapshot(McpSnapshot {
            infos: vec![McpServerInfo {
                name: "project-srv".into(),
                transport_kind: "stdio",
                tool_count: 0,
                prompt_count: 0,
                status: McpServerStatus::AwaitingTrust,
                config_path: PathBuf::from("/project/.caudra/config.toml"),
                url: None,
                oauth: None,
                resolved_addresses: Vec::new(),
                review: McpReviewSummary {
                    command: Some(vec!["project-server".into()]),
                    url: None,
                    config_source: McpConfigSource::Project,
                    environment_names: vec!["PROJECT_TOKEN".into()],
                    header_names: vec![],
                },
                kind: None,
                discovery: None,
            }],
            prompts: vec![],
            resources: Vec::new(),
            pids: vec![],
            generation: 0,
        }),
        McpConfigErrors::new(PathBuf::new()),
    )
}

pub(super) fn pattern_suggestion_candidate(project: &Path) -> PatternCandidate {
    PatternCandidate {
        definition: PatternDefinition {
            version: PATTERN_SCHEMA_VERSION,
            name: PATTERN_TEST_COMMAND.into(),
            context: PatternContext {
                tool_identity: "workcell/shell".into(),
                executable_identity: PATTERN_TEST_COMMAND.into(),
                effective_workdir: project.to_string_lossy().into_owned(),
                path_binding: project.to_string_lossy().into_owned(),
                analysis_version: PATTERN_TEST_ANALYSIS.into(),
            },
            argv: vec![PatternToken::Exact {
                value: PATTERN_TEST_COMMAND.into(),
                role: ArgumentRole::Executable,
            }],
            slots: Vec::new(),
            combinations: SlotCombinations::Independent,
        },
        evidence: CandidateEvidence {
            support: SupportCount {
                observations: 2,
                independent_sessions: 2,
            },
            provenance: ObservationProvenance::Imported,
            sources: [PATTERN_TEST_SOURCE.into()].into(),
            outcomes: [(InvocationOutcome::Unknown, 2)].into(),
            first_seen_ms: 1,
            last_seen_ms: 1,
            distributions: Default::default(),
            tuples: Vec::new(),
        },
    }
}

fn pattern_suggestion_reply(project: &Path) -> Arc<PatternDiscoveryOutcome> {
    Arc::new(PatternDiscoveryOutcome::Ready(
        test_pattern_discovery_report(vec![pattern_suggestion_candidate(project)]),
    ))
}

fn btw_ledgered(dir: &StateDir) -> Option<UsageSlice> {
    UsageLedger::open(dir)
        .unwrap()
        .lifetime()
        .unwrap()
        .by_purpose
        .into_iter()
        .find(|slice| slice.label == LedgerPurpose::Btw.storage_name())
}

/// What one side request carried.
pub(crate) struct BtwRequest {
    pub(crate) system: String,
    pub(crate) tools: serde_json::Value,
    pub(crate) messages: Vec<Message>,
}

/// The test's end of a [`GatedProvider`]: the responses it gives, in order,
/// and the requests it was sent.
pub(crate) struct BtwScript {
    pub(crate) responses: flume::Sender<StreamResponse>,
    pub(crate) requests: flume::Receiver<BtwRequest>,
}

/// Answers each request with the next response the test sends, streaming
/// its text as the answer arrives.
struct GatedProvider {
    responses: flume::Receiver<StreamResponse>,
    requests: flume::Sender<BtwRequest>,
}

impl Provider for GatedProvider {
    fn stream_message<'a>(
        &'a self,
        _: &'a caudra_providers::Model,
        messages: &'a [Message],
        system: &'a str,
        tools: &'a serde_json::Value,
        event_tx: &'a flume::Sender<ProviderEvent>,
        _: RequestOptions,
        _: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async move {
            self.requests
                .send(BtwRequest {
                    system: system.to_owned(),
                    tools: tools.clone(),
                    messages: messages.to_vec(),
                })
                .map_err(|_| AgentError::Channel)?;
            let response = self
                .responses
                .recv_async()
                .await
                .map_err(|_| AgentError::Channel)?;
            for block in &response.message.content {
                if let ContentBlock::Text { text } = block {
                    event_tx.send(ProviderEvent::TextDelta { text: text.clone() })?;
                }
            }
            Ok(response)
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<caudra_providers::ModelInfo>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// Holds every request open, and hands the test a receiver that disconnects
/// once the request is dropped.
struct HeldProvider(flume::Sender<flume::Receiver<()>>);

impl Provider for HeldProvider {
    fn stream_message<'a>(
        &'a self,
        _: &'a caudra_providers::Model,
        _: &'a [Message],
        _: &'a str,
        _: &'a serde_json::Value,
        _: &'a flume::Sender<ProviderEvent>,
        _: RequestOptions,
        _: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async move {
            let (_alive, held) = flume::bounded::<()>(0);
            self.0.send(held).map_err(|_| AgentError::Channel)?;
            std::future::pending().await
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<caudra_providers::ModelInfo>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

pub(crate) fn gated_provider() -> (Arc<dyn Provider>, BtwScript) {
    let (responses, gate) = flume::unbounded();
    let (sent, requests) = flume::unbounded();
    let provider = GatedProvider {
        responses: gate,
        requests: sent,
    };
    (
        Arc::new(provider),
        BtwScript {
            responses,
            requests,
        },
    )
}

/// A side answer saying `text`, which spends [`QUESTION_BTW_INPUT_TOKENS`].
pub(crate) fn btw_reply(text: &str) -> StreamResponse {
    StreamResponse {
        message: assistant_message(text),
        usage: TokenUsage {
            input: QUESTION_BTW_INPUT_TOKENS,
            ..Default::default()
        },
        stop_reason: Some(StopReason::EndTurn),
        ..Default::default()
    }
}

fn btw_file_read() -> StreamResponse {
    StreamResponse {
        message: Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                BTW_CALL,
                FILE_READ_TOOL_NAME,
                serde_json::json!({}),
            )],
            ..Default::default()
        },
        stop_reason: Some(StopReason::ToolUse),
        ..Default::default()
    }
}

/// The tools the main request declares, which a side question sends as is.
fn btw_tools() -> serde_json::Value {
    serde_json::json!([{
        "name": FILE_READ_TOOL_NAME,
        "description": MOCK_TOOL_OUTPUT,
        "input_schema": {"type": "object", "properties": {}},
    }])
}

/// Stands in for `file_read`: one read of the path it holds that answers
/// [`MOCK_TOOL_OUTPUT`].
struct BtwRead(&'static str);

impl Tool for BtwRead {
    fn name(&self) -> &str {
        FILE_READ_TOOL_NAME
    }

    fn description(&self, _: &DescriptionContext) -> Cow<'_, str> {
        MOCK_TOOL_OUTPUT.into()
    }

    fn schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }

    fn parse(&self, _: &serde_json::Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        Ok(Box::new(BtwRead(self.0)))
    }
}

impl ToolInvocation for BtwRead {
    fn start_header(&self, _root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(MOCK_TOOL_OUTPUT.into()))
    }

    fn permission_scopes<'a>(
        &'a self,
        _ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Option<PermissionScopes>> {
        Box::pin(std::future::ready(Some(PermissionScopes::single(
            self.0.into(),
        ))))
    }

    fn execute<'a>(self: Box<Self>, _: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async { ToolExecResult::from(Ok(ToolOutput::Plain(MOCK_TOOL_OUTPUT.into()))) })
    }
}

/// A session's tool context for side questions, whose `file_read` answers
/// [`MOCK_TOOL_OUTPUT`].
pub(crate) fn btw_host() -> Arc<WorkflowHostContext> {
    btw_host_over(stub_ctx(&AgentMode::Build), BTW_READ_SCOPE)
}

/// A session's tool context whose `file_read` of `scope` asks `permissions`
/// first, as a read outside the project does.
fn btw_asking_host(permissions: Arc<PermissionManager>) -> Arc<WorkflowHostContext> {
    let (events, _) = flume::unbounded();
    let ctx = stub_ctx_asking(&AgentMode::Build, permissions, &EventSender::new(events, 0));
    btw_host_over(ctx, BTW_OUTSIDE_SCOPE)
}

fn btw_host_over(ctx: ToolContext, scope: &'static str) -> Arc<WorkflowHostContext> {
    ctx.registry
        .register_audited(
            Arc::new(BtwRead(scope)),
            NamedMock::source(),
            ToolEffect::ReadOnly,
        )
        .unwrap();
    let provider = Arc::clone(&ctx.provider);
    let model = Arc::clone(&ctx.model);
    Arc::new(WorkflowHostContext::from_tool_context(
        &ctx,
        Arc::new(move || (Arc::clone(&provider), Arc::clone(&model))),
        Arc::new(|| AgentMode::Build),
        Arc::new(CancelMap::new()),
    ))
}

fn btw_app_over(provider: Arc<dyn Provider>) -> App {
    let mut app = test_app();
    ready_for_btw(&mut app, provider);
    app
}

/// Gives `app` a conversation a side question answers over with `provider`.
fn ready_for_btw(app: &mut App, provider: Arc<dyn Provider>) {
    app.shared_history = Some(Arc::new(ArcSwap::from_pointee(HistorySnapshot::new(
        crate::history_items(&[
            Message::user("pick a database".into()),
            assistant_message("sqlite"),
        ]),
    ))));
    app.btw_prompt = Some(Arc::new(ArcSwap::from_pointee(crate::agent::BtwPrompt {
        provider,
        model: test_model(),
        system: BTW_SYSTEM.into(),
        tools: btw_tools(),
        opts: RequestOptions::default(),
        profile: None,
        plan: None,
        revision: 0,
    })));
    let host = btw_host();
    app.task_host = Some(Arc::clone(&host));
    install_asides(app, host);
}

/// A session a side question can be asked in, whose provider never answers.
pub(crate) fn btw_ready_app() -> App {
    btw_app_over(Arc::new(PendingProvider))
}

fn btw_scripted_app() -> (App, BtwScript) {
    let (provider, script) = gated_provider();
    (btw_app_over(provider), script)
}

/// Gives `app` the prompt and tools `ready` asks side questions with, and a runtime of its own
/// that answers them over `app`'s conversation, as the tab's runtime would.
fn btw_ready_like(app: &mut App, ready: App) {
    app.btw_prompt = ready.btw_prompt;
    let host = ready.task_host.unwrap();
    app.task_host = Some(Arc::clone(&host));
    install_asides(app, host);
}

/// Makes the `file_read` a side question calls ask `app`'s permissions first, in the runtime
/// that calls it.
fn asking_btw_host(app: &mut App) {
    let host = btw_asking_host(Arc::clone(&app.permissions));
    app.task_host = Some(Arc::clone(&host));
    install_asides(app, host);
}

fn controlled_aside(app: &mut App, task_id: Option<String>, prompt: AsidePrompt) -> AsideAdmission {
    aside_asked_by(app, task_id, prompt, None)
}

fn aside_asked_by(
    app: &mut App,
    task_id: Option<String>,
    prompt: AsidePrompt,
    controller: Option<Controller>,
) -> AsideAdmission {
    let (reply, response) = ControlReply::channel();
    ask_tab_runtime(
        app,
        AsideRequest::Start {
            task_id,
            prompt,
            controller,
            reply,
        },
    );
    response.try_recv().unwrap().unwrap()
}

/// Sends `request` to the tab's runtime as a client of the session does, then hands the app
/// what the runtime published, as the event loop would.
fn ask_tab_runtime(app: &mut App, request: AsideRequest) {
    let runtime = app.session_runtime.clone().unwrap();
    runtime
        .request(SessionCommand::Aside(request).into())
        .unwrap();
    app.deliver_btw_harness();
}

/// What a client attached to the session's stream reads off it, where the runtime publishes
/// side questions.
fn attach_aside_client(app: &App) -> flume::Receiver<Envelope> {
    app.btw.harness.as_ref().unwrap().attach()
}

fn published_asides(received: &flume::Receiver<Envelope>) -> Vec<AsideEvent> {
    received
        .try_iter()
        .filter_map(|envelope| match envelope.event {
            AgentEvent::Aside(event) => Some(*event),
            _ => None,
        })
        .collect()
}

fn remote_controller() -> Controller {
    Controller {
        id: ControllerId::generate(),
        label: REMOTE_ASKER.into(),
    }
}

fn stop_controlled_aside(app: &mut App, run_id: u64) -> bool {
    let (reply, response) = ControlReply::channel();
    ask_tab_runtime(app, AsideRequest::Stop { run_id, reply });
    response.try_recv().unwrap().unwrap()
}

fn started_by(published: &[AsideEvent]) -> Vec<Option<String>> {
    published
        .iter()
        .filter(|event| matches!(event.change, AsideChange::Started { .. }))
        .map(|event| event.controller.as_ref().map(|asker| asker.label.clone()))
        .collect()
}

/// The questions the `/btw` window shows, oldest first.
fn btw_questions(app: &App) -> Vec<String> {
    app.btw.window().map_or_else(Vec::new, |window| {
        let chat = window.chat();
        (0..chat.message_count())
            .filter_map(|i| chat.message_at(i))
            .filter(|m| m.role == DisplayRole::User)
            .map(|m| m.text.clone())
            .collect()
    })
}

fn btw_input(app: &App) -> String {
    app.btw
        .window()
        .map(SideTranscript::input_text)
        .unwrap_or_default()
}

fn notice_texts(app: &mut App) -> Vec<String> {
    let chat = app.main_chat();
    (0..chat.message_count())
        .filter_map(|i| chat.message_at(i))
        .filter(|m| m.role == DisplayRole::Notice)
        .map(|m| m.text.clone())
        .collect()
}

const ASK_DRAFT: &str = "half a question";

fn press_ask_btw(app: &mut App) {
    assert!(app.update(Msg::Key(kb::ASK_BTW.to_key_event())).is_empty());
}

fn ask_draft_typed() -> App {
    let mut app = btw_ready_app();
    press_ask_btw(&mut app);
    app.update(Msg::Paste(ASK_DRAFT.into()));
    app
}

const CATCHUP_FOCUS: &str = "the migration";

const TASK_BTW_REQUEST: &str = "audit the migration";

const TASK_BTW_MODEL: &str = "openai/gpt-5.4";

const TASK_BTW_SYSTEM: &str = "task system";

/// Where a task's conversation is when `/btw` asks about it.
#[derive(Clone, Copy, Debug)]
enum TaskSource {
    /// The task is open, and its transcript is listed as it commits.
    Live,
    /// The task finished, and the store kept its transcript.
    Finished,
    Missing,
}

fn task_transcript() -> Vec<Message> {
    vec![Message::user(TASK_BTW_REQUEST.into())]
}

/// Readies `app` for a `/btw` over [`TASK_ID`]: its conversation where
/// `source` puts it, and its own prefix when `prefixed`. The returned guard
/// keeps a live transcript listed.
fn task_btw_source(
    app: &mut App,
    source: TaskSource,
    prefixed: bool,
) -> Option<caudra_agent::context::LiveHistory> {
    let provider: Arc<dyn Provider> = Arc::new(PendingProvider);
    task_btw_source_over(app, source, prefixed.then_some(provider))
}

/// [`task_btw_source`], whose prefix, if any, sends to `provider`.
fn task_btw_source_over(
    app: &mut App,
    source: TaskSource,
    provider: Option<Arc<dyn Provider>>,
) -> Option<caudra_agent::context::LiveHistory> {
    let store = ContextStore::new();
    let publisher = store.publisher(ContextKey::task(TASK_ID));
    app.context_store = Some(store);
    if let Some(provider) = provider {
        publisher.publish_prefix(RequestPrefix {
            provider,
            model: caudra_providers::Model::from_spec(TASK_BTW_MODEL).unwrap(),
            system: TASK_BTW_SYSTEM.into(),
            tools: serde_json::json!([]),
            opts: RequestOptions::default(),
            cache_key: Some(CacheKey::task(None, TASK_ID)),
            plan: None,
        });
    }
    let live = match source {
        TaskSource::Live => Some(publisher.track_history(Arc::new(ArcSwap::from_pointee(
            HistorySnapshot::new(crate::history_items(&task_transcript())),
        )))),
        TaskSource::Finished => {
            app.subagent_history = Some(SubagentHistoryStore::seeded(HashMap::from([(
                TASK_ID.to_owned(),
                Arc::new(task_transcript()),
            )])));
            None
        }
        TaskSource::Missing => None,
    };
    reinstall_asides(app);
    live
}

/// A task chat focused over a main session `/btw` could already ask about.
fn focused_task_btw_app() -> (App, caudra_agent::SteeringQueueReceiver) {
    let (mut app, _steer_tx, steer_rx) = focused_task_composer();
    let mut ready = btw_ready_app();
    app.shared_history = ready.shared_history.take();
    btw_ready_like(&mut app, ready);
    (app, steer_rx)
}

const BTW_CUSTOM_NAME: &str = "audit";

const BTW_CUSTOM_TEXT: &str = "check the retry path";

const BTW_SESSION_COMMAND: &str = "/model";

const BTW_LONG_PASTE: &str = "fn first() {}\nfn second() {}\nfn third() {}";

const BTW_REACHED_MAIN: &str = "what /btw was given must stay out of the main composer";

fn type_into_btw(app: &mut App, line: &str) {
    for c in line.chars() {
        app.update(Msg::Key(key(KeyCode::Char(c))));
    }
}

const BTW_QUESTION: &str = "why sqlite?";

const REMOTE_ASKER: &str = "ACP 7";

const BTW_ANSWER: &str = "it ships in the binary";

const BTW_FOLLOW_UP: &str = "and postgres?";

const BTW_SYSTEM: &str = "system";

const BTW_CALL: &str = "btw-read";

const BTW_READ_SCOPE: &str = "/tmp/btw.rs";

const BTW_RUN_DEADLINE: Duration = Duration::from_secs(30);

const BTW_NOT_SENT: &str = "the side question never reached the provider";

const BTW_RUN_KEPT: &str = "closing /btw must leave its answer running";

/// A btw whose first answer has landed, with the follow-up typed but not yet
/// sent.
fn btw_awaiting_follow_up() -> (App, BtwScript) {
    let (mut app, script) = btw_scripted_app();
    app.start_btw(BTW_QUESTION.into());
    script.responses.send(btw_reply(BTW_ANSWER)).unwrap();
    app.await_btw_run();
    assert_eq!(app.btw.thread().unwrap().exchange_count(), 1);
    for c in BTW_FOLLOW_UP.chars() {
        app.update(Msg::Key(key(KeyCode::Char(c))));
    }
    (app, script)
}

const BTW_OUTSIDE_SCOPE: &str = "/etc/btw.rs";

const BTW_APPROVAL_NOT_ASKED: &str = "the read must wait on the prompt";

/// A `/btw` whose run waits on the approval of its `file_read`, and the
/// request the prompt shows for it.
fn btw_awaiting_approval() -> (App, BtwScript, String) {
    let (mut app, script) = btw_scripted_app();
    asking_btw_host(&mut app);
    app.start_btw(BTW_QUESTION.into());
    script.responses.send(btw_file_read()).unwrap();
    app.await_btw_approval();
    let request_id = app
        .permission_prompt
        .request_id()
        .expect(BTW_APPROVAL_NOT_ASKED)
        .to_owned();
    (app, script, request_id)
}

fn question_btw_over(mut app: App) -> (App, PendingAnswer) {
    app.status = Status::Streaming;
    app.run_id = 1;
    app.input_box.set_input(QUESTION_BTW_MAIN_DRAFT.into());
    let answers = pending_answer(&mut app);
    open_question(&mut app);
    bind_answer(&mut app, &answers);
    app.update(Msg::Key(key(KeyCode::Down)));
    app.update(Msg::Key(key(KeyCode::Enter)));
    app.update(Msg::Paste(QUESTION_ANSWER.into()));
    assert!(app.question_form.text_input_active());
    (app, answers)
}

fn question_btw_app() -> (App, PendingAnswer) {
    question_btw_over(btw_ready_app())
}

fn rendered_question(app: &mut App) -> String {
    let (_, bottom, ..) = app.layout_geometry(TEST_AREA);
    let mut terminal = Terminal::new(TestBackend::new(TEST_AREA.width, TEST_AREA.height)).unwrap();
    terminal
        .draw(|frame| app.question_form.view(frame, bottom))
        .unwrap();
    buffer_text(terminal.backend().buffer())
}

fn question_btw_streaming(app: &mut App) {
    app.open_question_btw();
    app.continue_btw(BTW_QUESTION.into(), AsideQuestion::text(BTW_QUESTION), None);
    assert!(app.btw.is_clarifying());
    assert!(app.btw.is_running());
}

const SWEEP_NOT_COPIED: &str = "letting go of a sweep must copy it under the selection label";

const APP_SWEPT_MODAL: &str =
    "the screen-cell sweep must not run over a surface that sweeps itself";

/// The first cell `text` is drawn at on a fresh frame of the whole app.
fn drawn_cell(app: &mut App, text: &str) -> (u16, u16) {
    let mut terminal = Terminal::new(TestBackend::new(TEST_AREA.width, TEST_AREA.height)).unwrap();
    terminal.draw(|frame| app.view(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    buffer
        .area
        .positions()
        .find(|position| {
            text.chars().enumerate().all(|(offset, ch)| {
                let x = position.x + offset as u16;
                x < buffer.area.right() && buffer[(x, position.y)].symbol() == ch.to_string()
            })
        })
        .map(|position| (position.x, position.y))
        .unwrap_or_else(|| panic!("{text:?} was not drawn"))
}

/// Presses at `from`, drags to `to` and lets go there, checking after each
/// event that the app's own sweep stayed out of it.
fn sweep_app(app: &mut App, from: (u16, u16), to: (u16, u16)) {
    for (kind, (column, row)) in [
        (MouseEventKind::Down(MouseButton::Left), from),
        (MouseEventKind::Drag(MouseButton::Left), to),
        (MouseEventKind::Up(MouseButton::Left), to),
    ] {
        assert!(app.update(mouse_event(kind, column, row)).is_empty());
        assert!(app.selection_state.is_none(), "{APP_SWEPT_MODAL}");
    }
}

fn assert_selection_copied(app: &App) {
    let flash = app.status_bar.flash_text().expect(SWEEP_NOT_COPIED);
    assert!(
        flash == COPIED_SELECTION || flash.starts_with(super::COPY_FAILED),
        "{SWEEP_NOT_COPIED}: {flash:?}"
    );
}

const EXTRACT_TURNS: usize = 2;

const EXTRACT_ANSWERS: usize = 1;

const OUTSIDE_MODAL: (u16, u16) = (0, 0);

const MODAL_CENTRE: (u16, u16) = (80 / 2, 24 / 2);

const LEFT_STANDING: &str = "a press outside the modal should have dismissed it";

const DISMISSED: &str = "a press inside the modal should have left it standing";

const ARGS_COMMAND: &str = "btw";

fn open_help_modal(app: &mut App) {
    app.help_modal.toggle();
}

fn open_usage_modal(app: &mut App) {
    app.usage_modal.toggle();
}

fn open_context_modal(app: &mut App) {
    app.context_modal.open(false);
}

fn open_logs_modal(app: &mut App) {
    app.logs_modal.open();
}

fn open_docs_modal(app: &mut App) {
    app.execute_command(cmd(DOCS_COMMAND), 0);
}

fn open_changelog_modal(app: &mut App) {
    open_changelog(app, "all");
}

fn open_tools_modal(app: &mut App) {
    app.tools_modal.open();
}

fn open_decisions_modal(app: &mut App) {
    app.decisions_modal.open();
}

fn open_skills_modal(app: &mut App) {
    app.skills_modal.open();
}

fn open_storage_modal(app: &mut App) {
    app.storage_modal.open(false);
}

fn open_system_prompt_modal(app: &mut App) {
    app.execute_command(cmd("/system-prompt"), 0);
}

fn open_projection_modal(app: &mut App) {
    app.execute_command(cmd("/projection"), 0);
}

fn open_goal_panel(app: &mut App) {
    app.open_goal_panel(PanelTab::Status);
}

fn open_autopilot_log(app: &mut App) {
    app.open_autopilot_panel(PanelTab::Log);
}

fn open_model_picker(app: &mut App) {
    app.model_picker
        .open(&app.state.model, &app.model_policy, None);
}

fn open_command_modal(app: &mut App) {
    app.run_builtin(BuiltinAction::CommandPalette);
}

/// Reaches the argument prompt, the command modal's second stage.
fn open_argument_prompt(app: &mut App) {
    app.run_builtin(BuiltinAction::CommandPalette);
    app.route_text_paste(ARGS_COMMAND);
    app.update(Msg::Key(key(KeyCode::Enter)));
}

const FORM_STANDING: &str = "a docked form owns no outside and must survive any press";

fn streaming_app_with_history() -> App {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    let history = vec![
        Message::user("hello".into()),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: "world".into(),
            }],
            ..Default::default()
        },
    ];
    app.shared_history = Some(Arc::new(ArcSwap::from_pointee(
        caudra_agent::HistorySnapshot::new(crate::history_items(&history)),
    )));
    app
}

/// A workspace-bound app whose plan lives in the document store and is ready.
fn remote_plan_app() -> App {
    let mut app = test_app();
    let workspace = workbench_workspace();
    let store = Arc::new(LocalDocumentStore::remote(
        app.storage.clone(),
        workspace.binding(),
    ));
    let session = app.state.session.id.to_string();
    let reference = store.create_plan(store.project_key(), &session).unwrap();
    store
        .write(
            store.project_key(),
            Some(&session),
            &LocalDocumentRef::Plan(reference.clone()),
            HANDOFF_PLAN_CONTENT,
        )
        .unwrap();
    app.workspace_session = Some(workspace);
    app.local_documents = Some(store);
    app.state.mode = Mode::Plan;
    app.state.applied_mode = Mode::Plan;
    app.state.plan = PlanState::RemoteDrafting(reference);
    app.transition_plan(PlanTrigger::WriteDone);
    app
}

pub(crate) fn plan_app() -> App {
    let mut app = test_app();
    app.status = Status::Streaming;
    app.run_id = 1;
    app.state.mode = Mode::Plan;
    app.state.applied_mode = Mode::Plan;
    PlanFile::new(Path::new(&app.state.session.cwd).join(HANDOFF_PLAN_FILE))
        .unwrap()
        .write(HANDOFF_PLAN_CONTENT)
        .unwrap();
    app.state.plan = PlanState::Drafting(PathBuf::from(HANDOFF_PLAN_FILE));
    app.update(agent_msg(AgentEvent::ToolDone(Box::new(ToolDoneEvent {
        id: "t1".into(),
        tool: "write".into(),
        output: ToolOutput::Plain("wrote 42 bytes to test-plan.md".into()),
        is_error: false,
        annotation: None,
        written_path: Some("test-plan.md".into()),
        written_paths: Vec::new(),
        remote_written_paths: false,
        output_ref: None,
        output_limits: None,
        model_suffix: None,
        model_output: None,
        model_output_from_ref: false,
        documents: Vec::new(),
        accounting: ToolAccounting::default(),
    }))));
    app
}

/// A ready plan with the form up, and a /btw that can be asked over it.
pub(crate) fn btw_plan_app() -> App {
    let mut app = plan_app();
    btw_ready_like(&mut app, btw_ready_app());
    app
}

fn install_override(
    app: &mut App,
    key: KeyCode,
    modifiers: KeyModifiers,
) -> caudra_lua::test_support::RequestProbe {
    install_override_at(app, key, modifiers, false)
}

fn install_override_at(
    app: &mut App,
    key: KeyCode,
    modifiers: KeyModifiers,
    leader: bool,
) -> caudra_lua::test_support::RequestProbe {
    app.keymap_reader =
        caudra_lua::test_support::keymap_reader_with(vec![caudra_lua::KeymapEntry {
            key,
            modifiers,
            leader,
            desc: "plugin override".into(),
            plugin: Arc::from("test-plugin"),
            id: 1,
        }]);
    let (handle, probe) = caudra_lua::test_support::probed_event_handle();
    app.lua_event_handle = handle;
    probe
}

const OVERRIDE_DISPATCHED: &str = "override callback must be dispatched";

const OVERRIDE_NOT_DISPATCHED: &str = "override callback must not be dispatched";

/// The model the runtime would have installed, since the app only asks for one.
fn other_model() -> caudra_providers::Model {
    caudra_providers::Model {
        id: OTHER_MODEL_ID.into(),
        ..test_model()
    }
}

fn tab(app: &mut App) -> Vec<Action> {
    app.update(Msg::Key(key(KeyCode::Tab)))
}

fn asked_for(actions: &[Action]) -> Option<&str> {
    match actions {
        [Action::ChangeModel(spec)] => Some(spec),
        _ => None,
    }
}

fn dispatch_reported_key(app: &mut App, mut key: KeyEvent, kind: KeyEventKind) -> Vec<Action> {
    key.kind = kind;
    app.update(Msg::Key(key))
}

fn associated_key(key: KeyEvent, text: Option<&str>) -> Msg {
    Msg::KeyWithText {
        key,
        text: text.map(str::to_owned),
    }
}

fn rendered_visible_text(app: &mut App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(TEST_AREA.width, TEST_AREA.height)).unwrap();
    terminal.draw(|frame| app.view(frame)).unwrap();
    let mut text = String::new();
    for row in terminal
        .backend()
        .buffer()
        .content()
        .chunks(usize::from(TEST_AREA.width))
    {
        let mut column = 0;
        while column < row.len() {
            let symbol = row[column].symbol();
            text.push_str(symbol);
            column += symbol.width().max(1);
        }
        text.push('\n');
    }
    text
}

fn open_permission_test_editor(app: &mut App) {
    let id = app.input_box.buffer.insert_paste(PERMISSION_EDITOR_DRAFT);
    app.open_paste_editor(id);
}

fn open_permission_test_leader(app: &mut App) {
    app.which_key = crate::components::which_key::WhichKey::new(Duration::ZERO);
    app.which_key.arm();
}

fn open_repeat_test_session_picker(app: &mut App) {
    app.session_picker.open(
        vec![SessionRow {
            id: app.state.session.id,
            title: REPEAT_FIELD_TEXT.into(),
            updated_at: 0,
            activity: None,
            focused: true,
            checkout: None,
            arrangement: SessionArrangement::default(),
        }],
        0,
    );
}

fn workbench_repeat_editor() -> (TempDir, PathBuf, App) {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join(REPEAT_EDITOR_FILE);
    fs::write(&path, REPEAT_FIELD_TEXT).unwrap();
    let mut app = test_app();
    app.workbench.open_at(dir.path(), &path, None);
    rendered(&mut app);
    (dir, path, app)
}

const STAGED_CALL_ID: &str = "staged_call";

const STAGED_COMMAND: &str = "cargo test";

const APPROVAL_STAGED_MSG: &str =
    "the card whose call raised a request names the wait, in the chat that raised it";

/// Where `chat`'s card for `tool_id` says its call is.
fn card_stage(app: &App, chat: usize, tool_id: &str) -> Option<CallStage> {
    let chat = &app.chats[chat];
    (0..chat.message_count())
        .filter_map(|index| chat.message_at(index))
        .find(|msg| matches!(&msg.role, DisplayRole::Tool(tool) if tool.id == tool_id))
        .and_then(|msg| msg.tool_stage)
}

const TEST_AREA: Rect = Rect {
    x: 0,
    y: 0,
    width: 80,
    height: 40,
};

const SPLIT_EXTENT: u16 = 8;

fn open_split_window(app: &mut App, dir: caudra_lua::Split) {
    let buf = Arc::new(caudra_agent::SharedBuf::new());
    let config = caudra_lua::FloatConfig {
        width: caudra_lua::Dimension::Abs(SPLIT_EXTENT),
        height: caudra_lua::Dimension::Abs(SPLIT_EXTENT),
        border: caudra_lua::Border::None,
        split: dir,
        ..caudra_lua::FloatConfig::default()
    };
    let (event_tx, _event_rx) = flume::bounded::<caudra_lua::WinEvent>(8);
    let (_cmd_tx, cmd_rx) = flume::bounded::<caudra_lua::WinCommand>(8);
    app.float_mgr.open(buf, config, true, event_tx, cmd_rx);
}

fn app_with_active_subagent() -> App {
    let mut app = app_with_subagent();
    app.run_builtin(BuiltinAction::NextChat);
    assert_eq!(app.active_chat, 1);
    app
}

// -- Every frame checkpoints: one way in for a history, one trigger to save --

/// Long enough that a waiting change is still waiting when the assert runs, on
/// any machine, so none of these tests depend on the wall clock.
const SOFT_DELAY_HELD: Duration = Duration::from_secs(3600);

const TYPED_DRAFT: &str = "hi";

const NOTICE_AUTOMATION: &str = "watchdog";

fn tool_use_msg(id: &str) -> Message {
    Message {
        role: Role::Assistant,
        content: vec![ContentBlock::tool_use(id, "read", serde_json::json!({}))],
        ..Default::default()
    }
}

fn tool_result_msg(id: &str, text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: text.into(),
            is_error: false,
            output_ref: None,
        }],
        display_text: Some(String::new()),
        ..Default::default()
    }
}

fn attach_live_history(app: &mut App, messages: Vec<Message>) -> caudra_agent::History {
    let mirror: caudra_agent::SharedHistory = Arc::new(ArcSwap::from_pointee(
        caudra_agent::HistorySnapshot::default(),
    ));
    let history = caudra_agent::History::new(messages).with_mirror(Arc::clone(&mirror));
    app.shared_history = Some(mirror);
    history
}

/// Types [`TYPED_DRAFT`] one key per frame and hands back the stamp of the
/// write the first key caused. The soft delay never elapses, so every key after
/// the first is still waiting when the caller looks.
fn type_draft_leaving_last_key_waiting(app: &mut App) -> Sent {
    let mut keys = TYPED_DRAFT.chars();
    app.update(Msg::Key(key(KeyCode::Char(keys.next().unwrap()))));
    app.checkpoint();
    let first = app
        .last_sent
        .clone()
        .expect("the first keystroke puts the session on disk");

    for c in keys {
        app.update(Msg::Key(key(KeyCode::Char(c))));
        app.checkpoint_with(SOFT_DELAY_HELD);
    }
    first
}

fn change_directory(app: &mut App, cwd: &Path) {
    app.install_working_directory(cwd, PermissionsConfig::default());
}

/// The popup is fed by a walker thread, so a test settles it before asserting
/// on what it matched.
fn mention_popup_at(app: &mut App, cwd: &std::path::Path, query: &str) {
    change_directory(app, cwd);
    for character in query.chars() {
        app.update(Msg::Key(key(KeyCode::Char(character))));
    }
    app.mention_popup.settle();
}

/// Where `needle` was drawn, so a test can press the row the reader sees.
fn screen_hit(app: &mut App, needle: &str) -> (u16, u16) {
    let backend = ratatui::backend::TestBackend::new(TEST_AREA.width, TEST_AREA.height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|frame| app.view(frame)).unwrap();
    let buffer = terminal.backend().buffer().clone();
    (buffer.area.y..buffer.area.bottom())
        .find_map(|row| {
            let line: String = (buffer.area.x..buffer.area.right())
                .map(|column| buffer[(column, row)].symbol())
                .collect();
            line.find(needle).map(|column| (row, column as u16))
        })
        .expect(MENTION_ROW_MISSING)
}

/// A transcript holding one user message that mentions a real file, with the
/// screen position of the mention.
fn transcript_mention(app: &mut App) -> (TempDir, u16, u16) {
    let dir = TempDir::new().expect("a temporary directory");
    std::fs::write(dir.path().join(MENTIONED_FILE), "body\n").expect("a file");
    app.install_working_directory(dir.path(), PermissionsConfig::default());
    app.main_chat()
        .push_user_message(format!("look at @{MENTIONED_FILE} please"));
    let (row, column) = screen_hit(app, MENTIONED_FILE);
    (dir, row, column)
}

/// A one-commit log window. No repository is created: the index is the whole
/// source of truth, which is the property the `#` scanner rests on.
fn commit_index() -> CommitIndex {
    CommitIndex::loaded(vec![CommitSummary {
        id: COMMIT_ID.to_owned(),
        subject: COMMIT_SUBJECT.to_owned(),
        author: COMMIT_AUTHOR.to_owned(),
        committed_unix_seconds: COMMIT_UNIX_SECONDS,
    }])
}

/// Types `query` and then supplies the window the `#` asked for, which is what
/// the reload would have delivered. The read itself is dropped: these tests are
/// about the popup, and `repo::log` answers for itself elsewhere.
fn commit_popup_at(app: &mut App, query: &str) {
    for character in query.chars() {
        app.update(Msg::Key(key(KeyCode::Char(character))));
    }
    app.commit_reload = CommitReload::Idle;
    app.set_commit_index(commit_index());
    app.resync_dropdowns();
    app.commit_popup.settle();
}

const CHORD_LEAKED: &str = "the key after the leader must never reach the composer";

const LEADER_STAYS_ARMED: &str = "the panel must disarm as soon as the chord resolves";

fn click(app: &mut App, at: Rect) -> Vec<Action> {
    let mut actions = app.update(mouse_event(
        MouseEventKind::Down(MouseButton::Left),
        at.x,
        at.y,
    ));
    actions.extend(app.update(mouse_event(
        MouseEventKind::Up(MouseButton::Left),
        at.x,
        at.y,
    )));
    actions
}

const PAN_CHART: &str = "```mermaid\nflowchart LR\n  A[Ingest events] --> B[Normalise schema] --> C[Enrich metadata] --> D[Write store]\n```";

fn app_with_chart() -> App {
    let mut app = test_app();
    app.chats[0].push(DisplayMessage::new(
        DisplayRole::Assistant,
        PAN_CHART.into(),
    ));
    let _ = rendered(&mut app);
    app
}

/// `test_app` shares one state dir across the whole run, and the stash is a
/// single global file, so these tests need their own.
fn stash_app() -> (TempDir, App) {
    let (tmp, _dir, _writer, mut app) = tempdir_app();
    app.queue.set_shared(shared_queue::unclaimed_queue());
    (tmp, app)
}

fn stash_entries(app: &App) -> Vec<StashEntry> {
    PromptStash::open(&app.storage).unwrap().entries().to_vec()
}

/// Pastes a real PNG file and lands its load as `poll_image_paste` does once
/// the reading thread finishes, without polling for it.
fn paste_image(app: &mut App) -> TempDir {
    let dir = private_tempdir();
    let path = dir.path().join(PASTED_IMAGE_FILE);
    fs::write(&path, crate::inline_image::tests::png_bytes(4, 4)).unwrap();
    app.update(Msg::Paste(path.display().to_string()));
    let loading = app.image_paste_rx.pop().unwrap();
    let (sender, landed) = flume::bounded(1);
    sender.send(loading.recv().unwrap()).unwrap();
    app.image_paste_rx.push(landed);
    let _ = app.poll_image_paste();
    assert_eq!(app.input_box.pending_images().len(), 1);
    dir
}

fn all_references(images: &[StoredImage]) -> bool {
    !images.is_empty()
        && images
            .iter()
            .all(|image| matches!(image, StoredImage::Media { .. }))
}

const WORKBENCH_OPENS: &str = "the workbench chord must put the workbench on screen";

const OVERLAY_HIDDEN: &str = "an overlay opened over the workbench must be drawn over it";

fn open_workbench() -> App {
    let mut app = test_app();
    press_chord(&mut app, chord::WORKBENCH);
    app
}
