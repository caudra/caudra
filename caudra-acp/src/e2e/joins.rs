//! A native client joining a session the host already runs, beside whoever opened it.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;

use arc_swap::ArcSwapOption;
use caudra_agent::headless::TabRuntime;
use caudra_agent::hooks::testing::BootHold;
use caudra_agent::native::{
    BUFFER_CLICK_ACTION, NATIVE_FRAME_BYTES, WireBoundaryFrame, WireEvent, WireFrame, WireFrameRef,
    WireHooks, WireValueRef, read_frame, write_frame,
};
use caudra_agent::session::changes::{ChangeServiceFactory, ChangeStores};
use caudra_agent::session::choice::ModelChoice;
use caudra_agent::session::control::{
    ControlError, ControlReply, ForkedSession, HostImplemented, SessionCommand, Transition,
    WorkspaceRebindTarget,
};
use caudra_agent::session::{
    NativeSubscription, SessionEvents, SessionSelection, SessionStateChange,
};
use caudra_agent::tools::native::plan::PlanTarget;
use caudra_agent::types::{AgentEvent, BufferState, HOST_EVENT_RUN_ID, SharedBuf, SnapshotLine};
use caudra_agent::{AgentMode, PromptAdmission, StoredSession};
use caudra_config::{ModelPolicy, PermissionsConfig};
use caudra_hooks::request::HookRequest;
use caudra_hooks::snapshot::{HookEvent, PauseSource};
use caudra_link::Channel;
use caudra_providers::Timeouts;
use caudra_storage::StateDir;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::sessions::{PermissionMode, SessionDatabase, SessionLease};
use caudra_storage::spaces::GENERAL;
use caudra_storage::tool_calls::AbandonReason;
use flume::{Receiver, Sender};
use futures::io::AsyncReadExt;
use serde_json::json;
use smol::{Task, Timer, future};
use tempfile::TempDir;
use test_case::test_case;

use super::native::{PROJECT, PROMPT, REPLY, open_tab, queue, said, texts_until_reply};
use super::{Host, Reply, Script, params};
use crate::AcpParams;
use crate::errors::NOT_SERVED;
use crate::lifecycle::STOP_WITHIN;
use crate::locked;
use crate::native::{
    BUFFER_ACTION_INTENT, CLICK_BUFFER, HostLua, HostPlanHandoff, LinkControllers, LinkLimits,
    NO_HOST_LUA, NativeLink, OperationId, Resolving, WireChannelFrame, WireChunk, WireControlError,
    WireOperation, WireOperationStatus, WireOutcome, WirePrompt, WireQuery, WireRead, WireRequest,
    WireResult, WireTransition,
};
use crate::owner::NativeAttachment;
use crate::policy::{
    ABOVE_CAP, ConnectionPolicy, NEW_SESSIONS_OFF, OUTSIDE_ROOTS, PolicySource, RUNS_CODE,
    RemotePolicy,
};
use crate::server::{CONNECTION_BUDGET_BYTES, ForkRunner, Open, TabParams};
use crate::tabs::Publication;
use crate::test_link::{MemoryLink, native_channels};
use crate::test_support::{
    ACTOR, CLIENT_SPACE, FRAME_TIMEOUT, OFFLINE_SPEC, SELECTED_SPEC, client_space,
};

const BEFORE_SUBSCRIBING: usize = 8;
const RACING: usize = 256;
const RACED: &str = "raced the join";
const LAST: &str = "published after the join";
const NEVER_REACHED: &str = "the host admits the join and holds it before it subscribes";
const SNAPSHOT_STALE: &str =
    "what the session published before the join subscribed belongs to the join's snapshot";
const GAP_OR_DUPLICATE: &str = "a join hears every event after its snapshot, once and in order";
const NO_EVENT: &str = "the joined client hears the session's events";
const JOINED_WITHDRAWN: &str =
    "a join is refused when the tab withdrew its session between admission and subscription";
const PRIVATE_JOINED: &str = "a session the host does not serve is absent to a join";
const CLAIMED: &str = "a join never claims the session's change records with what it hands in";
const CONTROLLER: &str = "laptop";
const STREAMED: &str = "streamed across the link";
const UNREADABLE: &str = "the host sent a frame its client cannot read";
const CHANNEL_ENDED: &str = "the host ended the channel";
const NEVER_FRAMED: &str = "the host sent no frame in time";
const SNAPSHOT_FIRST: &str = "a link's first frame is the session's snapshot";
const TASKS_AFTER_SNAPSHOT: &str = "a link sends the session's tasks right after its snapshot";
const QUEUE_AFTER_SNAPSHOT: &str = "a link sends the session's queue after its snapshot";
const QUEUE_AFTER_REPLY: &str = "a link sends the session's queue after a queue operation's reply";
const NEVER_RESYNCED: &str = "a link that fell behind sends the session's snapshot again";
const BURST_BYTES: usize = 8 * 1024 * 1024;
const RELEASED_EARLY: &str = "the link let go of a frame its client was still reading";
const STILL_SERVING: &str = "the node kept serving a link its hub let go of";
const NOT_AS_IN_PROCESS: &str = "an intent across a link ran otherwise than its front end's";
const NEVER_ANSWERED: &str = "the session answered its front end's command";
const NO_SELECTION: &str = "the session announces a pick to every controller";
const THINKING_OFF: &str = "off";
const TASK: &str = "toolu_absent";
const CLICKED_BUFFER: u64 = 7;
const CLICKED_ROW: usize = 3;
const UNOFFERED_ACTION: &str = "unoffered";
const BUFFER_CALL: &str = "toolu_buffer";
const FOREIGN_CLICK_RAN: &str = "a link's click reached a buffer of another tab";
const RUNNING_UNSENT: &str =
    "a link's snapshot carries the buffers the session's calls still write";
const RUNNING_UNCLICKED: &str = "a link clicks a running buffer its snapshot carried";
const RUNNING_UNSTREAMED: &str = "a link streams a running buffer its snapshot carried";
const NO_HOOKS: &str = "the session runs hooks";
const MIRROR_UNSENT: &str = "a link's snapshot carries the mirror the host's runtime published";
const BOOT_UNSENT: &str = "a link sends the mirror a runtime booting at the join published";
const MOVED_TO: &str = "moved";
const RESTART_ANNOUNCED: &str = "a runtime a move restarted announces nothing as it boots";
const EVENT_UNSENT: &str =
    "a link sends each event the host's runtime announced, with the mirror after it";
const NO_FRESH_SESSION: &str = "this tab's Lua starts no fresh session";
const PLAN_FILE: &str = "PLAN.md";
const PLAN: &str = "1. Rename foo to bar.";
const PLAN_HEADER: &str = "Implement the plan from `PLAN.md`.";
const NOT_IMPLEMENTED: &str =
    "a plan a link hands over starts in a fresh session the host runs, with the plan as its prompt";
const ABOVE_LINK_CAP: &str = "the fresh session a link starts runs no higher than the link's cap";
const STARTED_REFUSED: &str = "a link refused a fresh session starts none";
const STARTED_TWICE: &str = "a plan handed over again under the same id starts no second session";

/// How the host serves the session a client joins.
#[derive(Clone, Copy)]
pub(super) enum Serving {
    /// A host serving no tabs, which serves every session it runs.
    Spawned,
    /// A host serving tabs, which serves a tab's session while the tab publishes it.
    PublishedTab,
}

/// Every join the host admits waits before it subscribes until the test lets it go, telling the
/// test it got there.
struct HeldJoins {
    reached: Receiver<SessionId>,
    go: Sender<()>,
}

impl HeldJoins {
    fn hold(params: &mut AcpParams) -> Self {
        let (reached_tx, reached) = flume::unbounded();
        let (go, gone) = flume::unbounded::<()>();
        params.joining = Some(Arc::new(move |session| {
            let _ = reached_tx.send(session);
            let _ = gone.recv();
        }));
        Self { reached, go }
    }

    fn wait(&self) -> SessionId {
        self.reached
            .recv_timeout(FRAME_TIMEOUT)
            .expect(NEVER_REACHED)
    }

    fn release(&self) {
        self.go.send(()).unwrap();
    }
}

pub(super) fn host(serving: Serving, adjust: impl FnOnce(&mut AcpParams)) -> Host {
    match serving {
        Serving::Spawned => Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            let mut params = params(SELECTED_SPEC, models);
            adjust(&mut params);
            params
        }),
        Serving::PublishedTab => Host::for_tabs_with(None, None, STOP_WITHIN, adjust),
    }
}

/// The session a client of `host` may join, opened as `serving` says, and the publication that
/// serves it on a host serving tabs.
fn opened(host: &Host, serving: Serving, cwd: &Path) -> (NativeAttachment, Option<Publication>) {
    match serving {
        Serving::Spawned => (
            open(
                host,
                Open::New {
                    cwd: cwd.into(),
                    space: GENERAL,
                },
            ),
            None,
        ),
        Serving::PublishedTab => {
            let attachment = tab(host, cwd);
            let id = session_of(&attachment);
            (attachment, Some(publish(host, id)))
        }
    }
}

/// A tab's session never stored, which the host runs unpublished in a slot.
fn tab(host: &Host, cwd: &Path) -> NativeAttachment {
    tab_asking(host, cwd, TabParams::default())
}

/// [`tab`], for a tab that asks `params` of its session.
fn tab_asking(host: &Host, cwd: &Path, params: TabParams) -> NativeAttachment {
    let session = StoredSession::new(SELECTED_SPEC, &cwd.to_string_lossy());
    let lease = Arc::new(SessionLease::acquire(&StateDir::resolve().unwrap(), session.id).unwrap());
    let open = Open::Attach {
        session: Box::new(session),
        lease,
        cwd: cwd.into(),
        plan: None,
    };
    smol::block_on(host.host.open_native(open, params)).unwrap()
}

fn open(host: &Host, open: Open) -> NativeAttachment {
    smol::block_on(host.host.open_native(open, TabParams::default())).unwrap()
}

pub(super) fn publish(host: &Host, id: SessionId) -> Publication {
    smol::block_on(host.host.publisher().publish(id, AgentMode::Build)).unwrap()
}

pub(super) fn session_of(attachment: &NativeAttachment) -> SessionId {
    attachment.events.snapshot.session_id.unwrap()
}

pub(super) fn join(host: &Host, session: SessionId) -> Result<NativeAttachment, String> {
    smol::block_on(
        host.host
            .open_native(Open::Running { session }, TabParams::default()),
    )
    .map_err(|error| error.message)
}

fn say(events: &SessionEvents, text: &str) {
    events
        .sender(HOST_EVENT_RUN_ID)
        .send(AgentEvent::TextDelta { text: text.into() })
        .unwrap();
}

/// The sequence of every event `events` hears after its snapshot, through `last`.
fn heard_through(events: &NativeSubscription, last: u64) -> Vec<u64> {
    let mut heard = Vec::new();
    while heard.last().is_none_or(|sequence| *sequence < last) {
        let event = smol::block_on(future::or(
            async { events.recv_event_async().await.expect(NO_EVENT) },
            async {
                Timer::after(FRAME_TIMEOUT).await;
                panic!("{NO_EVENT}");
            },
        ));
        heard.push(event.sequence());
    }
    heard
}

/// Closes the slot a tab's session runs in, then the host.
fn shut(host: Host, opener: NativeAttachment) {
    if let Some(session) = opener.session {
        smol::block_on(session.close());
    }
    host.shutdown();
}

/// A client joining a running session while it publishes takes the session as of one
/// sequence, then hears every event after it exactly once and in order: what the session
/// published before the join subscribed is in the snapshot, and what raced the subscription is
/// in exactly one of the two.
#[test_case(Serving::Spawned; "spawned")]
#[test_case(Serving::PublishedTab; "published_tab")]
fn a_joined_client_hears_every_event_after_its_snapshot_once(serving: Serving) {
    super::isolated(|| {
        let mut held = None;
        let host = host(serving, |params| held = Some(HeldJoins::hold(params)));
        let held = held.unwrap();
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, publication) = opened(&host, serving, &cwd);
        let events = opener.reads.events.clone();
        let barrier = Arc::new(Barrier::new(2));

        let joining = host.host.open_native(
            Open::Running {
                session: session_of(&opener),
            },
            TabParams::default(),
        );
        held.wait();
        let admitted_at = events.snapshot().sequence;
        for _ in 0..BEFORE_SUBSCRIBING {
            say(&events, RACED);
        }
        let racing = thread::spawn({
            let (barrier, events) = (Arc::clone(&barrier), events.clone());
            move || {
                barrier.wait();
                for _ in 0..RACING {
                    say(&events, RACED);
                }
            }
        });
        barrier.wait();
        held.release();
        let joined = smol::block_on(joining).unwrap();
        racing.join().unwrap();
        say(&events, LAST);
        let last = events.snapshot().sequence;
        let taken_at = joined.events.snapshot.sequence;
        let heard = heard_through(&joined.events, last);
        drop((joined, publication));
        shut(host, opener);

        assert!(
            taken_at >= admitted_at + BEFORE_SUBSCRIBING as u64,
            "{SNAPSHOT_STALE}: taken at {taken_at}, admitted at {admitted_at}"
        );
        assert_eq!(
            heard,
            (taken_at + 1..=last).collect::<Vec<_>>(),
            "{GAP_OR_DUPLICATE}"
        );
    });
}

/// A tab withdrawing its session after the host admitted a join, but before the join
/// subscribed, refuses the join, also when the tab published the session again meanwhile.
#[test_case(false; "withdrawn")]
#[test_case(true; "withdrawn_and_published_again")]
fn a_withdrawal_before_the_join_subscribed_refuses_it(published_again: bool) {
    super::isolated(|| {
        let mut held = None;
        let host = host(Serving::PublishedTab, |params| {
            held = Some(HeldJoins::hold(params));
        });
        let held = held.unwrap();
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, publication) = opened(&host, Serving::PublishedTab, &cwd);
        let id = session_of(&opener);

        let joining = host
            .host
            .open_native(Open::Running { session: id }, TabParams::default());
        held.wait();
        drop(publication);
        let republished = published_again.then(|| publish(&host, id));
        held.release();
        let joined = smol::block_on(joining).map_err(|error| error.message);
        drop(republished);
        let refused = joined.as_ref().err().cloned();
        drop(joined);
        shut(host, opener);

        assert_eq!(refused.as_deref(), Some(NOT_SERVED), "{JOINED_WITHDRAWN}");
    });
}

/// A tab's session the tab never published, and a session the host does not run, are absent
/// to a join, as to every client of the host.
#[test_case(true; "unpublished_tab")]
#[test_case(false; "not_running")]
fn a_session_the_host_does_not_serve_is_absent_to_a_join(running: bool) {
    super::isolated(|| {
        let host = host(Serving::PublishedTab, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let opener = tab(&host, &cwd);
        let id = if running {
            session_of(&opener)
        } else {
            SessionId::generate()
        };

        let refused = join(&host, id).err();
        shut(host, opener);

        assert_eq!(refused.as_deref(), Some(NOT_SERVED), "{PRIVATE_JOINED}");
    });
}

/// A join hands the host change stores and a recorder slot of its own, and the host uses
/// neither: the session the join reaches records with what its opener's runtime claimed.
#[test]
fn a_join_never_claims_the_session_with_what_it_hands_in() {
    super::isolated(|| {
        let host = host(Serving::Spawned, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let opener = open(
            &host,
            Open::New {
                cwd: cwd.clone(),
                space: GENERAL,
            },
        );
        let asked: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
        let asking = Arc::clone(&asked);
        let factory: ChangeServiceFactory = Arc::new(move |dir: &Path| {
            locked(&asking).push(dir.to_path_buf());
            None
        });
        let recorder = Arc::new(ArcSwapOption::empty());
        let tab = TabParams {
            runtime: TabRuntime {
                changes: Some(Arc::clone(&recorder)),
                ..TabRuntime::default()
            },
            change_stores: Some(ChangeStores::new(Some(factory))),
            ..TabParams::default()
        };

        let joined = smol::block_on(host.host.open_native(
            Open::Running {
                session: session_of(&opener),
            },
            tab,
        ));
        let refused = joined.as_ref().err().map(|error| error.message.clone());
        drop(joined);
        shut(host, opener);

        assert_eq!(refused, None);
        assert!(locked(&asked).is_empty(), "{CLAIMED}");
        assert!(recorder.load().is_none(), "{CLAIMED}");
    });
}

/// A link's snapshot carries the mirror the host's hook runtime published, and the link
/// then sends each event the runtime announces with the mirror as it stands after it.
#[test]
fn a_link_sends_the_hosts_hooks_and_each_event_its_runtime_announces() {
    super::isolated(|| {
        let host = Host::start();
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let opener = open(
            &host,
            Open::New {
                cwd,
                space: GENERAL,
            },
        );
        let hooks = opener.reads.runtimes.hooks().expect(NO_HOOKS);
        smol::block_on(hooks.handle().booted());
        let joined_at = hooks.handle().state();
        let (running, mut hub, serving) = joined_across_a_link(&host, &opener, None);

        let WireChannelFrame::Snapshot(snapshot) = next_frame(&mut hub) else {
            panic!("{SNAPSHOT_FIRST}");
        };
        let boundary: WireBoundaryFrame = serde_json::from_str(snapshot.get()).unwrap();
        smol::block_on(hooks.handle().request(HookRequest::Pause {
            by: PauseSource::User,
        }))
        .unwrap();
        let paused = hooks.handle().state();
        let mut sent = Vec::new();
        let mut mirror = None;
        while mirror.as_ref() != Some(&*paused) {
            if let WireChannelFrame::Hooks(frame) = next_frame(&mut hub) {
                let frame: WireHooks = serde_json::from_str(frame.get()).unwrap();
                sent.extend(frame.events);
                mirror = frame.state;
            }
        }
        drop((hub, running));
        smol::block_on(serving);
        shut(host, opener);

        assert_eq!(
            boundary.snapshot.host.hooks.as_ref(),
            Some(&*joined_at),
            "{MIRROR_UNSENT}"
        );
        assert_eq!(
            sent,
            [HookEvent::Session(Box::new(paused.session.clone()))],
            "{EVENT_UNSENT}"
        );
    });
}

/// A link joined while the host's hook runtime boots sends no mirror in its snapshot,
/// then the one the runtime published once it booted, which announces nothing to say so.
#[test]
fn a_link_sends_the_mirror_a_runtime_booting_at_the_join_published() {
    super::isolated(|| {
        let host = host(Serving::PublishedTab, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let session = StoredSession::new(SELECTED_SPEC, &cwd.to_string_lossy());
        let booting = BootHold::of(session.id);
        let lease =
            Arc::new(SessionLease::acquire(&StateDir::resolve().unwrap(), session.id).unwrap());
        let opener = smol::block_on(host.host.open_native(
            Open::Attach {
                session: Box::new(session),
                lease,
                cwd,
                plan: None,
            },
            TabParams::default(),
        ))
        .unwrap();
        let hooks = opener.reads.runtimes.hooks().expect(NO_HOOKS);
        let publication = publish(&host, session_of(&opener));
        let (running, mut hub, serving) = joined_across_a_link(&host, &opener, None);

        let WireChannelFrame::Snapshot(snapshot) = next_frame(&mut hub) else {
            panic!("{SNAPSHOT_FIRST}");
        };
        let boundary: WireBoundaryFrame = serde_json::from_str(snapshot.get()).unwrap();
        drop(booting);
        smol::block_on(hooks.handle().booted());
        let booted = hooks.handle().state();
        let mut mirror = None;
        while mirror.as_ref() != Some(&*booted) {
            if let WireChannelFrame::Hooks(frame) = next_frame(&mut hub) {
                mirror = serde_json::from_str::<WireHooks>(frame.get())
                    .unwrap()
                    .state;
            }
        }
        drop((hub, running, publication));
        smol::block_on(serving);
        shut(host, opener);

        assert_eq!(boundary.snapshot.host.hooks, None, "{BOOT_UNSENT}");
    });
}

/// A move to another directory restarts the host's hook runtime there, which announces nothing
/// as it boots: the link still sends the mirror the new runtime published.
#[test]
fn a_link_sends_the_mirror_a_runtime_restarted_by_a_move_published() {
    super::isolated(|| {
        let host = Host::start();
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (moved_to, _moved) = client.project(MOVED_TO);
        let opener = open(
            &host,
            Open::New {
                cwd,
                space: GENERAL,
            },
        );
        let hooks = opener.reads.runtimes.hooks().expect(NO_HOOKS);
        smol::block_on(hooks.handle().booted());
        let booted = hooks.handle().state();
        let (running, mut hub, serving) = joined_across_a_link(&host, &opener, None);
        let WireChannelFrame::Snapshot(snapshot) = next_frame(&mut hub) else {
            panic!("{SNAPSHOT_FIRST}");
        };
        let boundary: WireBoundaryFrame = serde_json::from_str(snapshot.get()).unwrap();
        let joined_with = boundary.snapshot.host.hooks;

        let (reply, replied) = ControlReply::channel();
        opener
            .control
            .request(
                SessionCommand::Transition {
                    transition: Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                        cwd: moved_to,
                        permissions: PermissionsConfig::default(),
                    })),
                    reply,
                }
                .into(),
            )
            .unwrap();
        replied.recv().unwrap().unwrap();
        loop {
            let WireChannelFrame::Hooks(frame) = next_frame(&mut hub) else {
                continue;
            };
            let frame: WireHooks = serde_json::from_str(frame.get()).unwrap();
            assert!(frame.events.is_empty(), "{RESTART_ANNOUNCED}");
            let Some(mirror) = frame.state else {
                continue;
            };
            if let Some(runtime) = opener.reads.runtimes.hooks()
                && !Arc::ptr_eq(&runtime, &hooks)
                && runtime.handle().is_booted()
                && mirror == *runtime.handle().state()
            {
                break;
            }
        }
        drop((hub, running));
        smol::block_on(serving);
        shut(host, opener);

        assert_eq!(joined_with.as_ref(), Some(&*booted), "{MIRROR_UNSENT}");
    });
}

/// What a hub's end of a native channel reads next, within [`FRAME_TIMEOUT`].
pub(super) fn next_frame(hub: &mut Channel) -> WireChannelFrame {
    smol::block_on(future::or(
        async {
            read_frame(hub)
                .await
                .expect(UNREADABLE)
                .expect(CHANNEL_ENDED)
        },
        async {
            Timer::after(FRAME_TIMEOUT).await;
            panic!("{NEVER_FRAMED}");
        },
    ))
}

/// Asks `operation` as operation `op` over `hub`, answering what the host replied, past
/// whatever frames came first.
pub(super) fn ask(hub: &mut Channel, op: u64, operation: WireOperation) -> WireResult {
    let op = OperationId(op);
    smol::block_on(write_frame(hub, &WireRequest { op, operation })).unwrap();
    loop {
        if let WireChannelFrame::Reply(reply) = next_frame(hub)
            && reply.op == op
        {
            return reply.result;
        }
    }
}

/// Reads the whole JSON `reference` names, a chunk at a time, with operations from `op` on.
fn read_held(hub: &mut Channel, mut op: u64, reference: &WireValueRef) -> String {
    let mut json = String::new();
    while json.len() < reference.length {
        let read = WireRead::Value {
            reference: reference.clone(),
            start: json.len(),
        };
        let Ok(WireOutcome::Chunk {
            chunk: Some(WireChunk::Value(chunk)),
        }) = ask(hub, op, WireOperation::Read { read })
        else {
            panic!("{RELEASED_EARLY}");
        };
        json.push_str(&chunk.text);
        op += 1;
    }
    json
}

/// The session `opener` runs, joined across an in-memory link held to `policy`, served on
/// the node's end until the hub's end, which it answers, lets go.
pub(super) fn joined_across_a_link(
    host: &Host,
    opener: &NativeAttachment,
    policy: Option<PolicySource>,
) -> (MemoryLink, Channel, Task<()>) {
    let id = session_of(opener);
    let link = NativeLink::admit(join(host, id).unwrap(), policy, false).unwrap();
    let (running, hub, node) = native_channels(id.to_string());
    let serving = smol::spawn(async move {
        let (input, output) = node.split();
        link.serve(
            &LinkControllers::default(),
            CONTROLLER.into(),
            input,
            output,
        )
        .await;
    });
    (running, hub, serving)
}

fn policy_capped_at(cap: PermissionMode) -> PolicySource {
    Arc::new(move || RemotePolicy {
        connection: ConnectionPolicy {
            allow_new_sessions: false,
            roots: Vec::new(),
            max_permission_mode: cap.clone(),
        },
        paused: false,
        enabled: true,
    })
}

/// A client a link joined to a running session installs it from a snapshot, hears its events,
/// reads a frame over the cap a chunk at a time, runs a control RPC with no intent, and has a
/// buffer click refused by name, as its host runs no Lua (S3). Its link letting go ends the
/// serving.
#[test]
fn a_client_joined_across_a_link_streams_reads_and_controls_the_session() {
    super::isolated(|| {
        let host = host(Serving::Spawned, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, _) = opened(&host, Serving::Spawned, &cwd);
        let events = opener.reads.events.clone();
        let (running, mut hub, serving) = joined_across_a_link(&host, &opener, None);

        let WireChannelFrame::Snapshot(snapshot) = next_frame(&mut hub) else {
            panic!("{SNAPSHOT_FIRST}");
        };
        let boundary: WireBoundaryFrame = serde_json::from_str(snapshot.get()).unwrap();
        let WireChannelFrame::Tasks(_) = next_frame(&mut hub) else {
            panic!("{TASKS_AFTER_SNAPSHOT}");
        };
        let WireChannelFrame::Queue(_) = next_frame(&mut hub) else {
            panic!("{QUEUE_AFTER_SNAPSHOT}");
        };
        say(&events, STREAMED);
        let WireChannelFrame::Frame(streamed) = next_frame(&mut hub) else {
            panic!("{NO_EVENT}");
        };
        let large = STREAMED.repeat(NATIVE_FRAME_BYTES / STREAMED.len() * 3);
        say(&events, &large);
        let WireChannelFrame::Frame(held) = next_frame(&mut hub) else {
            panic!("{NO_EVENT}");
        };
        let WireFrameRef { frame: reference } = serde_json::from_str(held.get()).unwrap();
        let read = read_held(&mut hub, 1, &reference);
        let transcript = ask(
            &mut hub,
            u64::MAX - 2,
            WireOperation::Read {
                read: WireRead::Transcript {
                    reference: boundary.snapshot.host.transcript,
                    start: 0,
                },
            },
        );
        let queried = ask(
            &mut hub,
            u64::MAX - 1,
            WireOperation::Query {
                query: WireQuery::Context { task_id: None },
            },
        );
        let clicked = ask(
            &mut hub,
            u64::MAX,
            WireOperation::BufferAction {
                buffer_id: 0,
                action: BUFFER_CLICK_ACTION.into(),
                row: 0,
            },
        );
        drop((hub, running));
        let served = smol::block_on(future::or(
            async {
                serving.await;
                true
            },
            async {
                Timer::after(FRAME_TIMEOUT).await;
                false
            },
        ));
        shut(host, opener);

        let streamed: WireFrame = serde_json::from_str(streamed.get()).unwrap();
        assert!(
            matches!(&streamed.envelope.event, WireEvent::TextDelta { text } if text == STREAMED),
            "{NO_EVENT}"
        );
        let read: WireFrame = serde_json::from_str(&read).unwrap();
        assert!(
            matches!(&read.envelope.event, WireEvent::TextDelta { text } if *text == large),
            "{RELEASED_EARLY}"
        );
        assert!(
            matches!(
                transcript,
                Ok(WireOutcome::Chunk {
                    chunk: Some(WireChunk::Transcript(_))
                })
            ),
            "{transcript:?}"
        );
        assert!(
            matches!(queried, Ok(WireOutcome::Query { .. })),
            "{queried:?}"
        );
        assert_eq!(
            clicked,
            Err(WireControlError::Refused {
                message: format!("{BUFFER_ACTION_INTENT} {NO_HOST_LUA}"),
            })
        );
        assert!(served, "{STILL_SERVING}");
    });
}

/// FU-NATIVEBOUNDS: the link lets go of each reply's bytes once it wrote them, so a client
/// that reads more replies than the link's budget holds is never stopped by it.
#[test]
fn a_client_reads_more_replies_than_its_links_budget_holds() {
    super::isolated(|| {
        let host = host(Serving::Spawned, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, _) = opened(&host, Serving::Spawned, &cwd);
        let events = opener.reads.events.clone();
        let (running, mut hub, serving) = joined_across_a_link(&host, &opener, None);
        joined_frames(&mut hub);
        let large = STREAMED.repeat(LinkLimits::default().reply_bytes / STREAMED.len() + 1);

        say(&events, &large);
        let held = loop {
            if let WireChannelFrame::Frame(held) = next_frame(&mut hub) {
                break held;
            }
        };
        let WireFrameRef { frame: reference } = serde_json::from_str(held.get()).unwrap();
        let read = read_held(&mut hub, 1, &reference);
        drop((hub, running));
        smol::block_on(serving);
        shut(host, opener);

        let read: WireFrame = serde_json::from_str(&read).unwrap();
        assert!(
            matches!(&read.envelope.event, WireEvent::TextDelta { text } if *text == large),
            "{RELEASED_EARLY}"
        );
    });
}

/// What `hub` reads next past the goal, task and hook frames a write carries along.
fn past_mirrors(hub: &mut Channel) -> WireChannelFrame {
    loop {
        match next_frame(hub) {
            WireChannelFrame::Goal(_) | WireChannelFrame::Tasks(_) | WireChannelFrame::Hooks(_) => {
            }
            frame => return frame,
        }
    }
}

/// The frames a joined link sends first: the snapshot, then whatever follows it until the
/// queue.
fn joined_frames(hub: &mut Channel) {
    let WireChannelFrame::Snapshot(_) = next_frame(hub) else {
        panic!("{SNAPSHOT_FIRST}");
    };
    let WireChannelFrame::Queue(_) = past_mirrors(hub) else {
        panic!("{QUEUE_AFTER_SNAPSHOT}");
    };
}

/// A client tells its own queue edit's reply from the listings before it by the listing after
/// it, so a link sends the queue after each queue operation's reply, though the operation
/// moved nothing.
#[test]
fn a_link_sends_the_queue_after_each_queue_reply() {
    super::isolated(|| {
        let host = host(Serving::Spawned, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, _) = opened(&host, Serving::Spawned, &cwd);
        let events = opener.reads.events.clone();
        let (running, mut hub, _serving) = joined_across_a_link(&host, &opener, None);
        joined_frames(&mut hub);

        let unchanged = ask(
            &mut hub,
            1,
            WireOperation::QueueSetDelivery {
                together: false,
                expected_revision: None,
                task_id: None,
            },
        );
        say(&events, STREAMED);
        let after_reply = past_mirrors(&mut hub);
        drop((hub, running));
        shut(host, opener);

        assert!(unchanged.is_ok(), "{unchanged:?}");
        assert!(
            matches!(after_reply, WireChannelFrame::Queue(_)),
            "{QUEUE_AFTER_REPLY}"
        );
    });
}

/// A link the session cut for falling behind sends the snapshot again, and the queue after it,
/// though the queue never moved.
#[test]
fn a_link_sends_the_queue_after_the_snapshot_a_resync_sends() {
    super::isolated(|| {
        let host = host(Serving::Spawned, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, _) = opened(&host, Serving::Spawned, &cwd);
        let events = opener.reads.events.clone();
        let (running, mut hub, _serving) = joined_across_a_link(&host, &opener, None);
        joined_frames(&mut hub);

        let chunk = STREAMED.repeat(NATIVE_FRAME_BYTES / STREAMED.len() / 2);
        for _ in 0..BURST_BYTES / chunk.len() {
            say(&events, &chunk);
        }
        let resynced = (0..BURST_BYTES / chunk.len())
            .any(|_| matches!(next_frame(&mut hub), WireChannelFrame::Snapshot(_)));
        say(&events, STREAMED);
        let after_snapshot = resynced.then(|| past_mirrors(&mut hub));
        drop((hub, running));
        shut(host, opener);

        assert!(resynced, "{NEVER_RESYNCED}");
        assert!(
            matches!(after_snapshot, Some(WireChannelFrame::Queue(_))),
            "{QUEUE_AFTER_SNAPSHOT}"
        );
    });
}

/// R-4AINTENTS: a prompt across a link runs on the host as a tab's prompt does: the turn it
/// starts asks the model what the same prompt from the tab asks it, and the session's clients
/// hear the reply.
#[test]
fn a_remote_prompt_runs_the_turn_a_tab_prompt_runs() {
    super::isolated(|| {
        let host = host(Serving::Spawned, |_| {});
        let client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let (opener, _) = opened(&host, Serving::Spawned, &cwd);
        let mut heard = opener.events.snapshot.sequence;
        let in_process_turn = |heard: &mut u64| {
            queue(&opener, PROMPT, AgentMode::Build);
            script.reply(Reply::Text(REPLY));
            texts_until_reply(&opener.events, heard);
            script.last_sent()
        };
        in_process_turn(&mut heard);
        let (running, mut hub, _serving) = joined_across_a_link(&host, &opener, None);

        script.reply(Reply::Text(REPLY));
        let prompted = ask(
            &mut hub,
            1,
            WireOperation::QueueSubmit {
                prompt: WirePrompt {
                    text: PROMPT.into(),
                    ..WirePrompt::default()
                },
                admission: PromptAdmission::Queue,
                plan_choice: None,
                displayed: false,
            },
        );
        let turns = prompted.is_ok().then(|| {
            let replied = texts_until_reply(&opener.events, &mut heard);
            let remote = script.last_sent();
            (replied, remote, in_process_turn(&mut heard))
        });
        drop((hub, running));
        shut(host, opener);

        assert!(prompted.is_ok(), "{prompted:?}");
        let (replied, remote, in_process) = turns.unwrap();
        assert_eq!(replied, [REPLY]);
        assert_eq!(
            said(&remote[remote.len() - 1..]),
            said(&in_process[in_process.len() - 1..]),
            "{NOT_AS_IN_PROCESS}"
        );
    });
}

/// What `opener`'s session answers `command` with, asked by the front end that opened it.
fn in_process<T>(
    opener: &NativeAttachment,
    command: impl FnOnce(ControlReply<T>) -> SessionCommand,
) -> Result<T, ControlError> {
    let (reply, answered) = ControlReply::channel();
    opener.control.request(command(reply).into())?;
    answered.recv_timeout(FRAME_TIMEOUT).expect(NEVER_ANSWERED)
}

/// The next selection `events` hears the session announce.
fn announced_selection(events: &NativeSubscription) -> SessionSelection {
    loop {
        let event = smol::block_on(future::or(
            async { events.recv_sequenced_async().await.expect(NO_EVENT) },
            async {
                Timer::after(FRAME_TIMEOUT).await;
                panic!("{NO_SELECTION}");
            },
        ));
        if let AgentEvent::SessionState(change) = &event.envelope.event
            && let SessionStateChange::Selection(selection) = change.as_ref()
        {
            return selection.clone();
        }
    }
}

/// R-4AINTENTS: a model pick, a task's settings change and a settings reload across a link run
/// on the host as the same asks of the front end that opened the session do: the pick reaches
/// every controller of the session, and the change resolves to what the front end's resolves to.
#[test]
fn remote_picks_and_settings_run_as_the_front_end_s_do() {
    super::isolated(|| {
        let host = host(Serving::Spawned, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, _) = opened(&host, Serving::Spawned, &cwd);
        let (running, mut hub, _serving) = joined_across_a_link(&host, &opener, None);

        let picked = ask(
            &mut hub,
            1,
            WireOperation::CommitSelection {
                spec: OFFLINE_SPEC.into(),
                thinking: THINKING_OFF.into(),
                fast: false,
            },
        );
        let announced = picked.is_ok().then(|| announced_selection(&opener.events));
        let switched = ask(
            &mut hub,
            2,
            WireOperation::SwitchTask {
                task_id: TASK.into(),
                model: Some(OFFLINE_SPEC.into()),
                thinking: None,
            },
        );
        let change = smol::block_on(
            ModelChoice::new(Arc::new(ModelPolicy::default()), Timeouts::default())
                .change(Some(OFFLINE_SPEC.into()), None),
        )
        .unwrap();
        let switched_in_process = in_process(&opener, |reply| SessionCommand::SwitchTask {
            task_id: TASK.into(),
            change: Box::new(change),
            reply,
        });
        let reloaded = ask(&mut hub, 3, WireOperation::ReloadSettings);
        drop((hub, running));
        shut(host, opener);

        assert_eq!(picked, Ok(WireOutcome::Done));
        assert_eq!(
            announced.map(|announced| (announced.model, announced.fast)),
            Some((OFFLINE_SPEC.to_owned(), false))
        );
        assert_eq!(
            switched,
            switched_in_process
                .map(|switched| WireOutcome::TaskSwitched {
                    switched: switched.into(),
                })
                .map_err(WireControlError::from),
            "{NOT_AS_IN_PROCESS}"
        );
        assert_eq!(reloaded, Ok(WireOutcome::Done));
    });
}

/// A link moves a session and picks its model only within the session's space, as the front end
/// that opened it does.
#[test]
fn a_link_keeps_a_session_within_its_space() {
    super::isolated(|| {
        let host = host(Serving::Spawned, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (theirs, _) = client.project(MOVED_TO);
        let state = StateDir::resolve().unwrap();
        client_space(&state, &theirs);
        let blocked = json!({"models": {"chat": {"except": [OFFLINE_SPEC]}}});
        let blocked = serde_json::from_value(blocked).unwrap();
        SessionDatabase::open_state(&state)
            .unwrap()
            .spaces()
            .update(GENERAL, None, ACTOR, |general| general.limits = blocked)
            .unwrap();
        let (opener, _) = opened(&host, Serving::Spawned, &cwd);
        let (running, mut hub, _serving) = joined_across_a_link(&host, &opener, None);

        let moved = WireOperation::Transition {
            transition: WireTransition::Rebind { cwd: theirs },
        };
        let moved = ask(&mut hub, 1, moved);
        let picked = WireOperation::CommitSelection {
            spec: OFFLINE_SPEC.into(),
            thinking: THINKING_OFF.into(),
            fast: false,
        };
        let picked = ask(&mut hub, 2, picked);
        drop((hub, running));
        shut(host, opener);

        let moved = moved.unwrap_err().to_string();
        assert!(moved.contains(CLIENT_SPACE), "{moved}");
        let picked = picked.unwrap_err().to_string();
        assert!(picked.contains(OFFLINE_SPEC), "{picked}");
    });
}

/// The Lua of a tab's host, which records each click it runs and adopts each fork as the
/// session it already is.
#[derive(Default)]
struct TabLua {
    clicks: Mutex<Vec<(u64, usize)>>,
    forks: Mutex<Vec<SessionId>>,
}

impl HostLua for TabLua {
    fn click(&self, buffer_id: u64, row: usize) -> Resolving<bool> {
        locked(&self.clicks).push((buffer_id, row));
        Box::pin(future::ready(Ok(true)))
    }

    fn adopt_fork(&self, fork: ForkedSession) -> Resolving<SessionId> {
        let session = fork.session.id;
        locked(&self.forks).push(session);
        Box::pin(future::ready(Ok(session)))
    }

    fn implement(&self, _: HostPlanHandoff) -> Resolving<HostImplemented> {
        Box::pin(future::ready(Err(NO_FRESH_SESSION.into())))
    }
}

/// R-4RLUA: a buffer click and a fork across a link reach the Lua of the tab whose host runs
/// the session, as the tab's own click and fork do, and an action no buffer offers reaches
/// nothing.
#[test]
fn a_remote_click_and_fork_reach_the_lua_of_the_tab_s_host() {
    super::isolated(|| {
        let host = host(Serving::PublishedTab, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let lua = Arc::new(TabLua::default());
        let opener = tab_asking(
            &host,
            &cwd,
            TabParams {
                host_lua: Some(Arc::clone(&lua) as Arc<dyn HostLua>),
                ..TabParams::default()
            },
        );
        let publication = publish(&host, session_of(&opener));
        let (running, mut hub, _serving) = joined_across_a_link(&host, &opener, None);
        let _buffer = sent_live_buffer(&opener.reads.events, &mut hub);

        let clicked = ask(
            &mut hub,
            1,
            WireOperation::BufferAction {
                buffer_id: CLICKED_BUFFER,
                action: BUFFER_CLICK_ACTION.into(),
                row: CLICKED_ROW,
            },
        );
        let unoffered = ask(
            &mut hub,
            2,
            WireOperation::BufferAction {
                buffer_id: CLICKED_BUFFER,
                action: UNOFFERED_ACTION.into(),
                row: CLICKED_ROW,
            },
        );
        let forked = ask(&mut hub, 3, WireOperation::Fork { at: None });
        drop((hub, running, publication));
        shut(host, opener);

        assert_eq!(clicked, Ok(WireOutcome::Flag { value: true }));
        assert_eq!(unoffered, Ok(WireOutcome::Flag { value: false }));
        assert_eq!(*locked(&lua.clicks), [(CLICKED_BUFFER, CLICKED_ROW)]);
        let adopted = locked(&lua.forks).clone();
        assert!(
            matches!((&forked, adopted.as_slice()), (Ok(WireOutcome::Forked { session, .. }), [fork]) if session == fork),
            "{forked:?}"
        );
    });
}

/// A live buffer [`CLICKED_BUFFER`], published by the session `events` belongs to. The caller
/// holds it while it is live.
fn live_buffer(events: &SessionEvents) -> Arc<SharedBuf> {
    let buffer = Arc::new(SharedBuf::restored(CLICKED_BUFFER, BufferState::default()));
    events
        .sender(HOST_EVENT_RUN_ID)
        .send(AgentEvent::LiveToolBuf {
            id: BUFFER_CALL.into(),
            body: Arc::clone(&buffer),
        })
        .unwrap();
    buffer
}

/// [`live_buffer`], published once the link joined over `hub` subscribed, and read on `hub`
/// once the link sent it.
fn sent_live_buffer(events: &SessionEvents, hub: &mut Channel) -> Arc<SharedBuf> {
    let WireChannelFrame::Snapshot(_) = next_frame(hub) else {
        panic!("{SNAPSHOT_FIRST}");
    };
    let buffer = live_buffer(events);
    loop {
        if let WireChannelFrame::Frame(frame) = next_frame(hub)
            && let Ok(frame) = serde_json::from_str::<WireFrame>(frame.get())
            && matches!(frame.envelope.event, WireEvent::LiveToolBuf { .. })
        {
            return buffer;
        }
    }
}

/// R-CBUFFERCAP: a link clicks only a buffer its host sent it of the session it joined. The
/// id of another tab's buffer, published or private, reaches no plugin, as an id the host
/// never had does.
#[test_case(true; "published")]
#[test_case(false; "private")]
fn a_link_never_clicks_another_tab_s_buffer(published: bool) {
    super::isolated(|| {
        let host = host(Serving::PublishedTab, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let lua = Arc::new(TabLua::default());
        let tab_params = || TabParams {
            host_lua: Some(Arc::clone(&lua) as Arc<dyn HostLua>),
            ..TabParams::default()
        };
        let opener = tab_asking(&host, &cwd, tab_params());
        let other = tab_asking(&host, &cwd, tab_params());
        let publications = [
            Some(publish(&host, session_of(&opener))),
            published.then(|| publish(&host, session_of(&other))),
        ];
        let (running, mut hub, _serving) = joined_across_a_link(&host, &opener, None);
        let _buffer = live_buffer(&other.reads.events);

        let clicked = ask(
            &mut hub,
            1,
            WireOperation::BufferAction {
                buffer_id: CLICKED_BUFFER,
                action: BUFFER_CLICK_ACTION.into(),
                row: CLICKED_ROW,
            },
        );
        drop((hub, running, publications));
        if let Some(session) = other.session {
            smol::block_on(session.close());
        }
        shut(host, opener);

        assert_eq!(clicked, Ok(WireOutcome::Flag { value: false }));
        assert!(locked(&lua.clicks).is_empty(), "{FOREIGN_CLICK_RAN}");
    });
}

/// R-CBUFFERCAP: a click runs the host's plugin code, so it runs only for a link whose cap
/// lets its sessions run shell commands unasked.
#[test_case(PermissionMode::Ask, false; "ask")]
#[test_case(PermissionMode::Auto, true; "auto")]
fn a_link_s_click_runs_only_under_a_cap_that_runs_code(cap: PermissionMode, runs: bool) {
    super::isolated(|| {
        let host = host(Serving::PublishedTab, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let lua = Arc::new(TabLua::default());
        let opener = tab_asking(
            &host,
            &cwd,
            TabParams {
                host_lua: Some(Arc::clone(&lua) as Arc<dyn HostLua>),
                ..TabParams::default()
            },
        );
        opener.reads.permissions.set_session_mode(Some(cap.clone()));
        let publication = publish(&host, session_of(&opener));
        let (running, mut hub, _serving) =
            joined_across_a_link(&host, &opener, Some(policy_capped_at(cap)));
        let _buffer = sent_live_buffer(&opener.reads.events, &mut hub);

        let clicked = ask(
            &mut hub,
            1,
            WireOperation::BufferAction {
                buffer_id: CLICKED_BUFFER,
                action: BUFFER_CLICK_ACTION.into(),
                row: CLICKED_ROW,
            },
        );
        drop((hub, running, publication));
        shut(host, opener);

        let ran: &[(u64, usize)] = if runs {
            &[(CLICKED_BUFFER, CLICKED_ROW)]
        } else {
            &[]
        };
        assert_eq!(*locked(&lua.clicks), ran);
        let expected = if runs {
            Ok(WireOutcome::Flag { value: true })
        } else {
            Err(WireControlError::Refused {
                message: format!("{CLICK_BUFFER} {RUNS_CODE}"),
            })
        };
        assert_eq!(clicked, expected);
    });
}

/// FU-ATTACHBUFFERS: a link that joins while a buffer runs follows it from its snapshot, as one
/// that heard the buffer's event does: the buffer's next lines reach the client before its call
/// settles, and an Auto link's click runs the host's callback.
#[test]
fn a_link_joined_while_a_buffer_runs_streams_and_clicks_it() {
    super::isolated(|| {
        let host = host(Serving::PublishedTab, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let lua = Arc::new(TabLua::default());
        let opener = tab_asking(
            &host,
            &cwd,
            TabParams {
                host_lua: Some(Arc::clone(&lua) as Arc<dyn HostLua>),
                ..TabParams::default()
            },
        );
        opener
            .reads
            .permissions
            .set_session_mode(Some(PermissionMode::Auto));
        let publication = publish(&host, session_of(&opener));
        let buffer = live_buffer(&opener.reads.events);
        let (running, mut hub, _serving) =
            joined_across_a_link(&host, &opener, Some(policy_capped_at(PermissionMode::Auto)));
        let WireChannelFrame::Snapshot(snapshot) = next_frame(&mut hub) else {
            panic!("{SNAPSHOT_FIRST}");
        };

        let clicked = ask(
            &mut hub,
            1,
            WireOperation::BufferAction {
                buffer_id: CLICKED_BUFFER,
                action: BUFFER_CLICK_ACTION.into(),
                row: CLICKED_ROW,
            },
        );
        buffer.append(SnapshotLine::plain(STREAMED.into()));
        opener
            .reads
            .events
            .sender(HOST_EVENT_RUN_ID)
            .send(AgentEvent::ToolAbandoned {
                id: BUFFER_CALL.into(),
                reason: AbandonReason::TurnEnded,
                finished: false,
            })
            .unwrap();
        let mut streamed = Vec::new();
        loop {
            match next_frame(&mut hub) {
                WireChannelFrame::Buffer(update) => streamed.push(update.get().to_owned()),
                WireChannelFrame::Frame(frame)
                    if serde_json::from_str::<WireFrame>(frame.get()).is_ok_and(|frame| {
                        matches!(frame.envelope.event, WireEvent::ToolAbandoned { .. })
                    }) =>
                {
                    break;
                }
                _ => {}
            }
        }
        drop((hub, running, publication, buffer));
        shut(host, opener);

        assert!(snapshot.get().contains(BUFFER_CALL), "{RUNNING_UNSENT}");
        assert_eq!(
            clicked,
            Ok(WireOutcome::Flag { value: true }),
            "{RUNNING_UNCLICKED}"
        );
        assert_eq!(
            *locked(&lua.clicks),
            [(CLICKED_BUFFER, CLICKED_ROW)],
            "{RUNNING_UNCLICKED}"
        );
        assert!(
            streamed.iter().any(|update| update.contains(STREAMED)),
            "{RUNNING_UNSTREAMED}: {streamed:?}"
        );
    });
}

/// The Lua of a host with no front end, which runs each fork as a session of the host's own.
struct RunsForks(ForkRunner);

impl HostLua for RunsForks {
    fn click(&self, _: u64, _: usize) -> Resolving<bool> {
        Box::pin(future::ready(Ok(false)))
    }

    fn adopt_fork(&self, fork: ForkedSession) -> Resolving<SessionId> {
        self.0.run(fork)
    }

    fn implement(&self, handoff: HostPlanHandoff) -> Resolving<HostImplemented> {
        self.0.implement(handoff)
    }
}

/// R-4FORKSERVE: a fork across a link of a session a host without a front end runs, as
/// `caudra serve` runs one, runs on the host, so the controller that asked for it joins it.
#[test]
fn a_fork_across_a_link_runs_on_a_host_that_runs_its_forks() {
    super::isolated(|| {
        let host = host(Serving::Spawned, |_| {});
        let client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let tab = TabParams {
            host_lua: Some(Arc::new(RunsForks(host.host.fork_runner())) as Arc<dyn HostLua>),
            ..TabParams::default()
        };
        let opener = open_tab(
            &host,
            Open::New {
                cwd,
                space: GENERAL,
            },
            tab,
        );
        let source = session_of(&opener);
        queue(&opener, PROMPT, AgentMode::Build);
        script.reply(Reply::Text(REPLY));
        texts_until_reply(&opener.events, &mut opener.events.snapshot.sequence.clone());
        let (running, mut hub, _serving) = joined_across_a_link(&host, &opener, None);

        let forked = ask(&mut hub, 1, WireOperation::Fork { at: None });
        let fork = match &forked {
            Ok(WireOutcome::Forked { session, .. }) => Some(*session),
            _ => None,
        };
        let joined = fork.map(|fork| join(&host, fork).map(|fork| session_of(&fork)));
        drop((hub, running));
        shut(host, opener);

        assert!(fork.is_some(), "{forked:?}");
        assert_ne!(fork, Some(source), "{forked:?}");
        assert_eq!(joined, fork.map(Ok));
    });
}

/// A session of a host that runs its forks and fresh sessions itself, as `caudra serve` does,
/// whose new sessions start in yolo. It works in `space` and runs in ask, which every cap admits.
fn implementing_host(space: SpaceId) -> (Host, NativeAttachment, PathBuf, Script) {
    let host = host(Serving::Spawned, |params| {
        params.permission_mode = Some(PermissionMode::Yolo);
    });
    let client = host.connect();
    let (cwd, script) = client.project(PROJECT);
    let tab = TabParams {
        host_lua: Some(Arc::new(RunsForks(host.host.fork_runner())) as Arc<dyn HostLua>),
        ..TabParams::default()
    };
    let opener = open_tab(
        &host,
        Open::New {
            cwd: cwd.clone(),
            space,
        },
        tab,
    );
    opener
        .reads
        .permissions
        .set_session_mode(Some(PermissionMode::Ask));
    (host, opener, cwd, script)
}

/// A link to a host that lets it start sessions as `allow_new_sessions` says, in `cwd` when
/// `inside_root`, at most in `cap`.
fn opening_policy(
    allow_new_sessions: bool,
    inside_root: bool,
    cap: PermissionMode,
    cwd: &Path,
) -> PolicySource {
    let roots = match inside_root {
        true => vec![cwd.canonicalize().unwrap()],
        false => Vec::new(),
    };
    Arc::new(move || RemotePolicy {
        connection: ConnectionPolicy {
            allow_new_sessions,
            roots: roots.clone(),
            max_permission_mode: cap.clone(),
        },
        paused: false,
        enabled: true,
    })
}

/// The Clear and implement of the plan written in `cwd`.
fn clear_and_implement(cwd: &Path) -> WireOperation {
    let plan = cwd.join(PLAN_FILE);
    fs::write(&plan, PLAN).unwrap();
    WireOperation::ClearAndImplement {
        target: PlanTarget::Local(plan),
        content: PLAN.into(),
        header: PLAN_HEADER.into(),
    }
}

fn implemented_session(implemented: &WireResult) -> Option<SessionId> {
    match implemented {
        Ok(WireOutcome::Implemented { session, .. }) => Some(*session),
        _ => None,
    }
}

fn open_sessions(host: &Host) -> HashSet<SessionId> {
    smol::block_on(host.host.sessions())
        .into_iter()
        .map(|open| open.id)
        .collect()
}

/// R-4HANDOFFOP: a plan a controller across a link hands to a fresh session, as a tab's Clear
/// and implement does, starts on the host in a session of its own, never above the link's cap,
/// and the host answers that session. The session the link joined runs on.
#[test]
fn a_plan_across_a_link_starts_in_a_fresh_session_on_the_host() {
    super::isolated(|| {
        let (host, opener, cwd, script) = implementing_host(GENERAL);
        let source = session_of(&opener);
        let policy = opening_policy(true, true, PermissionMode::Auto, &cwd);
        let (running, mut hub, _serving) = joined_across_a_link(&host, &opener, Some(policy));
        script.reply(Reply::Text(REPLY));

        let implemented = ask(&mut hub, 1, clear_and_implement(&cwd));
        script.requested();
        let sent = script.last_sent();
        let fresh = implemented_session(&implemented);
        let mode = fresh.map(|fresh| join(&host, fresh).unwrap().reads.permissions.mode());
        let open = open_sessions(&host);
        drop((hub, running));
        shut(host, opener);

        assert!(
            fresh.is_some_and(|fresh| fresh != source),
            "{NOT_IMPLEMENTED}: {implemented:?}"
        );
        assert!(
            said(&sent)
                .iter()
                .any(|text| text.contains(PLAN_HEADER) && text.contains(PLAN)),
            "{NOT_IMPLEMENTED}"
        );
        assert_eq!(mode, Some(PermissionMode::Auto), "{ABOVE_LINK_CAP}");
        assert_eq!(open, HashSet::from_iter([source].into_iter().chain(fresh)));
    });
}

/// A plan's fresh session works in the space of the session that wrote the plan, also in a folder
/// whose own space is another.
#[test]
fn a_plan_across_a_link_stays_in_the_space_it_was_written_in() {
    super::isolated(|| {
        let elsewhere = TempDir::new().unwrap();
        let space = client_space(&StateDir::resolve().unwrap(), elsewhere.path());
        let (host, opener, cwd, script) = implementing_host(space);
        let (running, mut hub, _serving) = joined_across_a_link(&host, &opener, None);
        script.reply(Reply::Text(REPLY));

        let implemented = ask(&mut hub, 1, clear_and_implement(&cwd));
        script.requested();
        let fresh = implemented_session(&implemented)
            .and_then(|fresh| join(&host, fresh).unwrap().reads.permissions.space());
        drop((hub, running));
        shut(host, opener);

        assert_eq!(
            fresh.map(|fresh| fresh.shown().space()),
            Some(space),
            "{implemented:?}"
        );
    });
}

/// R-4HANDOFFOP: a link that may not start a session, as the link limits turn new sessions off or
/// the session works outside its roots, or whose cap runs no code a plan file needs, starts no
/// session for a plan it hands over, and the session it joined runs on.
#[test_case(false, true, PermissionMode::Auto, NEW_SESSIONS_OFF ; "new_sessions_off")]
#[test_case(true, false, PermissionMode::Auto, OUTSIDE_ROOTS ; "outside_roots")]
#[test_case(true, true, PermissionMode::Ask, RUNS_CODE ; "capped")]
fn a_plan_a_link_may_not_start_starts_no_session(
    allow_new_sessions: bool,
    inside_root: bool,
    cap: PermissionMode,
    refusal: &str,
) {
    super::isolated(|| {
        let (host, opener, cwd, _script) = implementing_host(GENERAL);
        let source = session_of(&opener);
        let policy = opening_policy(allow_new_sessions, inside_root, cap, &cwd);
        let (running, mut hub, _serving) = joined_across_a_link(&host, &opener, Some(policy));

        let implemented = ask(&mut hub, 1, clear_and_implement(&cwd));
        let open = open_sessions(&host);
        drop((hub, running));
        shut(host, opener);

        let Err(WireControlError::Refused { message }) = implemented else {
            panic!("{STARTED_REFUSED}: {implemented:?}");
        };
        assert!(message.contains(refusal), "{message}");
        assert_eq!(open, HashSet::from([source]), "{STARTED_REFUSED}");
    });
}

/// A fork across a link of a session on a host whose new sessions start in yolo runs no higher
/// than the link's cap.
#[test]
fn a_fork_across_a_link_runs_no_higher_than_the_link_s_cap() {
    super::isolated(|| {
        let (host, opener, cwd, script) = implementing_host(GENERAL);
        queue(&opener, PROMPT, AgentMode::Build);
        script.reply(Reply::Text(REPLY));
        texts_until_reply(&opener.events, &mut opener.events.snapshot.sequence.clone());
        let policy = opening_policy(true, true, PermissionMode::Auto, &cwd);
        let (running, mut hub, _serving) = joined_across_a_link(&host, &opener, Some(policy));

        let forked = ask(&mut hub, 1, WireOperation::Fork { at: None });
        let mode = match &forked {
            Ok(WireOutcome::Forked { session, .. }) => {
                Some(join(&host, *session).unwrap().reads.permissions.mode())
            }
            _ => None,
        };
        drop((hub, running));
        shut(host, opener);

        assert!(
            mode.as_ref()
                .is_some_and(|mode| *mode != PermissionMode::Yolo),
            "{ABOVE_LINK_CAP}: {forked:?} {mode:?}"
        );
    });
}

/// A fork is a session the link makes, so a link that may not start a session, as `[link]
/// allow_new_sessions` is off or the session works outside its roots, opens no fork on a host
/// that runs its forks.
#[test_case(false, true, NEW_SESSIONS_OFF ; "new_sessions_off")]
#[test_case(true, false, OUTSIDE_ROOTS ; "outside_roots")]
fn a_fork_a_link_may_not_start_opens_no_session(
    allow_new_sessions: bool,
    inside_root: bool,
    refusal: &str,
) {
    super::isolated(|| {
        let (host, opener, cwd, script) = implementing_host(GENERAL);
        let source = session_of(&opener);
        queue(&opener, PROMPT, AgentMode::Build);
        script.reply(Reply::Text(REPLY));
        texts_until_reply(&opener.events, &mut opener.events.snapshot.sequence.clone());
        let policy = opening_policy(allow_new_sessions, inside_root, PermissionMode::Auto, &cwd);
        let (running, mut hub, _serving) = joined_across_a_link(&host, &opener, Some(policy));

        let forked = ask(&mut hub, 1, WireOperation::Fork { at: None });
        let open = open_sessions(&host);
        drop((hub, running));
        shut(host, opener);

        let Err(WireControlError::Refused { message }) = forked else {
            panic!("{STARTED_REFUSED}: {forked:?}");
        };
        assert!(message.contains(refusal), "{message}");
        assert_eq!(open, HashSet::from([source]), "{STARTED_REFUSED}");
    });
}

/// R-4HANDOFFOP: a controller that lost the reply to a plan it handed over and sends it again
/// under the same id starts no second session, and the first one's status names the session it
/// started.
#[test]
fn a_plan_handed_over_again_after_a_lost_reply_starts_no_second_session() {
    super::isolated(|| {
        let (host, opener, cwd, script) = implementing_host(GENERAL);
        let source = session_of(&opener);
        let policy = opening_policy(true, true, PermissionMode::Auto, &cwd);
        let (running, mut hub, _serving) = joined_across_a_link(&host, &opener, Some(policy));
        script.reply(Reply::Text(REPLY));
        let implement = clear_and_implement(&cwd);

        let implemented = ask(&mut hub, 1, implement.clone());
        script.requested();
        let again = ask(&mut hub, 1, implement);
        let status = ask(&mut hub, 2, WireOperation::Status { of: OperationId(1) });
        let open = open_sessions(&host);
        drop((hub, running));
        shut(host, opener);

        let fresh = implemented_session(&implemented);
        assert!(fresh.is_some(), "{NOT_IMPLEMENTED}: {implemented:?}");
        assert_eq!(
            again,
            Err(WireControlError::Duplicate { op: OperationId(1) }),
            "{STARTED_TWICE}"
        );
        assert_eq!(
            status,
            Ok(WireOutcome::Status {
                status: WireOperationStatus::Settled {
                    result: Box::new(implemented),
                },
            }),
            "{STARTED_TWICE}"
        );
        assert_eq!(
            open,
            HashSet::from_iter([source].into_iter().chain(fresh)),
            "{STARTED_TWICE}"
        );
    });
}

/// A link reaches a session only at the intersection of the node's cap and the session's
/// mode: a session running above the cap, as one a TUI started with `--yolo` does, is refused
/// to a join, and one raised above it once joined has each request refused.
#[test]
fn yolo_never_raises_the_cap_of_a_link() {
    super::isolated(|| {
        let host = host(Serving::Spawned, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, _) = opened(&host, Serving::Spawned, &cwd);
        let permissions = Arc::clone(&opener.reads.permissions);
        permissions.set_session_mode(Some(PermissionMode::Ask));
        let (running, mut hub, _serving) =
            joined_across_a_link(&host, &opener, Some(policy_capped_at(PermissionMode::Ask)));

        permissions.set_session_mode(Some(PermissionMode::Yolo));
        let asked = ask(
            &mut hub,
            1,
            WireOperation::Query {
                query: WireQuery::Context { task_id: None },
            },
        );
        let refused = NativeLink::admit(
            join(&host, session_of(&opener)).unwrap(),
            Some(policy_capped_at(PermissionMode::Auto)),
            false,
        )
        .err();
        drop((hub, running));
        shut(host, opener);

        let Err(WireControlError::Refused { message }) = asked else {
            panic!("a request ran above the cap: {asked:?}");
        };
        assert!(message.contains(ABOVE_CAP), "{message}");
        assert!(
            refused.is_some_and(|refused| refused.contains(ABOVE_CAP)),
            "a join reached a session above the cap"
        );
    });
}
