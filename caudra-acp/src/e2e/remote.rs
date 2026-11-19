//! A tab that opens a session another host runs, across an in-memory link to that host's
//! native channel, shows each section the host's own tab shows.

use std::fmt::Debug;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use caudra_agent::context::ContextKey;
use caudra_agent::native::{Project, TRANSCRIPT_CHUNK_ITEMS};
use caudra_agent::peers::PeerCommand;
use caudra_agent::permissions::PermissionAnswer;
use caudra_agent::session::control::{
    AgentCommand, AsideRequest, AutopilotRequest, CancelTarget, ControlError, ControlReply,
    Controller, GoalRequest, LiveCommand, QueuePrompt, QueueRequest, Restored, SessionCommand,
    SessionControl, SessionModel, SessionRequest, TaskOperation, TaskTarget, Transition,
    WorkspaceRebindTarget,
};
use caudra_agent::session::query::{QueryAnswer, Revisioned, SessionQuery, ToolsPreviewSelection};
use caudra_agent::session::scheduler::DeliveryReport;
use caudra_agent::session::snapshot::SessionStateChange;
use caudra_agent::session::{ModelSlot, NativeSubscription, SequencedEnvelope, SessionEvents};
use caudra_agent::tools::PathLocks;
use caudra_agent::types::{AgentEvent, Answerer, HOST_EVENT_RUN_ID};
use caudra_agent::{
    AgentInput, AgentMode, HistorySnapshot, McpCommand, PromptAdmission, StoredSession,
};
use caudra_automation::request::{AutomationRequest, SessionSignal};
use caudra_config::PermissionsConfig;
use caudra_providers::model::Model;
use caudra_providers::provider::{BoxFuture, Provider};
use caudra_providers::{
    AgentError, CacheKey, Message, ModelInfo, ProviderEvent, RequestOptions, StreamResponse,
    ThinkingConfig,
};
use caudra_storage::StateDir;
use caudra_storage::autopilot::AutopilotStopper;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::SessionLease;
use caudra_workflow::WorkflowRequest;
use flume::{Receiver, Sender};
use futures::io::AsyncReadExt;
use serde_json::Value;
use smol::{Task, Timer, future};
use test_case::test_case;

use super::Host;
use super::native::{PROJECT, open_tab};
use super::tab_inputs::{SANDBOX_CWD, TAB_SANDBOX};
use crate::lifecycle::STOP_WITHIN;
use crate::native::{
    COPY_NOT_SERVED, FORK_ADOPTION_INTENT, LinkControllers, NativeLink, OperationIds,
    WireQueryAnswer, attach,
};
use crate::owner::NativeAttachment;
use crate::server::{Open, TabParams};
use crate::tabs::Publication;
use crate::test_link::{MemoryLink, native_channels};
use crate::test_support::{
    FRAME_TIMEOUT, SELECTED_SPEC, guidance_input, history_items, hold_task, permission_manager,
};

const CONTROLLER: &str = "remote-tab";
/// Shorter than the link's own cut of a channel left open, so only a channel the tab ended
/// ends within it.
const LET_GO_WITHIN: Duration = Duration::from_secs(5);
const STORED_ITEMS: usize = 2 * TRANSCRIPT_CHUNK_ITEMS + 1;
const SAID: &str = "said on the host";
const SHOWN_ONLY: &str = "a remote tab's own model only shows, it never runs";
const NO_EVENT: &str = "a tab hears the event its session published";
const SECTION_DIVERGED: &str = "a remote tab must show each section the host's tab shows";
const STILL_SERVING: &str = "closing a remote tab must let go of its channel";
const STILL_OPEN: &str = "a remote tab whose channel dropped must see its session close";
const NOT_ASKED: &str = "a tab's control takes what its front end asks";
const NO_ANSWER: &str = "a tab's control answers what it took";
const ANSWER_DIVERGED: &str = "a remote tab must hear the answer the host's tab hears";
const STATE_DIVERGED: &str = "a remote tab's command must leave the session as the host's tab's";
const NOT_A_SERVER: &str = "no-such-server";
const NO_RUN: u64 = 999;
const NOT_A_TASK: &str = "no-such-task";
/// A directory the sandbox workspace does not resolve.
const OUTSIDE_THE_SANDBOX: &str = "elsewhere";
const NOT_QUEUED: &str = "a tab's prompt must be queued";
const NOT_RECONCILED: &str = "the host's session reconciles its record as it opens";
const GUIDED_TASK: &str = "guided-task";
const GUIDANCE_UNLISTED: &str =
    "a remote tab must list the guidance its host's task waits on once it joined";
const NOT_MOVED: &str = "a move the remote workspace refuses leaves the session where it was";

/// The model a remote tab shows, which never runs: the host runs the session.
pub(crate) fn shown() -> Arc<ArcSwap<ModelSlot>> {
    Arc::new(ArcSwap::from_pointee(ModelSlot {
        model: Model::from_spec(SELECTED_SPEC).unwrap(),
        provider: Arc::new(Shown),
        home: None,
    }))
}

struct Shown;

impl Provider for Shown {
    fn stream_message<'a>(
        &'a self,
        _: &'a Model,
        _: &'a [Message],
        _: &'a str,
        _: &'a Value,
        _: &'a Sender<ProviderEvent>,
        _: RequestOptions,
        _: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async {
            Err(AgentError::Config {
                message: SHOWN_ONLY.into(),
            })
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// The host's own tab of a stored session whose transcript takes several chunks, published
/// for a link to join.
fn host_tab(host: &Host, cwd: &Path) -> (NativeAttachment, Publication) {
    let mut session = StoredSession::new(SELECTED_SPEC, &cwd.to_string_lossy());
    let messages: Vec<Message> = (0..STORED_ITEMS)
        .map(|index| Message::user(index.to_string()))
        .collect();
    session.replace_messages(history_items(&messages));
    let lease = Arc::new(SessionLease::acquire(&StateDir::resolve().unwrap(), session.id).unwrap());
    let opener = smol::block_on(host.host.open_native(
        Open::Attach {
            session: Box::new(session),
            lease,
            cwd: cwd.into(),
            plan: None,
        },
        TabParams::default(),
    ))
    .unwrap();
    let id = session_of(&opener);
    let publication = smol::block_on(host.host.publisher().publish(id, AgentMode::Build)).unwrap();
    (opener, publication)
}

fn session_of(attachment: &NativeAttachment) -> SessionId {
    attachment.events.snapshot.session_id.unwrap()
}

/// What a tab of another process opens `opener`'s session as, across an in-memory link the
/// host serves on its end until the tab lets go.
fn remote_tab(host: &Host, opener: &NativeAttachment) -> (NativeAttachment, MemoryLink, Task<()>) {
    let id = session_of(opener);
    let joined = smol::block_on(
        host.host
            .open_native(Open::Running { session: id }, TabParams::default()),
    )
    .unwrap();
    let link = NativeLink::admit(joined, None, false).unwrap();
    let (running, tab_end, host_end) = native_channels(id.to_string());
    let serving = smol::spawn(async move {
        let (input, output) = host_end.split();
        link.serve(
            &LinkControllers::default(),
            CONTROLLER.into(),
            input,
            output,
        )
        .await;
    });
    let mut tab = TabParams::default();
    tab.runtime.model = Some(shown());
    tab.runtime.permissions = Some(permission_manager());
    tab.runtime.path_locks = Some(PathLocks::fresh());
    let (input, output) = tab_end.split();
    let remote = within(attach(
        input,
        output,
        &tab,
        Arc::new(OperationIds::default()),
    ))
    .unwrap();
    (remote, running, serving)
}

fn within<T>(work: impl Future<Output = T>) -> T {
    smol::block_on(future::or(work, async {
        Timer::after(FRAME_TIMEOUT).await;
        panic!("{NO_EVENT}");
    }))
}

/// Whether `serving` ended before the link would have cut a channel nobody ended.
fn let_go(serving: Task<()>) -> bool {
    smol::block_on(future::or(
        async {
            serving.await;
            true
        },
        async {
            Timer::after(LET_GO_WITHIN).await;
            false
        },
    ))
}

fn heard(events: &NativeSubscription) -> SequencedEnvelope {
    within(async { events.recv_sequenced_async().await.expect(NO_EVENT) })
}

fn history_json(history: &HistorySnapshot) -> Value {
    serde_json::to_value((
        history.epoch,
        history.rewrite_generation,
        history.messages.as_ref(),
    ))
    .unwrap()
}

/// Every section the host's tab reads, as `attachment` holds it.
fn sections(attachment: &NativeAttachment, event: &SequencedEnvelope) -> Value {
    let reads = &attachment.reads;
    serde_json::json!({
        "snapshot": reads.events.snapshot().project(),
        "history": history_json(&reads.shares.history.load()),
        "effective_model": reads.shares.effective_model_slot.load().project(),
        "execution_mode": reads.shares.execution_mode.load().project(),
        "event": (event.sequence, event.epoch, event.envelope.project()),
    })
}

/// What the host's session shows its controllers, apart from where its events stand.
fn host_state(opener: &NativeAttachment) -> Value {
    let reads = &opener.reads;
    let snapshot = reads.events.snapshot();
    serde_json::json!({
        "state": format!("{:?}", (snapshot.state, snapshot.queue)),
        "effective_model": reads.shares.effective_model_slot.load().project(),
        "execution_mode": reads.shares.execution_mode.load().project(),
    })
}

/// What `control` answered `command` with, as a front end tells answers apart.
fn answer<T: Debug>(
    control: &dyn SessionControl,
    command: impl FnOnce(ControlReply<T>) -> SessionCommand,
) -> String {
    answer_as(control, command, |answered| answered)
}

/// [`answer`] for an answer a front end tells apart by what `view` shows of it.
fn answer_as<T, V: Debug>(
    control: &dyn SessionControl,
    command: impl FnOnce(ControlReply<T>) -> SessionCommand,
    view: impl FnOnce(T) -> V,
) -> String {
    asked_as(control, |reply| command(reply).into(), view)
}

/// What `control` answered `request` with, for a request beside the session's commands.
fn asked<T: Debug>(
    control: &dyn SessionControl,
    request: impl FnOnce(ControlReply<T>) -> SessionRequest,
) -> String {
    asked_as(control, request, |answered| answered)
}

fn asked_as<T, V: Debug>(
    control: &dyn SessionControl,
    request: impl FnOnce(ControlReply<T>) -> SessionRequest,
    view: impl FnOnce(T) -> V,
) -> String {
    let (reply, replied) = ControlReply::channel();
    control.request(request(reply)).expect(NOT_ASKED);
    let answered = within(replied.recv_async()).expect(NO_ANSWER);
    format!(
        "{:?}",
        answered.map(view).map_err(|error| error.to_string())
    )
}

/// [`answer`] for a new title, once the host's session announced it: the session answers
/// before its controllers hear the title.
fn titled(control: &dyn SessionControl, events: &SessionEvents) -> String {
    let heard = events.subscribe_envelopes();
    let answered = answer(control, |reply| SessionCommand::SetTitle {
        title: SAID.into(),
        reply,
    });
    within(async {
        while !matches!(
            heard
                .recv_sequenced_async()
                .await
                .expect(NO_EVENT)
                .envelope
                .event,
            AgentEvent::SessionState(ref change) if matches!(**change, SessionStateChange::Title { .. })
        ) {}
    });
    answered
}

/// Stops the session's work, and waits until the stop holds its wakes. The stop lands after
/// its answer, and a second stop finds them held already.
fn stopped(control: &dyn SessionControl, events: &SessionEvents) -> String {
    let heard = events.subscribe_envelopes();
    let answered = answer(control, |reply| SessionCommand::CancelRun {
        target: CancelTarget::Current,
        reply,
    });
    if !events.snapshot().state.wakes.suppressed() {
        within(async {
            while !matches!(
                heard
                    .recv_sequenced_async()
                    .await
                    .expect(NO_EVENT)
                    .envelope
                    .event,
                AgentEvent::SessionState(ref change) if matches!(**change, SessionStateChange::Wakes(_))
            ) {}
        });
    }
    answered
}

/// A run of a background task the session never started.
/// What `control` reads for `query`, as the wire shows the answer. Its revision orders the
/// host's reads, which a second read may have moved on.
fn read(control: &dyn SessionControl, query: SessionQuery) -> String {
    answer_as(
        control,
        |reply| SessionCommand::Query { query, reply },
        |answered: Revisioned<QueryAnswer>| WireQueryAnswer::from(answered.value),
    )
}

fn tools_preview() -> SessionQuery {
    let model = Model::from_spec(SELECTED_SPEC).unwrap();
    SessionQuery::ToolsPreview(Box::new(ToolsPreviewSelection {
        profile: String::new(),
        model: model.clone(),
        chat_model: model,
        thinking: ThinkingConfig::Off,
        mode: AgentMode::Build,
        session_plan: false,
        cwd: SANDBOX_CWD.into(),
    }))
}

fn no_task() -> TaskTarget {
    TaskTarget {
        task_id: NOT_A_TASK.into(),
        invocation_id: NOT_A_TASK.into(),
        generation: 0,
    }
}

fn shown_model(model: SessionModel) -> (String, String, bool) {
    (model.model.spec(), model.thinking.to_string(), model.fast)
}

fn shown_restore(restored: Restored) -> impl Debug {
    let report = restored.report.map(|report| {
        (
            report.notice,
            report.files_moved,
            report.history_head,
            report.pending_revert.is_some(),
            report.conversation.is_some(),
        )
    });
    (restored.outcome, report)
}

/// Closes both tabs and the host, answering whether the host let go of the remote tab's
/// channel once it closed.
fn close_all(
    host: Host,
    opener: NativeAttachment,
    remote: NativeAttachment,
    running: MemoryLink,
    serving: Task<()>,
) -> bool {
    within(remote.session.unwrap().close());
    let let_go = let_go(serving);
    drop(running);
    if let Some(session) = opener.session {
        smol::block_on(session.close());
    }
    host.shutdown();
    let_go
}

#[test]
fn a_remote_tab_shows_each_section_the_hosts_tab_shows() {
    super::isolated(|| {
        let host = Host::for_tabs_with(None, None, STOP_WITHIN, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, _publication) = host_tab(&host, &cwd);
        let local = opener.reads.events.subscribe_envelopes();
        let (remote, running, serving) = remote_tab(&host, &opener);

        opener
            .reads
            .events
            .sender(HOST_EVENT_RUN_ID)
            .send(AgentEvent::TextDelta { text: SAID.into() })
            .unwrap();
        let shown_locally = sections(&opener, &heard(&local));
        let shown_remotely = sections(&remote, &heard(&remote.events));
        let let_go = close_all(host, opener, remote, running, serving);

        assert_eq!(shown_remotely, shown_locally, "{SECTION_DIVERGED}");
        assert!(let_go, "{STILL_SERVING}");
    });
}

/// What `attachment`'s copy of its host's queue lists waiting for [`GUIDED_TASK`].
fn guidance_listed(attachment: &NativeAttachment) -> Option<Vec<String>> {
    let listing = attachment
        .reads
        .copied
        .as_ref()?
        .queue
        .task_listing(GUIDED_TASK)?;
    Some(listing.items.into_iter().map(|item| item.text).collect())
}

#[test]
fn a_remote_tab_lists_its_hosts_task_guidance_after_the_snapshot() {
    super::isolated(|| {
        let host = Host::for_tabs_with(None, None, STOP_WITHIN, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, _publication) = host_tab(&host, &cwd);
        let registry = opener.reads.task_guidance.clone().expect(GUIDANCE_UNLISTED);
        let (_queue, _reader) = hold_task(&registry, GUIDED_TASK);
        registry
            .guide(GUIDED_TASK, guidance_input(SAID), false, None)
            .expect(GUIDANCE_UNLISTED);
        let (remote, running, serving) = remote_tab(&host, &opener);
        let notices = remote
            .reads
            .copied
            .as_ref()
            .expect(GUIDANCE_UNLISTED)
            .queue
            .notices()
            .clone();

        let listed = within(async {
            loop {
                if let Some(listed) = guidance_listed(&remote) {
                    return listed;
                }
                notices.recv_async().await.expect(NO_EVENT);
            }
        });
        let own_registry = remote.reads.task_guidance.is_some();
        let let_go = close_all(host, opener, remote, running, serving);

        assert_eq!(listed, [SAID], "{GUIDANCE_UNLISTED}");
        assert!(!own_registry, "{GUIDANCE_UNLISTED}");
        assert!(let_go, "{STILL_SERVING}");
    });
}

/// The reconcile a tab holds once its session's runtime reported it.
fn reconciled(attachment: &NativeAttachment) -> Option<Value> {
    let (report, _) = attachment.reads.tab_reports.reconcile.follow();
    report.map(|report| serde_json::to_value(report.project()).unwrap())
}

#[test]
fn a_remote_tab_joined_after_a_reconcile_holds_the_one_its_hosts_tab_took_up() {
    super::isolated(|| {
        let host = Host::for_tabs_with(None, None, STOP_WITHIN, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, _publication) = host_tab(&host, &cwd);
        let (remote, running, serving) = remote_tab(&host, &opener);

        let taken_up = reconciled(&opener);
        let held = reconciled(&remote);
        let let_go = close_all(host, opener, remote, running, serving);

        assert!(taken_up.is_some(), "{NOT_RECONCILED}");
        assert_eq!(held, taken_up, "{SECTION_DIVERGED}");
        assert!(let_go, "{STILL_SERVING}");
    });
}

#[test]
fn a_remote_tab_hears_each_report_its_hosts_runtime_makes_after_it_joined() {
    super::isolated(|| {
        let host = Host::for_tabs_with(None, None, STOP_WITHIN, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, _publication) = host_tab(&host, &cwd);
        let (remote, running, serving) = remote_tab(&host, &opener);
        let hosts = opener.reads.tab_reports.delivery.subscribe();
        let remotes = remote.reads.tab_reports.delivery.subscribe();

        opener
            .reads
            .tab_reports
            .delivery
            .publish(&DeliveryReport::StopFailed(SAID.into()));
        let heard_locally = within(hosts.recv_async()).expect(NO_EVENT);
        let heard_remotely = within(remotes.recv_async()).expect(NO_EVENT);
        let let_go = close_all(host, opener, remote, running, serving);

        assert_eq!(heard_remotely, heard_locally, "{SECTION_DIVERGED}");
        assert!(let_go, "{STILL_SERVING}");
    });
}

/// Queues a prompt through `control`, as a tab does.
fn submit(control: &dyn SessionControl) {
    let input = AgentInput {
        paste_ranges: Vec::new(),
        message: SAID.into(),
        message_id: None,
        mode: AgentMode::Build,
        plan: None,
        images: Vec::new(),
        documents: Vec::new(),
        mentions: Vec::new(),
        commits: Vec::new(),
        preamble: Vec::new(),
        thinking: ThinkingConfig::default(),
        fast: false,
        prompt: None,
        resume: false,
    };
    let (reply, replied) = ControlReply::channel();
    control
        .request(SessionRequest::Command(SessionCommand::Queue(
            QueueRequest::Submit {
                prompt: QueuePrompt::Prepared(Box::new(input)),
                admission: PromptAdmission::Queue,
                controller: None,
                plan_choice: None,
                reply,
            },
        )))
        .expect(NOT_ASKED);
    within(replied.recv_async())
        .expect(NO_ANSWER)
        .expect(NOT_QUEUED);
}

#[test]
fn a_remote_tab_hears_its_own_prompt_as_the_hosts_tab_hears_its_own() {
    super::isolated(|| {
        let host = Host::for_tabs_with(None, None, STOP_WITHIN, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, _publication) = host_tab(&host, &cwd);
        let (remote, running, serving) = remote_tab(&host, &opener);
        let hosts = opener.reads.tab_reports.person_prompts.subscribe();
        let remotes = remote.reads.tab_reports.person_prompts.subscribe();
        let prompter = |heard: &Receiver<Option<Controller>>| {
            within(heard.recv_async())
                .expect(NO_EVENT)
                .map(|controller| controller.label)
        };

        submit(&*remote.control);
        let remote_own = prompter(&remotes);
        let remote_at_host = prompter(&hosts);
        submit(&*opener.control);
        let host_own = prompter(&hosts);
        let let_go = close_all(host, opener, remote, running, serving);

        assert_eq!(
            remote_at_host.as_deref(),
            Some(CONTROLLER),
            "{SECTION_DIVERGED}"
        );
        assert_eq!(remote_own, host_own, "{SECTION_DIVERGED}");
        assert!(let_go, "{STILL_SERVING}");
    });
}

#[test]
fn a_remote_tab_whose_channel_dropped_closes_asks_nothing_more_and_is_never_served_on() {
    super::isolated(|| {
        let host = Host::for_tabs_with(None, None, STOP_WITHIN, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, _publication) = host_tab(&host, &cwd);
        let (remote, running, serving) = remote_tab(&host, &opener);

        smol::block_on(serving.cancel());
        drop(running);
        let closed = within(async { remote.events.recv_event_async().await.is_err() });
        let asked = remote
            .control
            .request(SessionRequest::Command(SessionCommand::SetTitle {
                title: SAID.into(),
                reply: ControlReply::ignored(),
            }));
        let served = NativeLink::admit(remote, None, false).err();
        if let Some(session) = opener.session {
            smol::block_on(session.close());
        }
        host.shutdown();

        assert!(closed, "{STILL_OPEN}");
        assert!(matches!(asked, Err(ControlError::Closed)), "{asked:?}");
        assert_eq!(served.as_deref(), Some(COPY_NOT_SERVED));
    });
}

#[test_case(|control, _| answer_as(control, |reply| SessionCommand::SetModel { spec: SELECTED_SPEC.into(), reply }, shown_model) ; "model")]
#[test_case(|control, _| answer(control, |reply| SessionCommand::SetFast { fast: true, reply }) ; "fast")]
#[test_case(titled ; "title")]
#[test_case(|control, _| answer_as(control, |reply| SessionCommand::Unrevert { reply }, shown_restore) ; "restore")]
#[test_case(|control, _| answer(control, |reply| SessionCommand::Aside(AsideRequest::Stop { run_id: NO_RUN, reply })) ; "aside")]
#[test_case(|control, _| answer(control, |reply| SessionCommand::Goal(GoalRequest::Clear { reply })) ; "goal")]
#[test_case(|control, _| answer(control, |reply| SessionCommand::Autopilot { request: AutopilotRequest::Stop { by: AutopilotStopper::Command }, reply }) ; "autopilot")]
#[test_case(stopped ; "cancel")]
#[test_case(|control, _| answer(control, |reply| SessionCommand::Run { command: AgentCommand::Cancel { run_id: NO_RUN }, reply }) ; "run_cancel")]
#[test_case(|control, _| answer(control, |reply| SessionCommand::Conversation { task_id: None, command: LiveCommand::RetryNow, reply }) ; "conversation")]
#[test_case(|control, _| answer(control, |reply| SessionCommand::SwitchConversation { task_id: None, model: None, thinking: Some(ThinkingConfig::Off.to_string()), reply }) ; "switch_conversation")]
#[test_case(|control, _| answer(control, |reply| SessionCommand::Queue(QueueRequest::Pause { paused: true, reply })) ; "queue")]
#[test_case(|control, _| answer(control, |reply| SessionCommand::Answer { request_id: NOT_A_SERVER.into(), payload: SAID.into(), by: Answerer::User, reply }) ; "answer")]
#[test_case(|control, _| answer(control, |reply| SessionCommand::PermissionAnswer { request_id: NOT_A_SERVER.into(), answer: PermissionAnswer::AllowOnce, by: Answerer::User, reply }) ; "permission_answer")]
#[test_case(|control, _| answer(control, |reply| SessionCommand::Mcp { command: McpCommand::Reconnect { server: NOT_A_SERVER.into() }, reply }) ; "mcp")]
#[test_case(|control, _| answer(control, |reply| SessionCommand::Peer { command: PeerCommand::LeaveGroup(NOT_A_SERVER.into()), reply }) ; "peer")]
#[test_case(|control, _| answer(control, |reply| SessionCommand::AutomationSignal { signal: SessionSignal::HumanInput, reply }) ; "automation_signal")]
#[test_case(|control, _| asked(control, |reply| SessionRequest::Task { target: no_task(), operation: TaskOperation::Kill, reply }) ; "task")]
#[test_case(|control, _| asked(control, |reply| SessionRequest::Workflow { request: WorkflowRequest::List, reply }) ; "workflow")]
#[test_case(|control, _| asked(control, |reply| SessionRequest::Automation { request: AutomationRequest::List, reply }) ; "automation")]
#[test_case(|control, _| read(control, SessionQuery::Context(ContextKey::Main)) ; "query_context")]
#[test_case(|control, _| read(control, SessionQuery::Context(ContextKey::task(NOT_A_TASK))) ; "query_task_context")]
#[test_case(|control, _| read(control, SessionQuery::SubagentHistory) ; "query_subagent_history")]
#[test_case(|control, _| read(control, SessionQuery::RequestPrefix(None)) ; "query_prefix")]
#[test_case(|control, _| read(control, SessionQuery::RequestPrefix(Some(NOT_A_TASK.into()))) ; "query_task_prefix")]
#[test_case(|control, _| read(control, SessionQuery::PendingRequest(NOT_A_TASK.into())) ; "query_pending_request")]
#[test_case(|control, _| read(control, tools_preview()) ; "query_tools_preview")]
fn a_remote_tab_hears_the_answer_the_hosts_tab_hears(
    family: fn(&dyn SessionControl, &SessionEvents) -> String,
) {
    super::isolated(|| {
        let host = Host::for_tabs_with(None, None, STOP_WITHIN, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, _publication) = host_tab(&host, &cwd);
        let (remote, running, serving) = remote_tab(&host, &opener);

        let answered_locally = family(opener.control.as_ref(), &opener.reads.events);
        let left_locally = host_state(&opener);
        let answered_remotely = family(remote.control.as_ref(), &opener.reads.events);
        let left_remotely = host_state(&opener);
        let let_go = close_all(host, opener, remote, running, serving);

        assert_eq!(answered_remotely, answered_locally, "{ANSWER_DIVERGED}");
        assert_eq!(left_remotely, left_locally, "{STATE_DIVERGED}");
        assert!(let_go, "{STILL_SERVING}");
    });
}

#[test]
fn a_remote_tab_forks_on_its_host_through_the_hosts_intents() {
    super::isolated(|| {
        let host = Host::for_tabs_with(None, None, STOP_WITHIN, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, _publication) = host_tab(&host, &cwd);
        let (remote, running, serving) = remote_tab(&host, &opener);

        let forked = answer_as(
            remote.control.as_ref(),
            |reply| SessionCommand::Fork {
                at: None,
                into: None,
                reply,
            },
            |forked| forked.session.id,
        );
        close_all(host, opener, remote, running, serving);

        assert!(forked.contains(FORK_ADOPTION_INTENT), "{forked}");
    });
}

/// A remote tab's move within the remote workspace its host's session works in resolves there,
/// as the host's own `cd` does: a directory the workspace resolves moves the session within it,
/// and one it does not is refused, the session left where it was.
#[test_case(SANDBOX_CWD, true ; "a_directory_the_workspace_resolves")]
#[test_case(OUTSIDE_THE_SANDBOX, false ; "one_it_does_not")]
fn a_remote_tab_moves_within_its_hosts_remote_workspace(cwd: &str, moves: bool) {
    super::isolated(|| {
        let host = Host::for_tabs_with(None, None, STOP_WITHIN, |_| {});
        let client = host.connect();
        let (project, _script) = client.project(PROJECT);
        let workspace = TAB_SANDBOX.workspace(&project);
        let session = StoredSession::new_with_workspace(
            SELECTED_SPEC,
            SANDBOX_CWD,
            workspace.binding.clone(),
        );
        let lease =
            Arc::new(SessionLease::acquire(&StateDir::resolve().unwrap(), session.id).unwrap());
        let attach = Open::Attach {
            session: Box::new(session),
            lease,
            cwd: project,
            plan: None,
        };
        let tab = TabParams {
            workspace: Some(workspace),
            ..TabParams::default()
        };
        let opener = open_tab(&host, attach, tab);
        let _publication = smol::block_on(
            host.host
                .publisher()
                .publish(session_of(&opener), AgentMode::Build),
        )
        .unwrap();
        let (remote, running, serving) = remote_tab(&host, &opener);

        let moved = asked_as(
            remote.control.as_ref(),
            |reply| {
                SessionCommand::Transition {
                    transition: Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                        cwd: cwd.into(),
                        permissions: PermissionsConfig::default(),
                    })),
                    reply,
                }
                .into()
            },
            drop,
        );
        let working_in = opener.reads.events.snapshot().cwd;
        close_all(host, opener, remote, running, serving);

        assert_eq!(moved.starts_with("Ok"), moves, "{moved}");
        assert_eq!(
            working_in.as_deref(),
            Some(Path::new(SANDBOX_CWD)),
            "{NOT_MOVED}"
        );
    });
}
