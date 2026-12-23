//! A `caudra node` shows each paired hub the sessions of the TUIs of its
//! state as its own: the hub sees one process for the machine, which holds
//! each TUI's sessions, and never the TUIs themselves while the node runs.
//! A channel the hub opens to one of those sessions reaches the TUI that
//! holds it through the node, until the TUI no longer does.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use caudra_agent::native::NATIVE_PROTOCOL_VERSION;
use caudra_agent::peers::{PeerHost, PeerSession, RequestIdentity, STATUS_QUEUED};
use caudra_config::LinkService;
use caudra_link::control::{
    Control, Counter, Holder, Inventory, InventorySession, Message, ProcessKind,
};
use caudra_link::identity::{Locator, random_id};
use caudra_link::testing::verified_local;
use caudra_link::transport::memory_pair;
use caudra_link::{
    Acceptor, Acting, Channel, ChannelKind, CloseCode, Link, LinkError, LinkOptions, NodeIdentity,
    OpenHeader, Session,
};
use caudra_providers::provider_accounts::hub::{HubLeases as _, Lease};
use caudra_storage::StateDir;
use caudra_storage::auth::OAuthTokens;
use caudra_storage::id::{NodeId, SessionId};
use caudra_storage::sessions::{
    OpenSession, Session as StoredSession, SessionDatabase, SessionName,
};
use futures_lite::future::block_on;
use futures_lite::io::{AsyncReadExt, AsyncWriteExt};
use futures_util::FutureExt;
use futures_util::future::{self, BoxFuture};
use http::StatusCode;
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use tokio::sync::{Notify, oneshot, watch};
use tokio::time;
use tokio_util::sync::CancellationToken;

use super::headless::{StopOnDrop, parts, run, state_dir};
use super::hub_provider_accounts::{
    ACCESS, SUBSCRIPTION_PROVIDER, etag, put, read, vault, work, work_name,
};
use super::mail::{
    Machine, REQUEST as MAIL_REQUEST, TEXT, follow, listed, messaging, register, routing_mail,
};
use super::native::{Echo, NativeLink, Shown};
use super::relay::ended as ended_with;
use super::{
    Agent, HUB_LABEL, INITIALIZE, INSTANCE_FIELD, INSTANCES_FIELD, KIND_FIELD, MODEL, NODE_FIELD,
    NoSessions, PROMPT, PROTOCOL_VERSION, Rig, Showing, Socket, StatusStream, WAIT, dialer_holding,
    eventually,
};
use crate::acp_socket::NativeJoin;
use crate::link::channels::{
    Relayed, Served, Told, TuiRoute, TuiSession, TuiSessions, admit_from_node, serve_link,
};
use crate::link::controls::LinkPhase;
use crate::link::dial::{Hub, LinkStore};
use crate::link::headless::{LinkedProcess, NodeError, NodeParts, pair_hub};
use crate::link::hub_leases::HubLeases;
use crate::link::lending_relay::LendingRelay;
use crate::link::limits::closed_policy;
use crate::link::moves::{Moves, Runner};
use crate::link::tui_links::StateKeyOnly;
use crate::link::{LiveNodePolicy, WORKING, hello};
use crate::node::{AcpClient, Node};
use crate::sessions::tests::Message as StoredMessage;
use crate::test_server::{private_dir, projects_of};

const NODE_ROOT: &str = "node-root";
const TUI_ROOT: &str = "tui-root";
const SESSION_FIELD: &str = "session";
const HELD_BY_FIELD: &str = "held_by";
const HOLDER_FIELD: &str = "holder";
const OFFLINE_FIELD: &str = "offline";
const PROCESS_KIND_FIELD: &str = "process_kind";
const TUI_KIND: &str = "tui";
const HEADLESS_KIND: &str = "headless";
const NEVER_ANNOUNCED: &str = "the node never announced what the test waited for";
const NEVER_ONE_INSTANCE: &str = "the hub never listed the machine as the node alone";
const NEVER_LOST_THE_NODE: &str = "the TUI never saw its node stop";
const NEVER_LEFT_TO_THE_NODE: &str = "the TUI kept its own link to the hub beside the node's";
const NEVER_DELIVERED: &str = "the mail never reached its recipient";
const NEVER_MANAGED: &str = "the hub never heard that it manages the node";
const NEVER_LEASED: &str = "the TUI never held the hub's lease through the node";
const NEVER_WITHDRAWN: &str = "the TUI kept what the hub lent through the node";
const MANAGED_FIELD: &str = "managed";
const NEVER_ANSWERED: &str = "the relayed channel never answered";
const NEVER_ENDED: &str = "the node kept a channel to a session its TUI no longer holds";
const REQUEST: &str = "request";
const CONTROLLER: &str = "controller";
const NEVER_JOINED: &str = "the TUI never began to join the session";
const ECHOED: &[u8] = b"frames both ways";
const TUI_GENERATION: u64 = 1;
const FIRST_TENURE: Counter = Counter(1);
const SECOND_TENURE: Counter = Counter(2);
const IN_FLIGHT_TEXT: &str = "sent while the hub restarted";
const IN_FLIGHT_REQUEST: &str = "in-flight";
const AFTER_TEXT: &str = "sent once the hub was back";
const AFTER_REQUEST: &str = "after";
const NEVER_SETTLED: &str = "the send never went through once the node linked to the restarted hub";

/// What the TUIs behind a node run, as the test sets it, each reached over
/// one link once the test sets it.
struct Behind {
    sessions: Mutex<Vec<TuiSession>>,
    link: Mutex<Option<Link>>,
    changes: watch::Sender<()>,
    lists: watch::Sender<()>,
}

impl Behind {
    fn new(sessions: Vec<TuiSession>) -> Arc<Self> {
        Arc::new(Self {
            sessions: Mutex::new(sessions),
            link: Mutex::default(),
            changes: watch::Sender::new(()),
            lists: watch::Sender::new(()),
        })
    }

    fn set(&self, sessions: Vec<TuiSession>) {
        *self.sessions.lock().unwrap_or_else(PoisonError::into_inner) = sessions;
        self.changes.send_replace(());
    }

    fn reach_over(&self, link: Link) {
        *self.link.lock().unwrap_or_else(PoisonError::into_inner) = Some(link);
    }
}

impl TuiSessions for Behind {
    fn sessions(&self) -> Vec<TuiSession> {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Numbers each claim by the runner's tenure.
    fn route(&self, session: SessionId) -> Option<TuiRoute> {
        let link = self
            .link
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        self.sessions()
            .iter()
            .find(|shown| shown.id == session)
            .map(|shown| TuiRoute {
                link,
                claim: shown.runner.tenure.0,
            })
    }

    fn changes(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    fn lists(&self) -> watch::Receiver<()> {
        self.lists.subscribe()
    }
}

/// `session` as TUI `instance` runs it, telling `told`.
fn run_by(session: SessionId, instance: &Locator, told: Option<Told>) -> TuiSession {
    TuiSession {
        told,
        ..run_under(session, instance, FIRST_TENURE)
    }
}

/// `session` as TUI `instance` runs it under `tenure`, telling nothing.
fn run_under(session: SessionId, instance: &Locator, tenure: Counter) -> TuiSession {
    TuiSession {
        id: session,
        name: SessionName::Untitled,
        project: String::new(),
        runner: Runner {
            instance: instance.clone(),
            tenure,
        },
        told: None,
    }
}

fn working() -> Told {
    Told {
        state: WORKING.to_owned(),
        needs_attention: false,
        activity: None,
    }
}

/// The next whole inventory `control` hears that `wanted` accepts.
async fn inventory_where(
    control: &mut Control,
    wanted: impl Fn(&[InventorySession]) -> bool,
) -> Vec<InventorySession> {
    let mut inventory = Inventory::default();
    time::timeout(WAIT, async {
        loop {
            let message = control.recv().await.unwrap();
            if let Message::Inventory { .. } = message
                && let Some((_, sessions)) = inventory.push(&message).unwrap()
                && wanted(&sessions)
            {
                return sessions;
            }
        }
    })
    .await
    .expect(NEVER_ANNOUNCED)
}

/// The state the next status `control` hears of `session` tells.
async fn status_of(control: &mut Control, session: SessionId) -> String {
    time::timeout(WAIT, async {
        loop {
            if let Message::Status {
                session: told,
                state,
                ..
            } = control.recv().await.unwrap()
                && told == session.to_string()
            {
                return state;
            }
        }
    })
    .await
    .expect(NEVER_ANNOUNCED)
}

/// `tuis` as a node of `state` relays them.
fn node_relaying(tuis: Arc<dyn TuiSessions>, state: &TempDir) -> Relayed {
    let store = LinkStore::open(state.path()).unwrap();
    Relayed {
        tuis,
        tenures: Arc::default(),
        lending: Arc::new(LendingRelay::new(Arc::clone(store.hub_leases()))),
    }
}

fn entry(sessions: &[InventorySession], session: SessionId) -> Option<&InventorySession> {
    sessions
        .iter()
        .find(|entry| entry.session == session.to_string())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_shows_its_tuis_sessions_as_its_own_with_a_new_tenure_as_each_changes_hands() {
    let (own, relayed) = (SessionId::generate(), SessionId::generate());
    let (first, second) = (random_id().unwrap(), random_id().unwrap());
    let showing = Arc::new(Showing::default());
    showing.add(own);
    let behind = Behind::new(vec![run_by(relayed, &first, Some(working()))]);
    let state = private_dir();
    let link = NativeLink::relaying(
        Arc::clone(&showing) as _,
        node_relaying(Arc::clone(&behind) as _, &state),
    )
    .await;
    let mut control = link.hub.control();
    let epoch = |sessions: &[InventorySession]| entry(sessions, relayed).map(|entry| entry.epoch);

    let shown = inventory_where(&mut control, |sessions| sessions.len() == 2).await;
    let state = status_of(&mut control, relayed).await;
    behind.set(vec![run_by(relayed, &second, None)]);
    let moved = inventory_where(&mut control, |sessions| epoch(sessions) != epoch(&shown)).await;
    behind.set(Vec::new());
    showing.add(relayed);
    let taken = inventory_where(&mut control, |sessions| {
        entry(sessions, relayed).is_some_and(|entry| entry.holder.kind == ProcessKind::Headless)
    })
    .await;

    let holder = |kind| Holder {
        instance: link.instance.clone(),
        kind,
    };
    assert_eq!(
        entry(&shown, own).unwrap().holder,
        holder(ProcessKind::Headless)
    );
    assert_eq!(
        entry(&shown, relayed).unwrap().holder,
        holder(ProcessKind::Tui)
    );
    assert_eq!(state, WORKING);
    assert_eq!(
        entry(&moved, relayed).unwrap().holder,
        holder(ProcessKind::Tui)
    );
    assert!(epoch(&moved) > epoch(&shown), "{moved:?} {shown:?}");
    assert!(epoch(&taken) > epoch(&moved), "{taken:?} {moved:?}");
}

#[test_case(Hub::Paired { id: HUB_LABEL.to_owned(), label: HUB_LABEL.to_owned() }, true ; "a_paired_hub")]
#[test_case(Hub::Local(PathBuf::new()), false ; "the_server_of_its_state")]
#[test_case(Hub::Node(StateDir::from_path(PathBuf::new())), false ; "the_node_of_its_state")]
fn a_node_shows_its_tuis_sessions_to_paired_hubs_alone(hub: Hub, shown: bool) {
    let state = private_dir();
    let dialer = dialer_holding(
        LinkStore::open(state.path()).unwrap(),
        state.path(),
        CancellationToken::new(),
        Arc::new(NoSessions),
        None,
        Some(node_relaying(Behind::new(Vec::new()), &state)),
    );

    assert_eq!(dialer.served_to(&hub).relayed.is_some(), shown);
}

/// `name` made under `state`, resolved.
fn folder(state: &TempDir, name: &str) -> PathBuf {
    let folder = state.path().join(name);
    fs::create_dir_all(&folder).unwrap();
    folder.canonicalize().unwrap()
}

/// A state directory whose key `rig`'s hub paired, and the node id it
/// lists it under.
fn paired(rig: &Rig) -> (TempDir, StateDir, String) {
    let state = private_dir();
    let storage = state_dir(&state);
    let store = LinkStore::open(storage.persistent_path()).unwrap();
    pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
    let id = store.identity().public().node_id().to_string();
    (state, storage, id)
}

/// A host that holds `session` in `root` and names it as it answers
/// `initialize`.
fn holding(root: &Path, session: SessionId) -> Arc<Agent> {
    Arc::new(Agent {
        open: vec![OpenSession {
            id: session,
            cwd: Some(root.to_path_buf()),
        }],
        marker: Some(session),
        ..Agent::default()
    })
}

/// A TUI of `storage` serving `root` with `host`.
fn tui(storage: &StateDir, root: &Path, host: Arc<Agent>) -> LinkedProcess {
    messaging_tui(storage, root, host, None).0
}

/// [`tui`] whose sessions message through `peer_host`, and what it leases
/// from hubs.
fn messaging_tui(
    storage: &StateDir,
    root: &Path,
    host: Arc<Agent>,
    peer_host: Option<PeerHost>,
) -> (LinkedProcess, Arc<HubLeases>) {
    let store = LinkStore::open(storage.persistent_path()).unwrap();
    let leases = Arc::clone(store.hub_leases());
    let tui = LinkedProcess::tui(
        store,
        NodeParts {
            acp: host,
            peer_host,
            ..parts(storage, root, LinkService::ALL.into(), false)
        },
    )
    .unwrap();
    (tui, leases)
}

/// The instances the hub of `rig` lists for node `id`.
fn instances(rig: &Rig, id: &str) -> Vec<Value> {
    rig.node(id)
        .and_then(|node| node[INSTANCES_FIELD].as_array().cloned())
        .unwrap_or_default()
}

/// The instance the hub lists for node `id`, once it lists its node and
/// nothing else.
fn only_node(rig: &Rig, id: &str) -> String {
    eventually(NEVER_ONE_INSTANCE, || {
        let listed = instances(rig, id);
        listed.len() == 1 && listed[0][PROCESS_KIND_FIELD] == HEADLESS_KIND
    });
    instances(rig, id)[0][INSTANCE_FIELD]
        .as_str()
        .unwrap()
        .to_owned()
}

fn of(session: SessionId) -> impl Fn(&Value) -> bool {
    move |status| status[SESSION_FIELD] == session.to_string()
}

#[test]
fn a_paired_hub_sees_a_node_and_its_tui_as_one_process_until_the_tui_leaves() {
    let rig = Rig::start();
    let (state, storage, id) = paired(&rig);
    let [node_root, tui_root] = [NODE_ROOT, TUI_ROOT].map(|name| folder(&state, name));
    let session = SessionId::generate();
    let (_stop, _, _ended) = run(
        LinkStore::open(storage.persistent_path()).unwrap(),
        parts(&storage, &node_root, LinkService::ALL.into(), false),
    );
    rig.until_online(&id, true);
    let node_instance = only_node(&rig, &id);

    let mut stream = StatusStream::open(&rig);
    let tui = tui(&storage, &tui_root, holding(&tui_root, session));
    let held = stream.until(&rig, |_, status| {
        of(session)(status)
            && status[HELD_BY_FIELD][KIND_FIELD] == TUI_KIND
            && status[HELD_BY_FIELD][INSTANCE_FIELD] == node_instance
    });
    let listed = only_node(&rig, &id);
    eventually(NEVER_LEFT_TO_THE_NODE, || {
        tui.control()
            .status()
            .hubs
            .iter()
            .all(|hub| hub.phase != LinkPhase::Connected)
    });
    tui.disconnect().unwrap();
    let left = stream.until(&rig, |_, status| {
        of(session)(status) && status[HOLDER_FIELD].is_null()
    });

    assert_eq!(listed, node_instance);
    assert_eq!(held[HELD_BY_FIELD][NODE_FIELD], id);
    assert!(left.get(HELD_BY_FIELD).is_none(), "{left}");
}

#[test]
fn a_tui_reaches_its_paired_hub_only_through_the_node() {
    let rig = Rig::start();
    let (state, storage, id) = paired(&rig);
    let [node_root, tui_root] = [NODE_ROOT, TUI_ROOT].map(|name| folder(&state, name));
    let session = SessionId::generate();
    let tui = tui(&storage, &tui_root, holding(&tui_root, session));
    let alone = tui.control().status().hubs;
    let mut stream = StatusStream::open(&rig);

    let (stop, _, ended) = run(
        LinkStore::open(storage.persistent_path()).unwrap(),
        parts(&storage, &node_root, LinkService::ALL.into(), false),
    );
    let node_instance = only_node(&rig, &id);
    let behind = stream.until(&rig, |_, status| {
        of(session)(status)
            && status[HELD_BY_FIELD][KIND_FIELD] == TUI_KIND
            && status[HELD_BY_FIELD][INSTANCE_FIELD] == node_instance
    });
    drop(stop);
    ended.recv_timeout(WAIT).unwrap().unwrap();
    let offline = stream.until(&rig, |_, status| {
        of(session)(status) && status[OFFLINE_FIELD] == Value::Bool(true)
    });
    eventually(NEVER_LOST_THE_NODE, || {
        tui.control()
            .status()
            .node
            .is_some_and(|node| node.phase != LinkPhase::Connected)
    });
    let after = instances(&rig, &id);
    tui.disconnect().unwrap();

    assert!(alone.is_empty(), "{alone:?}");
    assert_eq!(offline[HELD_BY_FIELD][INSTANCE_FIELD], node_instance);
    assert_eq!(behind[HELD_BY_FIELD][INSTANCE_FIELD], node_instance);
    assert!(after.is_empty(), "{after:?}");
}

/// A TUI of the node whose key is `node_key`, linked to it over memory as
/// a TUI links to its node, serving `session` with [`Echo`] as its host,
/// and the node's end of that link.
async fn echoing_tui(node_key: NodeId, session: SessionId) -> (Link, Arc<Echo>, TempDir) {
    let host = Arc::new(Echo::default());
    let (link, state) = hosting_tui(node_key, session, Arc::clone(&host) as _).await;
    (link, host, state)
}

/// [`echoing_tui`] with `host` as its host.
async fn hosting_tui(node_key: NodeId, session: SessionId, host: Arc<dyn Node>) -> (Link, TempDir) {
    let state = private_dir();
    let root = state.path().canonicalize().unwrap();
    let identity = NodeIdentity::load_or_create(&root).unwrap();
    let acceptor = Acceptor::new(NodeIdentity::load_or_create(&root).unwrap(), StateKeyOnly);
    let (tui_frames, node_frames) = memory_pair();
    let (tui_session, node_session) = futures_util::try_join!(
        Session::local(verified_local(tui_frames), &identity, true),
        acceptor.accept_local(verified_local(node_frames), true),
    )
    .unwrap();
    let node_identity = tui_session.peer_identity().clone();
    let instance = random_id().unwrap();
    let options = |kind, authorize: fn(&OpenHeader) -> Result<(), LinkError>| LinkOptions {
        addresses: Vec::new(),
        hello: hello(identity.public(), random_id().unwrap(), kind),
        link_epoch: Counter(TUI_GENERATION),
        authorize: Arc::new(authorize),
    };
    let (tui_link, tui_driver) =
        Link::start(tui_session, options(ProcessKind::Tui, admit_from_node)).unwrap();
    let (node_link, node_driver) = Link::start(
        node_session,
        options(ProcessKind::Headless, |_| {
            Err(LinkError::Closed(CloseCode::PolicyDenied))
        }),
    )
    .unwrap();
    tokio::spawn(tui_driver);
    tokio::spawn(node_driver);
    let served = Served {
        node: host,
        sessions: Arc::new(Shown(session)),
        holder: Holder {
            instance: instance.clone(),
            kind: ProcessKind::Tui,
        },
        projects: Arc::new(projects_of(&StateDir::from_path(root))),
        node_key,
        moves: Moves {
            instance,
            tenures: Arc::default(),
            releases: None,
        },
        relayed: None,
    };
    tokio::spawn(async move {
        serve_link(tui_link, &node_identity, served, None, None, None, None).await
    });
    (node_link, state)
}

/// A host that begins to join each session it is asked for and never
/// finishes, telling `joining` each time.
#[derive(Default)]
struct Stalled {
    joining: Notify,
}

impl Node for Stalled {
    fn connect_acp(&self, _: AcpClient) -> Option<oneshot::Receiver<CloseCode>> {
        None
    }

    fn http(&self, _: Request) -> BoxFuture<'static, Response> {
        future::ready(StatusCode::NO_CONTENT.into_response()).boxed()
    }

    fn join_native(&self, _: SessionId, _: String, _: bool) -> Option<NativeJoin> {
        self.joining.notify_one();
        Some(future::pending().boxed())
    }
}

/// What `channel` sends back of [`ECHOED`].
async fn echo(channel: &mut Channel) -> Vec<u8> {
    channel.write_all(ECHOED).await.unwrap();
    let mut echoed = vec![0; ECHOED.len()];
    time::timeout(WAIT, channel.read_exact(&mut echoed))
        .await
        .expect(NEVER_ANSWERED)
        .unwrap();
    echoed
}

/// Waits until `channel` ends.
async fn ended(channel: &mut Channel) {
    let mut rest = Vec::new();
    time::timeout(WAIT, channel.read_to_end(&mut rest))
        .await
        .expect(NEVER_ENDED)
        .ok();
}

/// A native channel to the session at `address`, for a process of the
/// hub's machine.
fn native_header(address: Option<String>) -> OpenHeader {
    OpenHeader {
        session: address,
        native_version: Some(NATIVE_PROTOCOL_VERSION),
        ..OpenHeader::new(ChannelKind::Native, REQUEST.into(), CONTROLLER.into())
    }
    .on_behalf_of(Some(Acting::Local {
        instance: random_id().unwrap(),
    }))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_relays_a_native_channel_to_its_tui_until_the_tui_no_longer_shows_the_session() {
    let session = SessionId::generate();
    let behind = Behind::new(Vec::new());
    let state = private_dir();
    let link = NativeLink::relaying(
        Arc::new(NoSessions),
        node_relaying(Arc::clone(&behind) as _, &state),
    )
    .await;
    let (to_tui, host, _state) = echoing_tui(link.node_key.parse().unwrap(), session).await;
    behind.reach_over(to_tui);
    behind.set(vec![run_by(session, &link.instance, None)]);
    let open = || async {
        time::timeout(WAIT, link.hub.open(native_header(link.address(session))))
            .await
            .expect(NEVER_ANSWERED)
    };

    let mut channel = open().await.unwrap();
    let echoed = echo(&mut channel).await;
    behind.set(Vec::new());
    ended(&mut channel).await;
    let refused = open().await.map(drop).map_err(|error| error.close_code());

    assert_eq!(echoed, ECHOED);
    assert_eq!(host.joined(), [(session, CONTROLLER.to_owned())]);
    assert_eq!(refused, Err(CloseCode::PolicyDenied));
}

/// A node and a TUI of it that hold one session: the node's own copy wins
/// for channels as it does in what the node announces.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_the_node_holds_too_is_the_nodes_for_channels_as_in_its_inventory() {
    let session = SessionId::generate();
    let showing = Arc::new(Showing::default());
    let behind = Behind::new(Vec::new());
    let state = private_dir();
    let link = NativeLink::relaying(
        Arc::clone(&showing) as _,
        node_relaying(Arc::clone(&behind) as _, &state),
    )
    .await;
    let (to_tui, tui_host, _state) = echoing_tui(link.node_key.parse().unwrap(), session).await;
    behind.reach_over(to_tui);
    behind.set(vec![run_by(session, &link.instance, None)]);
    let mut control = link.hub.control();
    let open = || async {
        time::timeout(WAIT, link.hub.open(native_header(link.address(session))))
            .await
            .expect(NEVER_ANSWERED)
            .unwrap()
    };

    let mut relayed = open().await;
    let relayed_echo = echo(&mut relayed).await;
    showing.add(session);
    ended(&mut relayed).await;
    let shown = inventory_where(&mut control, |sessions| {
        entry(sessions, session).is_some_and(|entry| entry.holder.kind == ProcessKind::Headless)
    })
    .await;
    let mut own = open().await;
    let own_echo = echo(&mut own).await;

    assert_eq!([relayed_echo, own_echo], [ECHOED; 2]);
    assert_eq!(tui_host.joined(), [(session, CONTROLLER.to_owned())]);
    assert_eq!(link.host.joined(), [(session, CONTROLLER.to_owned())]);
    assert!(entry(&shown, session).is_some(), "{shown:?}");
}

/// A TUI that lets a session go and announces it again before the node
/// looks holds it under a new claim, which a channel relayed under the
/// first never reaches.
#[tokio::test(flavor = "multi_thread")]
async fn a_relayed_channel_ends_once_its_tui_claims_the_session_anew() {
    let session = SessionId::generate();
    let behind = Behind::new(Vec::new());
    let state = private_dir();
    let link = NativeLink::relaying(
        Arc::new(NoSessions),
        node_relaying(Arc::clone(&behind) as _, &state),
    )
    .await;
    let (to_tui, host, _state) = echoing_tui(link.node_key.parse().unwrap(), session).await;
    behind.reach_over(to_tui);
    behind.set(vec![run_under(session, &link.instance, FIRST_TENURE)]);
    let open = || async {
        time::timeout(WAIT, link.hub.open(native_header(link.address(session))))
            .await
            .expect(NEVER_ANSWERED)
            .unwrap()
    };

    let mut first = open().await;
    echo(&mut first).await;
    behind.set(vec![run_under(session, &link.instance, SECOND_TENURE)]);
    let superseded = ended_with(&mut first).await;
    let mut second = open().await;
    let echoed = echo(&mut second).await;

    assert_eq!(superseded, Some(CloseCode::Superseded));
    assert_eq!(echoed, ECHOED);
    assert_eq!(host.joined().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_refuses_a_channel_its_tui_still_opens_once_the_tui_lets_the_session_go() {
    let session = SessionId::generate();
    let behind = Behind::new(Vec::new());
    let state = private_dir();
    let link = NativeLink::relaying(
        Arc::new(NoSessions),
        node_relaying(Arc::clone(&behind) as _, &state),
    )
    .await;
    let stalled = Arc::new(Stalled::default());
    let node_key = link.node_key.parse().unwrap();
    let (to_tui, _state) = hosting_tui(node_key, session, Arc::clone(&stalled) as _).await;
    behind.reach_over(to_tui);
    behind.set(vec![run_by(session, &link.instance, None)]);
    let (hub, header) = (link.hub.clone(), native_header(link.address(session)));

    let opening = tokio::spawn(async move { hub.open(header).await.map(drop) });
    time::timeout(WAIT, stalled.joining.notified())
        .await
        .expect(NEVER_JOINED);
    behind.set(Vec::new());
    let opened = time::timeout(WAIT, opening)
        .await
        .expect(NEVER_ANSWERED)
        .unwrap();

    assert_eq!(
        opened.map_err(|error| error.close_code()),
        Err(CloseCode::Superseded)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_closes_a_relayed_native_channel_once_it_pauses_and_refuses_another() {
    let session = SessionId::generate();
    let behind = Behind::new(Vec::new());
    let state = private_dir();
    let policy = LiveNodePolicy::new(closed_policy());
    let link = NativeLink::relaying_under(
        Arc::new(NoSessions),
        node_relaying(Arc::clone(&behind) as _, &state),
        policy.clone(),
    )
    .await;
    let (to_tui, _host, _state) = echoing_tui(link.node_key.parse().unwrap(), session).await;
    behind.reach_over(to_tui);
    behind.set(vec![run_by(session, &link.instance, None)]);
    let open = || async {
        time::timeout(WAIT, link.hub.open(native_header(link.address(session))))
            .await
            .expect(NEVER_ANSWERED)
    };

    let mut channel = open().await.unwrap();
    let echoed = echo(&mut channel).await;
    policy.set_paused(true).unwrap();
    ended(&mut channel).await;
    let refused = open().await.map(drop).map_err(|error| error.close_code());

    assert_eq!(echoed, ECHOED);
    assert_eq!(refused, Err(CloseCode::PolicyDenied));
}

/// A session another TUI comes to run is told again under its new tenure,
/// even where it does what it did, as the hub forgets what it heard of the
/// session under the tenure before.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_tells_what_a_session_does_again_once_another_tui_runs_it() {
    let session = SessionId::generate();
    let (first, second) = (random_id().unwrap(), random_id().unwrap());
    let behind = Behind::new(vec![run_by(session, &first, Some(working()))]);
    let state = private_dir();
    let link = NativeLink::relaying(
        Arc::new(NoSessions),
        node_relaying(Arc::clone(&behind) as _, &state),
    )
    .await;
    let mut control = link.hub.control();
    let epoch = |sessions: &[InventorySession]| entry(sessions, session).map(|entry| entry.epoch);

    let shown = inventory_where(&mut control, |sessions| epoch(sessions).is_some()).await;
    let before = status_of(&mut control, session).await;
    behind.set(vec![run_by(session, &second, Some(working()))]);
    let moved = inventory_where(&mut control, |sessions| epoch(sessions) != epoch(&shown)).await;
    let after = status_of(&mut control, session).await;

    assert!(epoch(&moved) > epoch(&shown), "{moved:?} {shown:?}");
    assert_eq!([before, after], [WORKING; 2]);
}

/// A JSON-RPC request.
fn request(id: u64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

/// The name the agent that answered `initialize` among `heard` gave.
fn agent_name(heard: &[Value]) -> &Value {
    &heard
        .iter()
        .find(|frame| frame.get("result").is_some())
        .unwrap()["result"]["agentInfo"]["name"]
}

/// A node of a state a hub paired, and a TUI of it whose host holds a
/// session, while they run.
struct Relaying {
    id: String,
    node_instance: String,
    tui: LinkedProcess,
    /// What the TUI leases from hubs.
    leases: Arc<HubLeases>,
    host: Arc<Agent>,
    _node: (StopOnDrop, Receiver<Result<(), NodeError>>),
    state: TempDir,
}

impl Relaying {
    /// A node of a state `rig`'s hub paired, whose host names `marker` as
    /// it answers `initialize`, and a TUI of it holding `session`, once the
    /// hub shows `session` held through the node.
    fn start(rig: &Rig, marker: SessionId, session: SessionId) -> Self {
        Self::messaging(rig, marker, session, None)
    }

    /// [`Self::start`] with the TUI's sessions messaging through
    /// `peer_host`.
    fn messaging(
        rig: &Rig,
        marker: SessionId,
        session: SessionId,
        peer_host: Option<PeerHost>,
    ) -> Self {
        let (state, storage, id) = paired(rig);
        let [node_root, tui_root] = [NODE_ROOT, TUI_ROOT].map(|name| folder(&state, name));
        let (stop, _, ended) = run(
            LinkStore::open(storage.persistent_path()).unwrap(),
            NodeParts {
                acp: Arc::new(Agent {
                    marker: Some(marker),
                    ..Agent::default()
                }),
                ..parts(&storage, &node_root, LinkService::ALL.into(), false)
            },
        );
        rig.until_online(&id, true);
        let node_instance = only_node(rig, &id);
        let mut stream = StatusStream::open(rig);
        let host = holding(&tui_root, session);
        let (tui, leases) = messaging_tui(&storage, &tui_root, Arc::clone(&host), peer_host);
        stream.until(rig, |_, status| {
            of(session)(status)
                && status[HELD_BY_FIELD][KIND_FIELD] == TUI_KIND
                && status[HELD_BY_FIELD][INSTANCE_FIELD] == node_instance
        });
        Self {
            id,
            node_instance,
            tui,
            leases,
            host,
            _node: (stop, ended),
            state,
        }
    }

    /// Waits until the TUI keeps no link of its own to the hub, as it leaves
    /// the hub to the node once it links there.
    fn left_to_the_node(&self) {
        eventually(NEVER_LEFT_TO_THE_NODE, || {
            self.tui
                .control()
                .status()
                .hubs
                .iter()
                .all(|hub| hub.phase != LinkPhase::Connected)
        });
    }

    /// Gives the node `work` once `rig`'s hub manages it, and waits until
    /// the TUI holds the hub's lease of it through the node. The hub's id.
    fn leased(&self, rig: &Rig) -> String {
        vault(rig);
        eventually(NEVER_MANAGED, || {
            rig.node(&self.id)
                .is_some_and(|node| node[MANAGED_FIELD] == true)
        });
        let given = put(rig, &self.id, Some(&etag(&read(rig, &self.id))), work());
        assert_eq!(given.status, StatusCode::OK, "{}", given.body);
        let hub = self.leases.managing_hub().unwrap();
        eventually(NEVER_LEASED, || self.held(&hub) == Some(lent_work()));
        hub
    }

    /// What the TUI holds of `hub`'s `work`.
    fn held(&self, hub: &str) -> Option<Lease> {
        self.leases.held(hub, SUBSCRIPTION_PROVIDER, &work_name())
    }

    /// Waits until the TUI holds nothing `hub` lent.
    fn withdrawn(&self, hub: &str) {
        eventually(NEVER_WITHDRAWN, || {
            self.held(hub).is_none() && self.leases.assigned().is_empty()
        });
    }

    /// The ACP socket of the hub's `rig` kept to `session` on the node.
    fn open(&self, rig: &Rig, session: SessionId) -> Socket {
        rig.open_acp_selected(&self.id, &[(SESSION_FIELD, &session.to_string())])
    }
}

fn initialize() -> Value {
    request(
        1,
        INITIALIZE,
        json!({ "protocolVersion": PROTOCOL_VERSION }),
    )
}

#[test]
fn a_late_tui_gets_the_next_socket_without_lending_its_folder_for_cold_loads() {
    let rig = Rig::start();
    let (state, storage, id) = paired(&rig);
    let [root, lent] = [NODE_ROOT, TUI_ROOT].map(|name| folder(&state, name));
    let mut db = SessionDatabase::open_state(&storage).unwrap();
    let [saved, outside] = [&root, &lent].map(|path| {
        let session =
            StoredSession::<StoredMessage, Value, Value>::new(MODEL, path.to_str().unwrap());
        db.save(&session, None).unwrap();
        session.id
    });
    let (_stop, _, _ended) = run(
        LinkStore::open(storage.persistent_path()).unwrap(),
        parts(&storage, &root, LinkService::ALL.into(), false),
    );
    rig.until_online(&id, true);
    let open =
        |session: SessionId| rig.open_acp_selected(&id, &[(SESSION_FIELD, &session.to_string())]);
    assert!(agent_name(&rig.exchange(&mut open(saved), initialize())).is_null());

    let mut stream = StatusStream::open(&rig);
    let tui = tui(&storage, &lent, holding(&root, saved));
    stream.until(&rig, |_, status| {
        of(saved)(status) && status[HELD_BY_FIELD][KIND_FIELD] == TUI_KIND
    });
    let started = rig.exchange(&mut open(saved), initialize());
    assert_eq!(*agent_name(&started), saved.to_string());
    assert_eq!(
        rig.close_code(&mut open(outside)),
        Some(CloseCode::PolicyDenied.websocket_code())
    );
    tui.disconnect().unwrap();
}

#[test]
fn a_paired_hub_reaches_a_tuis_session_through_the_node_and_anything_else_in_the_node() {
    let rig = Rig::start();
    let (session, node_marker, unknown) = (
        SessionId::generate(),
        SessionId::generate(),
        SessionId::generate(),
    );
    let relaying = Relaying::start(&rig, node_marker, session);

    let mut kept = relaying.open(&rig, session);
    let started = rig.exchange(&mut kept, initialize());
    let prompted = rig.exchange(
        &mut kept,
        request(2, PROMPT, json!({ "sessionId": session.to_string() })),
    );
    let mut unscoped = rig.open_acp(&relaying.id);
    let fresh = rig.exchange(&mut unscoped, initialize());
    let mut refused = relaying.open(&rig, unknown);
    let refusal = rig.close_code(&mut refused);
    relaying.tui.disconnect().unwrap();

    assert_eq!(*agent_name(&started), session.to_string());
    assert!(
        prompted
            .iter()
            .any(|frame| frame["id"] == 2 && frame.get("result").is_some()),
        "{prompted:?}"
    );
    assert_eq!(*agent_name(&fresh), node_marker.to_string());
    assert_eq!(refusal, Some(CloseCode::PolicyDenied.websocket_code()));
}

#[test]
fn a_node_closes_a_relayed_channel_once_its_session_goes_private_and_refuses_another() {
    let rig = Rig::start();
    let session = SessionId::generate();
    let relaying = Relaying::start(&rig, SessionId::generate(), session);

    let mut kept = relaying.open(&rig, session);
    let started = rig.exchange(&mut kept, initialize());
    relaying.host.hidden.store(true, Ordering::Relaxed);
    rig.close_code(&mut kept);
    let mut again = relaying.open(&rig, session);
    let refusal = rig.close_code(&mut again);
    relaying.tui.disconnect().unwrap();

    assert_eq!(*agent_name(&started), session.to_string());
    assert_eq!(refusal, Some(CloseCode::PolicyDenied.websocket_code()));
}

#[test]
fn a_node_closes_a_relayed_channel_once_its_tui_leaves() {
    let rig = Rig::start();
    let session = SessionId::generate();
    let relaying = Relaying::start(&rig, SessionId::generate(), session);

    let mut kept = relaying.open(&rig, session);
    let started = rig.exchange(&mut kept, initialize());
    relaying.tui.disconnect().unwrap();
    let closed = rig.close_code(&mut kept);

    assert_eq!(*agent_name(&started), session.to_string());
    assert_eq!(closed, Some(CloseCode::Superseded.websocket_code()));
}

/// A messaging host of its own, whose sessions work in the directory it
/// answers.
fn messaging_host() -> (PeerHost, TempDir) {
    let peers = private_dir();
    let host = PeerHost::unlinked_in(peers.path().canonicalize().unwrap(), Arc::default()).unwrap();
    (host, peers)
}

fn call(session: &PeerSession, target: &str) -> String {
    block_on(session.send(
        target,
        TEXT,
        None,
        RequestIdentity::Call(MAIL_REQUEST.into()),
    ))
    .unwrap()
    .status
}

#[test]
fn a_tuis_agents_send_and_take_mail_through_the_node() {
    let rig = routing_mail(None);
    let (host, peers) = messaging_host();
    let relaying = Relaying::messaging(
        &rig,
        SessionId::generate(),
        SessionId::generate(),
        Some(host.clone()),
    );
    relaying.left_to_the_node();
    let elsewhere = Machine::linked(&rig);
    let behind = register(&host, peers.path(), None);
    let other = elsewhere.register(None);

    let sent = call(&behind, &listed(&behind, other.session_id()).target);
    let answered = call(&other, &listed(&other, behind.session_id()).target);

    assert_eq!([sent, answered], [STATUS_QUEUED; 2]);
    eventually(NEVER_DELIVERED, || {
        other.has_pending() && behind.has_pending()
    });
    assert_eq!(only_node(&rig, &relaying.id), relaying.node_instance);
    relaying.tui.disconnect().unwrap();
}

#[test]
fn a_tuis_mail_through_the_node_comes_back_once_the_node_links_to_its_restarted_hub() {
    let rig = routing_mail(None);
    let (host, peers) = messaging_host();
    let relaying = Relaying::messaging(
        &rig,
        SessionId::generate(),
        SessionId::generate(),
        Some(host.clone()),
    );
    relaying.left_to_the_node();
    let elsewhere = Machine::linked(&rig);
    let behind = register(&host, peers.path(), None);
    let other = elsewhere.register(None);
    listed(&other, behind.session_id());

    let rig = Rig {
        hub: rig.hub.restart_with_access(messaging(None)),
        token: rig.token,
    };
    follow(relaying.state.path(), &rig);
    elsewhere.follow(&rig);
    let answered = call(&other, &listed(&other, behind.session_id()).target);

    assert_eq!(answered, STATUS_QUEUED);
    eventually(NEVER_DELIVERED, || behind.has_pending());
    relaying.tui.disconnect().unwrap();
}

/// What `session` got for sending `text` to `target` as the call
/// `request`, or nothing where the send failed before any receipt.
fn sent(session: &PeerSession, target: &str, text: &str, request: &str) -> Option<String> {
    block_on(session.send(target, text, None, RequestIdentity::Call(request.into())))
        .ok()
        .map(|receipt| receipt.status)
}

/// Takes every message waiting for `session`, as the texts among `texts`
/// each holds.
fn taken(session: &PeerSession, texts: &[&'static str]) -> Vec<&'static str> {
    session.claim().map_or_else(Vec::new, |claim| {
        let found = claim
            .messages()
            .iter()
            .filter_map(|message| {
                let shown = format!("{message:?}");
                texts.iter().copied().find(|text| shown.contains(text))
            })
            .collect();
        claim.commit();
        found
    })
}

/// Mail a TUI's agent sends through the node while the hub restarts is
/// never lost in silence: the agent sends it again under the same call
/// once the node links to the restarted hub, and it reaches its recipient
/// once, ahead of what the agent sends next.
#[test]
fn a_tuis_mail_in_flight_through_the_node_as_its_hub_restarts_reaches_its_recipient_once() {
    let rig = routing_mail(None);
    let (host, peers) = messaging_host();
    let relaying = Relaying::messaging(
        &rig,
        SessionId::generate(),
        SessionId::generate(),
        Some(host.clone()),
    );
    relaying.left_to_the_node();
    let elsewhere = Machine::linked(&rig);
    let behind = register(&host, peers.path(), None);
    let other = elsewhere.register(None);
    let target = listed(&behind, other.session_id()).target;

    let rig = thread::scope(|scope| {
        let sending = scope.spawn(|| sent(&behind, &target, IN_FLIGHT_TEXT, IN_FLIGHT_REQUEST));
        let rig = Rig {
            hub: rig.hub.restart_with_access(messaging(None)),
            token: rig.token,
        };
        sending.join().unwrap();
        rig
    });
    follow(relaying.state.path(), &rig);
    elsewhere.follow(&rig);
    listed(&behind, other.session_id());
    eventually(NEVER_SETTLED, || {
        sent(&behind, &target, IN_FLIGHT_TEXT, IN_FLIGHT_REQUEST).as_deref() == Some(STATUS_QUEUED)
    });
    let after = sent(&behind, &target, AFTER_TEXT, AFTER_REQUEST);
    let mut texts = Vec::new();
    eventually(NEVER_DELIVERED, || {
        texts.extend(taken(&other, &[IN_FLIGHT_TEXT, AFTER_TEXT]));
        texts.last() == Some(&AFTER_TEXT)
    });

    assert_eq!(after.as_deref(), Some(STATUS_QUEUED));
    assert_eq!(texts, [IN_FLIGHT_TEXT, AFTER_TEXT]);
    relaying.tui.disconnect().unwrap();
}

/// The lease of `work` the hub's vault lends.
fn lent_work() -> Lease {
    Lease::Access(OAuthTokens {
        access: ACCESS.into(),
        refresh: String::new(),
        expires: u64::MAX,
        refresh_expires: None,
        account_id: None,
    })
}

#[test]
fn a_tui_leases_what_its_hub_lends_through_the_node_until_the_hub_takes_it_off() {
    let rig = Rig::start();
    let relaying = Relaying::start(&rig, SessionId::generate(), SessionId::generate());
    relaying.left_to_the_node();
    let hub = relaying.leased(&rig);

    put(
        &rig,
        &relaying.id,
        Some(&etag(&read(&rig, &relaying.id))),
        json!([]),
    );

    relaying.withdrawn(&hub);
    assert_eq!(only_node(&rig, &relaying.id), relaying.node_instance);
    relaying.tui.disconnect().unwrap();
}

#[test]
fn a_tui_drops_what_its_hub_lent_through_the_node_while_the_node_cannot_reach_the_hub() {
    let rig = Rig::start();
    let relaying = Relaying::start(&rig, SessionId::generate(), SessionId::generate());
    relaying.left_to_the_node();
    let hub = relaying.leased(&rig);

    let rig = Rig {
        hub: rig.hub.restart(),
        token: rig.token,
    };
    relaying.withdrawn(&hub);
    follow(relaying.state.path(), &rig);

    eventually(NEVER_LEASED, || relaying.held(&hub) == Some(lent_work()));
    relaying.tui.disconnect().unwrap();
}
