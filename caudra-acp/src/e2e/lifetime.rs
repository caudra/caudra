//! How long a session a link joined runs: past the link, until something stops it.

use std::any::Any;
use std::collections::HashMap;
use std::future::ready;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier, Weak};
use std::thread;

use caudra_agent::StoredSession;
use caudra_agent::mcp::config::{McpConfig, RawServerConfig, RawStdioFields, RawTransport};
use caudra_agent::mcp::{McpHandle, start_with_config};
use caudra_agent::native::WireMcp;
use caudra_config::mcp::DEFAULT_TIMEOUT_MS;
use caudra_config::spaces::SpaceContext;
use caudra_link::Channel;
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::SessionLease;
use caudra_storage::spaces::GENERAL;
use serde_json::json;
use smol::{Task, Timer, future};
use test_case::test_case;

use super::joins::{Serving, host, join, joined_across_a_link, next_frame, publish, session_of};
use super::methods::SESSION_CLOSE;
use super::native::PROJECT;
use super::{Client, Host};
use crate::errors::NOT_SERVED;
use crate::native::WireChannelFrame;
use crate::owner::{AttachedSession, NativeAttachment};
use crate::server::{Open, SharedMcp, SharedMcpStart, TabMcp, TabParams};
use crate::tabs::Publication;
use crate::test_link::MemoryLink;
use crate::test_support::{FRAME_TIMEOUT, SELECTED_SPEC};

const MCP_SERVER: &str = "host";
const SNAPSHOT_FIRST: &str = "a link's first frame is the session's snapshot";
const DETACHED_STOPPED: &str = "a link letting go detaches only: the session runs on";
const DETACHED_MCP_STOPPED: &str = "a link letting go leaves the session's MCP servers running";
const STOP_KEPT_LINK: &str = "an explicit stop ends the session and every link to it";
const STOP_KEPT_MCP: &str = "an explicit stop lets go of the session's MCP servers";
const STOP_KEPT_SESSION: &str = "an explicit stop leaves no session to join";
const NOT_ONE_OWNER: &str = "a move racing a detach leaves the session to the process it moved to";
const MOVE_UNFINISHED: &str = "a move racing a detach ends";
const NO_SERVERS: &str = "the host starts the servers it is configured with";
const MCP_CHANGE_UNSENT: &str =
    "a link sends its session's MCP servers, and sends them again when they change";

/// The MCP servers the host started for a session, which the session holds while it runs.
fn host_mcp() -> (TabParams, Weak<dyn Any + Send + Sync>) {
    let (tab, held, _servers) = served_mcp();
    (tab, held)
}

/// [`host_mcp`], with the servers' handle.
fn served_mcp() -> (TabParams, Weak<dyn Any + Send + Sync>, McpHandle) {
    let server = RawServerConfig {
        enabled: false,
        timeout: DEFAULT_TIMEOUT_MS,
        transport: RawTransport::Stdio(RawStdioFields {
            command: Vec::new(),
            environment: HashMap::new(),
        }),
    };
    let config = McpConfig {
        mcp: HashMap::from([(MCP_SERVER.to_owned(), server)]),
        ..McpConfig::default()
    };
    let servers = start_with_config(config, &SpaceContext::detached()).expect(NO_SERVERS);
    let hold: Arc<dyn Any + Send + Sync> = Arc::new(());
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
                handle: Some(servers.clone()),
                hold,
            },
            start: elsewhere,
        }),
        ..TabParams::default()
    };
    (tab, held, servers)
}

/// The names of the servers in the next MCP frame `hub` reads, past whatever frames come first.
fn next_mcp_servers(hub: &mut Channel) -> Vec<String> {
    loop {
        if let WireChannelFrame::Mcp(frame) = next_frame(hub) {
            let mcp: WireMcp = serde_json::from_str(frame.get()).unwrap();
            return mcp.servers.into_iter().map(|server| server.name).collect();
        }
    }
}

/// A session a link joined, of which the client that opened it kept only what stops it.
struct Joined {
    id: SessionId,
    /// The tab's own session, for a session a tab attached.
    session: Option<AttachedSession>,
    publication: Option<Publication>,
    running: MemoryLink,
    hub: Channel,
    linked: Task<()>,
}

/// Opens a session on `tab` as `serving` says and joins a link to it, which has read the
/// session's snapshot.
fn joined(host: &Host, serving: Serving, cwd: &Path, tab: TabParams) -> Joined {
    let open = match serving {
        Serving::Spawned => Open::New {
            cwd: cwd.into(),
            space: GENERAL,
        },
        Serving::PublishedTab => {
            let session = StoredSession::new(SELECTED_SPEC, &cwd.to_string_lossy());
            let lease =
                Arc::new(SessionLease::acquire(&StateDir::resolve().unwrap(), session.id).unwrap());
            Open::Attach {
                session: Box::new(session),
                lease,
                cwd: cwd.into(),
                plan: None,
            }
        }
    };
    let opener = smol::block_on(host.host.open_native(open, tab)).unwrap();
    let id = session_of(&opener);
    let publication = matches!(serving, Serving::PublishedTab).then(|| publish(host, id));
    let (running, mut hub, linked) = joined_across_a_link(host, &opener, None);
    assert!(
        matches!(next_frame(&mut hub), WireChannelFrame::Snapshot(_)),
        "{SNAPSHOT_FIRST}"
    );
    let NativeAttachment { session, .. } = opener;
    Joined {
        id,
        session,
        publication,
        running,
        hub,
        linked,
    }
}

/// Whether `serving` ended within [`FRAME_TIMEOUT`].
fn ended(serving: Task<()>) -> bool {
    smol::block_on(future::or(
        async {
            serving.await;
            true
        },
        async {
            Timer::after(FRAME_TIMEOUT).await;
            false
        },
    ))
}

/// Stops `id` as its host's clients do: a client attached to a session the host spawned
/// closes it, and a tab closes its own `session`.
fn stop(client: &mut Client, cwd: &Path, id: SessionId, session: Option<AttachedSession>) {
    match session {
        Some(session) => smol::block_on(session.close()),
        None => {
            let sid = json!(id.to_string());
            client.load(&sid, cwd);
            let close = client.request(SESSION_CLOSE, json!({ "sessionId": sid }));
            assert!(
                client.response(close)["result"].is_object(),
                "{STOP_KEPT_SESSION}"
            );
        }
    }
}

/// A link letting go of a session it joined detaches only: the session runs on, on the MCP
/// servers it ran on, and a link may join it again.
#[test_case(Serving::Spawned; "spawned")]
#[test_case(Serving::PublishedTab; "published_tab")]
fn a_closed_remote_attachment_leaves_the_session_and_its_mcp_running(serving: Serving) {
    super::isolated(|| {
        let host = host(serving, |_| {});
        let mut client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (tab, mcp) = host_mcp();
        let joined = joined(&host, serving, &cwd, tab);

        drop((joined.hub, joined.running));
        let detached = ended(joined.linked);
        let rejoined = join(&host, joined.id).map(drop);
        let mcp_running = mcp.upgrade().is_some();
        drop(joined.publication);
        stop(&mut client, &cwd, joined.id, joined.session);
        host.shutdown();

        assert!(detached, "{DETACHED_STOPPED}");
        assert_eq!(rejoined, Ok(()), "{DETACHED_STOPPED}");
        assert!(mcp_running, "{DETACHED_MCP_STOPPED}");
    });
}

/// R-CMCP: a link sends the MCP servers of the session it joined, and sends them again when
/// they change, with nothing else to send.
#[test]
fn a_link_follows_its_sessions_mcp_servers_as_they_change() {
    super::isolated(|| {
        let host = host(Serving::Spawned, |_| {});
        let mut client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (tab, _held, servers) = served_mcp();
        let mut joined = joined(&host, Serving::Spawned, &cwd, tab);

        let shown = next_mcp_servers(&mut joined.hub);
        servers.reload(McpConfig::default());
        let cleared = next_mcp_servers(&mut joined.hub);
        drop((joined.hub, joined.running, joined.publication));
        stop(&mut client, &cwd, joined.id, joined.session);
        host.shutdown();

        assert_eq!(shown, [MCP_SERVER], "{MCP_CHANGE_UNSENT}");
        assert!(cleared.is_empty(), "{MCP_CHANGE_UNSENT}: {cleared:?}");
    });
}

/// An explicit stop ends a session a link joined: the link's channel ends, the session lets go
/// of its MCP servers, and no link joins it again.
#[test_case(Serving::Spawned; "spawned")]
#[test_case(Serving::PublishedTab; "published_tab")]
fn an_explicit_stop_ends_a_session_a_link_joined(serving: Serving) {
    super::isolated(|| {
        let host = host(serving, |_| {});
        let mut client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (tab, mcp) = host_mcp();
        let joined = joined(&host, serving, &cwd, tab);

        stop(&mut client, &cwd, joined.id, joined.session);
        let link_ended = ended(joined.linked);
        let rejoined = join(&host, joined.id).err();
        let mcp_running = mcp.upgrade().is_some();
        drop((joined.hub, joined.running, joined.publication));
        host.shutdown();

        assert!(link_ended, "{STOP_KEPT_LINK}");
        assert_eq!(rejoined.as_deref(), Some(NOT_SERVED), "{STOP_KEPT_SESSION}");
        assert!(!mcp_running, "{STOP_KEPT_MCP}");
    });
}

/// A tab moving its session to another process while a link joined to it lets go ends with
/// the session in one place: the host no longer runs it, and its lease is free for the process
/// it moved to.
#[test]
fn a_move_racing_a_detach_ends_in_one_owner() {
    super::isolated(|| {
        let host = host(Serving::PublishedTab, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let Joined {
            id,
            session,
            publication,
            running,
            hub,
            linked,
        } = joined(&host, Serving::PublishedTab, &cwd, TabParams::default());
        let barrier = Arc::new(Barrier::new(2));

        let detaching = thread::spawn({
            let barrier = Arc::clone(&barrier);
            move || {
                barrier.wait();
                drop((hub, running));
                ended(linked)
            }
        });
        let moving = thread::spawn({
            let barrier = Arc::clone(&barrier);
            move || {
                barrier.wait();
                smol::block_on(session.unwrap().release());
            }
        });
        let detached = detaching.join().unwrap();
        moving.join().unwrap();
        let owned = SessionLease::acquire(&StateDir::resolve().unwrap(), id).is_ok();
        let rejoined = join(&host, id).err();
        drop(publication);
        host.shutdown();

        assert!(detached, "{MOVE_UNFINISHED}");
        assert!(owned, "{NOT_ONE_OWNER}");
        assert_eq!(rejoined.as_deref(), Some(NOT_SERVED), "{NOT_ONE_OWNER}");
    });
}
