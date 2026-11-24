//! Multi-session supervisor: every session owns an `App` + `AgentHandles` and
//! keeps draining agent events while backgrounded; only the focused session
//! renders and receives input. `SpawnCtx` carries the shared resources needed
//! to spawn session runtimes at any point.
//!
//! Terminal input arrives on a channel (see [`InputReader`]), so the loop
//! waits on every event source at once and wakes the moment a plugin action,
//! agent event, or keypress arrives instead of sleeping in `event::poll`.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::iter;
use std::mem;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::task::Poll;
use std::thread;
use std::time::{Duration, Instant};

mod attach;
pub(crate) mod config_reload;
mod control;
mod fork_tab;
mod host_lua;
mod linked;
mod peers;
mod replies;
mod restore_hold;
mod root_mcp;
mod tab_saves;
mod vacate_hook;
mod watch;
mod worktree_removal;

pub use attach::{Access, AttachLister, ServerMover, SessionAddress, TabAttacher};
use attach::{
    Attached, Attachments, ForkedOnHost, ImplementedOnHost, Listed, Moved, RUNS_ELSEWHERE,
    runs_in_process,
};
pub use config_reload::SettingsReloader;
use config_reload::{ConfigChange, ConfigReload, PERMISSIONS_FAILED_CLOSED, PERMISSIONS_FILE};
use fork_tab::ForkLaunch;
use host_lua::{
    AdoptedFork, ForkAdoption, HostAsk, HostAsks, PlanAdoption, StartedPlan, TAB_CLOSED, TabLua,
};
pub use linked::{LinkCommand, LinkControl, LinkedTabs, TabHandoff};
use linked::{LinkedFork, TabLink, TabRequest};
use replies::{PendingReplies, TabReply, flash_refusal};
use restore_hold::{RestoreHoldRequest, RestoreHolds, TabRestoreGuard};
use root_mcp::{RootMcp, RootMcps};
use tab_saves::{CdSaves, Landing, TabSaves};
use vacate_hook::{TabVacateHook, VacateAsk, VacateAsks};
pub use watch::{CommissionDesk, DeskError, OwnerCommission};
use watch::{Placed, Steered};
use worktree_removal::{
    LocalRemoval, Progress as RemovalProgress, REMOVAL_UNDER_WAY, refuse_open_elsewhere, works_in,
};

use arc_swap::{ArcSwap, ArcSwapOption};
use caudra_acp::native::HostPlanHandoff;
use caudra_acp::{
    AcpRuntime, AcpRuntimeResolver, NativeAttachment, Open, STOP_WITHIN, SharedMcp, SharedMcpStart,
    TabAutomations, TabMcp, TabParams, TabWorkspace,
};
use caudra_agent::agent::change_recording::RecorderSlot;
use caudra_agent::automation::catalog::Frontend;
use caudra_agent::headless::{AdoptionPolicy, RemoteEnvironment, TabRuntime};
use caudra_agent::peers::{PeerHost, PeerPresence, ReleaseRequest};
use caudra_agent::session::anchor::HistoryAnchor;
use caudra_agent::session::changes::{ChangeStores, SessionChanges};
use caudra_agent::session::persist::{SaveAcknowledgment, SessionWriter};
use caudra_agent::session::work::PlanEntry;
use caudra_agent::session::{SessionEvent, SessionSnapshot, SessionStateChange};
use caudra_agent::tools::PathLocks;
use caudra_agent::tools::native::html_render;
use color_eyre::Result;
use color_eyre::eyre::{Context, Report, eyre};
use flume::{Sender, TryRecvError};
use peers::{MovingOut, PeerRegistration, Release, Vacating};

use crate::sandbox::{
    LiveOperation, NETWORK_RECOVERY, NetworkGate, SandboxAttachment, SandboxConnector,
    SandboxControl, SandboxReadiness,
};
use caudra_agent::autopilot::autopilot_caveats;
#[cfg(test)]
use caudra_agent::background::BackgroundTasks;
use caudra_agent::code::runner as code_runner;
use caudra_agent::command::CustomCommand;
use caudra_agent::config_watch::ConfigSource;
use caudra_agent::decisions::{DecisionFeature, Decisions};
use caudra_agent::native::QueueNotice;
use caudra_agent::permissions::PermissionManager;
use caudra_agent::prompt::profile::{
    BUILTIN_PROFILE_NAME, PromptProfileCatalog, SystemPromptProfile,
};
use caudra_agent::remote_project_context::{RemoteProjectContext, load_remote_project_context};
use caudra_agent::session::control::{
    BEING_REMOVED, ControlError, Controller, HostImplemented, PlanImplementation, QueueControl,
    QueueOutcome, QueuePrompt, QueueRequest, RunControl, SessionCommand as ControlRequest,
    Transition, TransitionReceipt, VacateHook, WorkspaceRebindTarget,
};
use caudra_agent::session::restore_guard::RestoreGuard;
use caudra_agent::session::scheduler::{AutomaticInput, DeliveryReport, SessionFacts, Verdict};
use caudra_agent::task_guidance::TaskGuidanceChange;
use caudra_agent::tools::ToolRegistry;
use caudra_agent::types::AutopilotEvent;
use caudra_agent::worktree::git::Git;
use caudra_agent::worktree::{
    Backend, CloseRequest, RemoveRequest, Request as WorktreeRequest, counterpart, label,
    plan_close,
};
use caudra_agent::{
    AgentConfig, AgentEvent, AgentMode, CancelToken, DoneReason, Envelope, McpCommand, McpHandle,
    McpSnapshotReader, SettingsChange,
};
use caudra_automation::request::ProfileArming;
use caudra_automation::snapshot::{AutomationEvent, SettleBlocker};
use caudra_config::decision_features_file::set_decision_feature_mode;
use caudra_config::models::ModelsConfig;
use caudra_config::providers::ProvidersConfig;
use caudra_config::sandbox::SandboxName;
use caudra_config::{
    AutomationsConfig, AutopilotConfig, Feature, FeatureFlags, FeatureMode, ModelPolicy,
    PermissionsConfig, SnapshotsConfig, UiConfig, fail_closed_permissions, try_load_permissions,
};
use caudra_docs::{DocsLibrary, ReleaseNotesSource};
use caudra_lua::{
    EventHandle, HintReader, KeymapReader, LuaCommandReader, ModelRequest, SessionRequest,
    TaskRequest, UiAction, UiReply,
};
use caudra_providers::Timeouts;
use caudra_providers::accounts::{Reroute, save_login};
use caudra_providers::manifest::ManifestRegistry;
use caudra_providers::openai_auth;
use caudra_providers::provider::{Provider, fetch_all_models, from_model, unconfigured};
use caudra_providers::{AgentError, Message, Model, UserFailure};
use caudra_storage::StateDir;
use caudra_storage::StorageError;
use caudra_storage::accounts::AccountName;
use caudra_storage::checkout;
use caudra_storage::history_search::HistoryRef;
use caudra_storage::id::{IdParseError, SessionId};
use caudra_storage::remote_operation_journal::RemoteOperationJournal;
use caudra_storage::sessions::change_stores::{registered_change_stores, store_summaries};
use caudra_storage::sessions::{
    SessionArrangement, SessionDatabase, SessionError, SessionLease, SessionLocation,
    SessionRelocation, StoredImage, StoredMode, TitleSource, normalize_title,
};
use caudra_storage::state::WorkspaceTabs;
use caudra_storage::workflow::WorkflowRunStatus;
use caudra_storage::workspace_binding::StoredWorkspaceBinding;
use caudra_storage::worktrees;
use caudra_workbench::WorkbenchAction;
use caudra_workcell::{ShellEnvironmentTarget, WebsearchControl, automation_http_client};
use caudra_workspace::{WorkspaceControlCommand, WorkspaceSession};
use crossterm::event::KeyEventKind;
use crossterm::event::{
    Event, KeyModifiers, MouseButton, MouseEvent as CtMouseEvent, MouseEventKind,
};
use futures_lite::future::{self, Boxed};
use jiff::Timestamp;
use ratatui::CompletedFrame;
use serde_json::json;
use tracing::{info, warn};

pub(crate) use crate::agent::SessionTransition;
use crate::agent::{AgentCommand, AgentHandles, ModelSlot, TransitionSource};
use crate::app::decisions::feature_saved;
use crate::app::permission_editor::{
    ConversationPermissions, GrantRow, attach_session_permissions,
};
use crate::app::prefs::{self, Prefs};
use crate::app::queue::refusal_text;
use crate::app::shell::{
    RemoteShellTarget, ShellEvent, spawn_remote_cd, spawn_remote_control, spawn_remote_shell,
    spawn_shell,
};
use crate::app::step::{Landed, RESERVATION_ABANDONED, Restore, Step};
use crate::app::tasks::{TaskStatus, diff_task_states};
use crate::app::{
    App, Msg, Notification, PreparedSessionReset, QueuedMessage, session_has_content, turn_response,
};
use crate::appearance::{self, AutoSwitch, Observation};
use crate::chat::plan_source;
use crate::color_compat;
use crate::components::input::Submission;
use crate::components::session_picker::{SessionActivity, SessionRow};
use crate::components::storage_modal::{StorageFetchState, StorageReport};
use crate::components::usage_modal::UsageFetchState;
use crate::components::worktree_picker::{WorktreeOverview, WorktreeView};
use crate::components::{
    Action, DisplayMessage, DisplayRole, ExitRequest, ForkDraft, ForkedSession, PlanHandoff,
    Status, SubscriptionProvider,
};
use crate::config_problems::ConfigProblems;
use crate::inline_image;
use crate::input::InputReader;
use crate::loading_screen::{LoadPhase, LoadProgress, LoadingScreen};
use crate::off_loop::{Releases, let_go_off_loop};
use crate::repaint::{Dirty, FrameLimiter, IDLE_POLL};
use crate::theme;
use crate::update::{UpdateFlow, UpdateNotice};
use crate::{
    AppSession, PatternSuggestionLoader, PermissionAuthorityFactory, SessionRelocationHandoff,
    SessionTab,
};
use crate::{load_app_session, open_app_session_with_cursor_reporting};

use crate::pane_signals::PaneSignals;
use crate::terminal::{self, PointerOutput};
use caudra_terminal_host::orca::HostRequest;
use caudra_terminal_host::reporter::ReporterHandle;
use caudra_terminal_host::resume::{resume_argv, resume_command_line};
use caudra_terminal_host::status::{self as pane, BlockKind, PaneMetadata, PaneState, PaneStatus};
use caudra_terminal_host::workspaces::{PaneSite, Workspaces};

/// Max events handled per frame so a flood cannot starve rendering.
const DRAIN_BUDGET: usize = 256;
const RESTORE_SAVE_LOST: &str = "The restored session's save never answered";
const WORK_NOT_RESTARTED: &str = "The session stays, but its work did not restart: ";
const NO_GLOBAL_CONFIG: &str = "No global config directory to save the decision feature in";
/// Messages from other sessions wait for the user to let them in.
const PEER_MESSAGES_BLOCKER: &str = "Peer messages await approval";
/// How much further one notch of an Alt-held wheel carries.
const FAST_SCROLL_FACTOR: u32 = 4;
/// One row of finger travel moves the content one row.
const TOUCH_SCROLL_LINES: u32 = 1;
/// Ends before a tab's close may give up on its stop, so a close a relocating exit joined in time
/// means a runtime that has stopped, and the tabs the exit hands on reopen beside none.
const AGENT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
const _: () = assert!(AGENT_SHUTDOWN_TIMEOUT.as_nanos() < STOP_WITHIN.as_nanos());
/// Other processes sharing the database can hold its lock for seconds, a
/// write waits up to five for it, and the writer runs its writes one after
/// another. A move that gave up sooner would fail under ordinary contention.
const RELOCATION_STORAGE_TIMEOUT: Duration = Duration::from_secs(30);
const WRITER_STILL_SHARED: &str = "storage writer still has active owners";
const DELETE_FOCUSED_ERR: &str = "cannot delete the focused session";
const DELETE_BUSY_ERR: &str = "wait for the session to become idle before deleting it";
const MODEL_POLICY_ERR: &str = "Model is not allowed by policy";
const INVALID_MODEL_ERR: &str = "Invalid model";
const PROVIDER_INIT_ERR: &str = "Failed to create provider";
const NOT_LIVE_ERR: &str = "session not live";
const CWD_BUSY_ERR: &str = "Wait for all sessions to become idle before changing directory";
const CWD_REVERT_ERR: &str = "Resolve pending reverts before changing directory";
const CD_SAVE_FAILED: &str = "cd: changed working directory but failed to persist every session";
const SANDBOX_SAVE_FAILED: &str = "Session save failed; workspace unchanged";
const WORKSPACE_UNSETTLED: &str = "Workspace unchanged, because saving a session keeps failing";
const NOTHING_TO_NAME_ERR: &str = "Nothing said yet, so there is nothing to name";
const NO_TITLE_ERR: &str = "The model returned nothing usable";
const NAMING_SESSION: &str = "Naming the session…";
const UNBOUND_FLASH: &str = "default";
const RELOCATION_LOCAL_ERR: &str = "Session relocation requires persistent local sessions";
const RELOCATION_WORKBENCH_ERR: &str =
    "Save workbench buffers and wait for workbench operations before moving sessions";
const SOURCE_REVERT_ERR: &str = "has reverted files in this directory, so no session can move out of it yet. Open that session, then unrevert or send a prompt there";
const RELOCATION_CHANGED_ERR: &str = "Session selection changed; reopen the relocation picker";
const RELOCATION_WORKFLOW_ERR: &str = "Stop active or paused workflows before moving sessions";
const RELOCATION_SHUTDOWN_ERR: &str = "Session relocation aborted before changing directories";
const RELOCATION_ADMISSION_ERR: &str =
    "Session relocation is in progress; retry after the workspace restarts";
const SANDBOX_WORK_BUSY: &str =
    "Wait for agents, queues, background tasks and shells before a sandbox action";
const WORKTREE_REPOSITORY_ERR: &str =
    "Worktrees need a git repository, and this session works outside one";
const SESSION_OPEN_ELSEWHERE: &str =
    "Another Caudra has that session open, so only its workspace was focused";
const NO_CHANGE_STORES: &str = "The file change record stores could not be opened";
const HIT_JUMP_STAYS: &str = "scroll to the match there, the search can't follow into that pane";
const AUTH_LOGIN_ARGS: [&str; 2] = ["auth", "login"];
const OAUTH_METHOD_ARGS: [&str; 2] = ["--method", "oauth"];
const AUTH_NAME_ARG: &str = "--name";
const AUTH_EXECUTABLE_ERR: &str = "could not locate the Caudra executable for login";
const AUTH_PROCESS_ERR: &str = "could not run the OAuth login process";
const AUTH_EXIT_ERR: &str = "OAuth login process failed";
const CREATE_PROVIDER_ERR: &str = "create provider";
const AUTH_STDERR_CHUNK: usize = 1024;
const AUTH_STDERR_TAIL_BYTES: usize = 8 * 1024;
/// Bounds the wait for the child's last stderr bytes, in case something it
/// started still holds the pipe open.
const AUTH_STDERR_DRAIN: Duration = Duration::from_secs(1);
const ERROR_HEADLINE: &str = "✖ ";
const ERROR_CAUSE_BRANCHES: [&str; 2] = ["├─ ", "└─ "];
const ERROR_CAUSE_SEPARATOR: &str = ": ";

/// Runs the CLI login in a child so its prompts and stdin readers end with it
/// instead of competing with the TUI for input.
fn oauth_login_command(
    provider: SubscriptionProvider,
    account: Option<&AccountName>,
) -> Result<Command> {
    let mut command = Command::new(env::current_exe().wrap_err(AUTH_EXECUTABLE_ERR)?);
    command
        .args(AUTH_LOGIN_ARGS)
        .arg(provider.slug())
        .args(OAUTH_METHOD_ARGS);
    if let Some(account) = account {
        command.arg(AUTH_NAME_ARG).arg(account.as_str());
    }
    command
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    Ok(command)
}

/// The TUI redraws over whatever the child printed, so a failure carries the
/// child's own error report rather than only its exit status.
fn run_oauth_login(mut command: Command) -> Result<()> {
    let mut child = command
        .stderr(Stdio::piped())
        .spawn()
        .wrap_err(AUTH_PROCESS_ERR)?;
    let (tail_tx, tail_rx) = mpsc::sync_channel(1);
    if let Some(stderr) = child.stderr.take() {
        thread::spawn(move || tail_tx.send(forward_stderr(stderr)));
    }
    let status = child.wait().wrap_err(AUTH_PROCESS_ERR)?;
    let tail = tail_rx.recv_timeout(AUTH_STDERR_DRAIN).unwrap_or_default();
    if status.success() {
        return Ok(());
    }
    let reason = failure_reason(&String::from_utf8_lossy(&tail)).unwrap_or(status.to_string());
    Err(eyre!("{AUTH_EXIT_ERR}: {reason}"))
}

/// Passes the child's stderr through to the terminal as it arrives and keeps
/// its tail.
fn forward_stderr(mut stderr: impl Read) -> Vec<u8> {
    let mut tail = Vec::new();
    let mut chunk = [0; AUTH_STDERR_CHUNK];
    let mut terminal = io::stderr();
    loop {
        match stderr.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                terminal.write_all(&chunk[..read]).ok();
                tail.extend_from_slice(&chunk[..read]);
                let excess = tail.len().saturating_sub(AUTH_STDERR_TAIL_BYTES);
                tail.drain(..excess);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    tail
}

/// The last error report the CLI's `print_error` wrote: a headline, then one
/// line per cause, joined into one line.
fn failure_reason(stderr: &str) -> Option<String> {
    let lines: Vec<&str> = stderr.lines().map(str::trim).collect();
    let start = lines
        .iter()
        .rposition(|line| line.starts_with(ERROR_HEADLINE))?;
    let headline = lines[start].strip_prefix(ERROR_HEADLINE)?;
    let causes = lines[start + 1..].iter().map_while(|line| {
        ERROR_CAUSE_BRANCHES
            .iter()
            .find_map(|branch| line.strip_prefix(branch))
    });
    Some(
        iter::once(headline)
            .chain(causes)
            .collect::<Vec<_>>()
            .join(ERROR_CAUSE_SEPARATOR),
    )
}

/// The prompt that opened a session, which is what its title is about.
fn opening_prompt<M: TitleSource>(messages: &[M]) -> Result<String, String> {
    messages
        .iter()
        .find_map(TitleSource::first_user_text)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| NOTHING_TO_NAME_ERR.to_owned())
}

/// Tabs carry their in-memory sessions so `/reload` reopens them without a
/// disk round-trip; `session_has_content` tells which ones were saved.
pub(crate) struct ShutdownReport {
    pub exit: ExitRequest,
    pub tabs: Vec<SessionTab>,
    pub focused: usize,
    /// Where the remote tabs' sessions run, which they let go of at shutdown.
    pub attached: Vec<SessionAddress>,
    /// This generation only: `/reload` builds a new loop, so a reloaded run
    /// reports the time since the reload rather than since launch.
    pub run_time: Duration,
    pub relocation: Option<Handoff>,
    pub sandbox: Option<SandboxAttachment>,
    pub sandbox_control: Option<SandboxControl>,
}

/// Hears the models each discovery listing finds.
pub type ModelsListed = Arc<dyn Fn(Vec<String>) + Send + Sync>;

/// Opens a tab's session on the process's embedded host.
pub type TabOpener =
    Arc<dyn Fn(Open, TabParams) -> Boxed<Result<NativeAttachment, String>> + Send + Sync>;

pub struct EventLoopParams {
    pub linked: Option<LinkedTabs>,
    pub opener: TabOpener,
    /// Opens remote tabs, `None` while this process links to no hub.
    pub attacher: Option<TabAttacher>,
    /// Lists what `/attach` may open, `None` while this process links to no hub.
    pub lister: Option<AttachLister>,
    /// Hands tabs' sessions to the server of this state directory, `None` while this process
    /// links to no hub.
    pub mover: Option<ServerMover>,
    /// Reaches the commissions of the hub this machine's server runs, as their owner.
    pub commission_desk: Option<Arc<dyn CommissionDesk>>,
    /// The sessions to attach remote tabs to once the loop starts.
    pub attach: Vec<SessionAddress>,
    /// The process's embedded host, which lists what this loop's discovery
    /// finds rather than running its own.
    pub models_listed: ModelsListed,
    pub peer_host: Option<Arc<PeerHost>>,
    pub model: Model,
    pub needs_login: bool,
    pub commands: Vec<CustomCommand>,
    pub no_commands: bool,
    pub sessions: Vec<SessionTab>,
    pub focused: usize,
    pub startup_warnings: Vec<String>,
    /// The launch joined the focused session to consumer groups, so it warns
    /// once registered if its inbound policy skips some of their work.
    pub joined_groups: bool,
    /// `--automation` entries, armed in the session focused at launch only.
    pub launch_automations: Vec<ProfileArming>,
    /// `--autopilot`, engaged in the session focused at launch only.
    pub launch_autopilot: bool,
    pub storage: StateDir,
    pub config: AgentConfig,
    pub settings_reloader: SettingsReloader,
    pub automations: AutomationsConfig,
    pub autopilot: AutopilotConfig,
    pub ui_config: UiConfig,
    pub snapshots: SnapshotsConfig,
    pub models: ModelsConfig,
    /// Opens the change records of a local session's directory.
    pub change_stores: ChangeStores,
    pub allow_workspace_recovery: bool,
    pub input_history_size: usize,
    pub max_log_files: u32,
    pub docs: DocsLibrary,
    pub release_notes: ReleaseNotesSource,
    pub permissions: Arc<PermissionManager>,
    pub pattern_suggestion_loader: Option<PatternSuggestionLoader>,
    pub permission_authority_factory: Option<PermissionAuthorityFactory>,
    pub sandbox_connector: Option<SandboxConnector>,
    pub transfer_connector: Option<crate::sandbox::transfer::TransferConnector>,
    pub initial_seed: Option<crate::sandbox::InitialSeed>,
    pub sandbox_readiness: Option<SandboxReadiness>,
    /// The sandbox the runtime was built on. Carried rather than looked up,
    /// because the selection that built the runtime already named it and the
    /// binding a session stores keeps only an opaque record id.
    pub sandbox_name: Option<SandboxName>,
    /// Where shell commands run, which decides what `/env` lists and edits.
    pub shell_environment: ShellEnvironmentTarget,
    pub timeouts: Timeouts,
    pub exit_on_done: bool,
    pub lua_command_reader: LuaCommandReader,
    pub keymap_reader: KeymapReader,
    pub hint_reader: HintReader,
    pub ui_action_rx: flume::Receiver<UiAction>,
    pub lua_event_handle: EventHandle,
    pub model_policy: Arc<ModelPolicy>,
    pub prompt_profiles: Arc<PromptProfileCatalog>,
    pub default_prompt_profile: Option<Arc<SystemPromptProfile>>,
    pub prompt_profile_override: Option<String>,
    /// What choosing to update from the banner does in this process.
    pub update_flow: UpdateFlow,
    /// Reports to the terminal host Caudra runs in, which outlives this
    /// loop.
    pub host_reporter: Option<ReporterHandle>,
    pub worktrees: Backend,
    /// The terminal host's tabs, which forks open in whatever `[worktrees]`
    /// says.
    pub host_workspaces: Option<Arc<dyn Workspaces>>,
    pub workspace_session: Option<caudra_workspace::WorkspaceSession>,
    /// The platform inside the remote Workcell a workspace session runs on.
    pub remote_platform: Option<String>,
    /// The local Workcell's web search, which `[websearch]` edits apply to. `None` when the
    /// web tools run on a remote Workcell, which keeps its own environment.
    pub websearch: Option<WebsearchControl>,
    pub remote_project_context:
        Option<Arc<caudra_agent::remote_project_context::RemoteProjectContext>>,
    pub local_documents: Option<Arc<caudra_storage::local_documents::LocalDocumentStore>>,
}

const NEEDS_INPUT_MARK: &str = "\u{25c6}";
const FINISHED_MARK: &str = "\u{2713}";
const SESSIONS_COMMAND: &str = "/sessions";

#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionStatus {
    Working,
    NeedsInput,
    Idle,
}

impl SessionStatus {
    fn activity(self) -> SessionActivity {
        match self {
            Self::Working => SessionActivity::Working,
            Self::NeedsInput => SessionActivity::NeedsInput,
            Self::Idle => SessionActivity::Idle,
        }
    }
}

enum PendingCompletion {
    WaitingForQueueDrain(Notification),
    Due(Notification),
}

#[derive(Default)]
struct RunNotificationState {
    response_candidate: Option<String>,
    pending_completion: Option<PendingCompletion>,
    outcome: Option<PaneState>,
    last_attention: Option<Notification>,
    /// The newest `notify()` text since the last reconcile.
    pending_notice: Option<Notification>,
}

impl RunNotificationState {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn on_queue_item_consumed(&mut self) {
        self.response_candidate = None;
        self.pending_completion = None;
        self.outcome = None;
    }

    fn on_turn_complete(&mut self, message: &Message) {
        self.response_candidate = turn_response(message);
    }

    fn on_done(&mut self, event: &AgentEvent) {
        let (notification, outcome) = match event {
            AgentEvent::Done { reason, .. } => (
                Notification::TurnComplete {
                    response: self.response_candidate.take(),
                },
                match reason {
                    DoneReason::EndTurn => Some(PaneState::Done),
                    DoneReason::Cancelled => None,
                    DoneReason::MaxTurns | DoneReason::MaxTokens | DoneReason::Refusal => {
                        Some(PaneState::Error)
                    }
                },
            ),
            AgentEvent::Error { .. } => {
                self.response_candidate = None;
                (Notification::error_completion(), Some(PaneState::Error))
            }
            _ => return,
        };
        self.outcome = outcome;
        self.pending_completion = Some(PendingCompletion::WaitingForQueueDrain(notification));
    }

    fn on_drain(&mut self) {
        self.pending_completion = match self.pending_completion.take() {
            Some(PendingCompletion::WaitingForQueueDrain(notification)) => {
                Some(PendingCompletion::Due(notification))
            }
            pending => pending,
        };
    }

    fn on_manual_exit(&mut self) {
        self.pending_completion = None;
        self.outcome = None;
    }

    fn pane_status(&self, status: PaneStatus, busy: bool) -> PaneStatus {
        if status.state.is_blocked() {
            status
        } else if status.state == PaneState::Working || busy {
            PaneStatus::new(PaneState::Working)
        } else {
            PaneStatus::new(self.outcome.unwrap_or(PaneState::Idle))
        }
    }

    /// Turn alerts belong to the status host, so only notices are raised and
    /// every completion is let go of.
    fn reconcile_notices(&mut self, terminal_focused: bool) -> Option<Notification> {
        let notice = self.pending_notice.take();
        self.reconcile(None, SessionStatus::Idle, true, true);
        (!terminal_focused).then_some(notice).flatten()
    }

    /// Only a firing's `notify()` reaches the terminal. An arming refusal carries error details,
    /// which notifications leave out.
    fn on_automation_event(&mut self, event: &AutomationEvent) {
        if let AutomationEvent::Notice {
            automation,
            fire_id: Some(_),
            text,
        } = event
        {
            self.pending_notice = Some(Notification::automation_notice(automation, text));
        }
    }

    /// True between `Done`/`Error` and the run's `QueueDrained`. An exit must
    /// not fire in that window: a queued follow-up may still start a new run.
    fn waiting_for_drain(&self) -> bool {
        matches!(
            self.pending_completion,
            Some(PendingCompletion::WaitingForQueueDrain(_))
        )
    }

    fn reconcile(
        &mut self,
        attention: Option<Notification>,
        status: SessionStatus,
        queue_empty: bool,
        terminal_focused: bool,
    ) -> Option<Notification> {
        let settled = attention.is_none() && status == SessionStatus::Idle && queue_empty;
        let prompt = (attention != self.last_attention)
            .then(|| attention.clone())
            .flatten();
        self.last_attention = attention;

        // A due completion is decided on its first reconcile: fire if the
        // session settled, otherwise drop it for good.
        let completion = match self.pending_completion.take() {
            Some(PendingCompletion::Due(notification)) => settled.then_some(notification),
            waiting => {
                self.pending_completion = waiting;
                None
            }
        };
        let notice = self.pending_notice.take();
        (!terminal_focused)
            .then(|| prompt.or(notice).or(completion))
            .flatten()
    }
}

impl SessionStatus {
    fn of(app: &App) -> Self {
        if app.needs_input() {
            Self::NeedsInput
        } else if app.status == Status::Streaming || app.waiting_for_background() {
            Self::Working
        } else {
            Self::Idle
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::NeedsInput => "needs_input",
            Self::Idle => "idle",
        }
    }
}

fn prepend_preamble(preamble: &mut Vec<Message>, mut leading: Vec<Message>) {
    leading.append(preamble);
    *preamble = leading;
}

fn is_current_top_level(current_run_id: u64, envelope: &Envelope) -> bool {
    envelope.run_id == current_run_id && envelope.subagent.is_none()
}

/// The `--automation` entries each launch tab arms: all of them in the tab that takes focus,
/// clamped the way the loop clamps it, and none elsewhere.
fn launch_armings(
    tabs: usize,
    focused: usize,
    mut automations: Vec<ProfileArming>,
) -> Vec<Vec<ProfileArming>> {
    let focused = focused.min(tabs.saturating_sub(1));
    (0..tabs)
        .map(|index| {
            if index == focused {
                std::mem::take(&mut automations)
            } else {
                Vec::new()
            }
        })
        .collect()
}

fn select_notification(
    selected: Option<Notification>,
    candidate: Option<Notification>,
) -> Option<Notification> {
    match (selected, candidate) {
        (Some(current), Some(candidate)) if candidate.is_urgent() && !current.is_urgent() => {
            Some(candidate)
        }
        (selected @ Some(_), _) => selected,
        (None, candidate) => candidate,
    }
}

#[cfg(not(windows))]
fn terminal_focus_event(event: &Event) -> Option<bool> {
    match event {
        Event::FocusGained => Some(true),
        Event::FocusLost => Some(false),
        _ => None,
    }
}

#[cfg(windows)]
fn terminal_focus_event(_event: &Event) -> Option<bool> {
    None
}

#[cfg(not(windows))]
fn terminal_input_proves_focus(event: &Event) -> bool {
    match event {
        Event::Key(key) | Event::KeyWithText { key, .. } => key.kind == KeyEventKind::Press,
        Event::Paste(_) | Event::Mouse(_) => true,
        _ => false,
    }
}

#[cfg(windows)]
fn terminal_input_proves_focus(_event: &Event) -> bool {
    false
}

fn parse_session_id(id: &str) -> Result<SessionId, String> {
    id.parse().map_err(|e: IdParseError| e.to_string())
}

struct SessionRuntime {
    link: TabLink,
    peer: Option<PeerRegistration>,
    /// What other processes of this user are told the session does.
    presence: Option<PeerPresence>,
    /// Boxed so opening a tab moves a pointer, not about 100 KiB: inline, the
    /// copies on the way here overflowed a 1 MiB (Windows) main thread.
    app: Box<App>,
    lease: Arc<SessionLease>,
    handles: AgentHandles,
    shell_tx: flume::Sender<ShellEvent>,
    shell_rx: flume::Receiver<ShellEvent>,
    last_status: SessionStatus,
    /// Keyed by task id, never by position: a session reset reuses positions,
    /// so a new task would inherit the old one's status.
    last_tasks: Vec<(Arc<str>, TaskStatus)>,
    notifications: RunNotificationState,
    restore_transitions: Vec<SessionTransition>,
    /// Alive while a restore the session's runtime runs holds its workspace's tabs.
    runtime_restore: Weak<()>,
    /// The save that lets go of [`Self::restore_transitions`] once it is stored.
    restore_saving: Option<SaveAcknowledgment>,
    /// The last selection handed over for adoption, so one that fails to
    /// apply is not asked for again every tick.
    requested_adoption: Option<(AgentMode, String)>,
    vacating: Option<Vacating>,
    moving_out: Option<MovingOut>,
    /// The MCP servers of the directory the tab works in.
    mcp: Arc<RootMcp>,
    /// Where the session runs, for a remote tab: another process runs it, and the tab holds a
    /// copy that closing lets go of.
    remote: Option<SessionAddress>,
    /// A remote tab whose link dropped asked once to open its session again, and asks again
    /// only when told to attach it.
    reattaching: bool,
}

impl SessionRuntime {
    /// Flags the tab while it falls behind its session's events, and reloads it once the
    /// session cut them at the tab's ceiling. A run that ended or started in the events the
    /// tab never read ends or starts here as though the tab had read it.
    fn follow_events(&mut self) -> Option<Vec<Action>> {
        self.app.lagging_events = self.handles.agent_rx.lagging();
        if !self.handles.agent_rx.resynced() {
            return None;
        }
        let read = self.handles.agent_rx.read();
        let snapshot = self.handles.resubscribe().clone();
        let missed_boundary = snapshot
            .run_boundary
            .as_ref()
            .filter(|boundary| boundary.sequence > read);
        warn!(
            session_id = %self.id(),
            read,
            sequence = snapshot.sequence,
            missed_boundary = missed_boundary.is_some(),
            "tab fell behind its session's events past the ceiling, reloading it"
        );
        let mut actions = missed_boundary
            .and_then(|boundary| self.handle_agent(Box::new(Envelope::clone(&boundary.envelope))))
            .unwrap_or_default();
        actions.extend(self.app.reload_after_cut(&snapshot));
        Some(actions)
    }

    /// Reloads the tab at a boundary another controller had its session open, by a rewind,
    /// revert or transition. The tab follows each boundary it opens itself as it opens it.
    fn follow_session_boundary(&mut self, snapshot: &SessionSnapshot) -> Option<Vec<Action>> {
        if snapshot.first_run_id <= self.app.agent_first_run_id {
            return None;
        }
        self.reset_run_notifications();
        let receipt = TransitionReceipt {
            boundary_run_id: snapshot.first_run_id,
            rewrite_generation: snapshot.history_revision,
        };
        self.handles.follow_boundary(&receipt, &mut self.app);
        Some(self.app.reload_after_cut(snapshot))
    }

    fn handle_agent(&mut self, mut envelope: Box<Envelope>) -> Option<Vec<Action>> {
        self.app.follow_runs(&mut envelope);
        let current = is_current_top_level(self.app.run_id, &envelope);
        if envelope.run_id >= self.app.agent_first_run_id
            && envelope.subagent.is_none()
            && envelope.task.is_none()
            && envelope.workflow.is_none()
        {
            self.app.produced_in(&envelope.event);
        }
        match &envelope.event {
            AgentEvent::QueueDrained => {
                if current {
                    self.notifications.on_drain();
                }
                return None;
            }
            AgentEvent::QueueItemConsumed { .. } | AgentEvent::QueueBatchConsumed { .. }
                if current =>
            {
                self.notifications.on_queue_item_consumed();
                if self.app.exit_on_done {
                    self.app.clear_exit_request();
                }
            }
            AgentEvent::TurnComplete(turn) if current => {
                self.notifications.on_turn_complete(&turn.message);
            }
            event if current => self.notifications.on_done(event),
            _ => {}
        }
        if let AgentEvent::SessionState(change) = &envelope.event
            && let SessionStateChange::Selection(selection) = &**change
        {
            self.adopt_selection(selection);
        }
        Some(self.app.update(Msg::Agent(envelope)))
    }

    fn id(&self) -> SessionId {
        self.app.state.session.id
    }

    fn stepping(&self) -> bool {
        self.app.stepping()
    }

    /// Whether the tab waits for the tabs its `/cd` moves, or for itself, to be held still.
    fn reserving(&self) -> bool {
        self.moving_out.is_some() || matches!(self.app.step, Some(Step::Reserving { .. }))
    }

    /// Whether a revert, unrevert or rewind of the session's waits to land.
    fn restore_pending(&self) -> bool {
        matches!(
            self.app.step,
            Some(
                Step::Restore { .. } | Step::RuntimeRestore { .. } | Step::RestoreReserving { .. }
            )
        )
    }

    /// Runs the agent of the fresh session the app reset to, under `lease`,
    /// letting go of the departing session's off the loop, since the
    /// retiring agent may have let go of its share already.
    fn start_new_session(&mut self, lease: Arc<SessionLease>, ctx: &SpawnCtx) {
        let departing = mem::replace(&mut self.lease, lease);
        self.start_open_session(ctx);
        self.let_go_once_reopened(departing, ctx);
    }

    /// Puts another session in this tab, in the order a session retires:
    /// `prepare` does everything that could refuse the next one, so a
    /// refusal leaves this session running, then its automations and
    /// workflows stop, then `commit` saves it through the shared writer and
    /// installs the next, whose own runtime the result opens. A session that
    /// stays after all starts them again at a boundary of its own.
    fn replace_session<Prepared, T>(
        &mut self,
        ctx: &SpawnCtx,
        prepare: impl FnOnce(&App) -> Result<Prepared, String>,
        commit: impl FnOnce(&mut App, Prepared) -> Result<T, String>,
    ) -> Result<T, String> {
        let prepared = prepare(&self.app)?;
        self.close_peer();
        self.handles.quiesce();
        self.take_published();
        commit(&mut self.app, prepared).inspect_err(|_| {
            let history = self.handles.history.load().messages.to_vec();
            let rewrite_generation = self.app.state.session.meta.rewrite_generation;
            if let Err(error) = self.restore(history, rewrite_generation, None, ctx) {
                warn!(%error, "the session that stays did not restart its work");
                self.app.main_chat().push(DisplayMessage::new(
                    DisplayRole::Error,
                    format!("{WORK_NOT_RESTARTED}{error}"),
                ));
            }
            self.install_peer();
        })
    }

    /// Hands the app what the session's runtime already published, so the
    /// session leaving the tab saves it in its own record rather than the
    /// next one hearing it. What those events ask of the tab is for a
    /// session on its way out, so it is dropped.
    fn take_published(&mut self) {
        while let Ok(envelope) = self.handles.agent_rx.try_recv() {
            let _ = self.handle_agent(Box::new(envelope));
        }
    }

    /// New work cancels an `exit_on_done` exit still waiting on its drain.
    fn reset_run_notifications(&mut self) {
        if self.notifications.waiting_for_drain() {
            self.app.clear_exit_request();
        }
        self.notifications.reset();
    }

    /// A wake may only start a background run when the session is fully
    /// quiescent. Idle status alone is not enough: restored queue items start
    /// runs without `start_run` (the app only learns of them via
    /// `QueueItemConsumed`), and `start_run` destroys text held for recovery
    /// after an agent error.
    fn quiescent(&self) -> bool {
        SessionStatus::of(&self.app) == SessionStatus::Idle && self.work_quiescent()
    }

    fn work_quiescent(&self) -> bool {
        self.handles.queue.sender().is_empty()
            && !self.handles.queue.sender().adoption_pending()
            && self.running_quiescent()
    }

    /// A settled session puts what is selected in force at once rather than
    /// with the next message, so `/compact`, `/context`, `/btw` and tasks see
    /// it. While anything runs, the switch keeps waiting.
    fn request_settled_adoption(&mut self) {
        if !self.quiescent() {
            return;
        }
        let Some(input) = self.app.unapplied_selection() else {
            return;
        };
        let key = (input.mode.clone(), self.app.state.session.model.clone());
        if self.requested_adoption.as_ref() == Some(&key) {
            return;
        }
        self.requested_adoption = Some(key);
        let queue = self.handles.queue.sender();
        if self.app.runtime_in_process {
            queue.request_adoption(input);
        } else {
            self.app.adopt_on_host(queue.clone());
        }
    }

    /// The agent loop reports nothing when it adopts, so the applied state is
    /// read back here, within a tick of it landing.
    fn sync_adopted_selection(&mut self) -> Dirty {
        let state = &self.app.state;
        let before = (state.applied_mode, state.applied_model.clone());
        self.app.sync_execution_mode();
        let state = &self.app.state;
        Dirty::from(before != (state.applied_mode, state.applied_model.clone()))
    }

    /// Nothing runs or waits to report back, whatever the queue holds.
    fn running_quiescent(&self) -> bool {
        self.parent_ready()
            && !self.app.has_session_work()
            && self.handles.active_background_tasks() == 0
            && self
                .handles
                .background()
                .is_none_or(|background| !background.has_pending())
            && self.app.shell.active_ids().is_empty()
    }

    fn shutdown_quiescent(&self) -> bool {
        SessionStatus::of(&self.app) == SessionStatus::Idle
            && self.handles.background_tasks_to_settle() == 0
            && self.app.shell.active_ids().is_empty()
            && self.handles.agent_rx.is_empty()
            && self.shell_rx.is_empty()
    }

    fn settle_shutdown_activity(&mut self) {
        if !self.delivery_idle()
            || matches!(self.app.status, Status::Streaming)
            || self.app.cancelling_run.is_some()
            || self.handles.active_background_tasks() > 0
            || !self.handles.agent_rx.is_empty()
        {
            self.app
                .state
                .session_mut()
                .meta
                .activity
                .get_or_insert_default()
                .complete = false;
        }
    }

    fn delivery_idle(&self) -> bool {
        !self.handles.queue.sender().has_priority_input()
            && !self.handles.queue.sender().is_processing()
    }

    fn parent_ready(&self) -> bool {
        self.delivery_idle() && !self.app.holds_recovery_text()
    }

    /// The session as the automatic-input scheduler reads it.
    fn scheduler_facts(&self) -> SessionFacts {
        SessionFacts {
            prompt_waiting: !self.delivery_idle(),
            quiescent: self.quiescent(),
            running: self.app.status != Status::Idle,
            awaiting_input: self.app.awaiting_input(),
            holds_recovery: self.app.holds_recovery_text(),
            admission_blocked: self.app.sandbox_network_dispatch_blocker().is_some(),
            paused: self.handles.queue.sender().controller_paused(),
            suppressed: self.app.automatic_wakes_suppressed,
            retry_pending: self.app.background_delivery.retry_pending(Instant::now()),
            tasks_running: self.handles.active_background_tasks() > 0,
        }
    }

    fn admits(&self, input: AutomaticInput) -> bool {
        input.admits(&self.scheduler_facts()) == Verdict::Start
    }

    /// Whether the session's next turn may go: the runtime holds its own automatic runs while
    /// it may not.
    fn next_turn_ready(&self) -> bool {
        self.app.status == Status::Idle
            && !self.app.awaiting_input()
            && !self.app.has_session_work()
            && !self.app.automatic_wakes_suppressed
            && !self.app.holds_recovery_text()
            && !self.app.plan_choice_pending()
            && self.app.shell.active_ids().is_empty()
            && self.app.sandbox_network_dispatch_blocker().is_none()
            && !crate::sandbox::transfer::active()
    }

    /// What keeps the session from settling, as its automations see it; empty once it has.
    fn settle_blockers(&self) -> Vec<SettleBlocker> {
        let status = SessionStatus::of(&self.app);
        let input = (status == SessionStatus::NeedsInput)
            .then(|| self.app.input_wait(false))
            .flatten();
        [
            (status == SessionStatus::Working || !self.running_quiescent())
                .then_some(SettleBlocker::Busy),
            input.map(|wait| SettleBlocker::NeedsInput(wait.input)),
            (!self.handles.queue.sender().is_empty()).then_some(SettleBlocker::PromptQueued),
            self.peer_work_pending()
                .then_some(SettleBlocker::PeerMessages),
            self.handles
                .mailbox_wake_pending()
                .then_some(SettleBlocker::MailboxWake),
            self.app
                .goal_checkin_due()
                .then_some(SettleBlocker::GoalCheckin),
            self.app.goal_waits().then_some(SettleBlocker::GoalWaiting),
            (!self.handles.agent_rx.is_empty()).then_some(SettleBlocker::AgentEvents),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// Tells the session's automations what this tick saw, then lets the session start the turn
    /// its next `next` delivery asks for while it could take one in. Suppressed automatic wakes
    /// do not hold a delivery: the runtime's own latch and limits do.
    fn sync_automations(&mut self) {
        if !self.app.has_automations() || self.stepping() {
            self.handles.allow_automation_delivery(false);
            return;
        }
        self.sync_peer_facts();
        let blockers = self.settle_blockers();
        let held_messages = self.holds_peer_messages();
        let name = self.messaging_name();
        self.app.observe_automations(held_messages, name, blockers);
        self.handles.allow_automation_delivery(
            self.admits(AutomaticInput::Automation)
                && !crate::sandbox::transfer::active()
                && self.app.automation_delivery_due(),
        );
    }

    fn pane_status(&self) -> PaneStatus {
        self.pane_status_with_agent_stopped(
            self.handles.is_finished() && self.handles.agent_rx.is_empty(),
        )
    }

    fn pane_status_with_agent_stopped(&self, agent_stopped: bool) -> PaneStatus {
        let status = if self.holds_peer_messages() {
            PaneStatus {
                label: Some(PEER_MESSAGES_BLOCKER.into()),
                ..PaneStatus::new(PaneState::Blocked(Some(BlockKind::Permission)))
            }
        } else {
            self.app.pane_status()
        };
        self.notifications.pane_status(
            status,
            runtime_busy(
                self.app.has_session_work(),
                agent_stopped || self.handles.queue.sender().is_empty(),
                !agent_stopped && self.handles.queue.sender().is_processing(),
                self.handles.active_background_tasks(),
                self.app.shell.active_ids().len(),
            ) || self
                .handles
                .background()
                .is_some_and(|background| background.has_pending())
                || (self.notifications.waiting_for_drain() && !agent_stopped),
        )
    }
}

fn acknowledges_pane_status(event: &Event) -> bool {
    match event {
        Event::Key(key) | Event::KeyWithText { key, .. } => key.kind != KeyEventKind::Release,
        Event::Paste(_) => true,
        Event::Mouse(mouse) => matches!(
            mouse.kind,
            MouseEventKind::Down(_) | MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ),
        _ => false,
    }
}

fn exit_pane_state(state: PaneState, exit_on_done: bool, failed: bool) -> PaneState {
    if failed {
        PaneState::Error
    } else if exit_on_done && matches!(state, PaneState::Done | PaneState::Error) {
        state
    } else {
        PaneState::Idle
    }
}

fn runtime_busy(
    app_working: bool,
    queue_empty: bool,
    queue_processing: bool,
    background_tasks: usize,
    shell_commands: usize,
) -> bool {
    app_working || !queue_empty || queue_processing || background_tasks > 0 || shell_commands > 0
}

#[cfg(test)]
fn runtime_state_quiescent(
    status: SessionStatus,
    queue_empty: bool,
    background_tasks: usize,
    shell_commands: usize,
    holds_recovery_text: bool,
) -> bool {
    status == SessionStatus::Idle
        && queue_empty
        && background_tasks == 0
        && shell_commands == 0
        && !holds_recovery_text
}

fn cwd_change_blocker(states: impl IntoIterator<Item = (bool, bool)>) -> Option<&'static str> {
    let mut pending_revert = false;
    for (quiescent, has_pending_revert) in states {
        if !quiescent {
            return Some(CWD_BUSY_ERR);
        }
        pending_revert |= has_pending_revert;
    }
    pending_revert.then_some(CWD_REVERT_ERR)
}

fn relocation_inventory<'a>(
    storage: &StateDir,
    sessions: impl IntoIterator<Item = &'a AppSession>,
) -> Result<Vec<SessionLocation>, String> {
    let mut locations = SessionDatabase::open_state(storage)
        .and_then(|database| database.local_session_locations())
        .map_err(|error| error.to_string())?;
    for session in sessions {
        if !locations.iter().any(|location| location.id == session.id) {
            locations.push(SessionLocation {
                id: session.id,
                title: session.title.clone(),
                cwd: session.cwd.clone(),
                updated_at: session.updated_at,
                write_version: session.clone().persisted_write_version().unwrap_or(0),
            });
        }
    }
    Ok(locations)
}

fn validate_relocation_selection(
    request: &SessionRelocation,
    current: &[SessionLocation],
    donor: Option<&(SessionId, String)>,
) -> Result<(), String> {
    let ids: HashSet<_> = request.sessions.iter().map(|entry| entry.id).collect();
    if ids.is_empty() || ids.len() != request.sessions.len() {
        return Err(RELOCATION_CHANGED_ERR.into());
    }
    for expected in &request.sessions {
        if !current.iter().any(|entry| {
            entry.id == expected.id
                && entry.cwd == expected.cwd
                && entry.write_version == expected.write_version
        }) {
            return Err(RELOCATION_CHANGED_ERR.into());
        }
    }
    if let Some(source) = &request.source_cwd {
        let members: HashSet<_> = current
            .iter()
            .filter(|entry| &entry.cwd == source)
            .map(|entry| entry.id)
            .collect();
        if members != ids {
            return Err(RELOCATION_CHANGED_ERR.into());
        }
    }
    if let Some((id, cwd)) = donor
        && !current
            .iter()
            .any(|entry| entry.id == *id && entry.cwd == *cwd)
    {
        return Err(RELOCATION_CHANGED_ERR.into());
    }
    Ok(())
}

fn reconcile_relocation_live_version(
    expected: &mut SessionLocation,
    session: &AppSession,
    current: &[SessionLocation],
) -> Result<(), String> {
    let committed = session.clone().persisted_write_version().unwrap_or(0);
    if session.id != expected.id
        || session.cwd != expected.cwd
        || committed < expected.write_version
        || !current.iter().any(|entry| {
            entry.id == expected.id && entry.cwd == expected.cwd && entry.write_version == committed
        })
    {
        return Err(RELOCATION_CHANGED_ERR.into());
    }
    expected.write_version = committed;
    Ok(())
}

fn refuse_resumable_workflows(database: &SessionDatabase, id: SessionId) -> Result<(), String> {
    let resumable = database
        .load_workflow_runs(id)
        .map_err(|error| error.to_string())?
        .iter()
        .any(|run| {
            matches!(
                run.status,
                WorkflowRunStatus::Active
                    | WorkflowRunStatus::Paused
                    | WorkflowRunStatus::BudgetLimited
            )
        });
    if resumable {
        return Err(format!("{RELOCATION_WORKFLOW_ERR}: {id}"));
    }
    Ok(())
}

/// The move storage would refuse for a pending revert, asked before a
/// worktree is created, closed or removed, which the sessions working in it
/// could then not follow or leave.
fn refuse_pending_source_revert(
    database: &SessionDatabase,
    cwd: &str,
    moving: &[SessionId],
) -> Result<(), String> {
    let Some(blocker) = database
        .relocation_revert_blocker(cwd, moving)
        .map_err(|error| error.to_string())?
    else {
        return Ok(());
    };
    let title = database
        .session_facts(Some(cwd))
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|facts| facts.id == blocker)
        .map(|facts| facts.title)
        .unwrap_or_default();
    Err(format!(
        "Session \"{title}\" ({blocker}) {SOURCE_REVERT_ERR}"
    ))
}

/// Opens the checkout at `root` in the host's workspace for it, or focuses
/// the one it is open in.
fn open_in_host(host: &dyn Workspaces, root: &Path) -> Result<String, String> {
    let checkout = checkout::discover(root).ok_or(WORKTREE_REPOSITORY_ERR)?;
    let opened = host
        .show(&checkout.main_root, &checkout.root)
        .map_err(|error| error.to_string())?;
    Ok(format!(
        "Opened {} in {}",
        label(opened.branch.as_deref(), &checkout.root),
        host.host()
    ))
}

/// Resumes session `id` in the host's workspace of the checkout `cwd` is in:
/// in its pane when the workspace has just opened, else in a new pane beside
/// the focused one. A session another Caudra has open only has its workspace
/// focused.
fn resume_in_host(
    host: &dyn Workspaces,
    storage: &StateDir,
    id: SessionId,
    cwd: &Path,
) -> Result<String, String> {
    let checkout = checkout::discover(cwd).ok_or(WORKTREE_REPOSITORY_ERR)?;
    let opened = host
        .show(&checkout.main_root, &checkout.root)
        .map_err(|error| error.to_string())?;
    match SessionLease::acquire(storage, id) {
        Ok(_) => {}
        Err(SessionError::SessionInUse { .. }) => return Ok(SESSION_OPEN_ELSEWHERE.into()),
        Err(error) => return Err(format!("Failed to open session: {error}")),
    }
    let pane = if opened.already_open {
        host.pane(PaneSite::Beside {
            location: &opened.location,
            cwd,
        })
        .map_err(|error| error.to_string())?
    } else {
        opened.pane
    };
    host.run(&pane, &resume_command_line(&id.to_string()), None)
        .map_err(|error| error.to_string())?;
    Ok(format!(
        "Resumed the session in {}",
        label(opened.branch.as_deref(), &checkout.root)
    ))
}

fn canonical_cwd(path: &Path) -> Result<PathBuf, String> {
    std::fs::canonicalize(path).map_err(|error| {
        format!(
            "failed to resolve working directory {}: {error}",
            path.display()
        )
    })
}

fn matching_workspace_quiescent<'a>(
    target: &Path,
    sessions: impl IntoIterator<Item = (&'a Path, bool)>,
) -> bool {
    sessions
        .into_iter()
        .all(|(cwd, quiescent)| canonical_cwd(cwd).is_ok_and(|cwd| cwd != target || quiescent))
}

fn matching_remote_workspace_quiescent<'a>(
    target: &StoredWorkspaceBinding,
    sessions: impl IntoIterator<Item = (Option<&'a StoredWorkspaceBinding>, bool)>,
) -> bool {
    sessions.into_iter().all(|(binding, quiescent)| {
        binding.is_none_or(|binding| !binding.exact_scope_eq(target) || quiescent)
    })
}

fn validate_session_focus(
    session: &AppSession,
    workspace: Option<&caudra_workspace::WorkspaceSession>,
) -> Result<(), String> {
    if let Some(workspace) = workspace {
        let expected = StoredWorkspaceBinding::new_with_cursor(
            workspace.binding().clone(),
            workspace.cursor().clone(),
            session
                .workspace_binding()
                .and_then(|binding| binding.cursor_label().map(str::to_owned)),
        )
        .map_err(|error| error.to_string())?;
        return StoredWorkspaceBinding::validate_resume(
            session.workspace_binding(),
            Some(&expected),
        )
        .map_err(|error| error.to_string());
    }
    StoredWorkspaceBinding::validate_resume(session.workspace_binding(), None)
        .map_err(|error| error.to_string())?;
    validate_session_cwd(session)
}

/// A local session opens wherever it works, as long as that directory is
/// still there.
fn validate_session_cwd(session: &AppSession) -> Result<(), String> {
    StoredWorkspaceBinding::validate_resume(session.workspace_binding(), None)
        .map_err(|error| error.to_string())?;
    canonical_cwd(Path::new(&session.cwd)).map(drop)
}

fn same_directory(first: &Path, second: &Path) -> bool {
    canonical_cwd(first)
        .is_ok_and(|first| canonical_cwd(second).is_ok_and(|second| first == second))
}

/// The tabs `/cd` from tab `asking` moves: that one, and every tab still in
/// `process_root`. A tab another root opened stays where it is.
fn tabs_moving_with_cd<'a>(
    tab_roots: impl Iterator<Item = &'a Path>,
    asking: usize,
    process_root: &Path,
) -> Vec<usize> {
    tab_roots
        .enumerate()
        .filter(|&(index, root)| {
            index == asking || canonical_cwd(root).is_ok_and(|root| root == process_root)
        })
        .map(|(index, _)| index)
        .collect()
}

/// Blocking, and deliberately so: both halves are disk work. Reported together
/// because the question `/storage` answers is which of the two is spending the
/// disk, and one half without the other cannot answer it.
fn measure_storage(storage: &StateDir, unavailable: Option<String>) -> StorageFetchState {
    let measured = SessionDatabase::open_read_only(storage)
        .and_then(|database| Ok((database.stats()?, database.session_directories()?)));
    let (stats, sessions) = match measured {
        Ok(measured) => measured,
        Err(error) => return StorageFetchState::Error(error.to_string()),
    };
    let Some(stores) = registered_change_stores() else {
        return StorageFetchState::Error(NO_CHANGE_STORES.to_owned());
    };
    let stores = match store_summaries(stores.as_ref(), storage, &sessions) {
        Ok(stores) => stores,
        Err(error) => return StorageFetchState::Error(error.to_string()),
    };
    StorageFetchState::Ready(Box::new(StorageReport {
        stats,
        stores,
        unavailable,
    }))
}

/// The one writer this process keeps for `storage`, which the headless
/// sessions it runs there share, with its notices shown on screen.
fn session_writer(storage: &StateDir, warnings: flume::Sender<String>) -> Arc<SessionWriter> {
    let writer = SessionWriter::shared(storage);
    writer.listen(warnings);
    writer
}

/// A relocation moves the state dir out from under the writer, so it needs
/// the writer stopped. While anyone else in the process still holds it, their
/// writes could land in the old database, so the relocation is refused; the
/// exit's own saves settle either way.
fn stop_writer_for_relocation(writer: Arc<SessionWriter>) -> Result<(), String> {
    match Arc::try_unwrap(writer) {
        Ok(writer) => writer
            .shutdown_checked(RELOCATION_STORAGE_TIMEOUT)
            .map_err(|error| error.to_string()),
        Err(writer) => {
            if let Err(error) = writer.settle(RELOCATION_STORAGE_TIMEOUT) {
                warn!(%error, "storage writer did not settle before exit");
            }
            Err(WRITER_STILL_SHARED.to_owned())
        }
    }
}

fn prepare_session_for_runtime(
    mut session: AppSession,
    workspace: Option<&caudra_workspace::WorkspaceSession>,
    allow_workspace_recovery: bool,
) -> Result<AppSession, String> {
    validate_session_focus(&session, workspace)?;
    if let Some(workspace) = workspace {
        let binding = StoredWorkspaceBinding::new_with_cursor(
            workspace.binding().clone(),
            workspace.cursor().clone(),
            session
                .workspace_binding()
                .and_then(|binding| binding.cursor_label().map(str::to_owned)),
        )
        .map_err(|error| error.to_string())?;
        session
            .replace_workspace_cursor(binding)
            .map_err(|error| error.to_string())?;
        return Ok(session);
    }
    validate_session_cwd(&session)?;
    if !allow_workspace_recovery && session.meta.pending_revert.is_some() {
        return Err(format!(
            "Session {} has a pending revert; resolve it before moving sessions",
            session.id
        ));
    }
    Ok(session)
}

/// Everything needed to bring up a new session runtime after startup.
struct SpawnCtx {
    opener: TabOpener,
    attachments: Attachments,
    peer_host: Option<Arc<PeerHost>>,
    /// Lists every session with what it does, messaging or not.
    status_host: Option<Arc<PeerHost>>,
    storage: StateDir,
    background_enabled: bool,
    config: AgentConfig,
    automations: AutomationsConfig,
    autopilot: AutopilotConfig,
    ui_config: UiConfig,
    snapshots: SnapshotsConfig,
    models: ModelsConfig,
    change_stores: ChangeStores,
    allow_workspace_recovery: bool,
    input_history_size: usize,
    max_log_files: u32,
    docs: DocsLibrary,
    release_notes: ReleaseNotesSource,
    /// Prototype only: every runtime forks its own manager so session
    /// rules stay per-session.
    permissions: Arc<PermissionManager>,
    pattern_suggestion_loader: Option<PatternSuggestionLoader>,
    permission_authority_factory: Option<PermissionAuthorityFactory>,
    sandbox_connector: Option<SandboxConnector>,
    transfer_connector: Option<crate::sandbox::transfer::TransferConnector>,
    sandbox_readiness: Option<SandboxReadiness>,
    sandbox_name: Option<SandboxName>,
    shell_environment: ShellEnvironmentTarget,
    network_gate: Arc<Mutex<NetworkGate>>,
    timeouts: Timeouts,
    custom_commands: Arc<[CustomCommand]>,
    no_commands: bool,
    lua_command_reader: LuaCommandReader,
    keymap_reader: KeymapReader,
    hint_reader: HintReader,
    lua_event_handle: EventHandle,
    /// The MCP servers of the process's directory, which a new tab there and
    /// every workspace tab run.
    mcp: Arc<RootMcp>,
    root_mcps: Arc<RootMcps>,
    /// Starts the servers of a directory a tab opens in, where none run yet.
    start_mcp: fn(&Path) -> RootMcp,
    /// The model a new tab starts on.
    model_slot: Arc<ArcSwap<ModelSlot>>,
    available_models: Arc<ArcSwapOption<Vec<String>>>,
    models_listed: ModelsListed,
    storage_writer: Arc<SessionWriter>,
    model_policy: Arc<ModelPolicy>,
    prompt_profiles: Arc<PromptProfileCatalog>,
    default_prompt_profile: Option<Arc<SystemPromptProfile>>,
    prompt_profile_override: Option<String>,
    /// One slot shared by every runtime: an `App` can only see its own
    /// session, so the loop publishes the rest here for the picker to read.
    live_sessions: Arc<ArcSwap<Vec<SessionRow>>>,
    update_notice: Arc<UpdateNotice>,
    update_flow: UpdateFlow,
    config_problems: Arc<ConfigProblems>,
    workspace_session: Option<WorkspaceSession>,
    websearch: Option<WebsearchControl>,
    /// The directory Caudra itself runs in, kept only for a sandbox session:
    /// there `{cwd}` names a path inside the VM, and the host checkout is a
    /// second, separate source of instruction files.
    host_cwd: Option<PathBuf>,
    remote_platform: Option<String>,
    local_documents: Option<Arc<caudra_storage::local_documents::LocalDocumentStore>>,
    releases: Releases,
    restore_holds: RestoreHolds,
    vacates: VacateAsks,
    host_asks: HostAsks,
    replies: PendingReplies,
}

/// Where the runtimes of a loop's tabs ask it for restore holds and hand back removals' requests.
#[derive(Clone)]
pub(crate) struct LoopAsks {
    restore_holds: Sender<RestoreHoldRequest>,
    vacates: Sender<VacateAsk>,
}

impl LoopAsks {
    /// The guard and the hook the runtime of the tab showing `session` asks the loop through.
    pub(crate) fn tab_hooks(
        &self,
        session: SessionId,
    ) -> (Arc<dyn RestoreGuard>, Arc<dyn VacateHook>) {
        (
            Arc::new(TabRestoreGuard {
                session,
                requests: self.restore_holds.clone(),
            }),
            Arc::new(TabVacateHook {
                session,
                requests: self.vacates.clone(),
            }),
        )
    }

    /// The asks of a loop that has gone, which a restore hears as busy and a removal as closed.
    #[cfg(test)]
    pub(crate) fn unheard() -> Self {
        Self {
            restore_holds: RestoreHolds::default().requests,
            vacates: VacateAsks::default().requests,
        }
    }
}

impl SpawnCtx {
    fn loop_asks(&self) -> LoopAsks {
        LoopAsks {
            restore_holds: self.restore_holds.requests.clone(),
            vacates: self.vacates.requests.clone(),
        }
    }

    fn resolve_model(&self, spec: &str) -> Result<(Model, Arc<dyn Provider>), String> {
        if !self.model_policy.allows(spec) {
            return Err(format!("{MODEL_POLICY_ERR}: {spec}"));
        }
        let mut model = Model::from_spec(spec).map_err(|e| format!("{INVALID_MODEL_ERR}: {e}"))?;
        let provider = from_model(&mut model, self.timeouts)
            .map_err(|e| format!("{PROVIDER_INIT_ERR}: {e}"))?;
        Ok((model, Arc::from(provider)))
    }

    /// A new session where `current` works, reserved for a tab of its own.
    fn fresh_tab(
        &self,
        current: &AppSession,
        mode: Option<StoredMode>,
    ) -> Result<SessionTab, String> {
        let mut session = current.workspace_binding().map_or_else(
            || AppSession::new(&current.model, &current.cwd),
            |binding| AppSession::new_with_workspace(&current.model, &current.cwd, binding.clone()),
        );
        session.meta.mode = mode;
        let lease = SessionLease::acquire(&self.storage, session.id)
            .map_err(|error| format!("Failed to reserve new session: {error}"))?;
        Ok(SessionTab {
            session,
            lease: Arc::new(lease),
            link_private: false,
            cursor: None,
            stopping: None,
        })
    }

    #[cfg(test)]
    fn spawn_fresh_runtime(
        &self,
        current: &AppSession,
        mode: Option<StoredMode>,
    ) -> Result<SessionRuntime, String> {
        self.spawn_runtime(
            self.fresh_tab(current, mode)?,
            Vec::new(),
            LoadProgress::SILENT,
        )
    }

    /// The session that implements a plan starts in Build, so it never makes
    /// a plan of its own before it takes the handed-over one.
    fn plan_tab(&self, source: &App) -> Result<SessionTab, String> {
        check_plan_source(source)?;
        self.fresh_tab(&source.state.session, Some(StoredMode::Build))
    }

    #[cfg(test)]
    fn spawn_plan_runtime(&self, source: &App) -> Result<SessionRuntime, String> {
        let runtime =
            self.spawn_runtime(self.plan_tab(source)?, Vec::new(), LoadProgress::SILENT)?;
        admit_plan_runtime(Some(source), runtime)
    }

    fn resolve_prompt_profile(
        &self,
        session: &AppSession,
    ) -> Result<(String, Option<Arc<SystemPromptProfile>>), String> {
        let requested_name = self
            .prompt_profile_override
            .as_deref()
            .or(session.meta.system_prompt_profile.as_deref())
            .or_else(|| {
                self.default_prompt_profile
                    .as_deref()
                    .map(SystemPromptProfile::name)
            });
        let profile = self.resolve_bound_profile(requested_name)?;
        Ok((
            requested_name.unwrap_or(BUILTIN_PROFILE_NAME).to_owned(),
            profile,
        ))
    }

    fn resolve_bound_profile(
        &self,
        name: Option<&str>,
    ) -> Result<Option<Arc<SystemPromptProfile>>, String> {
        let profile = self
            .prompt_profiles
            .resolve(name)
            .map_err(|error| error.to_string())?;
        if let Some(profile) = &profile {
            profile
                .tools()
                .validate_bindings(ToolRegistry::global().names().iter().map(AsRef::as_ref))
                .map_err(|error| format!("System prompt profile {:?}: {error}", profile.name()))?;
        }
        Ok(profile)
    }

    /// The process's permissions forked for `session`, with the project and
    /// its permissions file taken from the directory the session works in.
    /// A file that fails to load denies every tool call there until it loads.
    fn session_permissions(&self, session: &AppSession) -> PermissionManager {
        let permissions = self.permissions.fork_session(session.id);
        let Some(root) = self.foreign_root(session) else {
            return permissions;
        };
        permissions.set_project_with_config(root, self.permissions_in(root));
        permissions
    }

    /// The permissions file in `root`, every tool call there denied while it
    /// fails to load.
    fn permissions_in(&self, root: &Path) -> PermissionsConfig {
        try_load_permissions(root).unwrap_or_else(|error| {
            warn!(%error, root = %root.display(), "permissions failed closed");
            self.config_problems
                .set(PERMISSIONS_FILE, error, PERMISSIONS_FAILED_CLOSED);
            fail_closed_permissions()
        })
    }

    /// The directory `session` works in, when it is a local one other than
    /// the process's, whose files it then reads on its own.
    fn foreign_root<'a>(&self, session: &'a AppSession) -> Option<&'a Path> {
        let root = Path::new(&session.cwd);
        (self.workspace_session.is_none()
            && canonical_cwd(root).is_ok_and(|root| root != self.permissions.project_cwd()))
        .then_some(root)
    }

    /// The MCP servers a local tab working in `cwd` runs, started unless a
    /// tab there or the process already runs them.
    fn mcp_for(&self, cwd: &Path) -> Arc<RootMcp> {
        match canonical_cwd(cwd) {
            Ok(root) if self.workspace_session.is_none() => {
                self.root_mcps.acquire(&root, self.start_mcp)
            }
            _ => Arc::clone(&self.mcp),
        }
    }

    /// Opens `app`'s session on the host as the tab holds it, under `lease`, on the profile the
    /// tab resolved for it. A workspace session opens in the directory Caudra runs in.
    fn attach_open(&self, app: &App, lease: &Arc<SessionLease>) -> Open {
        let mut session = AppSession::clone(&app.state.session);
        session.meta.system_prompt_profile = Some(app.state.system_prompt_profile_name.clone());
        session.meta.execution_mode = Some(app.state.applied_mode.into());
        let cwd = self
            .host_cwd
            .clone()
            .filter(|_| app.workspace_session.is_some())
            .unwrap_or_else(|| PathBuf::from(&session.cwd));
        Open::Attach {
            session: Box::new(session),
            lease: Arc::clone(lease),
            cwd,
            plan: app.state.plan.target(),
        }
    }

    /// What the tab showing `app` asks of the session it opens on the host: the tab keeps its
    /// permissions, model, file locks, change recorder and MCP servers, still numbers the runs
    /// it prompts, and says when the runs nobody prompted may start. The session's runtime
    /// schedules them, registers its peer and writes the session.
    fn tab_params(
        &self,
        app: &App,
        mcp: &Arc<RootMcp>,
        model: &Arc<ArcSwap<ModelSlot>>,
        path_locks: Arc<PathLocks>,
        armings: Vec<ProfileArming>,
    ) -> TabParams {
        let (restore_guard, vacate_hook) = self.loop_asks().tab_hooks(app.state.session.id);
        TabParams {
            runtime: TabRuntime {
                permissions: Some(Arc::clone(&app.permissions)),
                model: Some(Arc::clone(model)),
                path_locks: Some(path_locks),
                tool_output_lines: self.ui_config.tool_output_lines,
                changes: Some(Arc::clone(&app.change_recorder)),
                announce_drain: true,
                render_html: true,
                open_on_restore_error: true,
                task_host: true,
                peer_checkpoint: true,
                handed_resume: true,
                peer_hold: Some(app.peer_hold.clone()),
                restore_guard: Some(restore_guard),
                vacate_hook: Some(vacate_hook),
                drops_empty: Some(app.ui_config.default_mode),
                without_background: !self.background_enabled,
                plan_entry: PlanEntry::Keep,
                mode_adoption: AdoptionPolicy::Deferred,
                ..TabRuntime::default()
            },
            prompt_slots: Some(Arc::new(self.lua_event_handle.clone())),
            session_hooks: Some(Arc::new(self.lua_event_handle.clone())),
            host_lua: Some(Arc::new(TabLua {
                session: app.state.session.id,
                lua: self.lua_event_handle.clone(),
                asks: self.host_asks.requests.clone(),
            })),
            mcp: Some(TabMcp {
                // The tab holds the servers it opens the session on, and lets them go as it moves.
                opened: SharedMcp {
                    handle: mcp.handle.clone(),
                    hold: Arc::new(()),
                },
                start: self.mcp_start(),
            }),
            automation_launch: TabAutomations {
                frontend: Frontend::Tui,
                armings,
                user_config_dir: None,
            },
            workspace: self.tab_workspace(app),
            resolver: Some(self.resolver(
                app.state.system_prompt_profile.as_ref(),
                Arc::clone(app.command_palette.custom_commands()),
            )),
            peer_host: self.peer_host.clone(),
            ..TabParams::default()
        }
    }

    /// Hands over the servers of the root a local cd moves the tab's session to.
    fn mcp_start(&self) -> SharedMcpStart {
        let root_mcps = Arc::clone(&self.root_mcps);
        let start = self.start_mcp;
        Arc::new(move |cwd: PathBuf| {
            let servers = root_mcps.acquire(&cwd, start);
            Box::pin(future::ready(SharedMcp {
                handle: servers.handle.clone(),
                hold: servers,
            }))
        })
    }

    /// The sandbox workspace `app`'s session works in, which the host never resolves itself.
    fn tab_workspace(&self, app: &App) -> Option<TabWorkspace> {
        Some(TabWorkspace {
            session: app.workspace_session.clone()?,
            project_context: Arc::clone(app.remote_project_context.as_ref()?),
            binding: app.state.session.workspace_binding()?.clone(),
            environment: RemoteEnvironment {
                cwd: app.state.session.cwd.clone(),
                platform: self.remote_platform.clone()?,
            },
            host_cwd: self.host_cwd.clone()?,
        })
    }

    /// Resolves what a tab's session runs with from this process's config, keeping `profile`
    /// in its catalog and offering the tab's `custom_commands`.
    fn resolver(
        &self,
        profile: Option<&Arc<SystemPromptProfile>>,
        custom_commands: Arc<[CustomCommand]>,
    ) -> AcpRuntimeResolver {
        let config = self.config.clone();
        let snapshots = self.snapshots;
        let change_stores = self.change_stores.clone();
        let prompt_profiles = Arc::clone(&self.prompt_profiles).keeping(profile);
        let local_documents = self.local_documents.clone();
        let automations = self.automations.clone();
        let autopilot = self.autopilot.clone();
        Arc::new(move |_, _| {
            Ok(AcpRuntime {
                config: config.clone(),
                snapshots,
                change_stores: change_stores.clone(),
                prompt_profiles: Arc::clone(&prompt_profiles),
                registry: Arc::clone(ToolRegistry::global_arc()),
                local_documents: local_documents.clone(),
                automations: automations.clone(),
                autopilot: autopilot.clone(),
                automation_http: automation_http_client(),
                custom_commands: Arc::clone(&custom_commands),
                ..AcpRuntime::default()
            })
        })
    }

    /// `automations` are `--automation` entries, which only the session focused at launch takes.
    fn spawn_runtime(
        &self,
        tab: SessionTab,
        automations: Vec<ProfileArming>,
        progress: LoadProgress<'_>,
    ) -> Result<SessionRuntime, String> {
        self.spawn_runtime_on(tab, self.model_slot.load_full(), automations, progress)
    }

    /// [`Self::spawn_runtime`] on `model` instead of the new-tab default. A remote session waits
    /// here for the network; [`EventLoop::open_tab`] waits off the loop instead.
    fn spawn_runtime_on(
        &self,
        tab: SessionTab,
        model: Arc<ModelSlot>,
        automations: Vec<ProfileArming>,
        progress: LoadProgress<'_>,
    ) -> Result<SessionRuntime, String> {
        let mut admitted = self.admit_tab(tab)?;
        let remote = match &self.workspace_session {
            Some(workspace) => {
                let (session, remote) = smol::block_on(resume_remote(
                    admitted.session,
                    workspace.clone(),
                    self.config.features,
                ))?;
                admitted.session = session;
                Some(remote)
            }
            None => None,
        };
        self.finish_runtime(admitted, remote, model, automations, progress)
    }

    /// Checks `tab`'s lease, the part of an open that never leaves this machine.
    fn admit_tab(&self, tab: SessionTab) -> Result<AdmittedTab, String> {
        let started = Instant::now();
        let SessionTab {
            session,
            lease,
            cursor,
            link_private,
            stopping: _,
        } = tab;
        // Before anything writes this session back. The first save otherwise
        // finds no cursor and rewrites every payload the session holds.
        if let Some(cursor) = cursor {
            self.storage_writer.adopt_cursor(cursor);
        }
        lease
            .validate(&self.storage, session.id)
            .map_err(|error| error.to_string())?;
        lease
            .set_private(link_private)
            .map_err(|error| error.to_string())?;
        Ok(AdmittedTab {
            session,
            lease,
            started,
        })
    }

    /// Starts the runtime of a tab [`Self::admit_tab`] admitted, on the workspace and project
    /// context a remote session resumed with.
    fn finish_runtime(
        &self,
        tab: AdmittedTab,
        remote: Option<RemoteOpening>,
        model: Arc<ModelSlot>,
        automations: Vec<ProfileArming>,
        progress: LoadProgress<'_>,
    ) -> Result<SessionRuntime, String> {
        let AdmittedTab {
            session,
            lease,
            started,
        } = tab;
        let mut phase_start = started;
        let mut lap = || {
            let elapsed = phase_start.elapsed().as_millis() as u64;
            phase_start = Instant::now();
            elapsed
        };
        let session_id = session.id;
        let (workspace_session, remote_project_context) = remote
            .map(|remote| (remote.workspace, remote.context))
            .unzip();
        let mut session = prepare_session_for_runtime(
            session,
            workspace_session.as_ref(),
            self.allow_workspace_recovery,
        )?;
        if let Some(workspace) = &workspace_session {
            let stored =
                caudra_storage::workspace_binding::StoredWorkspaceBinding::new_with_cursor(
                    workspace.binding().clone(),
                    workspace.cursor().clone(),
                    session
                        .workspace_binding()
                        .and_then(|binding| binding.cursor_label().map(str::to_owned)),
                )
                .map_err(|error| format!("Remote workspace identity is invalid: {error}"))?;
            if let Some(binding) = session.workspace_binding()
                && !binding.exact_scope_eq(&stored)
            {
                return Err("Remote session belongs to a different workspace cursor".into());
            }
        }
        let changes = SessionChanges::attach(
            &mut session,
            workspace_session.as_ref(),
            &self.change_stores,
            &self.snapshots,
        );
        let change_recorder =
            RecorderSlot::new(ArcSwapOption::from(changes.recorder.clone().map(Arc::new)));
        let prepare_ms = lap();
        progress.phase(LoadPhase::History);
        let restore_session = crate::active_session_history(&session)
            .is_ok_and(|history| !history.is_empty())
            || session_has_content(&session, self.ui_config.default_mode);
        let history_ms = lap();
        let (system_prompt_profile_name, system_prompt_profile) =
            self.resolve_prompt_profile(&session)?;
        progress.phase(LoadPhase::Permissions);
        let permissions = Arc::new(self.session_permissions(&session));
        // Publishing writes the session out so a conversation grant has a row
        // to be fenced against, or leaves that to the runtime that writes it.
        // A session holding nothing has nothing to keep, so it earns its row at
        // its first run instead of at startup.
        let conversation_permissions = if restore_session {
            attach_session_permissions(
                &self.storage,
                &self.storage_writer,
                GrantRow::Runtime,
                &mut session,
                &permissions,
            )?
        } else {
            ConversationPermissions::Pending
        };
        permissions.set_session_mode(session.meta.permission_mode.clone());
        let permissions_ms = lap();
        let mcp = self.mcp_for(Path::new(&session.cwd));
        let model_slot = Arc::new(ArcSwap::new(model));
        let commands = if self.no_commands {
            Arc::from([])
        } else if let Some(context) = &remote_project_context {
            Arc::from(caudra_agent::command::discover_remote_commands(
                context,
                &self.config.builtin_skills.packs(),
            ))
        } else if let Some(root) = self.foreign_root(&session) {
            Arc::from(caudra_agent::command::discover_commands(
                root,
                &self.config.builtin_skills.packs(),
            ))
        } else {
            Arc::clone(&self.custom_commands)
        };
        let mut app = App::new(
            &model_slot.load().model,
            session,
            self.storage.clone(),
            Arc::clone(&self.available_models),
            mcp.handle
                .as_ref()
                .map_or_else(McpSnapshotReader::empty, McpHandle::reader),
            mcp.errors(),
            self.lua_command_reader.clone(),
            self.keymap_reader.clone(),
            self.hint_reader.clone(),
            Arc::clone(&self.storage_writer),
            self.ui_config.clone(),
            self.input_history_size,
            self.max_log_files,
            self.docs,
            self.release_notes,
            permissions,
            commands,
            self.lua_event_handle.clone(),
            Arc::clone(&self.model_policy),
            Arc::clone(&self.prompt_profiles),
            workspace_session.clone(),
            self.config.features,
        );
        app.local_documents = self.local_documents.clone();
        app.summarize_memory = self.config.summarize_memory;
        app.skill_packs = self.config.builtin_skills.packs();
        app.settings.task_model_choice = self.config.task_model_choice;
        app.sandbox_live.connector = self.sandbox_connector.clone();
        app.sandbox_live.transfer_connector = self.transfer_connector.clone();
        app.sandbox_live.readiness = self.sandbox_readiness.clone();
        app.sandbox_live.name = self.sandbox_name.clone();
        app.shell_env.target = self.shell_environment.clone();
        app.settings.websearch = self.websearch.clone();
        app.sandbox_live.network_gate = self.network_gate.clone();
        app.conversation_permissions = conversation_permissions;
        app.permission_authority_factory = self.permission_authority_factory.clone();
        app.sync_permission_authority()
            .map_err(|error| error.to_string())?;
        app.no_commands = self.no_commands;
        if let Some(warning) = remote_project_context
            .as_ref()
            .and_then(|context| context.skipped_warning())
        {
            app.state.warnings.push(warning);
        }
        app.remote_project_context = remote_project_context;
        app.reconcile_plan_target();
        let app_new_ms = lap();
        app.snapshots_config = self.snapshots;
        app.models_config = self.models.clone();
        app.change_stores = self.change_stores.clone();
        app.changes = changes;
        app.change_recorder = change_recorder;
        app.refresh_record_index();
        app.live_sessions = Arc::clone(&self.live_sessions);
        app.update_notice = Arc::clone(&self.update_notice);
        app.config_problems = Arc::clone(&self.config_problems);
        app.state.system_prompt_profile_name = system_prompt_profile_name;
        app.state.system_prompt_profile = system_prompt_profile;
        app.state.system_prompt_profile_override = self.prompt_profile_override.is_some();
        app.restore_autopilot(self.autopilot.clone());
        progress.phase(LoadPhase::Agent);
        let handles = AgentHandles::attach(
            &self.opener,
            self.attach_open(&app, &lease),
            self.tab_params(&app, &mcp, &model_slot, Arc::default(), automations),
            mcp.errors(),
        )?;
        handles.attach_app(&mut app);
        let attach_ms = lap();
        progress.phase(LoadPhase::Transcript);
        if restore_session {
            app.restore_resumed_session();
        }
        // After the transcript exists: a card can only be brought up to date
        // once the restore that draws it has run.
        app.refresh_workflow_cards();
        app.set_pattern_suggestion_loader(self.pattern_suggestion_loader.clone());
        info!(
            session_id = %session_id,
            prepare_ms,
            history_ms,
            permissions_ms,
            app_new_ms,
            attach_ms,
            restore_ms = lap(),
            total_ms = started.elapsed().as_millis() as u64,
            "session runtime spawned"
        );
        Ok(SessionRuntime::new(app, lease, handles, mcp, None))
    }
}

impl SessionRuntime {
    fn new(
        app: Box<App>,
        lease: Arc<SessionLease>,
        handles: AgentHandles,
        mcp: Arc<RootMcp>,
        remote: Option<SessionAddress>,
    ) -> Self {
        let (shell_tx, shell_rx) = flume::unbounded::<ShellEvent>();
        Self {
            link: TabLink::default(),
            peer: None,
            presence: None,
            app,
            lease,
            handles,
            shell_tx,
            shell_rx,
            last_status: SessionStatus::Idle,
            last_tasks: Vec::new(),
            notifications: RunNotificationState::default(),
            restore_transitions: Vec::new(),
            runtime_restore: Weak::new(),
            restore_saving: None,
            requested_adoption: None,
            vacating: None,
            moving_out: None,
            mcp,
            remote,
            reattaching: false,
        }
    }
}

/// A tab whose lease this process checked, waiting for its runtime.
struct AdmittedTab {
    session: AppSession,
    lease: Arc<SessionLease>,
    started: Instant,
}

/// The workspace a remote session resumed in and the project context it works with.
struct RemoteOpening {
    workspace: WorkspaceSession,
    context: Arc<RemoteProjectContext>,
}

type Resumed = Result<(AppSession, RemoteOpening), String>;

/// The network round trips of opening a remote session: resuming it in `workspace` and loading
/// the project context there.
async fn resume_remote(
    mut session: AppSession,
    workspace: WorkspaceSession,
    features: FeatureFlags,
) -> Resumed {
    let workspace = caudra_agent::resume_workspace_session(&mut session, &workspace).await?;
    let context = load_remote_project_context(&workspace, features)
        .await
        .map_err(|error| error.to_string())?;
    Ok((session, RemoteOpening { workspace, context }))
}

/// A remote session opening in a tab of its own, which waits off the loop
/// for the network behind every open asked before it.
struct PendingOpen {
    id: SessionId,
    lease: Arc<SessionLease>,
    started: Instant,
    model: Arc<ModelSlot>,
    then: OpenThen,
    /// The focuses asked for the session while it opens, which land once it does.
    joined: Vec<Joined>,
    loading: LoadingScreen,
    /// The round trips, until they start.
    resume: Option<Boxed<Resumed>>,
}

/// What follows once the runtime of a tab opening off the loop starts, or
/// fails to.
enum OpenThen {
    /// A stored session brought up for focus.
    Focus(OpenTiming),
    /// A fork from tab `source`, with what it tells the new tab and, for a controller across
    /// a link, who hears once it can reach it.
    Fork {
        source: SessionId,
        notice: Option<String>,
        adopted: Option<AdoptedFork>,
    },
    /// A busy tab's `/new`, then the actions that followed it.
    Fresh {
        source: SessionId,
        rest: Vec<Action>,
    },
    /// A busy tab's plan, implemented in a session of its own, and, for a controller across a
    /// link, who hears once it can reach that session.
    Plan {
        source: SessionId,
        handoff: Box<PlanHandoff>,
        started: Option<StartedPlan>,
    },
    /// A linked hub's fork, which hears once the tab opens.
    LinkedFork(Box<LinkedFork>),
}

/// Who asked to focus a session, and the hit to land on once it is focused.
struct Joined {
    asker: Asker,
    jump: Option<HistoryRef>,
}

/// What opening a stored session for focus cost before its runtime starts.
struct OpenTiming {
    started: Instant,
    lease_ms: u64,
    read_ms: u64,
    read: Instant,
}

/// A stored session [`EventLoop::focus_session`] opens in a tab of its own.
struct FocusOpen {
    tab: SessionTab,
    loading: LoadingScreen,
    timing: OpenTiming,
}

/// Refuses a plan handoff the source session cannot start a run for.
fn check_plan_source(source: &App) -> Result<(), String> {
    source.check_run_admission()?;
    if source.permission_mutation_pending() {
        return Err(crate::app::permission_editor::PERMISSION_WORKER_BUSY.into());
    }
    Ok(())
}

/// Admits the first run of the runtime a plan handoff opened, checking the source again if its
/// tab is still open, and discards the runtime's session when either refuses.
fn admit_plan_runtime(
    source: Option<&App>,
    mut runtime: SessionRuntime,
) -> Result<SessionRuntime, String> {
    if let Err(error) = source
        .map_or(Ok(()), check_plan_source)
        .and_then(|()| runtime.app.admit_run())
    {
        runtime.app.discard_unstarted_session(runtime.id());
        runtime.handles.cancel();
        return Err(error);
    }
    Ok(runtime)
}

/// The servers `servers` holds, shared with a tab's session while it holds them.
/// Installs the startup theme, following the terminal background when the
/// theme in use has a light half. Only the in-memory name is set, so the pick
/// the user saved interactively survives.
/// The picker's counterpart of `session runtime spawned`: what opening a stored
/// session cost before the user got control back.
fn log_session_opened(
    id: SessionId,
    reused_tab: bool,
    lease_ms: u64,
    read_ms: u64,
    open_ms: u64,
    started: Instant,
) {
    info!(
        session_id = %id,
        reused_tab,
        lease_ms,
        read_ms,
        open_ms,
        total_ms = started.elapsed().as_millis() as u64,
        "session opened"
    );
}

pub(crate) fn start_theme(ui_config: &UiConfig, warnings: &mut Vec<String>) -> Option<AutoSwitch> {
    // Without `ui.theme` this is the pick from `/theme`, or the default.
    let chosen = ui_config
        .theme
        .clone()
        .unwrap_or_else(theme::current_theme_name);
    if let Err(e) = theme::load_by_name(&chosen) {
        warnings.push(format!("config ui.theme: {e}"));
        return None;
    }

    let Some(auto) = pair_switch(&chosen, ui_config.theme_light.as_deref(), warnings) else {
        theme::set_current_name(&chosen);
        apply_theme(&chosen, warnings);
        return None;
    };
    if let Err(e) = auto.apply() {
        warnings.push(format!("config ui.theme: {e}"));
        return None;
    }
    Some(auto)
}

/// `ui.theme_light` names the light half outright. Otherwise the pairing
/// table decides, and `chosen` may be either half of it.
fn pair_switch(
    chosen: &str,
    configured_light: Option<&str>,
    warnings: &mut Vec<String>,
) -> Option<AutoSwitch> {
    if let Some(light) = configured_light {
        // Report a typo in the half not being installed now, rather than
        // leaving it to surface the first time the terminal turns light.
        if let Err(e) = theme::load_by_name(light) {
            warnings.push(format!("config ui.theme_light: {e}"));
            return None;
        }
        // The probe must precede `InputReader::spawn`, which eats the reply.
        return Some(AutoSwitch::new(
            chosen.to_owned(),
            light.to_owned(),
            appearance::detect(),
        ));
    }
    let pair = theme::pair_for(chosen)?;
    Some(AutoSwitch::new(
        pair.dark.to_owned(),
        pair.light.to_owned(),
        appearance::detect(),
    ))
}

fn apply_theme(name: &str, warnings: &mut Vec<String>) {
    match theme::load_by_name(name) {
        Ok(theme) => theme::set(theme),
        Err(e) => warnings.push(format!("config ui.theme: {e}")),
    }
}

pub(crate) struct EventLoop<'t> {
    linked: Option<LinkedTabs>,
    terminal: &'t mut ratatui::DefaultTerminal,
    sessions: Vec<SessionRuntime>,
    focused: usize,
    started: Instant,
    last_focused: Option<SessionId>,
    last_workspace_tabs: Option<WorkspaceTabsSnapshot>,
    terminal_focused: bool,
    /// Up from a load until the next frame is composed, which on a large
    /// transcript is a wait of its own.
    loading: LoadingScreen,
    pane_signals: PaneSignals,
    ctx: SpawnCtx,
    input: InputReader,
    auto_theme: Option<AutoSwitch>,
    warn_rx: flume::Receiver<String>,
    warn_tx: flume::Sender<String>,
    title_rx: flume::Receiver<GeneratedTitle>,
    title_tx: flume::Sender<GeneratedTitle>,
    opening_rx: flume::Receiver<OpeningPrompt>,
    opening_tx: flume::Sender<OpeningPrompt>,
    retitled_rx: flume::Receiver<Retitled>,
    retitled_tx: flume::Sender<Retitled>,
    caveat_rx: flume::Receiver<AutopilotCaveats>,
    caveat_tx: flume::Sender<AutopilotCaveats>,
    /// Remote opens, oldest first: only the oldest one's round trips run.
    pending_opens: VecDeque<PendingOpen>,
    resumed_rx: flume::Receiver<Box<Resumed>>,
    resumed_tx: flume::Sender<Box<Resumed>>,
    ui_action_rx: flume::Receiver<UiAction>,
    worktrees: Backend,
    host_workspaces: Option<Arc<dyn Workspaces>>,
    _model_fetch_task: smol::Task<()>,
    models_discovered: flume::Receiver<()>,
    relocation: Option<PendingRelocation>,
    /// A relocation asked for, prepared once every tab is stored.
    relocating: Option<AskedRelocation>,
    /// A relocation or worktree change waiting for every tab to be held still.
    relocation_reserving: Option<RelocationReserving>,
    /// The saves a workspace change waits on, holding every tab's next turn meanwhile.
    tab_saves: Option<TabSaves>,
    cd_saves: Option<CdSaves>,
    sandbox: Option<SandboxAttachment>,
    sandbox_control: Option<SandboxControl>,
    sandbox_workflows: Vec<SessionTransition>,
    /// The transitions a sandbox action waits on, holding input and peer runs meanwhile.
    sandbox_reserving: Option<Reservation>,
    config_reload: ConfigReload,
    release_rx: Option<flume::Receiver<ReleaseRequest>>,
    releases: Vec<Release>,
    local_removal: Option<LocalRemoval>,
    pointer: PointerOutput,
}

impl SessionTransition {
    fn release_settled<'a>(
        reservations: &mut Vec<Self>,
        apps: impl IntoIterator<Item = &'a App>,
    ) -> bool {
        if reservations.is_empty()
            || apps.into_iter().any(|app| {
                app.sandbox_live.reply.is_some()
                    || app.sandbox_live.transfer.is_some()
                    || app.sandbox_live.attachment.is_some()
            })
        {
            return false;
        }
        reservations.clear();
        true
    }

    /// Holds what `source` names of a session still: its background tasks, then its workflow
    /// runtime, which answers once the request it runs is done.
    async fn reserve_held(source: TransitionSource) -> Result<Self, String> {
        source.hold().await
    }

    /// [`Self::reserve_held`] for every tab in order, as a future that waits on no tab's loop.
    fn reserve_all<'a>(
        sessions: impl IntoIterator<Item = &'a SessionRuntime>,
    ) -> impl Future<Output = Result<Vec<Self>, String>> + Send + 'static {
        let held: Vec<_> = sessions
            .into_iter()
            .map(|runtime| runtime.handles.transition_source(true))
            .collect();
        async move {
            let mut reserved = Vec::with_capacity(held.len());
            for source in held {
                reserved.push(Self::reserve_held(source).await?);
            }
            Ok(reserved)
        }
    }

    /// [`Self::reserve_all`] off the loop, answering on the returned receiver.
    fn reserve_off_loop<'a>(
        sessions: impl IntoIterator<Item = &'a SessionRuntime>,
    ) -> flume::Receiver<Result<Vec<Self>, String>> {
        answer_off_loop(Self::reserve_all(sessions))
    }

    /// Holds only the session's background tasks still off the loop, for a tab that moves
    /// alone.
    fn reserve_background_off_loop(
        handles: &AgentHandles,
    ) -> flume::Receiver<Result<Self, String>> {
        answer_off_loop(Self::reserve_held(handles.transition_source(false)))
    }
}

/// What `work` comes to, answered on the returned receiver by a task off the loop.
fn answer_off_loop<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> flume::Receiver<T> {
    let (answer, answered) = flume::bounded(1);
    smol::spawn(async move {
        let _ = answer.send(work.await);
    })
    .detach();
    answered
}

/// Every tab's transitions, reserved off the loop: a session's workflow runtime takes the
/// suspension only once the request it runs is done. Dropped once nobody asks after it.
struct Reservation {
    reserved: smol::Task<Result<Vec<SessionTransition>, String>>,
    asked: bool,
}

impl Reservation {
    fn start(sessions: &[SessionRuntime]) -> Self {
        Self {
            reserved: smol::spawn(SessionTransition::reserve_all(sessions)),
            asked: true,
        }
    }

    /// What the reservation came to, once it did.
    fn landed(&mut self) -> Option<Result<Vec<SessionTransition>, String>> {
        self.asked = true;
        if !self.reserved.is_finished() {
            return None;
        }
        future::block_on(future::poll_once(&mut self.reserved))
    }
}

/// What the stopped sessions go on to once every one of them is saved.
pub(crate) enum Handoff {
    Relocation(SessionRelocationHandoff),
    Worktree(WorktreeRequest),
}

struct AskedRelocation {
    asker: SessionId,
    request: SessionRelocation,
    donor: Option<(SessionId, String)>,
}

struct PendingRelocation {
    handoff: Handoff,
    _workflows: Vec<SessionTransition>,
}

/// A relocation or worktree change whose tabs are held still off the loop. It goes ahead once
/// they are, if it still may.
struct RelocationReserving {
    asker: SessionId,
    handoff: Handoff,
    reserved: flume::Receiver<Result<Vec<SessionTransition>, String>>,
}

/// Empty sessions are deleted only after becoming idle, so both transitions
/// participate in the persistence trigger.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TabStorageState {
    Content,
    EmptyBusy,
    EmptyIdle,
}

#[derive(Clone, PartialEq, Eq)]
struct WorkspaceTabsSnapshot {
    cwd: PathBuf,
    tabs: WorkspaceTabs,
    storage_states: Vec<TabStorageState>,
}

/// One item from any of the event loop's sources; `None` from `next_wake`
/// means the wait timed out (animation/idle tick).
enum Wake {
    LinkedTab(Box<TabRequest>),
    Input(Event),
    InputGone,
    Ui(UiAction),
    Agent(usize, Box<caudra_agent::Envelope>),
    PersonPrompted(usize, Option<Controller>),
    TaskGuidance(usize, Box<TaskGuidanceChange>),
    QueueNotice(usize, QueueNotice),
    Boundary(usize, Box<SessionSnapshot>),
    Automation(usize, Box<AutomationEvent>),
    Background,
    RunFinished,
    DeliveryReport(usize, Box<DeliveryReport>),
    Shell(usize, ShellEvent),
    Warn(String),
    Title(GeneratedTitle),
    OpeningPrompt(OpeningPrompt),
    Resumed(Box<Resumed>),
    Attached(Box<Attached>),
    Moved(Moved),
    ForkedOnHost(Box<ForkedOnHost>),
    ImplementedOnHost(Box<ImplementedOnHost>),
    Listed(Box<Listed>),
    Placed(Box<Placed>),
    Steered(Steered),
    Stepped(usize, Box<Landed>),
    Retitled(Retitled),
    Caveats(AutopilotCaveats),
    Config(ConfigChange),
    Release(ReleaseRequest),
    RestoreHold(RestoreHoldRequest),
    RelocationReserved(Result<Vec<SessionTransition>, String>),
    Vacate(VacateAsk),
    HostAsk(HostAsk),
    Replied(TabReply),
}

/// What an engagement of session `id` runs without, as its autopilot events.
struct AutopilotCaveats {
    id: SessionId,
    events: Vec<AutopilotEvent>,
}

/// What a model-written title came back as, for the session that asked. The
/// error is carried rather than logged because this title is one the user
/// asked for by hand and is waiting on.
struct GeneratedTitle {
    id: SessionId,
    result: Result<String, String>,
}

/// Who hears how a retitle or a focus went: a Lua caller, or the tab that
/// asked, the focused one when none did, and only when it failed.
enum Asker {
    Reply(flume::Sender<UiReply>),
    Tab(Option<SessionId>),
}

/// The prompt that opened session `id`, read off the loop for the title
/// tab `tab` asked for.
struct OpeningPrompt {
    id: SessionId,
    tab: SessionId,
    prompt: Result<String, String>,
}

/// How a stored session's retitle, written off the loop, went.
struct Retitled {
    asker: Asker,
    outcome: Result<(), String>,
}

struct BackgroundModels {
    available: Arc<ArcSwapOption<Vec<String>>>,
    warn_rx: flume::Receiver<String>,
    warn_tx: flume::Sender<String>,
    task: smol::Task<()>,
}

fn merge_batch(
    available: &Arc<ArcSwapOption<Vec<String>>>,
    listed: &ModelsListed,
    batch: caudra_providers::provider::ModelBatch,
    warn_tx: &flume::Sender<String>,
) {
    for w in batch.warnings {
        let _ = warn_tx.try_send(w);
    }
    if batch.models.is_empty() {
        return;
    }
    let mut merged = available.load().as_deref().cloned().unwrap_or_default();
    for spec in &batch.models {
        if !merged.contains(spec) {
            merged.push(spec.clone());
        }
    }
    available.store(Some(Arc::new(merged)));
    listed(batch.models);
}

/// Resolves the model `slot` holds again, with the provider built anew, as
/// discovery or a provider's new credentials describe it now.
fn reresolve_model_slot(slot: &ArcSwap<ModelSlot>, timeouts: Timeouts) {
    let current = slot.load_full();
    let spec = current.model.spec();
    let mut resolved = match Model::from_spec(&spec) {
        Ok(model) => model,
        Err(error) => {
            warn!(%spec, %error, "failed to resolve model again");
            return;
        }
    };
    let provider = match from_model(&mut resolved, timeouts) {
        Ok(provider) => provider,
        Err(error) => {
            warn!(%spec, %error, "failed to create provider again");
            return;
        }
    };
    slot.store(Arc::new(ModelSlot {
        model: resolved,
        provider: Arc::from(provider),
        home: current.home.clone(),
    }));
}

/// `discovered` hears once every provider has answered, for the loop to
/// resolve each tab's model again.
fn spawn_model_fetch(
    policy: Arc<ModelPolicy>,
    listed: ModelsListed,
    discovered: flume::Sender<()>,
) -> BackgroundModels {
    let available: Arc<ArcSwapOption<Vec<String>>> = Arc::new(ArcSwapOption::empty());
    let bg = Arc::clone(&available);
    let (warn_tx, warn_rx) = flume::unbounded::<String>();
    let warn_tx_bg = warn_tx.clone();
    let task = smol::spawn(async move {
        let warn_tx = warn_tx_bg;
        let done = Box::new(move || {
            let _ = discovered.send(());
        });
        fetch_all_models(
            &policy,
            |batch| merge_batch(&bg, &listed, batch, &warn_tx),
            Some(done),
        )
        .await;
    });
    BackgroundModels {
        available,
        warn_rx,
        warn_tx,
        task,
    }
}

/// The notes owed after an update open only on a start with nothing else on
/// screen to do: no prompt from the command line, no exit once it finishes, and
/// no dialog already waiting on the user.
fn changelog_open_now(
    enabled: bool,
    has_initial_prompt: bool,
    exit_on_done: bool,
    dialog_open: bool,
) -> bool {
    enabled && !has_initial_prompt && !exit_on_done && !dialog_open
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum StartupLogin {
    Ready,
    /// No model resolved, so a placeholder stands in until the user signs in.
    NoModel,
    /// The chosen model's provider lost its credentials.
    SignedOut,
}

/// A missing or signed-out credential opens the login instead of stopping
/// startup, which a deleted auth file would otherwise do on every launch.
fn startup_provider(
    created: Result<Box<dyn Provider>, AgentError>,
    needs_login: bool,
    warnings: &mut Vec<String>,
) -> Result<(Box<dyn Provider>, StartupLogin)> {
    match created {
        Ok(provider) if needs_login => Ok((provider, StartupLogin::NoModel)),
        Ok(provider) => Ok((provider, StartupLogin::Ready)),
        Err(_) if needs_login => Ok((unconfigured(), StartupLogin::NoModel)),
        Err(error) if UserFailure::of(&error.user_message()) == Some(UserFailure::Auth) => {
            warnings.push(error.user_message());
            Ok((unconfigured(), StartupLogin::SignedOut))
        }
        Err(error) => Err(Report::new(error).wrap_err(CREATE_PROVIDER_ERR)),
    }
}

fn should_open_startup_login(needs_login: bool, providers: &ProvidersConfig) -> bool {
    needs_login
        && !providers.providers.iter().any(|(slug, definition)| {
            definition.protocol.is_some() && ManifestRegistry::get(slug).is_none()
        })
}

impl<'t> EventLoop<'t> {
    pub(crate) fn new(
        terminal: &'t mut ratatui::DefaultTerminal,
        params: EventLoopParams,
        auto_theme: Option<AutoSwitch>,
        loading: LoadingScreen,
    ) -> Result<Self> {
        let EventLoopParams {
            linked,
            opener,
            attacher,
            lister,
            mover,
            commission_desk,
            attach,
            models_listed,
            peer_host,
            mut model,
            needs_login,
            commands,
            no_commands,
            sessions,
            focused,
            mut startup_warnings,
            joined_groups,
            launch_automations,
            launch_autopilot,
            storage,
            config,
            settings_reloader,
            automations,
            autopilot,
            ui_config,
            snapshots,
            models,
            change_stores,
            allow_workspace_recovery,
            input_history_size,
            max_log_files,
            docs,
            release_notes,
            permissions,
            pattern_suggestion_loader,
            permission_authority_factory,
            sandbox_connector,
            transfer_connector,
            initial_seed,
            sandbox_readiness,
            sandbox_name,
            shell_environment,
            timeouts,
            exit_on_done,
            lua_command_reader,
            keymap_reader,
            hint_reader,
            ui_action_rx,
            lua_event_handle,
            model_policy,
            prompt_profiles,
            default_prompt_profile,
            prompt_profile_override,
            update_flow,
            host_reporter,
            worktrees,
            host_workspaces,
            workspace_session,
            remote_platform,
            websearch,
            remote_project_context: _,
            local_documents,
        } = params;

        let started = Instant::now();
        let mut phase_start = started;
        let mut lap = || {
            let elapsed = phase_start.elapsed().as_millis() as u64;
            phase_start = Instant::now();
            elapsed
        };

        // The caller applied the config theme already: warmup must not bake
        // the syntax palette from the old one.
        static PROCESS_WARMUP: std::sync::Once = std::sync::Once::new();
        PROCESS_WARMUP.call_once(|| {
            std::thread::spawn(crate::highlight::warmup);
            crate::update::spawn_check(ui_config.update_check, ui_config.update_channel);
        });

        let cwd =
            canonical_cwd(&std::env::current_dir().context("read current working directory")?)
                .map_err(|error| eyre!(error))?;
        let root_mcps = RootMcps::default();
        let process_mcp = root_mcps.acquire(&cwd, RootMcp::start);
        let mcp_ms = lap();

        let (provider, login) = startup_provider(
            from_model(&mut model, timeouts),
            needs_login,
            &mut startup_warnings,
        )?;
        let provider: Arc<dyn Provider> = Arc::from(provider);
        let model_slot = Arc::new(ArcSwap::from_pointee(ModelSlot {
            model: model.clone(),
            provider,
            home: None,
        }));
        let (discovered, models_discovered) = flume::bounded(1);
        let bg = spawn_model_fetch(
            Arc::clone(&model_policy),
            Arc::clone(&models_listed),
            discovered,
        );
        let storage_writer = session_writer(&storage, bg.warn_tx.clone());
        let (title_tx, title_rx) = flume::unbounded::<GeneratedTitle>();
        let (opening_tx, opening_rx) = flume::unbounded::<OpeningPrompt>();
        let (retitled_tx, retitled_rx) = flume::unbounded::<Retitled>();
        let (caveat_tx, caveat_rx) = flume::unbounded::<AutopilotCaveats>();
        let (resumed_tx, resumed_rx) = flume::unbounded::<Box<Resumed>>();

        match ui_config.math {
            caudra_config::MathStyle::Unicode => caudra_markdown::render::MathStyle::Unicode,
            caudra_config::MathStyle::Raw => caudra_markdown::render::MathStyle::Raw,
        }
        .set_global();
        match ui_config.mermaid {
            caudra_config::MermaidStyle::Unicode => caudra_markdown::render::MermaidStyle::Unicode,
            caudra_config::MermaidStyle::Off => caudra_markdown::render::MermaidStyle::Off,
        }
        .set_global();

        caudra_workbench::scroll::set_touch(ui_config.touch.enabled(terminal::detect_touch));
        inline_image::configure(ui_config.inline_images);

        let pane_signals = PaneSignals::new(ui_config.notifications, host_reporter);
        let mut ctx = SpawnCtx {
            opener,
            attachments: Attachments::new(attacher, lister, mover).with_desk(commission_desk),
            status_host: peer_host.clone(),
            peer_host: peer_host.filter(|host| {
                host.messaging()
                    && config.features.enabled(Feature::AgentMessaging)
                    && workspace_session.is_none()
                    && sandbox_name.is_none()
            }),
            storage,
            background_enabled: !exit_on_done,
            config,
            automations,
            autopilot,
            ui_config,
            snapshots,
            models,
            change_stores,
            allow_workspace_recovery,
            input_history_size,
            max_log_files,
            docs,
            release_notes,
            permissions,
            pattern_suggestion_loader,
            permission_authority_factory,
            sandbox_connector,
            transfer_connector,
            sandbox_readiness,
            sandbox_name,
            shell_environment,
            timeouts,
            custom_commands: Arc::from(commands),
            network_gate: Arc::default(),
            no_commands,
            lua_command_reader,
            keymap_reader,
            hint_reader,
            lua_event_handle,
            mcp: process_mcp,
            root_mcps: Arc::new(root_mcps),
            start_mcp: RootMcp::start,
            model_slot,
            available_models: bg.available,
            models_listed,
            storage_writer,
            model_policy,
            prompt_profiles,
            default_prompt_profile,
            prompt_profile_override,
            live_sessions: Arc::default(),
            update_notice: crate::update::notice(),
            update_flow,
            config_problems: Arc::default(),
            host_cwd: workspace_session.as_ref().map(|_| cwd.clone()),
            workspace_session,
            remote_platform,
            websearch,
            local_documents,
            releases: Releases::default(),
            restore_holds: RestoreHolds::default(),
            vacates: VacateAsks::default(),
            host_asks: HostAsks::default(),
            replies: PendingReplies::default(),
        };

        let provider_ms = lap();

        let serving = ctx.config.features.enabled(Feature::Serve);
        let count = sessions.len();
        let armings = launch_armings(count, focused, launch_automations);
        let progress = loading.progress();
        let mut runtimes: Vec<SessionRuntime> = sessions
            .into_iter()
            .zip(armings)
            .enumerate()
            .map(|(index, (tab, cli))| {
                progress.session(index, count, &tab.session.title);
                ctx.spawn_runtime(tab, cli, progress)
            })
            .collect::<Result<_, _>>()
            .map_err(|error| eyre!(error))?;
        ctx.allow_workspace_recovery = true;
        info!(
            mcp_ms,
            provider_ms,
            spawn_runtimes_ms = lap(),
            total_ms = started.elapsed().as_millis() as u64,
            "event loop startup phases"
        );
        if runtimes.is_empty() {
            return Err(eyre!("event loop needs at least one session"));
        }
        let focused = focused.min(runtimes.len() - 1);
        let app = &mut runtimes[focused].app;
        if launch_autopilot {
            app.engage_autopilot_alone();
        }
        app.install_initial_seed(initial_seed);
        app.exit_on_done = exit_on_done;
        let show_login = match login {
            StartupLogin::Ready => false,
            StartupLogin::NoModel => should_open_startup_login(true, &ProvidersConfig::load()),
            StartupLogin::SignedOut => true,
        };
        if show_login {
            app.login_picker.open(app.storage.clone());
        }
        app.open_awaiting_mcp_trust(show_login);
        app.open_awaiting_permission_config_trust(show_login);
        let mcp_config_errors = ctx.mcp.errors();
        if !mcp_config_errors.is_empty() {
            let msg = format!("MCP config error: {mcp_config_errors}");
            app.flash(msg);
        }
        if ctx
            .mcp
            .handle
            .as_ref()
            .is_some_and(McpHandle::has_enabled_server)
            && let Some(reason) = code_runner::unavailable()
        {
            app.flash(reason);
        }
        for w in startup_warnings {
            app.flash(w);
        }
        for runtime in &mut runtimes {
            runtime.install_peer();
        }
        if joined_groups {
            runtimes[focused].warn_joined_groups();
        }
        let input = InputReader::spawn();
        terminal::set_appearance_reporting(true);
        let release_rx = ctx
            .status_host
            .as_deref()
            .filter(|_| serving)
            .map(PeerHost::take_releases);

        let mut event_loop = Self {
            linked,
            terminal,
            sessions: runtimes,
            focused,
            started: Instant::now(),
            last_focused: None,
            last_workspace_tabs: None,
            terminal_focused: false,
            loading,
            pane_signals,
            ctx,
            input,
            auto_theme,
            warn_rx: bg.warn_rx,
            warn_tx: bg.warn_tx,
            title_rx,
            title_tx,
            opening_rx,
            opening_tx,
            retitled_rx,
            retitled_tx,
            caveat_rx,
            caveat_tx,
            pending_opens: VecDeque::new(),
            resumed_rx,
            resumed_tx,
            ui_action_rx,
            worktrees,
            host_workspaces,
            _model_fetch_task: bg.task,
            models_discovered,
            relocation: None,
            relocating: None,
            relocation_reserving: None,
            tab_saves: None,
            cd_saves: None,
            sandbox: None,
            sandbox_control: None,
            sandbox_workflows: Vec::new(),
            sandbox_reserving: None,
            config_reload: ConfigReload::new(settings_reloader, &cwd),
            release_rx,
            releases: Vec::new(),
            local_removal: None,
            pointer: PointerOutput::detect(),
        };
        event_loop.check_config_files(&cwd);
        event_loop.sync_linked_tabs();
        event_loop.refresh_link_status();
        for address in attach {
            event_loop.attach_session(focused, address);
        }
        Ok(event_loop)
    }

    fn focused_app(&mut self) -> &mut App {
        &mut self.sessions[self.focused].app
    }

    /// The new-tab default and every tab's chosen model.
    fn model_slots(&self) -> impl Iterator<Item = &ArcSwap<ModelSlot>> {
        std::iter::once(self.ctx.model_slot.as_ref()).chain(
            self.sessions
                .iter()
                .map(|runtime| runtime.handles.model_slot.as_ref()),
        )
    }

    /// Each root's servers the process and its tabs hold, once.
    fn root_mcps(&self) -> Vec<Arc<RootMcp>> {
        let mut roots: Vec<Arc<RootMcp>> = Vec::new();
        for root in
            std::iter::once(&self.ctx.mcp).chain(self.sessions.iter().map(|runtime| &runtime.mcp))
        {
            if !roots.iter().any(|held| Arc::ptr_eq(held, root)) {
                roots.push(Arc::clone(root));
            }
        }
        roots
    }

    fn refresh_model_slots(&self) {
        for slot in self.model_slots() {
            reresolve_model_slot(slot, self.ctx.timeouts);
        }
    }

    /// Records the release this start runs, and shows the notes owed for an
    /// update when this start is the one to claim them.
    fn open_changelog_if_owed(&mut self, has_initial_prompt: bool) {
        let app = &self.sessions[self.focused].app;
        let open_now = changelog_open_now(
            self.ctx.ui_config.changelog_on_update,
            has_initial_prompt,
            app.exit_on_done,
            // The trust review of a project's permissions opens once its
            // inventory loads, after this.
            app.any_overlay_open() || app.permission_job_pending(),
        );
        match Prefs::shared(&self.ctx.storage).start_changelog(open_now) {
            Ok(Some(since)) => self.focused_app().open_changelog_after_update(since),
            Ok(None) => {}
            Err(error) => warn!(%error, open_now, "failed to record the release this start runs"),
        }
    }

    /// The focused session a host may reopen: nothing outlives an ephemeral
    /// run, and a session never saved has nothing to reopen, so a session
    /// handed to another pane is never resumed twice.
    fn resumable_session(&self) -> Option<String> {
        let session = &self.sessions[self.focused].app.state.session;
        (!self.ctx.storage.is_ephemeral() && session.is_persisted()).then(|| session.id.to_string())
    }

    /// What a host that restores the pane runs in it, and the metadata that
    /// names the session it reopens.
    fn pane_report(&self) -> (Option<Vec<String>>, PaneMetadata<'_>) {
        let session_id = self.resumable_session();
        let resume = (!self.ctx.storage.is_ephemeral()).then(|| resume_argv(session_id.as_deref()));
        let metadata = PaneMetadata {
            session_id: session_id.map(Cow::Owned),
            ..self.sessions[self.focused].app.pane_metadata()
        };
        (resume, metadata)
    }

    fn paint(&mut self) -> io::Result<CompletedFrame<'_>> {
        let app = &mut self.sessions[self.focused].app;
        let loading = &mut self.loading;
        let started = loading.is_active().then(Instant::now);
        let session_id = app.state.session.id;
        let mut compose_ms = 0;
        app.sync_image_root();
        if let Err(error) = terminal::flush_image_output() {
            tracing::warn!(%error, "image upload failed");
        }
        let mut image_paints = String::new();
        let frame = self.terminal.draw(|f| {
            app.view(f);
            color_compat::downgrade_if_needed(f.buffer_mut());
            app.apply_terminal_links(f.buffer_mut());
            image_paints = inline_image::place(f.buffer_mut());
            if let Some(started) = started {
                compose_ms = started.elapsed().as_millis() as u64;
            }
            // After composing, which is slow for a transcript just loaded, and
            // before the frame goes out over the card's cells.
            loading.close();
        })?;
        if let Err(error) = terminal::write_image_paints(&image_paints) {
            tracing::warn!(%error, "image paint failed");
        }
        self.pointer.show(app.pointer_shape());
        if let Some(started) = started {
            info!(
                %session_id,
                compose_ms,
                total_ms = started.elapsed().as_millis() as u64,
                "loaded session first frame"
            );
        }
        Ok(frame)
    }

    /// Repaints the focused session, so the card covers what the user was
    /// looking at rather than a picker that already closed, then hands the
    /// terminal to the card. The cursor hides because the card's thread moves
    /// it; the next frame shows it again. A load that succeeds keeps the card
    /// in [`Self::loading`] until that frame is composed.
    fn show_loading(&mut self, title: &str) -> LoadingScreen {
        if self.open_card_up() {
            return LoadingScreen::idle();
        }
        let screen = match self.paint() {
            Ok(frame) => frame.buffer.clone(),
            Err(error) => {
                tracing::warn!(%error, "frame under the loading card failed to paint");
                return LoadingScreen::idle();
            }
        };
        if let Err(error) = self.terminal.hide_cursor() {
            tracing::debug!(%error, "cursor failed to hide under the loading card");
        }
        inline_image::repaint();
        LoadingScreen::show(&screen, title)
    }

    fn open_card_up(&self) -> bool {
        self.pending_opens
            .iter()
            .any(|open| open.loading.is_active())
    }

    pub(crate) fn run(mut self, mut initial_prompt: Option<String>) -> Result<ShutdownReport> {
        // The first frame always paints. After that only a poller, an event or
        // an animation tick owes another.
        let mut dirty = Dirty::YES;
        // The limiter owes nothing until it has painted once, so the first
        // frame needs no exemption. Cleared only by a paint, never per pass: a
        // keystroke arriving while a frame is held back keeps its exemption
        // until that frame is the one on screen.
        let mut limiter = FrameLimiter::default();
        let mut urgent = false;
        self.open_changelog_if_owed(initial_prompt.is_some());
        let result = loop {
            if self.relocation.is_some() || self.sandbox.is_some() || self.sandbox_control.is_some()
            {
                break Ok(());
            }
            dirty |= self.tick();
            if self.sandbox_control.is_some() || self.relocation.is_some() {
                break Ok(());
            }
            match self.drain_channels() {
                Ok(d) => dirty |= d,
                Err(e) => break Err(e),
            }
            if self.relocation.is_some() || self.sandbox.is_some() {
                break Ok(());
            }
            if self.focused_app().lifecycle_blocker().is_none()
                && let Some(prompt) = initial_prompt.take()
            {
                let sub = Submission::from_text(prompt);
                let actions = self.focused_app().handle_submit(sub);
                self.dispatch(self.focused, actions);
                dirty = Dirty::YES;
            }
            self.check_autopilots();
            self.checkpoint_all();
            self.persist_workspace_tabs_if_changed();
            // An exit leaves the loop right below, so its frame can never be
            // the one the cap holds back.
            urgent |= self
                .sessions
                .iter()
                .any(|rt| rt.app.exit_request != ExitRequest::None);
            // The card of a remote open paints its cells until the open ends.
            let owed = !self.open_card_up() && dirty.take();
            let painted = owed && limiter.admit(Instant::now(), urgent);
            if painted {
                urgent = false;
                if let Err(e) = self.paint() {
                    break Err(e.into());
                }
                self.sessions[self.focused].capture_peer_review();
            }
            let held = owed && !painted;
            if held {
                dirty = Dirty::YES;
            }

            if let Some(i) = self.sessions.iter().position(|rt| {
                rt.app.exit_request != ExitRequest::None && !rt.notifications.waiting_for_drain()
            }) {
                // A backgrounded session can finish an `exit_on_done` turn;
                // focus it so shutdown reports its exit code and id.
                self.focused = i;
                self.emit_pane_signals();
                break Ok(());
            }

            // Sleeping a whole frame instead of a fraction of one is what
            // makes a spinner cost 12 paints a second instead of 62.
            let cadence = self.sessions[self.focused].app.cadence();
            let mut timeout = cadence.frame().unwrap_or(IDLE_POLL);
            if held {
                timeout = limiter.hold(Instant::now(), timeout);
            }
            for runtime in &mut self.sessions {
                runtime.handles.follow_background();
                self.ctx.replies.await_answers(runtime);
            }
            match self.next_wake(timeout) {
                // Any event can change the screen, so paint after handling it
                // rather than asking every handler to prove it did.
                Some(wake) => {
                    dirty = Dirty::YES;
                    urgent |= matches!(wake, Wake::Input(_));
                    if let Err(e) = self.handle_wake(wake) {
                        break Err(e);
                    }
                }
                // Only the clock moved, so motion alone owes the frame. The
                // cadence is the one from before the sleep, so motion that
                // just stopped still gets a last paint to clear itself off
                // the screen.
                None => dirty |= Dirty::from(cadence.moves()),
            }
        };
        // Fatal errors still save every session, kill MCP process groups,
        // and drain the storage writer before the process exits.
        let state = exit_pane_state(
            self.pane_status().state,
            self.sessions[self.focused].app.exit_on_done,
            result.is_err(),
        );
        let report = self.shutdown(state)?;
        result.map(|()| report)
    }

    /// Wait for the next event from any source, or time out so animations
    /// and periodic polls keep running. `Duration::ZERO` drains whatever is
    /// already pending.
    /// While a remote open or a session's step waits, input, UI actions, linked
    /// tabs and config changes wait in their channels, as they
    /// did while the loop waited on the network or the session itself. The
    /// stepping session's own events wait until its step lands.
    fn next_wake(&self, timeout: Duration) -> Option<Wake> {
        let holding = !self.pending_opens.is_empty()
            || self.sandbox_reserving.is_some()
            || self.relocation_reserving.is_some()
            || self.sessions.iter().any(SessionRuntime::stepping)
            || self.sessions.iter().any(SessionRuntime::reserving);
        let mut sel = flume::Selector::new();
        if !holding {
            sel = sel.recv(self.input.receiver(), |res| match res {
                Ok(ev) => Some(Wake::Input(ev)),
                Err(_) => Some(Wake::InputGone),
            });
            if !self.ui_action_rx.is_disconnected() {
                sel = sel.recv(&self.ui_action_rx, |res| res.ok().map(Wake::Ui));
            }
        }
        sel = sel.recv(&self.resumed_rx, |res| res.ok().map(Wake::Resumed));
        sel = sel.recv(&self.warn_rx, |res| res.ok().map(Wake::Warn));
        sel = sel.recv(&self.title_rx, |res| res.ok().map(Wake::Title));
        sel = sel.recv(&self.opening_rx, |res| res.ok().map(Wake::OpeningPrompt));
        sel = sel.recv(&self.retitled_rx, |res| res.ok().map(Wake::Retitled));
        if let Some(releases) = &self.release_rx {
            sel = sel.recv(releases, |res| res.ok().map(Wake::Release));
        }
        if !holding && let Some(linked) = &self.linked {
            sel = sel.recv(&linked.incoming, |res| {
                res.ok().map(|request| Wake::LinkedTab(Box::new(request)))
            });
        }
        sel = sel.recv(&self.caveat_rx, |res| res.ok().map(Wake::Caveats));
        sel = sel.recv(&self.ctx.restore_holds.received, |res| {
            res.ok().map(Wake::RestoreHold)
        });
        sel = sel.recv(&self.ctx.replies.received, |res| {
            res.ok().map(Wake::Replied)
        });
        if let Some(reserving) = &self.relocation_reserving {
            sel = sel.recv(&reserving.reserved, |res| {
                Some(Wake::RelocationReserved(
                    res.unwrap_or_else(|_| Err(RESERVATION_ABANDONED.into())),
                ))
            });
        }
        if !holding {
            sel = sel.recv(self.config_reload.changes(), |res| {
                res.ok().map(Wake::Config)
            });
            sel = sel.recv(&self.ctx.attachments.attached, |res| {
                res.ok().map(|attached| Wake::Attached(Box::new(attached)))
            });
            sel = sel.recv(&self.ctx.attachments.moved, |res| res.ok().map(Wake::Moved));
            sel = sel.recv(&self.ctx.attachments.forked, |res| {
                res.ok().map(|forked| Wake::ForkedOnHost(Box::new(forked)))
            });
            sel = sel.recv(&self.ctx.attachments.implemented, |res| {
                res.ok()
                    .map(|implemented| Wake::ImplementedOnHost(Box::new(implemented)))
            });
            sel = sel.recv(&self.ctx.attachments.listed, |res| {
                res.ok().map(|listed| Wake::Listed(Box::new(listed)))
            });
            sel = sel.recv(&self.ctx.attachments.placed, |res| {
                res.ok().map(|placed| Wake::Placed(Box::new(placed)))
            });
            sel = sel.recv(&self.ctx.attachments.steered, |res| {
                res.ok().map(Wake::Steered)
            });
            sel = sel.recv(&self.ctx.vacates.received, |res| res.ok().map(Wake::Vacate));
            sel = sel.recv(&self.ctx.host_asks.received, |res| {
                res.ok().map(Wake::HostAsk)
            });
        }
        for (i, rt) in self.sessions.iter().enumerate() {
            if let Some(step) = &rt.app.step {
                sel = step.select(sel, move |landed| Some(Wake::Stepped(i, Box::new(landed))));
                continue;
            }
            sel = sel.recv(rt.handles.restore_lane(), move |res| {
                res.ok().map(|envelope| Wake::Agent(i, Box::new(envelope)))
            });
            sel = sel.recv(rt.handles.delivery_reports(), move |res| {
                res.ok()
                    .map(|report| Wake::DeliveryReport(i, Box::new(report)))
            });
            if let Some(changes) = rt.handles.task_guidance_changes() {
                sel = sel.recv(changes, move |res| {
                    res.ok()
                        .map(|change| Wake::TaskGuidance(i, Box::new(change)))
                });
            }
            if let Some(wake) = rt.handles.background_wake() {
                sel = sel.recv(wake, |_| Some(Wake::Background));
            }
            let run_finished = rt.handles.queue.sender().run_finished();
            if !run_finished.is_disconnected() {
                sel = sel.recv(run_finished, |_| Some(Wake::RunFinished));
            }
            if !rt.handles.person_prompts.is_disconnected() {
                sel = sel.recv(&rt.handles.person_prompts, move |res| {
                    res.ok().map(|prompter| Wake::PersonPrompted(i, prompter))
                });
            }
            if let Some(notices) = rt.handles.queue_notices() {
                sel = sel.recv(notices, move |res| {
                    res.ok().map(|notice| Wake::QueueNotice(i, notice))
                });
            }
            if !rt.handles.agent_rx.is_disconnected() || !rt.handles.agent_rx.is_empty() {
                sel = rt.handles.agent_rx.select(sel, move |res| {
                    res.ok().map(|event| match event {
                        SessionEvent::Envelope(envelope) => {
                            Wake::Agent(i, Box::new(envelope.into_envelope()))
                        }
                        SessionEvent::Boundary(snapshot) => Wake::Boundary(i, Box::new(snapshot)),
                    })
                });
            }
            if let Some(events) = rt.handles.automation_events() {
                sel = sel.recv(events, move |res| {
                    res.ok().map(|event| Wake::Automation(i, Box::new(event)))
                });
            }
            sel = sel.recv(&rt.shell_rx, move |res| {
                res.ok().map(|ev| Wake::Shell(i, ev))
            });
        }
        sel.wait_timeout(timeout).ok().flatten()
    }

    fn handle_wake(&mut self, wake: Wake) -> Result<()> {
        match wake {
            Wake::LinkedTab(request) => self.open_linked_tab(*request),
            Wake::Input(ev) => self.handle_input(ev),
            Wake::InputGone => return Err(eyre!("terminal input reader stopped")),
            Wake::Ui(action) => self.handle_ui_action(action),
            Wake::Agent(i, envelope) => self.handle_agent(i, envelope),
            Wake::PersonPrompted(i, prompter) => {
                self.sessions[i].app.hear_person_prompt(prompter.as_ref());
            }
            Wake::TaskGuidance(i, change) => self.sessions[i].app.hear_task_guidance(*change),
            Wake::QueueNotice(i, notice) => self.sessions[i].app.hear_queue_notice(notice),
            Wake::Boundary(i, snapshot) => {
                if let Some(actions) = self.sessions[i].follow_session_boundary(&snapshot) {
                    self.dispatch(i, actions);
                }
            }
            Wake::Automation(i, event) => {
                let session = &mut self.sessions[i];
                session.notifications.on_automation_event(&event);
                let _ = session.app.handle_automation_event(*event);
            }
            Wake::Background | Wake::RunFinished => {}
            Wake::DeliveryReport(index, report) => {
                self.sessions[index]
                    .app
                    .delivery_reported(*report, Instant::now());
            }
            Wake::Shell(i, event) => self.handle_shell_event(i, event),
            Wake::Warn(warning) => {
                // The one place every background warning passes through. A
                // flash fades and the user may not be looking, so the log is
                // what a bug report can still be read out of.
                warn!(%warning, "background warning shown to the user");
                self.focused_app().flash(warning);
            }
            Wake::Title(GeneratedTitle { id, result }) => self.apply_generated_title(id, result),
            Wake::OpeningPrompt(opening) => self.name_session(opening),
            Wake::Resumed(resumed) => self.finish_open(*resumed),
            Wake::Attached(attached) => self.land_attachment(*attached),
            Wake::Moved(moved) => self.land_move(moved),
            Wake::ForkedOnHost(forked) => self.land_host_fork(*forked),
            Wake::ImplementedOnHost(implemented) => self.land_host_implementation(*implemented),
            Wake::Listed(listed) => self.land_listed(*listed),
            Wake::Placed(placed) => self.land_placed(*placed),
            Wake::Steered(steered) => self.land_steered(steered),
            Wake::Stepped(index, landed) => self.land_step(index, *landed),
            Wake::Retitled(Retitled { asker, outcome }) => self.answer(asker, outcome),
            Wake::Caveats(AutopilotCaveats { id, events }) => {
                if let Some(index) = self.position(id) {
                    for event in events {
                        self.sessions[index].app.note_autopilot_event(event);
                    }
                }
            }
            Wake::Config(change) => self.apply_config_change(change),
            Wake::Release(request) => self.hear_release(request),
            Wake::RestoreHold(RestoreHoldRequest::Hold { session, reply }) => {
                self.hold_for_runtime_restore(session, reply);
            }
            Wake::RestoreHold(RestoreHoldRequest::Released) => {}
            Wake::RelocationReserved(reserved) => self.land_relocation_reserved(reserved),
            Wake::Vacate(ask) => self.hear_vacate(ask),
            Wake::HostAsk(ask) => match ask {
                HostAsk::Fork(adoption) => self.adopt_fork(*adoption),
                HostAsk::Implement(adoption) => self.implement_for_link(*adoption),
            },
            Wake::Replied(reply) => reply.land(&mut self.sessions),
        }
        Ok(())
    }

    fn handle_shell_event(&mut self, index: usize, event: ShellEvent) {
        let ShellEvent::RemoteDirectoryResolved { previous, result } = event else {
            self.sessions[index].app.handle_shell_event(event);
            return;
        };
        if self.sessions[index].app.workspace_session.is_none() {
            return;
        }
        let change = match *result {
            Ok(change) => change,
            Err(error) => {
                self.sessions[index].app.flash(error);
                return;
            }
        };
        if let Err(error) = self.sessions[index].start_remote_cd(previous, Box::new(change)) {
            self.sessions[index].app.flash(error.to_string());
        }
    }

    fn land_step(&mut self, index: usize, landed: Landed) {
        if let Landed::Reopened(opened) = landed {
            return self.land_reopen(index, *opened);
        }
        if let Landed::Reserved(reserved) = landed {
            self.land_cd(index, reserved);
            return;
        }
        if let Landed::RestoreReserved(reserved) = landed {
            return self.land_restore_reserved(index, reserved);
        }
        let runtime = &mut self.sessions[index];
        match runtime.land_step(landed, &self.ctx) {
            Ok(Some(_)) => {
                let moved = format!("cd {}", runtime.app.state.session.cwd);
                runtime.app.flash(moved);
            }
            Ok(None) => {}
            Err(error) => runtime.app.flash(error.to_string()),
        }
    }

    /// The tab takes up the session it opened, then goes on with what it was asked meanwhile.
    fn land_reopen(&mut self, index: usize, opened: Result<NativeAttachment, String>) {
        let runtime = &mut self.sessions[index];
        let Some(Step::Reopening {
            reopening,
            departing,
            then,
            implement,
        }) = runtime.app.step.take()
        else {
            return;
        };
        if let Err(error) = runtime.finish_reopen(*reopening.attach, opened) {
            runtime.app.flash(error);
        }
        for lease in departing {
            self.ctx.releases.let_go(lease);
        }
        self.dispatch(index, then);
        if let Some(handoff) = implement {
            self.implement_plan(index, *handoff);
        }
    }

    /// The one save trigger. A checkpoint writes only on a real change, so
    /// every tool result reaches disk within a frame while an idle session
    /// writes nothing.
    fn checkpoint_all(&mut self) {
        for rt in self.sessions.iter_mut().filter(|rt| !rt.stepping()) {
            rt.app.checkpoint();
            if !rt.restore_transitions.is_empty() && !rt.app.has_lifecycle_work() {
                let saving = rt
                    .restore_saving
                    .get_or_insert_with(|| rt.app.save_answered());
                match saving.try_recv() {
                    Err(TryRecvError::Empty) => {}
                    Ok(Ok(())) => {
                        rt.restore_saving = None;
                        rt.restore_transitions.clear();
                    }
                    Ok(Err(error)) => {
                        rt.restore_saving = None;
                        rt.app.flash(error.to_string());
                    }
                    Err(TryRecvError::Disconnected) => {
                        rt.restore_saving = None;
                        rt.app.flash(RESTORE_SAVE_LOST.into());
                    }
                }
            }
        }
    }

    /// The tabs of sessions this process runs, which a later start in the workspace reopens.
    /// `None` while every tab is remote: a remote tab's directory names one on its host.
    fn workspace_tabs_snapshot(&self) -> Option<WorkspaceTabsSnapshot> {
        let local = || {
            self.sessions
                .iter()
                .filter(|runtime| runtime.remote.is_none())
        };
        let focused = self
            .sessions
            .get(self.focused)
            .filter(|runtime| runtime.remote.is_none())
            .or_else(|| local().next())?;
        Some(WorkspaceTabsSnapshot {
            cwd: PathBuf::from(&focused.app.state.session.cwd),
            tabs: WorkspaceTabs {
                open: local().map(SessionRuntime::id).collect(),
                focused: Some(focused.id()),
            },
            storage_states: local()
                .map(|runtime| {
                    if runtime.app.has_content() {
                        TabStorageState::Content
                    } else if runtime.app.status == Status::Idle {
                        TabStorageState::EmptyIdle
                    } else {
                        TabStorageState::EmptyBusy
                    }
                })
                .collect(),
        })
    }

    fn persist_workspace_tabs_if_changed(&mut self) {
        let Some(snapshot) = self.workspace_tabs_snapshot() else {
            return;
        };
        if self.last_workspace_tabs.as_ref() == Some(&snapshot) {
            return;
        }
        if !self.ctx.storage.is_ephemeral() {
            self.ctx
                .storage_writer
                .persist_workspace_tabs(snapshot.cwd.clone(), snapshot.tabs.clone());
        }
        self.last_workspace_tabs = Some(snapshot);
    }

    /// Only the focused session is drawn, so only it can owe a frame; focusing
    /// another is an event, and events always repaint. Background sessions
    /// still drain their floats, or a plugin writing to a window nobody is
    /// looking at would lose the output.
    fn tick(&mut self) -> Dirty {
        self.sync_linked_tabs();
        let blocked: Vec<_> = self
            .sessions
            .iter()
            .map(|runtime| runtime.app.sandbox_network_dispatch_blocker())
            .collect();
        self.sync_auto_theme();
        let mut dirty = self.poll_appearance();
        for (i, rt) in self.sessions.iter_mut().enumerate() {
            if rt.stepping() {
                continue;
            }
            if i == self.focused {
                dirty |= rt.app.tick();
            } else {
                let _ = rt.app.float_mgr.tick();
                dirty |= rt.app.poll_sandbox();
            }
        }
        self.drop_unasked_tab_saves();
        self.drop_unasked_reservation();
        dirty |= self.poll_sandbox_actions();
        dirty |= self.advance_relocation();
        dirty |= self.land_cd_saves();
        let settings_stale = self.sessions.iter_mut().fold(false, |stale, runtime| {
            runtime.app.take_settings_stale() | stale
        });
        if settings_stale {
            self.reread_settings();
            dirty |= Dirty::YES;
        }
        for (runtime, previous) in self.sessions.iter_mut().zip(blocked) {
            let current = runtime.app.sandbox_network_dispatch_blocker();
            if previous.is_some() && current.is_none() {
                runtime.handles.queue.sender().wake_dispatch();
            }
            if current == Some(NETWORK_RECOVERY) && previous != current {
                runtime.app.flash(NETWORK_RECOVERY.into());
                if runtime.app.status == Status::Streaming {
                    let run_id = runtime.app.begin_main_cancel(true, true);
                    let run_id = runtime.latest_run(run_id);
                    let _ = runtime.handles.run_command(AgentCommand::Cancel { run_id });
                }
            }
        }
        dirty
    }

    /// [`Self::sandbox_admission`], which a transition asks for once every tab is stored:
    /// `None` while their saves land.
    fn sandbox_gate(&mut self, transition: bool) -> Result<Option<Vec<SessionTransition>>, String> {
        if transition && self.sandbox_reserving.is_none() {
            match self.tabs_stored() {
                Landing::Waiting => return Ok(None),
                Landing::Failed { error, .. } => {
                    return Err(format!("{SANDBOX_SAVE_FAILED}: {error}"));
                }
                Landing::Stored => self.saves_settled()?,
            }
        }
        self.sandbox_admission(transition, None)
    }

    fn sandbox_work_idle(&self) -> Result<(), String> {
        if self.sessions.iter().all(SessionRuntime::work_quiescent) {
            Ok(())
        } else {
            Err(SANDBOX_WORK_BUSY.into())
        }
    }

    /// Every tab's transitions, once they are reserved and the sandbox action may go ahead:
    /// `None` while the reservation runs.
    fn sandbox_admission(
        &mut self,
        transition: bool,
        transfer_owner: Option<usize>,
    ) -> Result<Option<Vec<SessionTransition>>, String> {
        if let Err(refusal) = self.sandbox_action_free(transition, transfer_owner) {
            self.sandbox_reserving = None;
            return Err(refusal);
        }
        let Some(reserved) = self
            .sandbox_reserving
            .get_or_insert_with(|| Reservation::start(&self.sessions))
            .landed()
        else {
            return Ok(None);
        };
        self.sandbox_reserving = None;
        let workflows = reserved?;
        let database =
            SessionDatabase::open_state(&self.ctx.storage).map_err(|error| error.to_string())?;
        for runtime in &self.sessions {
            if database
                .load_workflow_runs(runtime.id())
                .map_err(|error| error.to_string())?
                .iter()
                .any(|run| {
                    matches!(
                        run.status,
                        WorkflowRunStatus::Active
                            | WorkflowRunStatus::Paused
                            | WorkflowRunStatus::BudgetLimited
                    ) || run.outbox_pending
                })
            {
                return Err("Finish or explicitly cancel active/pending workflows before changing sandbox authority".into());
            }
        }
        Ok(Some(workflows))
    }

    /// Refuses a sandbox action while a tab works, blocks it, or holds unreconciled mutations.
    fn sandbox_action_free(
        &self,
        transition: bool,
        transfer_owner: Option<usize>,
    ) -> Result<(), String> {
        self.sandbox_work_idle()?;
        for (index, runtime) in self.sessions.iter().enumerate() {
            if let Some(reason) = if transfer_owner == Some(index) {
                runtime.app.transfer_start_blocker()
            } else {
                runtime.app.sandbox_action_blocker(transition)
            } {
                return Err(reason.into());
            }
            if let Some(binding) = runtime.app.state.session.workspace_binding()
                && RemoteOperationJournal::open(&self.ctx.storage)
                    .map_err(|error| error.to_string())?
                    .list_pending(binding)
                    .map_err(|error| error.to_string())?
                    .iter()
                    .any(|record| record.reachable_from(binding))
            {
                return Err("Reconcile pending Workcell mutations before a sandbox action".into());
            }
        }
        Ok(())
    }

    /// Whether every tab is stored as it stands, starting their saves when none are under way.
    fn tabs_stored(&mut self) -> Landing {
        let saves = self
            .tab_saves
            .get_or_insert_with(|| TabSaves::start(&mut self.sessions, AGENT_SHUTDOWN_TIMEOUT));
        match saves.poll(&mut self.sessions) {
            Some(Landing::Waiting) => Landing::Waiting,
            Some(landed) => {
                self.tab_saves = None;
                landed
            }
            None => {
                self.tab_saves = None;
                Landing::Waiting
            }
        }
    }

    /// Lets go of the tab saves no workspace change asked after since the last call.
    fn drop_unasked_tab_saves(&mut self) {
        if self.tab_saves.as_ref().is_some_and(|saves| !saves.asked()) {
            self.tab_saves = None;
        }
        if let Some(saves) = &mut self.tab_saves {
            saves.unask();
        }
    }

    /// Lets go of the reservation no sandbox action asked after since the last call.
    fn drop_unasked_reservation(&mut self) {
        if let Some(reserving) = &mut self.sandbox_reserving
            && !mem::take(&mut reserving.asked)
        {
            self.sandbox_reserving = None;
        }
    }

    fn poll_sandbox_actions(&mut self) -> Dirty {
        if let Err(disabled) = self.ctx.config.features.require(Feature::Sandboxes) {
            return Dirty::any(
                self.sessions
                    .iter_mut()
                    .map(|runtime| runtime.app.refuse_sandbox_work(&disabled)),
            );
        }
        self.release_settled_sandbox_reservations();
        let mut dirty = Dirty::NO;
        for index in 0..self.sessions.len() {
            if self.sessions[index].app.sandbox_live.transfer.is_some()
                && self.sessions[index]
                    .app
                    .sandbox_live
                    .transfer_queued
                    .as_ref()
                    .is_some_and(|(_, command)| {
                        matches!(
                            command,
                            crate::sandbox::transfer::TransferCommand::Open { .. }
                        )
                    })
            {
                continue;
            }
            if let Some((scope, command)) =
                self.sessions[index].app.sandbox_live.transfer_queued.take()
            {
                if !self.sessions[index].app.transfer_scope_current(&scope) {
                    self.sessions[index].app.transfer_failed(
                        "Attachment or transfer roots changed; compare again".into(),
                    );
                    continue;
                }
                let opening = matches!(
                    command,
                    crate::sandbox::transfer::TransferCommand::Open { .. }
                );
                // A reservation runs on the global executor, whose agent dispatchers block
                // that thread while they wait for a claim. So reserve first, then take the
                // claims and confirm quiescence again under them.
                let admitted = if opening {
                    self.sandbox_admission(false, Some(index))
                } else {
                    Ok(Some(Vec::new()))
                };
                let admitted = match admitted {
                    Ok(None) => {
                        self.sessions[index].app.sandbox_live.transfer_queued =
                            Some((scope, command));
                        continue;
                    }
                    Ok(Some(reservations)) => Ok(reservations),
                    Err(error) => Err(error),
                };
                let queues: Vec<_> = self
                    .sessions
                    .iter()
                    .map(|runtime| runtime.handles.queue.sender().clone())
                    .collect();
                let _claims: Vec<_> = queues.iter().map(|queue| queue.lock_dispatch()).collect();
                let admitted = admitted.and_then(|reservations| {
                    if opening {
                        self.sandbox_work_idle()?;
                    }
                    Ok(reservations)
                });
                match admitted {
                    Ok(reservations) => {
                        self.sessions[index].app.start_transfer(command);
                        if opening && self.sessions[index].app.sandbox_live.transfer.is_some() {
                            self.sandbox_workflows = reservations;
                        }
                    }
                    Err(error) => self.sessions[index].app.transfer_failed(error),
                }
                dirty = Dirty::YES;
            }
            if let Some(request) = self.sessions[index].app.sandbox_live.queued.take() {
                if let Some(control) = request.control() {
                    let result = caudra_sandbox::Controller::new(&self.ctx.storage)
                        .and_then(|controller| controller.store().get(&control.name));
                    match result {
                        Ok(record)
                            if self.sessions[index]
                                .app
                                .state
                                .session
                                .workspace_binding()
                                .and_then(StoredWorkspaceBinding::sandbox_record)
                                == Some(record.id) =>
                        {
                            let other_holder =
                                self.sessions.iter().enumerate().any(|(other, runtime)| {
                                    other != index
                                        && runtime
                                            .app
                                            .state
                                            .session
                                            .workspace_binding()
                                            .and_then(StoredWorkspaceBinding::sandbox_record)
                                            == Some(record.id)
                                });
                            let admitted = if other_holder {
                                Err("Another tab holds this sandbox; close it before exclusive control".into())
                            } else {
                                self.sandbox_gate(true)
                            };
                            match admitted {
                                Ok(None) => {
                                    self.sessions[index].app.sandbox_live.queued = Some(request);
                                }
                                Ok(Some(workflows)) => {
                                    self.sandbox_workflows = workflows;
                                    self.sandbox_control = Some(control);
                                    return Dirty::YES;
                                }
                                Err(error) => self.sessions[index].app.sandbox_failed(error),
                            }
                            continue;
                        }
                        Err(error) => {
                            self.sessions[index].app.sandbox_failed(error.to_string());
                            continue;
                        }
                        Ok(record) => {
                            let other_holder = self.sessions.iter().any(|runtime| {
                                runtime
                                    .app
                                    .state
                                    .session
                                    .workspace_binding()
                                    .and_then(StoredWorkspaceBinding::sandbox_record)
                                    == Some(record.id)
                            });
                            let blocker = if other_holder {
                                Some("Another tab holds this sandbox; control it from that tab")
                            } else {
                                self.sessions[index].app.sandbox_detached_action_blocker()
                            };
                            if let Some(reason) = blocker {
                                self.sessions[index].app.sandbox_failed(reason.into());
                            } else {
                                self.sessions[index].app.start_sandbox_live(*request);
                            }
                            dirty = Dirty::YES;
                            continue;
                        }
                    }
                }
                let transition = matches!(
                    request.operation,
                    LiveOperation::Attach { .. } | LiveOperation::Borrow { .. }
                );
                let readonly = matches!(
                    request.operation,
                    LiveOperation::Doctor { .. }
                        | LiveOperation::Reconcile { .. }
                        | LiveOperation::Credential { .. }
                );
                let admitted = if readonly {
                    Ok(Some(Vec::new()))
                } else {
                    self.sandbox_gate(transition)
                };
                match admitted {
                    Ok(None) => self.sessions[index].app.sandbox_live.queued = Some(request),
                    Ok(Some(workflows)) => {
                        if transition {
                            self.sandbox_workflows = workflows;
                        }
                        self.sessions[index].app.start_sandbox_live(*request);
                    }
                    Err(error) => self.sessions[index].app.sandbox_failed(error),
                }
                dirty = Dirty::YES;
            }
            if let Some(attachment) = self.sessions[index].app.sandbox_live.attachment.take() {
                let reserved = if self.sandbox_workflows.is_empty() {
                    self.sandbox_gate(true)
                } else if self.sessions.iter().all(SessionRuntime::quiescent) {
                    Ok(Some(std::mem::take(&mut self.sandbox_workflows)))
                } else {
                    self.sandbox_workflows.clear();
                    Err(CWD_BUSY_ERR.into())
                };
                match reserved {
                    Ok(None) => self.sessions[index].app.sandbox_live.attachment = Some(attachment),
                    Ok(Some(workflows)) => {
                        self.sandbox_workflows = workflows;
                        self.sandbox = Some(attachment);
                    }
                    Err(error) => self.sessions[index].app.sandbox_failed(error),
                }
                dirty = Dirty::YES;
            }
        }
        self.release_settled_sandbox_reservations();
        dirty
    }

    fn release_settled_sandbox_reservations(&mut self) {
        if self.sandbox.is_none()
            && self.sandbox_control.is_none()
            && SessionTransition::release_settled(
                &mut self.sandbox_workflows,
                self.sessions.iter().map(|runtime| &*runtime.app),
            )
        {
            for runtime in &self.sessions {
                runtime.handles.queue.sender().wake_dispatch();
            }
        }
    }

    /// Keep the switch pointed at the theme actually in use. Picking from
    /// `/theme` re-points it at that theme's pair, or turns it off when the
    /// new theme has no light half. Previewing does not count: the picker
    /// only names a theme once the choice is committed.
    fn sync_auto_theme(&mut self) {
        let current = theme::current_theme_name();
        if self
            .auto_theme
            .as_ref()
            .is_some_and(|auto| auto.theme_name() == current)
        {
            return;
        }
        match (self.auto_theme.as_mut(), theme::pair_for(&current)) {
            (Some(auto), Some(pair)) => auto.retarget(pair, &current),
            (None, Some(pair)) => self.auto_theme = Some(AutoSwitch::adopt(pair, &current)),
            (_, None) => self.auto_theme = None,
        }
    }

    /// Re-ask the terminal for its appearance so a session left open across a
    /// light/dark switch follows it.
    ///
    /// The explicit query is answered through the input reader. The background
    /// probe reads the tty directly, so it parks the input reader first and
    /// waits for a lull: bytes arriving mid-probe would be consumed instead of
    /// delivered as keystrokes.
    fn poll_appearance(&mut self) -> Dirty {
        let Some(auto) = self.auto_theme.as_mut() else {
            return Dirty::NO;
        };
        if !auto.due(Instant::now()) {
            return Dirty::NO;
        }
        if auto.uses_explicit() {
            auto.request_explicit();
            return Dirty::NO;
        }
        if !self.input.receiver().is_empty() {
            auto.defer();
            return Dirty::NO;
        }
        let observed = {
            let _pause = match self.input.try_pause() {
                Ok(pause) => pause,
                Err(error) => {
                    warn!(%error, "terminal appearance probe deferred");
                    auto.defer();
                    return Dirty::NO;
                }
            };
            appearance::detect()
        };
        auto.observe(observed)
    }

    fn handle_agent(&mut self, idx: usize, envelope: Box<caudra_agent::Envelope>) {
        if let Some(actions) = self.sessions[idx].handle_agent(envelope) {
            self.dispatch(idx, actions);
        }
    }

    fn drain_channels(&mut self) -> Result<Dirty> {
        let mut dirty = Dirty::NO;
        // Leftovers beyond the budget are picked up right after the next draw.
        for _ in 0..DRAIN_BUDGET {
            match self.next_wake(Duration::ZERO) {
                Some(wake) => {
                    self.handle_wake(wake)?;
                    dirty = Dirty::YES;
                    if self.relocation.is_some() {
                        return Ok(dirty);
                    }
                }
                None => break,
            }
        }
        for index in 0..self.sessions.len() {
            if self.sessions[index].stepping() {
                continue;
            }
            let lagging = self.sessions[index].app.lagging_events;
            if let Some(actions) = self.sessions[index].follow_events() {
                self.dispatch(index, actions);
                dirty = Dirty::YES;
            }
            dirty |= Dirty::from(lagging != self.sessions[index].app.lagging_events);
        }

        if self.models_discovered.try_recv().is_ok() {
            self.refresh_model_slots();
        }
        for rt in self.sessions.iter_mut().filter(|rt| !rt.stepping()) {
            let slot = rt.handles.model_slot.load();
            if rt.app.state.session.model != slot.model.spec()
                || rt.app.state.model.context_window != slot.model.context_window
            {
                rt.app.update_model(&slot.model);
                dirty = Dirty::YES;
            }
        }

        dirty |= self.advance_releases();
        dirty |= self.advance_vacates();
        dirty |= self.advance_local_removal();
        // `emit_focus_change` and `emit_status_changes` only fire Lua
        // autocmds. Anything a handler does comes back as a `UiAction` on the
        // next wake, which repaints then.
        self.emit_focus_change();
        dirty |= self.sync_peers();
        dirty |= self.offer_attach_completions();
        dirty |= self.sync_peer_work();
        for runtime in &mut self.sessions {
            dirty |= Dirty::from(runtime.app.observe_terminal_saves());
            runtime.commit_selection();
        }
        let storing = self.tab_saves.is_some();
        for runtime in &self.sessions {
            runtime
                .handles
                .allow_next_turn(!storing && runtime.next_turn_ready());
            runtime.handles.allow_automatic_runs(&runtime.app);
            runtime.handles.refuse_submissions(&runtime.app);
        }
        for runtime in &mut self.sessions {
            dirty |= runtime.sync_adopted_selection();
            runtime.request_settled_adoption();
        }
        dirty |= self.restore_interruptions();
        self.reattach_dropped();
        self.sync_automations();
        self.sync_config_watches();
        self.emit_status_changes();
        self.publish_live_sessions();
        dirty |= self.emit_task_changes();
        self.emit_pane_signals();
        self.report_presences();
        // An `exit_on_done` exit waits on `QueueDrained`; a dead agent loop
        // can never send it, so fail instead of hanging forever.
        if let Some(runtime) = self.sessions.iter().find(|rt| {
            rt.app.exit_request != ExitRequest::None
                && rt.notifications.waiting_for_drain()
                && rt.handles.is_finished()
                && rt.handles.agent_rx.is_empty()
        }) {
            return Err(eyre!(
                "agent for session {} stopped before queue drain",
                runtime.id()
            ));
        }
        Ok(dirty)
    }

    fn handle_ui_action(&mut self, action: UiAction) {
        if crate::sandbox::transfer::active() {
            let message = "Cancel Transfer and await cleanup before editing sessions";
            match &action {
                UiAction::OpenEditor { reply_tx, .. } => {
                    let _ = reply_tx.send(-1);
                    return;
                }
                UiAction::Session {
                    req: SessionRequest::Focus { .. },
                    ..
                } => self.cancel_transfers(),
                UiAction::Session { reply_tx, .. }
                | UiAction::Model { reply_tx, .. }
                | UiAction::Task { reply_tx, .. } => {
                    let _ = reply_tx.send(Err(message.into()));
                    return;
                }
                UiAction::RunCommand { reply_tx, .. } => {
                    let _ = reply_tx.send(Err(message.into()));
                    return;
                }
                UiAction::OpenWorkbench { .. }
                | UiAction::OpenWin { .. }
                | UiAction::Builtin(_) => {
                    self.focused_app().flash(message.into());
                    return;
                }
                _ => {}
            }
        }
        match action {
            UiAction::Flash(msg) => {
                self.focused_app().flash(msg);
            }
            UiAction::SetWindowTitle(title) => {
                self.pane_signals.yield_window_title();
                if let Err(error) = terminal::set_window_title(&title) {
                    warn!(%error, "failed to set window title");
                }
            }
            UiAction::OpenEditor { path, reply_tx } => {
                let code = self.open_editor(&path);
                let _ = reply_tx.send(code);
            }
            UiAction::OpenWorkbench { path, line } => {
                self.focused_app()
                    .open_workbench_file(&path, line.map(|line| line..=line));
            }
            UiAction::OpenWin {
                buf,
                config,
                focus,
                event_tx,
                cmd_rx,
            } => {
                let app = self.focused_app();
                app.float_mgr.open(buf, config, focus, event_tx, cmd_rx);
                if focus {
                    app.transition_plan(crate::app::mode::PlanTrigger::InteractivePrompt);
                }
            }
            UiAction::Session { req, reply_tx } => {
                self.handle_session_request(req, reply_tx);
            }
            UiAction::Model { req, reply_tx } => {
                let _ = reply_tx.send(self.handle_model_request(req));
            }
            UiAction::Task { req, reply_tx } => {
                let _ = reply_tx.send(self.handle_task_request(req));
            }
            UiAction::WinSaveView { reply_tx } => {
                let _ = reply_tx.send(self.focused_app().win_view());
            }
            UiAction::WinRestView { scroll_top } => {
                self.focused_app().set_scroll_top(scroll_top);
            }
            UiAction::Builtin(action) => {
                let actions = self.focused_app().run_builtin(action);
                self.dispatch(self.focused, actions);
            }
            UiAction::RunCommand {
                cmdline,
                depth,
                reply_tx,
            } => {
                // Answer before dispatching: the caller only waits on the name
                // resolving, and dispatch may take a while (or exit the app).
                match self.focused_app().run_cmdline(&cmdline, depth) {
                    Ok(actions) => {
                        let _ = reply_tx.send(Ok(()));
                        self.dispatch(self.focused, actions);
                    }
                    Err(e) => {
                        let _ = reply_tx.send(Err(e));
                    }
                }
            }
        }
    }

    /// `caudra.ui.open_editor`, the one caller left that wants `$EDITOR`.
    /// Exits with the editor's status code; `-1` (flashed on the focused
    /// session) when the editor could not be launched.
    fn open_editor(&mut self, path: &std::path::Path) -> i32 {
        self.loading.close();
        let result = {
            let _pause = self.input.pause();
            terminal::open_in_editor(path, self.terminal)
        };
        self.terminal_focused = false;
        self.pane_signals.invalidate();
        match result {
            Ok(code) => code,
            Err(e) => {
                self.focused_app().flash(e);
                -1
            }
        }
    }

    fn emit_status_changes(&mut self) {
        let mut background = Vec::new();
        let handle = &self.ctx.lua_event_handle;
        for (i, rt) in self.sessions.iter_mut().enumerate() {
            let status = rt.display_status();
            if status == rt.last_status {
                continue;
            }
            let previous = std::mem::replace(&mut rt.last_status, status);
            let focused = i == self.focused;
            if !focused {
                background.push((rt.app.state.session.title.clone(), previous, status));
            }
            handle.fire_session_autocmd(
                "SessionStatusChanged",
                json!({
                    "session_id": rt.id(),
                    "title": rt.app.state.session.title,
                    "status": status.as_str(),
                    "focused": focused,
                }),
                rt.app.local_directory(),
            );
        }
        // A session you cannot see has no other way to say it wants you, so
        // the news lands on whichever one you are looking at.
        for (title, previous, status) in background {
            if let Some(flash) = background_flash(&title, previous, status) {
                self.focused_app().flash(flash);
            }
        }
    }

    /// One diff per frame covers every path that finishes, cancels or errors a
    /// chat, so none of them has to remember to fire an event. An open
    /// `/tasks` picker is refreshed off the same diff, so a subagent that
    /// starts or ends shows up there without polling.
    fn emit_task_changes(&mut self) -> Dirty {
        let handle = &self.ctx.lua_event_handle;
        let mut dirty = Dirty::NO;
        for rt in &mut self.sessions {
            dirty |= rt.app.reconcile_tasks();
            let session_id = rt.app.state.session.id;
            let directory = rt.app.local_directory();
            diff_task_states(&mut rt.last_tasks, rt.app.task_states(), |task| {
                handle.fire_session_autocmd(
                    "TaskStatusChanged",
                    json!({
                        "session_id": session_id,
                        "id": task.id,
                        "name": task.name,
                        "status": task.status,
                    }),
                    directory.clone(),
                );
            });
        }
        dirty | self.focused_app().refresh_task_picker()
    }

    fn pane_status(&self) -> PaneStatus {
        pane::aggregate(self.sessions.iter().map(SessionRuntime::pane_status))
    }

    /// Titles the window, reports the pane's status to whichever host
    /// receives it, then raises the alerts that are due. All are written here,
    /// between frames, so no sequence lands inside one the UI is drawing.
    fn emit_pane_signals(&mut self) {
        self.pane_signals
            .show_session_title(&self.sessions[self.focused].app.state.session.title);
        if self.pane_signals.reports_status() {
            let (resume, metadata) = self.pane_report();
            let status = PaneStatus {
                resume,
                ..self.pane_status()
            };
            self.pane_signals.report(status, metadata);
        }
        if !self.pane_signals.alerts_notices() {
            return;
        }
        let alerts_turns = self.pane_signals.alerts_turns();
        let mut selected = None;
        for rt in &mut self.sessions {
            if let Some(notice) = rt.app.take_autopilot_notice() {
                rt.notifications.pending_notice = Some(notice);
            }
            let candidate = if alerts_turns {
                rt.notifications.reconcile(
                    rt.app.attention(),
                    rt.last_status,
                    rt.handles.queue.sender().is_empty(),
                    self.terminal_focused,
                )
            } else {
                rt.notifications.reconcile_notices(self.terminal_focused)
            };
            selected = select_notification(selected, candidate);
        }
        let Some(notification) = selected else {
            return;
        };
        let message = notification.message();
        if matches!(notification, Notification::AutomationNotice { .. }) {
            self.pane_signals.alert_notice(&message);
        } else {
            self.pane_signals.alert_turn(&message);
        }
    }

    /// Republished only on a real change: the picker watches this slot by
    /// pointer, so a fresh `Arc` every frame would rebuild its rows for
    /// nothing.
    fn publish_live_sessions(&self) {
        let rows: Vec<SessionRow> = self
            .sessions
            .iter()
            .enumerate()
            .map(|(i, rt)| SessionRow {
                id: rt.id(),
                title: rt.app.state.session.title.clone(),
                updated_at: rt.app.state.session.updated_at,
                activity: Some(rt.display_status().activity()),
                focused: i == self.focused,
                checkout: None,
                arrangement: SessionArrangement::default(),
            })
            .collect();
        if self.ctx.live_sessions.load().as_slice() != rows {
            self.ctx.live_sessions.store(Arc::new(rows));
        }
    }

    fn emit_focus_change(&mut self) {
        let id = self.sessions[self.focused].id();
        if self.last_focused == Some(id) {
            return;
        }
        // The pickers only ever list the focused session, so a session switch
        // closes them rather than leaving ids from elsewhere on screen.
        self.focused_app().task_picker.close();
        self.focused_app().shell_modal.close();
        self.focused_app().request_pattern_suggestions();
        let mut data = json!({ "session_id": id });
        if let Some(previous) = self.last_focused {
            data["previous_session_id"] = json!(previous.to_string());
        }
        self.last_focused = Some(id);
        self.ctx
            .lua_event_handle
            .fire_autocmd("SessionFocusChanged", data);
    }

    /// Lets each session's automations see this tick, and a settled session start the turn its
    /// next `next` delivery asks for.
    fn sync_automations(&mut self) {
        for runtime in &mut self.sessions {
            runtime.sync_automations();
        }
    }

    /// Shows what each session's reopening found cut off. Under `auto` the session resumes it
    /// on its own.
    fn restore_interruptions(&mut self) -> Dirty {
        let mut dirty = Dirty::NO;
        let configured = self.ctx.config.resume_interrupted;
        let max_age_hours = self.ctx.config.resume_max_age_hours;
        for runtime in &mut self.sessions {
            if runtime
                .handles
                .restore_interruption(&mut runtime.app, configured, max_age_hours)
            {
                dirty = Dirty::YES;
            }
        }
        dirty
    }

    /// `List` replies from a background task (the scan can be slow); every
    /// other request is answered synchronously by the event loop, which owns
    /// the live runtimes.
    fn handle_session_request(&mut self, req: SessionRequest, reply_tx: flume::Sender<UiReply>) {
        if self.relocation.is_some() {
            let _ = reply_tx.send(Err(RELOCATION_ADMISSION_ERR.into()));
            return;
        }
        match req {
            SessionRequest::List { cwd } => {
                let storage = self.ctx.storage.clone();
                smol::unblock(move || {
                    let reply = AppSession::list(&cwd.to_string_lossy(), &storage)
                        .map_err(|e| e.to_string())
                        .and_then(|list| serde_json::to_value(list).map_err(|e| e.to_string()));
                    let _ = reply_tx.send(reply);
                })
                .detach();
            }
            // Deletes run on the storage writer thread after any queued
            // flushes, so the loop never blocks on disk and a queued save
            // cannot resurrect the files.
            SessionRequest::Delete { id } => {
                let lease = match parse_session_id(&id)
                    .and_then(|id| self.release_for_delete(id).map(|lease| (id, lease)))
                {
                    Ok(pair) => pair,
                    Err(error) => {
                        let _ = reply_tx.send(Err(error));
                        return;
                    }
                };
                let (id, lease) = lease;
                self.ctx.storage_writer.delete(id, move |res| {
                    let _lease = lease;
                    let reply = match res {
                        Ok(()) | Err(SessionError::Storage(StorageError::NotFound(_))) => {
                            Ok(json!(true))
                        }
                        Err(e) => Err(e.to_string()),
                    };
                    let _ = reply_tx.send(reply);
                });
            }
            SessionRequest::Live => {
                let list: Vec<_> = self
                    .sessions
                    .iter()
                    .enumerate()
                    .map(|(i, rt)| {
                        json!({
                            "id": rt.id(),
                            "title": rt.app.state.session.title,
                            "status": SessionStatus::of(&rt.app).as_str(),
                            "updated_at": rt.app.state.session.updated_at,
                            "focused": i == self.focused,
                        })
                    })
                    .collect();
                let _ = reply_tx.send(Ok(json!(list)));
            }
            SessionRequest::Current => {
                let _ = reply_tx.send(Ok(json!(self.sessions[self.focused].id())));
            }
            SessionRequest::New { prompt, focus, cwd } => {
                if let Err(error) = self.admit_new_session(&cwd) {
                    let _ = reply_tx.send(Err(error));
                    return;
                }
                let session = {
                    let slot = self.ctx.model_slot.load();
                    AppSession::new(&slot.model.spec(), &cwd.to_string_lossy())
                };
                let lease = match SessionLease::acquire(&self.ctx.storage, session.id) {
                    Ok(lease) => Arc::new(lease),
                    Err(error) => {
                        let _ = reply_tx.send(Err(error.to_string()));
                        return;
                    }
                };
                let runtime = match self.ctx.spawn_runtime(
                    SessionTab {
                        session,
                        lease,
                        link_private: false,
                        cursor: None,
                        stopping: None,
                    },
                    Vec::new(),
                    LoadProgress::SILENT,
                ) {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = reply_tx.send(Err(error));
                        return;
                    }
                };
                let idx = self.push_runtime(runtime);
                let id = self.sessions[idx].id();
                caudra_otel::emit::session_started(
                    caudra_otel::emit::START_FRESH,
                    Some(&id.to_string()),
                );
                if let Some(prompt) = prompt {
                    let _ = self.submit_text(idx, prompt, caudra_agent::PromptAdmission::Queue);
                }
                if focus {
                    self.focused = idx;
                }
                let _ = reply_tx.send(Ok(json!(id)));
            }
            SessionRequest::Prompt {
                id,
                text,
                admission,
            } => {
                let idx = match id {
                    None => Ok(self.focused),
                    Some(id) => parse_session_id(&id).and_then(|id| {
                        self.position(id)
                            .ok_or_else(|| format!("{NOT_LIVE_ERR}: {id}"))
                    }),
                };
                let _ = reply_tx.send(idx.and_then(|idx| self.submit_text(idx, text, admission)));
            }
            SessionRequest::Focus { id } => match parse_session_id(&id) {
                Ok(id) => self.focus_session(id, Asker::Reply(reply_tx), None),
                Err(error) => {
                    let _ = reply_tx.send(Err(error));
                }
            },
            SessionRequest::SetTitle { id, title } => match parse_session_id(&id) {
                Ok(id) => self.set_session_title(id, &title, Asker::Reply(reply_tx)),
                Err(error) => {
                    let _ = reply_tx.send(Err(error));
                }
            },
        }
    }

    /// Clears the way for a delete: a live session is torn down first, a
    /// stored one is claimed by lease. The lease must outlive the erase, or
    /// another process could reopen the session halfway through it.
    fn release_for_delete(&mut self, id: SessionId) -> Result<Arc<SessionLease>, String> {
        let Some(i) = self.position(id) else {
            self.ctx.releases.settle(id);
            return SessionLease::acquire(&self.ctx.storage, id)
                .map(Arc::new)
                .map_err(|error| error.to_string());
        };
        if i == self.focused {
            return Err(DELETE_FOCUSED_ERR.into());
        }
        if !self.sessions[i].quiescent() {
            return Err(DELETE_BUSY_ERR.into());
        }
        let SessionRuntime { handles, lease, .. } = self.remove_runtime(i);
        handles.cancel();
        Ok(lease)
    }

    /// Clears the way for deleting the focused session: a fresh session takes
    /// its place first, so the retiring one's automations and workflows stop
    /// before its rows go. The returned lease keeps it claimed meanwhile.
    fn replace_focused_for_delete(&mut self) -> Result<Arc<SessionLease>, String> {
        let focused = &self.sessions[self.focused];
        if !focused.quiescent() {
            return Err(DELETE_BUSY_ERR.into());
        }
        let lease = Arc::clone(&focused.lease);
        self.reset_in_place(self.focused, App::prepare_session_reset)?;
        Ok(lease)
    }

    /// Erases on the storage writer thread after any queued flushes, so the
    /// loop never blocks on disk and a queued save cannot resurrect the rows.
    fn erase_session(&self, id: SessionId, lease: Arc<SessionLease>) {
        self.ctx.storage_writer.delete(id, move |res| {
            let _lease = lease;
            if let Err(error) = res {
                tracing::error!(%error, %id, "failed to delete session");
            }
        });
    }

    /// A live session is retitled in memory and saved on its own schedule; a
    /// stored one is loaded, retitled, and written back under a lease, off the
    /// loop, and `asker` hears how it went once it lands.
    fn set_session_title(&mut self, id: SessionId, title: &str, asker: Asker) {
        if let Some(i) = self.position(id) {
            let retitled = self.retitled_tx.clone();
            self.apply_own_then(
                i,
                |reply| ControlRequest::SetTitle {
                    title: title.to_owned(),
                    reply,
                },
                move |_, named| {
                    let outcome = named.map_err(|error| error.to_string());
                    let _ = retitled.send(Retitled { asker, outcome });
                },
            );
            return;
        }
        let title = normalize_title(title);
        let storage = self.ctx.storage.clone();
        let writer = Arc::clone(&self.ctx.storage_writer);
        let retitled = self.retitled_tx.clone();
        self.ctx.releases.lease_off_loop(id, move || {
            let outcome = retitle_stored(&storage, &writer, id, title);
            let _ = retitled.send(Retitled { asker, outcome });
        });
    }

    fn answer(&mut self, asker: Asker, outcome: Result<(), String>) {
        match (asker, outcome) {
            (Asker::Reply(reply), outcome) => {
                let _ = reply.send(outcome.map(|()| json!(true)));
            }
            (Asker::Tab(_), Ok(())) => {}
            (Asker::Tab(tab), Err(error)) => self.flash_tab(tab, error),
        }
    }

    /// Flashes on tab `tab`, or on the focused one once it closed or when none is named.
    fn flash_tab(&mut self, tab: Option<SessionId>, message: String) {
        let index = tab.and_then(|id| self.position(id)).unwrap_or(self.focused);
        self.sessions[index].app.flash(message);
    }

    /// The prompt that opened the session, which is what a title is about. A
    /// live session answers from memory; a stored one is read under a lease
    /// off the loop, the way [`retitle_stored`] writes one back, and comes
    /// back as [`Wake::OpeningPrompt`].
    fn read_opening_prompt(&mut self, id: SessionId, tab: SessionId) {
        if let Some(i) = self.position(id) {
            let prompt = opening_prompt(self.sessions[i].app.state.session.messages());
            self.name_session(OpeningPrompt { id, tab, prompt });
            return;
        }
        let storage = self.ctx.storage.clone();
        let opening = self.opening_tx.clone();
        self.ctx.releases.lease_off_loop(id, move || {
            let prompt = stored_opening_prompt(&storage, id);
            let _ = opening.send(OpeningPrompt { id, tab, prompt });
        });
    }

    /// Tells the tab that asked, or the focused one once it closed.
    fn name_session(&mut self, OpeningPrompt { id, tab, prompt }: OpeningPrompt) {
        match prompt {
            Ok(prompt) => {
                self.spawn_title(id, prompt);
                self.flash_tab(Some(tab), NAMING_SESSION.into());
            }
            Err(error) => self.flash_tab(Some(tab), error),
        }
    }

    /// Detached, because a title takes a network round trip and the picker
    /// stays usable while it runs. The result comes back as [`Wake::Title`].
    fn spawn_title(&self, id: SessionId, prompt: String) {
        let slot = self.ctx.model_slot.load_full();
        let timeouts = self.ctx.timeouts;
        let model_policy = Arc::clone(&self.ctx.model_policy);
        let title_tx = self.title_tx.clone();
        // A token nothing can fire, not a fresh pair: `CancelTrigger` cancels
        // on drop, so a trigger left behind here would kill the request before
        // it left the ground. The request's own timeout bounds it.
        let cancel = CancelToken::none();
        smol::spawn(async move {
            let result = caudra_agent::agent::title::for_prompt(
                &slot.provider,
                &slot.model,
                timeouts,
                &model_policy,
                &prompt,
                &cancel,
            )
            .await
            .map_err(|error| error.user_message())
            .and_then(|(_, outcome)| outcome.title.ok_or_else(|| NO_TITLE_ERR.to_owned()));
            let _ = title_tx.send(GeneratedTitle { id, result });
        })
        .detach();
    }

    /// Detached, because resolving a bound delegate model may read the
    /// catalog and credentials. The result comes back as [`Wake::Caveats`].
    fn check_autopilots(&mut self) {
        for rt in &mut self.sessions {
            let app = &mut rt.app;
            if !app.take_autopilot_check() {
                continue;
            }
            let id = app.state.session.id;
            let autopilot = app.state.autopilot.clone();
            let decisions = app.permissions.decisions();
            let chat_model = Arc::new(app.state.model.clone());
            let policy = Arc::clone(&self.ctx.model_policy);
            let caveat_tx = self.caveat_tx.clone();
            smol::spawn(async move {
                let mut events = Vec::new();
                if let Some(caveats) =
                    autopilot_caveats(&autopilot, decisions, chat_model, policy).await
                {
                    caveats.announce(&autopilot, |event| events.push(event));
                }
                if !events.is_empty() {
                    let _ = caveat_tx.send(AutopilotCaveats { id, events });
                }
            })
            .detach();
        }
    }

    fn apply_generated_title(&mut self, id: SessionId, result: Result<String, String>) {
        match result {
            Ok(title) => self.set_session_title(id, &title, Asker::Tab(None)),
            Err(error) => self.focused_app().flash(error),
        }
    }

    /// Lua acts on the focused session, the same target the model picker and
    /// `/thinking` write to.
    fn handle_model_request(&mut self, req: ModelRequest) -> UiReply {
        match req {
            ModelRequest::Get => Ok(self.focused_app().model_state()),
            ModelRequest::Available => {
                let available = self.ctx.available_models.load();
                Ok(json!(
                    available.as_deref().map(Vec::as_slice).unwrap_or(&[])
                ))
            }
            ModelRequest::Set {
                spec,
                thinking,
                fast,
            } => {
                if let Some(spec) = spec {
                    self.change_model(&spec)?;
                }
                let app = self.focused_app();
                if let Some(thinking) = thinking {
                    app.set_thinking(&thinking)?;
                }
                if let Some(fast) = fast {
                    app.set_fast(fast)?;
                }
                Ok(app.model_state())
            }
        }
    }

    fn handle_task_request(&mut self, req: TaskRequest) -> UiReply {
        match req {
            TaskRequest::List => Ok(json!(self.focused_app().tasks())),
            TaskRequest::Focus { id } => self.focused_app().focus_task(&id).map(|()| json!(true)),
        }
    }

    fn submit_text(
        &mut self,
        idx: usize,
        text: String,
        admission: caudra_agent::PromptAdmission,
    ) -> UiReply {
        let msg = QueuedMessage {
            text,
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        };
        match self
            .apply_own(idx, |reply| {
                ControlRequest::Queue(QueueRequest::Submit {
                    prompt: QueuePrompt::Draft(msg),
                    admission,
                    controller: None,
                    plan_choice: None,
                    reply,
                })
            })
            .map_err(|error| error.to_string())?
            .outcome
        {
            QueueOutcome::Started { .. } => Ok(json!("started")),
            QueueOutcome::Queued(_) => Ok(json!("queued")),
            QueueOutcome::Steered(_) => Ok(json!("steered")),
            QueueOutcome::Replaced { .. } => Ok(json!("replacing")),
            QueueOutcome::Refused(reason) => Err(refusal_text(reason)),
        }
    }

    fn position(&self, id: SessionId) -> Option<usize> {
        self.sessions.iter().position(|rt| rt.id() == id)
    }

    /// Opens a fork a controller across a link asked of a tab, as the tab opens its own. While
    /// the TUI is linked, the controller hears once the hubs serve the fork, so it can open it.
    fn adopt_fork(
        &mut self,
        ForkAdoption {
            session,
            fork,
            reply,
        }: ForkAdoption,
    ) {
        let Some(index) = self.position(session) else {
            let _ = reply.send(Err(TAB_CLOSED.to_owned()));
            return;
        };
        if self.linked.is_some() {
            return self.open_fork(index, fork, Some(reply));
        }
        let fork_id = fork.session.id;
        self.open_fork(index, fork, None);
        let _ = reply.send(Ok(fork_id));
    }

    /// Starts the plan a controller across a link asked a tab to implement in a session of its
    /// own, as the tab's own Clear and implement does beside a busy session, never above the
    /// link's cap. The tab's session keeps running either way.
    fn implement_for_link(
        &mut self,
        PlanAdoption {
            session,
            handoff,
            reply,
        }: PlanAdoption,
    ) {
        let Some(index) = self.position(session) else {
            let _ = reply.send(Err(TAB_CLOSED.to_owned()));
            return;
        };
        let mut tab = match self.ctx.plan_tab(&self.sessions[index].app) {
            Ok(tab) => tab,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        let mode = handoff.permission_mode(self.ctx.permissions.mode());
        tab.session.meta.permission_mode = Some(mode);
        let HostPlanHandoff {
            input,
            plan:
                PlanImplementation {
                    target,
                    content,
                    header,
                },
            ..
        } = handoff;
        let then = OpenThen::Plan {
            source: session,
            handoff: Box::new(PlanHandoff {
                input,
                source: plan_source(&target),
                content,
                header,
                target,
            }),
            started: Some(reply),
        };
        self.open_tab(tab, then, Vec::new(), LoadingScreen::idle());
    }

    /// Opens the fork of the session at `idx` in a tab, or in the terminal host's when it has
    /// one. A fork a controller across a link asked for tells `adopted` its session once the
    /// controller can reach it.
    fn open_fork(&mut self, idx: usize, forked: ForkedSession, adopted: Option<AdoptedFork>) {
        let ForkedSession {
            mut session,
            lease,
            draft,
            warning,
        } = forked;
        if let Some(draft) = draft {
            install_fork_draft(&mut session, draft);
        }
        let id = session.id;
        let (tab, host_warning) = match self.fork_host(idx, &session) {
            Some(host) => match fork_tab::open_in_host_tab(
                host,
                &self.ctx.storage_writer,
                &self.ctx.storage,
                session,
                lease,
            ) {
                ForkLaunch::Elsewhere(notice) => {
                    if let Some(message) = fork_tab::joined([Some(notice), warning]) {
                        self.sessions[idx].app.flash(message);
                    }
                    caudra_otel::emit::session_started(
                        caudra_otel::emit::START_FORK,
                        Some(&id.to_string()),
                    );
                    if let Some(adopted) = adopted {
                        let _ = adopted.send(Ok(id));
                    }
                    return;
                }
                ForkLaunch::Here(tab, host_warning) => (*tab, Some(host_warning)),
            },
            None => (
                SessionTab {
                    session,
                    lease,
                    link_private: false,
                    cursor: None,
                    stopping: None,
                },
                None,
            ),
        };
        let loading = self.show_loading(&tab.session.title);
        let then = OpenThen::Fork {
            source: self.sessions[idx].id(),
            notice: fork_tab::joined([host_warning, warning]),
            adopted,
        };
        self.open_tab(tab, then, Vec::new(), loading);
    }

    fn remove_runtime(&mut self, idx: usize) -> SessionRuntime {
        remove_tab(&mut self.sessions, &mut self.focused, idx)
    }

    fn push_runtime(&mut self, mut rt: SessionRuntime) -> usize {
        rt.install_peer();
        rt.sync_link(self.linked.as_ref());
        self.sessions.push(rt);
        self.refresh_link_status();
        self.sessions.len() - 1
    }

    /// Focus a live session, or bring a stored one up: in place when the
    /// focused session is a blank idle one (nothing worth keeping), otherwise
    /// as a new runtime so the session you came from stays live. `asker`
    /// hears how it went, and `jump` is the hit to land on once it is focused.
    fn focus_session(&mut self, id: SessionId, asker: Asker, jump: Option<HistoryRef>) {
        let focus = Joined { asker, jump };
        if let Some(open) = self.pending_opens.iter_mut().find(|open| open.id == id) {
            return open.joined.push(focus);
        }
        match self.bring_up(id) {
            Ok(None) => self.focus_landed(id, focus),
            Ok(Some(FocusOpen {
                tab,
                loading,
                timing,
            })) => self.open_tab(tab, OpenThen::Focus(timing), vec![focus], loading),
            Err(error) => self.answer(focus.asker, Err(error)),
        }
    }

    /// Focuses session `id`, unless it needs a runtime of its own, which
    /// comes back to open.
    fn bring_up(&mut self, id: SessionId) -> Result<Option<FocusOpen>, String> {
        if crate::sandbox::transfer::active() && self.sessions[self.focused].id() != id {
            self.cancel_transfers();
            return Err(
                "Cancelling Transfer; retry switching sessions after cleanup completes".into(),
            );
        }
        if let Some(i) = self.position(id) {
            validate_session_focus(
                &self.sessions[i].app.state.session,
                self.sessions[i].app.workspace_session.as_ref(),
            )?;
            self.focused = i;
            return Ok(None);
        }
        let started = Instant::now();
        let mut phase_start = started;
        let mut lap = || {
            let elapsed = phase_start.elapsed().as_millis() as u64;
            phase_start = Instant::now();
            elapsed
        };
        // The title is unknown until the session is read.
        let loading = self.show_loading("");
        let progress = loading.progress();
        self.ctx.releases.settle(id);
        let lease = Arc::new(
            SessionLease::acquire(&self.ctx.storage, id)
                .map_err(|error| format!("Failed to open session: {error}"))?,
        );
        let lease_ms = lap();
        let (session, cursor) =
            open_app_session_with_cursor_reporting(id, &self.ctx.storage, progress)
                .map_err(|e| format!("Failed to load session: {e:#}"))?;
        let read_ms = lap();
        progress.session(0, 1, &session.title);
        // Both branches below end with this session in a tab the writer saves.
        self.ctx.storage_writer.adopt_cursor(cursor);
        if self.ctx.workspace_session.is_none() {
            validate_session_focus(&session, None)?;
        }
        let (profile_name, profile) = self.ctx.resolve_prompt_profile(&session)?;
        let focused = &mut self.sessions[self.focused];
        let reuses_tab = focused.quiescent()
            && !focused.app.has_content()
            && self.ctx.workspace_session.is_none()
            && same_directory(
                Path::new(&focused.app.state.session.cwd),
                Path::new(&session.cwd),
            );
        if reuses_tab {
            let model = focused.app.state.model.clone();
            let loaded = focused.replace_session(
                &self.ctx,
                |app| app.prepare_load(session, progress),
                |app, prepared| app.commit_load(prepared, &model, progress),
            )?;
            focused.app.state.system_prompt_profile_name = profile_name;
            focused.app.state.system_prompt_profile = profile;
            focused.app.state.system_prompt_profile_override =
                self.ctx.prompt_profile_override.is_some();
            let old_lease = mem::replace(&mut self.sessions[self.focused].lease, lease);
            self.loading = loading;
            log_session_opened(id, reuses_tab, lease_ms, read_ms, lap(), started);
            self.dispatch(self.focused, vec![Action::LoadSession(Box::new(loaded))]);
            self.sessions[self.focused].let_go_once_reopened(old_lease, &self.ctx);
            return Ok(None);
        }
        Ok(Some(FocusOpen {
            tab: SessionTab {
                session,
                lease,
                link_private: false,
                cursor: None,
                stopping: None,
            },
            loading,
            timing: OpenTiming {
                started,
                lease_ms,
                read_ms,
                read: phase_start,
            },
        }))
    }

    /// Tells `focus`'s asker session `id` is focused, then lands on its jump.
    fn focus_landed(&mut self, id: SessionId, Joined { asker, jump }: Joined) {
        self.answer(asker, Ok(()));
        let focused = &mut self.sessions[self.focused].app;
        if let Some(reference) = jump
            && focused.state.session.id == id
        {
            focused.jump_to_history(reference);
        }
    }

    /// Opens `tab` in a tab of its own, does what `then` says, and lands the
    /// `joined` focuses. A remote session waits for its round trips off the
    /// loop, behind every open asked before it, with `loading` up meanwhile.
    fn open_tab(
        &mut self,
        tab: SessionTab,
        then: OpenThen,
        joined: Vec<Joined>,
        loading: LoadingScreen,
    ) {
        let model = self.ctx.model_slot.load_full();
        let Some(workspace) = self.ctx.workspace_session.clone() else {
            let runtime = self
                .ctx
                .spawn_runtime_on(tab, model, Vec::new(), loading.progress());
            return self.opened(runtime, then, joined, loading);
        };
        let AdmittedTab {
            session,
            lease,
            started,
        } = match self.ctx.admit_tab(tab) {
            Ok(admitted) => admitted,
            Err(error) => return self.opened(Err(error), then, joined, loading),
        };
        self.pending_opens.push_back(PendingOpen {
            id: session.id,
            lease,
            started,
            model,
            then,
            joined,
            loading,
            resume: Some(Box::pin(resume_remote(
                session,
                workspace,
                self.ctx.config.features,
            ))),
        });
        self.resume_next();
    }

    /// Starts the round trips of the oldest remote open, unless they run.
    fn resume_next(&mut self) {
        let Some(resume) = self
            .pending_opens
            .front_mut()
            .and_then(|open| open.resume.take())
        else {
            return;
        };
        let resumed = self.resumed_tx.clone();
        smol::spawn(async move {
            let _ = resumed.send(Box::new(resume.await));
        })
        .detach();
    }

    /// Starts the runtime of the oldest remote open, whose round trips came
    /// back, and the round trips of the next one.
    fn finish_open(&mut self, resumed: Resumed) {
        let Some(PendingOpen {
            lease,
            started,
            model,
            then,
            joined,
            loading,
            ..
        }) = self.pending_opens.pop_front()
        else {
            return;
        };
        self.resume_next();
        let runtime = resumed.and_then(|(session, remote)| {
            self.ctx.finish_runtime(
                AdmittedTab {
                    session,
                    lease,
                    started,
                },
                Some(remote),
                model,
                Vec::new(),
                loading.progress(),
            )
        });
        self.opened(runtime, then, joined, loading);
    }

    /// Puts the runtime an open started in a tab of its own as `then` says,
    /// or tells whoever asked why it did not start, then lands the `joined`
    /// focuses or tells them why they cannot.
    fn opened(
        &mut self,
        runtime: Result<SessionRuntime, String>,
        then: OpenThen,
        joined: Vec<Joined>,
        loading: LoadingScreen,
    ) {
        let landed = match runtime {
            Ok(runtime) => self.place(runtime, then, loading),
            Err(error) => {
                drop(loading);
                self.refuse_open(then, error.clone());
                Err(error)
            }
        };
        for focus in joined {
            match &landed {
                Ok(id) => {
                    if let Some(index) = self.position(*id) {
                        self.focused = index;
                    }
                    self.focus_landed(*id, focus);
                }
                Err(error) => self.answer(focus.asker, Err(error.clone())),
            }
        }
    }

    /// Tells whoever `then` answers to that its tab did not open.
    fn refuse_open(&mut self, then: OpenThen, error: String) {
        match then {
            OpenThen::Focus(_) => {}
            OpenThen::Fork {
                source,
                adopted: Some(adopted),
                ..
            } => {
                let _ = adopted.send(Err(error.clone()));
                self.flash_tab(Some(source), error);
            }
            OpenThen::Plan {
                source,
                started: Some(started),
                ..
            } => {
                let _ = started.send(Err(error.clone()));
                self.flash_tab(Some(source), error);
            }
            OpenThen::Fork { source, .. }
            | OpenThen::Fresh { source, .. }
            | OpenThen::Plan { source, .. } => self.flash_tab(Some(source), error),
            OpenThen::LinkedFork(fork) => fork.refuse(error),
        }
    }

    /// Puts `runtime` in a tab of its own as `then` says, and names the
    /// session that landed, or why none did.
    fn place(
        &mut self,
        runtime: SessionRuntime,
        then: OpenThen,
        loading: LoadingScreen,
    ) -> Result<SessionId, String> {
        let id = runtime.id();
        match then {
            OpenThen::Focus(timing) => {
                self.loading = loading;
                let open_ms = timing.read.elapsed().as_millis() as u64;
                log_session_opened(
                    id,
                    false,
                    timing.lease_ms,
                    timing.read_ms,
                    open_ms,
                    timing.started,
                );
                self.focused = self.push_runtime(runtime);
            }
            OpenThen::Fork {
                notice, adopted, ..
            } => {
                self.loading = loading;
                let child = match adopted {
                    Some(adopted) => self.place_adopted_fork(runtime, adopted),
                    None => self.push_runtime(runtime),
                };
                if let Some(message) = notice {
                    self.sessions[child].app.flash(message);
                }
                self.sessions[child].app.checkpoint_now();
                self.focused = child;
                caudra_otel::emit::session_started(
                    caudra_otel::emit::START_FORK,
                    Some(&id.to_string()),
                );
            }
            OpenThen::Fresh { rest, .. } => {
                self.focused = self.push_runtime(runtime);
                caudra_otel::emit::session_started(
                    caudra_otel::emit::START_FRESH,
                    Some(&id.to_string()),
                );
                self.dispatch(self.focused, rest);
            }
            OpenThen::Plan {
                source,
                handoff,
                started,
            } => {
                let source = self.position(source);
                let checked = source.map(|index| &*self.sessions[index].app);
                let runtime = admit_plan_runtime(checked, runtime).inspect_err(|error| {
                    let tab = source.map(|index| self.sessions[index].id());
                    self.flash_tab(tab, error.clone());
                    if let Some(started) = &started {
                        let _ = started.send(Err(error.clone()));
                    }
                })?;
                if let Some(index) = source {
                    self.sessions[index].app.consume_plan();
                }
                let (child, published) = if started.is_some() {
                    let (published, answered) = flume::bounded(1);
                    (self.place_adopted_fork(runtime, published), Some(answered))
                } else {
                    (self.push_runtime(runtime), None)
                };
                self.focused = child;
                caudra_otel::emit::session_started(
                    caudra_otel::emit::START_FRESH,
                    Some(&id.to_string()),
                );
                let app = &mut self.sessions[child].app;
                let warning = app.adopt_plan(&handoff);
                let actions = app.finish_plan_handoff(*handoff);
                self.dispatch(child, actions);
                if let Some((started, published)) = started.zip(published) {
                    smol::spawn(async move {
                        let session = published
                            .recv_async()
                            .await
                            .unwrap_or_else(|_| Err(TAB_CLOSED.to_owned()));
                        let _ = started
                            .send(session.map(|session| HostImplemented { session, warning }));
                    })
                    .detach();
                }
            }
            OpenThen::LinkedFork(fork) => return self.land_linked_fork(runtime, *fork),
        }
        Ok(id)
    }

    fn cancel_transfers(&mut self) {
        for runtime in &mut self.sessions {
            if runtime.app.sandbox_live.transfer.is_some() {
                let action = runtime.app.workbench.cancel_transfer();
                if let WorkbenchAction::Transfer(action) = action {
                    runtime.app.handle_transfer_action(action);
                }
            }
        }
    }

    /// Handles one input event plus any leftover produced while coalescing
    /// bursts of scroll/drag events.
    fn handle_input(&mut self, raw: Event) {
        let mut pending = Some(raw);
        while let Some(ev) = pending.take() {
            let runtime = &self.sessions[self.focused];
            let acknowledge = (self.pane_signals.reports_status()
                && acknowledges_pane_status(&ev)
                && matches!(
                    runtime.pane_status().state,
                    PaneState::Done | PaneState::Error
                ))
            .then_some(runtime.id());
            let (msg, leftover) = self.translate(ev);
            if let Some(msg) = msg {
                // A bare move may not repaint, and the pointer must not wait
                // for the frame cap to change shape.
                let pointing = matches!(msg, Msg::Mouse(_) | Msg::Scroll { .. });
                let actions = self.sessions[self.focused].handle_native_input(msg);
                self.dispatch(self.focused, actions);
                if pointing {
                    let shape = self.focused_app().pointer_shape();
                    self.pointer.show(shape);
                }
            }
            let runtime = &mut self.sessions[self.focused];
            if acknowledge == Some(runtime.id()) {
                runtime.notifications.outcome = None;
            }
            pending = leftover;
        }
    }

    fn translate(&mut self, raw: Event) -> (Option<Msg>, Option<Event>) {
        let supports_focus_reporting = self.pane_signals.reports_focus();
        if let Some(focused) = terminal_focus_event(&raw) {
            if supports_focus_reporting {
                self.terminal_focused = focused;
            }
            if focused {
                self.wake_appearance();
                self.pane_signals.invalidate();
            }
            return (None, None);
        }
        if supports_focus_reporting && terminal_input_proves_focus(&raw) {
            self.terminal_focused = true;
        }
        match raw {
            Event::ColorSchemeChanged(scheme) => {
                self.sync_auto_theme();
                tracing::debug!(
                    ?scheme,
                    auto_switch = self.auto_theme.is_some(),
                    "terminal appearance report"
                );
                if let Some(auto) = self.auto_theme.as_mut() {
                    let _ = auto.observe(Some(Observation::Explicit(scheme.into())));
                }
                (None, None)
            }
            Event::Key(key) => (Some(Msg::Key(key)), None),
            Event::KeyWithText { key, text } => (Some(Msg::KeyWithText { key, text }), None),
            Event::Paste(text) => (Some(Msg::Paste(text)), None),
            Event::Mouse(mouse) => self.translate_mouse(mouse),
            // Reattaching a multiplexer to another terminal resizes the
            // viewport, and that terminal may not share the old background.
            Event::Resize(..) => {
                inline_image::refresh_cell_size();
                for runtime in &mut self.sessions {
                    runtime.app.peer_manager.invalidate_layout();
                    runtime.app.dismiss_tooltip();
                }
                self.wake_appearance();
                (None, None)
            }
            Event::HostMessage(text) => {
                self.handle_host_request(&text);
                (None, None)
            }
            _ => (None, None),
        }
    }

    fn handle_host_request(&mut self, text: &str) {
        match HostRequest::parse(text) {
            Some(HostRequest::OpenSubagent(id)) => {
                if let Err(error) = self.focused_app().focus_task(&id) {
                    tracing::debug!(task_id = %id, %error, "host asked to open an unknown subagent");
                }
            }
            Some(HostRequest::OpenMain {}) => self.focused_app().open_main_chat(),
            None => tracing::debug!(len = text.len(), "ignored host message"),
        }
    }

    fn wake_appearance(&mut self) {
        if let Some(auto) = self.auto_theme.as_mut() {
            auto.wake();
        }
    }

    fn translate_mouse(&mut self, mouse: CtMouseEvent) -> (Option<Msg>, Option<Event>) {
        match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let scroll_lines = scroll_lines(self.focused_app().ui_config.mouse_scroll_lines);
                let (msg, leftover) = self.aggregate_scroll(mouse, scroll_lines);
                (Some(msg), leftover)
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let (drag, leftover) = self.coalesce_drag(mouse);
                (Some(Msg::Mouse(drag)), leftover)
            }
            _ => (Some(Msg::Mouse(mouse)), None),
        }
    }

    /// Sums queued scroll events into one delta; the first non-scroll event
    /// drained along the way is returned so it isn't lost.
    ///
    /// Aggregation stops when the modifiers change, so releasing Alt partway
    /// through a burst cannot retroactively scale the notches already queued
    /// under it.
    fn aggregate_scroll(&self, first: CtMouseEvent, scroll_lines: u32) -> (Msg, Option<Event>) {
        let step = scroll_step(first.modifiers, scroll_lines);
        let mut delta = scroll_delta(first.kind, step);
        let mut leftover = None;
        while let Ok(next) = self.input.receiver().try_recv() {
            match next {
                Event::Mouse(m)
                    if m.modifiers == first.modifiers
                        && matches!(
                            m.kind,
                            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                        ) =>
                {
                    delta += scroll_delta(m.kind, step);
                }
                other => {
                    leftover = Some(other);
                    break;
                }
            }
        }
        (
            Msg::Scroll {
                column: first.column,
                row: first.row,
                delta,
            },
            leftover,
        )
    }

    /// Keeps only the newest queued drag position; the first non-drag event
    /// drained along the way is returned so it isn't lost.
    fn coalesce_drag(&self, mut latest: CtMouseEvent) -> (CtMouseEvent, Option<Event>) {
        let mut leftover = None;
        while let Ok(next) = self.input.receiver().try_recv() {
            match next {
                Event::Mouse(m) if matches!(m.kind, MouseEventKind::Drag(MouseButton::Left)) => {
                    latest = m;
                }
                other => {
                    leftover = Some(other);
                    break;
                }
            }
        }
        (latest, leftover)
    }

    fn dispatch(&mut self, idx: usize, actions: Vec<Action>) {
        if crate::sandbox::transfer::active() {
            return;
        }
        let mut actions = actions.into_iter();
        while let Some(action) = actions.next() {
            if self.relocation.is_some() {
                break;
            }
            if let Some(Step::Reopening { then, .. }) = &mut self.sessions[idx].app.step {
                then.push(action);
                then.extend(actions);
                break;
            }
            if self.sessions[idx].remote.is_some() && runs_in_process(&action) {
                self.sessions[idx].app.flash(RUNS_ELSEWHERE.into());
                continue;
            }
            if let Action::ClearAndImplement(handoff) = action {
                self.clear_and_implement(idx, *handoff);
                continue;
            }
            if matches!(&action, Action::RequestNewSession) {
                self.request_new_session(idx, actions.collect());
                break;
            }
            self.handle_action(idx, action);
        }
        let _ = self.sync_peers();
    }

    /// Refuses a new session in `cwd` while a removal holds the worktree it
    /// is in.
    fn admit_new_session(&self, cwd: &Path) -> Result<(), String> {
        if self
            .linked
            .as_ref()
            .is_some_and(|linked| linked.being_removed(cwd))
        {
            return Err(BEING_REMOVED.into());
        }
        Ok(())
    }

    /// `/new` from the tab at `idx`, then `rest`, the actions that followed
    /// it, in the tab focused once the new session is.
    fn request_new_session(&mut self, idx: usize, rest: Vec<Action>) {
        let cwd = Path::new(&self.sessions[idx].app.state.session.cwd);
        if let Err(error) = self.admit_new_session(cwd) {
            return self.sessions[idx].app.flash(error);
        }
        if !self.sessions[idx].work_quiescent() {
            let source = self.sessions[idx].id();
            match self
                .ctx
                .fresh_tab(&self.sessions[idx].app.state.session, None)
            {
                Ok(tab) => self.open_tab(
                    tab,
                    OpenThen::Fresh { source, rest },
                    Vec::new(),
                    LoadingScreen::idle(),
                ),
                Err(error) => self.sessions[idx].app.flash(error),
            }
            return;
        }
        match self.reset_in_place(idx, App::prepare_session_reset) {
            Ok(()) => self.dispatch(self.focused, rest),
            Err(error) => self.sessions[idx].app.flash(error),
        }
    }

    /// Swaps the fresh session `prepare` makes ready into the runtime at
    /// `idx`, the way an idle `/new` does. The retiring session's runtime
    /// work is torn down and the session saved before this returns.
    fn reset_in_place(
        &mut self,
        idx: usize,
        prepare: impl FnOnce(&App) -> Result<PreparedSessionReset, String>,
    ) -> Result<(), String> {
        let actions =
            self.sessions[idx].replace_session(&self.ctx, prepare, App::commit_session_reset)?;
        self.dispatch(idx, actions);
        Ok(())
    }

    fn clear_and_implement(&mut self, idx: usize, handoff: PlanHandoff) {
        if let Some(source) = self.sessions[idx].remote.clone() {
            return self.implement_on_host(idx, source, handoff);
        }
        let target = if self.sessions[idx].work_quiescent() {
            let actions = match self.sessions[idx].replace_session(
                &self.ctx,
                App::prepare_plan_reset,
                App::commit_plan_reset,
            ) {
                Ok(actions) => actions,
                Err(error) => {
                    self.sessions[idx].app.flash(error);
                    return;
                }
            };
            self.dispatch(idx, actions);
            idx
        } else {
            match self.ctx.plan_tab(&self.sessions[idx].app) {
                Ok(tab) => {
                    let then = OpenThen::Plan {
                        source: self.sessions[idx].id(),
                        handoff: Box::new(handoff),
                        started: None,
                    };
                    self.open_tab(tab, then, Vec::new(), LoadingScreen::idle());
                }
                Err(error) => self.sessions[idx].app.flash(error),
            }
            return;
        };
        self.implement_plan(target, handoff);
    }

    /// The session in tab `target` takes over `handoff`'s plan and starts on it, once it is
    /// the session the tab runs.
    fn implement_plan(&mut self, target: usize, handoff: PlanHandoff) {
        if let Some(Step::Reopening { implement, .. }) = &mut self.sessions[target].app.step {
            *implement = Some(Box::new(handoff));
            return;
        }
        let app = &mut self.sessions[target].app;
        app.adopt_plan(&handoff);
        let actions = app.finish_plan_handoff(handoff);
        self.dispatch(target, actions);
    }

    fn relocation_inventory(&self) -> Result<Vec<SessionLocation>, String> {
        relocation_inventory(
            &self.ctx.storage,
            self.sessions
                .iter()
                .map(|runtime| runtime.app.state.session.as_ref()),
        )
    }

    /// A change that restarts the UI stops the writer once every tab stopped, which fails while
    /// a save keeps failing, so it is refused before it starts.
    fn saves_settled(&self) -> Result<(), String> {
        match self.ctx.storage_writer.failing_session() {
            Some(id) => Err(format!("{WORKSPACE_UNSETTLED}: {id}")),
            None => Ok(()),
        }
    }

    fn relocation_available(&self) -> Result<(), String> {
        if self.ctx.storage.is_ephemeral()
            || self
                .sessions
                .iter()
                .any(|runtime| runtime.app.workspace_session.is_some())
        {
            return Err(RELOCATION_LOCAL_ERR.into());
        }
        Ok(())
    }

    fn open_session_relocation(&mut self, idx: usize, bulk: bool, destination: Option<String>) {
        let result = self
            .relocation_available()
            .and_then(|()| self.relocation_inventory());
        match result {
            Ok(locations) => {
                let other_open_count = self.sessions.len().saturating_sub(1);
                self.sessions[idx].app.open_session_relocation(
                    locations,
                    bulk,
                    destination,
                    other_open_count,
                );
            }
            Err(error) => self.sessions[idx].app.flash(error),
        }
    }

    /// Prepares the relocation a tab asked for once every tab is stored.
    fn advance_relocation(&mut self) -> Dirty {
        let Some(asked) = self.relocating.take() else {
            return Dirty::NO;
        };
        let prepared = match self.tabs_stored() {
            Landing::Waiting => {
                self.relocating = Some(asked);
                return Dirty::NO;
            }
            Landing::Failed { id, error } => Err(format!("Failed to save session {id}: {error}")),
            Landing::Stored => self
                .saves_settled()
                .and_then(|()| self.prepare_relocation(asked.request, asked.donor)),
        };
        self.reserve_for_relocation(asked.asker, prepared.map(Handoff::Relocation));
        Dirty::YES
    }

    /// Holds every tab still off the loop for `handoff`, which [`Self::land_relocation_reserved`]
    /// goes ahead with; a refusal is flashed on the tab of `asker`.
    fn reserve_for_relocation(&mut self, asker: SessionId, handoff: Result<Handoff, String>) {
        match handoff {
            Ok(handoff) => {
                self.relocation_reserving = Some(RelocationReserving {
                    asker,
                    handoff,
                    reserved: SessionTransition::reserve_off_loop(&self.sessions),
                });
            }
            Err(error) => {
                let idx = self.position(asker).unwrap_or(self.focused);
                self.sessions[idx].app.flash(error);
            }
        }
    }

    /// Goes ahead with the relocation or worktree change once every tab is held still, checked
    /// again now that they are; a refusal is flashed.
    fn land_relocation_reserved(&mut self, reserved: Result<Vec<SessionTransition>, String>) {
        let Some(RelocationReserving {
            asker, mut handoff, ..
        }) = self.relocation_reserving.take()
        else {
            return;
        };
        let idx = self.position(asker).unwrap_or(self.focused);
        match reserved.and_then(|workflows| {
            self.confirm_handoff(&mut handoff)?;
            Ok(workflows)
        }) {
            Ok(workflows) => {
                self.focused = idx;
                self.relocation = Some(PendingRelocation {
                    handoff,
                    _workflows: workflows,
                });
            }
            Err(error) => self.sessions[idx].app.flash(error),
        }
    }

    /// Checks `handoff` again once every tab is held still, as nothing changes them then.
    fn confirm_handoff(&self, handoff: &mut Handoff) -> Result<(), String> {
        let SessionRelocationHandoff { request, donor, .. } = match handoff {
            Handoff::Relocation(relocation) => relocation,
            Handoff::Worktree(request) => return self.check_worktree(request),
        };
        self.workspace_change_free()?;
        let database =
            SessionDatabase::open_state(&self.ctx.storage).map_err(|error| error.to_string())?;
        for expected in &request.sessions {
            refuse_resumable_workflows(&database, expected.id)?;
        }
        let current = database
            .local_session_locations()
            .map_err(|error| error.to_string())?;
        for expected in &mut request.sessions {
            if let Some(index) = self.position(expected.id) {
                reconcile_relocation_live_version(
                    expected,
                    &self.sessions[index].app.state.session,
                    &current,
                )?;
            }
        }
        validate_relocation_selection(request, &current, donor.as_ref())
    }

    /// Refuses a workspace change while a tab works, holds a revert, or edits in the workbench.
    fn workspace_change_free(&self) -> Result<(), String> {
        if let Some(error) = cwd_change_blocker(self.sessions.iter().map(|runtime| {
            (
                runtime.quiescent(),
                runtime.app.state.session.meta.pending_revert.is_some(),
            )
        })) {
            return Err(error.into());
        }
        if self
            .sessions
            .iter()
            .any(|runtime| runtime.app.workbench_blocks_workspace_change())
        {
            return Err(RELOCATION_WORKBENCH_ERR.into());
        }
        Ok(())
    }

    /// Flashes a failed save of a tab a `/cd` moved, once every one of them answered.
    fn land_cd_saves(&mut self) -> Dirty {
        let Some(saves) = &mut self.cd_saves else {
            return Dirty::NO;
        };
        let failed = match saves.poll() {
            Poll::Pending => return Dirty::NO,
            Poll::Ready(stored) => stored.err(),
        };
        let asker = saves.asker;
        self.cd_saves = None;
        let Some(error) = failed else {
            return Dirty::NO;
        };
        let idx = self.position(asker).unwrap_or(self.focused);
        self.sessions[idx]
            .app
            .flash(format!("{CD_SAVE_FAILED}: {error}"));
        Dirty::YES
    }

    /// Checks the relocation and leases the sessions it moves that no tab runs, for the tabs to
    /// be held still before it goes ahead.
    fn prepare_relocation(
        &mut self,
        mut request: SessionRelocation,
        donor: Option<(SessionId, String)>,
    ) -> Result<SessionRelocationHandoff, String> {
        self.relocation_available()?;
        self.workspace_change_free()?;
        let destination = canonical_cwd(Path::new(&request.destination))?;
        if destination != Path::new(&request.destination) {
            return Err(RELOCATION_CHANGED_ERR.into());
        }
        fs::read_dir(&destination).map_err(|error| error.to_string())?;
        let inventory = self.relocation_inventory()?;
        for expected in &mut request.sessions {
            if let Some(index) = self.position(expected.id) {
                reconcile_relocation_live_version(
                    expected,
                    &self.sessions[index].app.state.session,
                    &inventory,
                )?;
            }
        }
        validate_relocation_selection(&request, &inventory, donor.as_ref())?;
        let mut leases = Vec::new();
        let mut selected: Vec<_> = request.sessions.iter().map(|entry| entry.id).collect();
        selected.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        for id in selected {
            if self.position(id).is_none() {
                self.ctx.releases.settle(id);
                leases.push(Arc::new(
                    SessionLease::acquire(&self.ctx.storage, id)
                        .map_err(|error| error.to_string())?,
                ));
            }
        }
        Ok(SessionRelocationHandoff {
            request,
            donor,
            leases,
        })
    }

    /// Holds the tabs [`tabs_moving_with_cd`] picks still off the loop, for
    /// [`Self::land_cd`] to move the process and them to `cwd`; a refusal is flashed.
    fn change_working_directory(&mut self, idx: usize, cwd: PathBuf) {
        let moving = tabs_moving_with_cd(
            self.sessions
                .iter()
                .map(|runtime| Path::new(&runtime.app.state.session.cwd)),
            idx,
            &self.ctx.permissions.project_cwd(),
        );
        if let Err(error) = control::refuse_busy_rebind(&self.sessions, &moving) {
            self.sessions[idx].app.flash(error.to_string());
            return;
        }
        let reserved =
            SessionTransition::reserve_off_loop(moving.iter().map(|&index| &self.sessions[index]));
        let moving = moving
            .iter()
            .map(|&index| self.sessions[index].id())
            .collect();
        self.sessions[idx].app.step = Some(Step::Reserving {
            cwd,
            moving,
            reserved,
        });
    }

    /// [`Self::change_working_directory`] waited out: whether the process moved.
    #[cfg(test)]
    fn change_working_directory_now(&mut self, idx: usize, cwd: PathBuf) -> bool {
        self.change_working_directory(idx, cwd);
        let Some(step) = &self.sessions[idx].app.step else {
            return false;
        };
        let Landed::Reserved(reserved) = step.wait() else {
            return false;
        };
        self.land_cd(idx, reserved)
    }

    /// Whether the process moved to where tab `idx`'s `/cd` asked, with the tabs it held
    /// still and that are still open, checked again now that they are; a refusal is flashed.
    fn land_cd(&mut self, idx: usize, reserved: Result<Vec<SessionTransition>, String>) -> bool {
        let Some(Step::Reserving { cwd, moving, .. }) = self.sessions[idx].app.step.take() else {
            return false;
        };
        let (moving, transitions): (Vec<_>, Vec<_>) = match reserved {
            Ok(transitions) => moving
                .into_iter()
                .zip(transitions)
                .filter_map(|(id, reserved)| Some((self.position(id)?, reserved)))
                .unzip(),
            Err(error) => {
                self.sessions[idx].app.flash(error);
                return false;
            }
        };
        if let Err(error) = control::refuse_busy_rebind(&self.sessions, &moving) {
            self.sessions[idx].app.flash(error.to_string());
            return false;
        }
        for &index in &moving {
            self.sessions[index].close_peer();
        }
        if let Err(error) = std::env::set_current_dir(&cwd) {
            for &index in &moving {
                self.sessions[index].install_peer();
            }
            self.sessions[idx].app.flash(format!("cd: {error}"));
            return false;
        }
        self.ctx.mcp = self.ctx.mcp_for(&cwd);
        let permissions = self
            .checked_permissions(&cwd)
            .unwrap_or_else(|_| fail_closed_permissions());
        self.ctx
            .permissions
            .set_project_with_config(&cwd, permissions.clone());
        self.config_reload.rewatch(&cwd);
        let mut rebind_error = None;
        for (&index, reserved) in moving.iter().zip(&transitions) {
            if let Err(error) = self.sessions[index].apply_prepared_workspace_rebind(
                WorkspaceRebindTarget::Local {
                    cwd: cwd.clone(),
                    permissions: permissions.clone(),
                },
                reserved,
                &self.ctx,
            ) {
                rebind_error.get_or_insert(error);
            }
        }
        self.sessions[idx]
            .app
            .open_awaiting_permission_config_trust(false);
        let mut saves = Vec::new();
        for &index in &moving {
            let app = &mut self.sessions[index].app;
            if app.has_content() {
                saves.push(app.save_answered());
            }
        }
        if let Some(error) = rebind_error {
            self.sessions[idx].app.flash(format!(
                "cd: changed working directory but failed to rebind every session: {error}"
            ));
        } else {
            self.cd_saves = Some(CdSaves::new(self.sessions[idx].id(), saves));
            self.sessions[idx]
                .app
                .flash(format!("cd {}", cwd.display()));
        }
        true
    }

    /// Opens a session that works in another checkout of this repository.
    /// Inside a host that manages worktrees it resumes in that checkout's
    /// workspace; otherwise it opens in a tab of its own, working there.
    fn open_session_elsewhere(&mut self, idx: usize, id: SessionId, cwd: &Path) {
        let Some(host) = self.worktrees.host() else {
            let tab = self.sessions[idx].id();
            return self.focus_session(id, Asker::Tab(Some(tab)), None);
        };
        let outcome = resume_in_host(host, &self.ctx.storage, id, cwd);
        self.sessions[idx]
            .app
            .flash(outcome.unwrap_or_else(|error| error));
    }

    /// Goes to a search hit in another session: focuses it, here or after moving to the
    /// directory it works in, then lands on the match. A host resumes it in a pane of its own,
    /// where the jump cannot follow.
    fn open_history_hit(&mut self, idx: usize, reference: HistoryRef, cwd: Option<&Path>) {
        let id = reference.session;
        let here = canonical_cwd(Path::new(&self.sessions[idx].app.state.session.cwd)).ok();
        let elsewhere =
            cwd.filter(|cwd| self.position(id).is_none() && cwd.canonicalize().ok() != here);
        if let Some(cwd) = elsewhere
            && let Some(host) = self.worktrees.host()
        {
            let outcome = resume_in_host(host, &self.ctx.storage, id, cwd)
                .map(|outcome| format!("{outcome}; {HIT_JUMP_STAYS}"));
            self.sessions[idx]
                .app
                .flash(outcome.unwrap_or_else(|error| error));
            return;
        }
        let tab = self.sessions[idx].id();
        self.focus_session(id, Asker::Tab(Some(tab)), Some(reference));
    }

    /// The host a fork from the session at `idx` opens a tab in, when a
    /// Caudra there can load the fork.
    fn fork_host(&self, idx: usize, fork: &AppSession) -> Option<&dyn Workspaces> {
        let remote = self.sessions[idx].app.workspace_session.is_some();
        let ephemeral = self.ctx.storage.is_ephemeral();
        self.host_workspaces
            .as_deref()
            .filter(|_| fork_tab::opens_in_host_tab(fork, remote, ephemeral))
    }

    fn open_worktrees(&mut self, idx: usize, view: WorktreeView) {
        let overview = self
            .relocation_available()
            .and_then(|()| self.worktree_overview(idx));
        match overview {
            Ok(overview) => {
                let current = overview.current.clone();
                let removal = view == WorktreeView::Remove;
                self.sessions[idx].app.open_worktrees(overview, view);
                if removal {
                    self.inspect_worktree_removal(idx, current);
                }
            }
            Err(error) => self.sessions[idx].app.flash(error),
        }
    }

    /// The repository the session at `idx` works in, once the sessions left
    /// in removed worktrees have moved back, so every count is current.
    fn worktree_overview(&mut self, idx: usize) -> Result<WorktreeOverview, String> {
        let app = &mut self.sessions[idx].app;
        app.move_back_from_removed_worktrees();
        let session = &app.state.session;
        let cwd = canonical_cwd(Path::new(&session.cwd))?;
        let current = checkout::discover(&cwd).ok_or(WORKTREE_REPOSITORY_ERR)?;
        let checkouts =
            worktrees::checkouts(&self.ctx.storage, &cwd).map_err(|error| error.to_string())?;
        let dirty = Git::new(&current.root)
            .is_dirty()
            .map_err(|error| error.to_string())?;
        Ok(WorktreeOverview {
            session: session.id,
            cwd,
            current: current.root,
            main_root: current.main_root,
            checkouts,
            dirty,
            host: self.worktrees.host().map(Workspaces::host),
        })
    }

    /// Inside a host that manages worktrees the checkout opens in its own
    /// workspace; otherwise every tab moves into it, as `/cd` would take them.
    fn open_worktree(&mut self, idx: usize, root: &Path) {
        if let Some(host) = self.worktrees.host() {
            let outcome = open_in_host(host, root);
            self.sessions[idx]
                .app
                .flash(outcome.unwrap_or_else(|error| error));
            return;
        }
        let located =
            canonical_cwd(Path::new(&self.sessions[idx].app.state.session.cwd)).and_then(|cwd| {
                let current = checkout::discover(&cwd).ok_or(WORKTREE_REPOSITORY_ERR)?;
                Ok(counterpart(&cwd, &current.root, root))
            });
        match located {
            Ok(destination) => {
                self.change_working_directory(idx, destination);
            }
            Err(error) => self.sessions[idx].app.flash(error),
        }
    }

    fn inspect_worktree_removal(&mut self, idx: usize, root: PathBuf) {
        let close = checkout::discover(&root)
            .ok_or_else(|| WORKTREE_REPOSITORY_ERR.to_owned())
            .and_then(|checkout| {
                plan_close(&checkout.main_root, &root).map_err(|error| error.to_string())
            });
        match Git::new(&root).is_dirty() {
            Ok(dirty) => self.sessions[idx]
                .app
                .show_worktree_removal(root, dirty, close),
            Err(error) => self.sessions[idx].app.flash(error.to_string()),
        }
    }

    /// Runs a worktree change from the tab at `idx`. The other tabs working
    /// in a worktree being removed or closed leave it first, as
    /// [`LocalRemoval`] says, and the UI restarts for the change only once
    /// they have.
    fn run_worktree(&mut self, idx: usize, request: WorktreeRequest) {
        if self.local_removal.is_some() {
            self.sessions[idx].app.flash(REMOVAL_UNDER_WAY.to_owned());
            return;
        }
        match self.check_worktree(&request) {
            Ok(()) => {
                let progress = LocalRemoval::start(request, idx, &mut self.sessions);
                self.settle_local_removal(progress);
            }
            Err(error) => self.sessions[idx].app.flash(error),
        }
    }

    /// Moves a local removal waiting for tabs to leave its worktree one step.
    fn advance_local_removal(&mut self) -> Dirty {
        let Some(removal) = self.local_removal.take() else {
            return Dirty::NO;
        };
        let progress = removal.advance();
        let settled = !matches!(progress, RemovalProgress::Waiting(_));
        self.settle_local_removal(progress);
        Dirty::from(settled)
    }

    fn settle_local_removal(&mut self, progress: RemovalProgress) {
        match progress {
            RemovalProgress::Waiting(removal) => self.local_removal = Some(removal),
            RemovalProgress::Vacated { request, requester } => {
                let checked = self
                    .saves_settled()
                    .and_then(|()| self.check_worktree(&request))
                    .map(|()| Handoff::Worktree(request));
                self.reserve_for_relocation(requester, checked);
            }
            RemovalProgress::Kept { requester, reason } => {
                let idx = self.position(requester).unwrap_or(self.focused);
                self.sessions[idx].app.flash(reason);
            }
        }
    }

    /// Checks what `/cd` and relocation check, since the UI restarts around
    /// every worktree change. The sessions a change moves must be free to,
    /// which is asked before anything is created, merged or stashed, and no
    /// other process may have a session open in a worktree being removed.
    fn check_worktree(&self, request: &WorktreeRequest) -> Result<(), String> {
        self.relocation_available()?;
        self.workspace_change_free()?;
        let moving: Vec<_> = match request {
            WorktreeRequest::Create(create) => self
                .sessions
                .iter()
                .filter(|runtime| runtime.id() == create.session)
                .collect(),
            WorktreeRequest::Remove(RemoveRequest { root, .. })
            | WorktreeRequest::Close(CloseRequest { root, .. }) => {
                refuse_open_elsewhere(&self.ctx.storage, root)?;
                self.sessions
                    .iter()
                    .filter(|runtime| works_in(runtime, root))
                    .collect()
            }
        };
        if !moving.is_empty() {
            let database = SessionDatabase::open_state(&self.ctx.storage)
                .map_err(|error| error.to_string())?;
            let ids: Vec<_> = moving.iter().map(|runtime| runtime.id()).collect();
            for runtime in &moving {
                refuse_resumable_workflows(&database, runtime.id())?;
                refuse_pending_source_revert(&database, &runtime.app.state.session.cwd, &ids)?;
            }
        }
        Ok(())
    }

    fn handle_action(&mut self, idx: usize, action: Action) {
        match action {
            Action::ListPeers => self.list_peers(idx),
            Action::PeerMessages(args) => self.peer_messages(idx, &args),
            Action::PeerTopics(args) => self.peer_topics(idx, &args),
            Action::PeerGroups(args) => self.peer_groups(idx, &args),
            Action::PeerSubscribe(change) => self.change_peer_subscriptions(idx, change),
            Action::RefreshPeers => self.refresh_peers(idx),
            Action::ReviewPeerMessage(id) => self.review_peer_message(idx, &id),
            Action::DecidePeerMessage { token, decision } => {
                self.decide_peer_message(idx, token, decision);
            }
            Action::SetPeerInbound(policy) => self.set_peer_inbound(idx, policy),
            Action::SendMessage(input) => {
                if let Err(error) =
                    self.apply_own(idx, |reply| ControlRequest::SendInput { input, reply })
                {
                    self.sessions[idx].app.flash(error.to_string());
                }
            }
            Action::CancelAgent { run_id } => {
                self.sessions[idx].cancel_run(run_id);
            }
            Action::CancelSubagent { tool_use_id } => {
                self.sessions[idx].cancel_task(tool_use_id);
            }
            Action::RequestNewSession | Action::ClearAndImplement(_) => {
                unreachable!("handled by dispatch")
            }
            Action::FocusSession(id) => {
                let tab = self.sessions[idx].id();
                self.focus_session(id, Asker::Tab(Some(tab)), None);
            }
            Action::OpenSessionElsewhere { id, cwd } => self.open_session_elsewhere(idx, id, &cwd),
            Action::OpenHistoryHit { reference, cwd } => {
                self.open_history_hit(idx, reference, cwd.as_deref());
            }
            Action::DeleteSession(id) => {
                let released = if self.position(id) == Some(self.focused) {
                    self.replace_focused_for_delete()
                } else {
                    self.release_for_delete(id)
                };
                match released {
                    Ok(lease) => self.erase_session(id, lease),
                    Err(error) => self.sessions[idx].app.flash(error),
                }
            }
            Action::SetSessionTitle { id, title } => {
                let tab = self.sessions[idx].id();
                self.set_session_title(id, &title, Asker::Tab(Some(tab)));
            }
            Action::GenerateSessionTitle(id) => {
                let tab = self.sessions[idx].id();
                self.read_opening_prompt(id, tab);
            }
            Action::NewSession(lease) => self.sessions[idx].start_new_session(lease, &self.ctx),
            Action::LoadSession(loaded) => {
                if let Err(error) = self.sessions[idx].take_up_history(*loaded, &self.ctx) {
                    self.sessions[idx].app.flash(error.to_string());
                }
            }
            Action::RequestFork(item_id) => {
                if let Some(source) = self.sessions[idx].remote.clone() {
                    return self.fork_on_host(idx, source, item_id);
                }
                match self.apply_own(idx, |reply| ControlRequest::Fork {
                    at: item_id.map(HistoryAnchor::from),
                    into: None,
                    reply,
                }) {
                    Ok(forked) => self.handle_action(idx, Action::ForkSession(Box::new(forked))),
                    Err(error) => self.sessions[idx].app.flash(error.to_string()),
                }
            }
            Action::ForkSession(forked) => self.open_fork(idx, *forked, None),
            Action::RevertSession { source, mode } => {
                let at = crate::app::source_target_id(source).into();
                self.start_restore(idx, Restore::Revert { at, mode });
            }
            Action::RewindSession(entry) => match self.sessions[idx].app.rewind_message(&entry) {
                Ok(message) => self.start_restore(
                    idx,
                    Restore::Rewind {
                        message: Some(message),
                    },
                ),
                Err(error) => self.sessions[idx].app.flash(error),
            },
            Action::UnrevertSession => self.start_restore(idx, Restore::Unrevert),
            Action::ChangeWorkingDirectory(cwd) => {
                self.change_working_directory(idx, cwd);
            }
            Action::OpenSessionRelocation { bulk, destination } => {
                self.open_session_relocation(idx, bulk, destination);
            }
            Action::RelocateSessions { request, donor } => {
                self.relocating = Some(AskedRelocation {
                    asker: self.sessions[idx].id(),
                    request,
                    donor,
                });
            }
            Action::OpenWorktrees(view) => self.open_worktrees(idx, view),
            Action::OpenWorktree(root) => self.open_worktree(idx, &root),
            Action::InspectWorktreeRemoval(root) => self.inspect_worktree_removal(idx, root),
            Action::RunWorktree(request) => self.run_worktree(idx, request),
            Action::Link(command) => self.link_command(idx, command),
            Action::Attach(address) => self.attach_session(idx, address),
            Action::PickAttachable => self.pick_attachable(idx),
            Action::PairPhone => self.pair_phone(idx),
            Action::Detach => self.detach_tab(idx),
            Action::WatchCommission(request) => self.watch_commission(idx, *request),
            Action::SteerCommission(steer) => self.steer_commission(idx, steer),
            Action::MoveToServer(when) => self.move_to_server(idx, when),
            Action::RemoteControl(args) => {
                if matches!(
                    WorkspaceControlCommand::parse(&args),
                    Ok(WorkspaceControlCommand::Reconnect)
                ) && let Some(authority) = self.sessions[idx]
                    .app
                    .workspace_session
                    .as_ref()
                    .map(|workspace| workspace.binding().authority().clone())
                {
                    for runtime in &mut self.sessions {
                        if runtime
                            .app
                            .workspace_session
                            .as_ref()
                            .is_some_and(|workspace| workspace.binding().authority() == &authority)
                        {
                            runtime.app.invalidate_permission_authority();
                        }
                    }
                }
                let runtime = &self.sessions[idx];
                spawn_remote_control(
                    runtime.app.workspace_session.clone(),
                    args,
                    runtime.shell_tx.clone(),
                );
            }
            Action::ChangeRemoteWorkingDirectory(path) => {
                let runtime = &mut self.sessions[idx];
                if !runtime.quiescent() {
                    runtime.app.flash(
                        "Cannot change the remote directory while the session has active or queued work"
                            .into(),
                    );
                    return;
                }
                let Some(workspace) = runtime.app.workspace_session.clone() else {
                    runtime
                        .app
                        .flash("cd: remote workspace is unavailable".into());
                    return;
                };
                let Some(binding) = runtime.app.state.session.workspace_binding().cloned() else {
                    runtime
                        .app
                        .flash("cd: session workspace binding is unavailable".into());
                    return;
                };
                spawn_remote_cd(
                    workspace,
                    binding,
                    path,
                    self.ctx.config.features,
                    runtime.shell_tx.clone(),
                );
            }
            Action::ChangeModel(spec) => {
                match self.apply_own(idx, |reply| ControlRequest::SetModel { spec, reply }) {
                    Ok(_) => self.adopt_default_model(idx),
                    Err(error) => self.sessions[idx].app.flash(error.to_string()),
                }
            }
            Action::SwitchTaskModel { task_id, spec } => match self.resolve_model(&spec) {
                Ok((model, provider)) => self.sessions[idx]
                    .app
                    .switch_task(&task_id, SettingsChange::model(provider, model)),
                Err(error) => self.sessions[idx].app.flash(error),
            },
            Action::AdoptLiveSwitch(spec) => self.adopt_live_switch(idx, &spec),
            Action::CompleteProviderSetup(spec) => {
                match self.sessions[idx].change_model_with(
                    &spec,
                    App::select_setup_model,
                    &self.ctx,
                ) {
                    Ok(()) => self.adopt_default_model(idx),
                    Err(error) => self.sessions[idx].app.flash(error),
                }
            }
            Action::ChangeSystemPromptProfile(name) => {
                let switched = self.sessions[idx]
                    .profile_switch_needed(&name, &self.ctx)
                    .and_then(|needed| {
                        if !needed {
                            return Ok(());
                        }
                        let profile = self
                            .ctx
                            .resolve_bound_profile(Some(&name))
                            .map_err(ControlError::Failed)?;
                        self.apply_own(idx, |reply| ControlRequest::Transition {
                            transition: Transition::Profile { name, profile },
                            reply,
                        })
                        .map(drop)
                    });
                if let Err(error) = switched {
                    self.sessions[idx].app.flash(error.to_string());
                }
            }
            Action::RefreshProvider { slug } => self.refresh_provider(slug),
            Action::FollowReroute(reroute) => self.follow_reroute(idx, &reroute),
            Action::AuthenticateProvider {
                provider,
                model_spec,
                account,
            } => {
                let storage = self.ctx.storage.clone();
                let pause = match self.input.try_pause() {
                    Ok(pause) => pause,
                    Err(error) => {
                        self.sessions[idx].app.flash(error);
                        return;
                    }
                };
                self.loading.close();
                let result = terminal::with_normal_terminal(self.terminal, || match provider {
                    SubscriptionProvider::OpenAi => openai_auth::login()
                        .and_then(|login| {
                            save_login(&storage, provider.slug(), login, account.as_ref())
                        })
                        .map(drop)
                        .map_err(Into::into),
                    SubscriptionProvider::Anthropic
                    | SubscriptionProvider::Xai
                    | SubscriptionProvider::Copilot(_) => {
                        oauth_login_command(provider, account.as_ref()).and_then(run_oauth_login)
                    }
                });
                drop(pause);
                self.terminal_focused = false;
                self.pane_signals.invalidate();

                match result {
                    Ok(()) => {
                        let activated = self.sessions[idx].change_model_with(
                            &model_spec,
                            App::select_setup_model,
                            &self.ctx,
                        );
                        if activated.is_ok() {
                            self.adopt_default_model(idx);
                        }
                        self.refresh_models();
                        self.sessions[idx].app.flash(match activated {
                            Ok(()) => format!(
                                "Authenticated with {} subscription",
                                provider.display_name()
                            ),
                            Err(error) => error,
                        });
                    }
                    Err(error) => self.sessions[idx].app.flash(format!(
                        "{} login failed: {error:#}",
                        provider.display_name()
                    )),
                }
            }
            Action::Bind(purpose, binding) => {
                let result = caudra_providers::model_registry::set_binding_and_persist(
                    purpose,
                    binding.clone(),
                    &self.ctx.storage,
                );
                let message = match result {
                    Ok(()) => format!("{} model: {binding}", purpose.label()),
                    Err(error) => format!("Failed to bind {} model: {error}", purpose.label()),
                };
                self.sessions[idx].app.flash(message);
            }
            Action::Unbind(purpose) => {
                let result = caudra_providers::model_registry::clear_binding_and_persist(
                    purpose,
                    &self.ctx.storage,
                );
                let message = match result {
                    Ok(()) => format!("{} model: {UNBOUND_FLASH}", purpose.label()),
                    Err(error) => format!("Failed to unbind {} model: {error}", purpose.label()),
                };
                self.sessions[idx].app.flash(message);
            }
            Action::SetDecisionEndpoint(name) => self.set_decision_endpoint(idx, name.as_deref()),
            Action::SetDecisionFeature { feature, mode } => {
                self.set_decision_feature(idx, &feature, &mode);
            }
            Action::Compact => {
                if let Err(error) = self.apply_own(idx, |reply| ControlRequest::Compact { reply }) {
                    self.sessions[idx].app.flash(error.to_string());
                }
            }
            Action::ToggleMcp(server_name, enabled) => {
                self.control_mcp(
                    idx,
                    McpCommand::Toggle {
                        server: server_name,
                        enabled,
                    },
                );
            }
            Action::TrustMcpOnce(server_name) => {
                self.control_mcp(
                    idx,
                    McpCommand::TrustOnce {
                        server: server_name,
                    },
                );
            }
            Action::TrustMcpProject(server_name) => {
                self.control_mcp(
                    idx,
                    McpCommand::TrustProject {
                        server: server_name,
                    },
                );
            }
            Action::RejectMcp(server_name) => {
                self.control_mcp(
                    idx,
                    McpCommand::Reject {
                        server: server_name,
                    },
                );
            }
            Action::ShellCommand {
                id,
                command,
                visible,
            } => {
                let rt = &mut self.sessions[idx];
                if let Some(reason) = rt.app.sandbox_network_dispatch_blocker() {
                    rt.app.shell.release_id(&id);
                    rt.app.flash(reason.into());
                    return;
                }
                let (trigger, cancel) = CancelToken::new();
                rt.app.shell.add_trigger(trigger);
                if let Some(workspace) = rt.app.workspace_session.clone() {
                    spawn_remote_shell(
                        RemoteShellTarget { workspace },
                        command,
                        id,
                        visible,
                        rt.shell_tx.clone(),
                        cancel,
                        self.ctx.config.clone(),
                    );
                } else {
                    spawn_shell(
                        command,
                        id,
                        visible,
                        rt.shell_tx.clone(),
                        cancel,
                        self.ctx.config.clone(),
                    );
                }
            }
            Action::OpenUrl(target) => {
                if terminal::local_url_opener_available() {
                    if let Some(path) = html_render::local_preview_target(&target) {
                        if let Err(error) = open::that(&path) {
                            self.sessions[idx]
                                .app
                                .flash(format!("Failed to open preview: {error}"));
                        }
                    } else {
                        let valid = url::Url::parse(&target).is_ok_and(|url| {
                            matches!(url.scheme(), "http" | "https") && url.host_str().is_some()
                        });
                        if !valid {
                            self.sessions[idx]
                                .app
                                .flash(format!("Invalid web URL: {target}"));
                        } else if let Err(error) = open::that(&target) {
                            self.sessions[idx]
                                .app
                                .flash(format!("Failed to open URL: {error}"));
                        }
                    }
                }
            }
            Action::OpenFile(path) => {
                if terminal::local_url_opener_available()
                    && let Err(error) = open::that(&path)
                {
                    self.sessions[idx]
                        .app
                        .flash(format!("Failed to open {}: {error}", path.display()));
                }
            }
            Action::Btw(question) => {
                self.sessions[idx].app.start_btw(question);
            }
            Action::Catchup(focus) => {
                self.sessions[idx].app.start_catchup(&focus);
            }
            Action::Extract => {
                let chat = self.sessions[idx].handles.model_slot.load_full();
                self.sessions[idx]
                    .app
                    .start_extract(self.ctx.timeouts, &chat);
            }
            Action::RefreshModels => self.refresh_models(),
            Action::RefreshUsage => self.refresh_usage(),
            Action::ForceRefreshUsage => self.force_refresh_usage(),
            Action::RefreshStorage => self.refresh_storage(),
            Action::ManualExit => self.sessions[idx].notifications.on_manual_exit(),
            Action::OpenUpdatePrompt => {
                let working = self
                    .sessions
                    .iter()
                    .filter(|runtime| !runtime.quiescent())
                    .count();
                self.sessions[idx]
                    .app
                    .open_update_prompt(&self.ctx.update_flow, working);
            }
        }
    }

    /// Every open session screens with the new engine at once, and the base
    /// manager carries it to each session forked later.
    fn set_decision_endpoint(&mut self, idx: usize, name: Option<&str>) {
        let Some(decisions) = self.sessions[idx]
            .app
            .switch_decision_endpoint(name, ProvidersConfig::load)
        else {
            return;
        };
        self.ctx.permissions.set_decisions(Some(decisions.clone()));
        for (index, runtime) in self.sessions.iter().enumerate() {
            if index != idx {
                runtime.app.adopt_decisions(&decisions);
            }
        }
    }

    /// Every open session, and every one opened later, screens with `decisions`.
    pub(super) fn install_decisions(&mut self, decisions: &Decisions) {
        self.ctx.permissions.set_decisions(Some(decisions.clone()));
        for runtime in &self.sessions {
            runtime.app.adopt_decisions(decisions);
        }
    }

    /// Saves `mode` in the global `caudra.toml` and applies it at once, quietly, as
    /// Caudra's own write. The footer says which mode is in force.
    fn set_decision_feature(&mut self, idx: usize, feature: &DecisionFeature, mode: &FeatureMode) {
        let Some(key) = feature.config_key() else {
            return;
        };
        let written = caudra_config::global_config_path()
            .ok_or_else(|| NO_GLOBAL_CONFIG.to_owned())
            .and_then(|path| {
                set_decision_feature_mode(&path, key, mode).map_err(|error| error.to_string())
            });
        if let Err(error) = written {
            warn!(feature = key, mode = mode.as_str(), %error, "decision feature mode not saved");
            self.sessions[idx].app.flash(error);
            return;
        }
        self.apply_config_changes(BTreeSet::from([ConfigSource::Settings]));
        let running = self
            .ctx
            .permissions
            .decisions()
            .map(|decisions| decisions.config().clone())
            .unwrap_or_default();
        info!(
            feature = key,
            mode = mode.as_str(),
            in_force = feature.mode(&running.features).as_str(),
            "decision feature mode saved"
        );
        self.sessions[idx]
            .app
            .flash(feature_saved(feature, mode, &running));
    }

    fn change_model(&mut self, spec: &str) -> Result<(), String> {
        self.apply_own(self.focused, |reply| ControlRequest::SetModel {
            spec: spec.to_owned(),
            reply,
        })
        .map_err(|error| error.to_string())?;
        self.adopt_default_model(self.focused);
        Ok(())
    }

    /// A model picked here is also the one the next new tab starts on. A
    /// hub's pick for its own tab leaves that default alone.
    fn adopt_default_model(&self, idx: usize) {
        self.ctx
            .model_slot
            .store(self.sessions[idx].handles.model_slot.load_full());
    }

    /// Checked as a pick is made, so a model that cannot run is refused here
    /// rather than once a conversation is already moving to it.
    fn resolve_model(&self, spec: &str) -> Result<(Model, Arc<dyn Provider>), String> {
        self.ctx.resolve_model(spec)
    }

    /// The main run took a pick mid-run, so automatic continuations start
    /// from the model it moved to rather than the one it started on.
    fn adopt_live_switch(&mut self, idx: usize, spec: &str) {
        let runtime = &mut self.sessions[idx];
        let selected = runtime.handles.model_slot.load_full();
        if selected.model.spec() != spec {
            return;
        }
        runtime.handles.effective_model_slot.store(selected);
        runtime.app.sync_execution_mode();
    }

    fn control_mcp(&mut self, idx: usize, command: McpCommand) {
        self.apply_own_then(
            idx,
            |reply| ControlRequest::Mcp { command, reply },
            flash_refusal,
        );
    }

    fn refresh_models(&self) {
        let available = Arc::clone(&self.ctx.available_models);
        let listed = Arc::clone(&self.ctx.models_listed);
        let warn_tx = self.warn_tx.clone();
        let policy = Arc::clone(&self.ctx.model_policy);
        available.store(None);
        smol::spawn(async move {
            fetch_all_models(
                &policy,
                |batch| merge_batch(&available, &listed, batch, &warn_tx),
                None,
            )
            .await;
        })
        .detach();
    }

    /// Inside the provider's retry window the modal already says when to try
    /// again, and asking anyway only pushes that window further out.
    fn refresh_usage(&mut self) {
        let previous = self.focused_app().usage_slot.load_full();
        if previous
            .as_deref()
            .is_some_and(|state| state.cooling_down(Timestamp::now()))
        {
            return;
        }
        self.fetch_usage(previous.as_deref());
    }

    /// A double click lands twice before the modal has drawn `Loading`, and
    /// only the first of them should ask.
    fn force_refresh_usage(&mut self) {
        let previous = self.focused_app().usage_slot.load_full();
        if matches!(previous.as_deref(), Some(UsageFetchState::Loading { .. })) {
            return;
        }
        self.fetch_usage(previous.as_deref());
    }

    fn fetch_usage(&mut self, previous: Option<&UsageFetchState>) {
        let provider = Arc::clone(
            &self.sessions[self.focused]
                .handles
                .model_slot
                .load()
                .provider,
        );
        let slot = Arc::clone(&self.focused_app().usage_slot);
        let last = previous.and_then(UsageFetchState::last_good).cloned();
        slot.store(Some(Arc::new(UsageFetchState::Loading {
            last: last.clone(),
        })));
        smol::spawn(async move {
            let result = provider.fetch_usage().await;
            let state = UsageFetchState::settled(last, result, Timestamp::now());
            slot.store(Some(Arc::new(state)));
        })
        .detach();
    }

    /// Reading the change record stores walks them on disk, so the whole
    /// measurement goes to a blocking thread and the database is opened
    /// read-only: a diagnostic must never contend with the session writer.
    fn refresh_storage(&mut self) {
        let storage = self.ctx.storage.clone();
        let app = self.focused_app();
        let unavailable = app.record_index_blocker();
        let slot = Arc::clone(&app.storage_slot);
        slot.store(Some(Arc::new(StorageFetchState::Loading)));
        smol::spawn(async move {
            let state = smol::unblock(move || measure_storage(&storage, unavailable)).await;
            slot.store(Some(Arc::new(state)));
        })
        .detach();
    }

    /// Moving back to the model the user chose drops the record of it.
    fn follow_reroute(&mut self, idx: usize, reroute: &Reroute) {
        let chosen = &self.sessions[idx].handles.model_slot;
        let current = chosen.load_full();
        if current.model.spec() != reroute.from {
            return;
        }
        let home = current
            .home
            .clone()
            .unwrap_or_else(|| current.model.clone());
        let resolved = Model::from_spec_with_policy(&reroute.to, &self.ctx.model_policy)
            .map_err(|error| error.to_string())
            .and_then(|mut model| {
                from_model(&mut model, self.ctx.timeouts)
                    .map(|provider| (model, provider))
                    .map_err(|error| error.to_string())
            });
        let (model, provider) = match resolved {
            Ok(resolved) => resolved,
            Err(error) => {
                warn!(to = %reroute.to, %error, "cannot follow the conversation to another provider");
                return;
            }
        };
        self.sessions[idx].app.usage_slot.store(None);
        let followed = Arc::new(ModelSlot {
            home: (home.spec() != model.spec()).then_some(home),
            model,
            provider: Arc::from(provider),
        });
        let handles = &self.sessions[idx].handles;
        let effective = &handles.effective_model_slot;
        if effective.load().model.spec() == reroute.from {
            effective.store(Arc::clone(&followed));
        }
        handles.model_slot.store(followed);
    }

    fn refresh_provider(&mut self, slug: String) {
        let current = self.sessions[self.focused].handles.model_slot.load_full();
        if current.model.provider.to_string() == slug {
            self.focused_app().usage_slot.store(None);
            for slot in self.model_slots() {
                if slot.load().model.provider.to_string() == slug {
                    reresolve_model_slot(slot, self.ctx.timeouts);
                }
            }
        } else if let Some(builtin) = caudra_config::providers::builtin_provider(&slug)
            && let Err(e) = self.change_model(builtin.default_model)
        {
            self.focused_app().flash(e);
        }
    }

    fn drain_shutdown_envelopes(&mut self) -> bool {
        let mut drained = false;
        for index in 0..self.sessions.len() {
            while let Ok(envelope) = self.sessions[index].handles.agent_rx.try_recv() {
                self.handle_agent(index, Box::new(envelope));
                drained = true;
            }
            while let Ok(event) = self.sessions[index].shell_rx.try_recv() {
                self.sessions[index].app.handle_shell_event(event);
                drained = true;
            }
        }
        drained
    }

    /// Hands each runtime its tab's last client state before the close, and waits until each
    /// stored it: the runtime's last save takes the state offered last, and a draft emptied
    /// since then would leave the row it wrote.
    fn offer_final_states(&mut self) {
        let offers: Vec<_> = self
            .sessions
            .iter_mut()
            .filter_map(|runtime| runtime.app.offer_final_state())
            .collect();
        let deadline = Instant::now() + AGENT_SHUTDOWN_TIMEOUT;
        for offer in offers {
            match offer.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Ok(())) => {}
                Ok(Err(error)) => warn!(%error, "a tab's last state was not stored before exit"),
                Err(error) => warn!(%error, "a tab's last state was not stored before exit"),
            }
        }
    }

    fn shutdown(mut self, state: PaneState) -> Result<ShutdownReport> {
        // An open still waiting saves nothing, as one that failed.
        self.pending_opens.clear();
        // A step landing late would leave the session where its runtime no
        // longer is, so each one ends before the sessions close.
        for runtime in &mut self.sessions {
            if let Err(error) = runtime.finish_step(&self.ctx) {
                warn!(session_id = %runtime.id(), %error, "a step failed to land at shutdown");
            }
        }
        let started = Instant::now();
        let relocating =
            self.relocation.is_some() || self.sandbox.is_some() || self.sandbox_control.is_some();
        let mut relocation_error = None;
        let mut phase_start = started;
        let mut lap = || {
            let elapsed = phase_start.elapsed().as_millis() as u64;
            phase_start = Instant::now();
            elapsed
        };
        let exit = self.sessions[self.focused].app.exit_request;
        let attached = self.detach_remote_tabs();
        let root_mcps = self.root_mcps();
        for root in &root_mcps {
            root.kill_process_groups();
        }
        // The order headless closes a session in, ending in one final save:
        // automations; runs, subagents, background tasks and workflows, whose
        // runs are journaled while the store is still open; the loops, whose
        // assemblers and sidecars report last; their events; the permissions
        // and the rest of the record; the barrier.
        for rt in &mut self.sessions {
            rt.close_peer();
            rt.app.prepare_shutdown();
        }
        // A relocation stored every tab with its row already, for the process taking them.
        if !relocating {
            self.offer_final_states();
        }
        for rt in &mut self.sessions {
            rt.handles.begin_close();
        }
        let kill_mcp_ms = lap();
        let deadline = Instant::now() + AGENT_SHUTDOWN_TIMEOUT;
        loop {
            self.drain_shutdown_envelopes();
            if self.sessions.iter().all(SessionRuntime::shutdown_quiescent) {
                break;
            }
            if Instant::now() >= deadline {
                if relocating {
                    relocation_error = Some("agents did not become idle".to_owned());
                }
                for runtime in self
                    .sessions
                    .iter()
                    .filter(|runtime| !runtime.shutdown_quiescent())
                {
                    warn!(
                        session_id = %runtime.id(),
                        status = SessionStatus::of(&runtime.app).as_str(),
                        work = ?runtime.app.session_work(),
                        background_tasks = runtime.handles.active_background_tasks(),
                        shells = runtime.app.shell.active_ids().len(),
                        pending_events = runtime.handles.agent_rx.len() + runtime.shell_rx.len(),
                        timeout = ?AGENT_SHUTDOWN_TIMEOUT,
                        "session did not quiesce, forcing shutdown"
                    );
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.drain_shutdown_envelopes();
        let final_workspace_tabs = self.workspace_tabs_snapshot();

        let mut apps = Vec::with_capacity(self.sessions.len());
        let mut agent_tasks = Vec::with_capacity(self.sessions.len());
        for mut rt in self.sessions.drain(..) {
            rt.settle_shutdown_activity();
            let SessionRuntime {
                mut app,
                lease,
                handles,
                ..
            } = rt;
            app.disconnect_agent_queue();
            let private = lease.is_private();
            let (task, stopping, events) = handles.into_task_and_events();
            apps.push((app, lease, private, stopping, events));
            agent_tasks.push(task);
        }
        let agents_joined = crate::agent::join_all(
            agent_tasks,
            deadline.saturating_duration_since(Instant::now()),
        );
        if relocating && !agents_joined {
            relocation_error.get_or_insert_with(|| "agents did not finish".to_owned());
        }
        for (app, _, _, _, events) in &mut apps {
            while let Ok(envelope) = events.try_recv() {
                app.update(Msg::Agent(Box::new(envelope)));
            }
        }
        let join_agents_ms = lap();

        let mut tabs = Vec::with_capacity(apps.len());
        // Split across the two operations so a slow exit points at one of
        // them instead of at the whole phase.
        let (mut checkpoint_ms, mut session_clone_ms) = (0, 0);
        for (mut app, lease, link_private, stopping, _) in apps {
            let mut step = Instant::now();
            let mut step_ms = || {
                let elapsed = step.elapsed().as_millis() as u64;
                step = Instant::now();
                elapsed
            };
            app.checkpoint_now();
            if relocating
                && !app.runtime_records_events()
                && let Err(error) = self
                    .ctx
                    .storage_writer
                    .save_sync_timeout(Arc::clone(&app.state.session), RELOCATION_STORAGE_TIMEOUT)
            {
                relocation_error = Some(format!(
                    "failed to save session {}: {error}",
                    app.state.session.id
                ));
            }
            checkpoint_ms += step_ms();
            tabs.push(SessionTab {
                session: Arc::unwrap_or_clone(app.state.session),
                lease,
                link_private,
                cursor: None,
                stopping,
            });
            session_clone_ms += step_ms();
        }
        if !self.ctx.storage.is_ephemeral()
            && let Some(final_workspace_tabs) = final_workspace_tabs
        {
            self.ctx
                .storage_writer
                .persist_workspace_tabs(final_workspace_tabs.cwd, final_workspace_tabs.tabs);
        }
        let save_sessions_ms = lap();
        for root in &root_mcps {
            root.shutdown();
        }
        let mcp_shutdown_ms = lap();
        if prefs::flushed()
            .recv_timeout(AGENT_SHUTDOWN_TIMEOUT)
            .is_err()
        {
            warn!(timeout = ?AGENT_SHUTDOWN_TIMEOUT, "preferences were not saved before exit");
        }
        // The writer is the process's for this state dir and outlives the
        // screen while headless sessions hold it, so a plain exit waits for
        // it to settle rather than to stop.
        if relocating {
            if let Err(error) = stop_writer_for_relocation(self.ctx.storage_writer) {
                warn!(error, "storage writer not stopped before relocation");
                relocation_error = Some(error);
            }
        } else if let Err(error) = self.ctx.storage_writer.settle(AGENT_SHUTDOWN_TIMEOUT) {
            warn!(%error, "storage writer did not settle before exit");
        }
        let storage_drain_ms = lap();
        info!(
            kill_mcp_ms,
            join_agents_ms,
            save_sessions_ms,
            checkpoint_ms,
            session_clone_ms,
            mcp_shutdown_ms,
            storage_drain_ms,
            total_ms = started.elapsed().as_millis() as u64,
            "ui shutdown phases"
        );
        self.pane_signals
            .report_final(PaneStatus::new(if relocation_error.is_some() {
                PaneState::Error
            } else {
                state
            }));
        if let Some(error) = relocation_error {
            return Err(eyre!("{RELOCATION_SHUTDOWN_ERR}: {error}"));
        }
        Ok(ShutdownReport {
            exit,
            tabs,
            focused: self.focused,
            attached,
            run_time: self.started.elapsed(),
            relocation: self.relocation.map(|pending| pending.handoff),
            sandbox: self.sandbox,
            sandbox_control: self.sandbox_control,
        })
    }
}

fn install_fork_draft(session: &mut AppSession, draft: ForkDraft) {
    session.meta.input_draft = Some(draft.text);
    session.meta.input_draft_images = draft
        .images
        .into_iter()
        .map(|image| StoredImage::from(&image))
        .collect();
}

/// Under touch a wheel event is one row of finger travel, not one notch of a
/// detented wheel, so any multiplier makes the content outrun the finger.
/// `ui.touch = "off"` is the way back to the configured value.
fn scroll_lines(configured: u32) -> u32 {
    match caudra_workbench::scroll::touch() {
        true => TOUCH_SCROLL_LINES,
        false => configured,
    }
}

fn scroll_delta(kind: MouseEventKind, lines: u32) -> i32 {
    if kind == MouseEventKind::ScrollUp {
        lines as i32
    } else {
        -(lines as i32)
    }
}

/// Alt turns the wheel into the coarse one. Shift is deliberately left alone:
/// terminals widely translate it into `ScrollLeft`/`ScrollRight` themselves,
/// which this app already spends on panning a diagram.
fn scroll_step(modifiers: KeyModifiers, lines: u32) -> u32 {
    match modifiers.contains(KeyModifiers::ALT) {
        true => lines.saturating_mul(FAST_SCROLL_FACTOR),
        false => lines,
    }
}

/// Only the two transitions worth interrupting for: a background session that
/// wants an answer, and one that just finished. Everything else is noise.
/// Loads the stored session `id`, retitles it, and writes it back under its
/// lease.
fn retitle_stored(
    storage: &StateDir,
    writer: &SessionWriter,
    id: SessionId,
    title: String,
) -> Result<(), String> {
    let _lease = SessionLease::acquire(storage, id).map_err(|error| error.to_string())?;
    let mut session = load_app_session(id, storage).map_err(|error| error.to_string())?;
    session.set_title(title);
    writer
        .save_sync(Arc::new(session))
        .map_err(|error| error.to_string())
}

fn stored_opening_prompt(storage: &StateDir, id: SessionId) -> Result<String, String> {
    let _lease = SessionLease::acquire(storage, id).map_err(|error| error.to_string())?;
    let session = load_app_session(id, storage).map_err(|error| error.to_string())?;
    opening_prompt(session.messages())
}

fn background_flash(title: &str, previous: SessionStatus, status: SessionStatus) -> Option<String> {
    let mark = match (previous, status) {
        (_, SessionStatus::NeedsInput) => NEEDS_INPUT_MARK,
        (SessionStatus::Working, SessionStatus::Idle) => FINISHED_MARK,
        _ => return None,
    };
    Some(format!("{mark} {title} · {SESSIONS_COMMAND}"))
}

/// The single place that removes a tab from `sessions`: keeps `focused`
/// pointing at the same session afterwards. The focused tab itself is never
/// removable, so `sessions` stays non-empty.
fn remove_tab(
    sessions: &mut Vec<SessionRuntime>,
    focused: &mut usize,
    idx: usize,
) -> SessionRuntime {
    debug_assert_ne!(idx, *focused);
    let mut rt = sessions.remove(idx);
    rt.withdraw_link();
    rt.close_peer();
    if idx < *focused {
        *focused -= 1;
    }
    rt
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::queue::REMOTE_PROMPT;
    use crate::app::tests::automation_runtime::LinkedAutomations;
    use crate::app::tests::{plan_app, private_tempdir, queued_run, test_app};
    use crate::app::workflow::tests::run as workflow_run;
    use crate::app::{Mode, PlanState, RESTORE_RUN_ID};
    use crate::components::changelog_modal::fixture as changelog_fixture;
    use crate::components::docs_modal::fixture as docs_fixture;
    use crate::components::{key, test_model};
    use crate::sandbox::transfer::{TransferCommand, TransferLink, TransferScope};
    use crate::test_host;
    use caudra_acp::HostLua;
    use caudra_agent::McpConfigErrors;
    use caudra_agent::permissions::{AutopilotNote, PermissionRequest};
    use caudra_agent::resume_testing::{gated_remote_workspace, remote_workspace};
    use caudra_agent::session::control::{CancelTarget, ControlReply, Leave, SessionCommand};
    use caudra_agent::session::scheduler::{STOP_FAILED_REFUSAL, WAKES_SUPPRESSED_STOP_FAILED};
    use caudra_agent::session::{BacklogLimits, SessionEvents};
    use caudra_agent::tools::native::plan::PlanTarget;
    use caudra_agent::types::{AskedQuestion, QuestionEvent};
    use caudra_agent::{
        AgentMode, McpSnapshotReader, PromptAdmission, QueueItemId, SubagentInfo, ToolDoneEvent,
    };
    use caudra_automation::event::InputKind;
    use caudra_config::providers::{Protocol, ProviderDef};
    use caudra_config::sandbox::Revision;
    use caudra_config::{FeatureFlags, PermissionsConfig, ToolKey};
    use caudra_providers::copilot_auth::CopilotIdentity;
    use caudra_providers::provider::BoxFuture;
    use caudra_providers::tokens::estimate_tokens;
    use caudra_providers::{CacheKey, ModelInfo, ProviderEvent, RequestOptions, StreamResponse};
    use caudra_providers::{ImageMediaType, ImageSource, TokenUsage};
    use caudra_storage::history_search::HistoryStream;
    use caudra_storage::id::{ControllerId, ItemId, MessageId};
    use caudra_storage::sessions::{PendingConversationRevert, PermissionMode, hold_lease_catalog};
    use caudra_workflow::{RunStatus, WorkflowError};
    use caudra_workspace::{WorkspaceError, WorkspacePath, WorkspaceReadService};
    use crossterm::event::{ColorScheme, KeyCode, KeyEvent};
    use ratatui::backend::CrosstermBackend;
    use ratatui::layout::Rect;
    use ratatui::{DefaultTerminal, Terminal, TerminalOptions, Viewport};
    use serde_json::Value;
    use std::env;
    use std::process;
    use std::thread::JoinHandle;
    use tempfile::TempDir;
    use test_case::test_case;

    pub(super) const NO_BACKGROUND: &str = "the tab runs no background tasks";
    pub(super) const TRANSITION_NOT_HELD: &str = "a second workspace transition must be refused";
    const MISSING_PLAN_PROFILE: &str = "missing-plan-handoff-profile";
    const PLAN_TRANSACTION_BLOCKED: &str = "plan handoff did not fail at its admission boundary";
    const PLAN_ADMISSION_SAVE_FAILED: &str = "the new session's runtime could not store it";
    const PLANNED_PROMPT: &str = "Plan the change.";
    const STATUS_ERROR: &str = "provider stopped";
    const STATUS_RUN_ID: u64 = 7;
    const AUTH_CHILD_TEST: &str = "event_loop::tests::oauth_login_child";
    const AUTH_CHILD_EXIT: &str = "CAUDRA_TEST_AUTH_CHILD_EXIT";
    const AUTH_CHILD_FAILURE: i32 = 17;
    const MISSING_CREDENTIAL: &str = "GH_COPILOT_ENTERPRISE_TOKEN not set and no saved credentials for 'copilot-enterprise' — run `caudra auth login copilot-enterprise`";
    const BROKEN_PROVIDER: &str = "unknown provider 'nowhere'";
    const AUTH_CHILD_REPORT: &str =
        "\n✖ http: failed to resolve host name\n└─ [6] Could not resolve hostname\n\n";
    const AUTH_CHILD_REASON: &str =
        "http: failed to resolve host name: [6] Could not resolve hostname";
    const CUSTOM_PROVIDER: &str = "custom-startup-provider";
    const BUILTIN_PROVIDER: &str = "anthropic";
    const OPENCODE_PROVIDER: &str = "opencode";
    const OPENCODE_GO_PROVIDER: &str = "opencode-go";
    const STOP_NEVER_REACHED: &str = "the tab's stop never reached its runtime's guard";
    const HANDED_ON_MID_STOP: &str =
        "a worktree move handed on a tab whose runtime was still stopping";

    #[test_case(&[], true; "empty_config")]
    #[test_case(&[(CUSTOM_PROVIDER, Some(Protocol::Openai))], false; "custom_openai")]
    #[test_case(&[(CUSTOM_PROVIDER, Some(Protocol::OpenaiResponses))], false; "custom_responses")]
    #[test_case(&[(CUSTOM_PROVIDER, Some(Protocol::Anthropic))], false; "custom_anthropic")]
    #[test_case(&[(CUSTOM_PROVIDER, Some(Protocol::Google))], false; "custom_google")]
    #[test_case(&[(CUSTOM_PROVIDER, None)], true; "custom_without_protocol")]
    #[test_case(&[(BUILTIN_PROVIDER, None)], true; "builtin_override")]
    #[test_case(&[(BUILTIN_PROVIDER, Some(Protocol::Openai))], true; "builtin_with_protocol")]
    #[test_case(&[(OPENCODE_PROVIDER, Some(Protocol::Openai))], true; "opencode_with_protocol")]
    #[test_case(&[(OPENCODE_GO_PROVIDER, Some(Protocol::Openai))], true; "opencode_go_with_protocol")]
    #[test_case(&[(BUILTIN_PROVIDER, None), (CUSTOM_PROVIDER, Some(Protocol::Openai))], false; "mixed_providers")]
    fn startup_login_respects_custom_provider_config(
        definitions: &[(&str, Option<Protocol>)],
        opens_without_model: bool,
    ) {
        let mut providers = ProvidersConfig::default();
        for &(slug, protocol) in definitions {
            providers.upsert(
                slug.into(),
                ProviderDef {
                    protocol,
                    ..Default::default()
                },
            );
        }

        assert_eq!(
            should_open_startup_login(true, &providers),
            opens_without_model
        );
        assert!(!should_open_startup_login(false, &providers));
    }

    #[test_case(SubscriptionProvider::Anthropic, None, &["auth", "login", "anthropic", "--method", "oauth"] ; "anthropic")]
    #[test_case(SubscriptionProvider::Xai, None, &["auth", "login", "xai", "--method", "oauth"] ; "xai")]
    #[test_case(SubscriptionProvider::Copilot(CopilotIdentity::Public), None, &["auth", "login", "copilot", "--method", "oauth"] ; "copilot")]
    #[test_case(SubscriptionProvider::Copilot(CopilotIdentity::Enterprise), None, &["auth", "login", "copilot-enterprise", "--method", "oauth"] ; "copilot_enterprise")]
    #[test_case(SubscriptionProvider::Anthropic, Some("work"), &["auth", "login", "anthropic", "--method", "oauth", "--name", "work"] ; "an_account_signs_in_again_by_name")]
    fn login_child_uses_current_executable_and_explicit_oauth(
        provider: SubscriptionProvider,
        account: Option<&str>,
        expected: &[&str],
    ) {
        let account = account.map(|name| AccountName::new(name).unwrap());
        let command = oauth_login_command(provider, account.as_ref()).unwrap();
        assert_eq!(command.get_program(), env::current_exe().unwrap());
        assert_eq!(command.get_args().collect::<Vec<_>>(), expected);
        assert_eq!(command.get_envs().count(), 0);
        assert!(command.get_current_dir().is_none());
    }

    #[test_case(0; "successful_child")]
    #[test_case(AUTH_CHILD_FAILURE; "failed_child")]
    fn oauth_login_waits_for_child_result(exit_code: i32) {
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args(["--exact", "--nocapture", AUTH_CHILD_TEST])
            .env(AUTH_CHILD_EXIT, exit_code.to_string());
        let result = run_oauth_login(command);
        if exit_code == 0 {
            result.unwrap();
        } else {
            assert_eq!(
                result.unwrap_err().to_string(),
                format!("{AUTH_EXIT_ERR}: {AUTH_CHILD_REASON}")
            );
        }
    }

    #[test]
    fn oauth_login_child() {
        if let Ok(exit_code) = env::var(AUTH_CHILD_EXIT) {
            eprint!("{AUTH_CHILD_REPORT}");
            process::exit(exit_code.parse().unwrap());
        }
    }

    fn config_error(message: &str) -> AgentError {
        AgentError::Config {
            message: message.into(),
        }
    }

    #[test_case(false, StartupLogin::SignedOut, &[MISSING_CREDENTIAL] ; "chosen_model_signed_out")]
    #[test_case(true, StartupLogin::NoModel, &[] ; "placeholder_model")]
    fn a_missing_credential_opens_the_login_instead_of_stopping_startup(
        needs_login: bool,
        expected: StartupLogin,
        expected_warnings: &[&str],
    ) {
        let mut warnings = Vec::new();

        let (_, login) = startup_provider(
            Err(config_error(MISSING_CREDENTIAL)),
            needs_login,
            &mut warnings,
        )
        .unwrap();

        assert_eq!(login, expected);
        assert_eq!(warnings, expected_warnings);
    }

    #[test]
    fn another_provider_failure_still_stops_startup() {
        let error = startup_provider(Err(config_error(BROKEN_PROVIDER)), false, &mut Vec::new())
            .err()
            .unwrap();

        assert_eq!(
            format!("{error:#}"),
            format!("{CREATE_PROVIDER_ERR}: {BROKEN_PROVIDER}")
        );
    }

    #[test_case(false, StartupLogin::Ready ; "configured")]
    #[test_case(true, StartupLogin::NoModel ; "awaiting_login")]
    fn a_created_provider_keeps_the_login_decision(needs_login: bool, expected: StartupLogin) {
        let mut warnings = Vec::new();

        let (_, login) = startup_provider(Ok(unconfigured()), needs_login, &mut warnings).unwrap();

        assert_eq!(login, expected);
        assert!(warnings.is_empty());
    }

    #[test_case(AUTH_CHILD_REPORT, Some(AUTH_CHILD_REASON) ; "headline_and_cause")]
    #[test_case("\n✖ first\n\nwarning: noise\n✖ denied\n├─ outer\n└─ inner\n", Some("denied: outer: inner") ; "last_report_wins")]
    #[test_case("\n✖ denied\n\n", Some("denied") ; "headline_alone")]
    #[test_case("warning: noise\n", None ; "no_report")]
    fn failure_reason_reads_the_last_error_report(stderr: &str, expected: Option<&str>) {
        assert_eq!(failure_reason(stderr).as_deref(), expected);
    }

    #[test]
    fn oauth_login_reports_launch_failure() {
        let temp = TempDir::new().unwrap();
        let command = Command::new(temp.path().join("missing-caudra"));
        let error = run_oauth_login(command).unwrap_err();
        assert_eq!(error.to_string(), AUTH_PROCESS_ERR);
    }

    struct PlanProvider;

    impl Provider for PlanProvider {
        fn stream_message<'a>(
            &'a self,
            _model: &'a Model,
            _messages: &'a [Message],
            _system: &'a str,
            _tools: &'a serde_json::Value,
            _event_tx: &'a flume::Sender<ProviderEvent>,
            _opts: RequestOptions,
            _cache_key: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async { Err(AgentError::Channel) })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    /// A directory's MCP servers as a test starts them: none, whatever the
    /// user's own config holds.
    pub(super) fn idle_mcp(root: &Path) -> RootMcp {
        RootMcp::new(None, McpConfigErrors::new(root.to_path_buf()))
    }

    pub(super) fn plan_spawn_context(source: &mut App) -> SpawnCtx {
        let root_mcps = Arc::new(RootMcps::default());
        let path = Path::new(&source.state.session.cwd).join(source.state.plan.path().unwrap());
        source.state.plan = PlanState::Ready(path);
        source.state.session_mut().cwd = source.permissions.project_cwd().to_string_lossy().into();
        SpawnCtx {
            opener: test_host::opener(source.storage.clone(), test_model()),
            attachments: Attachments::new(None, None, None),
            peer_host: None,
            status_host: None,
            storage: source.storage.clone(),
            background_enabled: false,
            config: AgentConfig {
                features: FeatureFlags::NONE,
                summarize_memory: false,
                ..Default::default()
            },
            automations: AutomationsConfig::default(),
            autopilot: AutopilotConfig::default(),
            ui_config: UiConfig::default(),
            snapshots: SnapshotsConfig::default(),
            models: ModelsConfig::default(),
            change_stores: ChangeStores::default(),
            allow_workspace_recovery: false,
            input_history_size: RELOCATION_INPUT_HISTORY,
            max_log_files: caudra_storage::log::DEFAULT_MAX_FILES,
            docs: docs_fixture::library,
            release_notes: changelog_fixture::notes,
            permissions: Arc::clone(&source.permissions),
            pattern_suggestion_loader: None,
            permission_authority_factory: None,
            sandbox_connector: None,
            transfer_connector: None,
            sandbox_readiness: None,
            sandbox_name: None,
            shell_environment: ShellEnvironmentTarget::Local,
            network_gate: Arc::default(),
            timeouts: Timeouts::default(),
            custom_commands: Arc::from([]),
            no_commands: true,
            lua_command_reader: LuaCommandReader::empty(),
            keymap_reader: KeymapReader::empty(),
            hint_reader: HintReader::empty(),
            lua_event_handle: EventHandle::disconnected_for_test(),
            mcp: root_mcps.acquire(&source.permissions.project_cwd(), idle_mcp),
            root_mcps,
            start_mcp: idle_mcp,
            model_slot: Arc::new(ArcSwap::from_pointee(ModelSlot {
                model: test_model(),
                provider: Arc::new(PlanProvider),
                home: None,
            })),
            available_models: Arc::new(ArcSwapOption::empty()),
            models_listed: Arc::new(|_| {}),
            storage_writer: SessionWriter::shared(&source.storage),
            model_policy: Arc::default(),
            prompt_profiles: Arc::default(),
            default_prompt_profile: None,
            prompt_profile_override: None,
            live_sessions: Arc::default(),
            update_notice: Arc::default(),
            update_flow: UpdateFlow::default(),
            config_problems: Arc::default(),
            workspace_session: None,
            websearch: None,
            host_cwd: None,
            remote_platform: None,
            local_documents: None,
            releases: Releases::default(),
            restore_holds: RestoreHolds::default(),
            vacates: VacateAsks::default(),
            host_asks: HostAsks::default(),
            replies: PendingReplies::default(),
        }
    }

    pub(super) fn captured_plan_action(source: &mut App) -> PlanHandoff {
        source.update(Msg::Key(key(KeyCode::Down)));
        let action = source.update(Msg::Key(key(KeyCode::Enter))).pop().unwrap();
        let Action::ClearAndImplement(handoff) = action else {
            panic!("expected captured plan handoff");
        };
        *handoff
    }

    #[test_case(true, false; "reservation")]
    #[test_case(false, false; "spawn_profile_resolution")]
    #[test_case(false, true; "new_session_run_admission")]
    fn failed_plan_runtime_admission_preserves_source(reservation: bool, admission: bool) {
        let mut source = plan_app();
        let mut ctx = plan_spawn_context(&mut source);
        let plan = source.state.plan.clone();
        let id = source.state.session.id;
        let run = source.run_id;
        let _handoff = captured_plan_action(&mut source);
        let temp = private_tempdir();
        let blocked = temp.path().join("not-a-directory");
        fs::write(&blocked, b"blocked").unwrap();
        let runtime_writer = SessionWriter::shared(&ctx.storage);
        if reservation {
            ctx.storage = StateDir::from_path(blocked);
        } else if admission {
            runtime_writer.fail_next_save_sync(SessionError::Storage(StorageError::Io(
                io::Error::other(PLAN_ADMISSION_SAVE_FAILED),
            )));
        } else {
            ctx.prompt_profile_override = Some(MISSING_PLAN_PROFILE.into());
        }
        let error = ctx
            .spawn_plan_runtime(&source)
            .err()
            .expect(PLAN_TRANSACTION_BLOCKED);
        if reservation {
            assert!(error.starts_with("Failed to reserve new session:"));
        } else if admission {
            assert!(error.contains(PLAN_ADMISSION_SAVE_FAILED), "{error}");
        } else {
            assert!(error.contains(MISSING_PLAN_PROFILE));
        }
        assert_eq!(source.state.session.id, id);
        assert_eq!(source.state.plan, plan);
        assert_eq!(source.state.mode, Mode::Plan);
        assert_eq!(source.run_id, run);
        assert_eq!(source.status, Status::Streaming);
        assert!(source.plan_form.is_visible());
    }

    /// The plan goes with the work: the destination is bound to it, drafting,
    /// and the source keeps none, in memory or on disk.
    #[test_case(false; "idle_same_app")]
    #[test_case(true; "working_new_runtime")]
    fn admitted_plan_handoff_starts_only_the_destination(working: bool) {
        let mut source = plan_app();
        let ctx = plan_spawn_context(&mut source);
        source.status = if working {
            Status::Streaming
        } else {
            Status::Idle
        };
        source
            .state
            .session_mut()
            .replace_messages(crate::history_items(&[Message::user(
                PLANNED_PROMPT.into(),
            )]));
        let source_id = source.state.session.id;
        let source_run = source.run_id;
        let bound = source.state.plan.path().unwrap().to_path_buf();
        let handoff = captured_plan_action(&mut source);
        let expected = handoff.input.message.clone();
        let mut runtime = if working {
            Some(ctx.spawn_plan_runtime(&source).unwrap())
        } else {
            None
        };
        let target = if let Some(runtime) = &mut runtime {
            assert_eq!(source.run_id, source_run);
            assert_eq!(runtime.app.status, Status::Idle);
            assert_eq!(runtime.app.state.plan, PlanState::None);
            source.consume_plan();
            assert_eq!(source.state.plan, PlanState::None);
            &mut runtime.app
        } else {
            let actions = source.reset_session_for_plan().unwrap();
            assert!(matches!(&actions[..], [Action::NewSession(_)]));
            assert_eq!(source.status, Status::Idle);
            assert_eq!(source.run_id, source_run);
            let retired = AppSession::load(source_id, &source.storage).unwrap();
            assert_eq!(retired.meta.plan_target, None);
            &mut source
        };
        let run = target.run_id;
        target.adopt_plan(&handoff);
        let actions = target.finish_plan_handoff(handoff);
        assert_ne!(target.state.session.id, source_id);
        assert_eq!(target.run_id, run + 1);
        assert_eq!(target.status, Status::Streaming);
        assert_eq!(target.state.mode, Mode::Build);
        assert_eq!(target.state.plan, PlanState::Drafting(bound.clone()));
        let plan = Some(PlanTarget::Local(bound));
        assert!(
            matches!(&actions[..], [Action::SendMessage(input)] if input.message == expected && input.mode == AgentMode::Build && input.plan == plan)
        );
        assert!(!target.plan_form.is_visible());
        if let Some(runtime) = runtime {
            runtime.handles.cancel();
        }
    }

    #[test]
    fn settled_transfer_reservations_release_before_queued_compare() {
        const REVISION: &str =
            "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let mut app = test_app();
        let tasks = smol::block_on(BackgroundTasks::spawn(
            app.storage.clone(),
            app.state.session.id,
        ))
        .unwrap();
        let mut reservations = vec![
            smol::block_on(SessionTransition::reserve_held(TransitionSource::Local {
                background: Some(tasks.clone()),
                workflow: None,
            }))
            .unwrap(),
        ];
        let scope = TransferScope {
            conversation: app.state.session.id,
            binding: StoredWorkspaceBinding::local_from_cwd("/tmp"),
            name: SandboxName::parse("test").unwrap(),
            instance_revision: Revision::parse(REVISION).unwrap(),
            configuration_revision: Revision::parse(REVISION).unwrap(),
            generation: 1,
        };
        app.sandbox_live.transfer_queued = Some((
            scope.clone(),
            TransferCommand::Open {
                scope: Box::new(scope.clone()),
                link: Box::new(TransferLink {
                    name: scope.name,
                    instance_revision: scope.instance_revision,
                    configuration_revision: scope.configuration_revision,
                    local_root: std::env::temp_dir(),
                    remote_root: WorkspacePath::root(),
                    attached_binding: None,
                    include_ignored: false,
                    skip_dotfiles: false,
                }),
            },
        ));
        let (_sender, receiver) = flume::bounded(1);
        app.sandbox_live.reply = Some(receiver);
        assert!(!SessionTransition::release_settled(
            &mut reservations,
            [&app]
        ));
        assert!(tasks.suspend().is_err());
        app.sandbox_live.reply = None;
        assert!(SessionTransition::release_settled(
            &mut reservations,
            [&app]
        ));
        assert!(app.sandbox_live.transfer_queued.is_some());
        let next = crate::agent::reserve_background_transition(&tasks).unwrap();
        drop(next);
        smol::block_on(tasks.shutdown()).unwrap();
    }

    #[test_case(false; "held")]
    #[test_case(true; "after_runtime_shutdown")]
    fn workspace_reservation_leaves_session_idle(shut_down: bool) {
        let mut app = test_app();
        let tasks = smol::block_on(BackgroundTasks::spawn(
            app.storage.clone(),
            app.state.session.id,
        ))
        .unwrap();
        app.background = Some(tasks.clone());
        let reservation = crate::agent::reserve_background_transition(&tasks).unwrap();
        if shut_down {
            smol::block_on(tasks.shutdown()).unwrap();
        }
        assert!(SessionStatus::of(&app) == SessionStatus::Idle);
        assert!(!app.has_session_work());
        drop(reservation);
        if !shut_down {
            smol::block_on(tasks.shutdown()).unwrap();
        }
    }

    /// A local `/cd` holds each tab it moves still once and moves it, background tasks and
    /// all.
    #[test]
    fn a_local_cd_moves_a_tab_running_background_tasks() {
        let (runtime, ctx) = idle_runtime_with_background();
        let destination = tempfile::tempdir().unwrap();
        let cwd = canonical_cwd(destination.path()).unwrap();
        let reload =
            config_reload::tests::tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);

        assert!(event_loop.change_working_directory_now(0, cwd.clone()));

        let app = &event_loop.sessions[0].app;
        let moved = format!("cd {}", cwd.display());
        assert_eq!(app.status_bar.flash_text(), Some(moved.as_str()));
        assert_eq!(app.state.session.cwd, cwd.to_string_lossy());
        event_loop.sessions.remove(0).handles.cancel();
    }

    /// A stop the session's runtime fails reaches its tab, which flashes why, holds its wakes
    /// as a failed stop, and reads the runtime's refusal.
    #[test]
    fn a_failed_runtime_stop_reaches_the_tab() {
        const STOP_FAILURE_UNSHOWN: &str = "the tab never heard that its runtime's stop failed";
        const QUEUE_DISPATCHED_PAST_FAILED_STOP: &str =
            "queued work would dispatch while the runtime's last stop failed";
        const STOP_DEADLINE: Duration = Duration::from_secs(5);
        let (runtime, ctx) = idle_runtime_configured(|ctx| {
            ctx.config.features = ctx.config.features.with(Feature::Workflows);
        });
        assert!(
            runtime.handles.workflow_handle().is_some(),
            "{STOP_FAILURE_UNSHOWN}"
        );
        runtime.handles.abandon_workflow();
        let control = runtime
            .app
            .session_runtime
            .clone()
            .expect(STOP_FAILURE_UNSHOWN);
        let (reply, _answer) = ControlReply::channel();
        control
            .request(
                SessionCommand::CancelRun {
                    target: CancelTarget::Current,
                    reply,
                }
                .into(),
            )
            .unwrap();
        let reload =
            config_reload::tests::tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);

        let deadline = Instant::now() + STOP_DEADLINE;
        while event_loop.sessions[0]
            .app
            .wakes_suppressed_reason
            .as_deref()
            != Some(WAKES_SUPPRESSED_STOP_FAILED)
        {
            let wake = event_loop
                .next_wake(deadline.saturating_duration_since(Instant::now()))
                .expect(STOP_FAILURE_UNSHOWN);
            event_loop.handle_wake(wake).unwrap();
        }

        let app = &event_loop.sessions[0].app;
        let error = WorkflowError::Unavailable.to_string();
        assert_eq!(app.status_bar.flash_text(), Some(error.as_str()));
        assert_eq!(
            app.background_delivery.stop_latch.refusal(),
            Some(STOP_FAILED_REFUSAL)
        );
        assert!(
            !app.queue
                .sender()
                .expect(STOP_FAILURE_UNSHOWN)
                .dispatch_guard_allows(),
            "{QUEUE_DISPATCHED_PAST_FAILED_STOP}"
        );
        event_loop.sessions.remove(0).handles.cancel();
    }

    /// A local `/cd` refuses while another workspace transition holds the tab's background
    /// tasks, and leaves the process and the tab where they were.
    #[test]
    fn a_local_cd_refuses_while_a_workspace_transition_holds_the_tab() {
        let (runtime, ctx) = idle_runtime_with_background();
        let background = test_host::runtime_tasks(&runtime.handles).expect(NO_BACKGROUND);
        let held = background.suspend().unwrap();
        let refusal = background.suspend().err().expect(TRANSITION_NOT_HELD);
        let process = env::current_dir().unwrap();
        let tab = runtime.app.state.session.cwd.clone();
        let destination = tempfile::tempdir().unwrap();
        let reload = config_reload::tests::tab_roots_only(Path::new(&tab));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);

        let moved =
            event_loop.change_working_directory_now(0, canonical_cwd(destination.path()).unwrap());

        let app = &event_loop.sessions[0].app;
        assert!(!moved);
        assert_eq!(app.status_bar.flash_text(), Some(refusal.as_str()));
        assert_eq!(env::current_dir().unwrap(), process);
        assert_eq!(app.state.session.cwd, tab);
        drop(held);
        event_loop.sessions.remove(0).handles.cancel();
    }

    const TRANSITION_KEPT: &str = "a tab's transition must let its session's tasks go once dropped";
    const RESERVATION_LANDED_EARLY: &str =
        "a transition must wait out its session's busy workflow runtime";

    /// Whether `background` can be held again before the deadline.
    fn let_go_by_deadline(background: &BackgroundTasks) -> bool {
        let deadline = Instant::now() + OPEN_DEADLINE;
        loop {
            match background.suspend() {
                Ok(_) => break true,
                Err(_) if Instant::now() < deadline => thread::yield_now(),
                Err(_) => break false,
            }
        }
    }

    /// A tab's workspace transition holds its session's background tasks wherever the session
    /// runs, through a second transition the tab is refused, until the tab drops it.
    #[test]
    fn a_tabs_transition_holds_its_sessions_tasks_until_dropped() {
        let (runtime, _ctx) = idle_runtime_with_background();
        let background = test_host::runtime_tasks(&runtime.handles).expect(NO_BACKGROUND);
        let reserve = || {
            smol::block_on(SessionTransition::reserve_held(
                runtime.handles.transition_source(true),
            ))
        };

        let reserved = reserve().unwrap();
        let second = reserve();
        let refused_while_held = background.suspend().is_err();
        drop(reserved);
        let let_go = let_go_by_deadline(&background);

        assert!(second.is_err(), "{TRANSITION_NOT_HELD}");
        assert!(refused_while_held, "{TRANSITION_NOT_HELD}");
        assert!(let_go, "{TRANSITION_KEPT}");
        runtime.handles.cancel();
    }

    /// A transition the tab gives up while its session's busy workflow runtime keeps it waiting
    /// holds nothing once the runtime is done, wherever the session runs.
    #[test]
    fn a_transition_given_up_before_it_held_leaves_the_session_free() {
        let (runtime, _ctx) = idle_runtime_configured(|ctx| {
            ctx.background_enabled = true;
            ctx.config.features = ctx.config.features.with(Feature::Workflows);
        });
        let background = test_host::runtime_tasks(&runtime.handles).expect(NO_BACKGROUND);
        let workflow = test_host::runtime_workflow(&runtime.handles).expect(PARK_NEVER_ENTERED);
        let (entered, parked) = flume::bounded(1);
        let (lift, release) = flume::bounded(1);
        smol::spawn(async move { workflow.park(entered, release).await }).detach();
        let park_entered = parked.recv_timeout(OPEN_DEADLINE);
        let mut reserving = Box::pin(SessionTransition::reserve_held(
            runtime.handles.transition_source(true),
        ));
        let waiting = future::block_on(future::poll_once(&mut reserving)).is_none();

        drop(reserving);
        let (reply, answer) = ControlReply::channel();
        runtime.handles.forward(SessionCommand::HoldTransition {
            hold: false,
            workflow: false,
            reply,
        });
        let _ = answer.recv_timeout(OPEN_DEADLINE);
        let _ = lift.send(());
        let let_go = let_go_by_deadline(&background);

        assert_eq!(park_entered, Ok(()), "{PARK_NEVER_ENTERED}");
        assert!(waiting, "{RESERVATION_LANDED_EARLY}");
        assert!(let_go, "{TRANSITION_KEPT}");
        runtime.handles.cancel();
    }

    const OBSERVATION: &str = "failed";
    const SHELL_RESULT: &str = "command finished";
    const HOST_BLOCKER: &str = "Permission requested";
    const WRONG_STEP: &str = "a notch of the wheel carried the wrong distance";
    const REMOTE_ROOT: &str = "remote-root";
    const REMOTE_OTHER: &str = "remote-other";
    const RELOCATION_MODEL: &str = "test-model";
    const SIBLING_TITLE: &str = "Subagent connection failures";
    const RELOCATION_SOURCE: &str = "/relocation-source";
    const RELOCATION_DESTINATION: &str = "/relocation-destination";
    const RELOCATION_DRAFT: &str = "draft before moving";
    const RELOCATION_EXTERNAL_TITLE: &str = "external writer";
    const RELOCATION_VERSION: i64 = 7;
    const RELOCATION_INPUT_HISTORY: usize = 100;
    const WRITER_DRAIN_TIMEOUT: Duration = Duration::from_secs(30);
    const BLOCKED_WORKSPACE_PARENT: &str = "a-file-not-a-directory";
    const LAUNCH_AUTOMATION: &str = "nightly";
    const PERMISSION_ID: &str = "permission";
    const PERMISSION_TOOL: &str = "bash";
    const DELIVERY_LET_GO: &str =
        "a tab must let a delivery take its turn exactly while its session could take one in";
    const NOTICE_AUTOMATION: &str = "watchdog";
    const NOTICE_TEXT: &str = "still working";
    const NOTICE_FIRE_ID: &str = "notice-firing";

    fn relocation_app(storage: StateDir, cwd: &Path, writer: Arc<SessionWriter>) -> App {
        let session = AppSession::new(RELOCATION_MODEL, cwd.to_str().unwrap());
        *App::new(
            &test_model(),
            session,
            storage,
            Arc::new(ArcSwapOption::empty()),
            McpSnapshotReader::empty(),
            McpConfigErrors::new(PathBuf::new()),
            LuaCommandReader::empty(),
            KeymapReader::empty(),
            HintReader::empty(),
            writer,
            UiConfig::default(),
            RELOCATION_INPUT_HISTORY,
            caudra_storage::log::DEFAULT_MAX_FILES,
            docs_fixture::library,
            changelog_fixture::notes,
            Arc::new(PermissionManager::new_nonpersistent(
                PermissionsConfig::default(),
                cwd.to_path_buf(),
                Arc::default(),
            )),
            Arc::from([]),
            EventHandle::disconnected_for_test(),
            Arc::new(ModelPolicy::default()),
            Arc::new(PromptProfileCatalog::default()),
            None,
            FeatureFlags::all(),
        )
    }

    fn relocation_location(cwd: &str) -> SessionLocation {
        SessionLocation {
            id: SessionId::generate(),
            title: String::new(),
            cwd: cwd.into(),
            updated_at: 0,
            write_version: RELOCATION_VERSION,
        }
    }

    #[test_case(false; "owned_composer_checkpoint")]
    #[test_case(true; "external_write_after_composer_checkpoint")]
    fn relocation_confirmation_reconciles_only_owned_composer_saves(external: bool) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let source = TempDir::new().unwrap();
        let destination = TempDir::new().unwrap();
        let writer = Arc::new(SessionWriter::new(storage.clone(), flume::unbounded().0));
        let mut app = relocation_app(storage.clone(), source.path(), Arc::clone(&writer));
        let command = format!("/sessions move {}", destination.path().display());
        app.update(Msg::Paste(command.clone()));
        app.checkpoint_now();
        writer.save_sync(Arc::clone(&app.state.session)).unwrap();
        assert_eq!(
            load_app_session(app.state.session.id, &storage)
                .unwrap()
                .meta
                .input_draft
                .as_deref(),
            Some(command.as_str())
        );

        let actions = app.update(Msg::Key(key(KeyCode::Enter)));
        let [Action::OpenSessionRelocation { bulk, destination }] = actions.as_slice() else {
            panic!("{RELOCATION_CHANGED_ERR}");
        };
        let inventory = relocation_inventory(&storage, [app.state.session.as_ref()]).unwrap();
        let preview_version = inventory[0].write_version;
        app.open_session_relocation(inventory, *bulk, destination.clone(), 0);
        app.checkpoint_now();
        writer.save_sync(Arc::clone(&app.state.session)).unwrap();
        let owned_version = app
            .state
            .session
            .as_ref()
            .clone()
            .persisted_write_version()
            .unwrap();
        assert!(owned_version > preview_version);
        assert!(
            load_app_session(app.state.session.id, &storage)
                .unwrap()
                .meta
                .input_draft
                .is_none()
        );
        if external {
            let mut other = load_app_session(app.state.session.id, &storage).unwrap();
            other.set_title(RELOCATION_EXTERNAL_TITLE.into());
            other.save(&storage).unwrap();
        }

        let actions = app.update(Msg::Key(key(KeyCode::Enter)));
        let [Action::RelocateSessions { request, donor }] = actions.as_slice() else {
            panic!("{RELOCATION_CHANGED_ERR}");
        };
        assert_eq!(request.sessions[0].write_version, preview_version);
        let mut request = request.clone();
        let current = relocation_inventory(&storage, [app.state.session.as_ref()]).unwrap();
        let result = reconcile_relocation_live_version(
            &mut request.sessions[0],
            &app.state.session,
            &current,
        );
        if external {
            assert_eq!(result, Err(RELOCATION_CHANGED_ERR.into()));
            assert_eq!(request.sessions[0].write_version, preview_version);
            assert_eq!(
                load_app_session(app.state.session.id, &storage)
                    .unwrap()
                    .title,
                RELOCATION_EXTERNAL_TITLE
            );
        } else {
            result.unwrap();
            assert_eq!(request.sessions[0].write_version, owned_version);
            validate_relocation_selection(&request, &current, donor.as_ref()).unwrap();
        }
        drop(app);
        Arc::try_unwrap(writer)
            .ok()
            .unwrap()
            .shutdown_checked(WRITER_DRAIN_TIMEOUT)
            .unwrap();
    }

    #[test]
    fn the_screen_shares_its_state_dirs_writer_and_hears_its_notices() {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let headless = SessionWriter::shared(&storage);
        let (warn_tx, warn_rx) = flume::unbounded();

        let screen = session_writer(&storage, warn_tx);

        assert!(Arc::ptr_eq(&screen, &headless));
        let blocked = temp.path().join(BLOCKED_WORKSPACE_PARENT);
        fs::write(&blocked, []).unwrap();
        headless.persist_workspace_tabs(blocked.join(REMOTE_ROOT), WorkspaceTabs::default());
        warn_rx.recv_timeout(WRITER_DRAIN_TIMEOUT).unwrap();
    }

    #[test_case(false; "last_holder_stops_it")]
    #[test_case(true; "another_holder_refuses")]
    fn relocation_stops_the_writer_only_as_its_last_holder(shared: bool) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let screen = session_writer(&storage, flume::unbounded().0);
        let headless = shared.then(|| SessionWriter::shared(&storage));
        let session = Arc::new(AppSession::new(RELOCATION_MODEL, RELOCATION_SOURCE));
        screen.send(Arc::clone(&session));

        let stopped = stop_writer_for_relocation(screen);

        assert_eq!(
            stopped.err().as_deref(),
            shared.then_some(WRITER_STILL_SHARED)
        );
        assert!(load_app_session(session.id, &storage).is_ok());
        if let Some(headless) = headless {
            headless
                .flushed()
                .recv_timeout(WRITER_DRAIN_TIMEOUT)
                .unwrap()
                .unwrap();
        }
    }

    #[test_case(false; "unsaved_blank_current")]
    #[test_case(true; "owned_deleted_blank_current")]
    fn relocation_inventory_keeps_blank_live_sessions_until_final_save(deleted: bool) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let source = TempDir::new().unwrap();
        let writer = Arc::new(SessionWriter::new(storage.clone(), flume::unbounded().0));
        let mut app = relocation_app(storage.clone(), source.path(), Arc::clone(&writer));
        if deleted {
            app.update(Msg::Paste(RELOCATION_DRAFT.into()));
            app.checkpoint_now();
            writer.save_sync(Arc::clone(&app.state.session)).unwrap();
            app.input_box.set_input(String::new());
            app.checkpoint_now();
            writer.delete_sync(app.state.session.id).unwrap();
        }
        assert!(!app.has_content());
        let database = SessionDatabase::open_state(&storage).unwrap();
        assert!(database.local_session_locations().unwrap().is_empty());
        let inventory = relocation_inventory(&storage, [app.state.session.as_ref()]).unwrap();
        let mut expected = inventory[0].clone();
        assert_eq!(expected.id, app.state.session.id);
        reconcile_relocation_live_version(&mut expected, &app.state.session, &inventory).unwrap();
        app.checkpoint_now();
        writer.save_sync(Arc::clone(&app.state.session)).unwrap();
        let current = database.local_session_locations().unwrap();
        reconcile_relocation_live_version(&mut expected, &app.state.session, &current).unwrap();
        validate_relocation_selection(
            &SessionRelocation {
                sessions: vec![expected],
                source_cwd: Some(app.state.session.cwd.clone()),
                destination: RELOCATION_DESTINATION.into(),
                include_project_usage: true,
                keep_plan: false,
            },
            &current,
            None,
        )
        .unwrap();
        assert!(!session_has_content(
            &load_app_session(app.state.session.id, &storage).unwrap(),
            app.ui_config.default_mode,
        ));
        drop(app);
        Arc::try_unwrap(writer)
            .ok()
            .unwrap()
            .shutdown_checked(WRITER_DRAIN_TIMEOUT)
            .unwrap();
    }

    #[test_case("unchanged", false; "unchanged")]
    #[test_case("empty", true; "empty_selection")]
    #[test_case("duplicate", true; "duplicate_ids")]
    #[test_case("id", true; "replaced_id")]
    #[test_case("cwd", true; "moved_selection")]
    #[test_case("version", true; "changed_write_version")]
    #[test_case("donor_id", true; "deleted_donor")]
    #[test_case("donor_cwd", true; "moved_donor")]
    #[test_case("donor_version", false; "donor_content_change_allowed")]
    #[test_case("member_added", true; "bulk_member_added")]
    #[test_case("member_removed", true; "bulk_member_removed")]
    #[test_case("individual", false; "individual_move_allows_unselected_sibling")]
    #[test_case("metadata", false; "display_metadata_not_identity")]
    fn relocation_selection_checks_exact_identity_and_bulk_membership(change: &str, refused: bool) {
        let selected = relocation_location(RELOCATION_SOURCE);
        let donor = relocation_location(RELOCATION_DESTINATION);
        let mut current = vec![selected.clone(), donor.clone()];
        let mut request = SessionRelocation {
            sessions: vec![selected],
            source_cwd: Some(RELOCATION_SOURCE.into()),
            destination: RELOCATION_DESTINATION.into(),
            include_project_usage: true,
            keep_plan: false,
        };
        match change {
            "empty" => request.sessions.clear(),
            "duplicate" => request.sessions.push(request.sessions[0].clone()),
            "id" => current[0].id = SessionId::generate(),
            "cwd" => current[0].cwd = RELOCATION_DESTINATION.into(),
            "version" => current[0].write_version += 1,
            "donor_id" => current[1].id = SessionId::generate(),
            "donor_cwd" => current[1].cwd = RELOCATION_SOURCE.into(),
            "donor_version" => current[1].write_version += 1,
            "member_added" => current.push(relocation_location(RELOCATION_SOURCE)),
            "member_removed" => request
                .sessions
                .push(relocation_location(RELOCATION_SOURCE)),
            "individual" => {
                request.source_cwd = None;
                request.include_project_usage = false;
                current.push(relocation_location(RELOCATION_SOURCE));
            }
            "metadata" => {
                current[0].title = RELOCATION_EXTERNAL_TITLE.into();
                current[0].updated_at += 1;
            }
            "unchanged" => {}
            _ => unreachable!(),
        }
        assert_eq!(
            validate_relocation_selection(&request, &current, Some(&(donor.id, donor.cwd))),
            if refused {
                Err(RELOCATION_CHANGED_ERR.into())
            } else {
                Ok(())
            },
        );
    }

    #[test_case("id"; "live_id_changed")]
    #[test_case("cwd"; "live_cwd_changed")]
    #[test_case("missing"; "stored_row_missing")]
    #[test_case("older"; "live_lineage_older_than_preview")]
    fn relocation_live_reconcile_refuses_identity_and_version_regressions(change: &str) {
        let mut session = AppSession::new(RELOCATION_MODEL, RELOCATION_SOURCE);
        session.set_persisted_write_version(Some(RELOCATION_VERSION));
        let mut expected = relocation_location(RELOCATION_SOURCE);
        expected.id = session.id;
        let mut current = vec![expected.clone()];
        match change {
            "id" => session.id = SessionId::generate(),
            "cwd" => session.set_cwd(RELOCATION_DESTINATION.into()),
            "missing" => current.clear(),
            "older" => expected.write_version += 1,
            _ => unreachable!(),
        }
        let unchanged = expected.clone();
        assert_eq!(
            reconcile_relocation_live_version(&mut expected, &session, &current),
            Err(RELOCATION_CHANGED_ERR.into())
        );
        assert_eq!(expected, unchanged);
    }

    /// Another session's reverted files would block the move, so a new
    /// worktree is refused before it is created. A revert of its
    /// conversation alone does not.
    #[test_case(false, None, false; "clean_source_allowed")]
    #[test_case(true, None, false; "sibling_conversation_revert_allowed")]
    #[test_case(true, Some(json!({})), true; "sibling_file_revert_refused")]
    fn a_new_worktree_waits_for_pending_reverts_in_its_source(
        pending: bool,
        file_status: Option<Value>,
        refused: bool,
    ) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let workspace = TempDir::new().unwrap();
        let cwd = workspace.path().canonicalize().unwrap();
        let cwd = cwd.to_str().unwrap();
        let mut moving = AppSession::new(RELOCATION_MODEL, cwd);
        moving.save(&storage).unwrap();
        let mut sibling = AppSession::new(RELOCATION_MODEL, cwd);
        sibling.title = SIBLING_TITLE.into();
        if pending {
            sibling.meta.pending_revert = Some(PendingConversationRevert {
                original_head: None,
                target_head: None,
                file_status,
            });
        }
        sibling.save(&storage).unwrap();
        let database = SessionDatabase::open_state(&storage).unwrap();

        let result = refuse_pending_source_revert(&database, cwd, &[moving.id]);

        if refused {
            assert_eq!(
                result,
                Err(format!(
                    "Session \"{SIBLING_TITLE}\" ({}) {SOURCE_REVERT_ERR}",
                    sibling.id
                ))
            );
        } else {
            result.unwrap();
        }
    }

    #[test_case(KeyModifiers::NONE, 3 ; "a plain notch is the configured size")]
    #[test_case(KeyModifiers::ALT, 12 ; "alt multiplies it")]
    #[test_case(KeyModifiers::SHIFT, 3 ; "shift is left to the terminal")]
    fn alt_is_the_only_modifier_the_wheel_reads(modifiers: KeyModifiers, expected: u32) {
        assert_eq!(scroll_step(modifiers, 3), expected, "{WRONG_STEP}");
    }

    #[test]
    fn fork_draft_makes_empty_history_session_restorable() {
        let mut session = AppSession::new("test-model", "/tmp");
        let image = ImageSource::new(ImageMediaType::Png, Arc::from("aW1hZ2U="));

        install_fork_draft(
            &mut session,
            ForkDraft {
                text: "edit me".into(),
                images: vec![image.clone()],
            },
        );

        assert!(session_has_content(&session, StoredMode::Plan));
        assert_eq!(session.meta.input_draft.as_deref(), Some("edit me"));
        assert_eq!(session.meta.input_draft_images.len(), 1);
        assert_eq!(session.meta.input_draft_images, [StoredImage::from(&image)]);
        assert!(session.messages().is_empty());
    }

    fn done_event() -> AgentEvent {
        AgentEvent::Done {
            usage: TokenUsage::default(),
            num_turns: 1,
            reason: DoneReason::EndTurn,
        }
    }

    fn due_completion() -> RunNotificationState {
        let mut state = RunNotificationState::default();
        state.on_done(&done_event());
        state.on_drain();
        state
    }

    #[test_case(DoneReason::EndTurn, PaneState::Done; "completed")]
    #[test_case(DoneReason::Cancelled, PaneState::Idle; "cancelled")]
    #[test_case(DoneReason::MaxTurns, PaneState::Error; "turn_limit")]
    #[test_case(DoneReason::MaxTokens, PaneState::Error; "token_limit")]
    fn program_outcome_waits_for_drain_and_survives_notification_delivery(
        reason: DoneReason,
        expected: PaneState,
    ) {
        let mut state = RunNotificationState::default();
        state.on_done(&AgentEvent::Done {
            usage: TokenUsage::default(),
            num_turns: 1,
            reason,
        });
        assert_eq!(
            state
                .pane_status(PaneStatus::new(PaneState::Idle), state.waiting_for_drain())
                .state,
            PaneState::Working
        );
        state.on_drain();
        state.reconcile(None, SessionStatus::Idle, true, true);
        assert_eq!(
            state
                .pane_status(PaneStatus::new(PaneState::Idle), false)
                .state,
            expected
        );
    }

    #[test]
    fn terminal_error_is_retained_until_new_work() {
        let mut state = RunNotificationState::default();
        state.on_done(&AgentEvent::Error {
            message: STATUS_ERROR.into(),
        });
        assert_eq!(
            state
                .pane_status(PaneStatus::new(PaneState::Idle), state.waiting_for_drain())
                .state,
            PaneState::Working
        );
        state.on_drain();
        assert_eq!(
            state
                .pane_status(PaneStatus::new(PaneState::Idle), false)
                .state,
            PaneState::Error
        );
        state.on_queue_item_consumed();
        assert_eq!(
            state
                .pane_status(PaneStatus::new(PaneState::Idle), false)
                .state,
            PaneState::Idle
        );
    }

    #[test]
    fn recoverable_tool_error_does_not_finish_the_program() {
        let mut state = RunNotificationState::default();
        state.on_done(&AgentEvent::ToolDone(Box::new(ToolDoneEvent::error(
            PERMISSION_ID.into(),
            STATUS_ERROR,
        ))));
        assert!(!state.waiting_for_drain());
        assert_eq!(state.outcome, None);
        assert_eq!(
            state
                .pane_status(PaneStatus::new(PaneState::Working), false)
                .state,
            PaneState::Working
        );
    }

    #[test_case(RunNotificationState::on_queue_item_consumed; "queued_followup")]
    #[test_case(RunNotificationState::reset; "new_run_or_cancel")]
    #[test_case(RunNotificationState::on_manual_exit; "manual_exit")]
    fn interrupted_completion_does_not_reappear_after_drain(
        interrupt: fn(&mut RunNotificationState),
    ) {
        let mut state = RunNotificationState::default();
        state.on_done(&done_event());
        interrupt(&mut state);
        state.on_drain();
        assert_eq!(
            state
                .pane_status(PaneStatus::new(PaneState::Idle), false)
                .state,
            PaneState::Idle
        );
    }

    #[test_case(false; "unfocused")]
    #[test_case(true; "focused")]
    fn program_status_suppresses_legacy_completion_but_preserves_automation_notices(focused: bool) {
        let mut state = due_completion();
        state.on_automation_event(&notice_event(Some(NOTICE_FIRE_ID)));
        assert_eq!(
            state.reconcile_notices(focused),
            (!focused).then(automation_notice)
        );
        assert_eq!(state.reconcile_notices(false), None);
        assert_eq!(
            state
                .pane_status(PaneStatus::new(PaneState::Idle), false)
                .state,
            PaneState::Done
        );
    }

    #[test_case(PaneState::Working, false, PaneState::Working; "app_work")]
    #[test_case(PaneState::Idle, true, PaneState::Working; "background_work")]
    #[test_case(PaneState::Blocked(None), true, PaneState::Blocked(None); "blocked_while_busy")]
    fn live_work_outranks_a_pending_program_outcome(
        status: PaneState,
        busy: bool,
        expected: PaneState,
    ) {
        let state = due_completion();
        assert_eq!(
            state.pane_status(PaneStatus::new(status), busy).state,
            expected
        );
        assert_eq!(
            state
                .pane_status(PaneStatus::new(PaneState::Idle), false)
                .state,
            PaneState::Done
        );
    }

    #[test_case(PaneState::Idle, PaneState::Done, PaneState::Done; "done_over_idle")]
    #[test_case(PaneState::Done, PaneState::Error, PaneState::Error; "error_over_done")]
    #[test_case(PaneState::Error, PaneState::Working, PaneState::Working; "work_over_error")]
    #[test_case(PaneState::Working, PaneState::Blocked(None), PaneState::Blocked(None); "blocked_over_work")]
    fn pane_program_status_aggregates_all_sessions(
        first: PaneState,
        second: PaneState,
        expected: PaneState,
    ) {
        assert_eq!(
            pane::aggregate([first, second].map(PaneStatus::new)).state,
            expected
        );
        assert_eq!(
            pane::aggregate([second, first].map(PaneStatus::new)).state,
            expected
        );
    }

    #[test_case(PaneState::Done, true, false, PaneState::Done; "exit_on_done")]
    #[test_case(PaneState::Error, true, false, PaneState::Error; "exit_on_error")]
    #[test_case(PaneState::Working, false, false, PaneState::Idle; "manual_exit_working")]
    #[test_case(PaneState::Blocked(None), false, false, PaneState::Idle; "manual_exit_blocked")]
    #[test_case(PaneState::Done, false, false, PaneState::Idle; "manual_exit_done")]
    #[test_case(PaneState::Working, false, true, PaneState::Error; "fatal_ui_error")]
    fn program_status_exit_lifetime(
        status: PaneState,
        exit_on_done: bool,
        failed: bool,
        expected: PaneState,
    ) {
        assert_eq!(exit_pane_state(status, exit_on_done, failed), expected);
    }

    #[test_case(true, false, false, false => true; "clean_start")]
    #[test_case(false, false, false, false => false; "turned_off")]
    #[test_case(true, true, false, false => false; "initial_prompt")]
    #[test_case(true, false, true, false => false; "exit_on_done")]
    #[test_case(true, false, false, true => false; "dialog_open")]
    fn changelog_opens_only_on_a_clean_start(
        enabled: bool,
        has_initial_prompt: bool,
        exit_on_done: bool,
        dialog_open: bool,
    ) -> bool {
        changelog_open_now(enabled, has_initial_prompt, exit_on_done, dialog_open)
    }

    #[test_case(Event::FocusGained, false; "focus_is_not_acknowledgment")]
    #[test_case(Event::Resize(80, 24), false; "resize_is_not_acknowledgment")]
    #[test_case(Event::Key(key(KeyCode::Enter)), true; "key_acknowledges")]
    #[test_case(Event::KeyWithText { key: key(KeyCode::Enter), text: None }, true; "associated_key_acknowledges")]
    #[test_case(Event::KeyWithText { key: KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Release), text: None }, false; "associated_release_does_not_acknowledge")]
    #[test_case(Event::Paste(PLANNED_PROMPT.into()), true; "paste_acknowledges")]
    fn program_outcome_requires_user_interaction(event: Event, expected: bool) {
        assert_eq!(acknowledges_pane_status(&event), expected);
    }

    #[test_case(STATUS_RUN_ID, false, true; "current_parent")]
    #[test_case(STATUS_RUN_ID + 1, false, false; "stale_run")]
    #[test_case(STATUS_RUN_ID, true, false; "child_completion")]
    fn completion_filters_current_top_level_run(run_id: u64, child: bool, expected: bool) {
        let envelope = Envelope {
            event: done_event(),
            run_id,
            subagent: child.then(|| SubagentInfo {
                parent_tool_use_id: PERMISSION_ID.into(),
                task_id: PERMISSION_ID.into(),
                name: PERMISSION_TOOL.into(),
                prompt: None,
                model: None,
                thinking: None,
                fast: false,
                steer_tx: None,
                control: None,
            }),
            task: None,
            workflow: None,
        };
        assert_eq!(is_current_top_level(STATUS_RUN_ID, &envelope), expected);
    }

    #[test]
    fn completion_waits_for_queue_drain() {
        let mut state = RunNotificationState {
            response_candidate: Some("done".into()),
            ..RunNotificationState::default()
        };

        state.on_done(&done_event());
        assert!(state.waiting_for_drain());
        assert_eq!(
            state.reconcile(None, SessionStatus::Idle, true, false),
            None
        );

        state.on_drain();
        assert!(!state.waiting_for_drain());
        assert_eq!(
            state.reconcile(None, SessionStatus::Idle, true, false),
            Some(Notification::TurnComplete {
                response: Some("done".into())
            })
        );
    }

    #[test_case(SessionStatus::Idle, true, false, true ; "fires_when_settled_and_unfocused")]
    #[test_case(SessionStatus::Idle, true, true, false ; "focused_terminal_swallows")]
    #[test_case(SessionStatus::Idle, false, false, false ; "queued_message_swallows")]
    #[test_case(SessionStatus::Working, true, false, false ; "busy_session_swallows")]
    fn due_completion_is_decided_on_first_reconcile(
        status: SessionStatus,
        queue_empty: bool,
        terminal_focused: bool,
        fires: bool,
    ) {
        let mut state = due_completion();

        let first = state.reconcile(None, status, queue_empty, terminal_focused);
        assert_eq!(first.is_some(), fires);
        assert_eq!(
            state.reconcile(None, SessionStatus::Idle, true, false),
            None
        );
    }

    #[test]
    fn prompt_wins_over_completion_and_is_not_repeated_unchanged() {
        let prompt = Notification::QuestionRequested;
        let mut state = due_completion();

        assert_eq!(
            state.reconcile(Some(prompt.clone()), SessionStatus::Idle, true, false),
            Some(prompt.clone())
        );
        assert_eq!(
            state.reconcile(Some(prompt), SessionStatus::NeedsInput, true, false),
            None
        );
        assert_eq!(
            state.reconcile(None, SessionStatus::Idle, true, false),
            None
        );
    }

    fn automation_notice() -> Notification {
        Notification::AutomationNotice {
            automation: NOTICE_AUTOMATION.into(),
            text: NOTICE_TEXT.into(),
        }
    }

    fn notice_event(fire_id: Option<&str>) -> AutomationEvent {
        AutomationEvent::Notice {
            automation: NOTICE_AUTOMATION.into(),
            fire_id: fire_id.map(str::to_owned),
            text: NOTICE_TEXT.into(),
        }
    }

    #[test_case(notice_event(Some(NOTICE_FIRE_ID)), Some(automation_notice()) ; "a_firings_notify")]
    #[test_case(notice_event(None), None ; "an_arming_refusal")]
    #[test_case(AutomationEvent::SaveSession, None ; "another_event")]
    fn only_a_firings_notify_reaches_the_terminal(
        event: AutomationEvent,
        expected: Option<Notification>,
    ) {
        let mut state = RunNotificationState::default();
        state.on_automation_event(&event);

        assert_eq!(
            state.reconcile(None, SessionStatus::Working, true, false),
            expected
        );
    }

    #[test_case(false, true ; "fires_when_unfocused")]
    #[test_case(true, false ; "focused_terminal_swallows")]
    fn automation_notice_is_decided_on_first_reconcile(terminal_focused: bool, fires: bool) {
        let mut state = RunNotificationState::default();
        state.on_automation_event(&notice_event(Some(NOTICE_FIRE_ID)));

        let first = state.reconcile(None, SessionStatus::Working, true, terminal_focused);
        assert_eq!(first, fires.then(automation_notice));
        assert_eq!(
            state.reconcile(None, SessionStatus::Working, true, false),
            None
        );
    }

    #[test_case(Some(Notification::QuestionRequested), Notification::QuestionRequested ; "prompt_outranks_notice")]
    #[test_case(None, automation_notice() ; "notice_outranks_completion")]
    fn automation_notice_ranks_between_prompts_and_completions(
        attention: Option<Notification>,
        expected: Notification,
    ) {
        let mut state = due_completion();
        state.on_automation_event(&notice_event(Some(NOTICE_FIRE_ID)));

        assert_eq!(
            state.reconcile(attention, SessionStatus::Idle, true, false),
            Some(expected)
        );
    }

    #[test]
    fn notification_selection_prefers_priority_then_session_order() {
        let completion = Notification::TurnComplete { response: None };
        let first_prompt = Notification::QuestionRequested;
        let second_prompt = Notification::AuthenticationRequired;

        let selected = select_notification(None, Some(completion));
        let selected = select_notification(selected, Some(first_prompt.clone()));
        let selected = select_notification(selected, Some(second_prompt));

        assert_eq!(selected, Some(first_prompt));
    }

    #[cfg(not(windows))]
    #[test]
    fn focus_events_map_to_terminal_focus_state() {
        assert_eq!(terminal_focus_event(&Event::FocusGained), Some(true));
        assert_eq!(terminal_focus_event(&Event::FocusLost), Some(false));
        assert_eq!(terminal_focus_event(&Event::Resize(80, 24)), None);
    }

    #[test_case(ColorScheme::Dark; "dark")]
    #[test_case(ColorScheme::Light; "light")]
    fn appearance_reports_do_not_prove_terminal_focus(scheme: ColorScheme) {
        let event = Event::ColorSchemeChanged(scheme);
        assert_eq!(terminal_focus_event(&event), None);
        assert!(!terminal_input_proves_focus(&event));
    }

    #[cfg(not(windows))]
    #[test]
    fn interactive_input_proves_terminal_focus() {
        let release = crossterm::event::KeyEvent {
            code: crossterm::event::KeyCode::Enter,
            modifiers: crossterm::event::KeyModifiers::NONE,
            kind: KeyEventKind::Release,
            state: crossterm::event::KeyEventState::NONE,
        };

        assert!(terminal_input_proves_focus(&Event::Key(
            crate::components::key(crossterm::event::KeyCode::Enter)
        )));
        assert!(terminal_input_proves_focus(&Event::Paste("text".into())));
        assert!(!terminal_input_proves_focus(&Event::Key(release)));
        assert!(!terminal_input_proves_focus(&Event::Resize(80, 24)));
    }

    #[test]
    fn shell_results_do_not_replace_existing_preamble() {
        let mut preamble = vec![Message::observation(OBSERVATION.into())];

        prepend_preamble(
            &mut preamble,
            vec![Message::observation(SHELL_RESULT.into())],
        );

        let text = preamble.iter().map(Message::user_text).collect::<Vec<_>>();
        assert_eq!(text, [Some(SHELL_RESULT), Some(OBSERVATION)]);
    }

    #[test_case(1, 0 ; "background_subagent")]
    #[test_case(0, 1 ; "shell_command")]
    fn active_workspace_work_is_not_quiescent(background_tasks: usize, shell_commands: usize) {
        assert!(!runtime_state_quiescent(
            SessionStatus::Idle,
            true,
            background_tasks,
            shell_commands,
            false,
        ));
    }

    #[test_case(true, true, false, 0, 0 ; "app_work")]
    #[test_case(false, false, false, 0, 0 ; "queued_prompt")]
    #[test_case(false, true, true, 0, 0 ; "processing_queue")]
    #[test_case(false, true, false, 1, 0 ; "background_subagent")]
    #[test_case(false, true, false, 0, 1 ; "shell_command")]
    fn active_work_reports_working(
        app_working: bool,
        queue_empty: bool,
        queue_processing: bool,
        background_tasks: usize,
        shell_commands: usize,
    ) {
        let state = due_completion();
        assert_eq!(
            state
                .pane_status(
                    PaneStatus::new(PaneState::Idle),
                    runtime_busy(
                        app_working,
                        queue_empty,
                        queue_processing,
                        background_tasks,
                        shell_commands
                    ),
                )
                .state,
            PaneState::Working,
        );
    }

    #[test]
    fn blocker_outranks_active_work_and_keeps_its_label() {
        let blocked = PaneStatus {
            label: Some(HOST_BLOCKER.into()),
            ..PaneStatus::new(PaneState::Blocked(Some(BlockKind::Permission)))
        };

        assert_eq!(due_completion().pane_status(blocked.clone(), true), blocked);
    }

    #[test]
    fn quiescent_runtime_reports_idle() {
        assert_eq!(
            RunNotificationState::default().pane_status(PaneStatus::new(PaneState::Idle), false),
            PaneStatus::new(PaneState::Idle)
        );
    }

    #[test]
    fn every_session_on_the_same_canonical_workspace_must_be_quiescent() {
        let target = TempDir::new().unwrap();
        let other = TempDir::new().unwrap();
        let canonical = canonical_cwd(target.path()).unwrap();

        assert!(!matching_workspace_quiescent(
            &canonical,
            [(target.path(), true), (target.path(), false)]
        ));
        assert!(matching_workspace_quiescent(
            &canonical,
            [(target.path(), true), (other.path(), false)]
        ));
    }

    #[test]
    fn remote_workspace_quiescence_does_not_probe_local_paths() {
        let target = StoredWorkspaceBinding::local_from_cwd(REMOTE_ROOT);
        let same = StoredWorkspaceBinding::local_from_cwd(REMOTE_ROOT);
        let other = StoredWorkspaceBinding::local_from_cwd(REMOTE_OTHER);

        assert!(!matching_remote_workspace_quiescent(
            &target,
            [(Some(&same), true), (Some(&same), false)]
        ));
        assert!(matching_remote_workspace_quiescent(
            &target,
            [(Some(&same), true), (Some(&other), false)]
        ));
    }

    #[test]
    fn remote_focus_never_resolves_client_cwd() {
        use caudra_workspace::{
            ResourceId, ResourceScope, WorkspaceCursor, WorkspaceHandle, WorkspaceSession,
        };

        let local = StoredWorkspaceBinding::local_from_cwd(REMOTE_ROOT);
        let remote: StoredWorkspaceBinding = serde_json::from_str(
            &serde_json::to_string(&local)
                .unwrap()
                .replace("caudra:local:v1", "https://remote.example"),
        )
        .unwrap();
        let cursor = WorkspaceCursor::new(
            remote.binding(),
            ResourceScope::root(ResourceId::new(REMOTE_ROOT).unwrap()),
            0,
            remote.cwd_handle().clone(),
        );
        let remote = remote.with_cursor(cursor.clone()).unwrap();
        let workspace = WorkspaceSession::new(
            WorkspaceHandle::new(
                remote.binding().authority().clone(),
                Default::default(),
                Default::default(),
            )
            .unwrap(),
            remote.binding().clone(),
            cursor,
        )
        .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("does-not-exist");
        let session = AppSession::new_with_workspace(
            "test/model",
            &missing.to_string_lossy(),
            remote.clone(),
        );
        validate_session_focus(&session, Some(&workspace)).unwrap();
        assert!(!missing.exists());
        assert!(validate_session_focus(&session, None).is_err());
        let local = AppSession::new("test/model", &missing.to_string_lossy());
        assert!(validate_session_focus(&local, Some(&workspace)).is_err());
        let canary_dir = tempfile::tempdir_in(".").unwrap();
        let canary_path = canary_dir.path().join("client-canary");
        let logical_path = format!(
            "{}/client-canary",
            canary_dir.path().file_name().unwrap().to_str().unwrap()
        );
        const CANARY: &[u8] = b"client file must remain untouched";
        std::fs::write(&canary_path, CANARY).unwrap();
        let session = AppSession::new_with_workspace("test/model", &logical_path, remote);
        validate_session_focus(&session, Some(&workspace)).unwrap();
        assert_eq!(std::fs::read(&canary_path).unwrap(), CANARY);
    }

    #[test]
    fn cwd_change_requires_every_tab_idle_and_without_pending_reverts() {
        assert_eq!(
            cwd_change_blocker([(true, false), (false, false)]),
            Some(CWD_BUSY_ERR)
        );
        assert_eq!(
            cwd_change_blocker([(true, false), (true, true)]),
            Some(CWD_REVERT_ERR)
        );
        assert_eq!(cwd_change_blocker([(true, false), (true, false)]), None);
    }

    #[test]
    fn focus_validation_admits_a_stored_session_from_another_cwd_while_it_exists() {
        let other = TempDir::new().unwrap();
        let session = AppSession::new("test-model", &other.path().to_string_lossy());

        validate_session_cwd(&session).unwrap();
        drop(other);
        assert!(validate_session_cwd(&session).is_err());
    }

    #[test]
    fn a_tab_in_another_root_takes_its_project_and_servers_from_that_root() {
        let (process_tab, ctx) = idle_runtime_with_context();
        let process_root = ctx.permissions.project_cwd();
        let other = TempDir::new().unwrap();
        let session = AppSession::new(
            &process_tab.app.state.session.model,
            &other.path().to_string_lossy(),
        );

        let other_tab = ctx.spawn_fresh_runtime(&session, None).unwrap();

        assert_eq!(
            other_tab.app.permissions.project_cwd(),
            canonical_cwd(other.path()).unwrap()
        );
        assert_eq!(process_tab.app.permissions.project_cwd(), process_root);
        assert_eq!(ctx.permissions.project_cwd(), process_root);
        assert!(!Arc::ptr_eq(&other_tab.mcp, &ctx.mcp));
        assert!(Arc::ptr_eq(&process_tab.mcp, &ctx.mcp));
        for runtime in [process_tab, other_tab] {
            runtime.handles.cancel();
        }
    }

    #[test_case(0, &[0, 2] ; "from_a_tab_in_the_process_root")]
    #[test_case(1, &[0, 1, 2] ; "from_a_hub_tab_in_another_root")]
    fn cd_leaves_a_hub_tab_in_another_root_where_it_is(asking: usize, expected: &[usize]) {
        let process = TempDir::new().unwrap();
        let hub = TempDir::new().unwrap();
        let process_root = canonical_cwd(process.path()).unwrap();
        let roots = [process.path(), hub.path(), process.path(), hub.path()];

        assert_eq!(
            tabs_moving_with_cd(roots.into_iter(), asking, &process_root),
            expected
        );
    }

    #[test_case(3, 1, &[0, 1, 0] ; "the_focused_tab")]
    #[test_case(2, 5, &[0, 1] ; "a_focus_past_the_last_tab")]
    fn command_line_automations_arm_only_the_tab_that_takes_focus(
        tabs: usize,
        focused: usize,
        expected: &[usize],
    ) {
        let launch = vec![ProfileArming {
            name: LAUNCH_AUTOMATION.into(),
            args: None,
        }];

        let armed: Vec<usize> = launch_armings(tabs, focused, launch)
            .iter()
            .map(Vec::len)
            .collect();

        assert_eq!(armed, expected);
    }

    /// A fresh session whose agent loop waits for its first prompt, after the context it was
    /// spawned in, which holds the host the session runs in a slot of. The context comes first,
    /// so it drops after the runtime, as the TUI's host stops only after its tabs.
    pub(super) fn idle_runtime() -> (SpawnCtx, SessionRuntime) {
        let (runtime, ctx) = idle_runtime_with_context();
        (ctx, runtime)
    }

    /// [`idle_runtime`] and the context it was spawned in. The tokenizer is
    /// warmed first: cold, it loads inside the new agent's startup, on the one
    /// executor thread an adopted ACP host shares, so a caller's first reply
    /// deadline would wait on it.
    pub(super) fn idle_runtime_with_context() -> (SessionRuntime, SpawnCtx) {
        idle_runtime_configured(|_| {})
    }

    /// [`idle_runtime_with_context`] running background tasks, as a tab of an interactive
    /// TUI does.
    pub(super) fn idle_runtime_with_background() -> (SessionRuntime, SpawnCtx) {
        let (runtime, ctx) = idle_runtime_configured(|ctx| ctx.background_enabled = true);
        assert!(
            test_host::runtime_tasks(&runtime.handles).is_some(),
            "{NO_BACKGROUND}"
        );
        (runtime, ctx)
    }

    /// [`idle_runtime_with_context`] with [`tripwire_writer`] in the tab.
    pub(super) fn idle_runtime_tripwired() -> (SessionRuntime, SpawnCtx) {
        idle_runtime_configured(tripwire_writer)
    }

    /// Gives the tab a writer apart from the one the process shares with its runtime, so a pin
    /// sees a write or a wait of the tab's own: the shared writer cannot tell whose it was.
    pub(super) fn tripwire_writer(ctx: &mut SpawnCtx) {
        ctx.storage_writer = Arc::new(SessionWriter::new(
            ctx.storage.clone(),
            flume::unbounded().0,
        ));
    }

    pub(super) fn idle_runtime_configured(
        configure: impl FnOnce(&mut SpawnCtx),
    ) -> (SessionRuntime, SpawnCtx) {
        estimate_tokens("");
        let mut source = plan_app();
        let mut ctx = plan_spawn_context(&mut source);
        configure(&mut ctx);
        let runtime = ctx
            .spawn_fresh_runtime(&source.state.session, None)
            .unwrap();
        (runtime, ctx)
    }

    /// A tab over the session `prepare` leaves in the app, stored first, as a runtime that
    /// writes the session opens it from the store. The tab's own writer has written nothing.
    pub(super) fn stored_runtime_prepared(
        prepare: impl FnOnce(&mut App, &mut SpawnCtx),
    ) -> (SessionRuntime, SpawnCtx) {
        estimate_tokens("");
        let mut source = plan_app();
        let mut ctx = plan_spawn_context(&mut source);
        prepare(&mut source, &mut ctx);
        let session = AppSession::clone(&source.state.session);
        SessionWriter::new(ctx.storage.clone(), flume::unbounded().0)
            .save_sync(Arc::new(session.clone()))
            .unwrap();
        let lease = SessionLease::acquire(&ctx.storage, session.id).unwrap();
        let tab = SessionTab {
            session,
            lease: Arc::new(lease),
            link_private: false,
            cursor: None,
            stopping: None,
        };
        let runtime = ctx
            .spawn_runtime(tab, Vec::new(), LoadProgress::SILENT)
            .unwrap();
        (runtime, ctx)
    }

    /// A terminal of no size that writes nothing until it draws, which a test
    /// never asks it to.
    pub(super) fn undrawn_terminal() -> DefaultTerminal {
        Terminal::with_options(
            CrosstermBackend::new(io::stdout()),
            TerminalOptions {
                viewport: Viewport::Fixed(Rect::default()),
            },
        )
        .unwrap()
    }

    /// An event loop over `sessions` that reads no input and probes no
    /// terminal, the first of them focused.
    pub(super) fn quiet_event_loop(
        terminal: &mut DefaultTerminal,
        sessions: Vec<SessionRuntime>,
        ctx: SpawnCtx,
        config_reload: ConfigReload,
    ) -> EventLoop<'_> {
        let (warn_tx, warn_rx) = flume::unbounded();
        let (title_tx, title_rx) = flume::unbounded();
        let (opening_tx, opening_rx) = flume::unbounded();
        let (retitled_tx, retitled_rx) = flume::unbounded();
        let (caveat_tx, caveat_rx) = flume::unbounded();
        let (resumed_tx, resumed_rx) = flume::unbounded();
        EventLoop {
            linked: None,
            terminal,
            sessions,
            focused: 0,
            started: Instant::now(),
            last_focused: None,
            last_workspace_tabs: None,
            terminal_focused: true,
            loading: LoadingScreen::idle(),
            pane_signals: PaneSignals::silent(),
            ctx,
            input: InputReader::detached(),
            auto_theme: None,
            warn_rx,
            warn_tx,
            title_rx,
            title_tx,
            opening_rx,
            opening_tx,
            retitled_rx,
            retitled_tx,
            caveat_rx,
            caveat_tx,
            pending_opens: VecDeque::new(),
            resumed_rx,
            resumed_tx,
            ui_action_rx: flume::unbounded().1,
            worktrees: Backend::git(None),
            host_workspaces: None,
            _model_fetch_task: smol::spawn(async {}),
            models_discovered: flume::bounded(1).1,
            relocation: None,
            relocating: None,
            relocation_reserving: None,
            tab_saves: None,
            cd_saves: None,
            sandbox: None,
            sandbox_control: None,
            sandbox_workflows: Vec::new(),
            sandbox_reserving: None,
            config_reload,
            release_rx: None,
            releases: Vec::new(),
            local_removal: None,
            pointer: PointerOutput::new(false),
        }
    }

    #[test_case(false; "cancelled_run")]
    #[test_case(true; "retired_agent")]
    fn a_compaction_barrier_survives_cancel_but_not_agent_replacement(retired: bool) {
        const COMPACTED: u64 = 1;
        let (_ctx, mut runtime) = idle_runtime();
        let (tx, rx) = flume::unbounded();
        let sender = caudra_agent::EventSender::new(tx.clone(), runtime.app.run_id);
        sender
            .send(AgentEvent::CompactionDone {
                rewrite_generation: COMPACTED,
            })
            .unwrap();
        runtime.app.begin_main_cancel(true, true);
        if retired {
            runtime.handles.apply_to_app(&mut runtime.app);
        }
        let _ = runtime.handle_agent(Box::new(rx.recv().unwrap()));
        let event = AgentEvent::MessageStarted {
            id: MessageId::generate(),
            model: runtime.app.state.model.spec(),
            thinking: None,
        };
        caudra_agent::EventSender::new(tx, runtime.app.run_id)
            .send(event)
            .unwrap();
        let _ = runtime.handle_agent(Box::new(rx.recv().unwrap()));
        let expected = if retired { 0 } else { COMPACTED };
        assert_eq!(runtime.app.agent_rewrite_generation, expected);
        runtime.handles.cancel();
    }

    /// A compaction between runs that ends cancelled, which the tab never called off, notifies
    /// and reaches the tab's handlers as the failure the tab always saw; a turn the session
    /// cancelled stays a stop.
    #[test_case(AgentEvent::Compacting, PaneState::Error; "compaction")]
    #[test_case(AgentEvent::TextDelta { text: String::new() }, PaneState::Idle; "turn")]
    fn a_cancelled_compaction_ends_as_a_failure(first: AgentEvent, expected: PaneState) {
        let (_ctx, mut runtime) = idle_runtime();
        let (tx, rx) = flume::unbounded();
        let sender = caudra_agent::EventSender::new(tx, runtime.app.run_id);
        let cancelled = AgentEvent::Done {
            usage: TokenUsage::default(),
            num_turns: 0,
            reason: DoneReason::Cancelled,
        };
        for event in [first, cancelled] {
            sender.send(event).unwrap();
            let _ = runtime.handle_agent(Box::new(rx.recv().unwrap()));
        }
        runtime.notifications.on_drain();

        assert_eq!(
            runtime
                .notifications
                .pane_status(PaneStatus::new(PaneState::Idle), false)
                .state,
            expected
        );
        assert_eq!(
            matches!(runtime.app.status, Status::Error { .. }),
            expected == PaneState::Error
        );
        runtime.handles.cancel();
    }

    #[test_case(|_| {}, true; "fully_drained")]
    #[test_case(start_a_run, false; "stream_still_running")]
    #[test_case(leave_an_agent_event, false; "events_not_drained")]
    #[test_case(|runtime| runtime.app.cancelling_run = Some(runtime.app.run_id), false; "cancellation_not_settled")]
    fn shutdown_activity_only_claims_exact_totals_after_agent_drain(
        change: fn(&mut SessionRuntime),
        complete: bool,
    ) {
        let (_ctx, mut runtime) = idle_runtime();
        change(&mut runtime);
        runtime.settle_shutdown_activity();
        assert_eq!(
            runtime
                .app
                .state
                .session
                .meta
                .activity
                .as_ref()
                .unwrap()
                .complete,
            complete
        );
        runtime.handles.cancel();
    }

    #[test_case(|_| {}, PaneState::Done; "settled")]
    #[test_case(start_a_run, PaneState::Working; "new_work")]
    #[test_case(open_a_permission_prompt, PaneState::Blocked(Some(BlockKind::Permission)); "permission")]
    fn runtime_program_status_reconciles_live_app_and_outcome(
        change: fn(&mut SessionRuntime),
        expected: PaneState,
    ) {
        let (_ctx, mut runtime) = idle_runtime();
        runtime.notifications = due_completion();
        change(&mut runtime);
        assert_eq!(runtime.pane_status().state, expected);
        runtime.handles.cancel();
    }

    #[test_case(false, PaneState::Working; "live_agent_must_drain")]
    #[test_case(true, PaneState::Error; "stopped_agent_cannot_drain")]
    fn startup_failure_without_exit_on_done_resolves_program_status(
        agent_stopped: bool,
        expected: PaneState,
    ) {
        let (_ctx, mut runtime) = idle_runtime();
        assert!(!runtime.app.exit_on_done);
        runtime.notifications.on_done(&AgentEvent::Error {
            message: STATUS_ERROR.into(),
        });
        assert_eq!(
            runtime.pane_status_with_agent_stopped(agent_stopped).state,
            expected
        );
        runtime.handles.cancel();
    }

    pub(super) fn start_a_run(runtime: &mut SessionRuntime) {
        runtime.app.status = Status::Streaming;
    }

    pub(super) fn open_a_permission_prompt(runtime: &mut SessionRuntime) {
        runtime.app.permission_prompt.open(
            PERMISSION_ID.into(),
            ToolKey::native(PERMISSION_TOOL),
            Vec::new(),
            None,
        );
    }

    fn leave_an_agent_event(runtime: &mut SessionRuntime) {
        runtime
            .handles
            .agent_tx
            .send(Envelope {
                task: None,
                event: AgentEvent::TextDelta {
                    text: String::new(),
                },
                subagent: None,
                run_id: runtime.app.run_id,
                workflow: None,
            })
            .unwrap();
    }

    #[test_case(|_| {}, &[] ; "nothing_holds_it")]
    #[test_case(start_a_run, &[SettleBlocker::Busy] ; "a_run")]
    #[test_case(open_a_permission_prompt, &[SettleBlocker::NeedsInput(InputKind::Permission)] ; "a_permission_prompt")]
    #[test_case(leave_an_agent_event, &[SettleBlocker::AgentEvents] ; "an_unhandled_agent_event")]
    fn a_session_settles_once_nothing_holds_it(
        hold: fn(&mut SessionRuntime),
        expected: &[SettleBlocker],
    ) {
        let (_ctx, mut runtime) = idle_runtime();

        hold(&mut runtime);

        assert_eq!(runtime.settle_blockers(), expected);
        runtime.handles.cancel();
    }

    #[test_case(|_| {}, true ; "settled")]
    #[test_case(|runtime| runtime.app.automatic_wakes_suppressed = true, true ; "automatic_wakes_suppressed")]
    #[test_case(start_a_run, false ; "a_run_goes_on")]
    #[test_case(leave_an_agent_event, false ; "agent_events_go_first")]
    fn a_settled_session_lets_its_next_delivery_take_its_turn(
        hold: fn(&mut SessionRuntime),
        delivers: bool,
    ) {
        let (_ctx, mut runtime) = idle_runtime();
        let linked = LinkedAutomations::courier(&mut runtime.app);
        hold(&mut runtime);

        runtime.sync_automations();

        assert_eq!(
            runtime.handles.automation_delivery_allowed(),
            delivers,
            "{DELIVERY_LET_GO}"
        );
        linked.stop();
        runtime.handles.cancel();
    }

    fn toggle_selected_mode(runtime: &mut SessionRuntime) -> AgentMode {
        runtime.app.state.mode = match runtime.app.state.mode {
            crate::app::Mode::Build => crate::app::Mode::Plan,
            crate::app::Mode::Plan => crate::app::Mode::Build,
        };
        runtime
            .app
            .unapplied_selection()
            .expect("a toggled mode is not yet in force")
            .mode
    }

    #[test_case(|_| {}, true ; "settled")]
    #[test_case(start_a_run, false ; "a_run_goes_on")]
    #[test_case(open_a_permission_prompt, false ; "a_permission_prompt")]
    fn a_mode_switch_is_handed_over_only_once_the_session_settles(
        hold: fn(&mut SessionRuntime),
        handed_over: bool,
    ) {
        let (_ctx, mut runtime) = idle_runtime();
        let selected = toggle_selected_mode(&mut runtime);
        hold(&mut runtime);

        runtime.request_settled_adoption();

        let requested = runtime.requested_adoption.as_ref().map(|(mode, _)| mode);
        assert_eq!(requested, handed_over.then_some(&selected));
        runtime.handles.cancel();
    }

    #[test]
    fn an_adopted_switch_reaches_the_app_within_a_tick() {
        let (_ctx, mut runtime) = idle_runtime();
        toggle_selected_mode(&mut runtime);

        runtime.request_settled_adoption();
        smol::block_on(async {
            while runtime.handles.queue.sender().adoption_pending() {
                futures_lite::future::yield_now().await;
            }
        });

        assert_eq!(runtime.sync_adopted_selection(), Dirty::YES);
        assert_eq!(runtime.app.state.applied_mode, runtime.app.state.mode);
        assert!(runtime.app.unapplied_selection().is_none());
        assert_eq!(runtime.sync_adopted_selection(), Dirty::NO);
        runtime.handles.cancel();
    }

    const STALL_LIMITS: BacklogLimits = BacklogLimits {
        escalation: 1,
        ceiling: 1,
    };
    const HELD_PERMISSION: &str = "held-permission";
    const HELD_QUESTION: &str = "held-question";
    const HELD_QUESTION_TEXT: &str = "Which backend should the cache use?";
    const HELD_QUESTION_HEADER: &str = "Backend";
    const GAP_PERMISSION: &str = "gap-permission";
    const ASKS: [&str; 3] = [HELD_PERMISSION, HELD_QUESTION, GAP_PERMISSION];
    const PERMISSION_COMMAND: &str = "cargo build";
    const ESCALATION: &str = "the command writes outside the project";
    const QUEUED_PROMPT: &str = "Run the tests next.";
    const TAB_NOT_CUT: &str = "a tab stalled past its ceiling must be cut to a resync";
    const TAB_CUT: &str = "a tab that saves its session must keep every event";
    const RESTORED_DRAFT: &str = "a draft the restore keeps";
    const RESTORE_NOT_SAVED: &str = "the restore's save never answered";

    /// Whether the tab runs, the asks it holds, and how its permission prompt reads.
    type TabState = (bool, Vec<&'static str>, Option<AutopilotNote>);

    fn publish(runtime: &SessionRuntime, event: AgentEvent) {
        runtime
            .handles
            .agent_tx
            .send(Envelope {
                task: None,
                event,
                subagent: None,
                run_id: runtime.app.run_id,
                workflow: None,
            })
            .unwrap();
    }

    fn permission(id: &str, note: AutopilotNote) -> Box<PermissionRequest> {
        let AgentEvent::PermissionRequest(mut request) =
            crate::app::tests::permission_event(id, PERMISSION_COMMAND)
        else {
            unreachable!()
        };
        request.presentation.autopilot = Some(note);
        request
    }

    fn escalated() -> AutopilotNote {
        AutopilotNote::Escalated {
            reason: ESCALATION.into(),
        }
    }

    fn ask_held_prompts(runtime: &mut SessionRuntime) {
        start_a_run(runtime);
        publish(
            runtime,
            AgentEvent::PermissionRequest(permission(HELD_PERMISSION, escalated())),
        );
        publish(
            runtime,
            AgentEvent::Question(Box::new(QuestionEvent {
                request_id: HELD_QUESTION.into(),
                questions: vec![AskedQuestion {
                    question: HELD_QUESTION_TEXT.into(),
                    header: HELD_QUESTION_HEADER.into(),
                    ..AskedQuestion::default()
                }],
                ..QuestionEvent::default()
            })),
        );
    }

    fn ask_a_deciding_prompt(runtime: &mut SessionRuntime) {
        start_a_run(runtime);
        publish(
            runtime,
            AgentEvent::PermissionRequest(permission(HELD_PERMISSION, AutopilotNote::Deciding)),
        );
    }

    fn end_the_run(runtime: &SessionRuntime) {
        publish(
            runtime,
            AgentEvent::Done {
                usage: TokenUsage::default(),
                num_turns: 1,
                reason: DoneReason::EndTurn,
            },
        );
    }

    fn start_a_queued_run(runtime: &SessionRuntime) {
        runtime
            .handles
            .run_publisher
            .publish(&queued_run(runtime.app.run_id));
        publish(
            runtime,
            AgentEvent::QueueItemConsumed {
                id: QueueItemId::new(),
                message_id: None,
                text: QUEUED_PROMPT.into(),
                images: Vec::new(),
                replaced: false,
            },
        );
    }

    fn answer_held_prompts(runtime: &SessionRuntime) {
        publish(
            runtime,
            AgentEvent::PermissionRequestResolved {
                request_id: HELD_PERMISSION.into(),
                source_request_id: HELD_PERMISSION.into(),
                by: None,
            },
        );
        publish(
            runtime,
            AgentEvent::QuestionClosed {
                request_id: HELD_QUESTION.into(),
            },
        );
    }

    fn escalate_the_held_prompt(runtime: &SessionRuntime) {
        publish(
            runtime,
            AgentEvent::PermissionRequestUpdated(permission(HELD_PERMISSION, escalated())),
        );
    }

    fn ask_and_escalate_a_prompt(runtime: &SessionRuntime) {
        publish(
            runtime,
            AgentEvent::PermissionRequest(permission(GAP_PERMISSION, AutopilotNote::Deciding)),
        );
        publish(
            runtime,
            AgentEvent::PermissionRequestUpdated(permission(GAP_PERMISSION, escalated())),
        );
    }

    fn tab_state(tab: &SessionRuntime) -> TabState {
        (
            tab.app.status == Status::Streaming,
            ASKS.into_iter()
                .filter(|request_id| tab.app.holds_ask(request_id))
                .collect(),
            tab.app.permission_prompt.autopilot_note().cloned(),
        )
    }

    /// The tab's state after the wake loop takes `before`, then after it takes `gap` too, on
    /// a session its runtime writes. A `stalled` tab has a ceiling of one event, so the wake
    /// loop cuts it and reloads it. Otherwise the tab reads every event.
    fn tab_around_gap(
        stalled: bool,
        before: fn(&mut SessionRuntime),
        gap: fn(&SessionRuntime),
    ) -> [TabState; 2] {
        let (runtime, ctx) = idle_runtime_with_context();
        let reload =
            config_reload::tests::tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        before(&mut event_loop.sessions[0]);
        let _ = event_loop.drain_channels().unwrap();
        let tab = &event_loop.sessions[0];
        let before_gap = tab_state(tab);
        if stalled {
            tab.handles.bound_with_cut(&STALL_LIMITS);
        }
        publish(tab, AgentEvent::ThinkingBoundary);
        gap(tab);
        assert_eq!(tab.handles.agent_rx.resynced(), stalled, "{TAB_NOT_CUT}");
        let _ = event_loop.drain_channels().unwrap();
        let after_gap = tab_state(&event_loop.sessions[0]);
        event_loop.sessions.remove(0).handles.cancel();
        [before_gap, after_gap]
    }

    #[test_case(start_a_run, end_the_run, (true, vec![], None), (false, vec![], None); "a_run_ends")]
    #[test_case(|_| {}, start_a_queued_run, (false, vec![], None), (true, vec![], None); "a_queued_run_starts")]
    #[test_case(ask_held_prompts, answer_held_prompts, (true, vec![HELD_PERMISSION, HELD_QUESTION], Some(escalated())), (true, vec![], None); "held_prompts_are_answered")]
    #[test_case(ask_a_deciding_prompt, escalate_the_held_prompt, (true, vec![HELD_PERMISSION], Some(AutopilotNote::Deciding)), (true, vec![HELD_PERMISSION], Some(escalated())); "a_held_prompt_escalates")]
    #[test_case(start_a_run, ask_and_escalate_a_prompt, (true, vec![], None), (true, vec![GAP_PERMISSION], Some(escalated())); "a_prompt_is_asked_and_escalates")]
    fn a_tab_cut_in_a_gap_reloads_as_a_tab_that_read_it(
        before: fn(&mut SessionRuntime),
        gap: fn(&SessionRuntime),
        before_gap: TabState,
        after_gap: TabState,
    ) {
        let expected = [before_gap, after_gap];
        assert_eq!(tab_around_gap(false, before, gap), expected);
        assert_eq!(tab_around_gap(true, before, gap), expected);
    }

    /// A restore lets go of the transitions it reserved once the session's runtime stored it.
    #[test]
    fn a_restore_lets_go_of_its_transitions_once_stored() {
        let (mut runtime, ctx) = idle_runtime_with_context();
        runtime.app.input_box.set_input(RESTORED_DRAFT.into());
        let reserved = smol::block_on(SessionTransition::reserve_held(
            runtime.handles.transition_source(true),
        ))
        .unwrap();
        runtime.restore_transitions.push(reserved);
        let storage = ctx.storage.clone();
        let reload =
            config_reload::tests::tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);

        event_loop.checkpoint_all();
        let saving = event_loop.sessions[0]
            .restore_saving
            .take()
            .expect(RESTORE_NOT_SAVED);
        let stored = saving
            .recv_timeout(WRITER_DRAIN_TIMEOUT)
            .expect(RESTORE_NOT_SAVED);
        assert!(stored.is_ok(), "{stored:?}");
        let (answer, answered) = flume::bounded(1);
        answer.send(stored).unwrap();
        event_loop.sessions[0].restore_saving = Some(answered.into());
        event_loop.checkpoint_all();

        assert!(event_loop.sessions[0].restore_transitions.is_empty());
        let record = crate::load_app_session(event_loop.sessions[0].id(), &storage).unwrap();
        assert_eq!(record.meta.input_draft.as_deref(), Some(RESTORED_DRAFT));
        event_loop.sessions.remove(0).handles.cancel();
    }

    /// A reload would lose what only the tab keeps, until a tab replays every run it missed.
    #[test]
    fn a_tab_is_flagged_but_never_cut_past_its_ceiling() {
        let (mut tab, _ctx) = idle_runtime_with_context();
        tab.handles.bound(&STALL_LIMITS);
        let published = STALL_LIMITS.ceiling + 2;
        for _ in 0..published {
            publish(&tab, AgentEvent::ThinkingBoundary);
        }

        assert!(tab.follow_events().is_none(), "{TAB_CUT}");
        assert!(!tab.handles.agent_rx.resynced(), "{TAB_CUT}");
        assert!(tab.handles.agent_rx.len() >= published, "{TAB_CUT}");
        assert!(tab.app.lagging_events);
        tab.handles.cancel();
    }

    const KEPT_PROMPT: &str = "Keep this prompt.";
    const REWOUND_PROMPT: &str = "Rewind past this prompt.";
    const FOREIGN_REWIND_UNSHOWN: &str =
        "a tab shows the conversation another controller rewound to, and runs on from it";
    const CONTROL_DEADLINE: Duration = Duration::from_secs(10);
    const WAKE_POLL: Duration = Duration::from_millis(10);
    const NEVER_ANSWERED: &str = "the tab's session never answered another controller";

    /// Has another controller send `command` to the first tab's session, running the event
    /// loop until the session answers.
    fn from_another_controller<T>(
        event_loop: &mut EventLoop<'_>,
        command: impl FnOnce(ControlReply<T>) -> ControlRequest,
    ) -> T {
        let (reply, answer) = ControlReply::channel();
        event_loop.sessions[0].handles.forward(command(reply));
        let deadline = Instant::now() + CONTROL_DEADLINE;
        loop {
            if let Ok(answered) = answer.try_recv() {
                return answered.unwrap();
            }
            assert!(Instant::now() < deadline, "{NEVER_ANSWERED}");
            if let Some(wake) = event_loop.next_wake(WAKE_POLL) {
                event_loop.handle_wake(wake).unwrap();
            }
        }
    }

    fn main_chat_texts(tab: &SessionRuntime) -> Vec<String> {
        let chat = &tab.app.chats[0];
        (0..chat.message_count())
            .filter_map(|index| chat.message_at(index))
            .map(|message| message.text.clone())
            .collect()
    }

    #[test]
    fn a_rewind_another_controller_made_reloads_the_tab() {
        let (runtime, ctx) = idle_runtime_with_context();
        let reload =
            config_reload::tests::tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let history = crate::history_items(&[
            caudra_providers::Message::user(KEPT_PROMPT.into()),
            caudra_providers::Message::user(REWOUND_PROMPT.into()),
        ]);
        from_another_controller(&mut event_loop, |reply| ControlRequest::Transition {
            transition: Transition::Restore {
                history,
                rewrite_generation: 0,
                model: None,
            },
            reply,
        });
        from_another_controller(&mut event_loop, |reply| ControlRequest::Rewind {
            message: None,
            reply,
        });

        let _ = event_loop.drain_channels().unwrap();

        let tab = &event_loop.sessions[0];
        let boundary = tab.handles.events.snapshot().first_run_id;
        assert_eq!(
            (main_chat_texts(tab), tab.app.run_id),
            (vec![KEPT_PROMPT.to_owned()], boundary),
            "{FOREIGN_REWIND_UNSHOWN}"
        );
        event_loop.sessions.remove(0).handles.cancel();
    }

    #[test]
    fn a_prompt_another_controller_queues_lifts_the_hold_a_cancel_left() {
        const HOLD_KEPT: &str =
            "a prompt another controller queues must lift a cancel's hold as a typed one does";
        let (runtime, ctx) = idle_runtime_with_context();
        let reload =
            config_reload::tests::tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        event_loop.sessions[0].app.automatic_wakes_suppressed = true;

        from_another_controller(&mut event_loop, |reply| {
            ControlRequest::Queue(QueueRequest::Submit {
                prompt: QueuePrompt::Draft(QueuedMessage {
                    text: KEPT_PROMPT.into(),
                    images: Vec::new(),
                    mentions: Vec::new(),
                    commits: Vec::new(),
                    paste_ranges: Vec::new(),
                }),
                admission: PromptAdmission::Queue,
                controller: None,
                plan_choice: None,
                reply,
            })
        });
        let _ = event_loop.drain_channels().unwrap();

        assert!(
            !event_loop.sessions[0].app.automatic_wakes_suppressed,
            "{HOLD_KEPT}"
        );
        event_loop.sessions.remove(0).handles.cancel();
    }

    const PROMPTER: &str = "Firefox on Android";

    #[test_case(Some(PROMPTER); "a_named_controller")]
    #[test_case(None; "an_unnamed_one")]
    fn a_prompt_another_controller_queues_names_it_once(label: Option<&str>) {
        const NOTICE_MISSED: &str =
            "the tab must name the controller once for each prompt its runtime takes from it";
        let (runtime, ctx) = idle_runtime_with_context();
        let reload =
            config_reload::tests::tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);

        from_another_controller(&mut event_loop, |reply| {
            ControlRequest::Queue(QueueRequest::Submit {
                prompt: QueuePrompt::Draft(QueuedMessage {
                    text: KEPT_PROMPT.into(),
                    images: Vec::new(),
                    mentions: Vec::new(),
                    commits: Vec::new(),
                    paste_ranges: Vec::new(),
                }),
                admission: PromptAdmission::Queue,
                controller: label.map(|label| Controller {
                    id: ControllerId::generate(),
                    label: label.into(),
                }),
                plan_choice: None,
                reply,
            })
        });
        let _ = event_loop.drain_channels().unwrap();

        let notices: Vec<String> = main_chat_texts(&event_loop.sessions[0])
            .into_iter()
            .filter(|text| text.starts_with(REMOTE_PROMPT))
            .collect();
        let expected: Vec<String> = label
            .map(|label| format!("{REMOTE_PROMPT} in ADE · {label}"))
            .into_iter()
            .collect();
        assert_eq!(notices, expected, "{NOTICE_MISSED}");
        event_loop.sessions.remove(0).handles.cancel();
    }

    #[test]
    fn renaming_a_stored_session_never_waits_on_the_writer() {
        const RENAME_STALLED: &str = "renaming a stored session must not wait on the writer";
        const RENAME_DEADLINE: Duration = Duration::from_secs(5);
        const STORED_TITLE: &str = "renamed off the loop";
        let (runtime, ctx) = idle_runtime_with_context();
        let cwd = runtime.app.state.session.cwd.clone();
        let stored = AppSession::new(RELOCATION_MODEL, &cwd);
        let id = stored.id;
        ctx.storage_writer.save_sync(Arc::new(stored)).unwrap();
        let writer = Arc::clone(&ctx.storage_writer);
        let storage = ctx.storage.clone();
        let reload = config_reload::tests::tab_roots_only(Path::new(&cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let paused = writer.pause();
        let (renamed, done) = flume::bounded(1);
        let watchdog = thread::spawn(move || {
            let stalled = done.recv_timeout(RENAME_DEADLINE).is_err();
            drop(paused);
            stalled
        });

        let (reply_tx, reply_rx) = flume::bounded(1);
        event_loop.handle_session_request(
            SessionRequest::SetTitle {
                id: id.to_string(),
                title: STORED_TITLE.into(),
            },
            reply_tx,
        );
        let _ = renamed.send(());

        assert!(!watchdog.join().unwrap(), "{RENAME_STALLED}");
        let Retitled { asker, outcome } = event_loop.retitled_rx.recv().unwrap();
        event_loop.answer(asker, outcome);
        assert_eq!(reply_rx.recv().unwrap().unwrap(), json!(true));
        assert_eq!(load_app_session(id, &storage).unwrap().title, STORED_TITLE);
        event_loop.sessions.remove(0).handles.cancel();
    }

    const EMPTY_SAVE_DEADLINE: Duration = Duration::from_secs(10);
    const DRAFT_WORTH_A_ROW: &str = "a draft the tab keeps";
    const EMPTY_TAB_LISTED: &str = "a tab with nothing in it must leave no session to resume";
    const DRAFTED_TAB_UNLISTED: &str = "a tab holding a draft must be listed";
    const PUBLISHED_TAB_DROPPED: &str = "a published session keeps the row its permissions use";

    /// The sessions stored in `runtime`'s directory once its runtime took the state the tab's
    /// checkpoint offers.
    fn sessions_once_stored(runtime: &mut SessionRuntime, storage: &StateDir) -> usize {
        let saved = runtime
            .app
            .offer_answered()
            .recv_timeout(EMPTY_SAVE_DEADLINE);
        assert!(matches!(saved, Ok(Ok(()))), "{saved:?}");
        AppSession::list(&runtime.app.state.session.cwd, storage)
            .unwrap()
            .len()
    }

    #[test]
    fn an_untouched_tab_leaves_no_session() {
        let (mut runtime, ctx) = idle_runtime_with_context();

        assert_eq!(
            sessions_once_stored(&mut runtime, &ctx.storage),
            0,
            "{EMPTY_TAB_LISTED}"
        );
        runtime.handles.cancel();
    }

    #[test]
    fn a_tab_whose_draft_is_cleared_leaves_no_session() {
        let (mut runtime, ctx) = idle_runtime_with_context();
        runtime.app.input_box.set_input(DRAFT_WORTH_A_ROW.into());
        assert_eq!(
            sessions_once_stored(&mut runtime, &ctx.storage),
            1,
            "{DRAFTED_TAB_UNLISTED}"
        );

        runtime.app.input_box.set_input(String::new());

        assert_eq!(
            sessions_once_stored(&mut runtime, &ctx.storage),
            0,
            "{EMPTY_TAB_LISTED}"
        );
        runtime.handles.cancel();
    }

    /// A tab that resumed a published session attaches its permissions without its runtime
    /// hearing of it, so the tab's own state keeps the row they are fenced against.
    #[test]
    fn a_published_tab_whose_draft_is_cleared_keeps_its_session() {
        let (mut runtime, ctx) = idle_runtime_with_context();
        runtime.app.input_box.set_input(DRAFT_WORTH_A_ROW.into());
        assert_eq!(
            sessions_once_stored(&mut runtime, &ctx.storage),
            1,
            "{DRAFTED_TAB_UNLISTED}"
        );
        let mut session = runtime.app.state.session.as_ref().clone();
        runtime.app.conversation_permissions = attach_session_permissions(
            &ctx.storage,
            &ctx.storage_writer,
            GrantRow::Runtime,
            &mut session,
            &runtime.app.permissions,
        )
        .unwrap();
        assert!(runtime.app.conversation_permissions.is_published());

        runtime.app.input_box.set_input(String::new());

        assert_eq!(
            sessions_once_stored(&mut runtime, &ctx.storage),
            1,
            "{PUBLISHED_TAB_DROPPED}"
        );
        runtime.handles.cancel();
    }

    const TITLE_READ_DEADLINE: Duration = Duration::from_secs(5);
    const OPENING_PROMPT: &str = "name the session this opened";

    fn stored_to_name(ctx: &SpawnCtx, cwd: &str) -> SessionId {
        let mut stored = AppSession::new(RELOCATION_MODEL, cwd);
        stored.replace_messages(crate::history_items(&[Message::user(
            OPENING_PROMPT.into(),
        )]));
        let id = stored.id;
        ctx.storage_writer.save_sync(Arc::new(stored)).unwrap();
        id
    }

    /// The holder is the lock every lease takes, which a stalled process
    /// keeps; a stored session's opening prompt is read under its lease.
    #[test_case(true; "stored")]
    #[test_case(false; "missing")]
    fn naming_a_stored_session_never_waits_on_the_state_database(stored: bool) {
        const NAMING_STALLED: &str = "naming a stored session must not wait on the state database";
        let (runtime, ctx) = idle_runtime_with_context();
        let cwd = runtime.app.state.session.cwd.clone();
        let id = if stored {
            stored_to_name(&ctx, &cwd)
        } else {
            SessionId::generate()
        };
        let storage = ctx.storage.clone();
        let reload = config_reload::tests::tab_roots_only(Path::new(&cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let catalog = hold_lease_catalog(&storage).unwrap();
        let (asked, done) = flume::bounded(1);
        let watchdog = thread::spawn(move || {
            let stalled = done.recv_timeout(TITLE_READ_DEADLINE).is_err();
            drop(catalog);
            stalled
        });

        event_loop.handle_action(0, Action::GenerateSessionTitle(id));
        let _ = asked.send(());

        assert!(!watchdog.join().unwrap(), "{NAMING_STALLED}");
        let opening = event_loop.opening_rx.recv().unwrap();
        if stored {
            assert_eq!(opening.prompt.as_deref(), Ok(OPENING_PROMPT));
        } else {
            let missing = load_app_session(id, &storage).unwrap_err().to_string();
            assert_eq!(opening.prompt.as_ref(), Err(&missing));
            event_loop.name_session(opening);
            let flash = event_loop.sessions[0].app.status_bar.flash_text();
            assert_eq!(flash, Some(missing.as_str()));
        }
        event_loop.sessions.remove(0).handles.cancel();
    }

    /// The read waits for a release of the same session this process started,
    /// as reopening it would, without the loop waiting with it.
    #[test]
    fn a_title_read_waits_for_its_leases_release() {
        const READ_STALLED: &str = "a title read must wait for a release off the loop";
        let (runtime, ctx) = idle_runtime_with_context();
        let cwd = runtime.app.state.session.cwd.clone();
        let id = stored_to_name(&ctx, &cwd);
        let releasing = Arc::new(SessionLease::acquire(&ctx.storage, id).unwrap());
        ctx.releases.let_go(Arc::clone(&releasing));
        let reload = config_reload::tests::tab_roots_only(Path::new(&cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let (asked, done) = flume::bounded(1);
        let watchdog = thread::spawn(move || {
            let stalled = done.recv_timeout(TITLE_READ_DEADLINE).is_err();
            drop(releasing);
            stalled
        });

        event_loop.handle_action(0, Action::GenerateSessionTitle(id));
        let _ = asked.send(());

        assert!(!watchdog.join().unwrap(), "{READ_STALLED}");
        let opening = event_loop.opening_rx.recv().unwrap();
        assert_eq!(opening.prompt.as_deref(), Ok(OPENING_PROMPT));
        event_loop.sessions.remove(0).handles.cancel();
    }

    const OPEN_DEADLINE: Duration = Duration::from_secs(5);
    const OPEN_STALLED: &str = "opening a remote tab must not wait on the network";
    const OPEN_UNFINISHED: &str = "a remote open must finish once its round trips come back";
    const LEASE_KEPT: &str = "a remote open that ended without a tab must let its lease go";
    const STORED_BINDING: &str = "stored";
    const REMOTE_BINDING: &str = "remote";
    const REMOTE_CWD: &str = "nested";
    const REMOTE_PLATFORM: &str = "linux";
    const CONTROLLER_TITLE: &str = "titled while an open waits";
    const MISSING_SESSION: &str = "Failed to load session:";

    /// Where a site asked to open a session hears how it went, when not on its tab.
    type Asked = Option<flume::Receiver<UiReply>>;

    /// A binding to a remote workspace's `REMOTE_CWD`.
    fn stored_remote_binding() -> StoredWorkspaceBinding {
        let (workspace, service) = remote_workspace(STORED_BINDING, "");
        let nested = smol::block_on(service.resolve_directory(
            workspace.binding(),
            workspace.cursor(),
            &WorkspacePath::new(REMOTE_CWD).unwrap(),
        ))
        .unwrap();
        StoredWorkspaceBinding::new_with_cursor(workspace.binding().clone(), nested.cursor, None)
            .unwrap()
    }

    /// A stored session bound to a remote workspace, working in its `REMOTE_CWD`.
    fn stored_remote_session(ctx: &SpawnCtx) -> SessionId {
        let stored =
            AppSession::new_with_workspace(RELOCATION_MODEL, REMOTE_CWD, stored_remote_binding());
        let id = stored.id;
        ctx.storage_writer.save_sync(Arc::new(stored)).unwrap();
        id
    }

    /// An event loop on a remote workspace whose round trips wait on the
    /// returned sender, and a stored session there to open.
    fn remote_event_loop(
        terminal: &mut DefaultTerminal,
    ) -> (EventLoop<'_>, SessionId, flume::Sender<WorkspaceError>) {
        let (runtime, mut ctx) = idle_runtime_with_context();
        let cwd = runtime.app.state.session.cwd.clone();
        let id = stored_remote_session(&ctx);
        let (gate, held) = flume::unbounded();
        ctx.workspace_session = Some(gated_remote_workspace(REMOTE_BINDING, "", held).0);
        ctx.remote_platform = Some(REMOTE_PLATFORM.into());
        ctx.host_cwd = Some(PathBuf::from(&cwd));
        let reload = config_reload::tests::tab_roots_only(Path::new(&cwd));
        (
            quiet_event_loop(terminal, vec![runtime], ctx, reload),
            id,
            gate,
        )
    }

    /// Holds the round trips behind `gate` until the returned sender is heard
    /// from or the deadline passes, then fails them with `failure` or lets
    /// them through. The thread returns whether the deadline passed first.
    fn hold_network(
        gate: flume::Sender<WorkspaceError>,
        failure: Option<WorkspaceError>,
    ) -> (flume::Sender<()>, JoinHandle<bool>) {
        let (done, heard) = flume::bounded(1);
        let watchdog = thread::spawn(move || {
            let stalled = heard.recv_timeout(OPEN_DEADLINE).is_err();
            if let Some(failure) = failure {
                let _ = gate.send(failure);
            }
            stalled
        });
        (done, watchdog)
    }

    fn finish_remote_open(event_loop: &mut EventLoop<'_>) {
        let resumed = event_loop
            .resumed_rx
            .recv_timeout(OPEN_DEADLINE)
            .expect(OPEN_UNFINISHED);
        event_loop.handle_wake(Wake::Resumed(resumed)).unwrap();
    }

    fn close_tabs(mut event_loop: EventLoop<'_>) {
        for runtime in event_loop.sessions.drain(..) {
            runtime.handles.cancel();
        }
    }

    fn focus_from_tab(event_loop: &mut EventLoop<'_>, id: SessionId) -> Asked {
        event_loop.handle_action(0, Action::FocusSession(id));
        None
    }

    fn focus_from_lua(event_loop: &mut EventLoop<'_>, id: SessionId) -> Asked {
        let (reply_tx, reply_rx) = flume::bounded(1);
        event_loop.handle_session_request(SessionRequest::Focus { id: id.to_string() }, reply_tx);
        Some(reply_rx)
    }

    fn open_elsewhere(event_loop: &mut EventLoop<'_>, id: SessionId) -> Asked {
        let cwd = PathBuf::from(REMOTE_CWD);
        event_loop.handle_action(0, Action::OpenSessionElsewhere { id, cwd });
        None
    }

    fn open_history_hit(event_loop: &mut EventLoop<'_>, id: SessionId) -> Asked {
        let reference = HistoryRef {
            session: id,
            stream: HistoryStream::Main,
            item: ItemId::generate(),
        };
        event_loop.handle_action(
            0,
            Action::OpenHistoryHit {
                reference,
                cwd: None,
            },
        );
        None
    }

    /// Asserts what a site's open did once it finished.
    pub(super) type Landed = Box<dyn FnOnce(&mut EventLoop<'_>)>;

    /// The focus `asked` for session `id` landed, on its hit when it `jumps`.
    fn focus_lands(asked: Asked, id: SessionId, jumps: bool) -> Landed {
        Box::new(move |event_loop| {
            let focused = &event_loop.sessions[event_loop.focused].app;
            assert_eq!(focused.state.session.id, id);
            assert_eq!(focused.history_jump_pending(), jumps);
            assert_eq!(event_loop.sessions[0].app.status_bar.flash_text(), None);
            if let Some(reply) = asked {
                assert_eq!(reply.recv().unwrap(), Ok(json!(true)));
            }
        })
    }

    fn focus_action(event_loop: &mut EventLoop<'_>, id: SessionId) -> Landed {
        focus_lands(focus_from_tab(event_loop, id), id, false)
    }

    fn lua_focus_request(event_loop: &mut EventLoop<'_>, id: SessionId) -> Landed {
        focus_lands(focus_from_lua(event_loop, id), id, false)
    }

    fn open_elsewhere_lands(event_loop: &mut EventLoop<'_>, id: SessionId) -> Landed {
        focus_lands(open_elsewhere(event_loop, id), id, false)
    }

    fn history_hit(event_loop: &mut EventLoop<'_>, id: SessionId) -> Landed {
        focus_lands(open_history_hit(event_loop, id), id, true)
    }

    /// The stored session `id` as a fork of it would hand it over, under its lease.
    pub(super) fn forked(event_loop: &EventLoop<'_>, id: SessionId) -> ForkedSession {
        ForkedSession {
            session: load_app_session(id, &event_loop.ctx.storage).unwrap(),
            lease: Arc::new(SessionLease::acquire(&event_loop.ctx.storage, id).unwrap()),
            draft: None,
            warning: None,
        }
    }

    fn fork_into_tab(event_loop: &mut EventLoop<'_>, id: SessionId) -> Landed {
        let fork = forked(event_loop, id);
        event_loop.handle_action(0, Action::ForkSession(Box::new(fork)));
        fork_lands(id)
    }

    /// R-4RLUA: a fork a controller across a link asks of tab 0 reaches the loop through the
    /// tab's Lua and opens as the tab's own fork does.
    fn fork_across_a_link(event_loop: &mut EventLoop<'_>, id: SessionId) -> Landed {
        let lua = TabLua {
            session: event_loop.sessions[0].id(),
            lua: EventHandle::inert(),
            asks: event_loop.ctx.host_asks.requests.clone(),
        };
        let adopting = lua.adopt_fork(forked(event_loop, id));
        let adoption = event_loop.ctx.host_asks.received.try_recv().unwrap();
        event_loop.handle_wake(Wake::HostAsk(adoption)).unwrap();
        let adopted = smol::block_on(adopting);
        let lands = fork_lands(id);
        Box::new(move |event_loop| {
            assert_eq!(adopted, Ok(id));
            lands(event_loop);
        })
    }

    fn fork_lands(id: SessionId) -> Landed {
        Box::new(move |event_loop| {
            assert_eq!(event_loop.sessions.len(), 2);
            let child = &event_loop.sessions[event_loop.focused].app;
            assert_eq!(child.state.session.id, id);
            assert_eq!(child.status_bar.flash_text(), None);
        })
    }

    /// Binds tab 0's session to the remote workspace, working in `REMOTE_CWD`,
    /// and leaves a workflow run active there, so a new session opens in a
    /// tab of its own.
    fn busy_remote_tab(event_loop: &mut EventLoop<'_>) {
        let tab = &mut event_loop.sessions[0];
        let mut session =
            AppSession::new_with_workspace(RELOCATION_MODEL, REMOTE_CWD, stored_remote_binding());
        session.id = tab.app.state.session.id;
        tab.app.state.session = Arc::new(session);
        tab.app.workflow.apply(workflow_run(RunStatus::Active));
    }

    /// `/new` in a busy tab, then a focus on a session nobody stored, which
    /// fails on the tab focused once the new session is.
    fn busy_new_session(event_loop: &mut EventLoop<'_>, _: SessionId) -> Landed {
        busy_remote_tab(event_loop);
        let missing = SessionId::generate();
        let actions = vec![Action::RequestNewSession, Action::FocusSession(missing)];
        event_loop.dispatch(0, actions);
        Box::new(|event_loop| {
            assert_eq!(event_loop.sessions.len(), 2);
            assert_eq!(event_loop.focused, 1);
            let fresh = &event_loop.sessions[1].app;
            assert_eq!(fresh.state.session.cwd, REMOTE_CWD);
            let flash = fresh.status_bar.flash_text().unwrap_or_default();
            assert!(flash.starts_with(MISSING_SESSION), "{flash}");
            assert_eq!(event_loop.sessions[0].app.status_bar.flash_text(), None);
        })
    }

    /// R-4HANDOFFOP: a plan a controller across a link asks tab 0 to implement reaches the loop
    /// through the tab's Lua and starts in a session of its own, as the tab's own Clear and
    /// implement does beside a busy session, in no higher a mode than the link's cap. The loop
    /// answers that session once it opened.
    fn plan_across_a_link(event_loop: &mut EventLoop<'_>, _: SessionId) -> Landed {
        let mut planner = plan_app();
        plan_spawn_context(&mut planner);
        let PlanHandoff {
            input,
            content,
            header,
            target,
            ..
        } = captured_plan_action(&mut planner);
        busy_remote_tab(event_loop);
        let lua = TabLua {
            session: event_loop.sessions[0].id(),
            lua: EventHandle::inert(),
            asks: event_loop.ctx.host_asks.requests.clone(),
        };
        let implementing = lua.implement(HostPlanHandoff {
            input,
            plan: PlanImplementation {
                target,
                content,
                header,
            },
            cwd: PathBuf::from(REMOTE_CWD),
            max_permission_mode: Some(PermissionMode::Ask),
        });
        let ask = event_loop.ctx.host_asks.received.try_recv().unwrap();
        event_loop.handle_wake(Wake::HostAsk(ask)).unwrap();
        Box::new(move |event_loop| {
            let implemented = smol::block_on(implementing);
            assert_eq!(event_loop.sessions.len(), 2);
            let child = &event_loop.sessions[1].app;
            assert_eq!(
                implemented,
                Ok(HostImplemented {
                    session: child.state.session.id,
                    warning: None,
                })
            );
            assert_eq!(child.state.mode, Mode::Build);
            assert_eq!(child.status, Status::Streaming);
            assert_eq!(
                child.state.session.meta.permission_mode,
                Some(PermissionMode::Ask)
            );
            drop(planner);
        })
    }

    /// A busy tab's plan, handed to a session of its own.
    fn busy_plan_handoff(event_loop: &mut EventLoop<'_>, _: SessionId) -> Landed {
        let mut planner = plan_app();
        plan_spawn_context(&mut planner);
        let handoff = captured_plan_action(&mut planner);
        busy_remote_tab(event_loop);
        event_loop.dispatch(0, vec![Action::ClearAndImplement(Box::new(handoff))]);
        Box::new(move |event_loop| {
            assert_eq!(event_loop.sessions.len(), 2);
            assert_eq!(event_loop.focused, 1);
            let child = &event_loop.sessions[1].app;
            assert_eq!(child.state.mode, Mode::Build);
            assert_eq!(child.status, Status::Streaming);
            assert_eq!(event_loop.sessions[0].app.status_bar.flash_text(), None);
            drop(planner);
        })
    }

    #[test_case(focus_action; "focus_action")]
    #[test_case(lua_focus_request; "lua_focus_request")]
    #[test_case(open_elsewhere_lands; "open_elsewhere")]
    #[test_case(history_hit; "history_hit")]
    #[test_case(fork_into_tab; "fork_into_tab")]
    #[test_case(fork_across_a_link; "fork_across_a_link")]
    #[test_case(busy_new_session; "busy_new_session")]
    #[test_case(busy_plan_handoff; "busy_plan_handoff")]
    #[test_case(plan_across_a_link; "plan_across_a_link")]
    #[test_case(linked::tests::fork_for_hub; "linked_fork")]
    fn opening_a_remote_tab_never_waits_on_the_network(
        open: fn(&mut EventLoop<'_>, SessionId) -> Landed,
    ) {
        let mut terminal = undrawn_terminal();
        let (mut event_loop, id, gate) = remote_event_loop(&mut terminal);
        let (opened, watchdog) = hold_network(gate, None);

        let landed = open(&mut event_loop, id);
        let _ = opened.send(());

        assert!(!watchdog.join().unwrap(), "{OPEN_STALLED}");
        finish_remote_open(&mut event_loop);
        landed(&mut event_loop);
        close_tabs(event_loop);
    }

    #[test]
    fn a_focus_on_an_opening_session_joins_its_open() {
        let mut terminal = undrawn_terminal();
        let (mut event_loop, id, gate) = remote_event_loop(&mut terminal);
        let (opened, watchdog) = hold_network(gate, None);

        focus_from_tab(&mut event_loop, id);
        let asked = focus_from_lua(&mut event_loop, id);
        let early = asked.as_ref().unwrap().try_recv();
        let _ = opened.send(());

        assert!(!watchdog.join().unwrap(), "{OPEN_STALLED}");
        assert_eq!(early, Err(flume::TryRecvError::Empty));
        finish_remote_open(&mut event_loop);
        assert_eq!(event_loop.sessions.len(), 2);
        focus_lands(asked, id, false)(&mut event_loop);
        close_tabs(event_loop);
    }

    /// The source tab is being removed by the time the plan's session opens,
    /// so the handoff is refused as it would have been before the open.
    #[test]
    fn a_plan_handoff_checks_its_source_again_once_the_session_opens() {
        let mut terminal = undrawn_terminal();
        let (mut event_loop, id, gate) = remote_event_loop(&mut terminal);
        let (opened, watchdog) = hold_network(gate, None);

        let landed = busy_plan_handoff(&mut event_loop, id);
        event_loop.sessions[0].app.being_removed = true;
        let _ = opened.send(());

        assert!(!watchdog.join().unwrap(), "{OPEN_STALLED}");
        finish_remote_open(&mut event_loop);
        assert_eq!((event_loop.sessions.len(), event_loop.focused), (1, 0));
        assert_eq!(
            event_loop.sessions[0].app.status_bar.flash_text(),
            Some(BEING_REMOVED)
        );
        drop(landed);
        close_tabs(event_loop);
    }

    /// A pending open holds the person's input, while a controller's request reaches the
    /// session's runtime at once and shows once the open finished.
    #[test]
    fn a_pending_remote_open_holds_input_but_not_controllers() {
        let mut terminal = undrawn_terminal();
        let (mut event_loop, id, gate) = remote_event_loop(&mut terminal);
        let (opened, watchdog) = hold_network(gate, None);

        event_loop.handle_action(0, Action::FocusSession(id));
        event_loop.input.feed(Event::FocusGained);
        let (reply, titled) = ControlReply::channel();
        event_loop.sessions[0]
            .handles
            .runtime_control()
            .request(
                ControlRequest::SetTitle {
                    title: CONTROLLER_TITLE.into(),
                    reply,
                }
                .into(),
            )
            .unwrap();
        let answered = titled.recv_timeout(OPEN_DEADLINE);
        while let Some(wake) = event_loop.next_wake(Duration::ZERO) {
            event_loop.handle_wake(wake).unwrap();
        }
        let held = event_loop.input.receiver().len();
        let _ = opened.send(());

        assert!(!watchdog.join().unwrap(), "{OPEN_STALLED}");
        assert!(matches!(answered, Ok(Ok(()))));
        assert_eq!(held, 1);
        finish_remote_open(&mut event_loop);
        let deadline = Instant::now() + OPEN_DEADLINE;
        while Instant::now() < deadline && !event_loop.input.receiver().is_empty() {
            if let Some(wake) = event_loop.next_wake(OPEN_DEADLINE) {
                event_loop.handle_wake(wake).unwrap();
            }
        }
        assert!(event_loop.input.receiver().is_empty());
        event_loop.sessions[0].follow_until(|app| app.state.session.title == CONTROLLER_TITLE);
        close_tabs(event_loop);
    }

    #[test_case(focus_from_tab; "asked_from_a_tab")]
    #[test_case(focus_from_lua; "asked_from_lua")]
    fn a_failed_remote_open_tells_its_asker(open: fn(&mut EventLoop<'_>, SessionId) -> Asked) {
        let mut terminal = undrawn_terminal();
        let (mut event_loop, id, gate) = remote_event_loop(&mut terminal);
        let storage = event_loop.ctx.storage.clone();
        let (opened, watchdog) = hold_network(gate, Some(WorkspaceError::Unavailable));

        let asked = open(&mut event_loop, id);
        let _ = opened.send(());

        assert!(!watchdog.join().unwrap(), "{OPEN_STALLED}");
        finish_remote_open(&mut event_loop);
        let failure = WorkspaceError::Unavailable.to_string();
        match asked {
            Some(reply) => assert_eq!(reply.recv().unwrap(), Err(failure)),
            None => assert_eq!(
                event_loop.sessions[0].app.status_bar.flash_text(),
                Some(failure.as_str())
            ),
        }
        assert_eq!((event_loop.sessions.len(), event_loop.focused), (1, 0));
        assert!(SessionLease::acquire(&storage, id).is_ok(), "{LEASE_KEPT}");
        close_tabs(event_loop);
    }

    #[test]
    fn an_open_pending_at_exit_lets_its_lease_go() {
        let mut terminal = undrawn_terminal();
        let (mut event_loop, id, gate) = remote_event_loop(&mut terminal);
        let storage = event_loop.ctx.storage.clone();
        let (exited, watchdog) = hold_network(gate, None);

        event_loop.handle_action(0, Action::FocusSession(id));
        drop(event_loop.shutdown(PaneState::Idle).unwrap());
        let lease = SessionLease::acquire(&storage, id);
        let _ = exited.send(());

        assert!(!watchdog.join().unwrap(), "{OPEN_STALLED}");
        assert!(lease.is_ok(), "{LEASE_KEPT}");
    }

    const HOLD_UNASKED: &str =
        "a test tab's runtime must ask its loop to hold the tabs it restores";
    const REMOVAL_KEPT: &str = "a test tab's runtime must hand a removal's request to its loop";

    /// A test's tab hands its runtime the restore guard and the vacate hook a running TUI's tab
    /// hands it, so the runtime asks the loop the tab runs in as a tab's runtime asks.
    #[test]
    fn a_test_tabs_runtime_asks_its_loop_as_a_running_tabs_does() {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let mut tab = test_host::Tab::new(&ctx.storage, &runtime.app, Arc::new(PlanProvider));
        tab.loop_asks = ctx.loop_asks();
        runtime.handles.close();
        runtime.handles = tab.attach(
            test_host::app_session(&runtime.app),
            Arc::clone(&runtime.lease),
            &runtime.app,
            ctx.config.clone(),
        );
        let session = runtime.id();
        let (restored, _) = ControlReply::channel();
        runtime
            .handles
            .forward(SessionCommand::Unrevert { reply: restored });
        let hold = ctx.restore_holds.received.recv_timeout(OPEN_DEADLINE);
        let (_order, leave) = Leave::pair();
        let (left, _) = ControlReply::channel();
        runtime.handles.forward(SessionCommand::Vacate {
            root: PathBuf::from(&runtime.app.state.session.cwd),
            destination: None,
            deadline: Instant::now() + OPEN_DEADLINE,
            leave,
            reply: left,
        });
        let ask = ctx.vacates.received.recv_timeout(OPEN_DEADLINE);
        runtime.handles.close();

        assert!(
            matches!(hold, Ok(RestoreHoldRequest::Hold { session: held, .. }) if held == session),
            "{HOLD_UNASKED}"
        );
        assert!(
            matches!(ask, Ok(VacateAsk { session: asked, .. }) if asked == session),
            "{REMOVAL_KEPT}"
        );
    }

    /// The UI restarts around a worktree move, so a tab whose stop outlasts the UI's deadline
    /// ends the move with the relocation error instead of reaching a new host beside the
    /// runtime still stopping it.
    #[test]
    fn a_worktree_move_never_reopens_a_tab_beside_its_stopping_runtime() {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let (guards, reached, lift) = test_host::stop_barrier();
        let mut tab = test_host::Tab::new(&ctx.storage, &runtime.app, Arc::new(PlanProvider));
        tab.stop_guards = Some(guards);
        tab.loop_asks = ctx.loop_asks();
        runtime.handles.close();
        runtime.handles = tab.attach(
            test_host::app_session(&runtime.app),
            Arc::clone(&runtime.lease),
            &runtime.app,
            ctx.config.clone(),
        );
        let cwd = PathBuf::from(&runtime.app.state.session.cwd);
        let reload = config_reload::tests::tab_roots_only(&cwd);
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        event_loop.relocation = Some(PendingRelocation {
            handoff: Handoff::Worktree(WorktreeRequest::Close(CloseRequest {
                root: cwd.clone(),
                main_root: cwd,
                branch: None,
            })),
            _workflows: Vec::new(),
        });

        let handed = event_loop
            .shutdown(PaneState::Idle)
            .map(|report| report.tabs.len());
        let stop_reached = reached.recv_timeout(OPEN_DEADLINE);
        drop(lift);

        assert_eq!(stop_reached, Ok(()), "{STOP_NEVER_REACHED}");
        let error = handed.expect_err(HANDED_ON_MID_STOP).to_string();
        assert!(error.starts_with(RELOCATION_SHUTDOWN_ERR), "{error}");
    }

    const RETIRE_STALLED: &str = "a session switch must not wait for the retired session to stop";
    const REOPEN_UNLANDED: &str = "the tab must run the session it switched to once it opened";
    const KEY_UNHELD: &str = "a key pressed while the tab switches sessions waits for the switch";
    const KEY_UNTAKEN: &str = "a key held while the tab switched sessions is taken once it did";

    /// A runtime whose session's stop waits at a barrier until the returned sender drops, as
    /// a stop slowed by a network link would, and the tab whose host runs it, which must
    /// outlive the stop. The receiver hears the stop reach the barrier.
    fn runtime_stopping_at_barrier() -> (
        SessionRuntime,
        SpawnCtx,
        test_host::Tab,
        flume::Receiver<()>,
        flume::Sender<()>,
    ) {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let (guards, reached, lift) = test_host::stop_barrier();
        let mut tab = test_host::Tab::new(&ctx.storage, &runtime.app, Arc::new(PlanProvider));
        tab.stop_guards = Some(guards);
        tab.loop_asks = ctx.loop_asks();
        runtime.handles.close();
        runtime.handles = tab.attach(
            test_host::app_session(&runtime.app),
            Arc::clone(&runtime.lease),
            &runtime.app,
            ctx.config.clone(),
        );
        (runtime, ctx, tab, reached, lift)
    }

    /// Lifts `barrier` once the returned sender is heard from or the deadline passes. The
    /// thread returns whether the deadline passed first.
    fn lift_when_told(barrier: flume::Sender<()>) -> (flume::Sender<()>, JoinHandle<bool>) {
        let (told, heard) = flume::bounded(1);
        let watchdog = thread::spawn(move || {
            let stalled = heard.recv_timeout(OPEN_DEADLINE).is_err();
            drop(barrier);
            stalled
        });
        (told, watchdog)
    }

    pub(super) fn drive_while(
        event_loop: &mut EventLoop<'_>,
        busy: impl Fn(&EventLoop<'_>) -> bool,
    ) {
        let deadline = Instant::now() + OPEN_DEADLINE;
        while busy(event_loop) && Instant::now() < deadline {
            if let Some(wake) = event_loop.next_wake(OPEN_DEADLINE) {
                event_loop.handle_wake(wake).unwrap();
            }
        }
    }

    /// `/new` in an idle tab retires its session off the loop: the tab paints and holds the
    /// keys pressed meanwhile, then runs the fresh session and takes them.
    #[test]
    fn a_new_session_never_waits_for_the_retired_one_to_stop() {
        let (runtime, ctx, _host, reached, lift) = runtime_stopping_at_barrier();
        let retired = runtime.id();
        let cwd = PathBuf::from(&runtime.app.state.session.cwd);
        let reload = config_reload::tests::tab_roots_only(&cwd);
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let (stopped, watchdog) = lift_when_told(lift);

        let actions = event_loop.sessions[0].app.reset_session();
        event_loop.dispatch(0, actions);
        let stop_reached = reached.recv_timeout(OPEN_DEADLINE);
        event_loop.paint().unwrap();
        event_loop.input.feed(Event::FocusGained);
        while let Some(wake) = event_loop.next_wake(Duration::ZERO) {
            event_loop.handle_wake(wake).unwrap();
        }
        let held = event_loop.input.receiver().len();
        let _ = stopped.send(());

        assert!(!watchdog.join().unwrap(), "{RETIRE_STALLED}");
        assert_eq!(stop_reached, Ok(()), "{STOP_NEVER_REACHED}");
        assert_eq!(held, 1, "{KEY_UNHELD}");
        drive_while(&mut event_loop, |event_loop| {
            event_loop.sessions[0].stepping() || !event_loop.input.receiver().is_empty()
        });
        let fresh = event_loop.sessions[0].id();
        assert_ne!(fresh, retired);
        assert!(
            event_loop.sessions[0].handles.runs_session(fresh),
            "{REOPEN_UNLANDED}"
        );
        assert!(event_loop.input.receiver().is_empty(), "{KEY_UNTAKEN}");
        close_tabs(event_loop);
    }

    const RESERVE_STALLED: &str = "a sandbox action must not wait on the loop for its reservation";
    const PARK_NEVER_ENTERED: &str = "the workflow runtime never took the parking request";
    const RESERVATION_UNLANDED: &str = "the sandbox action never got the tab's reservation";
    const KEY_TAKEN_WHILE_RESERVING: &str = "a key pressed while a sandbox action reserves waits";
    const KEY_UNTAKEN_ONCE_RESERVED: &str = "a key held while a sandbox action reserved is taken";

    /// A sandbox action reserves the tabs' workflows off the loop: while the workflow runtime
    /// is busy, the tab paints and holds the keys pressed, then the action goes ahead and the
    /// tab takes them.
    #[test]
    fn a_sandbox_action_never_waits_on_the_loop_for_a_busy_workflow_runtime() {
        let (runtime, ctx) = idle_runtime_configured(|ctx| {
            ctx.config.features = ctx.config.features.with(Feature::Workflows);
        });
        let workflow = test_host::runtime_workflow(&runtime.handles).expect(PARK_NEVER_ENTERED);
        let (entered, parked) = flume::bounded(1);
        let (lift, release) = flume::bounded(1);
        smol::spawn(async move { workflow.park(entered, release).await }).detach();
        let cwd = PathBuf::from(&runtime.app.state.session.cwd);
        let reload = config_reload::tests::tab_roots_only(&cwd);
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let park_entered = parked.recv_timeout(OPEN_DEADLINE);
        let (reserving, watchdog) = lift_when_told(lift);

        let first = event_loop.sandbox_gate(false);
        event_loop.paint().unwrap();
        event_loop.input.feed(Event::FocusGained);
        while let Some(wake) = event_loop.next_wake(Duration::ZERO) {
            event_loop.handle_wake(wake).unwrap();
        }
        let held = event_loop.input.receiver().len();
        let _ = reserving.send(());

        assert!(!watchdog.join().unwrap(), "{RESERVE_STALLED}");
        assert_eq!(park_entered, Ok(()), "{PARK_NEVER_ENTERED}");
        assert!(matches!(first, Ok(None)), "{RESERVE_STALLED}");
        assert_eq!(held, 1, "{KEY_TAKEN_WHILE_RESERVING}");
        let deadline = Instant::now() + OPEN_DEADLINE;
        let admitted = loop {
            match event_loop.sandbox_gate(false) {
                Ok(None) if Instant::now() < deadline => {
                    let _ = event_loop.next_wake(WAKE_POLL);
                }
                gated => break gated,
            }
        };
        assert_eq!(
            admitted.map(|reserved| reserved.map(|workflows| workflows.len())),
            Ok(Some(1)),
            "{RESERVATION_UNLANDED}"
        );
        drive_while(&mut event_loop, |event_loop| {
            !event_loop.input.receiver().is_empty()
        });
        assert!(
            event_loop.input.receiver().is_empty(),
            "{KEY_UNTAKEN_ONCE_RESERVED}"
        );
        close_tabs(event_loop);
    }

    const CD_STALLED: &str = "a local cd must not wait on the loop for the tabs it moves";
    const CD_UNLANDED: &str = "the tab never moved once the tabs it moves were held";

    /// A local `/cd` holds the tabs it moves still off the loop: while the workflow runtime is
    /// busy, the tab paints and holds the keys pressed, then it moves and takes them.
    #[test]
    fn a_local_cd_never_waits_on_the_loop_for_a_busy_workflow_runtime() {
        let (runtime, ctx) = idle_runtime_configured(|ctx| {
            ctx.config.features = ctx.config.features.with(Feature::Workflows);
        });
        let workflow = test_host::runtime_workflow(&runtime.handles).expect(PARK_NEVER_ENTERED);
        let (entered, parked) = flume::bounded(1);
        let (lift, release) = flume::bounded(1);
        smol::spawn(async move { workflow.park(entered, release).await }).detach();
        let destination = tempfile::tempdir().unwrap();
        let cwd = canonical_cwd(destination.path()).unwrap();
        let reload =
            config_reload::tests::tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let park_entered = parked.recv_timeout(OPEN_DEADLINE);
        let (reserving, watchdog) = lift_when_told(lift);

        event_loop.change_working_directory(0, cwd.clone());
        event_loop.paint().unwrap();
        event_loop.input.feed(Event::FocusGained);
        while let Some(wake) = event_loop.next_wake(Duration::ZERO) {
            event_loop.handle_wake(wake).unwrap();
        }
        let held = event_loop.input.receiver().len();
        let _ = reserving.send(());

        assert!(!watchdog.join().unwrap(), "{CD_STALLED}");
        assert_eq!(park_entered, Ok(()), "{PARK_NEVER_ENTERED}");
        assert_eq!(held, 1, "{KEY_TAKEN_WHILE_RESERVING}");
        drive_while(&mut event_loop, |event_loop| {
            event_loop.sessions[0].stepping() || !event_loop.input.receiver().is_empty()
        });
        let app = &event_loop.sessions[0].app;
        assert_eq!(
            app.state.session.cwd,
            cwd.to_string_lossy(),
            "{CD_UNLANDED}"
        );
        let moved = format!("cd {}", cwd.display());
        assert_eq!(app.status_bar.flash_text(), Some(moved.as_str()));
        assert!(
            event_loop.input.receiver().is_empty(),
            "{KEY_UNTAKEN_ONCE_RESERVED}"
        );
        close_tabs(event_loop);
    }

    const RELOCATION_STALLED: &str =
        "a workspace change must not wait on the loop for the tabs it holds";
    const RELOCATION_UNLANDED: &str =
        "the workspace change never went ahead once the tabs were held";
    const CHANGE_POLL: Duration = Duration::from_millis(20);

    /// Asks the loop to relocate its tab's session to `destination`, as the relocation modal does.
    fn ask_relocation(event_loop: &mut EventLoop<'_>, destination: &Path) {
        let request = SessionRelocation {
            sessions: event_loop.relocation_inventory().unwrap(),
            source_cwd: Some(event_loop.sessions[0].app.state.session.cwd.clone()),
            destination: canonical_cwd(destination)
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            include_project_usage: false,
            keep_plan: false,
        };
        event_loop.handle_action(
            0,
            Action::RelocateSessions {
                request,
                donor: None,
            },
        );
    }

    /// Asks the loop to close the tab's worktree once the tabs left it, as a removal that
    /// vacated it does.
    fn ask_worktree_close(event_loop: &mut EventLoop<'_>, _: &Path) {
        let root = PathBuf::from(&event_loop.sessions[0].app.state.session.cwd);
        let requester = event_loop.sessions[0].id();
        event_loop.settle_local_removal(RemovalProgress::Vacated {
            request: WorktreeRequest::Close(CloseRequest {
                main_root: root.clone(),
                root,
                branch: None,
            }),
            requester,
        });
    }

    /// A relocation or worktree change holds every tab still off the loop: while the workflow
    /// runtime is busy, the tab paints and holds the keys pressed, and the change goes ahead
    /// once the tabs are held.
    #[test_case(ask_relocation; "relocation")]
    #[test_case(ask_worktree_close; "worktree")]
    fn a_workspace_change_never_waits_on_the_loop_for_a_busy_workflow_runtime(
        ask: fn(&mut EventLoop<'_>, &Path),
    ) {
        let (runtime, ctx) = idle_runtime_configured(|ctx| {
            ctx.config.features = ctx.config.features.with(Feature::Workflows);
        });
        let workflow = test_host::runtime_workflow(&runtime.handles).expect(PARK_NEVER_ENTERED);
        let (entered, parked) = flume::bounded(1);
        let (lift, release) = flume::bounded(1);
        smol::spawn(async move { workflow.park(entered, release).await }).detach();
        let destination = tempfile::tempdir().unwrap();
        let reload =
            config_reload::tests::tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let park_entered = parked.recv_timeout(OPEN_DEADLINE);
        let (reserving, watchdog) = lift_when_told(lift);

        ask(&mut event_loop, destination.path());
        let deadline = Instant::now() + OPEN_DEADLINE;
        while event_loop.relocation_reserving.is_none()
            && event_loop.relocation.is_none()
            && Instant::now() < deadline
        {
            if let Some(wake) = event_loop.next_wake(CHANGE_POLL) {
                event_loop.handle_wake(wake).unwrap();
            }
            let _ = event_loop.tick();
        }
        event_loop.paint().unwrap();
        event_loop.input.feed(Event::FocusGained);
        while let Some(wake) = event_loop.next_wake(Duration::ZERO) {
            event_loop.handle_wake(wake).unwrap();
        }
        let held = event_loop.input.receiver().len();
        let _ = reserving.send(());

        assert!(!watchdog.join().unwrap(), "{RELOCATION_STALLED}");
        assert_eq!(park_entered, Ok(()), "{PARK_NEVER_ENTERED}");
        assert_eq!(held, 1, "{KEY_TAKEN_WHILE_RESERVING}");
        drive_while(&mut event_loop, |event_loop| {
            event_loop.relocation_reserving.is_some()
        });
        assert!(
            event_loop.relocation.is_some(),
            "{RELOCATION_UNLANDED}: {:?}",
            event_loop.sessions[0].app.status_bar.flash_text()
        );
        event_loop.relocation = None;
        close_tabs(event_loop);
    }

    const RESTORE_HOLD_STALLED: &str =
        "a restore its runtime runs must not wait on the loop for the tabs it holds";
    const RESTORE_HOLD_UNANSWERED: &str =
        "the runtime never heard its hold once the tabs were held";
    const KEY_UNTAKEN_WHILE_HOLDING: &str =
        "a key pressed while a runtime's restore holds the tabs is taken";

    /// A restore the tab's runtime runs has the loop hold its workspace's tabs off the loop:
    /// while the workflow runtime is busy, the tab paints and takes keys, and the runtime hears
    /// its hold once the tabs are held.
    #[test]
    fn a_runtime_restore_hold_never_waits_on_the_loop_for_a_busy_workflow_runtime() {
        let (runtime, ctx) = idle_runtime_configured(|ctx| {
            ctx.config.features = ctx.config.features.with(Feature::Workflows);
        });
        let workflow = test_host::runtime_workflow(&runtime.handles).expect(PARK_NEVER_ENTERED);
        let (entered, parked) = flume::bounded(1);
        let (lift, release) = flume::bounded(1);
        smol::spawn(async move { workflow.park(entered, release).await }).detach();
        let reload =
            config_reload::tests::tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let park_entered = parked.recv_timeout(OPEN_DEADLINE);
        let (reserving, watchdog) = lift_when_told(lift);
        let (reply, answer) = flume::bounded(1);
        let session = event_loop.sessions[0].id();

        event_loop
            .ctx
            .restore_holds
            .requests
            .send(RestoreHoldRequest::Hold { session, reply })
            .unwrap();
        while let Some(wake) = event_loop.next_wake(Duration::ZERO) {
            event_loop.handle_wake(wake).unwrap();
        }
        event_loop.paint().unwrap();
        event_loop.input.feed(Event::FocusGained);
        while let Some(wake) = event_loop.next_wake(Duration::ZERO) {
            event_loop.handle_wake(wake).unwrap();
        }
        let taken = event_loop.input.receiver().is_empty();
        let _ = reserving.send(());

        assert!(!watchdog.join().unwrap(), "{RESTORE_HOLD_STALLED}");
        assert_eq!(park_entered, Ok(()), "{PARK_NEVER_ENTERED}");
        assert!(taken, "{KEY_UNTAKEN_WHILE_HOLDING}");
        let hold = answer.recv_timeout(OPEN_DEADLINE);
        assert!(matches!(hold, Ok(Some(_))), "{RESTORE_HOLD_UNANSWERED}");
        drop(hold);
        close_tabs(event_loop);
    }

    const LAST_WORDS: &str = "sent before the session stopped publishing";
    const LAST_WORDS_UNHEARD: &str =
        "a tab never heard what its session sent before it stopped publishing";

    /// A session that stops publishing with events its tab has not read, as a remote tab's
    /// dropped link leaves it, still wakes the tab with each of them.
    #[test]
    fn a_tab_hears_what_its_session_sent_before_it_stopped_publishing() {
        let (runtime, ctx) = idle_runtime_with_context();
        let reload =
            config_reload::tests::tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let (_sender, hub, stopped) = SessionEvents::channel(SessionSnapshot::default());
        hub.publish(Envelope {
            task: None,
            event: AgentEvent::TextDelta {
                text: LAST_WORDS.into(),
            },
            subagent: None,
            run_id: event_loop.sessions[0].app.run_id,
            workflow: None,
        })
        .unwrap();
        hub.close();
        let live = mem::replace(&mut event_loop.sessions[0].handles.agent_rx, stopped);

        let heard = iter::from_fn(|| event_loop.next_wake(Duration::ZERO)).any(|wake| {
            matches!(
                wake,
                Wake::Agent(0, envelope)
                    if matches!(&envelope.event, AgentEvent::TextDelta { text } if text == LAST_WORDS)
            )
        });
        event_loop.sessions[0].handles.agent_rx = live;

        assert!(heard, "{LAST_WORDS_UNHEARD}");
        close_tabs(event_loop);
    }

    const RENDERED: &str = "rendered off the loop";
    const RENDER_PUBLISHED: &str = "what a tab's chat rendered reached the session's events";
    const RENDER_UNHEARD: &str = "the tab never heard what its chat rendered";

    /// What a tab's chats render off the loop comes back to the tab on its own lane, never on
    /// the session's events that other controllers, and a host the session runs on, read.
    #[test]
    fn a_render_comes_back_on_the_tab_lane_never_on_the_session_events() {
        let (runtime, ctx) = idle_runtime_with_context();
        let reload =
            config_reload::tests::tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let rendered = event_loop.sessions[0].app.restore_event_tx.clone().unwrap();

        rendered
            .send(AgentEvent::TextDelta {
                text: RENDERED.into(),
            })
            .unwrap();
        let published = iter::from_fn(|| event_loop.sessions[0].handles.agent_rx.try_recv().ok())
            .any(|envelope| envelope.run_id == RESTORE_RUN_ID);
        let heard = iter::from_fn(|| event_loop.next_wake(Duration::ZERO)).any(
            |wake| matches!(wake, Wake::Agent(0, envelope) if envelope.run_id == RESTORE_RUN_ID),
        );

        assert!(!published, "{RENDER_PUBLISHED}");
        assert!(heard, "{RENDER_UNHEARD}");
        close_tabs(event_loop);
    }
}
