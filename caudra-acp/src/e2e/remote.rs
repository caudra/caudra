//! A tab that opens a session another host runs, across an in-memory link to that host's
//! native channel, shows each section the host's own tab shows.

use std::fmt::Debug;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use caudra_agent::native::{Project, TRANSCRIPT_CHUNK_ITEMS};
use caudra_agent::session::control::{
    AsideRequest, AutopilotRequest, CancelTarget, ControlError, ControlReply, GoalRequest,
    LiveCommand, QueueRequest, Restored, SessionCommand, SessionControl, SessionModel,
    SessionRequest,
};
use caudra_agent::session::{ModelSlot, NativeSubscription, SequencedEnvelope};
use caudra_agent::tools::PathLocks;
use caudra_agent::types::{AgentEvent, Answerer, HOST_EVENT_RUN_ID};
use caudra_agent::{AgentMode, HistorySnapshot, McpCommand, StoredSession};
use caudra_automation::request::SessionSignal;
use caudra_providers::model::Model;
use caudra_providers::provider::{BoxFuture, Provider};
use caudra_providers::{
    AgentError, CacheKey, Message, ModelInfo, ProviderEvent, RequestOptions, StreamResponse,
};
use caudra_storage::StateDir;
use caudra_storage::autopilot::AutopilotStopper;
use caudra_storage::id::CaudraId;
use caudra_storage::sessions::SessionLease;
use flume::Sender;
use futures::io::AsyncReadExt;
use serde_json::Value;
use smol::{Task, Timer, future};
use test_case::test_case;

use super::Host;
use super::native::PROJECT;
use crate::lifecycle::STOP_WITHIN;
use crate::native::{
    COPY_NOT_SERVED, FORK_ADOPTION_INTENT, LinkControllers, NativeLink, OperationIds, attach,
};
use crate::owner::NativeAttachment;
use crate::server::{Open, TabParams};
use crate::tabs::Publication;
use crate::test_link::{MemoryLink, native_channels};
use crate::test_support::{FRAME_TIMEOUT, SELECTED_SPEC, history_items, permission_manager};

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

/// The model a remote tab shows, which never runs: the host runs the session.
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

fn session_of(attachment: &NativeAttachment) -> CaudraId {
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
    let link = NativeLink::admit(joined, None).unwrap();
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
    tab.runtime.model = Some(Arc::new(ArcSwap::from_pointee(ModelSlot {
        model: Model::from_spec(SELECTED_SPEC).unwrap(),
        provider: Arc::new(Shown),
        home: None,
    })));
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
    let (reply, replied) = ControlReply::channel();
    control
        .request(SessionRequest::Command(command(reply)))
        .expect(NOT_ASKED);
    let answered = within(replied.recv_async()).expect(NO_ANSWER);
    format!(
        "{:?}",
        answered.map(view).map_err(|error| error.to_string())
    )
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
        let served = NativeLink::admit(remote, None).err();
        if let Some(session) = opener.session {
            smol::block_on(session.close());
        }
        host.shutdown();

        assert!(closed, "{STILL_OPEN}");
        assert!(matches!(asked, Err(ControlError::Closed)), "{asked:?}");
        assert_eq!(served.as_deref(), Some(COPY_NOT_SERVED));
    });
}

#[test_case(|control| answer_as(control, |reply| SessionCommand::SetModel { spec: SELECTED_SPEC.into(), reply }, shown_model) ; "model")]
#[test_case(|control| answer(control, |reply| SessionCommand::SetFast { fast: true, reply }) ; "fast")]
#[test_case(|control| answer(control, |reply| SessionCommand::SetTitle { title: SAID.into(), reply }) ; "title")]
#[test_case(|control| answer_as(control, |reply| SessionCommand::Unrevert { reply }, shown_restore) ; "restore")]
#[test_case(|control| answer(control, |reply| SessionCommand::Aside(AsideRequest::Stop { run_id: NO_RUN, reply })) ; "aside")]
#[test_case(|control| answer(control, |reply| SessionCommand::Goal(GoalRequest::Clear { reply })) ; "goal")]
#[test_case(|control| answer(control, |reply| SessionCommand::Autopilot { request: AutopilotRequest::Stop { by: AutopilotStopper::Command }, reply }) ; "autopilot")]
#[test_case(|control| answer(control, |reply| SessionCommand::CancelRun { target: CancelTarget::Current, reply }) ; "cancel")]
#[test_case(|control| answer(control, |reply| SessionCommand::Conversation { task_id: None, command: LiveCommand::RetryNow, reply }) ; "conversation")]
#[test_case(|control| answer(control, |reply| SessionCommand::Queue(QueueRequest::Pause { paused: true, reply })) ; "queue")]
#[test_case(|control| answer(control, |reply| SessionCommand::Answer { request_id: NOT_A_SERVER.into(), payload: SAID.into(), by: Answerer::User, reply }) ; "answer")]
#[test_case(|control| answer(control, |reply| SessionCommand::Mcp { command: McpCommand::Reconnect { server: NOT_A_SERVER.into() }, reply }) ; "mcp")]
#[test_case(|control| answer(control, |reply| SessionCommand::AutomationSignal { signal: SessionSignal::HumanInput, reply }) ; "automation_signal")]
fn a_remote_tab_hears_the_answer_the_hosts_tab_hears(family: fn(&dyn SessionControl) -> String) {
    super::isolated(|| {
        let host = Host::for_tabs_with(None, None, STOP_WITHIN, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, _publication) = host_tab(&host, &cwd);
        let (remote, running, serving) = remote_tab(&host, &opener);

        let answered_locally = family(opener.control.as_ref());
        let left_locally = host_state(&opener);
        let answered_remotely = family(remote.control.as_ref());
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
                item_id: None,
                into: None,
                reply,
            },
            |forked| forked.session.id,
        );
        close_all(host, opener, remote, running, serving);

        assert!(forked.contains(FORK_ADOPTION_INTENT), "{forked}");
    });
}
