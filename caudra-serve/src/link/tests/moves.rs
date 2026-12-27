//! A process of this machine shows the server of its state what its sessions
//! do, over its own link or, while that is off, over a local-control link
//! that carries nothing else, and lets go of a session when that server asks
//! it in a Move, by process and tenure.

use std::cell::Cell;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use caudra_agent::peers::{
    PeerHost, PeerPresence, PeerStatus, RELEASE_BUSY, RELEASE_REOPENED, RELEASE_UNSAVED_EDITS,
    ReleaseFailure, ReleaseRequest, ReleaseWhen, TERMINAL_GONE, UNKNOWN_SESSION,
};
use caudra_config::LinkService;
use caudra_link::control::{
    Counter, Hello, Holder, InventorySession, LOCAL_CONTROL_SERVICE, Message, Policy, ProcessKind,
};
use caudra_link::identity::{Locator, random_id};
use caudra_link::invitation::INVITATION_TTL;
use caudra_link::transport::UnixTransport;
use caudra_link::{
    ChannelKind, CloseCode, Invitation, Link, LinkError, LinkOptions, NodeIdentity, OpenHeader,
    Session,
};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{OpenSession, SessionLease};
use caudra_terminal_host::status::PaneState;
use http::{Method, StatusCode};
use tempfile::TempDir;
use test_case::test_case;
use tokio::net::{TcpListener, UnixStream};
use tokio::task::JoinHandle;
use tokio::time;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::headless::{parts, state_dir};
use super::relay::Process;
use super::{
    ANY_PORT, Agent, FIRST_EPOCH, HUB_LABEL, KIND_FIELD, POLL, Probe, Rig, WAIT, WEBSOCKET_SCHEME,
    accepted, dialer_holding, link_hub, told_status,
};
use crate::Access;
use crate::acp_socket::NODE_FIELD;
use crate::events::SessionStatus;
use crate::link::api::local::own_uid;
use crate::link::channels::{HostedSessions, Served, open_native, serve_control};
use crate::link::dial::{self, Hub, LinkStore};
use crate::link::headless::{LinkedProcess, NodeParts};
use crate::link::moves::{Holding, Moves, Releases};
use crate::link::registry::Grant;
use crate::link::{LINK_PATH, LinkHub, WORKING, hello};
use crate::node::{NODES_PREFIX, SELF_NODE};
use crate::projects::PROJECTS_PATH;
use crate::route::tests::loopback;
use crate::routes::UNKNOWN_NODE;
use crate::take_over::Releaser;
use crate::test_server::{TestServer, no_status, private_dir, projects_of};

const WRITE_VERSION: i64 = 17;
const STALE_EPOCH: Counter = Counter(u64::MAX);
const FIRST_TENURE: Counter = Counter(1);
const NEXT_TENURE: Counter = Counter(2);
/// Past this a Move the holder never answers times out.
const SHORT_DEADLINE: Duration = Duration::from_millis(200);
const CONTROLLER: &str = "controller";
const SESSION_FIELD: &str = "session";
const HELD_BY_FIELD: &str = "held_by";
const HOLDER_FIELD: &str = "holder";
const TUI_KIND: &str = "tui";
const TERMINAL_HOLDER: &str = "terminal";
const NEVER_ASKED: &str = "the holder never heard the Move";
const NEVER_ANNOUNCED: &str = "the hub never heard the holder's session";
const NEVER_ANSWERED: &str = "the Move never ended";
const PRIVATE_SHOWN: &str = "the status showed a private session";
const CONTROL_LISTED: &str = "the hub listed a process linked for local control only as a node";
const CONTROL_ROUTED: &str =
    "the status routed the page to a process linked for local control only";
const NON_OWNER_HEARD: &str = "a hub that does not share the state handed its Move on";

/// A process sharing the hub's state, linked for local control over its
/// socket, holding a session its terminal shows and handing each take-over
/// of it to the test.
struct Sharing {
    link: Link,
    key: String,
    driven: JoinHandle<caudra_link::Result<()>>,
    asked: flume::Receiver<ReleaseRequest>,
    _host: PeerHost,
    _presence: PeerPresence,
}

impl Sharing {
    /// Links a process of the hub's state at `root` holding `session`, which
    /// its terminal lists when `listed`, and waits until the hub heard it.
    async fn link(hub: &Arc<LinkHub>, root: &Path, session: SessionId, listed: bool) -> Self {
        let identity = NodeIdentity::load_or_create(root).unwrap();
        let instance = random_id().unwrap();
        let (link, driven) = linked_for_control(hub, &identity, &instance).await;
        let host = PeerHost::listed().unwrap();
        let mut presence = host.show(session).unwrap();
        if listed {
            presence.report(PeerStatus::new(PaneState::Idle, Vec::new(), Vec::new()));
        }
        let asked = host.take_releases();
        let served = Served {
            node: Arc::new(Probe::default()),
            sessions: Arc::new(HostedSessions::new(
                Agent::holding(session),
                no_status(),
                StateDir::from_path(root.to_owned()),
            )),
            holder: Holder {
                instance: instance.clone(),
                kind: ProcessKind::Tui,
            },
            projects: Arc::new(projects_of(&StateDir::from_path(root.to_owned()))),
            node_key: identity.public().node_id(),
            moves: Moves {
                instance,
                tenures: Arc::default(),
                releases: Some(Arc::new(host.clone()) as Arc<dyn Releases>),
            },
            relayed: None,
        };
        let serving = link.clone();
        tokio::spawn(async move { serve_control(&serving, &served).await });
        until_announced(hub, session).await;
        Self {
            link,
            key: identity.public().node_id().to_string(),
            driven,
            asked,
            _host: host,
            _presence: presence,
        }
    }

    async fn asked(&self) -> ReleaseRequest {
        time::timeout(WAIT, self.asked.recv_async())
            .await
            .expect(NEVER_ASKED)
            .expect(NEVER_ASKED)
    }
}

/// Links TUI `instance` of the hub's state, whose key is `identity`, to the
/// hub for local control over its socket: its link and that link's driver.
async fn linked_for_control(
    hub: &Arc<LinkHub>,
    identity: &NodeIdentity,
    instance: &Locator,
) -> (Link, JoinHandle<caudra_link::Result<()>>) {
    let (node_end, hub_end) = UnixStream::pair().unwrap();
    let transport = UnixTransport {
        verify_uid: own_uid,
    };
    let (node_frames, hub_frames) =
        futures_util::try_join!(transport.local(node_end), transport.local(hub_end)).unwrap();
    let (node_session, hub_session) = futures_util::try_join!(
        Session::local(node_frames, identity, true),
        hub.accept_local(hub_frames),
    )
    .unwrap();
    tokio::spawn(Arc::clone(hub).serve(hub_session, loopback(), None));
    let options = LinkOptions {
        addresses: Vec::new(),
        hello: Hello {
            policy: Policy {
                services: [LOCAL_CONTROL_SERVICE.to_owned()].into(),
                ..Policy::default()
            },
            ..hello(identity.public(), instance.clone(), ProcessKind::Tui)
        },
        link_epoch: Counter(FIRST_EPOCH),
        authorize: Arc::new(|_| Ok(())),
    };
    let (link, driver) = Link::start(node_session, options).unwrap();
    (link, tokio::spawn(driver))
}

async fn until_announced(hub: &LinkHub, session: SessionId) {
    until_told(hub, |status| status.session == session).await;
}

/// Waits until the hub tells a session as `wanted` accepts.
async fn until_told(hub: &LinkHub, wanted: impl Fn(&SessionStatus) -> bool) {
    time::timeout(WAIT, async {
        while !hub.statuses().iter().any(&wanted) {
            time::sleep(POLL).await;
        }
    })
    .await
    .expect(NEVER_ANNOUNCED);
}

/// A hub over a fresh state, and that state's root.
fn sharing_hub() -> (Arc<LinkHub>, TempDir) {
    let state = private_dir();
    let hub = Arc::new(link_hub(&state.path().canonicalize().unwrap()));
    (hub, state)
}

/// Asks the hub to take `session` over, as the server's take-over does.
fn take_over(
    hub: &Arc<LinkHub>,
    session: SessionId,
    when: ReleaseWhen,
    within: Duration,
) -> JoinHandle<Result<Option<i64>, ReleaseFailure>> {
    let hub = Arc::downgrade(hub);
    tokio::spawn(async move { hub.release(session, when, within).await })
}

async fn ended(
    taking: JoinHandle<Result<Option<i64>, ReleaseFailure>>,
) -> Result<Option<i64>, ReleaseFailure> {
    time::timeout(WAIT, taking)
        .await
        .expect(NEVER_ANSWERED)
        .unwrap()
}

/// Starts a TUI of the state `storage` holding `open`, linked automatically
/// to its server when `auto_local`, with linking on when `enabled` and
/// messaging off.
fn tui(
    storage: &StateDir,
    root: &Path,
    open: &[SessionId],
    auto_local: bool,
    enabled: bool,
) -> LinkedProcess {
    let acp = Arc::new(Agent {
        open: open
            .iter()
            .map(|&id| OpenSession { id, cwd: None })
            .collect(),
        ..Agent::default()
    });
    let parts = NodeParts {
        acp,
        ..parts(storage, root, LinkService::ALL.into(), auto_local)
    };
    parts.policy.set_enabled(enabled).unwrap();
    LinkedProcess::tui(LinkStore::open(storage.persistent_path()).unwrap(), parts).unwrap()
}

/// Waits until the status tells `session`, which a TUI holds, as the
/// server's own when the TUI is linked for local control only, which serves
/// the page nothing, and as its own node's otherwise.
fn shown_by_a_tui(rig: &Rig, session: SessionId, control_only: bool) {
    let status = told_status(rig, |status| status[SESSION_FIELD] == session.to_string());
    if control_only {
        assert_eq!(status[NODE_FIELD], SELF_NODE, "{CONTROL_ROUTED}");
        assert_eq!(status[HOLDER_FIELD], TERMINAL_HOLDER);
        assert_eq!(status.get(HELD_BY_FIELD), None, "{CONTROL_ROUTED}");
    } else {
        assert_eq!(status[HELD_BY_FIELD][KIND_FIELD], TUI_KIND);
    }
}

#[test_case(true, true; "linked_locally")]
#[test_case(false, true; "auto_local_off")]
#[test_case(true, false; "linking_off")]
fn a_tuis_sessions_reach_the_status_of_its_server_with_messaging_off(
    auto_local: bool,
    enabled: bool,
) {
    let rig = Rig::around(TestServer::start_claimed());
    let root = private_dir();
    let session = SessionId::generate();
    let storage = rig.hub.state_dir.clone();
    let id = (LinkStore::open(storage.persistent_path())
        .unwrap()
        .identity()
        .public())
    .node_id()
    .to_string();

    let process = tui(&storage, root.path(), &[session], auto_local, enabled);

    let control_only = !(auto_local && enabled);
    shown_by_a_tui(&rig, session, control_only);
    assert_eq!(rig.node(&id).is_none(), control_only, "{CONTROL_LISTED}");
    if control_only {
        let reply = rig.send(
            Method::GET,
            &format!("{NODES_PREFIX}{id}{PROJECTS_PATH}"),
            None,
        );
        assert_eq!(
            (reply.status, reply.body.as_str()),
            (StatusCode::NOT_FOUND, UNKNOWN_NODE)
        );
    }
    process.disconnect().unwrap();
}

#[test]
fn a_tuis_sessions_reach_a_server_of_its_state_started_after_it() {
    let state = private_dir();
    let storage = state_dir(&state);
    let root = private_dir();
    let session = SessionId::generate();
    let process = tui(&storage, root.path(), &[session], false, true);

    let rig = Rig::around(TestServer::start_claimed_in(state, Access::default()));

    shown_by_a_tui(&rig, session, true);
    process.disconnect().unwrap();
}

#[test]
fn a_private_tab_stays_out_of_the_status_over_local_control() {
    let rig = Rig::around(TestServer::start_claimed());
    let root = private_dir();
    let (public, private) = (SessionId::generate(), SessionId::generate());
    let lease = SessionLease::acquire(&rig.hub.state_dir, private).unwrap();
    lease.set_private(true).unwrap();
    let process = tui(
        &rig.hub.state_dir,
        root.path(),
        &[public, private],
        false,
        true,
    );

    let shown_private = Cell::new(false);
    told_status(&rig, |status| {
        shown_private.set(shown_private.get() || status[SESSION_FIELD] == private.to_string());
        status[SESSION_FIELD] == public.to_string()
    });

    assert!(!shown_private.get(), "{PRIVATE_SHOWN}");
    process.disconnect().unwrap();
}

#[test_case(ReleaseWhen::Idle; "idle")]
#[test_case(ReleaseWhen::Now; "now")]
#[tokio::test(flavor = "multi_thread")]
async fn a_move_lets_go_of_the_session_with_its_write_version(when: ReleaseWhen) {
    let (hub, state) = sharing_hub();
    let session = SessionId::generate();
    let holder = Sharing::link(&hub, state.path(), session, true).await;

    let taking = take_over(&hub, session, when, WAIT);
    let request = holder.asked().await;
    let asked = (request.session(), request.when());
    request.released(Some(WRITE_VERSION));

    assert_eq!(asked, (session, when));
    assert_eq!(ended(taking).await, Ok(Some(WRITE_VERSION)));
}

#[test_case(RELEASE_UNSAVED_EDITS, ReleaseFailure::UnsavedEdits; "unsaved_edits")]
#[test_case(RELEASE_BUSY, ReleaseFailure::Refused(RELEASE_BUSY.to_owned()); "busy")]
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_move_tells_the_server_why(reason: &str, failure: ReleaseFailure) {
    let (hub, state) = sharing_hub();
    let session = SessionId::generate();
    let holder = Sharing::link(&hub, state.path(), session, true).await;

    let taking = take_over(&hub, session, ReleaseWhen::Now, WAIT);
    holder.asked().await.refuse(reason.to_owned());

    assert_eq!(ended(taking).await, Err(failure));
}

/// A busy turn the holder waits on under `Idle` outlasts the Move's
/// deadline, so the session stays where it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_the_holder_cannot_finish_by_its_deadline_times_out() {
    let (hub, state) = sharing_hub();
    let session = SessionId::generate();
    let holder = Sharing::link(&hub, state.path(), session, true).await;

    let taking = take_over(&hub, session, ReleaseWhen::Idle, SHORT_DEADLINE);
    let _waiting = holder.asked().await;

    assert_eq!(ended(taking).await, Err(ReleaseFailure::TimedOut));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_move_of_an_earlier_tenure_is_refused() {
    let (hub, state) = sharing_hub();
    let session = SessionId::generate();
    let holder = Sharing::link(&hub, state.path(), session, true).await;
    for node in hub.linked().values_mut() {
        if let Some(announced) = node.sessions.get_mut(&session) {
            announced.epoch = STALE_EPOCH;
        }
    }

    let taken = ended(take_over(&hub, session, ReleaseWhen::Now, WAIT)).await;

    assert_eq!(
        taken,
        Err(ReleaseFailure::Refused(RELEASE_REOPENED.to_owned()))
    );
    assert!(holder.asked.is_empty());
}

/// What TUI `instance` tells as its inventory of `revision`: `held`, each
/// under its tenure.
fn inventory(instance: &Locator, revision: u64, held: &[(SessionId, Counter)]) -> Message {
    Message::Inventory {
        revision: Counter(revision),
        part: Counter(0),
        last: true,
        sessions: held
            .iter()
            .map(|(session, tenure)| InventorySession {
                session: session.to_string(),
                title: String::new(),
                prompt: None,
                project: String::new(),
                holder: Holder {
                    instance: instance.clone(),
                    kind: ProcessKind::Tui,
                },
                private: false,
                epoch: *tenure,
                space: None,
            })
            .collect(),
    }
}

/// What a holder told a session does lasts while its tenure of the session
/// does, as a node that hands the session to another of its TUIs announces
/// it under a new tenure.
#[test_case(FIRST_TENURE, Some(PaneState::Working) ; "under_the_same_tenure")]
#[test_case(NEXT_TENURE, None ; "under_a_new_tenure")]
#[tokio::test(flavor = "multi_thread")]
async fn what_a_holder_told_of_a_session_lasts_while_its_tenure_does(
    tenure: Counter,
    expected: Option<PaneState>,
) {
    let (hub, state) = sharing_hub();
    let identity = NodeIdentity::load_or_create(state.path()).unwrap();
    let instance = random_id().unwrap();
    let (link, _driven) = linked_for_control(&hub, &identity, &instance).await;
    let (session, beside) = (SessionId::generate(), SessionId::generate());
    let control = link.control();

    control
        .send(inventory(&instance, 1, &[(session, FIRST_TENURE)]))
        .unwrap();
    control
        .send(Message::Status {
            session: session.to_string(),
            revision: Counter(2),
            run_id: Counter(0),
            epoch: Counter(0),
            state: WORKING.to_owned(),
            needs_attention: false,
            queue_revision: Counter(0),
            activity: None,
        })
        .unwrap();
    until_told(&hub, |status| {
        status.session == session && status.state == Some(PaneState::Working)
    })
    .await;
    control
        .send(inventory(
            &instance,
            3,
            &[(session, tenure), (beside, FIRST_TENURE)],
        ))
        .unwrap();
    until_announced(&hub, beside).await;
    let told = hub
        .statuses()
        .into_iter()
        .find(|status| status.session == session)
        .and_then(|status| status.state);

    assert_eq!(told, expected);
}

#[test_case(true, Err(ReleaseFailure::NotListed); "announced_by_no_process")]
#[test_case(false, Err(ReleaseFailure::Refused(UNKNOWN_SESSION.to_owned())); "not_shown_by_the_terminal")]
#[tokio::test(flavor = "multi_thread")]
async fn a_move_of_a_session_the_process_does_not_hold_is_refused(
    other_session: bool,
    refused: Result<Option<i64>, ReleaseFailure>,
) {
    let (hub, state) = sharing_hub();
    let held = SessionId::generate();
    let _holder = Sharing::link(&hub, state.path(), held, false).await;
    let asked = if other_session {
        SessionId::generate()
    } else {
        held
    };

    let taken = ended(take_over(&hub, asked, ReleaseWhen::Now, WAIT)).await;

    assert_eq!(taken, refused);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_lost_mid_move_ends_it() {
    let (hub, state) = sharing_hub();
    let session = SessionId::generate();
    let holder = Sharing::link(&hub, state.path(), session, true).await;
    let taking = take_over(&hub, session, ReleaseWhen::Idle, WAIT);
    let _waiting = holder.asked().await;

    holder.driven.abort();

    assert_eq!(
        ended(taking).await,
        Err(ReleaseFailure::Gone(TERMINAL_GONE.to_owned()))
    );
}

/// Only the server sharing the process's state may take its sessions over:
/// it asks no paired node, and a node hands on no Move from a hub it paired
/// with.
#[tokio::test(flavor = "multi_thread")]
async fn a_hub_that_does_not_share_the_state_cannot_move_a_session() {
    let (hub, _state) = sharing_hub();
    let paired = Process::link(&hub).await;
    let announced = SessionId::generate();
    paired.announce(&hub, announced).await;
    let listener = TcpListener::bind(("127.0.0.1", ANY_PORT)).await.unwrap();
    let address = Url::parse(&format!(
        "{WEBSOCKET_SCHEME}{}{LINK_PATH}",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let invitation = Invitation::parse(
        &hub.invite(&[address], INVITATION_TTL, Grant::default())
            .await
            .unwrap()
            .urls[0],
    )
    .unwrap();
    let node_state = private_dir();
    let store = LinkStore::open(node_state.path()).unwrap();
    let (pin, accepted_pairing) =
        futures_util::join!(dial::pair(&store, &invitation, HUB_LABEL), async {
            hub.accept(accepted(&listener).await).await
        });
    let (pin, _) = (pin.unwrap(), accepted_pairing.unwrap());
    let id = store.identity().public().node_id().to_string();
    let held = SessionId::generate();
    let terminal = PeerHost::listed().unwrap();
    let mut presence = terminal.show(held).unwrap();
    presence.report(PeerStatus::new(PaneState::Idle, Vec::new(), Vec::new()));
    let asked = terminal.take_releases();
    let stop = CancellationToken::new();
    let dialer = dialer_holding(
        store,
        node_state.path(),
        stop.clone(),
        Arc::new(HostedSessions::new(
            Agent::holding(held),
            no_status(),
            StateDir::from_path(node_state.path().to_owned()),
        )),
        Some(Arc::new(terminal.clone())),
        None,
    );
    let _linking = tokio::spawn(Arc::clone(&dialer).link(Hub::Paired {
        id: pin.id,
        label: pin.label,
    }));
    let linked = hub.accept(accepted(&listener).await).await.unwrap();
    tokio::spawn(Arc::clone(&hub).serve(linked, loopback(), None));
    until_announced(&hub, held).await;

    let unasked = ended(take_over(&hub, announced, ReleaseWhen::Now, WAIT)).await;
    let holding = Holding::of(&id, &hub.linked()[&id], held).unwrap();
    let refused = hub
        .ask_to_release(holding, held, ReleaseWhen::Now, WAIT)
        .await;

    assert_eq!(unasked, Err(ReleaseFailure::NotListed));
    assert_eq!(
        refused,
        Err(ReleaseFailure::Refused(UNKNOWN_SESSION.to_owned()))
    );
    assert!(asked.is_empty(), "{NON_OWNER_HEARD}");
    stop.cancel();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_local_control_link_carries_no_channel_either_way() {
    let (hub, state) = sharing_hub();
    let session = SessionId::generate();
    let holder = Sharing::link(&hub, state.path(), session, true).await;
    let hub_end = hub.linked()[&holder.key].instances[0].link.link.clone();
    let header = OpenHeader::new(
        ChannelKind::Acp,
        random_id().unwrap().to_string(),
        CONTROLLER.to_owned(),
    );

    let from_the_hub = hub_end.open(header).await.map(drop);
    let from_the_process = open_native(&holder.link, &holder.key, session, CONTROLLER, false)
        .await
        .map(drop);

    for opened in [from_the_hub, from_the_process] {
        assert!(
            matches!(opened, Err(LinkError::Closed(CloseCode::PolicyDenied))),
            "{opened:?}"
        );
    }
    assert!(hub.views().await.unwrap().is_empty(), "{CONTROL_LISTED}");
}
