use super::automation_runtime::LinkedAutomations;
use super::remote_tasks::Following;
use super::{AUTH_REQUEST, pending_answer};
use std::cell::RefCell;
use std::fs::{self, Permissions};
use std::io;
use std::iter;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use caudra_agent::background::{BackgroundTasks, ShellJobMetadata};
use caudra_agent::context::{ContextKey, ContextSnapshot};
use caudra_agent::headless::PickHold;
use caudra_agent::native::{QueueAsk, RemoteTasks, WireTaskSections};
use caudra_agent::prompt::profile::BUILTIN_PROFILE_NAME;
use caudra_agent::restart::NUDGE_OPEN;
use caudra_agent::session::control::{
    AgentCommand, AutomationControl, AutomationFuture, AutopilotRequest, ContinuationOutcome,
    ControlCapabilities, ControlError, ControlReply, GoalAdmission, GoalRequest, ModeModel,
    QueueControl, QueueLane, QueueOutcome, QueuePrompt, QueueRefusal, QueueRequest, RunControl,
    SessionCommand, SessionControl, SessionRequest, TaskControl, TaskFuture, TaskGuideReceipt,
    TaskGuideState, TaskOperation, TaskTarget, Transition, TransitionReceipt, WorkflowControl,
    WorkflowFuture,
};
use caudra_agent::session::query::{QueryAnswer, Revisioned, SessionQuery};
use caudra_agent::session::transition::Swap;
use caudra_agent::session::{BacklogLimits, NativeSubscription, SessionEvent, SessionStateChange};
use caudra_agent::tools::native::plan::PlanTarget;
use caudra_agent::tools::native::task::configure_background;
use caudra_agent::types::{
    Answerer, AutopilotEvent, BACKGROUND_EVENT_RUN_ID, HOST_EVENT_RUN_ID, QUESTION_DISMISSED_REPLY,
};
use caudra_agent::workflow::WorkflowHandle;
use caudra_agent::{
    AgentConfig, AgentEvent, AgentInput, DoneReason, Envelope, GoalHandle, PromptAdmission,
    QueueDelivery, QueueItemId, SessionMailbox, SubagentHistoryStore, SubagentInfo, TaskCard,
    TaskProvenance,
};
use caudra_agent::{BatchToolStatus, SubagentActivity, ToolDoneEvent, ToolOutput};
use caudra_automation::event::StartedBy;
use caudra_automation::request::{AutomationRequest, SessionSignal};
use caudra_automation::snapshot::PauseSource;
use caudra_config::{AutopilotConfig, Feature, FeatureFlags, ResumeInterrupted};
use caudra_lua::EventHandle;
use caudra_providers::provider::{BoxFuture, Provider};
use caudra_providers::{
    AgentError, AutopilotMessageKind, CacheKey, ContentBlock, HistoryItem, Message, Model,
    ModelInfo, ProviderEvent, RequestOptions, Role, StandingReminderKind, StopReason,
    StreamResponse, ThinkingConfig, ThinkingSupport, TokenUsage, project_messages,
};
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{
    PermissionMode, StoredActiveGoal, StoredGoalVerdict, StoredGoalWait, StoredMode, StoredOpenRun,
    StoredQueuedPrompt, StoredTokenUsage,
};
use caudra_storage::usage_ledger::LedgerPurpose;
use caudra_storage::{StateDir, StorageError, now_epoch};
use caudra_workflow::{LaunchRequest, RunStatus, WorkflowEvent, WorkflowRequest, WorkflowResponse};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;

use super::{
    App, GOAL_CONDITION, GOAL_KICKS_OFF_ONCE, GOAL_NOT_QUEUED, ImageMediaType, ImageSource, Msg,
    PendingProvider, SHELL_TOOL_NAME, SessionWriter, Status, kickoff_notices, subagent_info,
    test_app, tool_start,
};
use crate::AppSession;
use crate::agent::ModelSlot;
use crate::agent::shared_queue::QueueItem;
use crate::agent::{AgentHandles, QueuedMessage, reserve_background_transition};
use crate::app::SubmitOutcome;
use crate::app::autopilot::{ENDED_ROW, ENGAGED_ROW};
use crate::app::mode::PlanState;
use crate::app::queue::GOAL_SET;
use crate::app::queue::{MODE_DECISION_PENDING, SubmissionEffect};
use crate::app::restart::INTERRUPTED_NOTICE;
use crate::app::tasks::TaskActivity;
use crate::chat::Chat;
use crate::components::goal_panel::{PanelAction, PanelCommand};
use crate::components::mode_submission::{ModeSubmissionAction, ModeSubmissionChoice};
use crate::components::queue_actions::QueueActionKind;
use crate::components::status_bar::StatusBarHitTarget;
use crate::components::{Action, DisplayRole, key, test_model};
use crate::repaint::{
    Dirty,
    expect::{OWED, QUIET},
};
use crate::test_host::{
    Tab, app_session, attaching, lease, opener_hosted, runtime_answers, runtime_btw_prompt,
    runtime_cancels, runtime_queue,
};

const NO_HISTORY_HERE: &str = "a test reaches the subagent history of whoever runs its session";
const BACKGROUND_UNCLAIMED: &str = "the background tasks left the session no result to deliver";
const PARENT: &str = "Implement the change and launch the independent audit.";
const CHILD: &str = "Audit the implementation independently.";
const TASK: &str = "background-audit";
const SUCCEEDED: &str = "succeeded";
const REPORT_CALL: &str = "audit-report";
const REPORT: &str = "The audit found a missing input validation check.";
const SHELL_CALL: &str = "owned-shell";
const SHELL_COMMAND: &str = "printf shell-output";
const SHELL_PROGRESS: &str = "shell-owner-progress";
const STALE_SHELL_PROGRESS: &str = "stale-shell-progress";
const SHELL_TIMEOUT_MS: u64 = 120_000;
const FINAL: &str = "Implementation is ready; the audit is still running.";
const SUMMARY: &str = "The audit was delegated and was last observed running.";
const EMPTY_BACKGROUND: &str = "No active background work";
const ENVIRONMENT_RESTATED: &str =
    "the summary took the only environment block, so compaction must restate it";
const SNAPSHOT_STAYS_LAST: &str =
    "restated reminders land before the background snapshot, which stays last";
const COMPACT_COMMAND: &str = "/compact";
const REVIEW_WORKFLOW: &str = "review-changes";
const WORKFLOW_BUDGET: u32 = 1;
const TIMEOUT: Duration = Duration::from_secs(30);
const COPIED_WITHIN: Duration = Duration::from_secs(5);
const STOP_UNSETTLED: &str = "a tab sees its session's stopped tasks settle";
const FIRST_RUN_UNFOLLOWED: &str = "a joined tab follows the first run it prompts to its end";
const FAILED: &str = "failed";
const RETRY_TASK: &str = "Retry the audit using its existing context.";
const NEXT_TASK_DRAFT: &str = "Keep this newer guidance.";
const ADMISSION_FAILED: &str = "The continued task could not start.";
const HELD_CALL: &str = "held-continuation";
const ONE_CONTINUATION: &str = "the test admits one continuation";
const NOT_CONTINUED: &str = "guidance to a failed task continues it";
const UNFOLLOWED: &str =
    "a remote tab must follow the continuation its host started with the tab's guidance";
const DRAFT_KEPT: &str = "a continued run the tab lists late still drops the draft that started it";
const RESUME_MAX_AGE_HOURS: u64 = 24;
const RESUMED_HEADING: &str = "# Resumed after interruption: main turn";
const RESUMED_ONCE: &str =
    "a reopened tab resumes its cut-off turn in one run that reads one reminder naming it";
const ONE_REMINDER: &str = "the run after a reopening reads the main chat's reminder once";
const HELD_LEAVES_RESUME: &str = "held prompts must not hold back the resume";

struct Request {
    messages: Vec<Message>,
    options: RequestOptions,
    events: flume::Sender<ProviderEvent>,
    reply: flume::Sender<Result<StreamResponse, AgentError>>,
}

struct ControlledProvider(flume::Sender<Request>);

impl Provider for ControlledProvider {
    fn stream_message<'a>(
        &'a self,
        _: &'a Model,
        messages: &'a [Message],
        _: &'a str,
        _: &'a Value,
        events: &'a flume::Sender<ProviderEvent>,
        options: RequestOptions,
        _: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async move {
            let (reply, result) = flume::bounded(1);
            let (event_tx, event_rx) = flume::unbounded();
            self.0
                .send_async(Request {
                    messages: messages.to_vec(),
                    options,
                    events: event_tx,
                    reply,
                })
                .await
                .map_err(|_| AgentError::Channel)?;
            loop {
                let response = futures_lite::future::or(
                    async {
                        result
                            .recv_async()
                            .await
                            .map(Some)
                            .map_err(|_| AgentError::Channel)
                    },
                    async {
                        let Ok(event) = event_rx.recv_async().await else {
                            return result
                                .recv_async()
                                .await
                                .map(Some)
                                .map_err(|_| AgentError::Channel);
                        };
                        events
                            .send_async(event)
                            .await
                            .map_err(|_| AgentError::Channel)?;
                        Ok(None)
                    },
                )
                .await?;
                if let Some(response) = response {
                    return response;
                }
            }
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

fn response(content: ContentBlock, stop: StopReason) -> Result<StreamResponse, AgentError> {
    Ok(StreamResponse {
        message: Message {
            role: Role::Assistant,
            content: vec![content],
            ..Default::default()
        },
        stop_reason: Some(stop),
        ..Default::default()
    })
}

fn final_response() -> Result<StreamResponse, AgentError> {
    response(
        ContentBlock::Text { text: FINAL.into() },
        StopReason::EndTurn,
    )
}

fn live_config() -> AgentConfig {
    AgentConfig {
        generate_titles: false,
        summarize_memory: false,
        compaction_requirements: false,
        features: FeatureFlags::NONE.with(Feature::Workflows),
        ..Default::default()
    }
}

/// An app on a live agent runtime whose provider is the test, answering
/// each request it receives, and the tab that opened it.
fn live_app(
    show_reminders: bool,
) -> (
    Box<App>,
    AgentHandles,
    Option<SubagentHistoryStore>,
    flume::Receiver<Request>,
    Tab,
) {
    live_app_with(show_reminders, |_| {}, |_| {})
}

/// [`live_app`] on a tab `tab` sets up, with `prepare` run on the app before its tab opens.
fn live_app_with(
    show_reminders: bool,
    tab: impl FnOnce(&mut Tab),
    prepare: impl FnOnce(&mut App),
) -> (
    Box<App>,
    AgentHandles,
    Option<SubagentHistoryStore>,
    flume::Receiver<Request>,
    Tab,
) {
    live_app_configured(show_reminders, live_config(), tab, prepare)
}

/// [`live_app_with`] on a session that runs with `config`.
fn live_app_configured(
    show_reminders: bool,
    config: AgentConfig,
    tab: impl FnOnce(&mut Tab),
    prepare: impl FnOnce(&mut App),
) -> (
    Box<App>,
    AgentHandles,
    Option<SubagentHistoryStore>,
    flume::Receiver<Request>,
    Tab,
) {
    crate::components::register_native_tools();
    let mut app = Box::new(test_app());
    app.ui_config.show_reminders = show_reminders;
    app.chats[0] = Chat::new(
        app.chats[0].name.clone(),
        Path::new(&app.state.session.cwd),
        app.ui_config.clone(),
        EventHandle::disconnected_for_test(),
    );
    app.state.mode = super::Mode::Build;
    app.state.applied_mode = super::Mode::Build;
    app.permissions.set_session_mode(Some(PermissionMode::Yolo));
    app.storage_writer
        .save_sync(Arc::clone(&app.state.session))
        .unwrap();
    prepare(&mut app);
    // A runtime that writes the session writes it from its attach on, behind the app.
    app.storage_writer.flushed().recv().unwrap().unwrap();
    let (requests, received) = flume::unbounded();
    let mut live_tab = Tab::new(&app.storage, &app, Arc::new(ControlledProvider(requests)));
    live_tab.without_background = false;
    tab(&mut live_tab);
    let handles = live_tab.open_app(&app, config);
    handles.attach_app(&mut app);
    let history = live_tab.runtime_history(&app);
    (app, handles, history, received, live_tab)
}

struct Fixture {
    app: Box<App>,
    handles: AgentHandles,
    history: Option<SubagentHistoryStore>,
    requests: flume::Receiver<Request>,
    child: Request,
    tab: Tab,
}

impl Fixture {
    async fn after_final() -> Self {
        Self::after_final_with_reminders(true).await
    }

    async fn after_final_with_reminders(show_reminders: bool) -> Self {
        Self::after_final_with_options(show_reminders, false).await
    }

    async fn after_final_with_options(show_reminders: bool, rearm: bool) -> Self {
        let (app, handles, history, received, tab) = live_app_with(show_reminders, |_| {}, |_| {});
        if rearm {
            let background = tab.runtime_tasks(&handles).unwrap();
            background.stop().await.unwrap();
            background.rearm();
            assert!(
                copy_holds(app.runtime_in_process, || !app.has_session_work()).await,
                "{STOP_UNSETTLED}"
            );
        }
        Self::launched(app, handles, history, received, tab).await
    }

    /// `app`'s parent turn launched the background child and ended, the child still running.
    async fn launched(
        app: Box<App>,
        handles: AgentHandles,
        history: Option<SubagentHistoryStore>,
        received: flume::Receiver<Request>,
        tab: Tab,
    ) -> Self {
        Self::launched_with(app, handles, history, received, tab, || {}).await
    }

    /// [`Self::launched`], running `before_final` just before the parent's final answer.
    async fn launched_with(
        mut app: Box<App>,
        handles: AgentHandles,
        history: Option<SubagentHistoryStore>,
        received: flume::Receiver<Request>,
        tab: Tab,
        before_final: impl FnOnce(),
    ) -> Self {
        let mut before_final = Some(before_final);
        let SubmitOutcome::Started(actions) = app.submit_prompt(QueuedMessage {
            text: PARENT.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        }) else {
            panic!("parent prompt was not admitted");
        };
        enqueue(&app, &handles, actions);
        received
            .recv_async()
            .await
            .unwrap()
            .reply
            .send(response(
                ContentBlock::ToolUse {
                    id: TASK.into(),
                    name: "task".into(),
                    input: json!({"description": TASK, "prompt": CHILD, "background": true}),
                    thought_signature: None,
                },
                StopReason::ToolUse,
            ))
            .unwrap();
        let mut child = None;
        for _ in 0..2 {
            let request = received.recv_async().await.unwrap();
            for message in &request.messages {
                for block in &message.content {
                    if let ContentBlock::ToolResult {
                        is_error: true,
                        content,
                        ..
                    } = block
                    {
                        panic!("task admission failed: {content}");
                    }
                }
            }
            if request.messages.iter().any(|message| {
                message
                    .first_text_content()
                    .is_some_and(|text| text.starts_with(CHILD))
            }) {
                child = Some(request);
            } else {
                before_final.take().into_iter().for_each(|hook| hook());
                request.reply.send(final_response()).unwrap();
            }
        }
        let mut fixture = Self {
            app,
            handles,
            history,
            requests: received,
            child: child.expect("child request"),
            tab,
        };
        fixture.drain_parent().await;
        assert_eq!(fixture.app.status, Status::Idle);
        assert_eq!(fixture.runtime_tasks().active_count(), 1);
        fixture
    }

    /// The background tasks of whoever runs the fixture's session.
    fn runtime_tasks(&self) -> BackgroundTasks {
        self.tab.runtime_tasks(&self.handles).unwrap()
    }

    async fn compact(&mut self) -> Request {
        assert_eq!(self.app.status, Status::Idle);
        let actions = self.app.execute_command(super::cmd(COMPACT_COMMAND), 0);
        assert!(matches!(actions.as_slice(), [Action::Compact]));
        let id = self
            .handles
            .queue
            .sender()
            .push(QueueItem::compact(self.app.run_id));
        self.app.queue.ask_host(QueueAsk::Compact(id));
        self.requests.recv_async().await.unwrap()
    }

    async fn fail_child(&mut self) -> TaskCard {
        let background = self.runtime_tasks();
        let task = background
            .list()
            .into_iter()
            .find(|task| task.call_id == TASK)
            .unwrap();
        self.app.focus_task(&task.task_id).unwrap();
        self.app.sync_subagent_input_target();
        self.child.reply.send(Err(AgentError::Channel)).unwrap();
        loop {
            let changed = background.listen();
            if background.resident_status(&task.task_id).unwrap().state == FAILED {
                break;
            }
            changed.await;
        }
        while let Ok(envelope) = self.handles.agent_rx.try_recv() {
            self.app.update(Msg::Agent(Box::new(envelope)));
        }
        copy_holds(self.app.runtime_in_process, || {
            self.app
                .task_continuation_target(&task.task_id)
                .is_some_and(|shown| shown.state == FAILED)
        })
        .await;
        let _ = self.app.reconcile_tasks();
        assert!(!self.app.task_guidance_holds(&task.task_id));
        background.resident_status(&task.task_id).unwrap()
    }

    /// Reads the session's events until the tab took one of the run `call_id`.
    async fn read_run(&mut self, call_id: &str) {
        loop {
            let envelope = self.handles.agent_rx.recv_async().await.unwrap();
            let run = envelope
                .subagent
                .as_ref()
                .is_some_and(|info| info.parent_tool_use_id == call_id);
            self.app.update(Msg::Agent(Box::new(envelope)));
            if run {
                return;
            }
        }
    }

    async fn drain_parent(&mut self) {
        loop {
            let envelope = self.handles.agent_rx.recv_async().await.unwrap();
            if envelope.run_id == self.app.run_id
                && matches!(envelope.event, AgentEvent::QueueDrained)
            {
                break;
            }
            self.app.update(Msg::Agent(Box::new(envelope)));
        }
    }

    /// Ends the run `request` belongs to with a final answer, and reads its events until the
    /// session let the run go, which it does once it settled what the run delivered.
    async fn respond(&mut self, request: Request) {
        let finished = runtime_queue(&self.handles).sender().run_finished().clone();
        // Every run before this one has finished, so a finish waiting now is never this one's.
        let _ = finished.try_recv();
        request.reply.send(final_response()).unwrap();
        loop {
            let envelope = self.handles.agent_rx.recv_async().await.unwrap();
            let done = envelope.subagent.is_none()
                && envelope.task.is_none()
                && envelope.run_id == self.app.run_id
                && matches!(envelope.event, AgentEvent::Done { .. });
            self.app.update(Msg::Agent(Box::new(envelope)));
            if done {
                break;
            }
        }
        finished.recv_async().await.unwrap();
    }

    fn envelope(&self, event: AgentEvent) -> Envelope {
        let task = self
            .runtime_tasks()
            .list()
            .into_iter()
            .find(|task| task.call_id == TASK)
            .unwrap();
        Envelope {
            event,
            subagent: Some(SubagentInfo {
                task_id: task.task_id.clone(),
                ..subagent_info(TASK, TASK)
            }),
            run_id: BACKGROUND_EVENT_RUN_ID,
            workflow: None,
            task: Some(Arc::new(TaskProvenance {
                session_id: self.app.state.session.id,
                task_id: task.task_id,
                invocation_id: task.invocation_id,
            })),
        }
    }

    async fn close(self) {
        self.runtime_tasks().shutdown().await.unwrap();
        self.handles.cancel();
    }
}

fn enqueue<T: Into<Action>>(app: &App, handles: &AgentHandles, actions: Vec<T>) {
    for action in actions {
        let Action::SendMessage(input) = action.into() else {
            panic!("expected parent run");
        };
        let asked = app.queue.remote.as_ref().map(|_| input.clone());
        let id = handles
            .queue
            .push(QueueItem::Message {
                text: input.message.clone(),
                image_count: input.images.len(),
                input,
                run_id: app.run_id,
                admission: PromptAdmission::Queue,
                displayed: true,
                prepared: false,
                controller: None,
            })
            .unwrap();
        if let Some(input) = asked {
            app.queue.ask_host(QueueAsk::Submit {
                id,
                input,
                admission: PromptAdmission::Queue,
                displayed: true,
            });
        }
    }
}

/// Runs what the session's background tasks left for it in a run of its own. A tab in process
/// claims it and starts the run by hand, as these rows drive its delivery; a joined tab's host
/// delivers it itself once the tab lets runs nobody prompted go, as the tab's loop does.
fn deliver_background(app: &mut App, handles: &AgentHandles, background: &BackgroundTasks) {
    if !app.runtime_in_process {
        handles.allow_automatic_runs(app);
        return;
    }
    let messages = background.claim_messages().unwrap();
    assert!(
        messages.iter().any(|message| message.task_event.is_some()),
        "{BACKGROUND_UNCLAIMED}"
    );
    let actions = app.start_mailbox_run(messages, StartedBy::Background);
    enqueue(app, handles, actions);
}

async fn bounded(test: impl Future<Output = ()>) {
    futures_lite::future::or(test, async {
        smol::Timer::after(TIMEOUT).await;
        panic!("background TUI test did not reach its event barrier");
    })
    .await;
}

/// Whether the tab showing `app` executes in plan as `planning` says, once its copy heard the run
/// its host started.
async fn executes_in(app: &App, handles: &AgentHandles, planning: bool) -> bool {
    copy_holds(app.runtime_in_process, || {
        handles.execution_mode.load().is_planning() == planning
    })
    .await
}

/// Whether what the tab reads of its session's state comes to hold `reached`: at once when
/// the tab runs the session (`in_process`), or once the copy of a joined tab took what its
/// host published.
async fn copy_holds(in_process: bool, reached: impl Fn() -> bool) -> bool {
    if in_process {
        return reached();
    }
    comes_to_hold(reached).await
}

/// Whether `reached` holds within [`COPIED_WITHIN`].
async fn comes_to_hold(reached: impl Fn() -> bool) -> bool {
    futures_lite::future::or(
        async {
            while !reached() {
                futures_lite::future::yield_now().await;
            }
            true
        },
        async {
            smol::Timer::after(COPIED_WITHIN).await;
            false
        },
    )
    .await
}

/// A tab joined to a session its host owns, with no tab of the host's running it, shows the
/// first run it prompts as its own: the host numbers the run past the one the tab is on, as a
/// tab's own runtime does.
#[test]
fn a_tab_joined_to_a_session_its_host_owns_follows_the_first_run_it_prompts() {
    smol::block_on(bounded(async {
        let storage = RefCell::new(None);
        let (mut app, handles, _history, requests, _tab) = live_app_with(
            false,
            |tab| tab.opener = opener_hosted(storage.take().unwrap(), test_model(), true),
            |app| *storage.borrow_mut() = Some(app.storage.clone()),
        );
        let SubmitOutcome::Started(actions) = app.submit_prompt(QueuedMessage {
            text: PARENT.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        }) else {
            panic!("parent prompt was not admitted");
        };
        enqueue(&app, &handles, actions);
        let request = requests.recv_async().await.unwrap();
        request.reply.send(final_response()).unwrap();
        loop {
            let envelope = handles.agent_rx.recv_async().await.unwrap();
            let drained = matches!(envelope.event, AgentEvent::QueueDrained);
            app.update(Msg::Agent(Box::new(envelope)));
            if drained {
                break;
            }
        }

        assert_eq!(app.status, Status::Idle, "{FIRST_RUN_UNFOLLOWED}");
    }));
}

const SPEND_GOAL: &str = "Ship the audited change.";
const SUBAGENT_REPLY: &str = "The audit passed.";
const SUBAGENT_USAGE: TokenUsage = TokenUsage {
    input: 12_000,
    output: 3_000,
    cache_creation: 0,
    cache_read: 0,
};
const COUNTED_ONCE: &str = "a subagent turn adds its spend once";

/// A tab on a live runtime, with a goal and an engaged autopilot, counts what a foreground
/// subagent's turn spent once in each: the runtime and the app read the same two handles.
#[test]
fn a_subagent_turn_adds_its_spend_to_the_goal_and_autopilot_once() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app_with(
            true,
            |_| {},
            |app| {
                app.restore_autopilot(AutopilotConfig::default());
                app.state.goal.set(SPEND_GOAL).unwrap();
                app.engage_autopilot(false);
            },
        );
        let SubmitOutcome::Started(actions) = app.submit_prompt(QueuedMessage {
            text: PARENT.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        }) else {
            panic!("parent prompt was not admitted");
        };
        enqueue(&app, &handles, actions);
        requests
            .recv_async()
            .await
            .unwrap()
            .reply
            .send(response(
                ContentBlock::ToolUse {
                    id: TASK.into(),
                    name: "task".into(),
                    input: json!({"description": TASK, "prompt": CHILD}),
                    thought_signature: None,
                },
                StopReason::ToolUse,
            ))
            .unwrap();
        let child = requests.recv_async().await.unwrap();
        child
            .reply
            .send(Ok(StreamResponse {
                usage: SUBAGENT_USAGE,
                ..response(
                    ContentBlock::Text {
                        text: SUBAGENT_REPLY.into(),
                    },
                    StopReason::EndTurn,
                )
                .unwrap()
            }))
            .unwrap();
        let cost = loop {
            let envelope = handles.agent_rx.recv_async().await.unwrap();
            let turn = match &envelope.event {
                AgentEvent::TurnComplete(turn) if envelope.subagent.is_some() => Some(turn.cost),
                _ => None,
            };
            app.update(Msg::Agent(Box::new(envelope)));
            if let Some(cost) = turn {
                break cost;
            }
        };

        let goal = app.state.goal.snapshot().unwrap();
        let autopilot = app.state.autopilot.stored().unwrap();
        assert!(
            cost.is_some_and(|cost| cost > 0.0),
            "{COUNTED_ONCE}: {cost:?}"
        );
        assert_eq!(
            (goal.usage, goal.cost, Some(autopilot.cost_usd)),
            (SUBAGENT_USAGE, cost, cost),
            "{COUNTED_ONCE}"
        );
    }));
}

const SIDE_ANSWER: &str = "Because the cache is local.";
const SIDE_USAGE: TokenUsage = TokenUsage {
    input: 8_000,
    output: 2_000,
    cache_creation: 0,
    cache_read: 0,
};
const LEDGERED_ONCE: &str = "a side question's spend reaches the usage ledger once";
const SIDE_COUNTED_ONCE: &str = "a side question adds its spend to the goal and autopilot once";

/// A tab on a live runtime, once it heard what a side
/// question it asked while its turn ran spent, and that spend's cost. `prepare` runs on the
/// app before its tab opens and `opened` once it did.
async fn side_question_spent(
    prepare: impl FnOnce(&mut App),
    opened: impl FnOnce(&mut App, &Tab),
) -> (Box<App>, AgentHandles, Option<f64>) {
    let (mut app, handles, _history, requests, tab) = live_app_with(false, |_| {}, prepare);
    opened(&mut app, &tab);
    let SubmitOutcome::Started(actions) = app.submit_prompt(QueuedMessage {
        text: PARENT.into(),
        images: Vec::new(),
        mentions: Vec::new(),
        commits: Vec::new(),
        paste_ranges: Vec::new(),
    }) else {
        panic!("parent prompt was not admitted");
    };
    enqueue(&app, &handles, actions);
    let _turn = requests.recv_async().await.unwrap();
    app.start_btw(super::BTW_QUESTION.into());
    requests
        .recv_async()
        .await
        .unwrap()
        .reply
        .send(Ok(StreamResponse {
            usage: SIDE_USAGE,
            ..response(
                ContentBlock::Text {
                    text: SIDE_ANSWER.into(),
                },
                StopReason::EndTurn,
            )
            .unwrap()
        }))
        .unwrap();
    let cost = loop {
        let envelope = handles.agent_rx.recv_async().await.unwrap();
        let spent = match &envelope.event {
            AgentEvent::ModelUsage {
                purpose: LedgerPurpose::Btw,
                cost,
                ..
            } if envelope.run_id == HOST_EVENT_RUN_ID => Some(*cost),
            _ => None,
        };
        app.update(Msg::Agent(Box::new(envelope)));
        if let Some(cost) = spent {
            break cost;
        }
    };
    (app, handles, cost)
}

#[test]
fn a_tui_side_question_is_ledgered_once() {
    smol::block_on(bounded(async {
        let (app, _handles, _cost) = side_question_spent(|_| {}, |_, _| {}).await;
        app.storage_writer.settle(TIMEOUT).unwrap();
        SessionWriter::shared(&app.storage).settle(TIMEOUT).unwrap();

        let ledgered = super::btw_ledgered(&app.storage).expect(LEDGERED_ONCE);
        assert_eq!(
            (ledgered.turns, ledgered.input),
            (1, SIDE_USAGE.input),
            "{LEDGERED_ONCE}"
        );
    }));
}

/// A tab's side question adds its spend to the goal and an engaged autopilot once, whoever
/// writes the session: the runtime and the app read the same two handles.
#[test]
fn a_tui_side_question_adds_its_spend_to_the_goal_and_autopilot_once() {
    smol::block_on(bounded(async {
        let (app, _handles, cost) = side_question_spent(
            |app| app.restore_autopilot(AutopilotConfig::default()),
            |app, tab| {
                tab.runtime_goal(app).set(SPEND_GOAL).unwrap();
                tab.runtime_autopilot(app).engage(false, None);
            },
        )
        .await;

        assert!(
            cost.is_some_and(|cost| cost > 0.0),
            "{SIDE_COUNTED_ONCE}: {cost:?}"
        );
        let spent = || {
            (
                app.state
                    .goal
                    .snapshot()
                    .map(|goal| (goal.usage, goal.cost)),
                app.state
                    .autopilot
                    .stored()
                    .map(|autopilot| autopilot.cost_usd),
            )
        };
        let counted = (Some((SIDE_USAGE, cost)), cost);
        copy_holds(app.runtime_in_process, || spent() == counted).await;
        assert_eq!(spent(), counted, "{SIDE_COUNTED_ONCE}");
    }));
}

const PARENT_USAGE: TokenUsage = TokenUsage {
    input: 20_000,
    output: 1_000,
    cache_creation: 0,
    cache_read: 4_000,
};
const PARENT_REPLY: &str = "The change is in and the audit passed.";
const FOLDED_AS_THE_TAB_FOLDS: &str =
    "the runtime's record must fold a run's spend, calls and context as the tab folds them";

/// What a run spent, the calls it finished and the context it left reach the record the
/// session's runtime writes as the tab folds them from the same events.
#[test]
fn a_runtime_record_folds_a_runs_spend_calls_and_context_as_the_tab_does() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app_with(true, |_| {}, |_| {});
        let SubmitOutcome::Started(actions) = app.submit_prompt(QueuedMessage {
            text: PARENT.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        }) else {
            panic!("parent prompt was not admitted");
        };
        enqueue(&app, &handles, actions);
        let replies = [
            (
                ContentBlock::ToolUse {
                    id: TASK.into(),
                    name: "task".into(),
                    input: json!({"description": TASK, "prompt": CHILD}),
                    thought_signature: None,
                },
                StopReason::ToolUse,
                PARENT_USAGE,
            ),
            (
                ContentBlock::Text {
                    text: SUBAGENT_REPLY.into(),
                },
                StopReason::EndTurn,
                SUBAGENT_USAGE,
            ),
            (
                ContentBlock::Text {
                    text: PARENT_REPLY.into(),
                },
                StopReason::EndTurn,
                PARENT_USAGE,
            ),
        ];
        for (content, stop, usage) in replies {
            requests
                .recv_async()
                .await
                .unwrap()
                .reply
                .send(Ok(StreamResponse {
                    usage,
                    ..response(content, stop).unwrap()
                }))
                .unwrap();
        }
        loop {
            let envelope = handles.agent_rx.recv_async().await.unwrap();
            let done =
                envelope.subagent.is_none() && matches!(envelope.event, AgentEvent::Done { .. });
            app.update(Msg::Agent(Box::new(envelope)));
            if done {
                break;
            }
        }
        SessionWriter::shared(&app.storage).settle(TIMEOUT).unwrap();

        let stored = AppSession::load(app.state.session.id, &app.storage).unwrap();
        let folded = &app.state.session;
        assert!(!folded.tool_usage().is_empty(), "{FOLDED_AS_THE_TAB_FOLDS}");
        assert_eq!(
            (
                stored.usage_by_model(),
                stored.usage_by_purpose(),
                stored.tool_usage(),
                stored.token_usage,
                stored.meta.context_size,
            ),
            (
                folded.usage_by_model(),
                folded.usage_by_purpose(),
                folded.tool_usage(),
                app.state.token_usage,
                app.state.context_size,
            ),
            "{FOLDED_AS_THE_TAB_FOLDS}"
        );
    }));
}

const KEPT_AS_THE_TAB_KEEPS: &str = "the runtime's record must keep the modes the tab would keep";

/// A permission mode the tab set between runs reaches the record the runtime writes with its
/// next save, beside the mode the tab is in and the one its session runs in, as the tab
/// would write them.
#[test]
fn a_runtime_record_keeps_the_modes_as_the_tab_does() {
    smol::block_on(bounded(async {
        let (app, handles, _tab, ()) = ledgered_once::announced_run(Vec::new(), |_| ()).await;
        app.permissions.set_session_mode(Some(PermissionMode::Ask));
        let (reply, saved) = ControlReply::channel();
        handles.forward(SessionCommand::SaveClientState {
            state: Box::new(app.client_state()),
            reply,
        });
        saved.recv_async().await.unwrap().unwrap();

        let meta = AppSession::load(app.state.session.id, &app.storage)
            .unwrap()
            .meta;
        let execution_mode = if app.execution_agent_mode().is_planning() {
            StoredMode::Plan
        } else {
            StoredMode::Build
        };
        assert_eq!(
            (meta.permission_mode, meta.mode, meta.execution_mode),
            (
                app.permissions.persisted_mode(),
                Some(app.state.mode.into()),
                Some(execution_mode)
            ),
            "{KEPT_AS_THE_TAB_KEEPS}"
        );
    }));
}

const PICK_UNRECORDED: &str =
    "the record of whoever runs a tab's session must keep the mode the tab picked";

/// A mode the tab picks reaches the record of whoever runs its session with the run after
/// it: the tab's own runtime in process, its host's for a joined tab, which saves nothing itself.
#[test]
fn a_picked_mode_reaches_the_record_its_session_runs_under() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app_with(false, |_| {}, plan_mode);
        pick_mode(&mut app, super::Mode::Build).await;
        submit(&mut app, &handles, PARENT);
        let request = requests.recv_async().await.unwrap();
        let ran = answer(&mut app, &handles, request, FINAL).await;
        finish(&mut app, &handles, ran).await;

        let (id, storage) = (app.state.session.id, app.storage.clone());
        let recorded = || {
            AppSession::load(id, &storage)
                .is_ok_and(|session| session.meta.mode == Some(StoredMode::Build))
        };
        assert!(comes_to_hold(recorded).await, "{PICK_UNRECORDED}");
    }));
}

/// Each ledger keeps one row for what a tab's session did, whoever writes the session: the
/// app while the tab writes it, and the runtime once it does, the app then keeping only the
/// rows of what it does itself.
mod ledgered_once {
    use std::borrow::Cow;
    use std::path::Path;
    use std::sync::Arc;

    use caudra_agent::autopilot::{ActionName, AutopilotDecision, DecisionKind, EngagementSpend};
    use caudra_agent::decisions::{DecisionFeature, DecisionNote, NoteAnchor, NoteOutcome};
    use caudra_agent::session::control::{ClientSpend, ControlReply, GoalRequest, SessionCommand};
    use caudra_agent::session::persist::AutopilotWrite;
    use caudra_agent::tools::registry::{
        ExecFuture, HeaderFuture, HeaderResult, ParseError, Tool, ToolExecResult, ToolInvocation,
    };
    use caudra_agent::tools::test_support::NamedMock;
    use caudra_agent::tools::{DescriptionContext, ToolContext, ToolEffect, ToolRegistry};
    use caudra_agent::types::{AutopilotEvent, Envelope};
    use caudra_agent::{AgentEvent, ToolOutput};
    use caudra_config::AutopilotConfig;
    use caudra_config::decisions::FeatureMode;
    use caudra_providers::{Billing, ContentBlock, StopReason, StreamResponse, TokenUsage};
    use caudra_storage::StateDir;
    use caudra_storage::autopilot::{AutopilotBudget, AutopilotEnd, AutopilotStopper};
    use caudra_storage::cache_warming::{
        Boundary, CacheWarmEpisode, CacheWarmLedger, EpisodeKind, EpisodeOutcome,
    };
    use caudra_storage::deferred;
    use caudra_storage::id::SessionId;
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::token_calibration::{StoredCalibration, TokenCalibrationStore};
    use caudra_storage::tool_ledger::ToolLedger;
    use caudra_storage::usage_ledger::{LedgerPurpose, UsageLedger};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        AgentHandles, App, Msg, PARENT, QueuedMessage, SessionWriter, SubmitOutcome, TIMEOUT, Tab,
        bounded, copy_holds, enqueue, live_app_with, response,
    };

    const ANNOUNCE_TOOL: &str = "announce";
    const ANNOUNCE_CALL: &str = "announce-call";
    const ANNOUNCED: &str = "announced";
    const ANNOUNCED_REPLY: &str = "Announced.";
    const LEDGER_PROVIDER: &str = "ledger-provider";
    const LEDGER_MODEL: &str = "ledger-model";
    const LEDGER_COST: f64 = 0.25;
    const LEDGER_USAGE: TokenUsage = TokenUsage {
        input: 1_200,
        output: 300,
        cache_creation: 0,
        cache_read: 0,
    };
    const LEDGER_GOAL: &str = "Keep the ledger honest.";
    const DECISION_SEQ: u32 = 41;
    const FIRST_ENGAGEMENT: u32 = 1;
    const DECISION_SUBJECT: &str = "the plan";
    const DECISION_REASON: &str = "it needs a human";
    const LEDGERED_ONCE: &str = "a ledger keeps one row for what the session did";
    const TITLE_COUNTED_ONCE: &str =
        "the title's spend counts toward the goal and an engaged autopilot once";
    const LOGGED_ONCE: &str =
        "the autopilot log keeps one row for each change, written by whoever saw it";

    /// A tool whose call announces its events on the agent's stream, as the agent's own
    /// features announce theirs.
    struct Announces(Vec<AgentEvent>);

    impl Tool for Announces {
        fn name(&self) -> &str {
            ANNOUNCE_TOOL
        }

        fn description(&self, _: &DescriptionContext) -> Cow<'_, str> {
            ANNOUNCED.into()
        }

        fn schema(&self) -> Value {
            json!({"type": "object"})
        }

        fn parse(&self, _: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
            Ok(Box::new(Announces(self.0.clone())))
        }
    }

    impl ToolInvocation for Announces {
        fn start_header(&self, _root: &Path) -> HeaderFuture {
            HeaderFuture::Ready(HeaderResult::plain(ANNOUNCED.into()))
        }

        fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
            Box::pin(async move {
                for event in self.0 {
                    ctx.event_tx.send(event).unwrap();
                }
                ToolExecResult::from(Ok::<_, String>(ToolOutput::Plain(ANNOUNCED.into())))
            })
        }
    }

    /// A tab, after one run that calls [`Announces`] with
    /// `events` and ends, the app having read all of it. What `before` makes of the app
    /// before the run is handed back with it.
    pub(super) async fn announced_run<T>(
        events: Vec<AgentEvent>,
        before: impl FnOnce(&mut App) -> T,
    ) -> (Box<App>, AgentHandles, Tab, T) {
        announced_until(
            events,
            |app, _| before(app),
            |envelope| {
                envelope.subagent.is_none() && matches!(envelope.event, AgentEvent::Done { .. })
            },
        )
        .await
    }

    /// [`announced_run`], the app having read what its session sent up to what `until`
    /// matches.
    async fn announced_until<T>(
        events: Vec<AgentEvent>,
        before: impl FnOnce(&mut App, &Tab) -> T,
        until: impl Fn(&Envelope) -> bool,
    ) -> (Box<App>, AgentHandles, Tab, T) {
        let (mut app, handles, _history, requests, tab) = live_app_with(
            true,
            |tab| {
                let registry = ToolRegistry::new();
                registry
                    .register_audited(
                        Arc::new(Announces(events)),
                        NamedMock::source(),
                        ToolEffect::ReadOnly,
                    )
                    .unwrap();
                tab.registry = Arc::new(registry);
            },
            |app| app.restore_autopilot(AutopilotConfig::default()),
        );
        let made = before(&mut app, &tab);
        let SubmitOutcome::Started(actions) = app.submit_prompt(QueuedMessage {
            text: PARENT.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        }) else {
            panic!("parent prompt was not admitted");
        };
        enqueue(&app, &handles, actions);
        let replies = [
            (
                ContentBlock::ToolUse {
                    id: ANNOUNCE_CALL.into(),
                    name: ANNOUNCE_TOOL.into(),
                    input: json!({}),
                    thought_signature: None,
                },
                StopReason::ToolUse,
            ),
            (
                ContentBlock::Text {
                    text: ANNOUNCED_REPLY.into(),
                },
                StopReason::EndTurn,
            ),
        ];
        for (content, stop) in replies {
            requests
                .recv_async()
                .await
                .unwrap()
                .reply
                .send(Ok(StreamResponse {
                    usage: LEDGER_USAGE,
                    ..response(content, stop).unwrap()
                }))
                .unwrap();
        }
        loop {
            let envelope = handles.agent_rx.recv_async().await.unwrap();
            let reached = until(&envelope);
            app.update(Msg::Agent(Box::new(envelope)));
            if reached {
                break;
            }
        }
        (app, handles, tab, made)
    }

    #[derive(Clone, Copy, Debug)]
    enum Ledger {
        Usage,
        ToolCalls,
        CacheWarm,
        Calibration,
        EngineDecisions,
        GoalLog,
    }

    impl Ledger {
        fn announced(self) -> Vec<AgentEvent> {
            match self {
                Self::Usage => vec![AgentEvent::ModelUsage {
                    usage: LEDGER_USAGE,
                    cost: Some(LEDGER_COST),
                    billing: Billing::Api,
                    provider: LEDGER_PROVIDER.into(),
                    model: LEDGER_MODEL.into(),
                    purpose: LedgerPurpose::Compaction,
                    account: None,
                }],
                Self::CacheWarm => vec![AgentEvent::CacheWarmEpisode(Box::new(episode()))],
                Self::Calibration => vec![AgentEvent::TokenCalibration(StoredCalibration {
                    provider: LEDGER_PROVIDER.into(),
                    model: LEDGER_MODEL.into(),
                    ratio: 1.25,
                    weight: 2.0,
                    samples: 3,
                    updated_at: 4,
                })],
                Self::EngineDecisions => {
                    vec![AgentEvent::Decision(Box::new(DecisionNote::new(
                        DecisionFeature::PermissionAdvice,
                        FeatureMode::Shadow,
                        NoteOutcome::Shadow,
                        ANNOUNCED,
                        Vec::new(),
                        NoteAnchor::History(0),
                    )))]
                }
                Self::ToolCalls | Self::GoalLog => Vec::new(),
            }
        }

        fn act(self, app: &mut App) {
            if let Self::GoalLog = self {
                app.ask_runtime(|reply| {
                    SessionCommand::Goal(GoalRequest::Set {
                        condition: LEDGER_GOAL.into(),
                        reply,
                    })
                })
                .unwrap()
                .unwrap();
                app.flush_goal_log();
            }
        }

        fn rows(self, dir: &StateDir, session_id: SessionId) -> usize {
            match self {
                Self::Usage => UsageLedger::open(dir)
                    .unwrap()
                    .lifetime()
                    .unwrap()
                    .by_purpose
                    .into_iter()
                    .find(|slice| slice.label == LedgerPurpose::Compaction.storage_name())
                    .map_or(0, |slice| usize::try_from(slice.turns).unwrap()),
                Self::ToolCalls => ToolLedger::open(dir)
                    .unwrap()
                    .lifetime()
                    .unwrap()
                    .by_tool
                    .into_iter()
                    .find(|slice| slice.tool == ANNOUNCE_TOOL)
                    .map_or(0, |slice| usize::try_from(slice.calls).unwrap()),
                Self::CacheWarm => CacheWarmLedger::open(dir)
                    .unwrap()
                    .summary(None)
                    .unwrap()
                    .values()
                    .map(|totals| usize::try_from(totals.episodes).unwrap())
                    .sum(),
                Self::Calibration => TokenCalibrationStore::open(dir)
                    .unwrap()
                    .load_all()
                    .unwrap()
                    .len(),
                Self::EngineDecisions => SessionDatabase::open(dir)
                    .unwrap()
                    .load_engine_decisions(session_id)
                    .unwrap()
                    .len(),
                Self::GoalLog => SessionDatabase::open(dir)
                    .unwrap()
                    .load_goals(session_id)
                    .unwrap()
                    .len(),
            }
        }
    }

    fn episode() -> CacheWarmEpisode {
        CacheWarmEpisode {
            session_id: ANNOUNCED.into(),
            agent: ANNOUNCED.into(),
            kind: EpisodeKind::Real,
            mode: ANNOUNCED.into(),
            provider: LEDGER_PROVIDER.into(),
            account: String::new(),
            model: LEDGER_MODEL.into(),
            cwd: ANNOUNCED.into(),
            started_at: 1_000,
            ended_at: 2_000,
            gap_ms: Some(1_000),
            boundary: Some(Boundary::WithinRun),
            prompt_tokens: 1_000,
            warms: 1,
            input_tokens: 0,
            cache_read: 1_000,
            cache_creation: 0,
            warm_cost: LEDGER_COST,
            subscription: false,
            outcome: EpisodeOutcome::Saved,
            next_cache_read: Some(1_000),
            saved_tokens: 1_000,
            saved_cost: LEDGER_COST,
            stop_reason: String::new(),
        }
    }

    #[test_case(Ledger::Usage; "usage_runtime_writes")]
    #[test_case(Ledger::ToolCalls; "tool_calls_runtime_writes")]
    #[test_case(Ledger::CacheWarm; "cache_warm_runtime_writes")]
    #[test_case(Ledger::Calibration; "calibration_runtime_writes")]
    #[test_case(Ledger::EngineDecisions; "engine_decisions_runtime_writes")]
    #[test_case(Ledger::GoalLog; "goal_log_runtime_writes")]
    fn a_tab_ledgers_what_its_session_did_once(ledger: Ledger) {
        smol::block_on(bounded(async {
            let (mut app, handles, _tab, ()) = announced_run(ledger.announced(), |_| ()).await;
            ledger.act(&mut app);
            // A runtime that found its record held queues the goal's rows once it lets go. A
            // save takes the record too, so they are queued once it is stored.
            if app.state.goal.has_unlogged() {
                let (reply, saved) = ControlReply::channel();
                handles.forward(SessionCommand::SaveClientState {
                    state: Box::new(app.client_state()),
                    reply,
                });
                saved.recv_async().await.unwrap().unwrap();
            }
            // Flushed rather than settled: until the runtime is the record's only writer, a
            // runtime tab's own saves of the record conflict with the runtime's, and those
            // saves are not what this counts.
            app.storage_writer
                .flushed()
                .recv_timeout(TIMEOUT)
                .unwrap()
                .unwrap();
            SessionWriter::shared(&app.storage).settle(TIMEOUT).unwrap();
            deferred::flush(&app.storage).unwrap();

            assert_eq!(
                ledger.rows(&app.storage, app.state.session.id),
                1,
                "{LEDGERED_ONCE}: {ledger:?}"
            );
        }));
    }

    /// The session's runtime counts what the title spent toward the goal and an engaged
    /// autopilot, whoever writes the session, and the app reads the same two handles. A
    /// subscription pays for the title alone, so its share is told apart from the run's.
    #[test]
    fn a_tabs_title_adds_its_spend_to_the_goal_and_autopilot_once() {
        smol::block_on(bounded(async {
            let titled = AgentEvent::SessionTitle {
                title: None,
                usage: LEDGER_USAGE,
                cost: Some(LEDGER_COST),
                billing: Billing::Subscription,
                model: LEDGER_MODEL.into(),
                provider: LEDGER_PROVIDER.into(),
            };
            // Read up to the title alone: the goal's evaluation would hold the run's end.
            let (app, _handles, _tab, ()) = announced_until(
                vec![titled],
                |app, tab| {
                    tab.runtime_goal(app).set(LEDGER_GOAL).unwrap();
                    tab.runtime_autopilot(app).engage(false, None);
                },
                |envelope| matches!(envelope.event, AgentEvent::SessionTitle { .. }),
            )
            .await;

            let spent = || {
                (
                    app.state.goal.snapshot().map(|goal| goal.subscription_cost),
                    app.state
                        .autopilot
                        .stored()
                        .map(|autopilot| autopilot.subscription_cost_usd),
                )
            };
            let counted = (Some(Some(LEDGER_COST)), Some(LEDGER_COST));
            copy_holds(app.runtime_in_process, || spent() == counted).await;
            assert_eq!(spent(), counted, "{TITLE_COUNTED_ONCE}");
        }));
    }

    /// Who made an autopilot change, and how the app made it on the handle it shares with
    /// the runtime.
    #[derive(Clone, Copy, Debug)]
    enum Change {
        /// Announced on the session's stream, which the runtime also records.
        Decided,
        /// `/autopilot <goal>`.
        EngagedWithAGoal,
        /// Esc Esc, Ctrl-C and the question form's Cancel.
        StoppedByTheUser,
        /// Counted by the runtime as it starts a run of autopilot's, which announces the
        /// end on the session's stream.
        ContinuationBudgetSpent,
        /// Spent by a side request only the tab sees (`/extract`).
        CostBudgetSpent,
        /// The user's answer to the plan autopilot left to them.
        PlanAnswered,
    }

    impl Change {
        fn announced(self) -> Vec<AgentEvent> {
            match self {
                Self::Decided | Self::PlanAnswered => {
                    vec![AgentEvent::Autopilot(AutopilotEvent::Decided(Box::new(
                        decision(),
                    )))]
                }
                Self::ContinuationBudgetSpent => {
                    vec![AgentEvent::Autopilot(AutopilotEvent::Ended {
                        reason: AutopilotEnd::Budget {
                            kind: AutopilotBudget::Continuations,
                        },
                        engagement: FIRST_ENGAGEMENT,
                        spend: EngagementSpend::default(),
                    })]
                }
                _ => Vec::new(),
            }
        }

        /// What the session holds before its run. The runtime engages, so the end it
        /// announces closes an engagement it logged itself.
        fn prepare(self, app: &mut App) {
            if let Self::ContinuationBudgetSpent = self {
                app.engage_autopilot_alone();
            }
        }

        /// Makes the change as the tab does, under limits the config of whoever runs the
        /// session sets.
        fn act(self, app: &mut App, tab: &Tab) {
            match self {
                Self::Decided | Self::ContinuationBudgetSpent => {}
                Self::EngagedWithAGoal => {
                    app.state.goal.set(LEDGER_GOAL).unwrap();
                    app.engage_autopilot(true);
                }
                Self::StoppedByTheUser => {
                    app.engage_autopilot(false);
                    app.user_stopped(AutopilotStopper::Interrupt);
                }
                Self::CostBudgetSpent => {
                    tab.runtime_autopilot(app).set_limits(AutopilotConfig {
                        max_cost: Some(LEDGER_COST),
                        ..AutopilotConfig::default()
                    });
                    app.engage_autopilot(false);
                    app.settle_side_spend(ClientSpend {
                        provider: LEDGER_PROVIDER.into(),
                        account: None,
                        model: LEDGER_MODEL.into(),
                        purpose: LedgerPurpose::Extract,
                        usage: LEDGER_USAGE,
                        cost: Some(LEDGER_COST),
                        billing: Billing::Api,
                    });
                }
                Self::PlanAnswered => {
                    app.engage_autopilot(false);
                    app.autopilot_plan_escalation = Some(DECISION_SEQ);
                    app.answer_plan_escalation(ActionName::Implement);
                }
            }
        }

        /// Whether the runtime announces `event` for this change once the tab asked it to
        /// make it, which a change the run's stream announced never waits on.
        fn announced_on_request(self, event: &AutopilotEvent) -> bool {
            match self {
                Self::Decided | Self::ContinuationBudgetSpent => false,
                Self::EngagedWithAGoal => matches!(event, AutopilotEvent::Engaged { .. }),
                Self::StoppedByTheUser | Self::CostBudgetSpent => {
                    matches!(event, AutopilotEvent::Ended { .. })
                }
                Self::PlanAnswered => matches!(event, AutopilotEvent::Settled { .. }),
            }
        }

        fn requested(self) -> bool {
            !matches!(self, Self::Decided | Self::ContinuationBudgetSpent)
        }

        /// Whether `write` logs this change.
        fn logs(self, write: &AutopilotWrite) -> bool {
            match self {
                Self::Decided => matches!(write, AutopilotWrite::Decision(_)),
                Self::EngagedWithAGoal => matches!(write, AutopilotWrite::Engaged(_)),
                Self::StoppedByTheUser | Self::ContinuationBudgetSpent | Self::CostBudgetSpent => {
                    matches!(write, AutopilotWrite::Ended(_))
                }
                Self::PlanAnswered => matches!(write, AutopilotWrite::Settle { .. }),
            }
        }

        /// The rows the runtime wrote for this change.
        fn written(self, dir: &StateDir, session_id: SessionId) -> usize {
            let database = SessionDatabase::open(dir).unwrap();
            let decisions = database.load_autopilot_decisions(session_id).unwrap();
            let engagements = database.load_autopilot_engagements(session_id).unwrap();
            match self {
                Self::Decided => decisions.len(),
                Self::EngagedWithAGoal => engagements.len(),
                Self::StoppedByTheUser | Self::ContinuationBudgetSpent | Self::CostBudgetSpent => {
                    engagements
                        .iter()
                        .filter(|engagement| engagement.end.is_some())
                        .count()
                }
                Self::PlanAnswered => decisions
                    .iter()
                    .filter(|decision| decision.outcome.is_some())
                    .count(),
            }
        }
    }

    fn decision() -> AutopilotDecision {
        AutopilotDecision {
            seq: DECISION_SEQ,
            at_ms: 0,
            kind: DecisionKind::Plan,
            action: ActionName::Escalate,
            subject: DECISION_SUBJECT.into(),
            reason: DECISION_REASON.into(),
            agent: None,
            tool_use_id: None,
            history_len: 0,
            model: None,
            usage: None,
            cost: None,
            engagement: None,
            item: None,
            payload: None,
            outcome: None,
        }
    }

    /// The tab's writer holds what the tab queues until the change is counted, so what the
    /// tab queued and what the runtime wrote are told apart.
    #[test_case(Change::Decided; "announced_on_the_stream")]
    #[test_case(Change::EngagedWithAGoal; "engaged_with_a_goal")]
    #[test_case(Change::StoppedByTheUser; "stopped_by_the_user")]
    #[test_case(Change::ContinuationBudgetSpent; "continuation_budget_spent")]
    #[test_case(Change::CostBudgetSpent; "cost_budget_spent")]
    #[test_case(Change::PlanAnswered; "plan_answered")]
    fn a_runtime_tab_logs_each_autopilot_change_once(change: Change) {
        smol::block_on(bounded(async {
            let (mut app, handles, tab, _held) = announced_run(change.announced(), |app| {
                change.prepare(app);
                app.storage_writer.pause()
            })
            .await;
            change.act(&mut app, &tab);
            // The runtime records what it announces before the tab hears it.
            while change.requested() {
                let envelope = handles.agent_rx.recv_async().await.unwrap();
                let heard = matches!(
                    &envelope.event,
                    AgentEvent::Autopilot(event) if change.announced_on_request(event)
                );
                app.update(Msg::Agent(Box::new(envelope)));
                if heard {
                    break;
                }
            }
            SessionWriter::shared(&app.storage).settle(TIMEOUT).unwrap();

            let session_id = app.state.session.id;
            let queued = app
                .storage_writer
                .unwritten_autopilot(session_id)
                .iter()
                .filter(|write| change.logs(write))
                .count();
            assert_eq!(
                queued + change.written(&app.storage, session_id),
                1,
                "{LOGGED_ONCE}: {change:?}"
            );
        }));
    }
}

const RUNTIME_GOAL: &str = "Keep the migration green.";
const GOAL_LIMIT: u32 = 7;
const ANNOUNCED_TO_EVERY_CONTROLLER: &str =
    "what the tab does to the goal or autopilot is its runtime's to announce";
const SHOWN_ONCE: &str = "the tab shows what its runtime announces once";
const CHECKED_BY_THE_RUNTIME: &str =
    "the runtime checks an engagement it holds, so the tab owes it no check of its own";
const SAVED_AT_ONCE: &str = "a limit the goal panel sets is saved as it is set";
const AUTOPILOT_OWNS_ITS_GOAL: &str =
    "autopilot engaged with a goal owns the goal the session pursues";
const REFUSED_AS_THE_TAB_REFUSES: &str =
    "the runtime refuses a goal for as long as the tab refuses submissions";
const QUEUED_BEHIND_THE_CHOICE: &str =
    "a controller's prompt queues behind a plan choice, which refuses only a goal";

fn autopilot_tab(engaged: bool) -> (Box<App>, AgentHandles, Tab) {
    let (app, handles, _history, _requests, tab) = live_app_with(
        true,
        |_| {},
        |app| {
            app.restore_autopilot(AutopilotConfig::default());
            if engaged {
                app.engage_autopilot(false);
            }
        },
    );
    (app, handles, tab)
}

/// Hands `app` what its session sends until `reached` holds of it.
async fn mirror_until(app: &mut App, handles: &AgentHandles, reached: impl Fn(&App) -> bool) {
    while !reached(app) {
        let envelope = handles.agent_rx.recv_async().await.unwrap();
        app.update(Msg::Agent(Box::new(envelope)));
    }
}

/// Waits for the session's runtime to announce what `announced` matches to every
/// controller, under the host's run id.
async fn host_announces(watcher: &NativeSubscription, announced: impl Fn(&AgentEvent) -> bool) {
    loop {
        let envelope = watcher.recv_sequenced_async().await.unwrap().envelope;
        if envelope.run_id == HOST_EVENT_RUN_ID && announced(&envelope.event) {
            return;
        }
    }
}

fn autopilot_rows(app: &App, row: &str) -> usize {
    let chat = &app.chats[0];
    (0..chat.message_count())
        .filter_map(|index| chat.message_at(index))
        .filter(|message| message.role == DisplayRole::Autopilot && message.text.starts_with(row))
        .count()
}

/// What the tab's session runtime answers a goal another controller sets straight to it.
const MIRRORED_TITLE: &str = "Named by another controller";
const TITLE_MIRRORED: &str = "a tab shows the title its session's runtime announces";

/// A title the session's runtime takes from any controller reaches the tab, whoever writes
/// the session.
#[test]
fn a_tab_shows_the_title_its_runtime_announces() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, _requests, _tab) = live_app_with(false, |_| {}, |_| {});
        let (reply, _answer) = ControlReply::channel();
        app.session_runtime
            .as_ref()
            .unwrap()
            .request(
                SessionCommand::SetTitle {
                    title: MIRRORED_TITLE.into(),
                    reply,
                }
                .into(),
            )
            .unwrap();
        loop {
            let envelope = handles.agent_rx.recv_async().await.unwrap();
            let titled = matches!(
                &envelope.event,
                AgentEvent::SessionState(change)
                    if matches!(&**change, SessionStateChange::Title { .. })
            );
            app.update(Msg::Agent(Box::new(envelope)));
            if titled {
                break;
            }
        }

        assert_eq!(app.state.session.title, MIRRORED_TITLE, "{TITLE_MIRRORED}");
    }));
}

async fn runtime_goal(app: &App) -> GoalAdmission {
    let (reply, answer) = ControlReply::channel();
    app.session_runtime
        .as_ref()
        .unwrap()
        .request(
            SessionCommand::Goal(GoalRequest::Set {
                condition: RUNTIME_GOAL.into(),
                reply,
            })
            .into(),
        )
        .unwrap();
    answer.recv_async().await.unwrap().unwrap()
}

#[test_case(false, "/autopilot", ENGAGED_ROW ; "engage")]
#[test_case(true, "/autopilot off", ENDED_ROW ; "stop")]
fn the_tab_engages_and_stops_autopilot_through_its_runtime(
    engaged: bool,
    command: &str,
    row: &str,
) {
    smol::block_on(bounded(async {
        let (mut app, handles, _tab) = autopilot_tab(engaged);
        let watcher = handles.events.subscribe_envelopes();

        app.run_cmdline(command, 0).unwrap();

        host_announces(&watcher, |event| {
            matches!(
                event,
                AgentEvent::Autopilot(
                    AutopilotEvent::Engaged { .. } | AutopilotEvent::Ended { .. }
                )
            )
        })
        .await;
        mirror_until(&mut app, &handles, |app| autopilot_rows(app, row) > 0).await;
        assert_eq!(
            app.state.autopilot.is_engaged(),
            !engaged,
            "{ANNOUNCED_TO_EVERY_CONTROLLER}"
        );
        assert_eq!(autopilot_rows(&app, row), 1, "{SHOWN_ONCE}");
        assert!(!app.take_autopilot_check(), "{CHECKED_BY_THE_RUNTIME}");
    }));
}

/// `/autopilot <goal>` makes the goal the session's and autopilot's own, wherever the session
/// runs: a joined tab asks its host for both at once.
#[test]
fn autopilot_engaged_with_a_goal_owns_the_goal_the_session_pursues() {
    smol::block_on(bounded(async {
        let (mut app, _handles, _tab) = autopilot_tab(false);

        app.run_cmdline(&format!("/autopilot {RUNTIME_GOAL}"), 0)
            .unwrap();

        assert!(
            copy_holds(app.runtime_in_process, || {
                app.state.goal.active_condition().as_deref() == Some(RUNTIME_GOAL)
                    && app.state.autopilot.owns_goal()
            })
            .await,
            "{AUTOPILOT_OWNS_ITS_GOAL}"
        );
    }));
}

#[test]
fn the_tab_shows_what_another_controller_does_to_autopilot() {
    smol::block_on(bounded(async {
        let (mut app, handles, _tab) = autopilot_tab(false);
        for (request, row) in [
            (AutopilotRequest::Engage { goal: None }, ENGAGED_ROW),
            (
                AutopilotRequest::Stop {
                    by: caudra_storage::autopilot::AutopilotStopper::Command,
                },
                ENDED_ROW,
            ),
        ] {
            let (reply, answer) = ControlReply::channel();
            app.session_runtime
                .as_ref()
                .unwrap()
                .request(SessionCommand::Autopilot { request, reply }.into())
                .unwrap();
            answer.recv_async().await.unwrap().unwrap();

            mirror_until(&mut app, &handles, |app| autopilot_rows(app, row) > 0).await;
            assert_eq!(autopilot_rows(&app, row), 1, "{SHOWN_ONCE}");
        }
        assert!(!app.state.autopilot.is_engaged());
    }));
}

#[test]
fn a_resumed_engagement_is_checked_by_its_runtime_alone() {
    let (mut app, _handles, _tab) = autopilot_tab(true);

    assert!(app.state.autopilot.is_engaged());
    assert!(!app.take_autopilot_check(), "{CHECKED_BY_THE_RUNTIME}");
}

#[test]
fn a_goal_the_tab_clears_is_announced_to_every_controller() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, _requests, tab) = live_app(true);
        pursue(&app, &tab, RUNTIME_GOAL).await;
        let watcher = handles.events.subscribe_envelopes();

        app.run_cmdline("/goal clear", 0).unwrap();

        host_announces(&watcher, |event| {
            matches!(
                event,
                AgentEvent::SessionState(change)
                    if matches!(&**change, SessionStateChange::Goal { goal: None })
            )
        })
        .await;
        assert!(
            copy_holds(app.runtime_in_process, || app
                .state
                .goal
                .snapshot()
                .is_none())
            .await
        );
    }));
}

const SHOWN_BEFORE_ANNOUNCED: &str =
    "the tab shows its own goal change from its runtime's announcement, not before it";

#[test_case(false; "idle")]
#[test_case(true; "busy")]
fn a_goal_the_tab_sets_shows_once(busy: bool) {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app(true);
        let _running = if busy {
            submit(&mut app, &handles, PARENT);
            Some(requests.recv_async().await.unwrap())
        } else {
            None
        };

        app.run_cmdline(&format!("/goal {RUNTIME_GOAL}"), 0)
            .unwrap();

        assert_eq!(
            (app.status_bar.flash_text(), kickoff_notices(&app)),
            (None, 0),
            "{SHOWN_BEFORE_ANNOUNCED}"
        );
        mirror_until(&mut app, &handles, |app| {
            app.status_bar.flash_text() == Some(GOAL_SET)
        })
        .await;
        assert_eq!(kickoff_notices(&app), usize::from(busy), "{SHOWN_ONCE}");
    }));
}

#[test]
fn a_goal_the_tab_clears_shows_once_by_name() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, _requests, tab) = live_app(true);
        pursue(&app, &tab, RUNTIME_GOAL).await;
        let cleared = format!("Goal cleared: {RUNTIME_GOAL}");

        app.run_cmdline("/goal clear", 0).unwrap();

        assert_eq!(
            app.status_bar.flash_text(),
            None,
            "{SHOWN_BEFORE_ANNOUNCED}"
        );
        mirror_until(&mut app, &handles, |app| {
            app.status_bar.flash_text() == Some(cleared.as_str())
        })
        .await;
    }));
}

#[test]
fn a_limit_the_goal_panel_sets_is_saved_at_once() {
    let (mut app, _handles, _history, _requests, tab) = live_app(true);
    smol::block_on(pursue(&app, &tab, RUNTIME_GOAL));

    app.on_goal_panel(PanelAction::Command(PanelCommand::Limit(GOAL_LIMIT)));

    app.save_answered().recv().unwrap().unwrap();
    let stored_limit = || {
        AppSession::load(app.state.session.id, &app.storage)
            .unwrap()
            .meta
            .goal_continuation_limit
    };
    assert!(
        smol::block_on(copy_holds(app.runtime_in_process, || stored_limit()
            == Some(GOAL_LIMIT))),
        "{SAVED_AT_ONCE}"
    );
}

/// Has whoever runs the session `app` shows pursue `condition`, as the tab reads it.
async fn pursue(app: &App, tab: &Tab, condition: &str) {
    tab.runtime_goal(app).set(condition).unwrap();
    assert!(
        copy_holds(app.runtime_in_process, || app
            .state
            .goal
            .active_condition()
            .as_deref()
            == Some(condition))
        .await
    );
}

#[test]
fn the_runtime_refuses_a_goal_while_the_tab_waits_on_a_plan_choice() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, _requests, _tab) = live_app(true);
        in_force_build(&mut app, &handles);
        app.status = Status::Streaming;
        app.enter_plan();
        let outcome = app.submit_prompt(QueuedMessage {
            text: PARENT.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        });
        assert!(matches!(outcome, SubmitOutcome::NeedsModeDecision(_)));
        app.handle_submit_outcome(outcome);
        handles.refuse_submissions(&app);

        assert_eq!(
            runtime_goal(&app).await,
            GoalAdmission::Refused(QueueRefusal::AdmissionBlocked(MODE_DECISION_PENDING.into())),
            "{REFUSED_AS_THE_TAB_REFUSES}"
        );
        assert!(app.state.goal.snapshot().is_none());
    }));
}

#[test]
fn the_runtime_queues_a_controller_prompt_while_the_tab_waits_on_a_plan_choice() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, _requests, _tab) = live_app(true);
        in_force_build(&mut app, &handles);
        app.status = Status::Streaming;
        app.enter_plan();
        let outcome = app.submit_prompt(QueuedMessage {
            text: PARENT.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        });
        assert!(matches!(outcome, SubmitOutcome::NeedsModeDecision(_)));
        app.handle_submit_outcome(outcome);

        let admitted = controller_prompt(&app, RUNTIME_GOAL).await;

        assert!(
            matches!(admitted, QueueOutcome::Queued(_)),
            "{QUEUED_BEHIND_THE_CHOICE}: {admitted:?}"
        );
    }));
}

const PLAN_UNOPENED: &str = "a session left in plan must open executing in plan";
const BUILD_UNFOLLOWED: &str = "the tab must execute in the mode the session's run started in";
const PLAN_PROMPT_UNASKED: &str =
    "a plan prompt while the session builds must ask how it runs, wherever the session runs";

#[test]
fn a_plan_prompt_asks_how_it_runs_once_the_session_left_plan_for_a_build_run() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app_with(false, |_| {}, plan_mode);
        assert!(app.execution_agent_mode().is_planning(), "{PLAN_UNOPENED}");
        pick_mode(&mut app, super::Mode::Build).await;
        submit(&mut app, &handles, PARENT);
        let _request = requests.recv_async().await.unwrap();
        assert!(
            copy_holds(app.runtime_in_process, || !app
                .execution_agent_mode()
                .is_planning())
            .await,
            "{BUILD_UNFOLLOWED}"
        );

        app.enter_plan();
        let outcome = app.submit_prompt(message(CHILD));

        assert!(
            matches!(outcome, SubmitOutcome::NeedsModeDecision(_)),
            "{PLAN_PROMPT_UNASKED}"
        );
    }));
}

const STATE_DIR_MODE: u32 = 0o700;
const ENTERED_PLAN_UNRUN: &str =
    "a tab entering Plan must prompt in no plan its session cannot read";

/// R-6PLANHOST: a joined tab entering Plan allocates no plan of its own, which would sit on the
/// tab's machine where its host cannot read it, so its next prompt runs rather than being
/// refused. Its host plans where it reads plans.
#[test]
fn a_tab_entering_plan_prompts_in_no_plan_its_session_cannot_read() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app(false);
        let tab_machine = TempDir::new().unwrap();
        if !app.runtime_in_process {
            fs::set_permissions(tab_machine.path(), Permissions::from_mode(STATE_DIR_MODE))
                .unwrap();
            app.storage = StateDir::from_path(tab_machine.path().into());
        }

        app.enter_plan();
        submit(&mut app, &handles, PARENT);

        let ran = futures_lite::future::or(async { requests.recv_async().await.is_ok() }, async {
            smol::Timer::after(COPIED_WITHIN).await;
            false
        })
        .await;
        assert!(ran, "{ENTERED_PLAN_UNRUN}");
    }));
}

/// Submits `text` to the tab's runtime as another controller does.
pub(super) async fn controller_prompt(app: &App, text: &str) -> QueueOutcome {
    let (reply, answer) = ControlReply::channel();
    app.session_runtime
        .as_ref()
        .unwrap()
        .request(
            SessionCommand::Queue(QueueRequest::Submit {
                prompt: QueuePrompt::Draft(QueuedMessage {
                    text: text.into(),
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
            .into(),
        )
        .unwrap();
    answer.recv_async().await.unwrap().unwrap().outcome
}

const ADOPTION_LEFT_PENDING: &str = "the adopted selection must leave nothing to adopt";
const ADOPTION_SENT_A_REQUEST: &str = "adopting a selection must not call the model";

fn in_force_build(app: &mut App, handles: &AgentHandles) {
    app.state.applied_mode = super::Mode::Build;
    handles
        .execution_mode
        .store(Arc::new(caudra_agent::AgentMode::Build));
    assert!(app.unapplied_selection().is_none());
}

async fn adopted(handles: &AgentHandles) {
    while handles.queue.sender().adoption_pending() {
        futures_lite::future::yield_now().await;
    }
}

/// Has whoever runs the session adopt `selection` once it settled, as the tab's loop asks it.
fn request_adoption(app: &mut App, handles: &AgentHandles, selection: AgentInput) {
    let queue = handles.queue.sender();
    if app.runtime_in_process {
        queue.request_adoption(selection);
    } else {
        app.adopt_on_host(queue.clone());
    }
}

/// The context of the session's main chat as the tab shows it, once the host's answer describes
/// the mode and model in force.
async fn shown_main_context(app: &mut App) -> Arc<ContextSnapshot> {
    loop {
        app.follow_session(SessionQuery::Context(ContextKey::Main));
        app.land_answers().await;
        if let Some(snapshot) = app.main_context_snapshot() {
            return snapshot;
        }
        futures_lite::future::yield_now().await;
    }
}

#[test]
fn a_settled_toggle_is_adopted_without_a_request() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app(true);
        in_force_build(&mut app, &handles);
        app.toggle_mode();
        let selection = app.unapplied_selection().expect("the toggle is pending");

        request_adoption(&mut app, &handles, selection);
        adopted(&handles).await;
        app.land_answers().await;
        app.sync_execution_mode();

        assert!(handles.execution_mode.load().is_planning());
        assert_eq!(app.state.applied_mode, super::Mode::Plan);
        assert!(
            app.unapplied_selection().is_none(),
            "{ADOPTION_LEFT_PENDING}"
        );
        let snapshot = if app.runtime_in_process {
            app.context_store
                .as_ref()
                .and_then(|store| store.latest(&caudra_agent::context::ContextKey::Main))
                .expect("adoption publishes the prepared context")
        } else {
            shown_main_context(&mut app).await
        };
        assert!(snapshot.mode.is_planning());
        assert_eq!(
            snapshot.model.spec,
            handles.effective_model_slot.load().model.spec()
        );
        assert!(requests.is_empty(), "{ADOPTION_SENT_A_REQUEST}");
    }));
}

#[test]
fn a_message_queued_behind_an_adoption_runs_in_its_own_mode() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app(true);
        in_force_build(&mut app, &handles);
        app.toggle_mode();
        handles
            .queue
            .sender()
            .request_adoption(app.unapplied_selection().expect("the toggle is pending"));
        app.toggle_mode();
        let SubmitOutcome::Started(actions) = app.submit_prompt(QueuedMessage {
            text: PARENT.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        }) else {
            panic!("parent prompt was not admitted");
        };
        enqueue(&app, &handles, actions);

        let request = requests.recv_async().await.unwrap();

        assert!(!handles.execution_mode.load().is_planning());
        request.reply.send(final_response()).unwrap();
        drain_main(&mut app, &handles).await;
    }));
}

const QUESTION_CALL: &str = "deferred-question";
const QUESTION_TEXT: &str = "Which backend should the cache use?";
const QUESTION_HEADER: &str = "Backend";
const QUESTION_PICK: &str = "SQLite";
const RECEIPT_REACHES_MODEL: &str = "the agent must get a receipt rather than wait";
const ANSWER_REACHES_MODEL: &str = "the user's answer must reach the agent it woke";
const NEXT_QUESTION_CALL: &str = "next-deferred-question";
const OTHER_CLIENT: &str = "browser";
const ANSWERED_ELSEWHERE_STAYED: &str =
    "a question another client answered must leave the dock to the next one";

/// Feeds the main agent's events to the app until its queue runs dry.
async fn drain_main(app: &mut App, handles: &AgentHandles) {
    loop {
        let envelope = handles.agent_rx.recv_async().await.unwrap();
        if envelope.run_id == app.run_id && matches!(envelope.event, AgentEvent::QueueDrained) {
            break;
        }
        app.update(Msg::Agent(Box::new(envelope)));
    }
}

const STALL_LIMITS: BacklogLimits = BacklogLimits {
    escalation: 2,
    ceiling: 4,
};
const HEALTHY_LOST_EVENTS: &str = "a reader beside the stalled tab must get every event";
const NOT_CUT: &str = "a tab stalled past its ceiling must be cut to a resync";

/// The main chat's rows once a tab on a session its runtime writes sent one prompt and its
/// answer came back, read event by event or, `stalled`, reloaded after the session cut the
/// tab at its ceiling. A reader beside the tab gets every event either way.
async fn one_exchange(stalled: bool) -> Vec<String> {
    let (mut app, mut handles, _history, requests, _tab) = live_app_with(false, |_| {}, |_| {});
    if stalled {
        handles.bound_with_cut(&STALL_LIMITS);
    }
    let healthy = handles.events.subscribe_envelopes();
    let SubmitOutcome::Started(actions) = app.submit_prompt(QueuedMessage {
        text: PARENT.into(),
        images: Vec::new(),
        mentions: Vec::new(),
        commits: Vec::new(),
        paste_ranges: Vec::new(),
    }) else {
        panic!("parent prompt was not admitted");
    };
    enqueue(&app, &handles, actions);
    let request = requests.recv_async().await.unwrap();
    let mut sequence = healthy.snapshot.sequence;
    let mut read_until = async |reached: fn(&AgentEvent) -> bool| loop {
        let event = healthy.recv_sequenced_async().await.unwrap();
        sequence += 1;
        assert_eq!(event.sequence, sequence, "{HEALTHY_LOST_EVENTS}");
        if event.envelope.run_id == app.run_id && reached(&event.envelope.event) {
            break;
        }
    };
    request
        .events
        .send(ProviderEvent::TextDelta { text: FINAL.into() })
        .unwrap();
    read_until(|event| matches!(event, AgentEvent::TextDelta { .. })).await;
    request.reply.send(final_response()).unwrap();
    read_until(|event| matches!(event, AgentEvent::QueueDrained)).await;
    if stalled {
        assert!(handles.agent_rx.resynced(), "{NOT_CUT}");
        let snapshot = handles.resubscribe();
        assert!(snapshot.sequence >= sequence);
        app.reload_after_cut(snapshot);
    } else {
        drain_main(&mut app, &handles).await;
    }
    let chat = &app.chats[0];
    (0..chat.message_count())
        .filter_map(|index| chat.message_at(index))
        .map(|message| message.text.clone())
        .collect()
}

#[test]
fn a_tab_cut_past_its_ceiling_reloads_the_transcript_it_would_have_read() {
    smol::block_on(bounded(async {
        let read = one_exchange(false).await;
        assert!(read.iter().any(|text| text == FINAL));
        assert_eq!(one_exchange(true).await, read);
    }));
}

const HOST_TURN_UNREAD: &str = "a tab reads the turn its session ran from what the session holds";

/// A tab whose session ran one turn, with the session's transcript after it.
async fn after_one_turn() -> (Box<App>, AgentHandles, Tab, Vec<HistoryItem>) {
    let (mut app, handles, _history, requests, tab) = live_app_with(false, |_| {}, |_| {});
    let SubmitOutcome::Started(actions) = app.submit_prompt(message(PARENT)) else {
        panic!("parent prompt was not admitted");
    };
    enqueue(&app, &handles, actions);
    let request = requests.recv_async().await.unwrap();
    request.reply.send(final_response()).unwrap();
    drain_main(&mut app, &handles).await;
    app.checkpoint();
    let held = tab
        .runtime_session_history(&handles)
        .load()
        .messages
        .to_vec();
    (app, handles, tab, held)
}

#[test]
fn the_rewind_picker_lists_the_turn_the_session_ran() {
    smol::block_on(bounded(async {
        let (mut app, _handles, _tab, _held) = after_one_turn().await;
        app.open_rewind_picker();
        assert!(app.rewind_picker.is_open(), "{HOST_TURN_UNREAD}");
    }));
}

#[test]
fn extract_reads_the_turn_the_session_ran() {
    smol::block_on(bounded(async {
        let (mut app, _handles, _tab, _held) = after_one_turn().await;
        let chat = ModelSlot {
            model: test_model(),
            provider: Arc::new(PendingProvider),
            home: None,
        };
        app.start_extract(caudra_providers::Timeouts::default(), &chat);
        assert!(app.extract.window().is_some(), "{HOST_TURN_UNREAD}");
    }));
}

#[test]
fn a_fork_at_an_item_the_session_ran_carries_it() {
    smol::block_on(bounded(async {
        let (mut app, _handles, _tab, held) = after_one_turn().await;
        let reply = held.last().expect(HOST_TURN_UNREAD).id;
        let forked = app
            .control_fork(Some(reply.into()), None)
            .expect(HOST_TURN_UNREAD);
        assert_eq!(
            forked.session.messages().last().map(|item| item.id),
            Some(reply)
        );
    }));
}

const RUNNING: &str = "Write the migration first.";
const WAITING: &str = "A prompt queued for the session's next turn.";
const STARTED_PROMPT_BATCHED: &str =
    "a prompt the tab started runs alone, ahead of the prompts waiting for the next turn";
const BOTH_UNQUEUED: &str = "the session must hold both prompts before the running run ends";

/// The texts of the prompts `request` carries.
fn prompted(request: &Request) -> Vec<&str> {
    request
        .messages
        .iter()
        .filter_map(Message::first_text_content)
        .filter(|text| [PARENT, WAITING].contains(text))
        .collect()
}

#[test]
fn a_prompt_the_tab_started_never_joins_the_prompts_waiting() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app_with(false, |_| {}, |_| {});
        let SubmitOutcome::Started(actions) = app.submit_prompt(message(RUNNING)) else {
            panic!("parent prompt was not admitted");
        };
        enqueue(&app, &handles, actions);
        let running = requests.recv_async().await.unwrap();
        app.queue.set_delivery(QueueDelivery::TogetherNextTurn);
        assert!(app.queue_and_notify(message(WAITING)));
        let started = Box::new(app.build_agent_input(&message(PARENT)));
        enqueue(&app, &handles, vec![Action::SendMessage(started)]);
        let held = runtime_queue(&handles);
        assert!(
            copy_holds(app.runtime_in_process, || {
                held.sender().len() == 2
                    && held.sender().delivery() == QueueDelivery::TogetherNextTurn
            })
            .await,
            "{BOTH_UNQUEUED}"
        );

        running.reply.send(final_response()).unwrap();
        let run_id = app.run_id;
        finish(&mut app, &handles, run_id).await;
        let started = requests.recv_async().await.unwrap();
        assert_eq!(prompted(&started), [PARENT], "{STARTED_PROMPT_BATCHED}");
        started.reply.send(final_response()).unwrap();
        read_until(&mut app, &handles, |envelope| {
            at_top_level(envelope) && matches!(envelope.event, AgentEvent::Done { .. })
        })
        .await;
        let_next_turn_go(&handles).await;
        let waiting = requests.recv_async().await.unwrap();
        assert_eq!(
            prompted(&waiting),
            [PARENT, WAITING],
            "{STARTED_PROMPT_BATCHED}"
        );
        waiting.reply.send(final_response()).unwrap();
        drain_main(&mut app, &handles).await;
    }));
}

const MAIL: &str = "A notification that wakes the session.";
const WOKEN: &str = "The answer to a run the session started on its own.";
const STEER: &str = "Check the migration before answering.";
const STEERED_CALL: &str = "steered-call";
const MISSING_TOOL: &str = "missing_tool";
const REPLACEMENT: &str = "Answer this instead.";
const QUEUED_BEHIND: &str = "A prompt queued behind the cancelled run.";
const LATE: &str = "An answer the cancelled run sent late.";
const AFTER_CANCEL: &str = "The prompt after the cancel.";
const RACED: &str = "An answer of the run a boundary opened beside.";
const NEXT_RUN_STOPPED: &str =
    "an Esc for a run the session ended already leaves the run it started next going";
const AFTER_BOUNDARY: &str = "The first answer after the boundary.";
const HOST_RUN_HIDDEN: &str = "a run the session starts on its own reaches the tab";
const HOST_RUN_UNBEGUN: &str =
    "a run the session starts on its own begins in the tab as a run the tab starts does";
const HOST_CLAIM_UNACCEPTED: &str =
    "a completion a run the session started took in is accepted once the session saved it";
const LATER_COMPLETION_LOST: &str =
    "a completion that settles during a woken run wakes the session once it took in the first";
const HELD_PROMPT_BLOCKED_WAKE: &str = "a prompt waiting for the tab to let its turn go runs after the wake that settles what holds it";
const UNPROMPTED_COMPLETION_IGNORED: &str =
    "a completion that settles before anyone prompted the tab wakes its session";
const OLDER_SAVE_CLEARED_NEWER: &str =
    "the tab saving an older revision of a run leaves the newer one owed to the next run";
const READ_COMPLETION_KEPT_SETTLING: &str =
    "a completion the session took in leaves nothing settling";
const PLAN_UNREAD: &str = "a run the session starts on its own reads the plan the tab plans in";
const SELECTION_UNAPPLIED: &str =
    "a run the session starts on its own thinks as the tab last selected";
const PLAN_TEXT: &str = "Ship the parser behind a feature flag.";
const REVISED_PLAN_TEXT: &str = "Ship the parser once the flag has soaked a week.";
const PLAN_READ_CALL: &str = "read-the-plan";
const PLAN_FILE: &str = "plan.md";
/// The plan tool reads only an owner-only plan file.
const PLAN_FILE_MODE: u32 = 0o600;
const SELECTED_THINKING: ThinkingConfig = ThinkingConfig::Budget(4_096);
/// What the session tells its agent of a settled review run.
const REVIEW_COMPLETION: &str = "finished with status";
const TURN_START: &str = "TurnStart";
const PROMPTED_RUN_BEGUN: &str =
    "a prompted run begins in the tab once, whether the tab or another controller prompted it";
const SETTLED_AT: i64 = 0;
const STEER_MISSED: &str = "a steer reaches the run it steers";
const INTERRUPT_UNAWAITED: &str = "an interrupt waits for the end of the run it cancels";
const LATE_SHOWN: &str = "what a cancelled run sends late is dropped";
const QUEUE_KEPT: &str = "cancelling a prompted run drops what is queued behind it";
const RACED_SHOWN: &str =
    "a run picked as a boundary opens keeps an id below it, and the tab drops what it says";
const AFTER_BOUNDARY_HIDDEN: &str = "the run after a boundary shows";
const TURN_GATE_UNHEARD: &str = "the session hears the tab's word on its next turn";

fn message(text: &str) -> QueuedMessage {
    QueuedMessage {
        text: text.into(),
        images: Vec::new(),
        mentions: Vec::new(),
        commits: Vec::new(),
        paste_ranges: Vec::new(),
    }
}

/// Submits `text` as the composer does: it starts a run on an idle tab, and waits in the
/// queue behind a running one.
fn submit(app: &mut App, handles: &AgentHandles, text: &str) {
    match app.submit_prompt(message(text)) {
        SubmitOutcome::Started(actions) => enqueue(app, handles, actions),
        SubmitOutcome::Queued(_) => {}
        _ => panic!("{text} was not admitted"),
    }
}

fn at_top_level(envelope: &Envelope) -> bool {
    envelope.subagent.is_none() && envelope.task.is_none() && envelope.workflow.is_none()
}

/// Reads the session's events into `app` until one `reached` returns true for, and returns
/// that one's run id.
async fn read_until(
    app: &mut App,
    handles: &AgentHandles,
    reached: impl Fn(&Envelope) -> bool,
) -> u64 {
    loop {
        let envelope = handles.agent_rx.recv_async().await.unwrap();
        let run_id = envelope.run_id;
        let done = reached(&envelope);
        app.update(Msg::Agent(Box::new(envelope)));
        if done {
            return run_id;
        }
    }
}

/// Streams `text` as `request`'s answer, and ends the turn on it once the session passed
/// it on. Returns the run it streamed in.
async fn answer(app: &mut App, handles: &AgentHandles, request: Request, text: &str) -> u64 {
    // The run before this one has finished, so a finish waiting now is never that run's.
    let _ = handles.queue.sender().run_finished().try_recv();
    request
        .events
        .send(ProviderEvent::TextDelta { text: text.into() })
        .unwrap();
    let run_id = read_until(app, handles, |envelope| {
        at_top_level(envelope) && matches!(envelope.event, AgentEvent::TextDelta { .. })
    })
    .await;
    request
        .reply
        .send(response(
            ContentBlock::Text { text: text.into() },
            StopReason::EndTurn,
        ))
        .unwrap();
    run_id
}

/// Reads the session's events into `app` until `run_id` ends, and settles the stop a cancel
/// started and lets the session's next turn go, and says whether a run nobody prompted may
/// start, as the tab's loop does once it read that far.
async fn finish(app: &mut App, handles: &AgentHandles, run_id: u64) {
    read_until_ended(app, handles, run_id).await;
    let_next_turn_go(handles).await;
    handles.allow_automatic_runs(app);
}

/// Lets the session's next turn go once the queue let go of the run that ended, as the tab's
/// loop says it again on `Wake::RunFinished`: the queue refuses it while that run still
/// processes. The loop held the turn while the run streamed, which a joined tab's host hears
/// only as a change. A run that let go already leaves its finish behind, which is taken here
/// so a later call never mistakes it for the finish of the run it waits on.
async fn let_next_turn_go(handles: &AgentHandles) {
    let sender = handles.queue.sender();
    // A finish clears `processing` and signals under the dispatch lock, and a claim that finds
    // nothing shows `processing` only while it holds the lock.
    let processing = {
        let _dispatch = sender.lock_dispatch();
        let processing = sender.is_processing();
        if !processing {
            let _ = sender.run_finished().try_recv();
        }
        processing
    };
    if processing {
        let _ = sender.run_finished().recv_async().await;
    }
    handles.allow_next_turn(false);
    handles.allow_next_turn(true);
}

/// Reads the session's events into `app` until `run_id` ends, and says how: `None` for an error.
async fn read_until_stopped(
    app: &mut App,
    handles: &AgentHandles,
    run_id: u64,
) -> Option<DoneReason> {
    loop {
        let envelope = handles.agent_rx.recv_async().await.unwrap();
        let stopped = match &envelope.event {
            _ if !at_top_level(&envelope) || envelope.run_id != run_id => None,
            AgentEvent::Done { reason, .. } => Some(Some(*reason)),
            AgentEvent::Error { .. } => Some(None),
            _ => None,
        };
        app.update(Msg::Agent(Box::new(envelope)));
        if let Some(stopped) = stopped {
            return stopped;
        }
    }
}

/// Reads the session's events into `app` until `run_id` ends.
async fn read_until_ended(app: &mut App, handles: &AgentHandles, run_id: u64) {
    read_until(app, handles, |envelope| {
        at_top_level(envelope)
            && envelope.run_id == run_id
            && matches!(
                envelope.event,
                AgentEvent::Done { .. } | AgentEvent::Error { .. }
            )
    })
    .await;
}

/// Reads the session's events into `app` until its queue drained after `run_id`, which the
/// session reports once it settled what that run delivered.
async fn read_until_drained(app: &mut App, handles: &AgentHandles, run_id: u64) {
    read_until(app, handles, |envelope| {
        envelope.run_id == run_id && matches!(envelope.event, AgentEvent::QueueDrained)
    })
    .await;
}

/// Starts the review workflow and fails its one agent, so the run settles owing the session
/// its completion. Returns the workflow run's id.
async fn settle_review(workflow: &WorkflowHandle, requests: &flume::Receiver<Request>) -> String {
    let WorkflowResponse::Started(run) = workflow
        .request(WorkflowRequest::Start(LaunchRequest {
            name: REVIEW_WORKFLOW.into(),
            args: json!({"scope": PARENT}),
            agent_budget: Some(WORKFLOW_BUDGET),
        }))
        .await
        .unwrap()
    else {
        panic!("workflow was not started");
    };
    let child = requests.recv_async().await.unwrap();
    child.reply.send(Err(AgentError::Channel)).unwrap();
    run.run_id
}

/// Reads the session's events into `app` until the workflow run `run_id` owes its completion.
async fn read_until_owed(app: &mut App, handles: &AgentHandles, run_id: &str) {
    read_until(app, handles, |envelope| {
        matches!(
            &envelope.event,
            AgentEvent::Workflow(event) if matches!(
                event.as_ref(),
                WorkflowEvent::Snapshot(run) if run.run_id == run_id && run.outbox_pending
            )
        )
    })
    .await;
}

fn shown(app: &mut App, text: &str) -> bool {
    let chat = &mut app.chats[0];
    chat.flush();
    (0..chat.message_count())
        .filter_map(|index| chat.message_at(index))
        .any(|message| message.text.contains(text))
}

fn mentions(request: &Request, text: &str) -> bool {
    request
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .any(|block| match block {
            ContentBlock::Text { text: said } => said.contains(text),
            ContentBlock::ToolResult { content, .. } => content.contains(text),
            _ => false,
        })
}

fn reminders(request: &Request) -> usize {
    request
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .filter(|block| matches!(block, ContentBlock::Text { text } if text.contains(NUDGE_OPEN)))
        .count()
}

/// A tab reopened on a turn Caudra shutting down cut off, resuming as `configured` says, once
/// it took what was cut off as the tab's loop does.
fn reopened(
    configured: ResumeInterrupted,
    background: bool,
) -> (Box<App>, AgentHandles, flume::Receiver<Request>, Tab) {
    reopened_holding(configured, background, Vec::new())
}

/// [`reopened`] with `held` restored as the prompts the tab holds back.
fn reopened_holding(
    configured: ResumeInterrupted,
    background: bool,
    held: Vec<StoredQueuedPrompt>,
) -> (Box<App>, AgentHandles, flume::Receiver<Request>, Tab) {
    let config = AgentConfig {
        resume_interrupted: configured,
        ..live_config()
    };
    let (mut app, handles, _history, requests, tab) = live_app_configured(
        false,
        config,
        |tab| tab.without_background = !background,
        |app| {
            let session = app.state.session_mut();
            session.updated_at = now_epoch();
            session.meta.open_run = Some(StoredOpenRun {
                started_at: 0,
                resume_attempts: 0,
                shut_down_at: Some(0),
            });
            session.meta.queued_messages = held;
            app.restore_resumed_session();
            app.storage_writer
                .save_sync(Arc::clone(&app.state.session))
                .unwrap();
        },
    );
    assert!(
        handles.restore_interruption(&mut app, configured, RESUME_MAX_AGE_HOURS),
        "{NOTHING_CUT_OFF}"
    );
    handles.allow_automatic_runs(&app);
    (app, handles, requests, tab)
}

#[test_case(true; "with_background_tasks")]
#[test_case(false; "without_background_tasks")]
fn a_reopened_tab_resumes_its_cut_off_turn_once_under_auto(background: bool) {
    smol::block_on(bounded(async {
        let (mut app, handles, requests, _tab) = reopened(ResumeInterrupted::Auto, background);

        let request = requests.recv_async().await.unwrap();
        let read = (reminders(&request), mentions(&request, RESUMED_HEADING));
        let resumed = answer(&mut app, &handles, request, WOKEN).await;
        let attempts = app
            .state
            .session
            .meta
            .open_run
            .as_ref()
            .map(|run| run.resume_attempts);
        finish(&mut app, &handles, resumed).await;
        submit(&mut app, &handles, PARENT);
        let next = requests.recv_async().await.unwrap();

        assert_eq!(read, (1, true), "{RESUMED_ONCE}");
        assert_eq!(attempts, Some(1), "{RESUMED_ONCE}");
        assert!(mentions(&next, PARENT), "{RESUMED_ONCE}");
        assert_eq!(reminders(&next), read.0, "{RESUMED_ONCE}");
    }));
}

/// Marks `app`'s session as one whose turn Caudra shutting down cut off, and saves it.
fn cut_off(app: &mut App) {
    let session = app.state.session_mut();
    session.updated_at = now_epoch();
    session.meta.open_run = Some(StoredOpenRun {
        started_at: 0,
        resume_attempts: 0,
        shut_down_at: Some(0),
    });
    app.restore_resumed_session();
    app.storage_writer
        .save_sync(Arc::clone(&app.state.session))
        .unwrap();
}

/// Where a session whose turn a restart cut off opens.
#[derive(Clone, Copy, Debug)]
enum ReopenedIn {
    /// A tab of its own, as `caudra -c` opens it.
    OwnTab,
    /// A blank tab that takes it up in place, as `/resume` right after a start does.
    BlankTab,
}

/// A tab reopened on a turn Caudra shutting down cut off, under `auto`, as the tab's loop
/// reopens it: the session picks the turn's resume before the tab attaches, and the tab reads
/// that run's start before it takes what was cut off. Returns the resumed run's request and
/// id.
async fn reopened_resuming(reopened_in: ReopenedIn) -> (Box<App>, AgentHandles, Request, u64, Tab) {
    let config = AgentConfig {
        resume_interrupted: ResumeInterrupted::Auto,
        ..live_config()
    };
    let in_own_tab = matches!(reopened_in, ReopenedIn::OwnTab);
    let (mut app, mut handles, _history, requests, tab) = live_app_configured(
        false,
        config.clone(),
        |tab| tab.without_background = true,
        |app| {
            if in_own_tab {
                cut_off(app);
            }
        },
    );
    if !in_own_tab {
        let interrupted = AppSession::new(&app.state.session.model, &app.state.session.cwd);
        let model = app.state.model.clone();
        handles.quiesce();
        app.apply_loaded_session(interrupted, &model).unwrap();
        cut_off(&mut app);
        let open = attaching(app_session(&app), lease(&app), &app);
        let params = tab.params(&app, config, Arc::clone(handles.path_locks()));
        handles
            .open_session(&tab.opener, open, params, &mut app)
            .unwrap();
    }
    let request = requests.recv_async().await.unwrap();
    request
        .events
        .send(ProviderEvent::TextDelta { text: WOKEN.into() })
        .unwrap();
    let resumed = read_until(&mut app, &handles, |envelope| {
        at_top_level(envelope) && matches!(envelope.event, AgentEvent::TextDelta { .. })
    })
    .await;
    assert!(
        handles.restore_interruption(&mut app, ResumeInterrupted::Auto, RESUME_MAX_AGE_HOURS),
        "{NOTHING_CUT_OFF}"
    );
    (app, handles, request, resumed, tab)
}

const NOTHING_CUT_OFF: &str = "a reopened session hands its tab what was cut off";
const ONE_NOTICE: &str =
    "a turn the session resumed on its own shows no second interruption to continue";
const RESUMED_TURN_UNSTOPPED: &str = "Esc stops a turn the session resumed on its own";
const RESUMED_TURN_HIDDEN: &str = "a turn the session resumed on its own shows in the transcript";

#[test_case(ReopenedIn::OwnTab; "in_its_own_tab")]
#[test_case(ReopenedIn::BlankTab; "in_a_blank_tab")]
fn a_turn_the_session_resumed_reaches_the_transcript(reopened_in: ReopenedIn) {
    smol::block_on(bounded(async {
        let (mut app, handles, request, resumed, _tab) = reopened_resuming(reopened_in).await;
        request
            .reply
            .send(response(
                ContentBlock::Text { text: WOKEN.into() },
                StopReason::EndTurn,
            ))
            .unwrap();
        read_until_ended(&mut app, &handles, resumed).await;

        assert!(shown(&mut app, WOKEN), "{RESUMED_TURN_HIDDEN}");
    }));
}

#[test_case(ReopenedIn::OwnTab; "in_its_own_tab")]
#[test_case(ReopenedIn::BlankTab; "in_a_blank_tab")]
fn a_turn_the_session_resumed_leaves_nothing_to_continue(reopened_in: ReopenedIn) {
    smol::block_on(bounded(async {
        let (mut app, _handles, _request, _resumed, _tab) = reopened_resuming(reopened_in).await;

        assert!(!shown(&mut app, INTERRUPTED_NOTICE), "{ONE_NOTICE}");
        assert!(app.interrupted.is_none(), "{ONE_NOTICE}");
    }));
}

#[test_case(ReopenedIn::OwnTab; "in_its_own_tab")]
#[test_case(ReopenedIn::BlankTab; "in_a_blank_tab")]
fn esc_stops_a_turn_the_session_resumed(reopened_in: ReopenedIn) {
    smol::block_on(bounded(async {
        let (mut app, handles, _request, resumed, _tab) = reopened_resuming(reopened_in).await;

        for action in app.handle_cancel() {
            let Action::CancelAgent { run_id } = action else {
                panic!("{RESUMED_TURN_UNSTOPPED}");
            };
            assert_eq!(run_id, resumed, "{RESUMED_TURN_UNSTOPPED}");
            handles
                .run_command(AgentCommand::Cancel { run_id })
                .unwrap();
        }

        if app.runtime_in_process {
            assert!(handles.cancels.draining(), "{RESUMED_TURN_UNSTOPPED}");
        }
        let stopped = read_until_stopped(&mut app, &handles, resumed).await;

        assert_eq!(
            stopped,
            Some(DoneReason::Cancelled),
            "{RESUMED_TURN_UNSTOPPED}"
        );
    }));
}

/// The next `/reload` after Esc stopped a turn the session resumed on its own: the tab
/// closes its session as exit does, and the session stops rather than outlasting the stop.
#[test]
fn a_reload_after_esc_on_a_resumed_turn_stops_the_session() {
    smol::block_on(bounded(async {
        let (mut app, handles, _request, _resumed, _tab) =
            reopened_resuming(ReopenedIn::OwnTab).await;
        for action in app.handle_cancel() {
            if let Action::CancelAgent { run_id } = action {
                handles
                    .run_command(AgentCommand::Cancel { run_id })
                    .unwrap();
            }
        }

        app.prepare_shutdown();
        let (closing, _fence, _events) = handles.into_task_and_events();
        closing.await;
    }));
}

#[test]
fn held_prompts_leave_the_resume_to_the_session() {
    smol::block_on(bounded(async {
        let held = StoredQueuedPrompt {
            text: CHILD.into(),
            mode: None,
            images: Vec::new(),
            paste_ranges: Vec::new(),
        };
        let (app, _handles, requests, _tab) =
            reopened_holding(ResumeInterrupted::Auto, true, vec![held]);

        let request = requests.recv_async().await.unwrap();

        assert_eq!(app.queue.held_prompts().count(), 1, "{HELD_LEAVES_RESUME}");
        assert!(mentions(&request, RESUMED_HEADING), "{HELD_LEAVES_RESUME}");
        assert!(!mentions(&request, CHILD), "{HELD_LEAVES_RESUME}");
    }));
}

const LISTED_ONCE: &str =
    "a resumed session lists each held prompt once, in the tab and to controllers";
const SENT_FROM_THE_TAB: &str = "a prompt another controller holds is sent from the tab's panel";

fn held_rows(app: &App, handles: &AgentHandles) -> (usize, usize) {
    let panel = app
        .queue
        .panel_entries()
        .iter()
        .filter(|entry| entry.held)
        .count();
    let listed = handles
        .queue
        .listing()
        .entries
        .iter()
        .filter(|entry| entry.lane == QueueLane::Held)
        .count();
    (panel, listed)
}

#[test]
fn a_resumed_session_lists_each_held_prompt_once() {
    let (mut app, handles, _history, _requests, _tab) = live_app_with(
        false,
        |_| {},
        |app| {
            app.state.session_mut().meta.held_queued_messages = vec![StoredQueuedPrompt {
                text: CHILD.into(),
                mode: None,
                images: Vec::new(),
                paste_ranges: Vec::new(),
            }];
            app.storage_writer
                .save_sync(Arc::clone(&app.state.session))
                .unwrap();
        },
    );

    app.restore_resumed_session();

    assert_eq!(held_rows(&app, &handles), (1, 1), "{LISTED_ONCE}");
}

/// Holds the prompt `id` in the tab's runtime as another controller does.
async fn controller_hold(app: &App, id: QueueItemId) -> bool {
    let (reply, answer) = ControlReply::channel();
    app.session_runtime
        .as_ref()
        .unwrap()
        .request(
            SessionCommand::Queue(QueueRequest::Hold {
                id,
                expected_revision: None,
                reply,
            })
            .into(),
        )
        .unwrap();
    answer.recv_async().await.unwrap().unwrap()
}

#[test]
fn a_held_prompt_another_controller_holds_can_be_sent_from_the_tab() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app(false);
        submit(&mut app, &handles, PARENT);
        let first = requests.recv_async().await.unwrap();
        let QueueOutcome::Queued(receipt) = controller_prompt(&app, CHILD).await else {
            panic!("{SENT_FROM_THE_TAB}");
        };
        assert!(
            controller_hold(&app, receipt.id).await,
            "{SENT_FROM_THE_TAB}"
        );
        let run_id = answer(&mut app, &handles, first, WOKEN).await;
        finish(&mut app, &handles, run_id).await;
        assert_eq!(held_rows(&app, &handles), (1, 1), "{SENT_FROM_THE_TAB}");

        super::queue_menu_action(&mut app, QueueActionKind::Send);

        assert_eq!(held_rows(&app, &handles), (0, 0), "{SENT_FROM_THE_TAB}");
        let sent = requests.recv_async().await.unwrap();
        assert!(mentions(&sent, CHILD), "{SENT_FROM_THE_TAB}");
    }));
}

#[test]
fn under_ask_continue_resumes_the_cut_off_turn_reading_one_reminder() {
    smol::block_on(bounded(async {
        let (mut app, handles, requests, _tab) = reopened(ResumeInterrupted::Ask, true);

        let actions = app.continue_run();
        enqueue(&app, &handles, actions);
        let request = requests.recv_async().await.unwrap();

        assert_eq!(reminders(&request), 1, "{ONE_REMINDER}");
        assert!(mentions(&request, RESUMED_HEADING), "{ONE_REMINDER}");
    }));
}

#[test]
fn under_off_the_next_prompt_reads_one_reminder() {
    smol::block_on(bounded(async {
        let (mut app, handles, requests, _tab) = reopened(ResumeInterrupted::Off, true);

        submit(&mut app, &handles, PARENT);
        let request = requests.recv_async().await.unwrap();

        assert!(mentions(&request, PARENT), "{ONE_REMINDER}");
        assert_eq!(reminders(&request), 1, "{ONE_REMINDER}");
    }));
}

const KICKOFF_MODE_LOST: &str =
    "a goal set while busy kicks off in the mode and plan the tab selected";
const KICKOFF_UNSHOWN: &str = "a goal's kickoff shows as the prompt it stands for, once";
const CHECKIN_MISSED: &str = "a goal owed a check-in checks in once in the mode in force";
const AUTOPILOT_CHECKIN_MISCOUNTED: &str =
    "a reopened engagement checks in once, as one autopilot continuation";

/// Drafts `app`'s plan in an owner-only file under its session's directory.
fn draft_plan(app: &mut App) {
    let path = Path::new(&app.state.session.cwd).join(PLAN_FILE);
    fs::write(&path, PLAN_TEXT).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(PLAN_FILE_MODE)).unwrap();
    app.state.plan = PlanState::Drafting(path);
}

/// [`live_app_with`] on a tab that drafted its plan once it showed the session: a joined tab
/// keeps no plan it drafted before it joined, and plans in its host's.
fn live_app_drafting(
    show_reminders: bool,
) -> (
    Box<App>,
    AgentHandles,
    Option<SubagentHistoryStore>,
    flume::Receiver<Request>,
    Tab,
) {
    let mut opened = live_app_with(show_reminders, |_| {}, |_| {});
    draft_plan(&mut opened.0);
    opened
}

/// Drafts `app`'s plan in a session that records plan mode, as one the person left in plan.
fn plan_mode(app: &mut App) {
    draft_plan(app);
    app.state.session_mut().meta.mode = Some(StoredMode::Plan);
    app.state.mode = super::Mode::Plan;
    app.state.applied_mode = super::Mode::Plan;
}

fn user_rows(app: &mut App, text: &str) -> usize {
    let chat = &mut app.chats[0];
    chat.flush();
    (0..chat.message_count())
        .filter_map(|index| chat.message_at(index))
        .filter(|message| message.role == DisplayRole::User && message.text == text)
        .count()
}

#[test_case(false; "build")]
#[test_case(true; "plan")]
fn a_goal_set_while_busy_kicks_off_once_in_the_tabs_mode(planning: bool) {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = if planning {
            live_app_with(false, |_| {}, plan_mode)
        } else {
            live_app_drafting(false)
        };
        submit(&mut app, &handles, PARENT);
        let request = requests.recv_async().await.unwrap();
        app.run_cmdline(&format!("/goal {GOAL_CONDITION}"), 0)
            .unwrap();
        assert!(
            copy_holds(app.runtime_in_process, || app.state.goal.kickoff_pending()).await,
            "{GOAL_NOT_QUEUED}"
        );
        let prompted = answer(&mut app, &handles, request, FINAL).await;
        finish(&mut app, &handles, prompted).await;

        let kickoff = requests.recv_async().await.unwrap();
        let drafted_planning = executes_in(&app, &handles, planning).await;
        let preamble = caudra_agent::goal_kickoff_message(GOAL_CONDITION);
        let read = (
            mentions(&kickoff, GOAL_CONDITION),
            mentions(&kickoff, &preamble),
        );
        let kickoff = read_plan(kickoff, &requests).await;
        let plan_read = mentions(&kickoff, PLAN_TEXT);
        answer(&mut app, &handles, kickoff, WOKEN).await;

        assert!(drafted_planning, "{KICKOFF_MODE_LOST}");
        assert!(plan_read, "{KICKOFF_MODE_LOST}");
        assert_eq!(read, (true, true), "{GOAL_KICKS_OFF_ONCE}");
        assert!(!app.state.goal.kickoff_pending(), "{GOAL_KICKS_OFF_ONCE}");
        assert!(!app.goal_checkin_due(), "{GOAL_KICKS_OFF_ONCE}");
        assert_eq!(user_rows(&mut app, GOAL_CONDITION), 1, "{KICKOFF_UNSHOWN}");
    }));
}

#[test]
fn a_deferred_goal_checks_in_once_the_tabs_work_settles() {
    smol::block_on(bounded(async {
        let (app, handles, history, requests, tab) = live_app(false);
        pursue(&app, &tab, GOAL_CONDITION).await;
        let Fixture {
            mut app,
            handles,
            requests,
            child: _child,
            tab,
            ..
        } = Fixture::launched(app, handles, history, requests, tab).await;
        assert!(app.goal_checkin_due(), "{CHECKIN_MISSED}");

        tab.runtime_tasks(&handles).unwrap().stop().await.unwrap();
        let_next_turn_go(&handles).await;
        handles.allow_automatic_runs(&app);
        let request = requests.recv_async().await.unwrap();
        let checkin = caudra_agent::goal_checkin_message(GOAL_CONDITION);
        let read = mentions(&request, &checkin);
        answer(&mut app, &handles, request, WOKEN).await;

        assert!(read, "{CHECKIN_MISSED}");
        assert!(!app.goal_checkin_due(), "{CHECKIN_MISSED}");
    }));
}

#[test]
fn a_reopened_goal_whose_wait_is_over_checks_in_in_the_tabs_mode() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app_with(
            false,
            |_| {},
            |app| {
                plan_mode(app);
                app.state.session_mut().meta.active_goal = Some(Box::new(StoredActiveGoal {
                    goal: 1,
                    set_at_ms: 0,
                    condition: GOAL_CONDITION.into(),
                    evaluations: 1,
                    elapsed_ms: 0,
                    usage: StoredTokenUsage::default(),
                    last_verdict: Some(StoredGoalVerdict::NotMet),
                    last_reason: None,
                    wait: Some(StoredGoalWait {
                        attempt: 1,
                        until_ms: 0,
                    }),
                    kickoff_pending: false,
                    stalled: false,
                }));
            },
        );
        assert!(app.goal_checkin_due(), "{CHECKIN_MISSED}");

        handles.allow_automatic_runs(&app);
        let request = requests.recv_async().await.unwrap();
        let planning = handles.execution_mode.load().is_planning();
        let waited = caudra_agent::goal_wait_message(GOAL_CONDITION);
        let read = mentions(&request, &waited);
        answer(&mut app, &handles, request, WOKEN).await;

        assert!(read, "{CHECKIN_MISSED}");
        assert!(planning, "{CHECKIN_MISSED}");
        assert!(!app.goal_checkin_due(), "{CHECKIN_MISSED}");
        assert!(app.state.goal.wait().is_none(), "{CHECKIN_MISSED}");
    }));
}

const HANDED_OFF_PLAN_READ: &str =
    "a run nobody prompted after a Clear-and-Implement must plan in no plan";
const GUIDANCE_PLAN_LOST: &str =
    "guidance after a Clear-and-Implement names the plan the tab's last prompt named";
const CONTINUATION_PLAN_LOST: &str =
    "a task continued after a Clear-and-Implement reads the plan the tab's last prompt named";
const GUIDANCE: &str = "Check the parser's error path too.";
const PROMPTED_PLAN_UNREAD: &str =
    "a run nobody prompted plans in the plan the tab's last prompt named";
const REMOTE_PICK_MOVED_PLAN: &str =
    "a controller's set_mode on a published tab leaves the plan unprompted runs plan in";
const OPENED_PLAN_UNREAD: &str =
    "a run nobody prompted in a reopened tab reads the plan the tab opened on";

/// Owes the goal of the session `app` shows a check-in: a goal whose wait is over, as a
/// reopened tab finds it, in whoever runs the session.
fn owe_a_checkin(app: &App, tab: &Tab) {
    let mut meta = app.state.session.meta.clone();
    meta.active_goal = Some(Box::new(StoredActiveGoal {
        goal: 1,
        set_at_ms: 0,
        condition: GOAL_CONDITION.into(),
        evaluations: 1,
        elapsed_ms: 0,
        usage: StoredTokenUsage::default(),
        last_verdict: Some(StoredGoalVerdict::NotMet),
        last_reason: None,
        wait: Some(StoredGoalWait {
            attempt: 1,
            until_ms: 0,
        }),
        kickoff_pending: false,
        stalled: false,
    }));
    tab.runtime_goal(app).adopt(&GoalHandle::from_meta(&meta));
}

/// Puts the mode pick the tab holds in force, as its loop commits it before what it sends next.
async fn commit_mode_pick(app: &mut App) {
    app.commit_mode_pick();
    for landing in app.take_pending_answers() {
        landing.await(app);
    }
}

/// Hands the tab's plan to a session of its own, as a Clear-and-Implement does, and puts the
/// pick that leaves the tab in force.
async fn hand_off_plan(app: &mut App) {
    app.consume_plan();
    commit_mode_pick(app).await;
}

/// Picks `mode` as the person does, and puts the pick in force.
async fn pick_mode(app: &mut App, mode: super::Mode) {
    app.select_mode(mode);
    commit_mode_pick(app).await;
}

/// Enters plan as the person does, in a plan the tab allocates, and puts the pick in force.
async fn enter_picked_plan(app: &mut App) {
    app.select_mode(super::Mode::Plan);
    app.enter_plan();
    commit_mode_pick(app).await;
}

/// Runs a prompt that names the tab's drafted plan to its end, without letting a run nobody
/// prompted go: the tab holds those while the prompt runs, as its loop tells the session.
async fn prompt_in_the_plan(
    app: &mut App,
    handles: &AgentHandles,
    requests: &flume::Receiver<Request>,
) {
    submit(app, handles, PARENT);
    handles.allow_automatic_runs(app);
    let request = requests.recv_async().await.unwrap();
    let prompted = answer(app, handles, request, FINAL).await;
    read_until_ended(app, handles, prompted).await;
    let_next_turn_go(handles).await;
}

#[test]
fn a_goal_checkin_after_a_plan_handoff_plans_in_no_plan() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, tab) = live_app_drafting(false);
        prompt_in_the_plan(&mut app, &handles, &requests).await;
        hand_off_plan(&mut app).await;
        owe_a_checkin(&app, &tab);

        handles.allow_automatic_runs(&app);
        let request = requests.recv_async().await.unwrap();
        let checkin = mentions(&request, &caudra_agent::goal_wait_message(GOAL_CONDITION));
        let request = read_plan(request, &requests).await;
        let read = mentions(&request, PLAN_TEXT);
        answer(&mut app, &handles, request, WOKEN).await;

        assert!(checkin, "{CHECKIN_MISSED}");
        assert!(!read, "{HANDED_OFF_PLAN_READ}");
    }));
}

#[test]
fn guidance_after_a_plan_handoff_names_the_last_prompted_plan() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, tab) = live_app_drafting(false);
        let drafted = app.state.plan.target();
        prompt_in_the_plan(&mut app, &handles, &requests).await;
        hand_off_plan(&mut app).await;
        let (steer, _steered) = caudra_agent::steering_queue();
        tab.runtime_events(&handles)
            .publish(Envelope {
                event: AgentEvent::TextDelta { text: CHILD.into() },
                subagent: Some(SubagentInfo {
                    steer_tx: Some(steer.clone()),
                    ..subagent_info(TASK, TASK)
                }),
                run_id: 0,
                task: None,
                workflow: None,
            })
            .unwrap();

        let (reply, receipt) = ControlReply::channel();
        app.session_runtime
            .as_ref()
            .unwrap()
            .request(
                SessionCommand::GuideTask {
                    task_id: TASK.into(),
                    message: message(GUIDANCE),
                    interrupt: false,
                    reply,
                }
                .into(),
            )
            .unwrap();
        let state = receipt.recv_async().await.unwrap().unwrap().state;
        let guided: Vec<_> = steer
            .drain()
            .into_iter()
            .map(|(_, input)| input.plan)
            .collect();

        assert!(matches!(state, TaskGuideState::LiveSubagent));
        assert!(drafted.is_some());
        assert_eq!(guided, vec![drafted], "{GUIDANCE_PLAN_LOST}");
    }));
}

#[test]
fn a_task_continued_after_a_plan_handoff_reads_the_last_prompted_plan() {
    smol::block_on(bounded(async {
        let (app, handles, history, requests, tab) = live_app_drafting(true);
        let mut fixture = Fixture::launched(app, handles, history, requests, tab).await;
        let task = fixture.fail_child().await;
        hand_off_plan(&mut fixture.app).await;

        let (reply, receipt) = ControlReply::channel();
        fixture
            .app
            .session_runtime
            .as_ref()
            .unwrap()
            .request(
                SessionCommand::GuideTask {
                    task_id: task.task_id.clone(),
                    message: message(RETRY_TASK),
                    interrupt: false,
                    reply,
                }
                .into(),
            )
            .unwrap();
        let state = receipt.recv_async().await.unwrap().unwrap().state;
        let request = fixture.requests.recv_async().await.unwrap();
        let request = read_plan(request, &fixture.requests).await;
        let read = mentions(&request, PLAN_TEXT);
        request.reply.send(final_response()).unwrap();

        assert!(matches!(state, TaskGuideState::Continuing { .. }));
        assert!(read, "{CONTINUATION_PLAN_LOST}");
        fixture.close().await;
    }));
}

#[test]
fn a_goal_checkin_after_the_tab_prompts_in_a_plan_again_plans_in_it() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, tab) = live_app_drafting(false);
        prompt_in_the_plan(&mut app, &handles, &requests).await;
        hand_off_plan(&mut app).await;
        draft_plan(&mut app);
        prompt_in_the_plan(&mut app, &handles, &requests).await;
        owe_a_checkin(&app, &tab);

        handles.allow_automatic_runs(&app);
        let request = requests.recv_async().await.unwrap();
        let checkin = mentions(&request, &caudra_agent::goal_wait_message(GOAL_CONDITION));
        let request = read_plan(request, &requests).await;
        let read = mentions(&request, PLAN_TEXT);
        answer(&mut app, &handles, request, WOKEN).await;

        assert!(checkin, "{CHECKIN_MISSED}");
        assert!(read, "{PROMPTED_PLAN_UNREAD}");
    }));
}

/// Has the tab's runtime select `mode`, in `plan` if it names one and on the model `model`
/// names, and shows what it selected.
async fn select_mode_in(
    app: &mut App,
    handles: &AgentHandles,
    mode: StoredMode,
    plan: Option<PlanTarget>,
    model: ModeModel,
) {
    let (reply, receipt) = ControlReply::channel();
    handles.forward(SessionCommand::SetMode {
        mode,
        plan,
        model,
        reply,
    });
    let selected = receipt.recv_async().await.unwrap().unwrap();
    app.adopt_mode_selected(&selected.mode);
}

#[test]
fn a_controllers_set_mode_on_a_published_tab_keeps_the_plan_unprompted_runs_plan_in() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, tab) = live_app_drafting(false);
        prompt_in_the_plan(&mut app, &handles, &requests).await;
        select_mode_in(
            &mut app,
            &handles,
            StoredMode::Plan,
            None,
            ModeModel::Remembered,
        )
        .await;
        owe_a_checkin(&app, &tab);

        handles.allow_automatic_runs(&app);
        let request = requests.recv_async().await.unwrap();
        let checkin = mentions(&request, &caudra_agent::goal_wait_message(GOAL_CONDITION));
        let request = read_plan(request, &requests).await;
        let read = mentions(&request, PLAN_TEXT);
        answer(&mut app, &handles, request, WOKEN).await;

        assert!(checkin, "{CHECKIN_MISSED}");
        assert!(read, "{REMOTE_PICK_MOVED_PLAN}");
    }));
}

#[test]
fn a_run_nobody_prompted_in_a_reopened_tab_reads_the_plan_it_opened_on() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app_with(
            false,
            |_| {},
            |app| {
                draft_plan(app);
                let path = app
                    .state
                    .plan
                    .path()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                let meta = &mut app.state.session_mut().meta;
                meta.plan_path = Some(path);
                meta.plan_target = None;
            },
        );

        handles.allow_automatic_runs(&app);
        SessionMailbox::notify(app.state.session.id, MAIL.into(), true).unwrap();
        let request = requests.recv_async().await.unwrap();
        let request = read_plan(request, &requests).await;
        let read = mentions(&request, PLAN_TEXT);
        answer(&mut app, &handles, request, WOKEN).await;

        assert!(read, "{OPENED_PLAN_UNREAD}");
    }));
}

#[test]
fn a_reopened_engagement_checks_in_once_as_autopilot() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app_with(
            false,
            |_| {},
            |app| {
                app.restore_autopilot(AutopilotConfig::default());
                app.state.goal.set(GOAL_CONDITION).unwrap();
                app.engage_autopilot(true);
                app.checkpoint_with(Duration::ZERO);
            },
        );
        let automations = LinkedAutomations::idle(&mut app);
        app.pause_automations();

        handles.allow_automatic_runs(&app);
        let request = requests.recv_async().await.unwrap();
        let checkin = caudra_agent::goal_checkin_message(GOAL_CONDITION);
        let read = mentions(&request, &checkin);
        answer(&mut app, &handles, request, WOKEN).await;
        let pause = automations.state().session.controls.pause.clone();
        automations.stop();

        assert!(read, "{AUTOPILOT_CHECKIN_MISCOUNTED}");
        assert_eq!(
            app.state.autopilot.stored().unwrap().continuations,
            1,
            "{AUTOPILOT_CHECKIN_MISCOUNTED}"
        );
        assert_eq!(
            pause.map(|latch| latch.source),
            Some(PauseSource::User),
            "{AUTOPILOT_CHECKIN_MISCOUNTED}"
        );
    }));
}

const PLAN_WRITE_CALL: &str = "write-the-plan";
const PLAN_READY: &str = "The plan is written. Shall I implement it?";
const IMPLEMENT_VERDICT: &str = r#"{"action":"implement","reason":"the plan covers it"}"#;
const IMPLEMENTED_AS_HELD: &str = "the plan autopilot chose runs once in build mode, as the tab holds it, and the tab leaves plan mode with it";
const REPLAN: &str = "Plan the follow-up.";
const REPLAN_IN_BUILD: &str = "a prompt from plan mode after an implement run plans";

fn shows_plan(app: &mut App, content: &str) -> bool {
    let chat = &mut app.chats[0];
    chat.flush();
    (0..chat.message_count())
        .filter_map(|index| chat.message_at(index))
        .any(|message| message.role == DisplayRole::Assistant && message.text == content)
}

/// The plan the tab holds is what autopilot implements: an edit the user saved after the
/// agent wrote it is in the implement run's opening.
#[test]
fn autopilot_implements_the_plan_as_the_tab_holds_it() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app_with(
            false,
            |_| {},
            |app| {
                plan_mode(app);
                app.restore_autopilot(AutopilotConfig::default());
                app.engage_autopilot(false);
            },
        );
        submit(&mut app, &handles, PARENT);
        requests
            .recv_async()
            .await
            .unwrap()
            .reply
            .send(response(
                ContentBlock::ToolUse {
                    id: PLAN_WRITE_CALL.into(),
                    name: caudra_agent::tools::native::plan::NAME.into(),
                    input: json!({"action": "write", "content": PLAN_TEXT}),
                    thought_signature: None,
                },
                StopReason::ToolUse,
            ))
            .unwrap();
        let request = requests.recv_async().await.unwrap();
        fs::write(app.state.plan.path().unwrap(), REVISED_PLAN_TEXT).unwrap();
        let planned = answer(&mut app, &handles, request, PLAN_READY).await;
        requests
            .recv_async()
            .await
            .unwrap()
            .reply
            .send(response(
                ContentBlock::Text {
                    text: IMPLEMENT_VERDICT.into(),
                },
                StopReason::EndTurn,
            ))
            .unwrap();
        finish(&mut app, &handles, planned).await;

        let implement = requests.recv_async().await.unwrap();
        let built = executes_in(&app, &handles, false).await;
        let openings: Vec<_> = implement
            .messages
            .iter()
            .filter(|message| {
                message
                    .autopilot_event
                    .as_ref()
                    .is_some_and(|origin| origin.kind == AutopilotMessageKind::Implement)
            })
            .filter_map(Message::first_text_content)
            .map(str::to_owned)
            .collect();
        let implemented = answer(&mut app, &handles, implement, WOKEN).await;
        finish(&mut app, &handles, implemented).await;
        let implemented_mode = app.state.mode;
        let plan_row = shows_plan(&mut app, REVISED_PLAN_TEXT);
        pick_mode(&mut app, super::Mode::Plan).await;
        submit(&mut app, &handles, REPLAN);
        requests.recv_async().await.unwrap();
        let replanning = executes_in(&app, &handles, true).await;

        let [opening] = &openings[..] else {
            panic!("{IMPLEMENTED_AS_HELD}: {openings:?}");
        };
        assert!(opening.contains(REVISED_PLAN_TEXT), "{IMPLEMENTED_AS_HELD}");
        assert!(built, "{IMPLEMENTED_AS_HELD}");
        assert_eq!(
            implemented_mode,
            super::Mode::Build,
            "{IMPLEMENTED_AS_HELD}"
        );
        assert!(plan_row, "{IMPLEMENTED_AS_HELD}");
        assert!(replanning, "{REPLAN_IN_BUILD}");
        assert_eq!(
            app.state.autopilot.stored().unwrap().continuations,
            1,
            "{IMPLEMENTED_AS_HELD}"
        );
    }));
}

#[test]
fn a_run_the_session_starts_on_its_own_reaches_the_tab() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app_with(false, |_| {}, |_| {});
        submit(&mut app, &handles, PARENT);
        let request = requests.recv_async().await.unwrap();
        let prompted = answer(&mut app, &handles, request, FINAL).await;
        finish(&mut app, &handles, prompted).await;

        SessionMailbox::notify(app.state.session.id, MAIL.into(), true).unwrap();
        let request = requests.recv_async().await.unwrap();
        let woken = answer(&mut app, &handles, request, WOKEN).await;
        finish(&mut app, &handles, woken).await;

        assert!(woken > prompted, "{HOST_RUN_HIDDEN}");
        assert!(shown(&mut app, WOKEN), "{HOST_RUN_HIDDEN}");
    }));
}

#[test]
fn a_run_the_session_starts_on_its_own_begins_in_the_tab() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app_with(false, |_| {}, |_| {});
        let automations = LinkedAutomations::idle(&mut app);
        let (lua, probe) = caudra_lua::test_support::probed_event_handle();
        app.lua_event_handle = lua;
        app.goal_deferred = true;
        app.autopilot_checkin_due = true;

        SessionMailbox::notify(app.state.session.id, MAIL.into(), true).unwrap();
        let request = requests.recv_async().await.unwrap();
        let woken = answer(&mut app, &handles, request, WOKEN).await;
        let begun = (
            app.status.clone(),
            app.state.session.meta.open_run.is_some(),
            app.goal_deferred || app.autopilot_checkin_due,
        );
        let turn_started =
            iter::from_fn(|| probe.try_recv_autocmd()).any(|(event, _)| event == TURN_START);
        let started_by = app
            .session_automations()
            .and_then(|linked| linked.signals(|signals| signals.busy.settle(SETTLED_AT)))
            .map(|idle| idle.started_by);
        finish(&mut app, &handles, woken).await;
        automations.stop();

        assert_eq!(
            begun,
            (Status::Streaming, true, false),
            "{HOST_RUN_UNBEGUN}"
        );
        assert!(turn_started, "{HOST_RUN_UNBEGUN}");
        assert_eq!(started_by, Some(StartedBy::Mailbox), "{HOST_RUN_UNBEGUN}");
    }));
}

#[test_case(false ; "the_tab")]
#[test_case(true ; "another_controller")]
fn a_prompted_run_begins_in_the_tab_once_whoever_prompts_it(by_controller: bool) {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app_with(false, |_| {}, |_| {});
        let (lua, probe) = caudra_lua::test_support::probed_event_handle();
        app.lua_event_handle = lua;

        if by_controller {
            controller_prompt(&app, PARENT).await;
        } else {
            submit(&mut app, &handles, PARENT);
        }
        let request = requests.recv_async().await.unwrap();
        let prompted = answer(&mut app, &handles, request, FINAL).await;
        let begun = (
            app.status.clone(),
            app.state.session.meta.open_run.is_some(),
        );
        let turn_starts = iter::from_fn(|| probe.try_recv_autocmd())
            .filter(|(event, _)| event == TURN_START)
            .count();
        finish(&mut app, &handles, prompted).await;

        assert_eq!(begun, (Status::Streaming, true), "{PROMPTED_RUN_BEGUN}");
        assert_eq!(turn_starts, 1, "{PROMPTED_RUN_BEGUN}");
    }));
}

#[test]
fn a_completion_a_run_the_session_started_took_in_is_accepted_once_saved() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, tab) = live_app_with(false, |_| {}, |_| {});
        submit(&mut app, &handles, PARENT);
        let request = requests.recv_async().await.unwrap();
        let prompted = answer(&mut app, &handles, request, FINAL).await;
        finish(&mut app, &handles, prompted).await;
        let workflow = tab.runtime_workflow(&handles).unwrap();
        settle_review(&workflow, &requests).await;

        let request = requests.recv_async().await.unwrap();
        let woken = answer(&mut app, &handles, request, WOKEN).await;
        read_until_drained(&mut app, &handles, woken).await;

        assert_eq!(workflow.pending_completions(), 0, "{HOST_CLAIM_UNACCEPTED}");
    }));
}

#[test]
fn a_completion_that_settles_during_a_woken_run_wakes_the_session_once_it_took_in_the_first() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, tab) = live_app_with(false, |_| {}, |_| {});
        submit(&mut app, &handles, PARENT);
        let request = requests.recv_async().await.unwrap();
        let prompted = answer(&mut app, &handles, request, FINAL).await;
        finish(&mut app, &handles, prompted).await;
        let workflow = tab.runtime_workflow(&handles).unwrap();
        settle_review(&workflow, &requests).await;
        let first = requests.recv_async().await.unwrap();
        let later = settle_review(&workflow, &requests).await;
        read_until_owed(&mut app, &handles, &later).await;

        let woken = answer(&mut app, &handles, first, WOKEN).await;
        read_until_ended(&mut app, &handles, woken).await;
        handles.allow_automatic_runs(&app);
        let second = requests.recv_async().await.unwrap();
        let rewoken = answer(&mut app, &handles, second, WOKEN).await;
        finish(&mut app, &handles, rewoken).await;
        read_until_drained(&mut app, &handles, rewoken).await;

        assert!(rewoken > woken, "{LATER_COMPLETION_LOST}");
        assert_eq!(workflow.pending_completions(), 0, "{LATER_COMPLETION_LOST}");
    }));
}

/// The revision `run_id` owes the session, if it owes one.
fn owed_revision(workflow: &WorkflowHandle, run_id: &str) -> Option<u64> {
    workflow
        .state()
        .runs
        .iter()
        .find(|run| run.run_id == run_id && run.outbox_pending)
        .map(|run| run.revision)
}

/// The pause owes the session one revision of the review, and the resume a newer one while
/// the run woken by the pause is still going.
#[test]
fn a_save_of_an_older_revision_leaves_the_newer_one_for_the_next_run() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, tab) = live_app_with(false, |_| {}, |_| {});
        submit(&mut app, &handles, PARENT);
        let request = requests.recv_async().await.unwrap();
        let prompted = answer(&mut app, &handles, request, FINAL).await;
        finish(&mut app, &handles, prompted).await;
        let workflow = tab.runtime_workflow(&handles).unwrap();
        let WorkflowResponse::Started(run) = workflow
            .request(WorkflowRequest::Start(LaunchRequest {
                name: REVIEW_WORKFLOW.into(),
                args: json!({"scope": PARENT}),
                agent_budget: Some(WORKFLOW_BUDGET),
            }))
            .await
            .unwrap()
        else {
            panic!("workflow was not started");
        };
        let run_id = run.run_id;
        let held = requests.recv_async().await.unwrap();
        workflow
            .request(WorkflowRequest::Pause {
                run_id: run_id.clone(),
            })
            .await
            .unwrap();
        drop(held);
        let first = requests.recv_async().await.unwrap();
        let older = owed_revision(&workflow, &run_id).unwrap();
        workflow
            .request(WorkflowRequest::Resume {
                run_id: run_id.clone(),
                agent_budget: Some(WORKFLOW_BUDGET),
            })
            .await
            .unwrap();
        read_until(&mut app, &handles, |envelope| {
            matches!(
                &envelope.event,
                AgentEvent::Workflow(event) if matches!(
                    event.as_ref(),
                    WorkflowEvent::Snapshot(run)
                        if run.run_id == run_id && run.outbox_pending && run.revision > older
                )
            )
        })
        .await;

        let woken = answer(&mut app, &handles, first, WOKEN).await;
        read_until_ended(&mut app, &handles, woken).await;
        handles.allow_automatic_runs(&app);
        let left_owed = owed_revision(&workflow, &run_id);
        handles.allow_automatic_runs(&app);
        let second = requests.recv_async().await.unwrap();
        let took_in = mentions(&second, REVIEW_COMPLETION);
        let rewoken = answer(&mut app, &handles, second, WOKEN).await;
        finish(&mut app, &handles, rewoken).await;
        read_until_drained(&mut app, &handles, rewoken).await;

        assert!(
            left_owed.is_some_and(|newer| newer > older),
            "{OLDER_SAVE_CLEARED_NEWER}"
        );
        assert!(took_in, "{OLDER_SAVE_CLEARED_NEWER}");
        assert_eq!(
            owed_revision(&workflow, &run_id),
            None,
            "{OLDER_SAVE_CLEARED_NEWER}"
        );
    }));
}

#[test]
fn a_prompt_waiting_for_the_tab_to_let_its_turn_go_lets_the_wake_that_settles_it_run_first() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, tab) = live_app_with(false, |_| {}, |_| {});
        submit(&mut app, &handles, PARENT);
        let request = requests.recv_async().await.unwrap();
        submit(&mut app, &handles, QUEUED_BEHIND);
        let prompted = answer(&mut app, &handles, request, FINAL).await;
        // The tab keeps the queued turn held while session work settles, as its loop does.
        read_until_ended(&mut app, &handles, prompted).await;
        handles.allow_automatic_runs(&app);
        let workflow = tab.runtime_workflow(&handles).unwrap();
        settle_review(&workflow, &requests).await;

        let request = requests.recv_async().await.unwrap();
        let woke_first = !mentions(&request, QUEUED_BEHIND);
        let woken = answer(&mut app, &handles, request, WOKEN).await;
        read_until_ended(&mut app, &handles, woken).await;
        let_next_turn_go(&handles).await;
        handles.allow_automatic_runs(&app);
        let request = requests.recv_async().await.unwrap();
        let asked = mentions(&request, QUEUED_BEHIND);
        let answered = answer(&mut app, &handles, request, FINAL).await;
        finish(&mut app, &handles, answered).await;

        assert!(woke_first, "{HELD_PROMPT_BLOCKED_WAKE}");
        assert!(asked, "{HELD_PROMPT_BLOCKED_WAKE}");
    }));
}

#[test_case(false; "fresh_tab")]
#[test_case(true; "reopened_tab")]
fn a_completion_that_settles_before_anyone_prompted_the_tab_wakes_its_session(reopened: bool) {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, tab) = live_app_with(
            false,
            |_| {},
            |app| {
                if reopened {
                    crate::push_history_message(
                        app.state.session_mut(),
                        Message::user(PARENT.into()),
                    );
                    app.storage_writer
                        .save_sync(Arc::clone(&app.state.session))
                        .unwrap();
                }
            },
        );
        handles.allow_automatic_runs(&app);
        let workflow = tab.runtime_workflow(&handles).unwrap();
        settle_review(&workflow, &requests).await;

        let request = requests.recv_async().await.unwrap();
        let took_in = mentions(&request, REVIEW_COMPLETION);
        let woken = answer(&mut app, &handles, request, WOKEN).await;
        finish(&mut app, &handles, woken).await;
        read_until_drained(&mut app, &handles, woken).await;

        assert!(took_in, "{UNPROMPTED_COMPLETION_IGNORED}");
        assert!(shown(&mut app, WOKEN), "{UNPROMPTED_COMPLETION_IGNORED}");
        assert_eq!(
            workflow.pending_completions(),
            0,
            "{UNPROMPTED_COMPLETION_IGNORED}"
        );
    }));
}

#[test]
fn a_completion_the_session_took_in_leaves_nothing_settling() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, tab) = live_app(false);
        submit(&mut app, &handles, PARENT);
        // The tab holds the runs nobody prompted while its own runs.
        handles.allow_automatic_runs(&app);
        let request = requests.recv_async().await.unwrap();
        let prompted = answer(&mut app, &handles, request, FINAL).await;
        read_until_ended(&mut app, &handles, prompted).await;
        let_next_turn_go(&handles).await;
        let workflow = tab.runtime_workflow(&handles).unwrap();
        let review = settle_review(&workflow, &requests).await;
        read_until_owed(&mut app, &handles, &review).await;
        handles.allow_automatic_runs(&app);

        let request = requests.recv_async().await.unwrap();
        let took_in = mentions(&request, REVIEW_COMPLETION);
        let woken = answer(&mut app, &handles, request, WOKEN).await;
        finish(&mut app, &handles, woken).await;
        read_until_drained(&mut app, &handles, woken).await;

        assert!(took_in, "{READ_COMPLETION_KEPT_SETTLING}");
        assert_eq!(
            workflow.pending_completions(),
            0,
            "{READ_COMPLETION_KEPT_SETTLING}"
        );
        assert!(!app.has_session_work(), "{READ_COMPLETION_KEPT_SETTLING}");
    }));
}

/// Reads the session's plan as `request`'s answer, and returns the request that carries
/// what the tool read.
async fn read_plan(request: Request, requests: &flume::Receiver<Request>) -> Request {
    request
        .reply
        .send(response(
            ContentBlock::ToolUse {
                id: PLAN_READ_CALL.into(),
                name: caudra_agent::tools::native::plan::NAME.into(),
                input: json!({"action": "read"}),
                thought_signature: None,
            },
            StopReason::ToolUse,
        ))
        .unwrap();
    requests.recv_async().await.unwrap()
}

#[test]
fn prompted_and_automatic_runs_alike_read_the_plan_the_tab_plans_in() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app_drafting(false);
        submit(&mut app, &handles, PARENT);
        let request = requests.recv_async().await.unwrap();
        let request = read_plan(request, &requests).await;
        let prompted_read = mentions(&request, PLAN_TEXT);
        let prompted = answer(&mut app, &handles, request, FINAL).await;
        finish(&mut app, &handles, prompted).await;
        // The woken run's transcript holds the first read, so only a fresh read says this.
        fs::write(app.state.plan.path().unwrap(), REVISED_PLAN_TEXT).unwrap();

        SessionMailbox::notify(app.state.session.id, MAIL.into(), true).unwrap();
        let request = requests.recv_async().await.unwrap();
        let request = read_plan(request, &requests).await;
        let woken_read = mentions(&request, REVISED_PLAN_TEXT);
        let woken = answer(&mut app, &handles, request, WOKEN).await;
        finish(&mut app, &handles, woken).await;

        assert!(prompted_read, "{PLAN_UNREAD}");
        assert!(woken_read, "{PLAN_UNREAD}");
    }));
}

#[test]
fn a_run_the_session_starts_on_its_own_thinks_as_the_tab_last_selected() {
    smol::block_on(bounded(async {
        let (mut app, mut handles, _history, requests, _tab) = live_app_with(
            false,
            |tab| {
                let slot = tab.model_slot.load_full();
                tab.model_slot.store(Arc::new(ModelSlot {
                    model: Model {
                        thinking_override: Some(ThinkingSupport::Yes),
                        ..slot.model.clone()
                    },
                    provider: Arc::clone(&slot.provider),
                    home: None,
                }));
            },
            |_| {},
        );
        submit(&mut app, &handles, PARENT);
        let request = requests.recv_async().await.unwrap();
        let prompted_thinking = request.options.thinking.clone();
        let prompted = answer(&mut app, &handles, request, FINAL).await;
        finish(&mut app, &handles, prompted).await;
        let model = handles.model_slot.load().model.clone();
        handles.commit_selection(&model, &SELECTED_THINKING, false);
        read_until(&mut app, &handles, |envelope| {
            matches!(
                &envelope.event,
                AgentEvent::SessionState(change)
                    if matches!(&**change, SessionStateChange::Selection(_))
            )
        })
        .await;

        SessionMailbox::notify(app.state.session.id, MAIL.into(), true).unwrap();
        let request = requests.recv_async().await.unwrap();
        let woken_thinking = request.options.thinking.clone();
        let woken = answer(&mut app, &handles, request, WOKEN).await;
        finish(&mut app, &handles, woken).await;

        assert_eq!(
            prompted_thinking,
            ThinkingConfig::Off,
            "{SELECTION_UNAPPLIED}"
        );
        assert_eq!(woken_thinking, SELECTED_THINKING, "{SELECTION_UNAPPLIED}");
    }));
}

#[test]
fn a_steer_reaches_the_run_it_steers() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app(false);
        submit(&mut app, &handles, PARENT);
        let steered = app.run_id;
        let first = requests.recv_async().await.unwrap();
        assert!(app.queue_with_admission(message(STEER), PromptAdmission::Steer));
        first
            .reply
            .send(response(
                ContentBlock::ToolUse {
                    id: STEERED_CALL.into(),
                    name: MISSING_TOOL.into(),
                    input: json!({}),
                    thought_signature: None,
                },
                StopReason::ToolUse,
            ))
            .unwrap();
        let next = requests.recv_async().await.unwrap();
        let running = runtime_cancels(&handles).current();
        let steer_sent = mentions(&next, STEER);
        let answered = answer(&mut app, &handles, next, FINAL).await;
        finish(&mut app, &handles, answered).await;

        assert!(steer_sent, "{STEER_MISSED}");
        assert_eq!(running, Some(steered), "{STEER_MISSED}");
        assert_eq!(answered, steered, "{STEER_MISSED}");
    }));
}

#[test]
fn an_interrupt_waits_for_the_end_of_the_run_it_cancels() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app(false);
        submit(&mut app, &handles, PARENT);
        let interrupted = app.run_id;
        let held = requests.recv_async().await.unwrap();
        let SubmitOutcome::Replacing { effects, .. } =
            app.submit_prompt_with_admission(message(REPLACEMENT), PromptAdmission::Interrupt)
        else {
            panic!("{INTERRUPT_UNAWAITED}");
        };
        let awaited = app.cancelling_run;
        for effect in effects {
            let SubmissionEffect::CancelRun { run_id } = effect else {
                panic!("{INTERRUPT_UNAWAITED}");
            };
            handles
                .run_command(AgentCommand::Cancel { run_id })
                .unwrap();
        }
        finish(&mut app, &handles, interrupted).await;
        let settled = app.cancelling_run;
        let replacement = requests.recv_async().await.unwrap();
        let replaced = mentions(&replacement, REPLACEMENT);
        let answered = answer(&mut app, &handles, replacement, FINAL).await;
        finish(&mut app, &handles, answered).await;
        drop(held);

        assert_eq!(awaited, Some(interrupted), "{INTERRUPT_UNAWAITED}");
        assert_eq!(settled, None, "{INTERRUPT_UNAWAITED}");
        assert!(replaced, "{INTERRUPT_UNAWAITED}");
        assert!(answered > interrupted, "{INTERRUPT_UNAWAITED}");
    }));
}

#[test]
fn a_cancelled_run_drops_its_late_answer_and_the_prompts_behind_it() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, _tab) = live_app(false);
        submit(&mut app, &handles, PARENT);
        let cancelled = app.run_id;
        let held = requests.recv_async().await.unwrap();
        submit(&mut app, &handles, QUEUED_BEHIND);
        held.events
            .send(ProviderEvent::TextDelta { text: LATE.into() })
            .unwrap();
        // Esc cancels the run in the session at once, so its answer is read off the session
        // first and reaches the tab after Esc, as a late answer does.
        let late = loop {
            let envelope = handles.agent_rx.recv_async().await.unwrap();
            if envelope.run_id == cancelled
                && matches!(envelope.event, AgentEvent::TextDelta { .. })
            {
                break envelope;
            }
            app.update(Msg::Agent(Box::new(envelope)));
        };
        let actions = app.handle_cancel();
        app.update(Msg::Agent(Box::new(late)));
        let late_shown = shown(&mut app, LATE);
        for action in actions {
            let Action::CancelAgent { run_id } = action else {
                panic!("{QUEUE_KEPT}");
            };
            handles
                .run_command(AgentCommand::Cancel { run_id })
                .unwrap();
        }
        finish(&mut app, &handles, cancelled).await;
        let queue_left = !runtime_queue(&handles).sender().is_empty();
        submit(&mut app, &handles, AFTER_CANCEL);
        let next = requests.recv_async().await.unwrap();
        let (asked, kept) = (
            mentions(&next, AFTER_CANCEL),
            mentions(&next, QUEUED_BEHIND),
        );
        let answered = answer(&mut app, &handles, next, FINAL).await;
        finish(&mut app, &handles, answered).await;
        drop(held);

        assert!(!late_shown, "{LATE_SHOWN}");
        assert!(!queue_left, "{QUEUE_KEPT}");
        assert!(asked, "{QUEUE_KEPT}");
        assert!(!kept, "{QUEUE_KEPT}");
    }));
}

/// A person presses Esc on the run the tab shows after the session ended it and picked the
/// next one, which the tab has not heard of: the stop names the shown run, so it is stale and
/// the next run goes on.
#[test]
fn an_esc_for_a_run_the_session_ended_leaves_its_next_run_going() {
    smol::block_on(bounded(async {
        let hold = Arc::new(PickHold::default());
        let (mut app, handles, _history, requests, _tab) =
            live_app_with(false, |tab| tab.pick_hold = Some(Arc::clone(&hold)), |_| {});
        submit(&mut app, &handles, PARENT);
        let first = requests.recv_async().await.unwrap();
        let (picked, release) = hold.arm();
        submit(&mut app, &handles, CHILD);
        let ended = answer(&mut app, &handles, first, FINAL).await;
        let_next_turn_go(&handles).await;
        picked.recv_async().await.unwrap();
        let shows_ended = app.status == Status::Streaming && app.run_id == ended;
        for action in app.handle_cancel() {
            let Action::CancelAgent { run_id } = action else {
                panic!("{NEXT_RUN_STOPPED}");
            };
            handles
                .run_command(AgentCommand::Cancel { run_id })
                .unwrap();
        }
        release.send(()).unwrap();
        let next = futures_lite::future::or(
            async { Some(requests.recv_async().await.unwrap()) },
            async {
                read_until(&mut app, &handles, |envelope| {
                    at_top_level(envelope)
                        && envelope.run_id > ended
                        && matches!(
                            envelope.event,
                            AgentEvent::Done { .. } | AgentEvent::Error { .. }
                        )
                })
                .await;
                None
            },
        )
        .await
        .expect(NEXT_RUN_STOPPED);
        let asked = mentions(&next, CHILD);
        let _ = next.reply.send(final_response());
        let reason = loop {
            let envelope = handles.agent_rx.recv_async().await.unwrap();
            if at_top_level(&envelope) && envelope.run_id > ended {
                match envelope.event {
                    AgentEvent::Done { reason, .. } => break Some(reason),
                    AgentEvent::Error { .. } => break None,
                    _ => {}
                }
            }
        };

        assert!(shows_ended, "{NEXT_RUN_STOPPED}");
        assert!(asked, "{NEXT_RUN_STOPPED}");
        assert_eq!(reason, Some(DoneReason::EndTurn), "{NEXT_RUN_STOPPED}");
    }));
}

const PROMPT_AFTER_STOP_CANCELLED: &str =
    "a prompt sent right after a stop at rest must run, never be cancelled by that stop";

/// A person stops the tab's work at rest and prompts at once. The session's loop, held once it
/// found no stop waiting, hears the stop only after the prompt was queued, and the prompt runs.
#[test]
fn a_prompt_sent_right_after_a_stop_at_rest_runs() {
    smol::block_on(bounded(async {
        let hold = Arc::new(PickHold::default());
        let (mut app, handles, _history, requests, _tab) =
            live_app_with(false, |tab| tab.pick_hold = Some(Arc::clone(&hold)), |_| {});
        let (held, release) = hold.arm_claim();
        // The loop takes this stop at rest, then looks at its queue.
        app.stop_background_work();
        held.recv_async().await.unwrap();

        app.stop_background_work();
        submit(&mut app, &handles, PARENT);
        assert!(
            copy_holds(app.runtime_in_process, || runtime_queue(&handles)
                .sender()
                .len()
                == 1)
            .await,
            "{PROMPT_AFTER_STOP_CANCELLED}"
        );
        release.send(()).unwrap();
        let asked = futures_lite::future::or(
            async { Some(requests.recv_async().await.unwrap()) },
            async {
                read_until(&mut app, &handles, |envelope| {
                    at_top_level(envelope)
                        && matches!(
                            envelope.event,
                            AgentEvent::Done { .. } | AgentEvent::Error { .. }
                        )
                })
                .await;
                None
            },
        )
        .await
        .expect(PROMPT_AFTER_STOP_CANCELLED);
        let prompted = mentions(&asked, PARENT);
        let _ = asked.reply.send(final_response());
        let reason = loop {
            let envelope = handles.agent_rx.recv_async().await.unwrap();
            if at_top_level(&envelope)
                && let AgentEvent::Done { reason, .. } = envelope.event
            {
                break reason;
            }
        };

        assert!(prompted, "{PROMPT_AFTER_STOP_CANCELLED}");
        assert_eq!(reason, DoneReason::EndTurn, "{PROMPT_AFTER_STOP_CANCELLED}");
    }));
}

/// Opens a boundary in the tab's session as a profile switch does: in process at once, on a
/// joined tab's host as it answers.
fn switch_profile(app: &mut App, handles: &mut AgentHandles) -> TransitionReceipt {
    handles
        .transition_or_ask_host(
            Swap::Profile(None),
            Transition::Profile {
                name: BUILTIN_PROFILE_NAME.into(),
                profile: None,
            },
            app,
        )
        .unwrap()
}

/// The tab opens a boundary while its session holds a run it picked, `automatic` a mailbox
/// wake or else a prompt queued behind a run, between picking and arming it.
#[test_case(false; "claimed_prompt")]
#[test_case(true; "automatic_wake")]
fn a_boundary_opened_as_a_run_is_picked_comes_after_it(automatic: bool) {
    smol::block_on(bounded(async {
        let hold = Arc::new(PickHold::default());
        let (mut app, mut handles, _history, requests, _tab) =
            live_app_with(false, |tab| tab.pick_hold = Some(Arc::clone(&hold)), |_| {});
        let (picked, release) = if automatic {
            // A joined tab's word reaches its host after the wake could be picked, and would
            // then wait for the dispatch lock the held pick keeps, ahead of the boundary.
            assert!(
                copy_holds(app.runtime_in_process, || runtime_queue(&handles)
                    .turn_gated())
                .await,
                "{TURN_GATE_UNHEARD}"
            );
            let armed = hold.arm();
            SessionMailbox::notify(app.state.session.id, MAIL.into(), true).unwrap();
            armed
        } else {
            submit(&mut app, &handles, PARENT);
            let first = requests.recv_async().await.unwrap();
            let armed = hold.arm();
            submit(&mut app, &handles, CHILD);
            let prompted = answer(&mut app, &handles, first, FINAL).await;
            finish(&mut app, &handles, prompted).await;
            armed
        };
        picked.recv_async().await.unwrap();
        // The tab opens the boundary first, then waits for the dispatch lock an automatic
        // pick holds, so the pick goes on once the boundary is open.
        let cancels = runtime_cancels(&handles);
        let before = cancels.boundary();
        let releasing = thread::spawn(move || {
            while cancels.boundary() == before {
                thread::yield_now();
            }
            release.send(()).unwrap();
        });
        let receipt = switch_profile(&mut app, &mut handles);
        releasing.join().unwrap();
        let request = requests.recv_async().await.unwrap();
        let raced = answer(&mut app, &handles, request, RACED).await;
        finish(&mut app, &handles, raced).await;
        let raced_shown = shown(&mut app, RACED);
        submit(&mut app, &handles, PARENT);
        let request = requests.recv_async().await.unwrap();
        let after = answer(&mut app, &handles, request, AFTER_BOUNDARY).await;
        finish(&mut app, &handles, after).await;

        assert!(raced < receipt.boundary_run_id, "{RACED_SHOWN}");
        assert!(!raced_shown, "{RACED_SHOWN}");
        assert!(after >= receipt.boundary_run_id, "{AFTER_BOUNDARY_HIDDEN}");
        assert!(shown(&mut app, AFTER_BOUNDARY), "{AFTER_BOUNDARY_HIDDEN}");
    }));
}

/// A steer typed after a boundary waits under the generation after the run the boundary
/// ends, so that run never takes it.
#[test]
fn a_steer_typed_after_a_boundary_waits_for_the_next_run() {
    smol::block_on(bounded(async {
        let (mut app, mut handles, _history, requests, _tab) = live_app(true);
        submit(&mut app, &handles, PARENT);
        let _running = requests.recv_async().await.unwrap();
        let running = handles.queue.generations().current();
        handles.allow_next_turn(false);

        switch_profile(&mut app, &mut handles);
        let outcome = app.submit_prompt_with_admission(message(CHILD), PromptAdmission::Steer);

        assert!(matches!(outcome, SubmitOutcome::Queued(Some(_))));
        assert_eq!(
            handles.queue.sender().entries(|_, item, _| item.run_id()),
            [running + 1]
        );
    }));
}

#[test]
fn a_deferred_question_docks_and_its_answer_wakes_the_idle_agent() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, tab) = live_app(true);
        let background = tab.runtime_tasks(&handles).unwrap();
        let SubmitOutcome::Started(actions) = app.submit_prompt(QueuedMessage {
            text: PARENT.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        }) else {
            panic!("parent prompt was not admitted");
        };
        enqueue(&app, &handles, actions);
        requests
            .recv_async()
            .await
            .unwrap()
            .reply
            .send(ask_deferred(QUESTION_CALL))
            .unwrap();
        let request = requests.recv_async().await.unwrap();
        let receipt = request
            .messages
            .iter()
            .flat_map(|message| &message.content)
            .find_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                    ..
                } if tool_use_id == QUESTION_CALL => Some((*is_error, content.clone())),
                _ => None,
            });
        assert!(
            matches!(&receipt, Some((false, _))),
            "{RECEIPT_REACHES_MODEL}: {receipt:?}"
        );
        request.reply.send(final_response()).unwrap();
        drain_main(&mut app, &handles).await;
        while app.question_form.deferred_task().is_none() {
            let envelope = handles.agent_rx.recv_async().await.unwrap();
            app.update(Msg::Agent(Box::new(envelope)));
        }
        assert_eq!(app.status, Status::Idle);
        assert!(app.needs_input());

        app.update(Msg::Key(key(KeyCode::Enter)));

        assert!(!app.question_form.is_open());
        background.notified().await;
        deliver_background(&mut app, &handles, &background);
        let request = requests.recv_async().await.unwrap();
        assert!(
            request.messages.iter().any(|message| {
                message.task_event.is_some()
                    && message
                        .first_text_content()
                        .is_some_and(|text| text.contains(QUESTION_PICK))
            }),
            "{ANSWER_REACHES_MODEL}"
        );
        request.reply.send(final_response()).unwrap();
        drain_main(&mut app, &handles).await;
        background.shutdown().await.unwrap();
        handles.cancel();
    }));
}

/// Another client answers a docked deferred question, and the tab reads that only once the
/// question's job has settled: the form still comes down, so the next question docks.
#[test]
fn a_deferred_question_answered_elsewhere_leaves_the_dock_for_the_next() {
    smol::block_on(bounded(async {
        let (mut app, handles, _history, requests, tab) = live_app(true);
        let background = tab.runtime_tasks(&handles).unwrap();
        let SubmitOutcome::Started(actions) = app.submit_prompt(QueuedMessage {
            text: PARENT.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        }) else {
            panic!("parent prompt was not admitted");
        };
        enqueue(&app, &handles, actions);
        let ask = requests.recv_async().await.unwrap();
        ask.reply.send(ask_deferred(QUESTION_CALL)).unwrap();
        let receipt = requests.recv_async().await.unwrap();
        receipt.reply.send(final_response()).unwrap();
        drain_main(&mut app, &handles).await;
        while app.question_form.deferred_task().is_none() {
            let envelope = handles.agent_rx.recv_async().await.unwrap();
            app.update(Msg::Agent(Box::new(envelope)));
        }

        assert!(runtime_answers(&handles).answer_as(
            app.question_form.request_id(),
            QUESTION_DISMISSED_REPLY.into(),
            Answerer::Controller {
                label: OTHER_CLIENT.into(),
            },
        ));
        background.notified().await;
        deliver_background(&mut app, &handles, &background);
        let woken = requests.recv_async().await.unwrap();
        woken.reply.send(ask_deferred(NEXT_QUESTION_CALL)).unwrap();
        let receipt = requests.recv_async().await.unwrap();
        receipt.reply.send(final_response()).unwrap();
        loop {
            let envelope = handles.agent_rx.recv_async().await.unwrap();
            let next_asked = matches!(
                &envelope.event,
                AgentEvent::Question(question)
                    if question.call_id.as_deref() == Some(NEXT_QUESTION_CALL)
            );
            app.update(Msg::Agent(Box::new(envelope)));
            if next_asked {
                break;
            }
        }

        assert_eq!(
            (app.question_form.call_id(), app.open_question_count()),
            (Some(NEXT_QUESTION_CALL), 1),
            "{ANSWERED_ELSEWHERE_STAYED}"
        );
        background.shutdown().await.unwrap();
        handles.cancel();
    }));
}

/// The model's reply asking one question with `background: true` under `call_id`.
fn ask_deferred(call_id: &str) -> Result<StreamResponse, AgentError> {
    response(
        ContentBlock::ToolUse {
            id: call_id.into(),
            name: "question".into(),
            input: json!({
                "background": true,
                "questions": [{
                    "question": QUESTION_TEXT,
                    "header": QUESTION_HEADER,
                    "options": [{"label": QUESTION_PICK, "description": ""}],
                }],
            }),
            thought_signature: None,
        },
        StopReason::ToolUse,
    )
}

#[test_case(false, false, false; "admission_reply_first")]
#[test_case(true, false, false; "agent_event_first")]
#[test_case(false, true, false; "archived_admission_reply_first")]
#[test_case(true, true, false; "archived_agent_event_first")]
#[test_case(false, false, true; "after_stop_and_rearm")]
fn failed_background_task_composer_continues_same_history(
    events_first: bool,
    archived: bool,
    rearmed: bool,
) {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final_with_options(true, rearmed).await;
        let task = fixture.fail_child().await;
        if archived {
            let background = fixture.runtime_tasks();
            let messages = background.claim_messages().unwrap();
            assert!(!messages.is_empty());
            fixture.app.shared_history = None;
            fixture.app.state.session_mut().meta.history_head = None;
            fixture
                .app
                .state
                .session_mut()
                .replace_messages(crate::history_items(&messages));
            SessionWriter::shared(&fixture.app.storage)
                .save_sync(Arc::clone(&fixture.app.state.session))
                .unwrap();
            background.finalize_messages(&messages).await.unwrap();
            assert!(background.resident_status(&task.task_id).is_none());
        }
        let chat_index = fixture.app.active_chat;
        assert!(fixture.app.composer_is_visible());
        assert!(fixture.app.composer_is_interactive());
        fixture.app.update(Msg::Paste(RETRY_TASK.into()));
        assert!(super::rendered(&mut fixture.app).contains(RETRY_TASK));
        let parent_messages = fixture.app.chats[0].message_count();
        assert!(
            fixture
                .app
                .update(Msg::Key(super::key(KeyCode::Enter)))
                .is_empty()
        );
        assert_eq!(fixture.app.subagent_input_box.draft().text, RETRY_TASK);
        assert!(
            fixture
                .app
                .update(Msg::Key(super::key(KeyCode::Enter)))
                .is_empty()
        );
        assert_eq!(
            fixture.app.status_bar.flash_text(),
            Some(crate::app::tasks::CONTINUATION_PENDING)
        );

        let request = fixture.requests.recv_async().await.unwrap();
        fixture.app.background_delivery.invalidate();
        request
            .events
            .send(ProviderEvent::TextDelta {
                text: REPORT.into(),
            })
            .unwrap();
        assert!(request.messages.iter().any(|message| {
            message
                .first_text_content()
                .is_some_and(|text| text.starts_with(CHILD))
        }));
        assert!(request.messages.iter().any(|message| {
            message
                .first_text_content()
                .is_some_and(|text| text.starts_with(RETRY_TASK))
        }));
        let resumed = fixture
            .runtime_tasks()
            .resident_status(&task.task_id)
            .unwrap();
        if events_first {
            fixture.read_run(&resumed.call_id).await;
        }
        fixture.app.flush_task_continuation().await;
        if !events_first {
            fixture.read_run(&resumed.call_id).await;
        }
        assert!(fixture.app.subagent_input_box.is_empty());
        assert_eq!(fixture.app.active_chat, chat_index);
        assert_eq!(fixture.app.chats[0].message_count(), parent_messages);
        assert_ne!(resumed.invocation_id, task.invocation_id);
        assert_ne!(resumed.call_id, task.call_id);
        let chat = &fixture.app.chats[chat_index];
        assert_eq!(
            (0..chat.message_count())
                .filter(
                    |&index| chat
                        .message_at(index)
                        .is_some_and(|message| message.role == DisplayRole::User
                            && message.text == RETRY_TASK)
                )
                .count(),
            1
        );
        fixture
            .app
            .subagent_input_box
            .set_input(NEXT_TASK_DRAFT.into());
        fixture.app.update(Msg::Key(super::key(KeyCode::Enter)));
        fixture.app.flush_task_continuation().await;
        assert!(fixture.app.subagent_input_box.is_empty());
        assert!(fixture.requests.is_empty());
        request
            .reply
            .send(response(
                ContentBlock::ToolUse {
                    id: STEERED_CALL.into(),
                    name: MISSING_TOOL.into(),
                    input: json!({}),
                    thought_signature: None,
                },
                StopReason::ToolUse,
            ))
            .unwrap();
        let guided = fixture.requests.recv_async().await.unwrap();
        assert!(mentions(&guided, NEXT_TASK_DRAFT));
        drop(guided);
        fixture.close().await;
    }));
}

#[test_case(false; "edited_draft")]
#[test_case(true; "changed_focus")]
fn task_continuation_admission_does_not_overwrite_newer_input(change_focus: bool) {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let task = fixture.fail_child().await;
        fixture.app.subagent_input_box.set_input(RETRY_TASK.into());
        fixture.app.update(Msg::Key(super::key(KeyCode::Enter)));
        fixture
            .app
            .subagent_input_box
            .set_input(NEXT_TASK_DRAFT.into());
        if change_focus {
            fixture
                .app
                .focus_task(crate::app::tasks::MAIN_TASK_ID)
                .unwrap();
            fixture.app.sync_subagent_input_target();
            fixture.app.input_box.set_input(PARENT.into());
        }
        let request = fixture.requests.recv_async().await.unwrap();
        fixture.app.flush_task_continuation().await;
        assert_eq!(
            fixture.app.input_box.buffer.value(),
            if change_focus { PARENT } else { "" }
        );
        fixture.app.focus_task(&task.task_id).unwrap();
        fixture.app.sync_subagent_input_target();
        assert_eq!(fixture.app.subagent_input_box.draft().text, NEXT_TASK_DRAFT);
        drop(request);
        fixture.close().await;
    }));
}

/// The tab's runtime, but for the commands `hook` takes, which it answers. It hands back
/// every other command, for the runtime.
pub(super) struct CommandHook {
    runtime: Arc<dyn SessionControl>,
    hook: Box<dyn Fn(SessionCommand) -> Option<SessionCommand> + Send + Sync>,
}

impl CommandHook {
    /// Admits a continuation at once, under an outcome the test hands over.
    fn held(runtime: Arc<dyn SessionControl>, outcome: ContinuationOutcome) -> Self {
        let outcome = Mutex::new(Some(outcome));
        Self {
            runtime,
            hook: Box::new(move |command| match command {
                SessionCommand::GuideTask { task_id, reply, .. } => {
                    let outcome = outcome.lock().unwrap().take().expect(ONE_CONTINUATION);
                    reply.send(Ok(TaskGuideReceipt {
                        task_id,
                        state: TaskGuideState::Continuing {
                            call_id: HELD_CALL.into(),
                            outcome,
                        },
                    }));
                    None
                }
                command => Some(command),
            }),
        }
    }

    /// Guides the task through `runtime`, and hands the test the tab's reply with the
    /// runtime's answer, for the test to deliver.
    fn relayed(
        runtime: Arc<dyn SessionControl>,
        relay: flume::Sender<Relayed<TaskGuideReceipt>>,
    ) -> Self {
        let guided = Arc::clone(&runtime);
        Self {
            runtime,
            hook: Box::new(move |command| match command {
                SessionCommand::GuideTask {
                    task_id,
                    message,
                    interrupt,
                    reply,
                } => {
                    relay_through(
                        guided.as_ref(),
                        |forwarded| SessionCommand::GuideTask {
                            task_id,
                            message,
                            interrupt,
                            reply: forwarded,
                        },
                        reply,
                        &relay,
                    );
                    None
                }
                command => Some(command),
            }),
        }
    }

    /// Asks `runtime` each read of the session, and hands the test the tab's reply with the
    /// runtime's answer, for the test to deliver.
    pub(super) fn queries_relayed(
        runtime: Arc<dyn SessionControl>,
        relay: flume::Sender<Relayed<Revisioned<QueryAnswer>>>,
    ) -> Self {
        let asked = Arc::clone(&runtime);
        Self {
            runtime,
            hook: Box::new(move |command| match command {
                SessionCommand::Query { query, reply } => {
                    relay_through(
                        asked.as_ref(),
                        |forwarded| SessionCommand::Query {
                            query,
                            reply: forwarded,
                        },
                        reply,
                        &relay,
                    );
                    None
                }
                command => Some(command),
            }),
        }
    }
}

/// The tab's reply to a command, and the runtime's answer to it.
pub(super) type Relayed<T> = (ControlReply<T>, flume::Receiver<Result<T, ControlError>>);

/// Hands `runtime` the command `command` builds, and `relay` the tab's `reply` with the
/// runtime's answer.
fn relay_through<T>(
    runtime: &dyn SessionControl,
    command: impl FnOnce(ControlReply<T>) -> SessionCommand,
    reply: ControlReply<T>,
    relay: &flume::Sender<Relayed<T>>,
) {
    let (forwarded, answer) = ControlReply::channel();
    runtime.request(command(forwarded).into()).unwrap();
    relay.send((reply, answer)).unwrap();
}

impl RunControl for CommandHook {
    fn run_command(&self, command: AgentCommand) -> Result<(), ControlError> {
        self.runtime.run_command(command)
    }
}

impl TaskControl for CommandHook {
    fn task_control(&self, target: TaskTarget, operation: TaskOperation) -> TaskFuture {
        self.runtime.task_control(target, operation)
    }
}

impl WorkflowControl for CommandHook {
    fn workflow_control(&self, request: WorkflowRequest) -> WorkflowFuture {
        self.runtime.workflow_control(request)
    }
}

impl AutomationControl for CommandHook {
    fn automation_control(&self, request: AutomationRequest) -> AutomationFuture {
        self.runtime.automation_control(request)
    }

    fn automation_signal(&self, signal: SessionSignal) {
        self.runtime.automation_signal(signal);
    }
}

impl SessionControl for CommandHook {
    fn capabilities(&self) -> ControlCapabilities {
        self.runtime.capabilities()
    }

    fn request(&self, request: SessionRequest) -> Result<(), ControlError> {
        match request {
            SessionRequest::Command(command) => match (self.hook)(command) {
                Some(command) => self.runtime.request(command.into()),
                None => Ok(()),
            },
            request => self.runtime.request(request),
        }
    }
}

#[test_case(Some(ADMISSION_FAILED), ADMISSION_FAILED; "refused_after_admission")]
#[test_case(None, crate::app::tasks::CONTINUATION_UNAVAILABLE; "outcome_dropped")]
fn a_continuation_that_never_starts_flashes_and_frees_the_composer(
    refusal: Option<&str>,
    flashed: &str,
) {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        fixture.fail_child().await;
        let (sender, outcome) = ContinuationOutcome::channel();
        fixture.app.session_runtime = Some(Arc::new(CommandHook::held(
            fixture.app.session_runtime.clone().unwrap(),
            outcome,
        )));
        fixture.app.subagent_input_box.set_input(RETRY_TASK.into());
        fixture.app.update(Msg::Key(super::key(KeyCode::Enter)));
        let _ = fixture.app.poll_task_continuation();
        assert!(fixture.app.task_continuation.is_some());

        match refusal {
            Some(error) => sender.send(Err(error.into())).unwrap(),
            None => drop(sender),
        }
        let _ = fixture.app.poll_task_continuation();

        assert_eq!(fixture.app.status_bar.flash_text(), Some(flashed));
        assert!(fixture.app.task_continuation.is_none());
        assert_eq!(fixture.app.subagent_input_box.draft().text, RETRY_TASK);
        assert!(fixture.requests.is_empty());
        fixture.close().await;
    }));
}

/// A remote tab sent guidance to a task its host listed as running, which settled before the
/// guidance reached it, so the host continues it.
#[test]
fn a_remote_guide_the_host_continues_is_followed_as_the_tabs_continuation() {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let task = fixture.fail_child().await;
        let (sender, outcome) = ContinuationOutcome::channel();
        fixture.app.session_runtime = Some(Arc::new(CommandHook::held(
            fixture.app.session_runtime.clone().unwrap(),
            outcome,
        )));
        fixture.app.queue.remote = Some(super::remote_guidance::holding_task(&task.task_id));
        fixture.app.subagent_input_box.set_input(RETRY_TASK.into());
        fixture.app.update(Msg::Key(super::key(KeyCode::Enter)));
        let guided_remotely = !fixture.app.remote_guides.is_empty();

        let _ = fixture.app.poll_remote_guides();
        let followed = fixture
            .app
            .task_continuation
            .as_ref()
            .map(|pending| pending.task_id().to_owned());
        sender.send(Err(ADMISSION_FAILED.into())).unwrap();
        let _ = fixture.app.poll_task_continuation();

        assert!(guided_remotely, "{UNFOLLOWED}");
        assert_eq!(followed, Some(task.task_id), "{UNFOLLOWED}");
        assert_eq!(fixture.app.status_bar.flash_text(), Some(ADMISSION_FAILED));
        assert!(fixture.app.task_continuation.is_none());
        fixture.close().await;
    }));
}

/// A joined tab's host answers a continuation over the link ahead of the task frames that list
/// the continued run. The test lists the session's tasks for the tab itself, and delivers the
/// answer first.
#[test]
fn a_continuation_answered_before_its_run_is_listed_settles_once_it_is() {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let task = fixture.fail_child().await;
        let host = fixture.runtime_tasks();
        let listed = RemoteTasks::new(
            fixture.app.state.session.id,
            Arc::new(Following(flume::unbounded().0)),
            WireTaskSections::of(&host),
        );
        fixture.app.background = None;
        fixture.app.remote_tasks = Some(listed.clone());
        let (relay, relayed) = flume::unbounded();
        fixture.app.session_runtime = Some(Arc::new(CommandHook::relayed(
            fixture.app.session_runtime.clone().unwrap(),
            relay,
        )));
        fixture.app.subagent_input_box.set_input(RETRY_TASK.into());
        fixture.app.update(Msg::Key(super::key(KeyCode::Enter)));

        let (reply, answer) = relayed.recv_async().await.unwrap();
        let receipt = answer.recv_async().await.unwrap().unwrap();
        let TaskGuideState::Continuing { call_id, outcome } = receipt.state else {
            panic!("{NOT_CONTINUED}");
        };
        let continued = outcome.recv().await.unwrap().unwrap();
        let (admit, admitted) = ContinuationOutcome::channel();
        reply.send(Ok(TaskGuideReceipt {
            task_id: task.task_id.clone(),
            state: TaskGuideState::Continuing {
                call_id,
                outcome: admitted,
            },
        }));
        admit.send(Ok(continued.clone())).unwrap();
        let _ = fixture.app.poll_task_continuation();
        let _ = fixture.app.poll_task_continuation();
        assert_eq!(fixture.app.subagent_input_box.draft().text, RETRY_TASK);

        let request = fixture.requests.recv_async().await.unwrap();
        listed.mirror(WireTaskSections::of(&host));
        let _ = fixture.app.poll_task_continuation();

        assert!(fixture.app.subagent_input_box.is_empty(), "{DRAFT_KEPT}");
        assert!(fixture.app.chats.iter().any(|chat| {
            chat.task_id().is_some_and(|id| id.as_ref() == task.task_id)
                && chat
                    .parent_tool_use_id()
                    .is_some_and(|id| id.as_ref() == continued.call_id)
        }));
        drop(request);
        fixture.close().await;
    }));
}

#[test]
fn open_main_chat_leaves_a_subagent_chat() {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let task_id = fixture.runtime_tasks().list()[0].task_id.clone();
        fixture.app.focus_task(&task_id).unwrap();

        fixture.app.open_main_chat();

        assert_eq!(fixture.app.active_chat, 0);
        fixture.close().await;
    }));
}

#[test_case(false; "draft_preserved")]
#[test_case(true; "attachments_preserved")]
fn failed_task_keeps_draft_across_focus_and_rejected_submission(with_image: bool) {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let task_id = fixture.runtime_tasks().list()[0].task_id.clone();
        fixture.app.focus_task(&task_id).unwrap();
        fixture.app.sync_subagent_input_target();
        fixture
            .app
            .update(Msg::Paste("first\nsecond\nthird".into()));
        let draft = fixture.app.subagent_input_box.draft();
        if with_image {
            fixture
                .app
                .subagent_input_box
                .attach_image(ImageSource::new(
                    ImageMediaType::Png,
                    Arc::from(super::IMAGE_DATA),
                ));
        }
        let task = fixture.fail_child().await;
        assert_eq!(fixture.app.subagent_input_box.draft(), draft);
        fixture
            .app
            .focus_task(crate::app::tasks::MAIN_TASK_ID)
            .unwrap();
        fixture.app.sync_subagent_input_target();
        fixture.app.focus_task(&task.task_id).unwrap();
        fixture.app.sync_subagent_input_target();
        assert_eq!(fixture.app.subagent_input_box.draft(), draft);
        if !with_image {
            fixture.runtime_tasks().stop().await.unwrap();
        }
        fixture.app.update(Msg::Key(super::key(KeyCode::Enter)));
        fixture.app.flush_task_continuation().await;
        assert_eq!(fixture.app.subagent_input_box.draft(), draft);
        assert_eq!(
            fixture.app.subagent_input_box.pending_images().len(),
            usize::from(with_image)
        );
        if with_image {
            assert_eq!(
                fixture.app.status_bar.flash_text(),
                Some(crate::app::tasks::CONTINUATION_TEXT_ONLY)
            );
        }
        assert!(fixture.requests.is_empty());
        fixture.close().await;
    }));
}

#[test]
fn settling_background_task_preserves_submission_without_launching() {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let task = fixture.runtime_tasks().list()[0].clone();
        fixture.app.focus_task(&task.task_id).unwrap();
        fixture.app.sync_subagent_input_target();
        // The registry, and a linked tab's copy of it, let go of a settling task while its
        // card still reads active.
        fixture.app.task_guidance = None;
        if let Some(copy) = &fixture.app.queue.remote {
            let listing = copy.host_listing().unwrap();
            copy.install(copy.read_listing(), listing, Some(Vec::new()));
        }
        fixture.app.subagent_input_box.set_input(RETRY_TASK.into());
        assert!(
            fixture
                .app
                .update(Msg::Key(super::key(KeyCode::Enter)))
                .is_empty()
        );
        assert_eq!(fixture.app.subagent_input_box.draft().text, RETRY_TASK);
        assert!(fixture.requests.is_empty());
        if fixture.app.runtime_in_process {
            assert_eq!(
                fixture.app.status_bar.flash_text(),
                Some(crate::app::tasks::CONTINUATION_SETTLING)
            );
            assert!(fixture.app.task_continuation.is_none());
        } else {
            fixture.app.flush_task_continuation().await;
            assert!(fixture.app.subagent_input_box.is_empty());
            assert!(fixture.app.task_continuation.is_none());
            assert!(fixture.requests.is_empty());
            fixture
                .child
                .reply
                .send(response(
                    ContentBlock::ToolUse {
                        id: STEERED_CALL.into(),
                        name: MISSING_TOOL.into(),
                        input: json!({}),
                        thought_signature: None,
                    },
                    StopReason::ToolUse,
                ))
                .unwrap();
            let guided = fixture.requests.recv_async().await.unwrap();
            assert!(mentions(&guided, RETRY_TASK));
            drop(guided);
        }
        fixture.close().await;
    }));
}

/// A tab running its own session takes back what its user sent a task that ended without
/// reading it. A host running the session for a joined tab hands it back to the agent instead.
#[test]
fn a_tab_runtime_withdraws_into_unsent() {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let task = fixture.runtime_tasks().list()[0].clone();
        fixture.app.focus_task(&task.task_id).unwrap();
        fixture.app.sync_subagent_input_target();
        fixture.app.subagent_input_box.set_input(RETRY_TASK.into());
        fixture.app.update(Msg::Key(super::key(KeyCode::Enter)));
        if !fixture.app.runtime_in_process {
            fixture.app.flush_task_continuation().await;
        }

        fixture.fail_child().await;

        if let Some(changes) = fixture.handles.task_guidance_changes().cloned() {
            while !fixture
                .app
                .unsent_subagent_steers
                .contains_key(&task.task_id)
            {
                let change = changes.recv_async().await.unwrap();
                fixture.app.hear_task_guidance(change);
            }
            let unsent = &fixture.app.unsent_subagent_steers[&task.task_id];
            assert_eq!(
                unsent
                    .iter()
                    .map(|steer| steer.text.as_str())
                    .collect::<Vec<_>>(),
                [RETRY_TASK]
            );
        } else {
            assert!(fixture.app.unsent_subagent_steers.is_empty());
        }
        fixture.close().await;
    }));
}

#[test_case(false; "succeeded")]
#[test_case(true; "cancelled")]
fn only_a_cancelled_finished_task_keeps_a_continuation_composer(cancelled: bool) {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let background = fixture.runtime_tasks();
        let task = background.list()[0].clone();
        fixture.app.focus_task(&task.task_id).unwrap();
        fixture.app.sync_subagent_input_target();
        if cancelled {
            background.cancel(&task.task_id).await.unwrap();
        } else {
            fixture.child.reply.send(final_response()).unwrap();
        }
        loop {
            let changed = background.listen();
            if !background.resident_status(&task.task_id).unwrap().active() {
                break;
            }
            changed.await;
        }
        while let Ok(envelope) = fixture.handles.agent_rx.try_recv() {
            fixture.app.update(Msg::Agent(Box::new(envelope)));
        }
        copy_holds(fixture.app.runtime_in_process, || {
            fixture
                .app
                .session_tasks()
                .and_then(|tasks| tasks.resident_status(&task.task_id))
                .is_some_and(|shown| !shown.active())
        })
        .await;
        let _ = fixture.app.reconcile_tasks();
        assert_eq!(
            fixture
                .app
                .task_continuation_target(&task.task_id)
                .is_some(),
            cancelled
        );
        assert_eq!(fixture.app.composer_is_visible(), cancelled);
        assert_eq!(fixture.app.composer_is_interactive(), cancelled);
        fixture.close().await;
    }));
}

#[test_case(false; "succeeded")]
#[test_case(true; "cancelled")]
fn a_finished_task_settles_a_call_whose_end_never_arrived(cancelled: bool) {
    const LOST_CALL: &str = "lost-shell";
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let background = fixture.runtime_tasks();
        let task = background.list()[0].clone();
        fixture.app.focus_task(&task.task_id).unwrap();
        fixture.app.update(Msg::Agent(Box::new(Envelope {
            task: None,
            event: tool_start(LOST_CALL, SHELL_TOOL_NAME),
            subagent: Some(SubagentInfo {
                parent_tool_use_id: task.call_id.clone(),
                task_id: task.task_id.clone(),
                name: task.label.clone(),
                prompt: None,
                model: None,
                thinking: None,
                fast: false,
                steer_tx: None,
                control: None,
            }),
            run_id: fixture.app.run_id,
            workflow: None,
        })));
        let task_chat = |app: &App| {
            app.chats
                .iter()
                .position(|chat| chat.task_id().is_some_and(|id| id.as_ref() == task.task_id))
                .unwrap()
        };
        let index = task_chat(&fixture.app);
        assert_eq!(fixture.app.chats[index].in_progress_count(), 1);
        if cancelled {
            background.cancel(&task.task_id).await.unwrap();
        } else {
            fixture.child.reply.send(final_response()).unwrap();
        }
        loop {
            let changed = background.listen();
            if !background.resident_status(&task.task_id).unwrap().active() {
                break;
            }
            changed.await;
        }
        while let Ok(envelope) = fixture.handles.agent_rx.try_recv() {
            fixture.app.update(Msg::Agent(Box::new(envelope)));
        }
        copy_holds(fixture.app.runtime_in_process, || {
            fixture
                .app
                .session_tasks()
                .and_then(|tasks| tasks.resident_status(&task.task_id))
                .is_some_and(|shown| !shown.active())
        })
        .await;
        let _ = fixture.app.reconcile_tasks();
        assert_eq!(
            fixture.app.chats[task_chat(&fixture.app)].in_progress_count(),
            0
        );
        fixture.close().await;
    }));
}

/// Reconciling is skipped while neither the runtime nor a transcript
/// moved, so a task output that lands while the runtime stands still
/// must still be brought up to the resident run it names.
#[test]
fn a_task_output_landing_while_the_runtime_stands_still_is_reconciled() {
    const RELAYED_CALL: &str = "relayed-task";
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let background = fixture.runtime_tasks();
        let _ = fixture.app.reconcile_tasks();
        assert_eq!(fixture.app.reconcile_tasks(), Dirty::NO, "{QUIET}");
        let snapshot = background.snapshot();
        let task = snapshot.cards()[0].clone();
        let resident = snapshot
            .resident(&task.task_id, &task.invocation_id)
            .unwrap()
            .clone();
        let index = fixture
            .app
            .chats
            .iter()
            .position(|chat| chat.task_id().is_some_and(|id| id.as_ref() == task.task_id))
            .unwrap();
        assert!(!fixture.app.chats[index].has_task_card(&resident));
        let stale = TaskCard {
            state: "queued".into(),
            ..task.clone()
        };
        fixture.app.chats[index].handle_event(tool_start(RELAYED_CALL, "task"), None);
        fixture.app.chats[index].handle_event(
            AgentEvent::ToolDone(Box::new(ToolDoneEvent {
                is_error: false,
                output: ToolOutput::Tasks(vec![stale]),
                ..ToolDoneEvent::error(RELAYED_CALL.into(), String::new())
            })),
            None,
        );

        assert_eq!(fixture.app.reconcile_tasks(), Dirty::YES, "{OWED}");
        assert_eq!(background.snapshot().revision(), snapshot.revision());
        assert!(fixture.app.chats[index].has_task_card(&resident));
        assert_eq!(fixture.app.reconcile_tasks(), Dirty::NO, "{QUIET}");
        fixture.close().await;
    }));
}

#[test_case(false, false; "hidden_task")]
#[test_case(true, false; "visible_task")]
#[test_case(false, true; "hidden_task_and_workflow")]
#[test_case(true, true; "visible_task_and_workflow")]
fn idle_compact_samples_finished_background_work_before_done(
    show_reminders: bool,
    with_workflow: bool,
) {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final_with_reminders(show_reminders).await;
        let background = fixture.runtime_tasks();
        let workflow = fixture.tab.runtime_workflow(&fixture.handles).unwrap();
        let workflow_child = if with_workflow {
            let WorkflowResponse::Started(run) = workflow
                .request(WorkflowRequest::Start(LaunchRequest {
                    name: REVIEW_WORKFLOW.into(),
                    args: json!({"scope": PARENT}),
                    agent_budget: Some(WORKFLOW_BUDGET),
                }))
                .await
                .unwrap()
            else {
                panic!("workflow was not started");
            };
            Some((run.run_id, fixture.requests.recv_async().await.unwrap()))
        } else {
            None
        };
        let request = fixture.compact().await;
        let history = fixture.tab.runtime_session_history(&fixture.handles);
        let before = history.load_full();
        while let Ok(envelope) = fixture.handles.agent_rx.try_recv() {
            fixture.app.update(Msg::Agent(Box::new(envelope)));
        }
        assert_eq!(
            fixture.app.task_activity(),
            TaskActivity {
                agents: 1 + usize::from(with_workflow),
                shells: 0
            }
        );
        fixture.child.reply.send(final_response()).unwrap();
        background.notified().await;
        if let Some((run_id, child)) = workflow_child {
            child.reply.send(Err(AgentError::Channel)).unwrap();
            loop {
                let envelope = fixture.handles.agent_rx.recv_async().await.unwrap();
                let finished = matches!(
                    &envelope.event,
                    AgentEvent::Workflow(event) if matches!(
                        event.as_ref(),
                        WorkflowEvent::Snapshot(run) if run.run_id == run_id && run.status == RunStatus::Completed
                    )
                );
                fixture.app.update(Msg::Agent(Box::new(envelope)));
                if finished {
                    break;
                }
            }
        }
        assert_eq!(workflow.active_count(), 0);
        assert_eq!(background.active_count(), 0);
        copy_holds(fixture.app.runtime_in_process, || {
            fixture.app.task_activity() == TaskActivity::default()
        })
        .await;
        assert_eq!(fixture.app.task_activity(), TaskActivity::default());
        assert!(background.has_pending());
        assert!(history.load().messages == before.messages);
        request
            .reply
            .send(response(
                ContentBlock::Text {
                    text: SUMMARY.into(),
                },
                StopReason::EndTurn,
            ))
            .unwrap();
        let mut reminder = None;
        let mut summary_seen = false;
        let mut restated = false;
        let mut done = false;
        loop {
            let envelope = fixture.handles.agent_rx.recv_async().await.unwrap();
            if envelope.subagent.is_none() && envelope.run_id == fixture.app.run_id {
                match &envelope.event {
                    AgentEvent::TurnComplete(turn) => {
                        assert!(turn.message.is_compaction_summary);
                        assert!(!done);
                        summary_seen = true;
                    }
                    AgentEvent::Injected {
                        text,
                        task_event: None,
                        peer_event: None,
                        automation_event: None,
                        autopilot_event: None,
                    } if text.contains(caudra_agent::prompt::ENVIRONMENT_MARKER) => {
                        assert!(summary_seen);
                        assert!(reminder.is_none(), "{SNAPSHOT_STAYS_LAST}");
                        restated = true;
                    }
                    AgentEvent::Injected {
                        text,
                        task_event: None,
                        peer_event: None,
                        automation_event: None,
                        autopilot_event: None,
                    } => {
                        assert!(summary_seen);
                        assert!(!done);
                        assert!(reminder.is_none());
                        assert!(text.contains(EMPTY_BACKGROUND), "{text}");
                        let snapshot = history.load_full();
                        let messages = project_messages(&snapshot.messages).unwrap();
                        let last = messages.last().unwrap();
                        assert_eq!(last.first_text_content(), Some(text.as_str()));
                        assert_eq!(
                            last.standing_reminder,
                            Some(StandingReminderKind::BackgroundWork)
                        );
                        assert!(last.task_event.is_none());
                        reminder = Some(text.clone());
                    }
                    AgentEvent::Done { .. } => {
                        assert!(reminder.is_some());
                        assert!(!done);
                        done = true;
                    }
                    AgentEvent::QueueDrained => break,
                    AgentEvent::Error { message } => panic!("{message}"),
                    _ => {}
                }
            }
            assert!(
                fixture
                    .app
                    .update(Msg::Agent(Box::new(envelope)))
                    .is_empty()
            );
            fixture.app.checkpoint();
        }
        assert!(done);
        assert!(restated, "{ENVIRONMENT_RESTATED}");
        assert_eq!(fixture.app.status, Status::Idle);
        assert!(fixture.requests.is_empty());
        assert!(fixture.handles.queue.sender().is_empty());
        assert!(background.has_pending());
        let saved = AppSession::load(fixture.app.state.session.id, &fixture.app.storage).unwrap();
        let history = crate::active_session_history(&saved).unwrap();
        let messages = project_messages(&history).unwrap();
        let last = messages.last().unwrap();
        assert_eq!(
            last.standing_reminder,
            Some(StandingReminderKind::BackgroundWork)
        );
        assert_eq!(last.first_text_content(), reminder.as_deref());
        assert!(last.task_event.is_none());
        let live = fixture.app.main_chat();
        assert_eq!(
            (0..live.message_count())
                .filter(|&index| {
                    let row = live.message_at(index).unwrap();
                    row.role == DisplayRole::Injected
                        && Some(row.text.as_str()) == reminder.as_deref()
                })
                .count(),
            usize::from(show_reminders),
        );
        fixture.close().await;
    }));
}

#[test_case(Some(AgentError::Channel); "failed")]
#[test_case(Some(AgentError::Cancelled); "cancelled")]
#[test_case(None; "empty")]
fn idle_compact_does_not_snapshot_an_unsuccessful_summary(error: Option<AgentError>) {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let request = fixture.compact().await;
        let before = fixture.handles.history.load_full();
        let cancelled = matches!(error, Some(AgentError::Cancelled));
        request
            .reply
            .send(match error {
                Some(error) => Err(error),
                None => Ok(StreamResponse::default()),
            })
            .unwrap();
        loop {
            let envelope = fixture.handles.agent_rx.recv_async().await.unwrap();
            let ended = envelope.subagent.is_none()
                && match &envelope.event {
                    AgentEvent::Error { .. } => true,
                    AgentEvent::Done { reason, .. } => {
                        cancelled && *reason == DoneReason::Cancelled
                    }
                    _ => false,
                };
            assert!(!matches!(envelope.event, AgentEvent::Injected { .. }));
            assert!(ended || !matches!(envelope.event, AgentEvent::Done { .. }));
            fixture.app.update(Msg::Agent(Box::new(envelope)));
            fixture.app.checkpoint();
            if ended {
                break;
            }
        }
        assert!(matches!(fixture.app.status, Status::Error { .. }));
        assert_eq!(fixture.handles.history.load().messages, before.messages);
        assert_eq!(
            crate::active_session_history(&fixture.app.state.session).unwrap(),
            *before.messages
        );
        assert!(fixture.requests.is_empty());
        fixture.close().await;
    }));
}

#[test_case(true; "prepared_tools_already_capability_configured")]
fn prepared_task_tools_match_session_capability(supported: bool) {
    smol::block_on(bounded(async {
        let fixture = Fixture::after_final().await;
        assert_eq!(
            fixture.tab.runtime_tasks(&fixture.handles).is_some(),
            supported
        );
        let prepared = runtime_btw_prompt(&fixture.handles).load_full();
        let mut configured = prepared.tools.clone();
        configure_background(&mut configured, supported);
        assert_eq!(prepared.tools, configured);
        let definitions = prepared.tools.as_array().unwrap();
        let task = definitions
            .iter()
            .find(|tool| tool["name"] == "task")
            .unwrap();
        assert!(
            task["input_schema"]["properties"]
                .get("background")
                .is_some()
        );
        assert!(
            definitions
                .iter()
                .any(|tool| tool["name"] == "task_control")
        );
        fixture.close().await;
    }));
}

#[test_case(false, false; "next_after_result")]
#[test_case(true, false; "guide_wakes_parked_parent")]
#[test_case(false, true; "queued_plan_after_build_result")]
fn parked_parent_keeps_next_until_background_result_is_processed(guide: bool, plan: bool) {
    const NEXT: &str = "Start the next independent change.";
    const GUIDE: &str = "Include the audit finding in the current change.";
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let background = fixture.runtime_tasks();
        assert!(fixture.app.waiting_for_background());
        // The tab's loop holds its queued turns while the session's work settles.
        fixture.handles.allow_next_turn(false);
        let prompt = |text: &str| QueuedMessage {
            text: text.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        };
        if plan {
            enter_picked_plan(&mut fixture.app).await;
            let outcome = fixture.app.submit_prompt(prompt(NEXT));
            assert!(matches!(outcome, SubmitOutcome::NeedsModeDecision(_)));
            fixture.app.handle_submit_outcome(outcome);
            fixture
                .app
                .handle_mode_submission(ModeSubmissionAction::Select(ModeSubmissionChoice::Queue));
            pick_mode(&mut fixture.app, super::Mode::Build).await;
        } else {
            assert!(matches!(
                fixture.app.submit_prompt(prompt(NEXT)),
                SubmitOutcome::Queued(_)
            ));
        }
        assert_eq!(fixture.handles.queue.sender().len(), 1);
        assert!(fixture.requests.is_empty());
        if guide {
            assert!(matches!(
                fixture.app.submit_prompt_with_admission(
                    prompt(GUIDE),
                    caudra_agent::PromptAdmission::Steer
                ),
                SubmitOutcome::Queued(_)
            ));
            let request = fixture.requests.recv_async().await.unwrap();
            assert!(request.messages.iter().any(|message| {
                message
                    .first_text_content()
                    .is_some_and(|text| text.contains(GUIDE))
            }));
            fixture.respond(request).await;
            assert_eq!(background.active_count(), 1);
            assert_eq!(fixture.handles.queue.sender().len(), 1);
        }
        fixture.child.reply.send(final_response()).unwrap();
        background.notified().await;
        deliver_background(&mut fixture.app, &fixture.handles, &background);
        let request = fixture.requests.recv_async().await.unwrap();
        assert!(executes_in(&fixture.app, &fixture.handles, false).await);
        assert!(
            request
                .messages
                .iter()
                .any(|message| message.task_event.is_some())
        );
        assert!(
            !request
                .messages
                .iter()
                .any(|message| message.first_text_content() == Some(NEXT))
        );
        assert_eq!(fixture.handles.queue.sender().len(), 1);
        fixture.respond(request).await;
        let _ = fixture.app.reconcile_tasks();
        assert!(!fixture.app.has_session_work());
        fixture.handles.allow_next_turn(true);
        let request = fixture.requests.recv_async().await.unwrap();
        assert!(executes_in(&fixture.app, &fixture.handles, plan).await);
        assert!(request.messages.iter().any(|message| {
            message
                .first_text_content()
                .is_some_and(|text| text.contains(NEXT))
        }));
        request.reply.send(final_response()).unwrap();
        fixture.drain_parent().await;
        fixture.close().await;
    }));
}

/// A background task that finishes while the session moves on in place,
/// its boundary opened, reaches the session once, in a run after the
/// boundary.
#[test]
fn a_background_completion_during_a_transition_is_delivered_once() {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let background = fixture.runtime_tasks();
        let events = fixture.handles.events.subscribe();
        let history = fixture.handles.history.load().messages.to_vec();
        let rewrite_generation = fixture.app.state.session.meta.rewrite_generation;
        let receipt = fixture
            .handles
            .restore(history, rewrite_generation, None, &mut fixture.app)
            .unwrap();

        fixture.child.reply.send(final_response()).unwrap();
        background.notified().await;
        let messages = background.claim_messages().unwrap();
        let actions = fixture
            .app
            .start_mailbox_run(messages, StartedBy::Background);
        enqueue(&fixture.app, &fixture.handles, actions);
        let request = fixture.requests.recv_async().await.unwrap();
        request.reply.send(final_response()).unwrap();
        fixture.drain_parent().await;

        assert_eq!(
            request
                .messages
                .iter()
                .filter(|message| message.task_event.is_some())
                .count(),
            1
        );
        assert!(fixture.requests.is_empty());
        assert!(!background.has_pending());
        assert!(background.claim_messages().unwrap().is_empty());
        loop {
            if let SessionEvent::Boundary(snapshot) = events.recv_event_async().await.unwrap()
                && snapshot.first_run_id == receipt.boundary_run_id
            {
                break;
            }
        }
        fixture.close().await;
    }));
}

#[test_case(false; "report_after_final_while_child_runs")]
#[test_case(true; "stop_suppresses_postfinal_report")]
fn real_report_after_final_resumes_only_an_armed_parent(stopped: bool) {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let background = fixture.runtime_tasks();
        fixture
            .child
            .reply
            .send(response(
                ContentBlock::ToolUse {
                    id: REPORT_CALL.into(),
                    name: "report_to_parent".into(),
                    input: json!({"message": REPORT}),
                    thought_signature: None,
                },
                StopReason::ToolUse,
            ))
            .unwrap();
        fixture.child = fixture.requests.recv_async().await.unwrap();
        background.notified().await;
        assert_eq!(background.active_count(), 1);
        if stopped {
            fixture.app.handle_cancel();
            background.stop().await.unwrap();
            assert!(background.claim_messages().unwrap().is_empty());
            assert!(!background.has_pending());
        } else {
            deliver_background(&mut fixture.app, &fixture.handles, &background);
            let request = fixture.requests.recv_async().await.unwrap();
            assert!(
                request
                    .messages
                    .iter()
                    .any(|message| message.task_event.is_some())
            );
            request.reply.send(final_response()).unwrap();
            fixture.drain_parent().await;
            assert!(!background.has_pending());
            assert_eq!(background.active_count(), 1);
        }
        fixture.close().await;
    }));
}

#[test_case("valid", true; "current_child_survives_main_done")]
#[test_case("session", false; "foreign_session")]
#[test_case("invocation", false; "stale_invocation")]
#[test_case("child", false; "mismatched_child")]
#[test_case("missing", false; "sentinel_without_provenance")]
fn session_event_provenance_is_validated(change: &str, accepted: bool) {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let mut envelope = fixture.envelope(AgentEvent::AuthRequired {
            request_id: AUTH_REQUEST.into(),
        });
        match change {
            "session" => {
                Arc::make_mut(envelope.task.as_mut().unwrap()).session_id = SessionId::generate()
            }
            "invocation" => {
                Arc::make_mut(envelope.task.as_mut().unwrap()).invocation_id =
                    SessionId::generate().to_string()
            }
            "child" => envelope.subagent.as_mut().unwrap().parent_tool_use_id = REPORT_CALL.into(),
            "missing" => envelope.task = None,
            _ => {}
        }
        fixture.app.run_id += 1;
        fixture.app.update(Msg::Agent(Box::new(envelope)));
        assert_eq!(
            fixture.app.pending_input != super::PendingInput::None,
            accepted
        );
        fixture.close().await;
    }));
}

#[test]
fn workspace_rollback_releases_pending_reports_without_rearming() {
    smol::block_on(bounded(async {
        let fixture = Fixture::after_final().await;
        let background = fixture.runtime_tasks();
        fixture.child.reply.send(final_response()).unwrap();
        background.notified().await;
        assert!(background.has_pending());
        let transition = reserve_background_transition(&background).unwrap();
        background.rearm();
        assert!(background.claim_messages().unwrap().is_empty());
        let task_id = background.list()[0].task_id.clone();
        assert!(background.promote(&task_id).await.is_err());
        drop(transition);
        assert!(background.has_pending());
        let messages = background.claim_messages().unwrap();
        assert!(messages.iter().any(|message| message.task_event.is_some()));
        background.release_messages(&messages);
        fixture.close().await;
    }));
}

/// A checkpoint of a tab whose runtime writes the session leaves the record to the runtime.
#[test]
fn a_checkpoint_leaves_a_runtime_written_record_to_the_runtime() {
    let (mut app, handles, _history, _requests, _tab) = live_app_with(false, |_| {}, |_| {});
    let (notices, noticed) = flume::unbounded();
    app.storage_writer.listen(notices);
    crate::push_history_message(app.state.session_mut(), Message::user(PARENT.into()));

    app.checkpoint_now();
    app.storage_writer.flushed().recv().unwrap().unwrap();

    let notices: Vec<String> = noticed.try_iter().collect();
    assert!(notices.is_empty(), "{notices:?}");
    handles.cancel();
}

#[test]
fn workflow_runtime_is_bound_to_the_session_supervisor_before_tools() {
    smol::block_on(bounded(async {
        let fixture = Fixture::after_final().await;
        let background = fixture.runtime_tasks();
        let workflow = fixture.tab.runtime_workflow(&fixture.handles).unwrap();
        assert!(workflow.bind_background(background).await.is_err());
        fixture.close().await;
    }));
}

#[test_case(false; "live_invocation_receives_auth_reply")]
#[test_case(true; "stopped_invocation_rejects_queued_auth_reply")]
fn interaction_response_rechecks_invocation_liveness(stopped: bool) {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let background = fixture.runtime_tasks();
        let receiver = pending_answer(&mut fixture.app);
        let envelope = fixture.envelope(AgentEvent::AuthRequired {
            request_id: receiver.request_id().to_owned(),
        });
        fixture.app.update(Msg::Agent(Box::new(envelope)));
        if stopped {
            background.stop().await.unwrap();
            background.rearm();
        }
        fixture.app.handle_submit_with_admission(
            super::Submission::empty(),
            caudra_agent::PromptAdmission::Queue,
        );
        assert_eq!(receiver.try_recv().is_ok(), !stopped);
        fixture.close().await;
    }));
}

#[test_case(false; "invocation_changed")]
#[test_case(true; "generation_changed_under_gate")]
fn task_picker_mutations_are_async_and_fenced(generation_changed: bool) {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let background = fixture.runtime_tasks();
        let mut task = background.list().remove(0);
        let id = task.task_id.clone();
        let before = background.status(&id).unwrap().state;
        let admission = background.workflow_admission().await.unwrap();
        if !generation_changed {
            task.invocation_id.push_str("-obsolete");
        }
        fixture.app.handle_task_picker_action(
            crate::components::task_picker::TaskPickerAction::Control {
                task: Box::new(task),
                promote: false,
            },
        );
        fixture.app.update(Msg::Key(key(KeyCode::Char('x'))));
        assert!(!fixture.app.input_box.is_empty());
        if generation_changed {
            background.close_for_test();
            background.rearm();
        }
        drop(admission);
        fixture.app.flush_task_controls().await;
        assert_eq!(background.status(&id).unwrap().state, before);
        fixture.close().await;
    }));
}

#[test_case(false; "main_idle")]
#[test_case(true; "child_view")]
fn activity_counts_runtime_admission_and_settlement_without_stale_chats(child_view: bool) {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let runtime = fixture.runtime_tasks();
        let task = runtime.list().remove(0);
        let mut chats = fixture.app.chats.split_off(1);
        assert_eq!(
            fixture.app.task_activity(),
            TaskActivity {
                agents: 1,
                shells: 0
            }
        );
        assert_eq!(test_app().task_activity(), TaskActivity::default());
        fixture.app.chats.append(&mut chats);
        if child_view {
            fixture.app.focus_task(&task.task_id).unwrap();
        }
        let active_chat = fixture.app.active_chat;
        assert_eq!(fixture.app.status, Status::Idle);
        assert!(super::rendered(&mut fixture.app).contains("[tasks · 1]"));
        fixture.child.reply.send(final_response()).unwrap();
        loop {
            runtime.notified().await;
            if !runtime.status(&task.task_id).unwrap().active() {
                break;
            }
        }
        copy_holds(fixture.app.runtime_in_process, || {
            fixture.app.task_activity() == TaskActivity::default()
        })
        .await;
        assert_eq!(fixture.app.task_activity(), TaskActivity::default());
        assert_eq!(fixture.app.reconcile_tasks(), Dirty::YES, "{OWED}");
        assert!(!super::rendered(&mut fixture.app).contains("[tasks ·"));
        assert!(
            fixture
                .app
                .status_hits
                .iter()
                .all(|hit| hit.target != StatusBarHitTarget::Tasks)
        );
        assert_eq!(fixture.app.active_chat, active_chat);
        assert!(fixture.app.task_hint_text().is_some());
        fixture.close().await;
    }));
}

#[test_case(false, false; "main_shell")]
#[test_case(true, false; "child_owned_shell_in_child_chat")]
#[test_case(false, true; "stale_main_shell")]
#[test_case(true, true; "stale_child_shell")]
fn activity_shell_click_opens_shell_modal_without_switching_chat(child: bool, stale: bool) {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let runtime = fixture.runtime_tasks();
        let owner = runtime.list().remove(0);
        let scope = if child {
            fixture.app.focus_task(&owner.task_id).unwrap();
            runtime.child_scope(&owner.invocation_id)
        } else {
            runtime.main_scope()
        };
        let card = scope
            .admit_shell(
                ShellJobMetadata {
                    call_id: SHELL_CALL.into(),
                    root_call_id: SHELL_CALL.into(),
                    command: SHELL_COMMAND.into(),
                    workdir: ".".into(),
                    timeout_ms: SHELL_TIMEOUT_MS,
                    mode: "build".into(),
                    eta: None,
                },
                fixture.history.as_ref().expect(NO_HISTORY_HERE),
                |cancel, _| async move {
                    cancel.cancelled().await;
                    ToolDoneEvent::error(SHELL_CALL.into(), SHELL_PROGRESS)
                },
            )
            .await
            .unwrap();
        let admitted = TaskActivity {
            agents: 1,
            shells: 1,
        };
        copy_holds(fixture.app.runtime_in_process, || {
            fixture.app.task_activity() == admitted
        })
        .await;
        assert_eq!(fixture.app.task_activity(), admitted);
        let index = fixture.app.active_chat;
        let chats = fixture.app.chats.len();
        let hit = super::status_hit(&mut fixture.app, StatusBarHitTarget::Shells);
        fixture.app.update(super::mouse_event(
            MouseEventKind::Moved,
            hit.area.x,
            hit.area.y,
        ));
        assert_eq!(fixture.app.status_hover, Some(StatusBarHitTarget::Shells));
        if stale {
            runtime.stop().await.unwrap();
            copy_holds(fixture.app.runtime_in_process, || {
                fixture.app.task_activity() == TaskActivity::default()
            })
            .await;
            assert_eq!(fixture.app.task_activity(), TaskActivity::default());
        }
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            assert!(
                fixture
                    .app
                    .update(super::mouse_event(kind, hit.area.x, hit.area.y))
                    .is_empty()
            );
        }
        assert!(fixture.app.shell_modal.is_open());
        assert!(!fixture.app.task_picker.is_open());
        assert_eq!(fixture.app.status_hover, None);
        assert_eq!(fixture.app.active_chat, index);
        assert_eq!(fixture.app.chats.len(), chats);
        assert_eq!(fixture.app.status, Status::Idle);
        assert_eq!(
            fixture.app.shell_modal.selected_id().as_deref(),
            Some(card.task_id.as_str())
        );
        assert!(super::rendered_wide(&mut fixture.app, 140).contains(SHELL_COMMAND));
        if !stale {
            assert!(runtime.status(&card.task_id).unwrap().active());
            fixture.app.update(Msg::Key(KeyEvent::new(
                KeyCode::Char('k'),
                KeyModifiers::CONTROL,
            )));
            fixture.app.flush_task_controls().await;
            assert!(matches!(
                runtime.status(&card.task_id).unwrap().state.as_str(),
                "cancelling" | "cancelled"
            ));
            assert!(
                runtime.status(&owner.task_id).unwrap().active(),
                "stopping a shell leaves its owner running"
            );
            assert!(fixture.app.shell_modal.is_open());
            runtime.stop().await.unwrap();
        }
        fixture.app.shell_modal.close();
        copy_holds(fixture.app.runtime_in_process, || {
            fixture.app.task_activity() == TaskActivity::default()
        })
        .await;
        assert_eq!(fixture.app.task_activity(), TaskActivity::default());
        super::rendered(&mut fixture.app);
        assert!(fixture.app.status_hits.iter().all(|hit| {
            !matches!(
                hit.target,
                StatusBarHitTarget::Tasks | StatusBarHitTarget::Shells
            )
        }));
        fixture.close().await;
    }));
}

#[test_case(false, false; "main_shell")]
#[test_case(false, true; "main_batched_shell")]
#[test_case(true, false; "child_shell")]
#[test_case(true, true; "child_batched_shell")]
fn shell_jobs_route_after_receipt_without_creating_chats(child: bool, batch: bool) {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let runtime = fixture.runtime_tasks();
        let owner = runtime.list().remove(0);
        let scope = if child {
            runtime.child_scope(&owner.invocation_id)
        } else {
            runtime.main_scope()
        };
        let call_id = if batch {
            format!("{SHELL_CALL}:0")
        } else {
            SHELL_CALL.into()
        };
        let card = scope
            .admit_shell(
                ShellJobMetadata {
                    call_id: call_id.clone(),
                    root_call_id: SHELL_CALL.into(),
                    command: SHELL_COMMAND.into(),
                    workdir: ".".into(),
                    timeout_ms: SHELL_TIMEOUT_MS,
                    mode: "build".into(),
                    eta: None,
                },
                fixture.history.as_ref().expect(NO_HISTORY_HERE),
                |cancel, _| async move {
                    cancel.cancelled().await;
                    ToolDoneEvent::error(SHELL_CALL.into(), SHELL_PROGRESS)
                },
            )
            .await
            .unwrap();
        copy_holds(fixture.app.runtime_in_process, || {
            fixture.app.task_activity().shells == 1
        })
        .await;
        let index = if child {
            fixture
                .app
                .chats
                .iter()
                .position(|chat| {
                    chat.task_id()
                        .is_some_and(|id| id.as_ref() == owner.task_id)
                })
                .unwrap()
        } else {
            0
        };
        let chats = fixture.app.chats.len();
        let start = if batch {
            super::batch_roster(SHELL_CALL, 1)
        } else {
            super::tool_start(SHELL_CALL, "shell")
        };
        let mut output = ToolOutput::Tasks(vec![card.clone()]);
        if let AgentEvent::ToolStart(start) = &start
            && let Some(ToolOutput::Batch { entries, .. }) = &start.output
        {
            let mut entries = entries.clone();
            entries[0].tool = "shell".into();
            entries[0].status = BatchToolStatus::Success;
            entries[0].output = Some(output);
            output = ToolOutput::Batch {
                entries,
                text: String::new(),
            };
        }
        fixture.app.chats[index].handle_event(start, None);
        let provenance = Arc::new(TaskProvenance {
            session_id: runtime.session_id(),
            task_id: card.task_id.clone(),
            invocation_id: card.invocation_id.clone(),
        });
        let owner_info = child.then(|| {
            fixture
                .envelope(AgentEvent::AuthRequired {
                    request_id: AUTH_REQUEST.into(),
                })
                .subagent
                .unwrap()
        });
        let envelope = |event| {
            Msg::Agent(Box::new(Envelope {
                event,
                subagent: owner_info.clone(),
                run_id: BACKGROUND_EVENT_RUN_ID,
                workflow: None,
                task: Some(Arc::clone(&provenance)),
            }))
        };
        fixture
            .app
            .update(envelope(AgentEvent::TaskAdmitted(card.clone())));
        let mut done = ToolDoneEvent::error(SHELL_CALL.into(), SHELL_PROGRESS);
        done.is_error = false;
        done.output = output;
        fixture.app.chats[index].handle_event(AgentEvent::ToolDone(Box::new(done)), None);
        fixture.app.run_id += 1;
        fixture.app.update(envelope(super::progress_event(
            SubagentActivity::tool(Arc::from("shell"), SHELL_PROGRESS),
            1,
        )));
        fixture.app.active_chat = index;
        assert!(super::rendered(&mut fixture.app).contains(SHELL_PROGRESS));
        let mut stale = provenance.as_ref().clone();
        stale.invocation_id.push_str("-stale");
        fixture.app.update(Msg::Agent(Box::new(Envelope {
            event: super::progress_event(
                SubagentActivity::tool(Arc::from("shell"), STALE_SHELL_PROGRESS),
                2,
            ),
            subagent: owner_info.clone(),
            run_id: BACKGROUND_EVENT_RUN_ID,
            workflow: None,
            task: Some(Arc::new(stale)),
        })));
        assert!(!super::rendered(&mut fixture.app).contains(STALE_SHELL_PROGRESS));
        let activity = fixture.app.state.session.meta.activity.clone();
        fixture.app.update(envelope(AgentEvent::Done {
            usage: Default::default(),
            num_turns: 0,
            reason: DoneReason::EndTurn,
        }));
        assert_eq!(fixture.app.state.session.meta.activity, activity);
        assert_eq!(fixture.app.chats.len(), chats);
        assert!(
            fixture
                .app
                .tasks()
                .iter()
                .any(|task| task.id.as_ref() == card.task_id)
        );
        fixture
            .app
            .execute_task_control(&format!("status {}", card.task_id));
        fixture.app.update(Msg::Key(key(KeyCode::Enter)));
        assert!(fixture.app.shell_modal.is_open());
        assert!(!fixture.app.task_picker.is_open());
        assert_eq!(
            fixture.app.shell_modal.selected_id().as_deref(),
            Some(card.task_id.as_str())
        );
        assert_eq!(fixture.app.active_chat, index);
        assert_eq!(fixture.app.chats.len(), chats);
        assert_eq!(fixture.app.status, Status::Idle);
        fixture
            .app
            .execute_task_control(&format!("cancel {}", card.task_id));
        fixture.app.flush_task_controls().await;
        assert!(matches!(
            runtime.status(&card.task_id).unwrap().state.as_str(),
            "cancelling" | "cancelled"
        ));
        fixture.close().await;
        assert!(!runtime.status(&card.task_id).unwrap().active());
    }));
}

const SAVE_FAILURE_HELD_WAKES: &str =
    "a save that failed after a clean run must not keep a task's result from waking the tab";

/// The parent's run ends cleanly and its save fails, as a locked database fails it. The child
/// it left running then finishes, and its result wakes the tab without a prompt.
#[test]
fn a_task_that_finishes_after_a_failed_save_wakes_the_tab() {
    const DATABASE_LOCKED: &str = "database is locked";
    smol::block_on(bounded(async {
        let (app, handles, history, requests, tab) = live_app(true);
        let writer = SessionWriter::shared(&app.storage);
        let mut fixture = Fixture::launched_with(app, handles, history, requests, tab, || {
            writer.fail_next_save_sync(StorageError::Io(io::Error::other(DATABASE_LOCKED)).into());
        })
        .await;
        assert!(!fixture.app.wakes_held(), "{SAVE_FAILURE_HELD_WAKES}");
        let background = fixture.runtime_tasks();
        fixture.child.reply.send(final_response()).unwrap();
        background.notified().await;
        deliver_background(&mut fixture.app, &fixture.handles, &background);
        let woken = fixture.requests.recv_async().await.unwrap();
        fixture.respond(woken).await;
        fixture.close().await;
    }));
}

#[test]
fn mode_selection_preserves_owned_children_and_result_delivery() {
    smol::block_on(bounded(async {
        let mut fixture = Fixture::after_final().await;
        let background = fixture.runtime_tasks();
        assert!(reserve_background_transition(&background).is_err());
        let task_id = background.list()[0].task_id.clone();
        let generation = background.generation();
        assert!(background.promote(&task_id).await.is_ok());
        fixture.app.enter_plan();
        assert_eq!(fixture.app.state.mode, super::Mode::Plan);
        assert_eq!(background.active_count(), 1);
        assert_eq!(background.generation(), generation);
        assert!(!fixture.app.automatic_wakes_suppressed);
        assert!(reserve_background_transition(&background).is_err());
        fixture.child.reply.send(final_response()).unwrap();
        background.notified().await;
        deliver_background(&mut fixture.app, &fixture.handles, &background);
        let request = fixture.requests.recv_async().await.unwrap();
        assert!(!fixture.handles.execution_mode.load().is_planning());
        request.reply.send(final_response()).unwrap();
        fixture.drain_parent().await;
        assert_eq!(background.status(&task_id).unwrap().state, SUCCEEDED);
        assert_eq!(fixture.app.state.mode, super::Mode::Plan);
        fixture.close().await;
    }));
}

/// A tool's live buffer, as a shell's output, reaches the tab while the call runs, with the lines
/// it gains after the call published it.
mod live_buffer {
    use std::borrow::Cow;
    use std::path::Path;
    use std::sync::Arc;

    use caudra_agent::tools::registry::{
        ExecFuture, HeaderFuture, HeaderResult, ParseError, Tool, ToolExecResult, ToolInvocation,
    };
    use caudra_agent::tools::test_support::NamedMock;
    use caudra_agent::tools::{
        DescriptionContext, ToolContext, ToolEffect, ToolLive, ToolRegistry,
    };
    use caudra_agent::{AgentEvent, SharedBuf, SnapshotLine, ToolOutput};
    use caudra_providers::{ContentBlock, StopReason};
    use serde_json::{Value, json};

    use super::{
        Msg, PARENT, QueuedMessage, SubmitOutcome, bounded, comes_to_hold, enqueue, live_app_with,
        response,
    };

    const STREAM_TOOL: &str = "stream";
    const STREAM_CALL: &str = "stream-call";
    const PRINTED: &str = "printed while the call runs";
    const STREAMED: &str = "streamed";
    const STREAMED_REPLY: &str = "Streamed.";
    const NEVER_GREW: &str =
        "a tab's live tool buffer shows what the call printed before the call settles";
    const PRINTED_EARLY: &str = "the call prints only once the test tells it to";

    /// A call that publishes its live buffer, prints into it once told to, and settles once
    /// told to.
    struct Streams {
        print: flume::Receiver<()>,
        settle: flume::Receiver<()>,
    }

    impl Tool for Streams {
        fn name(&self) -> &str {
            STREAM_TOOL
        }

        fn description(&self, _: &DescriptionContext) -> Cow<'_, str> {
            STREAMED.into()
        }

        fn schema(&self) -> Value {
            json!({"type": "object"})
        }

        fn parse(&self, _: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
            Ok(Box::new(Self {
                print: self.print.clone(),
                settle: self.settle.clone(),
            }))
        }
    }

    impl ToolInvocation for Streams {
        fn start_header(&self, _root: &Path) -> HeaderFuture {
            HeaderFuture::Ready(HeaderResult::plain(STREAMED.into()))
        }

        fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
            Box::pin(async move {
                let buffer = Arc::new(SharedBuf::new());
                if let Some(sink) = &ctx.live_sink {
                    sink.send(ToolLive::Buf(Arc::clone(&buffer))).unwrap();
                }
                let _ = self.print.recv_async().await;
                buffer.append(SnapshotLine::plain(PRINTED.into()));
                let _ = self.settle.recv_async().await;
                ToolExecResult::from(Ok::<_, String>(ToolOutput::Plain(STREAMED.into())))
            })
        }
    }

    fn printed(buffer: &SharedBuf) -> bool {
        buffer
            .state()
            .lines
            .iter()
            .any(|line| line.spans.iter().any(|span| span.text == PRINTED))
    }

    #[test]
    fn a_tabs_live_tool_buffer_grows_before_the_call_settles() {
        smol::block_on(bounded(async {
            let (print, printing) = flume::bounded(1);
            let (settle, settling) = flume::bounded(1);
            let (mut app, handles, _history, requests, _tab) = live_app_with(
                false,
                |tab| {
                    let registry = ToolRegistry::new();
                    registry
                        .register_audited(
                            Arc::new(Streams {
                                print: printing,
                                settle: settling,
                            }),
                            NamedMock::source(),
                            ToolEffect::ReadOnly,
                        )
                        .unwrap();
                    tab.registry = Arc::new(registry);
                },
                |_| {},
            );
            let SubmitOutcome::Started(actions) = app.submit_prompt(QueuedMessage {
                text: PARENT.into(),
                images: Vec::new(),
                mentions: Vec::new(),
                commits: Vec::new(),
                paste_ranges: Vec::new(),
            }) else {
                panic!("parent prompt was not admitted");
            };
            enqueue(&app, &handles, actions);
            let call = ContentBlock::ToolUse {
                id: STREAM_CALL.into(),
                name: STREAM_TOOL.into(),
                input: json!({}),
                thought_signature: None,
            };
            let request = requests.recv_async().await.unwrap();
            request
                .reply
                .send(response(call, StopReason::ToolUse))
                .unwrap();
            let shown = loop {
                let envelope = handles.agent_rx.recv_async().await.unwrap();
                let live = match &envelope.event {
                    AgentEvent::LiveToolBuf { id, body } if id == STREAM_CALL => {
                        Some(Arc::clone(body))
                    }
                    _ => None,
                };
                app.update(Msg::Agent(Box::new(envelope)));
                if let Some(live) = live {
                    break live;
                }
            };
            let before = printed(&shown);
            print.send(()).unwrap();
            let grew = comes_to_hold(|| printed(&shown)).await;
            settle.send(()).unwrap();
            requests
                .recv_async()
                .await
                .unwrap()
                .reply
                .send(response(
                    ContentBlock::Text {
                        text: STREAMED_REPLY.into(),
                    },
                    StopReason::EndTurn,
                ))
                .unwrap();
            loop {
                let envelope = handles.agent_rx.recv_async().await.unwrap();
                let done = envelope.subagent.is_none()
                    && matches!(envelope.event, AgentEvent::Done { .. });
                app.update(Msg::Agent(Box::new(envelope)));
                if done {
                    break;
                }
            }
            handles.cancel();

            assert!(!before, "{PRINTED_EARLY}");
            assert!(grew, "{NEVER_GREW}");
        }));
    }
}
