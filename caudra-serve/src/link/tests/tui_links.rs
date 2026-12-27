//! The links the TUIs of a state open to its `caudra node`, and what the
//! node keeps of each.

use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;
use std::sync::mpsc::Receiver;

use caudra_config::LinkService;
use caudra_link::control::{
    Counter, Hello, Holder, InventorySession, Message, Policy, ProcessKind,
};
use caudra_link::identity::{Locator, random_id};
use caudra_link::transport::{Transport, UnixTransport};
use caudra_link::{
    ChannelKind, CloseCode, HubPin, HubTrust, Link, LinkError, LinkOptions, Management,
    NodeIdentity, OpenHeader, Session, TrustState,
};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::OpenSession;
use tempfile::TempDir;
use test_case::test_case;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::runtime::{Builder, Runtime};
use tokio::task::JoinHandle;
use tokio::time;

use super::headless::{StopOnDrop, parts, state_dir, waited};
use super::{Agent, HEAD_END, SWITCHED, WAIT, eventually};
use crate::link::api::LINK_PROTOCOL;
use crate::link::api::local::own_uid;
use crate::link::dial::{LinkStore, socket};
use crate::link::headless::{HeadlessNode, LinkedProcess, NodeError};
use crate::link::tui_links::{LinkedTuiView, TuiLinks};
use crate::link::{LINK_PATH, LiveNodePolicy, hello, now_ms};
use crate::node_instance::{NodeClaim, read_node_record};
use crate::test_server::private_dir;

const NODE_ROOT: &str = "node-root";
const FIRST_ROOT: &str = "first-root";
const SECOND_ROOT: &str = "second-root";
const REQUEST: &str = "request";
const CONTROLLER: &str = "controller";
const PIN_LABEL: &str = "node";
const PIN_URL: &str = "http://127.0.0.1:1";
const NEVER_LINKED: &str = "the node never saw the TUI link";
const NEVER_ANNOUNCED: &str = "the node never heard the sessions a TUI announced";
const NEVER_HANDED_ON: &str = "the session never passed to the TUI that announced it next";
const NEVER_LEFT: &str = "the node kept a TUI that left";
const NEVER_SUPERSEDED: &str = "the second link of a TUI never replaced its first";
const NEVER_RELINKED: &str = "the TUI never linked to the node again";
const NEVER_ENDED: &str = "the link never ended";
const NEVER_STOPPED: &str = "the node did not stop in time";
const OPENED: &str = "the node opened a channel it should refuse";
const NEVER_CLAIMED_ANEW: &str =
    "the session announced again kept the claim it was first held under";
const TENURE: Counter = Counter(1);

/// A `caudra node` whose only hub is the server of its state, which never
/// runs here, so it links nowhere and serves only the TUIs of its state.
struct Node {
    policy: LiveNodePolicy,
    links: Arc<TuiLinks>,
    stop: StopOnDrop,
    ended: Receiver<Result<(), NodeError>>,
}

impl Node {
    fn start(storage: &StateDir, root: &Path) -> Self {
        let parts = parts(storage, root, LinkService::ALL.into(), true);
        let policy = parts.policy.clone();
        let store = LinkStore::open(storage.persistent_path()).unwrap();
        let node =
            HeadlessNode::start(store, parts, NodeClaim::take(storage).unwrap(), None).unwrap();
        let links = node.tui_links();
        let (stop, ended) = waited(node);
        Self {
            policy,
            links,
            stop,
            ended,
        }
    }

    /// Whether hubs of the node reach `root`.
    fn reaches(&self, root: &Path) -> bool {
        self.policy
            .snapshot()
            .roots()
            .iter()
            .any(|reached| reached == root)
    }

    /// The TUI linked to the node that announced `session`.
    fn serving(&self, session: SessionId) -> Option<LinkedTuiView> {
        self.links
            .tuis()
            .into_iter()
            .find(|tui| tui.sessions.contains(&session))
    }

    fn linked(&self, instance: &Locator) -> Option<LinkedTuiView> {
        self.links
            .tuis()
            .into_iter()
            .find(|tui| tui.instance == *instance)
    }

    fn holder(&self, session: SessionId) -> Option<Locator> {
        self.links.holder(session).map(|holder| holder.instance)
    }

    fn stop(self) -> Result<(), NodeError> {
        drop(self.stop);
        self.ended.recv_timeout(WAIT).expect(NEVER_STOPPED)
    }
}

/// `name` made under `state`, resolved.
fn folder(state: &TempDir, name: &str) -> PathBuf {
    let folder = state.path().join(name);
    fs::create_dir_all(&folder).unwrap();
    folder.canonicalize().unwrap()
}

/// A TUI of `storage` serving `root`, whose host holds `session`.
fn tui(storage: &StateDir, root: &Path, session: SessionId) -> LinkedProcess {
    let mut parts = parts(storage, root, LinkService::ALL.into(), false);
    parts.acp = Arc::new(Agent {
        open: vec![OpenSession {
            id: session,
            cwd: Some(root.to_path_buf()),
        }],
        ..Agent::default()
    });
    LinkedProcess::tui(LinkStore::open(storage.persistent_path()).unwrap(), parts).unwrap()
}

fn runtime() -> Runtime {
    Builder::new_multi_thread().enable_all().build().unwrap()
}

fn node_socket(storage: &StateDir) -> PathBuf {
    read_node_record(storage).unwrap().unwrap().socket
}

/// What a process of `kind` and `instance` says linking with `identity`,
/// serving `root`.
fn hello_of(identity: &NodeIdentity, instance: &Locator, kind: ProcessKind, root: &Path) -> Hello {
    Hello {
        policy: Policy {
            roots: vec![root.display().to_string()],
            ..Policy::default()
        },
        ..hello(identity.public(), instance.clone(), kind)
    }
}

/// A link to the node at `socket` with `identity`, saying `hello`, and its
/// driver.
async fn link_as(
    socket: &Path,
    identity: &NodeIdentity,
    hello: Hello,
) -> (Link, JoinHandle<Result<(), LinkError>>) {
    let frames = socket::dial(socket).await.unwrap();
    let session = Session::local(frames, identity, true).await.unwrap();
    let (link, driver) = Link::start(
        session,
        LinkOptions {
            addresses: Vec::new(),
            hello,
            link_epoch: Counter(1),
            authorize: Arc::new(|_| Err(LinkError::Closed(CloseCode::PolicyDenied))),
        },
    )
    .unwrap();
    (link, tokio::spawn(driver))
}

/// Tells the node over `link` that TUI `instance` holds `sessions` now,
/// each under a tenure numbered as `revision`.
fn announce(link: &Link, instance: &Locator, revision: u64, sessions: &[SessionId]) {
    announce_under(link, instance, revision, Counter(revision), sessions);
}

/// [`announce`] with each session under `tenure`.
fn announce_under(
    link: &Link,
    instance: &Locator,
    revision: u64,
    tenure: Counter,
    sessions: &[SessionId],
) {
    let sessions = sessions
        .iter()
        .map(|session| InventorySession {
            session: session.to_string(),
            title: String::new(),
            prompt: None,
            project: String::new(),
            holder: Holder {
                instance: instance.clone(),
                kind: ProcessKind::Tui,
            },
            private: false,
            epoch: tenure,
            space: None,
        })
        .collect();
    link.control()
        .send(Message::Inventory {
            revision: Counter(revision),
            part: Counter(0),
            last: true,
            sessions,
        })
        .unwrap();
}

/// Waits for the link `driven` drives to end. The peer learns no close code
/// over a socket, so how it ended tells nothing.
fn wait_ended(runtime: &Runtime, driven: JoinHandle<Result<(), LinkError>>) {
    runtime
        .block_on(async { time::timeout(WAIT, driven).await })
        .expect(NEVER_ENDED)
        .unwrap()
        .ok();
}

#[test]
fn a_node_tracks_each_tui_its_sessions_and_folders_until_it_leaves() {
    let state = private_dir();
    let storage = state_dir(&state);
    let [node_root, first_root, second_root] =
        [NODE_ROOT, FIRST_ROOT, SECOND_ROOT].map(|name| folder(&state, name));
    let node = Node::start(&storage, &node_root);
    let (first_session, second_session) = (SessionId::generate(), SessionId::generate());

    let first = tui(&storage, &first_root, first_session);
    let second = tui(&storage, &second_root, second_session);
    let announced = |session| {
        node.serving(session)
            .is_some_and(|tui| tui.sessions == [session])
    };
    eventually(NEVER_ANNOUNCED, || {
        announced(first_session) && announced(second_session)
    });
    let (first_view, second_view) = (
        node.serving(first_session).unwrap(),
        node.serving(second_session).unwrap(),
    );
    let reached = (node.reaches(&first_root), node.reaches(&second_root));
    let holders = (node.holder(first_session), node.holder(second_session));
    first.disconnect().unwrap();
    eventually(NEVER_LEFT, || {
        node.serving(first_session).is_none() && !node.reaches(&first_root)
    });
    let left = (
        node.holder(first_session),
        node.holder(second_session),
        node.reaches(&second_root),
    );
    second.disconnect().unwrap();
    node.stop().unwrap();

    assert_eq!(
        (first_view.pid, second_view.pid),
        (process::id(), process::id())
    );
    assert_ne!(first_view.instance, second_view.instance);
    assert_eq!(reached, (true, true));
    assert_eq!(
        holders,
        (
            Some(first_view.instance.clone()),
            Some(second_view.instance.clone())
        )
    );
    assert_eq!(left, (None, Some(second_view.instance), true));
}

#[test]
fn a_tui_shows_no_link_to_the_node_whether_or_not_one_runs() {
    let state = private_dir();
    let storage = state_dir(&state);
    let [node_root, tui_root] = [NODE_ROOT, FIRST_ROOT].map(|name| folder(&state, name));
    let session = SessionId::generate();
    let tui = tui(&storage, &tui_root, session);

    let alone = tui.control().status().hubs;
    let node = Node::start(&storage, &node_root);
    eventually(NEVER_LINKED, || node.serving(session).is_some());
    let linked = tui.control().status().hubs;
    tui.disconnect().unwrap();
    node.stop().unwrap();

    assert!(alone.is_empty(), "{alone:?}");
    assert!(linked.is_empty(), "{linked:?}");
}

#[test]
fn a_tui_links_again_to_a_node_that_restarts() {
    let state = private_dir();
    let storage = state_dir(&state);
    let [node_root, tui_root] = [NODE_ROOT, FIRST_ROOT].map(|name| folder(&state, name));
    let session = SessionId::generate();
    let tui = tui(&storage, &tui_root, session);
    let linked = |node: &Node| node.serving(session).is_some() && node.reaches(&tui_root);

    let first = Node::start(&storage, &node_root);
    eventually(NEVER_LINKED, || linked(&first));
    first.stop().unwrap();
    let second = Node::start(&storage, &node_root);
    eventually(NEVER_RELINKED, || linked(&second));
    tui.disconnect().unwrap();
    eventually(NEVER_LEFT, || !second.reaches(&tui_root));
    second.stop().unwrap();
}

#[test]
fn turning_linking_off_in_a_tui_ends_its_link_to_the_node() {
    let state = private_dir();
    let storage = state_dir(&state);
    let [node_root, tui_root] = [NODE_ROOT, FIRST_ROOT].map(|name| folder(&state, name));
    let node = Node::start(&storage, &node_root);
    let session = SessionId::generate();
    let tui = tui(&storage, &tui_root, session);
    let linked = || node.serving(session).is_some() && node.reaches(&tui_root);

    eventually(NEVER_LINKED, linked);
    tui.set_enabled(false).unwrap();
    eventually(NEVER_LEFT, || {
        node.serving(session).is_none() && !node.reaches(&tui_root)
    });
    tui.set_enabled(true).unwrap();
    eventually(NEVER_RELINKED, linked);
    tui.disconnect().unwrap();
    node.stop().unwrap();
}

#[test]
fn the_first_tui_to_announce_a_session_holds_it_until_it_lets_go() {
    let state = private_dir();
    let storage = state_dir(&state);
    let [node_root, first_root, second_root] =
        [NODE_ROOT, FIRST_ROOT, SECOND_ROOT].map(|name| folder(&state, name));
    let node = Node::start(&storage, &node_root);
    let store = LinkStore::open(storage.persistent_path()).unwrap();
    let socket = node_socket(&storage);
    let runtime = runtime();
    let (first_instance, second_instance) = (random_id().unwrap(), random_id().unwrap());
    let session = SessionId::generate();
    let link = |instance: &Locator, root: &Path| {
        runtime.block_on(link_as(
            &socket,
            store.identity(),
            hello_of(store.identity(), instance, ProcessKind::Tui, root),
        ))
    };
    let announced_by = |instance: &Locator| {
        node.linked(instance)
            .is_some_and(|tui| tui.sessions == [session])
    };

    let (first, _first_driven) = link(&first_instance, &first_root);
    let (second, _second_driven) = link(&second_instance, &second_root);
    announce(&first, &first_instance, 1, &[session]);
    eventually(NEVER_ANNOUNCED, || announced_by(&first_instance));
    announce(&second, &second_instance, 1, &[session]);
    eventually(NEVER_ANNOUNCED, || announced_by(&second_instance));
    let while_both = node.holder(session);
    announce(&first, &first_instance, 2, &[]);
    eventually(NEVER_HANDED_ON, || {
        node.holder(session) == Some(second_instance.clone())
    });
    announce(&first, &first_instance, 3, &[session]);
    eventually(NEVER_ANNOUNCED, || announced_by(&first_instance));
    let announced_again = node.holder(session);
    second.close(CloseCode::Normal);
    eventually(NEVER_HANDED_ON, || {
        node.holder(session) == Some(first_instance.clone())
    });
    let tuis = node.links.tuis().len();
    drop(first);
    node.stop().unwrap();

    assert_eq!(while_both, Some(first_instance));
    assert_eq!(announced_again, Some(second_instance));
    assert_eq!(tuis, 1);
}

/// A TUI that lets a session go and announces it again over the same link,
/// under the same tenure, holds it under a new claim, which no channel
/// relayed under its first claim reaches.
#[test]
fn a_tui_that_announces_a_session_again_holds_it_under_a_new_claim() {
    let state = private_dir();
    let storage = state_dir(&state);
    let [node_root, tui_root] = [NODE_ROOT, FIRST_ROOT].map(|name| folder(&state, name));
    let node = Node::start(&storage, &node_root);
    let store = LinkStore::open(storage.persistent_path()).unwrap();
    let runtime = runtime();
    let instance = random_id().unwrap();
    let session = SessionId::generate();
    let (link, _driven) = runtime.block_on(link_as(
        &node_socket(&storage),
        store.identity(),
        hello_of(store.identity(), &instance, ProcessKind::Tui, &tui_root),
    ));
    let claim = || node.links.holder(session).map(|holder| holder.claim);

    announce_under(&link, &instance, 1, TENURE, &[session]);
    eventually(NEVER_ANNOUNCED, || claim().is_some());
    let first = claim();
    announce_under(&link, &instance, 2, TENURE, &[]);
    announce_under(&link, &instance, 3, TENURE, &[session]);
    eventually(NEVER_CLAIMED_ANEW, || {
        claim().is_some_and(|claim| Some(claim) != first)
    });
    drop(link);
    node.stop().unwrap();
}

#[test]
fn a_tui_that_links_again_supersedes_its_first_link() {
    let state = private_dir();
    let storage = state_dir(&state);
    let [node_root, first_root, second_root] =
        [NODE_ROOT, FIRST_ROOT, SECOND_ROOT].map(|name| folder(&state, name));
    let node = Node::start(&storage, &node_root);
    let store = LinkStore::open(storage.persistent_path()).unwrap();
    let socket = node_socket(&storage);
    let runtime = runtime();
    let instance = random_id().unwrap();
    let session = SessionId::generate();
    let link = |root: &Path| {
        runtime.block_on(link_as(
            &socket,
            store.identity(),
            hello_of(store.identity(), &instance, ProcessKind::Tui, root),
        ))
    };

    let (_first, first_driven) = link(&first_root);
    eventually(NEVER_LINKED, || node.reaches(&first_root));
    let first_generation = node.linked(&instance).unwrap().generation;
    let (second, _second_driven) = link(&second_root);
    announce(&second, &instance, 1, &[session]);
    eventually(NEVER_SUPERSEDED, || {
        node.links
            .holder(session)
            .is_some_and(|holder| holder.generation != first_generation)
    });
    wait_ended(&runtime, first_driven);
    node.links.note_policy(
        &instance,
        first_generation,
        hello_of(store.identity(), &instance, ProcessKind::Tui, &first_root).policy,
    );
    node.links
        .detach(&instance, first_generation, &CloseCode::LinkLost);
    let tuis = node.links.tuis();
    let reached = (node.reaches(&first_root), node.reaches(&second_root));
    let holder = node.holder(session);
    second.close(CloseCode::Normal);
    node.stop().unwrap();

    assert_eq!(tuis.len(), 1);
    assert_eq!(tuis[0].instance, instance);
    assert_ne!(tuis[0].generation, first_generation);
    assert_eq!(reached, (false, true));
    assert_eq!(holder, Some(instance));
}

#[test]
fn the_node_refuses_every_channel_a_tui_opens_and_keeps_its_link() {
    let state = private_dir();
    let storage = state_dir(&state);
    let [node_root, tui_root] = [NODE_ROOT, FIRST_ROOT].map(|name| folder(&state, name));
    let node = Node::start(&storage, &node_root);
    let store = LinkStore::open(storage.persistent_path()).unwrap();
    let runtime = runtime();
    let instance = random_id().unwrap();
    let (link, _driven) = runtime.block_on(link_as(
        &node_socket(&storage),
        store.identity(),
        hello_of(store.identity(), &instance, ProcessKind::Tui, &tui_root),
    ));
    eventually(NEVER_LINKED, || node.linked(&instance).is_some());

    let refused = [ChannelKind::Mail, ChannelKind::Acp].map(|kind| {
        match runtime.block_on(link.open(OpenHeader::new(kind, REQUEST.into(), CONTROLLER.into())))
        {
            Ok(_) => panic!("{OPENED}"),
            Err(error) => error.close_code(),
        }
    });
    let still_linked = node.linked(&instance).is_some();
    link.close(CloseCode::Normal);
    node.stop().unwrap();

    assert!(
        refused.iter().all(|code| *code == CloseCode::PolicyDenied),
        "{refused:?}"
    );
    assert!(still_linked);
}

#[test_case(ProcessKind::Headless ; "a_node")]
#[test_case(ProcessKind::Server ; "a_server")]
fn the_node_refuses_a_link_from_a_process_other_than_a_tui(kind: ProcessKind) {
    let state = private_dir();
    let storage = state_dir(&state);
    let [node_root, other_root] = [NODE_ROOT, FIRST_ROOT].map(|name| folder(&state, name));
    let node = Node::start(&storage, &node_root);
    let store = LinkStore::open(storage.persistent_path()).unwrap();
    let runtime = runtime();
    let instance = random_id().unwrap();

    let (_link, driven) = runtime.block_on(link_as(
        &node_socket(&storage),
        store.identity(),
        hello_of(store.identity(), &instance, kind, &other_root),
    ));
    wait_ended(&runtime, driven);
    let tuis = node.links.tuis();
    let reached = node.reaches(&other_root);
    node.stop().unwrap();

    assert!(tuis.is_empty(), "{tuis:?}");
    assert!(!reached);
}

#[test_case(false ; "the_states_mode_with_another_key")]
#[test_case(true ; "a_paired_nodes_mode")]
fn the_node_refuses_a_link_of_any_key_but_its_states(paired: bool) {
    let state = private_dir();
    let storage = state_dir(&state);
    let node = Node::start(&storage, &folder(&state, NODE_ROOT));
    let socket = node_socket(&storage);
    let node_key = LinkStore::open(storage.persistent_path())
        .unwrap()
        .identity()
        .public()
        .clone();
    let pins = private_dir();
    let pin = HubPin {
        id: node_key.node_id().to_string(),
        url: PIN_URL.to_owned(),
        url_kind: Default::default(),
        addresses: Vec::new(),
        label: PIN_LABEL.to_owned(),
        identity: node_key,
        state: TrustState::Active,
        created_at: 0,
        expires_at: None,
        revoked_at: None,
        removed_at: None,
        management: Management::Operational,
    };
    HubTrust::open(pins.path()).unwrap().pair(&pin).unwrap();
    let other = LinkStore::open(pins.path()).unwrap();
    let runtime = runtime();

    let linked = runtime.block_on(async {
        if paired {
            let frames = UnixTransport {
                verify_uid: own_uid,
            }
            .accept(switched(&socket).await)
            .await?;
            Session::reconnect(frames, other.identity(), &other, &pin.id, now_ms()).await
        } else {
            Session::local(socket::dial(&socket).await?, other.identity(), true).await
        }
    });
    let tuis = node.links.tuis();
    node.stop().unwrap();

    assert!(linked.is_err());
    assert!(tuis.is_empty(), "{tuis:?}");
}

/// The node's socket at `socket`, switched to link records.
async fn switched(socket: &Path) -> UnixStream {
    let mut stream = UnixStream::connect(socket).await.unwrap();
    let request = format!(
        "GET {LINK_PATH} HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: {LINK_PROTOCOL}\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(HEAD_END) {
        head.push(stream.read_u8().await.unwrap());
    }
    assert!(
        head.starts_with(SWITCHED),
        "{}",
        String::from_utf8_lossy(&head)
    );
    stream
}
