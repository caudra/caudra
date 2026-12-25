//! Sessions the host spawns for a native client, beside the ACP clients attached to them.

use std::collections::HashMap;
use std::fs::Permissions;
use std::future::{Future, ready};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use caudra_agent::decisions::Decisions;
use caudra_agent::headless::TabRuntime;
use caudra_agent::mcp::config::{
    McpConfig, McpServerStatus, RawServerConfig, RawStdioFields, RawTransport,
};
use caudra_agent::mcp::{McpCommand, McpHandle, start_with_config};
use caudra_agent::native::{WirePeerAnswer, WirePeerFrame, WirePeerRead};
use caudra_agent::peers::{PeerDescriptor, PeerHost};
use caudra_agent::prompt::{PromptId, ResolvedSlots, Slot, SlotEntry};
use caudra_agent::session::NativeSubscription;
use caudra_agent::session::control::{ControlError, ControlReply, QueueRequest, SessionCommand};
use caudra_agent::session::turn::{PromptSlotSource, SlotContext};
use caudra_agent::types::{AgentEvent, Answerer};
use caudra_agent::{AgentConfig, AgentInput, AgentMode, StoredSession};
use caudra_config::InboundPolicy;
use caudra_config::decisions::DecisionsConfig;
use caudra_config::mcp::DEFAULT_TIMEOUT_MS;
use caudra_config::spaces::SpaceContext;
use caudra_link::Channel;
use caudra_providers::{ContentBlock, Message, Role, ThinkingConfig};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{PermissionMode, SessionLease};
use caudra_storage::spaces::GENERAL;
use serde_json::{Value, json};
use smol::{Timer, future};
use test_case::test_case;

use super::joins::{ask, joined_across_a_link, next_frame};
use super::{
    Host, PRIVATE_DIR_MODE, REQUEST_PERMISSION, Reply, is_response, methods, update_kind, updates,
};
use crate::asks::NATIVE_PERMISSION_RESOLVED;
use crate::locked;
use crate::native::{WireChannelFrame, WireOperation, WireOutcome};
use crate::owner::NativeAttachment;
use crate::server::{
    ALREADY_OPEN, FOREIGN_LEASE, NO_TABS, Open, SharedMcp, SharedMcpStart, TabMcp, TabParams,
};
use crate::test_support::{FRAME_TIMEOUT, SELECTED_SPEC, history_items};

pub(super) const PROJECT: &str = "project";
pub(super) const PROMPT: &str = "rename foo to bar";
const FORK_PROMPT: &str = "now rename bar to baz";
pub(super) const REPLY: &str = "Renamed.";
const NO_EVENT: &str = "the native client hears the session's events";
const SLOT_PLUGIN: &str = "tab";
const FIRST_SLOT: &str = "Name every variable in snake case.";
const SECOND_SLOT: &str = "Name every variable in camel case.";
const TAB_DECISION_TIMEOUT_MS: u64 = 4321;
const MCP_SERVER: &str = "shared";
const PEER_NAME: &str = "elsewhere";
const PRIVATE_PEER: &str = "hidden";
const PRIVATE_PEER_LISTED: &str =
    "a link's peer directory lists every peer but the sessions the host holds private";
const NOT_HOSTED: &str = "the host lists a tab's session only while the tab publishes it";
const HELD_PROMPT: &str = "the tab still holds this";
const HELD_REPLY: &str = "Held.";
const STORED_PROMPT: &str = "storage holds only this";
const GUARDED_CALL: &str = "toolu_guarded";
const ALLOW_ONCE: &str = "allow_once";
const CONTROLLER_LABEL: &str = "ACP ";
const PEER_CHANGE_UNSENT: &str =
    "a link sends its session's peer registration, and sends it again when it changes";
const HELD_ONLY: &str =
    "an attached session runs on the conversation its tab holds, never on what storage holds";

/// The text of every event `events` hears up to and including `REPLY`, after checking each
/// follows the one before it, from the first event after `heard`, which moves to the last.
pub(super) fn texts_until_reply(events: &NativeSubscription, heard: &mut u64) -> Vec<String> {
    let mut texts = Vec::new();
    loop {
        let event = smol::block_on(future::or(
            async { events.recv_sequenced_async().await.expect(NO_EVENT) },
            async {
                Timer::after(FRAME_TIMEOUT).await;
                panic!("{NO_EVENT}");
            },
        ));
        assert_eq!(
            event.sequence,
            *heard + 1,
            "the native client missed an event"
        );
        *heard = event.sequence;
        if let AgentEvent::TextDelta { text } = &event.envelope.event {
            texts.push(text.clone());
            if text == REPLY {
                return texts;
            }
        }
    }
}

/// A session opened for a native client runs a turn an attached ACP client prompted, and both
/// hear it; once the host stopped, the native control is refused as closed.
#[test]
fn a_natively_opened_session_runs_a_turn_both_its_clients_hear() {
    super::isolated(|| {
        let host = Host::start();
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let attachment = smol::block_on(host.host.open_native(
            Open::New {
                cwd: cwd.clone(),
                space: GENERAL,
            },
            TabParams::default(),
        ))
        .unwrap();
        let id = attachment.events.snapshot.session_id.unwrap();
        let sid = json!(id.to_string());

        let resumed = client.reopen(methods::SESSION_RESUME, &sid, &cwd);
        let prompt = client.prompt(&sid, PROMPT);
        script.reply(Reply::Text(REPLY));
        let frames = client.until_response(prompt);
        let native = texts_until_reply(
            &attachment.events,
            &mut attachment.events.snapshot.sequence.clone(),
        );
        host.shutdown();
        let (reply, _) = ControlReply::channel();
        let after_stop = attachment
            .control
            .request(SessionCommand::Queue(QueueRequest::List { reply }).into());

        assert!(
            resumed.last().unwrap().get("result").is_some(),
            "{resumed:?}"
        );
        let heard: Vec<&Value> = frames
            .iter()
            .filter(|frame| update_kind(frame) == Some(updates::AGENT_MESSAGE_CHUNK))
            .map(|frame| &frame["params"]["update"]["content"]["text"])
            .collect();
        assert_eq!(heard, [REPLY]);
        assert!(is_response(frames.last().unwrap(), prompt));
        assert_eq!(native, [REPLY]);
        assert!(matches!(after_stop, Err(ControlError::Closed)));
    });
}

/// A native client loads a stored session, but not one the host already runs.
#[test]
fn a_native_client_loads_a_stored_session_the_host_does_not_run() {
    super::isolated(|| {
        let host = Host::start();
        let mut client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (sid, _) = client.open(&cwd);
        let close = client.request(methods::SESSION_CLOSE, json!({"sessionId": sid}));
        client.response(close);
        let id = sid.as_str().unwrap().parse().unwrap();
        let load = || {
            smol::block_on(host.host.open_native(
                Open::Load {
                    session: id,
                    cwd: cwd.clone(),
                },
                TabParams::default(),
            ))
        };

        let loaded = load().unwrap();
        let again = load().err().unwrap();
        host.shutdown();

        assert_eq!(loaded.events.snapshot.session_id, Some(id));
        assert_eq!(again.message, ALREADY_OPEN);
    });
}

/// A host that serves no tabs refuses a tab attaching its session, and never runs it.
#[test]
fn a_host_without_tabs_refuses_a_tab_attaching_its_session() {
    super::isolated(|| {
        let host = Host::start();
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let storage = StateDir::resolve().unwrap();
        let session = Box::new(StoredSession::new(SELECTED_SPEC, &cwd.to_string_lossy()));
        let id = session.id;
        let lease = Arc::new(SessionLease::acquire(&storage, id).unwrap());

        let refused = smol::block_on(host.host.open_native(
            Open::Attach {
                session,
                lease,
                cwd: cwd.clone(),
                plan: None,
            },
            TabParams::default(),
        ))
        .err()
        .map(|error| error.message);
        let listed_refused = listed(&host, id);
        host.shutdown();

        assert_eq!(refused.as_deref(), Some(NO_TABS));
        assert!(!listed_refused, "{NOT_HOSTED}");
    });
}

/// A tab attaches its own session, stored or not yet, under the lease it holds: the host opens
/// it under that id without leasing it again, runs it unpublished, so no client of the host
/// lists or loads it, and refuses to open it once more while it runs.
#[test_case(true; "stored")]
#[test_case(false; "never_stored")]
fn a_tab_attaches_its_own_session_under_the_lease_it_holds(stored: bool) {
    super::isolated(|| {
        let host = Host::for_tabs(None, None);
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let storage = StateDir::resolve().unwrap();
        let mut held = StoredSession::new(SELECTED_SPEC, &cwd.to_string_lossy());
        if stored {
            held.save(&storage).unwrap();
        }
        let id = held.id;
        let lease = Arc::new(SessionLease::acquire(&storage, id).unwrap());
        let attach = || {
            smol::block_on(host.host.open_native(
                Open::Attach {
                    session: Box::new(held.clone()),
                    lease: Arc::clone(&lease),
                    cwd: cwd.clone(),
                    plan: None,
                },
                TabParams::default(),
            ))
        };

        let attachment = attach().unwrap();
        queue(&attachment, PROMPT, AgentMode::Build);
        script.reply(Reply::Text(REPLY));
        let heard = texts_until_reply(
            &attachment.events,
            &mut attachment.events.snapshot.sequence.clone(),
        );
        let listed_attached = listed(&host, id);
        let loaded = client.load(&json!(id.to_string()), &cwd).pop().unwrap();
        let again = attach().err().unwrap();
        smol::block_on(attachment.session.unwrap().close());
        host.shutdown();

        assert_eq!(attachment.events.snapshot.session_id, Some(id));
        assert_eq!(heard, [REPLY]);
        assert!(!listed_attached, "{NOT_HOSTED}");
        assert!(loaded.get("error").is_some(), "{NOT_HOSTED}: {loaded}");
        assert_eq!(again.message, ALREADY_OPEN);
    });
}

/// A tab attaches a session only under that session's own lease.
#[test]
fn a_tab_cannot_attach_a_session_under_another_sessions_lease() {
    super::isolated(|| {
        let host = Host::for_tabs(None, None);
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let storage = StateDir::resolve().unwrap();
        let other = Arc::new(SessionLease::acquire(&storage, SessionId::generate()).unwrap());
        let session = Box::new(StoredSession::new(SELECTED_SPEC, &cwd.to_string_lossy()));

        let refused = smol::block_on(host.host.open_native(
            Open::Attach {
                session,
                lease: other,
                cwd,
                plan: None,
            },
            TabParams::default(),
        ))
        .err()
        .unwrap();
        host.shutdown();

        assert_eq!(refused.message, FOREIGN_LEASE);
    });
}

/// A tab attaches its session as it holds it: the session's turn carries the conversation the
/// tab hands over, whatever storage holds, and the tab reads it back from the session's own
/// history, which is also the history its read resources name.
#[test_case(true; "stored_otherwise")]
#[test_case(false; "never_stored")]
fn a_tab_attaches_the_conversation_it_holds(stored: bool) {
    super::isolated(|| {
        let host = Host::for_tabs(None, None);
        let client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let storage = StateDir::resolve().unwrap();
        let mut held = StoredSession::new(SELECTED_SPEC, &cwd.to_string_lossy());
        if stored {
            held.replace_messages(history_items(&[Message::user(STORED_PROMPT.into())]));
            held.save(&storage).unwrap();
        }
        held.replace_messages(history_items(&[
            Message::user(HELD_PROMPT.into()),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: HELD_REPLY.into(),
                }],
                ..Message::default()
            },
        ]));
        let lease = Arc::new(SessionLease::acquire(&storage, held.id).unwrap());
        let attach = Open::Attach {
            session: Box::new(held),
            lease,
            cwd,
            plan: None,
        };

        let attachment = open_tab(&host, attach, TabParams::default());
        queue(&attachment, PROMPT, AgentMode::Build);
        script.reply(Reply::Text(REPLY));
        texts_until_reply(
            &attachment.events,
            &mut attachment.events.snapshot.sequence.clone(),
        );
        let sent = script.last_sent();
        let history = &attachment.reads.shares.history;
        let read_back = format!("{:?}", history.load().messages);
        let one_history = Arc::ptr_eq(&attachment.reads.resources.load().history, history);
        smol::block_on(attachment.session.unwrap().close());
        host.shutdown();

        let said = said(&sent);
        assert!(said.contains(&HELD_PROMPT), "{HELD_ONLY}: {said:?}");
        assert!(!said.contains(&STORED_PROMPT), "{HELD_ONLY}: {said:?}");
        assert!(read_back.contains(HELD_PROMPT), "{HELD_ONLY}: {read_back}");
        assert!(one_history, "{HELD_ONLY}");
    });
}

/// Whether the host lists `id` among the sessions it hosts.
fn listed(host: &Host, id: SessionId) -> bool {
    smol::block_on(host.host.sessions())
        .iter()
        .any(|open| open.id == id)
}

/// What the host opens for a native client that opens `opened` for a tab asking `tab`.
pub(super) fn open_tab(host: &Host, opened: Open, tab: TabParams) -> NativeAttachment {
    smol::block_on(host.host.open_native(opened, tab)).unwrap()
}

/// Queues `message` in `mode` as a tab does, past the ACP clients.
pub(super) fn queue(attachment: &NativeAttachment, message: &str, mode: AgentMode) {
    attachment
        .reads
        .queue
        .prompt(AgentInput {
            paste_ranges: Vec::new(),
            message: message.into(),
            message_id: None,
            mode,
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
        })
        .unwrap();
}

/// The text the user said in `messages`, in order.
pub(super) fn said(messages: &[Message]) -> Vec<&str> {
    messages
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// A native client forks a session the host runs, or one it stored, and is attached to the
/// fork: it hears every event the fork publishes, from the first, and the fork's turn carries
/// the source's conversation.
#[test_case(false; "running")]
#[test_case(true; "stored")]
fn a_native_fork_attaches_to_the_fork_from_its_first_event(stored: bool) {
    super::isolated(|| {
        let host = Host::start();
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let (sid, _) = client.open(&cwd);
        let prompt = client.prompt(&sid, PROMPT);
        script.reply(Reply::Text(REPLY));
        client.until_response(prompt);
        if stored {
            let close = client.request(methods::SESSION_CLOSE, json!({"sessionId": sid}));
            client.response(close);
        }
        let source: SessionId = sid.as_str().unwrap().parse().unwrap();

        let fork = open_tab(
            &host,
            Open::Fork {
                source,
                item_id: None,
                cwd,
            },
            TabParams::default(),
        );
        queue(&fork, FORK_PROMPT, AgentMode::Build);
        script.reply(Reply::Text(REPLY));
        let heard = texts_until_reply(&fork.events, &mut fork.events.snapshot.sequence.clone());
        let sent = script.last_sent();
        host.shutdown();

        assert!(
            fork.events
                .snapshot
                .session_id
                .is_some_and(|id| id != source)
        );
        assert_eq!(heard, [REPLY]);
        let said = said(&sent);
        let position = |text: &str| said.iter().position(|said| said.contains(text));
        assert!(position(PROMPT) < position(FORK_PROMPT), "{said:?}");
    });
}

/// Prompt slots a tab collects live, with the text the test sets.
struct LiveSlots(Mutex<&'static str>);

impl PromptSlotSource for LiveSlots {
    fn collect<'a>(
        &'a self,
        _: &'a AgentConfig,
        _: &'a SlotContext,
    ) -> Pin<Box<dyn Future<Output = ResolvedSlots> + Send + 'a>> {
        let mut slots = ResolvedSlots::default();
        slots.insert(
            PromptId::System,
            Slot::Conventions,
            SlotEntry {
                plugin: Arc::from(SLOT_PLUGIN),
                content: (*locked(&self.0)).to_owned(),
            },
        );
        Box::pin(ready(slots))
    }
}

/// The prompt slots a tab hands the host are what the session's prompt holds, and a change to
/// them reaches the next prompt the session builds, without starting it again.
#[test]
fn a_tab_prompt_slot_change_reaches_the_next_prompt_the_session_builds() {
    super::isolated(|| {
        let host = Host::start();
        let client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let slots = Arc::new(LiveSlots(Mutex::new(FIRST_SLOT)));
        let tab = TabParams {
            prompt_slots: Some(Arc::clone(&slots) as Arc<dyn PromptSlotSource>),
            ..TabParams::default()
        };
        let attachment = open_tab(
            &host,
            Open::New {
                cwd,
                space: GENERAL,
            },
            tab,
        );
        let mut heard = attachment.events.snapshot.sequence;
        let mut turn = |mode| {
            queue(&attachment, PROMPT, mode);
            script.reply(Reply::Text(REPLY));
            texts_until_reply(&attachment.events, &mut heard);
            script.last_system()
        };

        let first = turn(AgentMode::Build);
        *locked(&slots.0) = SECOND_SLOT;
        let rebuilt = turn(AgentMode::ReadOnly);
        host.shutdown();

        assert!(first.contains(FIRST_SLOT), "{first}");
        assert!(rebuilt.contains(SECOND_SLOT), "{rebuilt}");
        assert!(!rebuilt.contains(FIRST_SLOT), "{rebuilt}");
    });
}

/// The decision engine a tab hands the host screens the session's permission checks, as a
/// service of the session's own.
#[test]
fn a_tab_decision_engine_screens_the_session() {
    super::isolated(|| {
        let host = Host::start();
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let config = DecisionsConfig {
            timeout_ms: TAB_DECISION_TIMEOUT_MS,
            ..DecisionsConfig::default()
        };
        let decisions = Decisions::new(config, &StateDir::resolve().unwrap()).unwrap();
        let tab = TabParams {
            runtime: TabRuntime {
                decisions: Some(decisions),
                ..TabRuntime::default()
            },
            ..TabParams::default()
        };

        let attachment = open_tab(
            &host,
            Open::New {
                cwd,
                space: GENERAL,
            },
            tab,
        );
        let installed = attachment.reads.permissions.decisions();
        host.shutdown();

        let installed = installed.expect("the session screens with the tab's engine");
        assert_eq!(installed.config().timeout_ms, TAB_DECISION_TIMEOUT_MS);
        assert_eq!(installed.session(), attachment.events.snapshot.session_id);
    });
}

/// The MCP config of one server, which stays off until a toggle starts it.
fn shared_servers() -> McpConfig {
    let server = RawServerConfig {
        enabled: false,
        timeout: DEFAULT_TIMEOUT_MS,
        transport: RawTransport::Stdio(RawStdioFields {
            command: Vec::new(),
            environment: HashMap::new(),
        }),
    };
    McpConfig {
        mcp: HashMap::from([(MCP_SERVER.to_owned(), server)]),
        ..McpConfig::default()
    }
}

/// Where `server` stands once every command sent before stopping `mcp` ran.
fn status_after_shutdown(mcp: &McpHandle) -> Option<McpServerStatus> {
    smol::block_on(mcp.shutdown());
    mcp.reader()
        .load()
        .infos
        .iter()
        .find(|info| info.name == MCP_SERVER)
        .map(|info| info.status.clone())
}

/// A session runs on the MCP servers its tab shares and holds them while it runs, but leaves
/// them running once it stopped, for the other tabs that share them.
#[test]
fn a_tab_session_runs_on_shared_mcp_servers_it_never_stops() {
    super::isolated(|| {
        let host = Host::start();
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let mcp = start_with_config(shared_servers(), &SpaceContext::detached()).unwrap();
        let hold = Arc::new(());
        let held = Arc::downgrade(&hold);
        let elsewhere: SharedMcpStart = Arc::new(|_: PathBuf| {
            Box::pin(ready(SharedMcp {
                handle: None,
                hold: Arc::new(()),
            }))
        });
        let tab = TabParams {
            mcp: Some(TabMcp {
                opened: SharedMcp {
                    handle: Some(mcp.clone()),
                    hold,
                },
                start: elsewhere,
            }),
            ..TabParams::default()
        };

        let attachment = open_tab(
            &host,
            Open::New {
                cwd,
                space: GENERAL,
            },
            tab,
        );
        let served = attachment.reads.mcp.current().map(|served| {
            served
                .reader()
                .load()
                .infos
                .iter()
                .map(|info| info.name.clone())
                .collect::<Vec<_>>()
        });
        host.shutdown();
        mcp.send(McpCommand::Toggle {
            server: MCP_SERVER.into(),
            enabled: true,
        });

        assert_eq!(served, Some(vec![MCP_SERVER.to_owned()]));
        assert!(
            held.upgrade().is_none(),
            "the session let go of the servers"
        );
        assert!(matches!(
            status_after_shutdown(&mcp),
            Some(McpServerStatus::Failed(_))
        ));
    });
}

/// A peer of `session`, working in `cwd`, as another process would register it.
fn peer(session: SessionId, cwd: PathBuf) -> PeerDescriptor {
    PeerDescriptor {
        session_id: session,
        name: PEER_NAME.into(),
        cwd,
        mode: AgentMode::Build,
        permission_mode: PermissionMode::Ask,
        inbound: InboundPolicy::Accept,
        blocked: false,
        busy: false,
    }
}

/// A session registers with the peer host its tab hands the host while it runs, and leaves it
/// once it stopped.
#[test]
fn a_tab_session_registers_with_the_tabs_peer_host() {
    super::isolated(|| {
        let host = Host::start();
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let directory = tempfile::Builder::new()
            .permissions(Permissions::from_mode(PRIVATE_DIR_MODE))
            .tempdir()
            .unwrap();
        let peers = Arc::new(PeerHost::start_in(directory.path().into(), Arc::default()).unwrap());
        let tab = TabParams {
            peer_host: Some(Arc::clone(&peers)),
            ..TabParams::default()
        };

        let attachment = open_tab(
            &host,
            Open::New {
                cwd: cwd.clone(),
                space: GENERAL,
            },
            tab,
        );
        let id = attachment.events.snapshot.session_id.unwrap();
        let while_running = peers.register(peer(id, cwd.clone()));
        host.shutdown();
        let once_stopped = peers.register(peer(id, cwd));

        assert!(while_running.is_err(), "the session holds its registration");
        assert!(once_stopped.is_ok(), "{:?}", once_stopped.err());
    });
}

/// The inbound policy of the next peer frame `hub` reads that shows a registration, past
/// whatever frames come first.
fn next_peer_inbound(hub: &mut Channel) -> InboundPolicy {
    loop {
        if let WireChannelFrame::Peer(frame) = next_frame(hub) {
            let frame: WirePeerFrame = serde_json::from_str(frame.get()).unwrap();
            if let Some(state) = frame.state {
                return state.descriptor.inbound;
            }
        }
    }
}

/// R-CPEER: a link sends the peer registration of the session it joined, and sends it again
/// when only the registration changed, with nothing else to send.
#[test]
fn a_link_follows_its_sessions_peer_registration_as_it_changes() {
    super::isolated(|| {
        let host = Host::start();
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let directory = tempfile::Builder::new()
            .permissions(Permissions::from_mode(PRIVATE_DIR_MODE))
            .tempdir()
            .unwrap();
        let peers = Arc::new(PeerHost::start_in(directory.path().into(), Arc::default()).unwrap());
        let tab = TabParams {
            peer_host: Some(Arc::clone(&peers)),
            ..TabParams::default()
        };
        let attachment = open_tab(
            &host,
            Open::New {
                cwd,
                space: GENERAL,
            },
            tab,
        );
        let (running, mut hub, _serving) = joined_across_a_link(&host, &attachment, None);

        let shown = next_peer_inbound(&mut hub);
        let registration = attachment.reads.shares.peer.current();
        let refused = registration.map(|peer| peer.set_inbound(InboundPolicy::Refuse));
        let changed = next_peer_inbound(&mut hub);
        drop((hub, running));
        host.shutdown();

        assert_ne!(shown, InboundPolicy::Refuse, "{PEER_CHANGE_UNSENT}");
        assert_eq!(refused, Some(Ok(())), "{PEER_CHANGE_UNSENT}");
        assert_eq!(changed, InboundPolicy::Refuse, "{PEER_CHANGE_UNSENT}");
    });
}

/// The peers a link reads in the directory of the session it joined, by title, or the reason
/// the host refused the read.
fn directory_titles(hub: &mut Channel, named: bool) -> Result<Vec<String>, String> {
    let read = ask(
        hub,
        1,
        WireOperation::PeerRead {
            read: WirePeerRead::Directory { named },
        },
    );
    let Ok(WireOutcome::Peer { result }) = read else {
        return Err(format!("{read:?}"));
    };
    let mut titles: Vec<String> = match *result? {
        WirePeerAnswer::Named { peers } => peers.into_iter().map(|peer| peer.title).collect(),
        WirePeerAnswer::Listed { peers } => peers.into_iter().map(|peer| peer.name).collect(),
        answer => return Err(format!("{answer:?}")),
    };
    titles.sort();
    Ok(titles)
}

/// R-CPRIVATE: a link reading the peer directory of the session it joined never sees a
/// session the host holds private, and sees every other peer.
#[test_case(true; "named")]
#[test_case(false; "listed")]
fn a_link_s_peer_directory_leaves_out_private_sessions(named: bool) {
    super::isolated(|| {
        let host = Host::start();
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let directory = tempfile::Builder::new()
            .permissions(Permissions::from_mode(PRIVATE_DIR_MODE))
            .tempdir()
            .unwrap();
        let peers = Arc::new(PeerHost::start_in(directory.path().into(), Arc::default()).unwrap());
        let tab = TabParams {
            peer_host: Some(Arc::clone(&peers)),
            ..TabParams::default()
        };
        let attachment = open_tab(
            &host,
            Open::New {
                cwd: cwd.clone(),
                space: GENERAL,
            },
            tab,
        );
        let private = SessionId::generate();
        let _private_lease =
            SessionLease::acquire_private(&StateDir::resolve().unwrap(), private, true).unwrap();
        let _registrations = [
            peers
                .register(peer(SessionId::generate(), cwd.clone()))
                .unwrap(),
            peers
                .register(PeerDescriptor {
                    name: PRIVATE_PEER.into(),
                    ..peer(private, cwd)
                })
                .unwrap(),
        ];
        let (running, mut hub, _serving) = joined_across_a_link(&host, &attachment, None);
        next_peer_inbound(&mut hub);

        let titles = directory_titles(&mut hub, named);
        drop((hub, running));
        host.shutdown();

        assert_eq!(
            titles,
            Ok(vec![PEER_NAME.to_owned()]),
            "{PRIVATE_PEER_LISTED}"
        );
    });
}

/// A tab's agent asks its own questions and permissions, so an ACP client attached to the tab's
/// session is told which client settled each, even one it answered itself.
#[test]
fn a_tab_session_tells_its_clients_who_answered_a_permission() {
    super::isolated(|| {
        let host = Host::start();
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let attachment = open_tab(
            &host,
            Open::New {
                cwd: cwd.clone(),
                space: GENERAL,
            },
            TabParams::default(),
        );
        let sid = json!(attachment.events.snapshot.session_id.unwrap().to_string());
        client.reopen(methods::SESSION_RESUME, &sid, &cwd);
        script.reply(Reply::Tool { id: GUARDED_CALL });
        script.reply(Reply::Text(REPLY));
        let prompt = client.prompt(&sid, PROMPT);
        let frames = client.turn(prompt, ALLOW_ONCE);
        host.shutdown();

        assert!(
            frames
                .iter()
                .any(|frame| frame["method"] == REQUEST_PERMISSION),
            "{frames:#?}"
        );
        let resolved = &frames
            .iter()
            .find(|frame| frame["method"] == NATIVE_PERMISSION_RESOLVED)
            .unwrap_or_else(|| panic!("{frames:#?}"))["params"];
        assert_eq!(resolved["sessionId"], sid);
        let by: Answerer = serde_json::from_value(resolved["by"].clone()).unwrap();
        assert!(
            matches!(&by, Answerer::Controller { label } if label.starts_with(CONTROLLER_LABEL)),
            "{by:?}"
        );
    });
}
