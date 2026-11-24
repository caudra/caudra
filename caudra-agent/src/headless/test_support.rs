use std::collections::HashMap;
#[cfg(unix)]
use std::fs::Permissions;
use std::future::Future;
use std::iter;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use async_lock::{Mutex, MutexGuard as AsyncMutexGuard};
use caudra_automation::event::{Event as FiredEvent, EventDetail};
use caudra_automation::request::{AutomationRequest, AutomationResponse, ProfileArming};
use caudra_automation::snapshot::{ArmOrigin, AutomationEvent, FiringStatus, FiringSummary};
use caudra_config::ToolKey;
use caudra_config::decisions::DecisionsConfig;
use caudra_config::mcp::DEFAULT_TIMEOUT_MS;
use caudra_config::{
    AutomationsConfig, AutopilotConfig, FeatureFlags, MessagingConfig, ModelPolicy,
    ResumeInterrupted, SnapshotsConfig,
};
use caudra_providers::model::{Billing, Model};
use caudra_providers::provider::Provider;
use caudra_providers::{
    AgentError, CacheKey, HistoryItem, Message, ProviderEvent, RequestOptions, StopReason,
    StreamResponse, Timeouts, TokenUsage, active_history_items, expand_message,
};
use caudra_providers::{ContentBlock, Role};
use caudra_storage::StateDir;
use caudra_storage::goal_log::GoalEnd;
use caudra_storage::id::{ControllerId, SessionId, SessionRef};
use caudra_storage::local_documents::LocalDocumentStore;
use caudra_storage::sessions::{
    PermissionMode, SessionDatabase, SessionLease, StoredMode, StoredPeerControls,
};
use caudra_storage::thinking::StoredThinking;
use caudra_storage::usage_ledger::LedgerPurpose;
use caudra_storage::workspace_binding::StoredWorkspaceBinding;
use caudra_workflow::{RunSnapshot, RunStatus, WorkflowEvent, WorkflowRequest, WorkflowResponse};
use caudra_workspace::WorkspaceSession;
use flume::Receiver;
use futures_lite::future;
use serde_json::Value;
use smol::Timer;
use tempfile::TempDir;

use super::handle::InteractiveHandle;
use super::params::TabRuntime;
use super::run_loop::spawn_prepared_session;
use super::{
    AutomationParams, AutopilotParams, HandedSession, InteractiveParams, InteractiveStartError,
    McpStart, PendingAutomations, PreparedInteractive, RemoteEnvironment, SdkAutomations,
    SessionStore, prepare_interactive, session_save,
};
use crate::agent;
use crate::agent::subagent::TaskIdentity;
use crate::agent::task_runner::{ModeResolver, TaskRequest};
use crate::automation::catalog::Frontend;
use crate::automation::clock::{Clock, FakeClock};
use crate::automation::handle::AutomationHandle;
use crate::automation::manager::RuntimeDeps as AutomationDeps;
use crate::automation::testing::AutomationFixture;
use crate::autopilot::AutopilotHandle;
use crate::background::{BackgroundTasks, TaskDelivery};
use crate::cancel::CancelToken;
use crate::mcp::config::{McpConfig, RawServerConfig, RawStdioFields, RawTransport};
use crate::peers::{PeerDescriptor, PeerHost, PeerSession};
use crate::permissions::{PermissionError, PermissionManager};
use crate::prompt::ResolvedSlots;
use crate::prompt::profile::{PROFILE_DIR, PromptProfileCatalog, SystemPromptProfile};
use crate::session::anchor::HistoryAnchor;
use crate::session::changes::{ChangeStores, SessionChanges};
use crate::session::control::{
    ControlError, ControlReply, Controller, ForkedSession, GoalAdmission, GoalRequest, Leave,
    LeaveOrder, ModeModel, PlanChoice, QueueItem, QueueOutcome, QueuePrompt, QueueRequest,
    SessionCommand, SessionControl, SessionModel, SessionSettings, Transition, TransitionReceipt,
};
use crate::session::hooks::SessionHooks;
use crate::session::queue::QueueReceiver;
use crate::session::transition::{BoundarySwap, Swap};
use crate::session::turn::{ModelSlot, PromptSlotSource};
use crate::session::{
    NativeSubscription, PlanEntry, SaveResponder, SessionEvent, SessionRuntimes, SessionSelection,
    SessionStateChange,
};
use crate::tools::registry::BoxFuture;
use crate::tools::test_support::stub_ctx_with;
use crate::tools::{LocalTools, PermissionScopes, ToolRegistry};
use crate::types::SubagentInfo;
#[cfg(unix)]
use crate::types::ToolDoneEvent;
use crate::workflow::WorkflowHandle;
use crate::worktree::CLOSING_WITHIN;
use crate::{
    AgentConfig, AgentEvent, AgentInput, AgentMode, AnswerBroker, DoneReason, Envelope,
    EventSender, McpCommand, McpHandle, McpServerStatus, PermissionsConfig, PromptAdmission,
    QueueItemId, QueuePosition, StoredSession, ThinkingConfig, TurnCompleteEvent,
};

const SESSION_ID: &str = "CNK1hV6GWoysH3KQMm5wu";

pub(super) const CWD: &str = "/project";

pub(super) const MODEL_SPEC: &str = "anthropic/claude-test";

pub(super) const PERMISSION_REQUEST_ID: &str = "headless-permission";

pub(super) const PERMISSION_COMMAND: &str = "headless-permission-command";

pub(super) const PERMISSION_TOOL: &str = "bash";

pub(super) const EVENT_WRITE_FAILED: &str = "event write failed";

pub(super) const CONTROLLER_LABEL: &str = "remote controller";

pub(super) const PLANNING_PROMPT: &str = "plan the migration";

pub(super) const COMPACTION_SUMMARY: &str = "the migration was planned";

pub(super) const CHANGE_PROMPT: &str = "change the files";

pub(super) const QUEUE_UNANSWERED: &str = "the session answers a queue request at once";

const VACATE_UNANSWERED: &str = "the session answers a removal once its writer stored";

pub(super) const VACATED_ROOT: &str = "/projects/removed";

pub(super) const CONTROL_RUN_ID: u64 = 42;

pub(super) const FIRST_RUN: u64 = 0;

pub(super) const PLAN_FILE_NAME: &str = "plan.md";

pub(super) const CONTROL_TASK_ID: &str = "control-task";

pub(super) const OTHER_CONTROL_TASK_ID: &str = "other-control-task";

pub(super) const CONTROL_ANSWER: &str = "controller answer";

pub(super) const CONTROL_LABEL: &str = "test controller";

pub(super) const CONTROL_DEADLINE: Duration = Duration::from_secs(5);

pub(super) const NO_CONTROL_REPLY: &str = "session control did not reply";

pub(super) fn control_handle() -> (TempDir, InteractiveHandle, Receiver<QueuePosition>) {
    let temp = TempDir::new().unwrap();
    let state_dir = StateDir::from_path(temp.path().to_path_buf());
    let lease = Arc::new(SessionLease::acquire(&state_dir, session_id()).unwrap());
    let mut handle = InteractiveHandle::for_test(
        state_dir,
        lease,
        Arc::new(permission_manager()),
        Arc::default(),
    );
    let (sender, receiver) = flume::unbounded();
    handle.cancel_tx = sender;
    (temp, handle, receiver)
}

pub(super) fn await_control<T>(
    response: Receiver<Result<T, ControlError>>,
) -> Result<T, ControlError> {
    smol::block_on(future::race(
        async { response.recv_async().await.unwrap() },
        async {
            Timer::after(CONTROL_DEADLINE).await;
            panic!("{NO_CONTROL_REPLY}");
        },
    ))
}

pub(super) fn set_goal(handle: &InteractiveHandle, condition: &str) -> GoalAdmission {
    let (reply, response) = ControlReply::channel();
    handle
        .request(
            SessionCommand::Goal(GoalRequest::Set {
                condition: condition.into(),
                reply,
            })
            .into(),
        )
        .unwrap();
    await_control(response).unwrap()
}

pub(super) fn enable(server: &str) -> McpCommand {
    McpCommand::Toggle {
        server: server.into(),
        enabled: true,
    }
}

/// Where `server` stands once every command sent before stopping `mcp` ran.
pub(super) async fn status_after_shutdown(
    mcp: &McpHandle,
    server: &str,
) -> Option<McpServerStatus> {
    mcp.shutdown().await;
    mcp.reader()
        .load()
        .infos
        .iter()
        .find(|info| info.name == server)
        .map(|info| info.status.clone())
}

/// How a front end hands a running session its settings.
#[derive(Clone, Copy)]
pub(super) enum SettingsPath {
    Request,
    Shares,
}

pub(super) fn hand_settings(
    handle: &InteractiveHandle,
    path: SettingsPath,
    settings: SessionSettings,
) {
    match path {
        SettingsPath::Request => {
            let (reply, response) = ControlReply::channel();
            let reload = SessionCommand::ReloadSettings {
                settings: Box::new(settings),
                reply,
            };
            handle.request(reload.into()).unwrap();
            await_control(response).unwrap();
        }
        SettingsPath::Shares => handle.shares().publish_settings(settings),
    }
}

pub(super) async fn vacate_async(
    handle: &InteractiveHandle,
) -> (Result<(), ControlError>, LeaveOrder) {
    let (reply, response) = ControlReply::channel();
    let (order, leave) = Leave::pair();
    handle
        .request(
            SessionCommand::Vacate {
                root: PathBuf::from(VACATED_ROOT),
                destination: None,
                deadline: Instant::now() + CLOSING_WITHIN,
                leave,
                reply,
            }
            .into(),
        )
        .unwrap();
    let answer = response.recv_async().await.expect(VACATE_UNANSWERED);
    (answer, order)
}

pub(super) fn controller() -> Controller {
    Controller {
        id: ControllerId::generate(),
        label: CONTROLLER_LABEL.into(),
    }
}

/// The texts of the prompts one claim hands a run, in order.
pub(super) fn claimed_texts(queue: &QueueReceiver) -> Vec<String> {
    queue
        .claim_idle(0)
        .into_iter()
        .filter_map(|(_, item)| match item {
            QueueItem::Message { input, .. } => Some(input.message),
            QueueItem::Compact { .. } => None,
        })
        .collect()
}

pub(super) fn queue_request<T>(
    handle: &InteractiveHandle,
    request: impl FnOnce(ControlReply<T>) -> QueueRequest,
) -> Result<T, ControlError> {
    let (reply, response) = ControlReply::channel();
    handle
        .request(SessionCommand::Queue(request(reply)).into())
        .unwrap();
    response.try_recv().expect(QUEUE_UNANSWERED)
}

pub(super) fn session_id() -> SessionId {
    SESSION_ID.parse().unwrap()
}

pub(super) fn store_in(tmp: &TempDir) -> SessionStore {
    SessionStore::open_in(
        StateDir::from_path(tmp.path().to_path_buf()),
        session_id(),
        CWD,
        MODEL_SPEC,
    )
    .unwrap()
}

pub(super) fn load(tmp: &TempDir) -> StoredSession {
    StoredSession::load(session_id(), &StateDir::from_path(tmp.path().to_path_buf())).unwrap()
}

pub(super) fn permission_manager() -> PermissionManager {
    PermissionManager::new_nonpersistent(
        PermissionsConfig::default(),
        PathBuf::from(CWD),
        Arc::default(),
    )
}

pub(super) async fn enforce_test_permission(
    permissions: &PermissionManager,
    response: Option<&AnswerBroker>,
    events: &EventSender,
) -> Result<(), PermissionError> {
    permissions
        .enforce_with_identity(
            &ToolKey::native(PERMISSION_TOOL),
            &PermissionScopes {
                scopes: vec![PERMISSION_COMMAND.into()],
                force_prompt: false,
                plan_scoped: false,
            },
            &serde_json::json!({"command": PERMISSION_COMMAND}),
            events,
            response,
            PERMISSION_REQUEST_ID,
            &CancelToken::none(),
            None,
            None,
            false,
            None,
        )
        .await
}

pub(super) async fn pending_permission(
    permissions: &Arc<PermissionManager>,
) -> smol::Task<Result<(), PermissionError>> {
    let (event_tx, event_rx) = flume::unbounded();
    let permissions = Arc::clone(permissions);
    let task = smol::spawn(async move {
        enforce_test_permission(
            &permissions,
            Some(&AnswerBroker::default()),
            &EventSender::new(event_tx, 0),
        )
        .await
    });
    assert!(matches!(
        event_rx.recv_async().await.unwrap().event,
        AgentEvent::PermissionRequest(request) if request.id == PERMISSION_REQUEST_ID
    ));
    task
}

pub(super) fn stored(tmp: &TempDir) -> bool {
    StoredSession::load(session_id(), &StateDir::from_path(tmp.path().to_path_buf())).is_ok()
}

pub(super) const WORKFLOW_NAME: &str = "echo";

pub(super) const WORKFLOW_SOURCE: &str = r#"
export const meta = { name: "echo", description: "A test workflow" };
const first = await agent("hello", { label: "worker" });
return { report: first.output };
"#;

const PROJECT_WORKFLOWS: &str = ".caudra/workflows";

const WORKFLOW_EXTENSION: &str = "ts";

const AUTOMATION_EXTENSION: &str = "ts";

pub(super) const ANSWER: &str = "the worker's findings";

pub(super) const PROMPT: &str = "what did the workflow find?";

pub(super) const SECOND_PROMPT: &str = "and now?";

pub(super) const RETRIED_PROMPT: &str = "and instead?";

pub(super) const COMPLETION_HEADING: &str = "Workflow echo (echo) finished with status completed.";

pub(super) const EVENTS_CLOSED: &str = "the session dropped its event channel";

pub(super) const NO_RUNTIME: &str = "the session must attach a workflow runtime";

pub(super) const REPORTED_ONCE: &str = "a completion is reported in one prompt only";

const TITLE_TEST_DEADLINE: Duration = Duration::from_secs(30);

pub(super) const TURN_NEVER_ENDED: &str = "the turn never ended";

pub(super) const TITLE_NEVER_ARRIVED: &str = "the title never arrived";

pub(super) const SESSION_NEVER_STOPPED: &str = "the session never stopped";

/// Answers every request with `ANSWER`, or parks forever once built to
/// hang. Each request's messages are kept, and `started` fires per
/// request so a test can wait for an agent to be in flight.
pub(super) struct ScriptedProvider {
    hang: bool,
    /// Bound by each request before it signals `started`, so swapping it
    /// afterwards never reaches a request already out.
    pub(super) responses: StdMutex<Option<Receiver<StreamResponse>>>,
    started: flume::Sender<()>,
    pub(super) requests: std::sync::Mutex<Vec<Vec<Message>>>,
    pub(super) models: std::sync::Mutex<Vec<String>>,
    pub(super) systems: std::sync::Mutex<Vec<String>>,
    pub(super) tools: StdMutex<Vec<Value>>,
    pub(super) thinking: StdMutex<Vec<ThinkingConfig>>,
    /// Answered before any response, last first.
    pub(super) errors: StdMutex<Vec<AgentError>>,
    /// Taken by the first title request, which sends on it once and then
    /// never answers, so the sender lives exactly as long as the request.
    pub(super) title_hold: StdMutex<Option<flume::Sender<()>>>,
}

impl ScriptedProvider {
    /// The text of the last prompt the caller sent in every request, in
    /// order. Caudra's own injections trail that prompt and carry the same
    /// role, so they have to be skipped rather than mistaken for it.
    pub(super) fn user_prompts(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|messages| {
                messages
                    .iter()
                    .rev()
                    .find(|message| {
                        matches!(message.role, Role::User)
                            && !message.is_observation()
                            && !message.is_mention()
                            && message.display_text.as_deref() != Some("")
                    })
                    .and_then(Message::first_text_content)
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect()
    }

    pub(super) fn models(&self) -> Vec<String> {
        self.models.lock().unwrap().clone()
    }
}

impl Provider for ScriptedProvider {
    fn stream_message<'a>(
        &'a self,
        model: &'a Model,
        messages: &'a [Message],
        system: &'a str,
        tools: &'a Value,
        _: &'a flume::Sender<ProviderEvent>,
        options: RequestOptions,
        _: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async move {
            let title_hold = (system == crate::prompt::TITLE_SYSTEM)
                .then(|| self.title_hold.lock().unwrap().take())
                .flatten();
            if let Some(hold) = title_hold {
                let _ = hold.send_async(()).await;
                futures_lite::future::pending::<()>().await;
            }
            self.requests.lock().unwrap().push(messages.to_vec());
            self.models.lock().unwrap().push(model.id.clone());
            self.systems.lock().unwrap().push(system.to_owned());
            self.tools.lock().unwrap().push(tools.clone());
            self.thinking.lock().unwrap().push(options.thinking);
            let responses = self.responses.lock().unwrap().clone();
            let _ = self.started.send(());
            if let Some(error) = self.errors.lock().unwrap().pop() {
                return Err(error);
            }
            if self.hang {
                futures_lite::future::pending().await
            }
            if let Some(responses) = responses {
                return Ok(responses.recv_async().await.unwrap());
            }
            Ok(StreamResponse {
                message: Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::Text {
                        text: ANSWER.into(),
                    }],
                    ..Default::default()
                },
                stop_reason: Some(StopReason::EndTurn),
                ..Default::default()
            })
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<caudra_providers::ModelInfo>, AgentError>> {
        Box::pin(async { unreachable!() })
    }
}

pub(super) const REMOTE_PLATFORM: &str = "sandbox-os";

/// An interactive session over a scripted provider, with one project
/// workflow on disk and a runtime attached.
pub(super) struct WorkflowSession {
    pub(super) _temp: TempDir,
    pub(super) state_dir: StateDir,
    pub(super) project: PathBuf,
    pub(super) provider: Arc<ScriptedProvider>,
    pub(super) started: flume::Receiver<()>,
    pub(super) features: FeatureFlags,
    pub(super) local_documents: Option<Arc<LocalDocumentStore>>,
    /// The checkout a local session's plan lives in, which is otherwise the test's own
    /// working directory.
    pub(super) host_cwd: Option<PathBuf>,
    pub(super) registry: Arc<ToolRegistry>,
    pub(super) titles: bool,
    pub(super) slots: Arc<dyn PromptSlotSource>,
    pub(super) hooks: Option<Arc<dyn SessionHooks>>,
    pub(super) system_override: Option<String>,
    pub(super) append_system: Option<String>,
    pub(super) profile: Option<Arc<SystemPromptProfile>>,
    /// The conversation the session resumes.
    pub(super) history: Vec<Message>,
    pub(super) model: Model,
    pub(super) resume_interrupted: ResumeInterrupted,
    pub(super) messaging: MessagingConfig,
    pub(super) peer_host: Option<Arc<PeerHost>>,
    pub(super) mcp_start: Option<McpStart>,
    pub(super) tab: TabRuntime,
    /// Restores a history whose first item is stored twice, which fails to restore.
    pub(super) duplicated_history: bool,
    /// Seeds what an earlier process left in the store before the session opens on it.
    pub(super) seed_store: Option<fn(&mut SessionStore)>,
    /// Resumes the store's active conversation, as a load does, in place of `history`.
    pub(super) resume_stored: bool,
    /// Hands the session over as a front end prepares it, kept in the harness's storage, so
    /// it starts as an attached one does.
    pub(super) handed: bool,
}

impl WorkflowSession {
    pub(super) fn new(hang: bool) -> Self {
        let temp = TempDir::new().unwrap();
        let project = temp.path().join("project");
        let workflows = project.join(PROJECT_WORKFLOWS);
        std::fs::create_dir_all(&workflows).unwrap();
        std::fs::write(
            workflows.join(format!("{WORKFLOW_NAME}.{WORKFLOW_EXTENSION}")),
            WORKFLOW_SOURCE,
        )
        .unwrap();
        let (started_tx, started) = flume::unbounded();
        Self {
            state_dir: StateDir::from_path(temp.path().to_path_buf()),
            project: project.canonicalize().unwrap(),
            provider: Arc::new(ScriptedProvider {
                hang,
                responses: StdMutex::new(None),
                started: started_tx,
                requests: std::sync::Mutex::new(Vec::new()),
                models: std::sync::Mutex::new(Vec::new()),
                systems: std::sync::Mutex::new(Vec::new()),
                tools: StdMutex::default(),
                thinking: StdMutex::default(),
                errors: StdMutex::new(Vec::new()),
                title_hold: StdMutex::new(None),
            }),
            started,
            features: FeatureFlags::all(),
            local_documents: None,
            host_cwd: None,
            registry: Arc::new(ToolRegistry::default()),
            titles: false,
            slots: Arc::new(ResolvedSlots::default()),
            hooks: None,
            system_override: None,
            append_system: None,
            profile: None,
            history: Vec::new(),
            model: Model::from_spec(MODEL_SPEC).unwrap(),
            resume_interrupted: ResumeInterrupted::Auto,
            messaging: MessagingConfig::default(),
            peer_host: None,
            mcp_start: None,
            tab: TabRuntime::default(),
            duplicated_history: false,
            seed_store: None,
            resume_stored: false,
            handed: false,
            _temp: temp,
        }
    }

    pub(super) fn config(&self) -> AgentConfig {
        AgentConfig {
            generate_titles: self.titles,
            summarize_memory: false,
            compaction_requirements: false,
            features: self.features,
            resume_interrupted: self.resume_interrupted,
            messaging: self.messaging.clone(),
            ..AgentConfig::default()
        }
    }

    pub(super) async fn spawn(&self, workflows: bool) -> InteractiveHandle {
        self.spawn_in(workflows, None).await
    }

    pub(super) async fn spawn_in(
        &self,
        workflows: bool,
        workspace: Option<WorkspaceSession>,
    ) -> InteractiveHandle {
        self.spawn_session(workflows, workspace, false).await
    }

    pub(super) async fn spawn_session(
        &self,
        workflows: bool,
        workspace: Option<WorkspaceSession>,
        background: bool,
    ) -> InteractiveHandle {
        self.spawn_with(workflows, workspace, background, None, None)
            .await
    }

    pub(super) async fn spawn_with(
        &self,
        workflows: bool,
        workspace: Option<WorkspaceSession>,
        background: bool,
        automations: Option<AutomationParams>,
        autopilot: Option<AutopilotParams>,
    ) -> InteractiveHandle {
        self.try_spawn_with(workflows, workspace, background, automations, autopilot)
            .await
            .unwrap()
    }

    pub(super) async fn try_spawn_with(
        &self,
        workflows: bool,
        workspace: Option<WorkspaceSession>,
        background: bool,
        automations: Option<AutomationParams>,
        autopilot: Option<AutopilotParams>,
    ) -> Result<InteractiveHandle, InteractiveStartError> {
        let binding = workspace.as_ref().map(|workspace| {
            StoredWorkspaceBinding::new_with_cursor(
                workspace.binding().clone(),
                workspace.cursor().clone(),
                None,
            )
            .unwrap()
        });
        let cwd = if workspace.is_some() {
            PathBuf::from(".")
        } else {
            self.project.clone()
        };
        let context = match &workspace {
            Some(workspace) => Some(
                crate::remote_project_context::load_remote_project_context(
                    workspace,
                    FeatureFlags::all(),
                )
                .await
                .unwrap(),
            ),
            None => None,
        };
        let lease = Arc::new(SessionLease::acquire(&self.state_dir, session_id()).unwrap());
        let mut store = if self.handed {
            // A front end hands its session over before it ever wrote it.
            let mut session = binding.as_ref().map_or_else(
                || StoredSession::new(MODEL_SPEC, &cwd.to_string_lossy()),
                |binding| {
                    StoredSession::new_with_workspace(
                        MODEL_SPEC,
                        &cwd.to_string_lossy(),
                        binding.clone(),
                    )
                },
            );
            session.id = session_id();
            SessionStore::from_session(self.state_dir.clone(), session, true, Arc::clone(&lease))
        } else {
            SessionStore::open_in_with_lease(
                self.state_dir.clone(),
                session_id(),
                &cwd.to_string_lossy(),
                MODEL_SPEC,
                Arc::clone(&lease),
                binding.as_ref(),
            )
            .unwrap()
        };
        if let Some(seed) = self.seed_store {
            seed(&mut store);
        }
        let mut params = InteractiveParams {
            model: self.model.clone(),
            config: self.config(),
            permissions_config: PermissionsConfig::default(),
            decisions_config: DecisionsConfig::default(),
            snapshots: SnapshotsConfig::default(),
            change_stores: ChangeStores::default(),
            timeouts: Timeouts::default(),
            prompt_slots: Arc::clone(&self.slots),
            session_hooks: self.hooks.clone(),
            thinking: crate::ThinkingConfig::default(),
            fast: false,
            system_prompt_profile: self.profile.clone(),
            system_prompt_profile_name: None,
            prompt_profiles: Arc::new(PromptProfileCatalog::default()),
            excluded_tools: Vec::new(),
            registry: Arc::clone(&self.registry),
            mcp_handle: None,
            mcp_start: self.mcp_start.clone(),
            initial_wd: cwd.clone(),
            session_id: SessionRef::from(session_id()),
            session_lease: lease,
            expected_write_version: None,
            initial_history: Vec::new(),
            prepared_session: None,
            seed_permission_mode: Some(PermissionMode::Yolo),
            structured_permission_rules: store.session.meta.structured_permission_rules.clone(),
            session_permission_mode: store.session.meta.permission_mode.clone(),
            system_prompt_override: self.system_override.clone(),
            append_system_prompt: self.append_system.clone(),
            model_policy: Arc::new(ModelPolicy::default()),
            plugin_rules: Arc::default(),
            local_tools: LocalTools::default(),
            mcp_elicitors: None,
            workflow_mode: workflows.then(|| Arc::new(|| AgentMode::Build) as ModeResolver),
            workspace_binding: binding,
            remote_environment: workspace.as_ref().map(|_| RemoteEnvironment {
                cwd: cwd.to_string_lossy().into_owned(),
                platform: REMOTE_PLATFORM.into(),
            }),
            workspace_session: workspace,
            remote_project_context: context,
            host_cwd: self.host_cwd.clone(),
            local_documents: self.local_documents.clone(),
            automations,
            autopilot,
            peer_host: self.peer_host.clone(),
            peer_agent: None,
            tab: self.tab.clone(),
        };
        let mut items = if self.resume_stored {
            active_history_items(store.session.messages(), store.history_head()).unwrap()
        } else {
            self.history.iter().fold(Vec::new(), |mut items, message| {
                let parent = items.last().map(|item: &HistoryItem| item.id);
                items.extend(expand_message(message, parent));
                items
            })
        };
        if self.duplicated_history {
            items.extend(items.first().cloned());
        }
        if self.handed {
            params.prepared_session = Some(HandedSession {
                session: Box::new(store.session.clone()),
                storage: self.state_dir.clone(),
            });
            params.initial_history = items;
            params.tab.model.get_or_insert_with(|| {
                Arc::new(ArcSwap::from_pointee(ModelSlot {
                    model: self.model.clone(),
                    provider: Arc::clone(&self.provider) as Arc<dyn Provider>,
                    home: None,
                }))
            });
            drop(store);
            return spawn_prepared_session(prepare_interactive(params).await?, background).await;
        }
        spawn_prepared_session(
            PreparedInteractive {
                params,
                items,
                model: self.model.clone(),
                provider: Arc::clone(&self.provider) as Arc<dyn Provider>,
                store,
                changes: SessionChanges::default(),
            },
            background,
        )
        .await
    }
}

/// Settles `waited`, failing the test as soon as it takes longer than
/// [`TITLE_TEST_DEADLINE`] rather than hanging until the runner's limit.
pub(super) async fn within<T>(failure: &str, waited: impl Future<Output = T>) -> T {
    let deadline = async {
        Timer::after(TITLE_TEST_DEADLINE).await;
        panic!("{failure} within {TITLE_TEST_DEADLINE:?}");
    };
    futures_lite::future::or(waited, deadline).await
}

pub(super) async fn shutdown_interactive(handle: InteractiveHandle) {
    let InteractiveHandle { open, task, .. } = handle;
    drop(open);
    task.await;
}

struct ControlledChild {
    responses: Receiver<StreamResponse>,
    started: flume::Sender<()>,
}

impl Provider for ControlledChild {
    fn stream_message<'a>(
        &'a self,
        _: &'a Model,
        _: &'a [Message],
        _: &'a str,
        _: &'a Value,
        _: &'a flume::Sender<ProviderEvent>,
        _: RequestOptions,
        _: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async move {
            self.started.send(()).unwrap();
            Ok(self.responses.recv_async().await.unwrap())
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<caudra_providers::ModelInfo>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

pub(super) async fn background_child(
    tasks: &BackgroundTasks,
    id: &str,
) -> (flume::Sender<StreamResponse>, Receiver<()>, String) {
    background_child_in(tasks, id, AgentMode::Build).await
}

pub(super) async fn background_child_in(
    tasks: &BackgroundTasks,
    id: &str,
    mode: AgentMode,
) -> (flume::Sender<StreamResponse>, Receiver<()>, String) {
    let (responses, rx) = flume::unbounded();
    let (started, starts) = flume::unbounded();
    let provider = Arc::new(ControlledChild {
        responses: rx,
        started,
    });
    let task_id = admit_background_child(tasks, id, mode, provider).await;
    starts.recv_async().await.unwrap();
    (responses, starts, task_id)
}

/// Admits a background task `id` whose requests go to `provider`.
pub(super) async fn admit_background_child(
    tasks: &BackgroundTasks,
    id: &str,
    mode: AgentMode,
    provider: Arc<dyn Provider>,
) -> String {
    let mut ctx = stub_ctx_with(&mode, None, Some(id));
    ctx.provider = provider;
    let (event_tx, events) = flume::unbounded();
    ctx.event_tx = EventSender::new(event_tx, 0);
    let TaskDelivery::Background(receipt) = tasks
        .execute(
            &ctx,
            TaskRequest {
                prompt: Some(PROMPT.into()),
                label: id.into(),
                task: TaskIdentity::Derive,
                mode: None,
                profile: None,
                model: Default::default(),
                output_schema: None,
                call_id: id.into(),
                provenance: None,
            },
            true,
        )
        .await
        .unwrap()
    else {
        panic!("expected background receipt")
    };
    let admission = events.recv_async().await.unwrap();
    let AgentEvent::TaskAdmitted(card) = admission.event else {
        panic!("expected task admission")
    };
    assert_eq!(card.task_id, receipt.task_id);
    assert_eq!(card.invocation_id, receipt.invocation_id);
    assert_eq!(card.call_id, id);
    assert_eq!(card.task_id, format!("tsk_{id}"));
    tasks
        .settle_launches(&[Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id.into(),
                content: "admitted".into(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        }])
        .await
        .unwrap();
    card.task_id
}

pub(super) const MAILED: &str = "the nightly build failed";

pub(super) fn mentions(messages: &[Message], text: &str) -> usize {
    messages
        .iter()
        .flat_map(|message| &message.content)
        .filter(|block| matches!(block, ContentBlock::Text { text: said } if said.contains(text)))
        .count()
}

#[cfg(unix)]
pub(super) const PEER_REQUEST: &str = "peer-wake";

#[cfg(unix)]
pub(super) const PEER_DIRECTORY_MODE: u32 = 0o700;

/// A peer of the session's on `host`, working in `cwd`.
#[cfg(unix)]
pub(super) fn sender(host: &PeerHost, cwd: PathBuf) -> PeerSession {
    host.register(PeerDescriptor {
        session_id: SessionId::generate(),
        name: PEER_REQUEST.into(),
        cwd,
        mode: AgentMode::Build,
        permission_mode: PermissionMode::Ask,
        inbound: caudra_config::InboundPolicy::Auto,
        blocked: false,
        busy: false,
    })
    .unwrap()
}

/// One disabled server named after `cwd`, so nothing spawns.
pub(super) fn server_config(cwd: &Path) -> McpConfig {
    let server = RawServerConfig {
        enabled: false,
        timeout: DEFAULT_TIMEOUT_MS,
        transport: RawTransport::Stdio(RawStdioFields {
            command: Vec::new(),
            environment: HashMap::new(),
        }),
    };
    McpConfig {
        mcp: HashMap::from([(server_name(cwd), server)]),
        ..McpConfig::default()
    }
}

pub(super) fn server_name(cwd: &Path) -> String {
    cwd.file_name().unwrap().to_string_lossy().into_owned()
}

pub(super) const GOAL: &str = "the findings are summarized";

pub(super) const OTHER_GOAL: &str = "the findings are filed";

pub(super) const GOAL_REASON: &str = "the summary is in the transcript";

pub(super) const GOAL_LIMIT: u32 = 3;

pub(super) const FIRST_GOAL: u32 = 1;

pub(super) const GOAL_SET_LOGGED: &str =
    "a goal's start and end must reach the goal log without waiting for a save";

pub(super) fn text_answer() -> StreamResponse {
    StreamResponse {
        message: Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: ANSWER.into(),
            }],
            ..Default::default()
        },
        stop_reason: Some(StopReason::EndTurn),
        ..Default::default()
    }
}

pub(super) fn goal_met() -> StreamResponse {
    let mut response = text_answer();
    response.message.content = vec![ContentBlock::Text {
        text: serde_json::json!({"ok": true, "reason": GOAL_REASON, "impossible": false})
            .to_string(),
    }];
    response
}

pub(super) async fn turn_events(events: &NativeSubscription) -> Vec<AgentEvent> {
    run_turn(events).await.1
}

/// One turn's events, with the run id it ended under.
pub(super) async fn run_turn(events: &NativeSubscription) -> (u64, Vec<AgentEvent>) {
    let mut seen = Vec::new();
    loop {
        let envelope = events.recv_async().await.expect(EVENTS_CLOSED);
        match envelope.event {
            AgentEvent::Done { .. } if envelope.subagent.is_none() => {
                return (envelope.run_id, seen);
            }
            AgentEvent::Error { message } => panic!("turn failed: {message}"),
            event => seen.push(event),
        }
    }
}

pub(super) fn logged_goals(state_dir: &StateDir) -> Vec<(u32, String, Option<GoalEnd>)> {
    SessionDatabase::open(state_dir)
        .unwrap()
        .load_goals(session_id())
        .unwrap()
        .into_iter()
        .map(|goal| (goal.goal, goal.condition, goal.end))
        .collect()
}

pub(super) const STARTED_NAMES_ITS_RUN: &str =
    "a goal admitted as started must name the run its kickoff takes";

pub(super) fn kicks_off(request: &[Message], condition: &str) -> bool {
    let kickoff = agent::goal_kickoff_message(condition);
    request
        .iter()
        .any(|message| message.first_text_content() == Some(kickoff.as_str()))
        && user_texts(request).contains(&condition)
}

pub(super) fn finished(events: &[AgentEvent], condition: &str) -> bool {
    events.iter().any(|event| {
        matches!(event, AgentEvent::GoalFinished { result, .. } if &*result.condition == condition)
    })
}

pub(super) fn user_texts(messages: &[Message]) -> Vec<&str> {
    messages
        .iter()
        .filter(|message| matches!(message.role, Role::User))
        .filter_map(Message::first_text_content)
        .collect()
}

pub(super) fn submit_interrupt(handle: &InteractiveHandle, text: &str) -> QueueOutcome {
    queue_request(handle, |reply| QueueRequest::Submit {
        prompt: QueuePrompt::Prepared(Box::new(prompt(text))),
        admission: PromptAdmission::Interrupt,
        controller: None,
        plan_choice: None,
        reply,
    })
    .unwrap()
    .outcome
}

const PLAN_CHOICE_REFUSED: &str = "a plan choice was refused";

/// Sends `text` as a controller that chose to stop the work a prompt in plan would wait for,
/// and answers the prompt's queue id.
pub(super) fn submit_plan_stop(handle: &InteractiveHandle, text: &str) -> QueueItemId {
    submit_plan_choice(handle, text, PlanChoice::Stop)
}

/// Sends `text` as a controller that made `choice` for the work a prompt in plan would wait
/// for, and answers the prompt's queue id.
pub(super) fn submit_plan_choice(
    handle: &InteractiveHandle,
    text: &str,
    choice: PlanChoice,
) -> QueueItemId {
    let outcome = queue_request(handle, |reply| QueueRequest::Submit {
        prompt: QueuePrompt::Prepared(Box::new(prompt(text))),
        admission: PromptAdmission::Queue,
        controller: None,
        plan_choice: Some(choice),
        reply,
    })
    .unwrap()
    .outcome;
    match outcome {
        QueueOutcome::Started { id, .. } | QueueOutcome::Replaced { id, .. } => id,
        QueueOutcome::Queued(receipt) | QueueOutcome::Steered(receipt) => receipt.id,
        QueueOutcome::Refused(refusal) => panic!("{PLAN_CHOICE_REFUSED}: {refusal:?}"),
    }
}

pub(super) const ASIDE_QUESTION: &str = "which file holds the parser?";

/// Holds every request the provider receives from now on, unanswered.
pub(super) fn hold_requests(session: &WorkflowSession) -> flume::Sender<StreamResponse> {
    let (unanswered, held) = flume::unbounded();
    *session.provider.responses.lock().unwrap() = Some(held);
    session.started.drain();
    unanswered
}

pub(super) async fn fork_now(
    handle: &InteractiveHandle,
    at: Option<HistoryAnchor>,
) -> Result<ForkedSession, ControlError> {
    within(
        NO_CONTROL_REPLY,
        command(handle, |reply| SessionCommand::Fork {
            at,
            into: None,
            reply,
        }),
    )
    .await
}

pub(super) async fn run_ended(events: &NativeSubscription) -> DoneReason {
    loop {
        let envelope = events.recv_async().await.expect(EVENTS_CLOSED);
        match envelope.event {
            AgentEvent::Done { reason, .. } if envelope.subagent.is_none() => return reason,
            AgentEvent::Error { message } => panic!("turn failed: {message}"),
            _ => {}
        }
    }
}

/// Holds the session between admitting `prompt` as run `run_id` and
/// starting it, until the returned guard drops.
pub(super) async fn admitted<'a>(
    handle: &'a InteractiveHandle,
    text: &str,
    run_id: u64,
) -> AsyncMutexGuard<'a, ()> {
    let turn = handle.mode_route.turn.lock().await;
    handle.queue.prompt(prompt(text)).unwrap();
    while handle.cancels.current() != Some(run_id) {
        smol::future::yield_now().await;
    }
    turn
}

pub(super) async fn command<T: Send + 'static>(
    handle: &InteractiveHandle,
    command: impl FnOnce(ControlReply<T>) -> SessionCommand,
) -> Result<T, ControlError> {
    let (reply, response) = ControlReply::channel();
    let control: &dyn SessionControl = handle;
    control.request(command(reply).into()).unwrap();
    response.recv_async().await.unwrap()
}

pub(super) const PICKED_SPEC: &str = "anthropic/claude-picked";

pub(super) const MODE_MODEL_NOT_TAKEN: &str =
    "a mode switch must move to the model that mode was left on";

/// Lets the session create its plan, which a state dir others can read refuses.
#[cfg(unix)]
pub(super) fn plan_ready(session: &WorkflowSession) {
    std::fs::set_permissions(
        session.state_dir.persistent_path(),
        Permissions::from_mode(PRIVATE_DIRECTORY_MODE),
    )
    .unwrap();
}

#[cfg(unix)]
pub(super) async fn select_plan(handle: &InteractiveHandle) -> SessionModel {
    command(handle, |reply| SessionCommand::SetMode {
        mode: StoredMode::Plan,
        plan: None,
        model: ModeModel::Remembered,
        reply,
    })
    .await
    .unwrap()
    .model
}

pub(super) async fn next_selection(events: &NativeSubscription) -> SessionSelection {
    loop {
        if let AgentEvent::SessionState(change) =
            events.recv_async().await.expect(EVENTS_CLOSED).event
            && let SessionStateChange::Selection(selection) = *change
        {
            return selection;
        }
    }
}

/// The state changes `events` delivered, up to and including the title `last`.
pub(super) async fn state_changes(
    events: &NativeSubscription,
    last: &str,
) -> Vec<SessionStateChange> {
    let mut changes = Vec::new();
    loop {
        if let AgentEvent::SessionState(change) =
            events.recv_async().await.expect(EVENTS_CLOSED).event
        {
            let done = matches!(&*change, SessionStateChange::Title { title } if title == last);
            changes.push(*change);
            if done {
                return changes;
            }
        }
    }
}

/// Trusts the project script by the digest the catalog reports, as an SDK
/// client would, and starts it.
pub(super) async fn trust_and_start(workflow: &WorkflowHandle) -> RunSnapshot {
    let Ok(WorkflowResponse::Catalog(catalog)) = workflow.request(WorkflowRequest::List).await
    else {
        panic!("expected the catalog");
    };
    let digest = catalog
        .entries
        .iter()
        .find(|entry| entry.name == WORKFLOW_NAME)
        .expect("the project workflow is listed")
        .digest
        .clone();
    workflow
        .request(WorkflowRequest::Trust {
            name: WORKFLOW_NAME.into(),
            digest,
        })
        .await
        .unwrap();
    match workflow
        .request(WorkflowRequest::Start(caudra_workflow::LaunchRequest {
            name: WORKFLOW_NAME.into(),
            args: serde_json::json!({}),
            agent_budget: None,
        }))
        .await
    {
        Ok(WorkflowResponse::Started(run)) => *run,
        other => panic!("expected a started run, got {other:?}"),
    }
}

pub(super) async fn wait_for_run(events: &NativeSubscription, run_id: &str, status: RunStatus) {
    loop {
        let envelope = events.recv_async().await.expect(EVENTS_CLOSED);
        if let AgentEvent::Workflow(event) = &envelope.event
            && let WorkflowEvent::Snapshot(snapshot) = event.as_ref()
            && snapshot.run_id == run_id
        {
            if snapshot.status == status {
                return;
            }
            assert!(
                !snapshot.status.is_terminal(),
                "unexpected workflow outcome: {snapshot:?}"
            );
        }
    }
}

#[cfg(unix)]
pub(super) async fn tool_done(events: &NativeSubscription, call: &str) -> ToolDoneEvent {
    loop {
        let envelope = events.recv_async().await.expect(EVENTS_CLOSED);
        match envelope.event {
            AgentEvent::ToolDone(done) if done.id == call => return *done,
            AgentEvent::Error { message } => panic!("turn failed: {message}"),
            _ => {}
        }
    }
}

pub(super) async fn wait_for_turn(events: &NativeSubscription) {
    loop {
        let envelope = events.recv_async().await.expect(EVENTS_CLOSED);
        match &envelope.event {
            AgentEvent::Done { .. } if envelope.subagent.is_none() => return,
            AgentEvent::Error { message } => panic!("turn failed: {message}"),
            _ => {}
        }
    }
}

/// Waits until the loop rests after what it took up, nudging it to look again.
pub(super) async fn loop_rested(handle: &InteractiveHandle) {
    let idle = handle.idle_watch.arm();
    handle.mode_route.changed.notify(usize::MAX);
    idle.recv_async().await.unwrap();
}

pub(super) fn prompt(message: &str) -> AgentInput {
    AgentInput {
        paste_ranges: Vec::new(),
        message: message.into(),
        mode: AgentMode::Build,
        plan: None,
        images: Vec::new(),
        documents: Vec::new(),
        mentions: Vec::new(),
        commits: Vec::new(),
        preamble: Vec::new(),
        thinking: crate::ThinkingConfig::default(),
        fast: false,
        prompt: None,
        resume: false,
        message_id: None,
    }
}

pub(super) async fn transition(
    handle: &InteractiveHandle,
    transition: Transition,
) -> Result<TransitionReceipt, ControlError> {
    let (reply, response) = ControlReply::channel();
    handle
        .request(SessionCommand::Transition { transition, reply }.into())
        .unwrap();
    within(NO_CONTROL_REPLY, response.recv_async())
        .await
        .unwrap()
}

/// The run id the next main turn ends under.
pub(super) async fn turn_run_id(events: &NativeSubscription) -> u64 {
    loop {
        let envelope = events.recv_async().await.expect(EVENTS_CLOSED);
        match &envelope.event {
            AgentEvent::Done { .. } if envelope.subagent.is_none() => return envelope.run_id,
            AgentEvent::Error { message } => panic!("turn failed: {message}"),
            _ => {}
        }
    }
}

pub(super) fn last_request_texts(session: &WorkflowSession) -> Vec<String> {
    let requests = session.provider.requests.lock().unwrap();
    requests
        .last()
        .unwrap()
        .iter()
        .filter_map(Message::first_text_content)
        .map(str::to_owned)
        .collect()
}

const AUTOMATION_DESCRIPTION: &str = "Drives a headless session";

const AUTOMATIONS_DIR: &str = "automations";

pub(super) const COURIER: &str = "courier";

pub(super) const GREETER: &str = "greeter";

pub(super) const WATCHER: &str = "watcher";

pub(super) const GOALS: &str = "goals";

pub(super) const AUTOMATION_MESSAGE: &str = "check CI";

/// A tool no session offers, so a call to it fails and the run asks the model again.
const UNOFFERED_TOOL: &str = "unoffered_tool";

const UNOFFERED_CALL: &str = "unoffered-call";

pub(super) const ARMED_TRIGGER: &str = r#"{ kind: "armed" }"#;

pub(super) const IDLE_TRIGGER: &str = r#"{ kind: "idle" }"#;

pub(super) const GOAL_FINISHED_TRIGGER: &str = r#"{ kind: "goal_finished" }"#;

pub(super) const ARM_ALWAYS: &str = r#"arm: "always""#;

pub(super) const LOG_BODY: &str = r#"await log("seen");"#;

const LAUNCH_PROFILE: &str = "launcher";

const LAUNCH_PROFILE_BODY: &str = "Work the queue.";

const FALLBACK_PLAN: &str = "fallback-plan.md";

const AUTOMATION_START_MS: i64 = 1_790_000_000_000;

pub(super) const NO_AUTOMATIONS: &str = "the session must start its automation runtime";

pub(super) const NO_MCP: &str = "a cd must leave the session on the servers of where it moved to";

pub(super) const NO_CONTROLS: &str = "every save must keep the runtime's controls";

const NOT_A_TRACE: &str = "a firing request must answer with its trace";

const RUNTIME_CLOSED: &str = "the runtime must answer while the session runs";

pub(super) const IDLE_CARRIES_RUN: &str = "idle must carry who started the period and its last run";

pub(super) const REFUSAL_NOTICED: &str = "a refused claimed goal must reach the host as a notice";

/// A [`WorkflowSession`] with its workflow runtime, as an SDK session has one, that serves
/// automations from its own user scripts on a fake clock, and falls back to plan mode for a
/// run no prompt came before.
pub(super) struct AutomatedSession {
    pub(super) session: WorkflowSession,
    pub(super) config_dir: TempDir,
    pub(super) clock: Arc<FakeClock>,
}

impl AutomatedSession {
    pub(super) fn new() -> Self {
        Self {
            session: WorkflowSession::new(false),
            config_dir: TempDir::new().unwrap(),
            clock: FakeClock::new(AUTOMATION_START_MS),
        }
    }

    pub(super) fn script(&self, name: &str, triggers: &[&str], fields: &[&str], body: &str) {
        write_script(
            &self.config_dir.path().join(AUTOMATIONS_DIR),
            name,
            triggers,
            fields,
            body,
        );
    }

    /// A profile from the session's config directory whose frontmatter arms `armed`.
    pub(super) fn profile(&self, armed: &str) -> Arc<SystemPromptProfile> {
        let profiles = self.config_dir.path().join(PROFILE_DIR);
        std::fs::create_dir_all(&profiles).unwrap();
        std::fs::write(
            profiles.join(format!("{LAUNCH_PROFILE}.md")),
            format!("---\nautomations: [{armed}]\n---\n{LAUNCH_PROFILE_BODY}"),
        )
        .unwrap();
        PromptProfileCatalog::discover_with(Some(self.config_dir.path()), false)
            .get(LAUNCH_PROFILE)
            .unwrap()
    }

    pub(super) async fn spawn(&self, config: AutomationsConfig) -> InteractiveHandle {
        self.spawn_arming(config, Vec::new()).await
    }

    /// Starts the session with `armings` on the host's command line.
    pub(super) async fn spawn_arming(
        &self,
        config: AutomationsConfig,
        armings: Vec<ProfileArming>,
    ) -> InteractiveHandle {
        let fallback = AgentMode::Plan(self.session.project.join(FALLBACK_PLAN));
        let automations = AutomationParams {
            mode: Arc::new(move || fallback.clone()),
            fast: false,
            config,
            clock: Arc::clone(&self.clock) as Arc<dyn Clock>,
            http: None,
            user_config_dir: Some(self.config_dir.path().to_path_buf()),
            frontend: Frontend::Sdk,
            armings,
        };
        self.session
            .spawn_with(true, None, true, Some(automations), None)
            .await
    }
}

/// `<name>.ts` in `dir`, a user script, which needs no trust.
pub(super) fn write_script(dir: &Path, name: &str, triggers: &[&str], fields: &[&str], body: &str) {
    let fields: String = fields.iter().map(|field| format!(", {field}")).collect();
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join(format!("{name}.{AUTOMATION_EXTENSION}")),
        format!(
            "export const meta = {{ name: \"{name}\", description: \"{AUTOMATION_DESCRIPTION}\", triggers: [{}]{fields} }};\n{body}",
            triggers.join(", ")
        ),
    )
    .unwrap();
}

pub(super) fn message_body() -> String {
    format!(r#"await message("{AUTOMATION_MESSAGE}");"#)
}

pub(super) fn unoffered_call() -> StreamResponse {
    StreamResponse {
        message: Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                UNOFFERED_CALL,
                UNOFFERED_TOOL,
                serde_json::json!({}),
            )],
            ..Default::default()
        },
        stop_reason: Some(StopReason::ToolUse),
        ..Default::default()
    }
}

/// Ends the session as the SDK does at stdin EOF.
pub(super) async fn eof(handle: InteractiveHandle) {
    let InteractiveHandle {
        open,
        cancel_tx,
        task,
        ..
    } = handle;
    drop(open);
    let _ = cancel_tx.send(QueuePosition::now());
    task.await;
}

/// Returns once the runtime has handled everything signalled before.
pub(super) async fn barrier(handle: &AutomationHandle) {
    handle
        .request(AutomationRequest::List)
        .await
        .expect(RUNTIME_CLOSED);
}

/// Where a test reads automation events: a runtime's own feed, or the session's events.
pub(super) trait AutomationFeed {
    async fn next_automation(&self) -> AutomationEvent;
}

impl AutomationFeed for Receiver<AutomationEvent> {
    async fn next_automation(&self) -> AutomationEvent {
        self.recv_async().await.expect(EVENTS_CLOSED)
    }
}

impl AutomationFeed for NativeSubscription {
    async fn next_automation(&self) -> AutomationEvent {
        loop {
            if let AgentEvent::Automation(event) =
                self.recv_async().await.expect(EVENTS_CLOSED).event
            {
                return *event;
            }
        }
    }
}

/// The next firing of `name` that ended as `status`.
pub(super) async fn firing(
    events: &impl AutomationFeed,
    name: &str,
    status: FiringStatus,
) -> FiringSummary {
    loop {
        if let AutomationEvent::Firing { firing, .. } = events.next_automation().await
            && firing.automation == name
            && firing.status == status
        {
            return *firing;
        }
    }
}

/// The next notice handed to the host: the automation it names, the firing it came from,
/// and its text.
pub(super) async fn notice(events: &impl AutomationFeed) -> (String, Option<String>, String) {
    loop {
        if let AutomationEvent::Notice {
            automation,
            fire_id,
            text,
        } = events.next_automation().await
        {
            return (automation, fire_id, text);
        }
    }
}

pub(super) async fn fired_on(handle: &AutomationHandle, fire_id: &str) -> EventDetail {
    let trace = AutomationRequest::Firing {
        fire_id: fire_id.to_owned(),
    };
    match handle.request(trace).await {
        Ok(AutomationResponse::Firing(detail)) => {
            serde_json::from_value::<FiredEvent>(detail.event)
                .unwrap()
                .detail
        }
        other => panic!("{NOT_A_TRACE}: {other:?}"),
    }
}

/// `store`'s runtimes as the SDK serves them, its automations, the events they announce, and
/// the store that keeps their controls.
pub(super) async fn served(
    fixture: &AutomationFixture,
    store: SessionStore,
) -> (
    SessionRuntimes,
    Arc<SdkAutomations>,
    Receiver<AutomationEvent>,
    Arc<Mutex<Option<SessionStore>>>,
) {
    served_beside(fixture, store, None).await
}

/// As [`served`], in a session with `autopilot`.
pub(super) async fn served_beside(
    fixture: &AutomationFixture,
    store: SessionStore,
    autopilot: Option<AutopilotHandle>,
) -> (
    SessionRuntimes,
    Arc<SdkAutomations>,
    Receiver<AutomationEvent>,
    Arc<Mutex<Option<SessionStore>>>,
) {
    let session_id = store.session.id;
    let store = Arc::new(Mutex::new(Some(store)));
    let work = SessionRuntimes::new(
        session_id,
        PlanEntry::Drain,
        SaveResponder::Await(session_save(&store, flume::unbounded().0.into())),
    );
    let events = work.subscribe();
    let pending = PendingAutomations {
        deps: AutomationDeps {
            frontend: Frontend::Sdk,
            ..fixture.deps(session_id, &[])
        },
        mode: Arc::new(|| AgentMode::Build),
        fast: false,
    };
    let automations = pending
        .start(&work, store.lock().await.as_mut().unwrap(), autopilot)
        .await
        .expect(NO_AUTOMATIONS);
    (work, Arc::new(automations), events, store)
}

pub(super) fn answered(cost: f64) -> AgentEvent {
    AgentEvent::TurnComplete(Box::new(TurnCompleteEvent {
        message: text_answer().message,
        usage: TokenUsage::default(),
        model: MODEL_SPEC.into(),
        provider: String::new(),
        purpose: LedgerPurpose::Chat,
        interrupted: false,
        cost: Some(cost),
        billing: Billing::Api,
        account: None,
        context_size: None,
        context_window: 0,
    }))
}

pub(super) fn ended() -> AgentEvent {
    AgentEvent::Done {
        usage: TokenUsage::default(),
        num_turns: 1,
        reason: DoneReason::EndTurn,
    }
}

pub(super) fn arm(name: &str) -> AutomationRequest {
    AutomationRequest::Arm {
        name: name.to_owned(),
        args: None,
        origin: ArmOrigin::Manual,
    }
}

/// Runs a prompt under a goal while a background child defers its check, and lets the run's
/// end reach the automations through a pick that runs nothing but hands out an id, which a
/// boundary opened later moves past. Returns the child, which keeps the check deferred.
pub(super) async fn defer_goal_check_past_an_empty_pick(
    session: &AutomatedSession,
    handle: &InteractiveHandle,
    responses: &flume::Sender<StreamResponse>,
    child: &str,
) -> (flume::Sender<StreamResponse>, Receiver<()>, String) {
    defer_goal_check_past_an_empty_pick_after(session, handle, responses, child, async {}).await
}

/// [`defer_goal_check_past_an_empty_pick`], doing `while_running` once the run started.
pub(super) async fn defer_goal_check_past_an_empty_pick_after(
    session: &AutomatedSession,
    handle: &InteractiveHandle,
    responses: &flume::Sender<StreamResponse>,
    child: &str,
    while_running: impl Future<Output = ()>,
) -> (flume::Sender<StreamResponse>, Receiver<()>, String) {
    const NEWS_NEVER_PICKED: &str =
        "the run's end never reached the automations through a pick that runs nothing";
    let tasks = handle.background.as_ref().expect(NO_RUNTIME);
    handle.goal.set(GOAL).unwrap();
    handle.queue.prompt(prompt(PROMPT)).unwrap();
    session.session.started.recv_async().await.unwrap();
    while_running.await;
    let child = background_child(tasks, child).await;
    let (held, release) = handle.pick_hold.arm();
    responses.send(text_answer()).unwrap();
    wait_for_turn(&handle.event_rx).await;
    within(NEWS_NEVER_PICKED, held.recv_async()).await.unwrap();
    let finished = handle.queue.sender().run_finished();
    finished.drain();
    release.send(()).unwrap();
    within(NEWS_NEVER_PICKED, finished.recv_async())
        .await
        .unwrap();
    handle.run_rx.drain();
    child
}

const AUTOPILOT_CONTINUATIONS: u32 = 10;

pub(super) const PLAN_FILE: &str = "plan.md";

pub(super) const PLAN_TEXT: &str = "# Plan: retry uploads\nWrap the upload in a retry loop.";

pub(super) const PLAN_WRITE_CALL: &str = "plan-write";

#[cfg(unix)]
pub(super) const PRIVATE_DIRECTORY_MODE: u32 = 0o700;

pub(super) const CHILD_TASK: &str = "autopilot-child";

pub(super) const NO_AUTOPILOT: &str = "the session must attach the autopilot its host asked for";

pub(super) const PLAN_ANNOUNCED: &str =
    "each new plan the main agent writes must be announced once and kept for an attach";

pub(super) const FIRST_ENGAGEMENT: u32 = 1;

pub(super) const ENGAGEMENT_LOGGED: &str =
    "an engagement's start and end must reach the session's engagement log";

pub(super) fn autopilot_params() -> AutopilotParams {
    AutopilotParams {
        limits: AutopilotConfig {
            max_continuations: Some(AUTOPILOT_CONTINUATIONS),
            ..AutopilotConfig::default()
        },
        mode: Arc::new(|| AgentMode::Build) as ModeResolver,
        fast: false,
    }
}

pub(super) fn child() -> SubagentInfo {
    SubagentInfo {
        parent_tool_use_id: CHILD_TASK.into(),
        task_id: CHILD_TASK.into(),
        name: CHILD_TASK.into(),
        prompt: None,
        model: None,
        thinking: None,
        fast: false,
        steer_tx: None,
        control: None,
    }
}

pub(super) fn tab_session(tab: TabRuntime) -> WorkflowSession {
    WorkflowSession {
        tab,
        ..WorkflowSession::new(false)
    }
}

/// Envelopes the session sent, once it ended by itself or was closed.
pub(super) async fn ended_events(handle: InteractiveHandle) -> Vec<Envelope> {
    let InteractiveHandle {
        open,
        task,
        event_rx,
        ..
    } = handle;
    drop(open);
    task.await;
    iter::from_fn(|| event_rx.try_recv().ok()).collect()
}

pub(super) fn assistant(text: &str) -> Message {
    Message {
        role: Role::Assistant,
        content: vec![ContentBlock::Text { text: text.into() }],
        ..Default::default()
    }
}

pub(super) const PICKED_MODEL_SPEC: &str = "anthropic/claude-picked";

pub(super) const LATER_PICKED_MODEL_SPEC: &str = "anthropic/claude-picked-later";

pub(super) const PICK_NOT_STORED: &str =
    "a tab's model and reasoning pick is stored by the runtime writing it, run or not";

pub(super) fn picked_selection(spec: &str) -> SessionModel {
    SessionModel {
        model: Model::from_spec(spec).unwrap(),
        thinking: ThinkingConfig::Adaptive,
        fast: true,
    }
}

pub(super) async fn commit_pick(handle: &InteractiveHandle) -> Result<(), ControlError> {
    command(handle, |reply| SessionCommand::CommitSelection {
        selection: Box::new(picked_selection(PICKED_MODEL_SPEC)),
        reply,
    })
    .await
}

/// A stored model spec, thinking and speed.
pub(super) type StoredPick = (String, Option<StoredThinking>, bool);

/// The model, thinking and speed a session reopens on, as stored.
pub(super) fn stored_selection(session: &WorkflowSession) -> Option<StoredPick> {
    StoredSession::load(session_id(), &session.state_dir)
        .ok()
        .map(|stored| (stored.model, stored.meta.thinking, stored.meta.fast))
}

/// The model, thinking and speed `selection` stores.
pub(super) fn stored_as(selection: SessionModel) -> Option<StoredPick> {
    Some((
        selection.model.spec(),
        Some(selection.thinking.into()),
        selection.fast,
    ))
}

/// The model, thinking, speed and mode a session reopens on, as stored.
pub(super) fn stored_reopening(
    session: &WorkflowSession,
) -> (Option<StoredPick>, Option<StoredMode>) {
    StoredSession::load(session_id(), &session.state_dir)
        .ok()
        .map_or((None, None), |stored| {
            (
                Some((stored.model, stored.meta.thinking, stored.meta.fast)),
                stored.meta.mode,
            )
        })
}

const PICKED_LEVEL: &str = "off";

#[derive(Debug)]
pub(super) enum ControllerPick {
    Model,
    Thinking,
    Fast,
    #[cfg(unix)]
    Mode,
}

pub(super) async fn controller_pick(
    handle: &InteractiveHandle,
    pick: &ControllerPick,
) -> Result<(), ControlError> {
    match pick {
        ControllerPick::Model => command(handle, |reply| SessionCommand::SetModel {
            spec: LATER_PICKED_MODEL_SPEC.into(),
            reply,
        })
        .await
        .map(drop),
        ControllerPick::Thinking => command(handle, |reply| SessionCommand::SetThinking {
            thinking: PICKED_LEVEL.into(),
            reply,
        })
        .await
        .map(drop),
        ControllerPick::Fast => {
            command(handle, |reply| SessionCommand::SetFast {
                fast: false,
                reply,
            })
            .await
        }
        #[cfg(unix)]
        ControllerPick::Mode => command(handle, |reply| SessionCommand::SetMode {
            mode: StoredMode::Plan,
            plan: None,
            model: ModeModel::Remembered,
            reply,
        })
        .await
        .map(drop),
    }
}

pub(super) const STOP_LATCH_IGNORED: &str =
    "after the session's work failed to stop, runs fail as session_stop until a stop goes through";

pub(super) const RETRY_UNREPORTED: &str =
    "each failed delivery save reports its attempt, and tells the user at the notice attempt";

pub(super) const STOP_FAILURE_UNREPORTED: &str =
    "a stop that fails reports why, and one that goes through reports nothing";

pub(super) const SELECTED_MODEL_ID: &str = "claude-selected";

/// A prompt its client queued already shown, as the TUI queues one.
pub(super) fn displayed(input: AgentInput, run_id: u64) -> QueueItem {
    QueueItem::Message {
        text: input.message.clone(),
        prepared: true,
        image_count: 0,
        input: Box::new(input),
        run_id,
        admission: PromptAdmission::Queue,
        displayed: true,
        controller: None,
    }
}

pub(super) fn picked(slot: &ArcSwap<ModelSlot>) -> Arc<ModelSlot> {
    let current = slot.load_full();
    let mut model = current.model.clone();
    model.id = SELECTED_MODEL_ID.into();
    Arc::new(ModelSlot {
        model,
        provider: Arc::clone(&current.provider),
        home: None,
    })
}

pub(super) const SWAP_TAKEN: &str =
    "a client's swap is taken up before the runs behind its boundary, as the tab's loop took it";

pub(super) const SWAPPED_ROOT: &str = "other";

pub(super) const NESTED: &str = "nested";

/// Hands `swap` over as a client that starts no runtimes for it, and waits for its boundary.
pub(super) async fn hand_over(handle: &InteractiveHandle, swap: Swap) {
    let watcher = handle.events.subscribe();
    handle
        .shares()
        .swaps
        .send(BoundarySwap {
            boundary: handle.cancels.open_boundary(),
            swap,
            changes: None,
            runtimes: None,
        })
        .unwrap();
    within(SWAP_TAKEN, async {
        while !matches!(
            watcher.recv_event_async().await.unwrap(),
            SessionEvent::Boundary(_)
        ) {}
    })
    .await;
}

pub(super) const PROFILE_TAKEN: &str =
    "a profile switch answers once its boundary is open, and the loop takes it up next";

/// Switches the session's profile as a client asks it, and waits for the loop to take up the
/// boundary the switch opened.
pub(super) async fn profile_taken_up(handle: &InteractiveHandle, name: &str) {
    let watcher = handle.events.subscribe();
    transition(
        handle,
        Transition::Profile {
            name: name.into(),
            profile: None,
        },
    )
    .await
    .unwrap();
    within(PROFILE_TAKEN, async {
        while !matches!(
            watcher.recv_event_async().await.unwrap(),
            SessionEvent::Boundary(_)
        ) {}
    })
    .await;
}

pub(super) const GROUP_WORK_TAKEN: &str = "a session in a consumer group must take its work";

pub(super) const CANCEL_PAUSES: &str =
    "cancelling the run working on an item must pause it at once";

pub(super) const PAUSING: &str = "pausing";

/// A session that registers its own peer with `source`'s host and joins its group.
#[cfg(unix)]
pub(super) fn group_member(source: &crate::peers::WorkSource, hang: bool) -> WorkflowSession {
    WorkflowSession {
        peer_host: Some(Arc::clone(&source.host)),
        messaging: MessagingConfig {
            inbound: caudra_config::InboundPolicy::Accept,
            ..MessagingConfig::default()
        },
        seed_store: Some(|store| {
            store.session.meta.peer_controls = Some(StoredPeerControls {
                groups: vec![crate::peers::TEST_GROUP.into()],
                ..StoredPeerControls::default()
            });
        }),
        ..WorkflowSession::new(hang)
    }
}

/// Resolves once `peer`'s descriptor says what `told` asks.
pub(super) async fn told(peer: &PeerSession, told: impl Fn(&PeerDescriptor) -> bool) {
    loop {
        let changed = peer.notified();
        if told(&peer.descriptor()) {
            return;
        }
        changed.await;
    }
}
