//! Links through `caudra connect`: a node pairs and links with a hub over
//! the relay at the hub's device name, which no DNS knows here, so the
//! node's dials to that name reach the in-process relay instead.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use caudra_config::LinkService;
use caudra_h3::Families;
use caudra_h3::nat::Nat;
use caudra_link::control::{Holder, ProcessKind};
use caudra_link::testing::resolve;
use caudra_link::{AddressKind, HubPin, Invitation, LinkError};
use caudra_storage::id::SessionId;
use caudra_storage::sessions::PermissionMode;
use http::header::AUTHORIZATION;
#[cfg(unix)]
use http::header::SEC_WEBSOCKET_PROTOCOL;
use http::{HeaderValue, Method, StatusCode};
use hyper::ext::Protocol;
#[cfg(unix)]
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use test_case::test_case;
use tokio::runtime::{Builder, Runtime};
use tokio::task::JoinHandle;
#[cfg(unix)]
use tokio_tungstenite::WebSocketStream;
#[cfg(unix)]
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

use super::{
    ANY_PORT, Agent, HUB_LABEL, ID_PLACEHOLDER, INITIALIZE, LINK_LOST, Linked, NODE_THREADS,
    PROTOCOL_VERSION, Rig, Socket, TestNode, URLS_FIELD, dialer, eventually,
};
#[cfg(unix)]
use super::{NEVER_ECHOED, echoes};
use crate::Access;
use crate::connect::relay_tests::{
    LocalRelay, WEBSOCKET_VERSION, WRONG_TICKET, https_url, opening,
};
use crate::connect::{
    CONNECT_DISABLE_PATH, CONNECT_PATH, CONNECT_ROTATE_PATH, ConnectState, ConnectStatus,
    DirectCandidate,
};
use crate::http3::udp_gate::{Gate, UdpGate};
use crate::link::api::INVITATIONS_PATH;
use crate::link::channels::Served;
use crate::link::controls::LinkPath;
use crate::link::dial::{self, Dialer, Hub, HubEnd, LinkStore};
use crate::link::headless::NodePolicy;
use crate::link::moves::Moves;
use crate::link::quic::testing::{resolve_udp, resolve_udp_to};
use crate::link::quic::{self, LinkEndpoint, LinkTransport};
use crate::link::{LINK_PATH, hello};
use crate::roots::Roots;
use crate::route::{DirectVia, RoutePath, RouteTransport};
use crate::terminal::{TERMINAL_CONNECT_PATH, TERMINAL_PROTOCOL, TERMINALS_PATH};
use crate::test_server::{PAGE_PATH, TestServer, private_dir, self_path};
use crate::websocket::WEBSOCKET;

const SECURE_WEBSOCKET_SCHEME: &str = "wss://";
const BEARER: &str = "Bearer ";
const OTHER_PROTOCOL: &str = "connect-udp";
/// A terminal no one opened: the refusals come before any lookup.
const ANY_TERMINAL: &str = "1";
const NO_CONNECT_INVITATION: &str = "the invitation offered no connect URL";
const SELF_SIGNED_TRUSTED: &str = "a browser trusted the self-signed certificate";
const NO_CONNECT_ADDRESS: &str = "the node never kept the hub's connect address";
const CONNECT_ADDRESS_KEPT: &str = "the node kept the connect address the hub withdrew";
const NEVER_TOLD: &str = "the node never heard the rotated address alone";
const NEVER_FOLLOWED: &str = "the node never linked through the rotated address";
/// A name of the hub's that no DNS knows, which the node's dials reach the
/// hub at.
const DIRECT_HOST: &str = "direct.hub.test";
const NEVER_HELD: &str = "the hub never told the node's session";
const NEVER_MOVED: &str = "the node never moved its link to the direct address";
const NEVER_MOVED_DIRECT: &str = "the node never moved its link to the hub's direct endpoint";
const WENT_OFFLINE: &str = "the hub marked the node's session offline while its link moved";
const NOT_INITIALIZED: &str = "the node's agent did not answer initialize";
const SOCKET_KEPT: &str = "the page's socket outlived the link that carried it";
const NEVER_PROBED: &str = "no probe of the hub's direct endpoint ever ended";
const NOT_CARRIED: &str = "the node's link never ran on the path and transport expected";
const NOT_ROUTED: &str = "the hub never routed the node's link as expected";
const NEVER_PUBLISHED: &str = "the hub's direct endpoint never named a candidate";
const NO_PUBLIC_CANDIDATE: &str = "the hub's direct endpoint named no public candidate";
const NEVER_LINKED_NEARBY: &str = "the node never linked over TCP on its LAN";
const NEVER_MOVED_NEARBY: &str = "the node never moved its link to QUIC on its LAN";
const LEFT_TCP: &str = "a failed QUIC dial moved the node's link off TCP";
/// The punch round a node gathers for.
const GATHERED_ROUND: u64 = 7;

type Linking = JoinHandle<Result<HubEnd, LinkError>>;

pub(super) fn node_runtime() -> Runtime {
    Builder::new_multi_thread()
        .worker_threads(NODE_THREADS)
        .enable_all()
        .build()
        .unwrap()
}

/// What a fresh invitation offers, the connect link among them.
pub(super) fn invitations(rig: &Rig) -> Vec<Invitation> {
    let reply = rig.send(Method::POST, INVITATIONS_PATH, None);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let invitation: Value = serde_json::from_str(&reply.body).unwrap();
    invitation[URLS_FIELD]
        .as_array()
        .unwrap()
        .iter()
        .map(|url| Invitation::parse(url.as_str().unwrap()).unwrap())
        .collect()
}

/// The connect link a fresh invitation offers.
pub(super) fn connect_invitation(rig: &Rig) -> Invitation {
    invitations(rig)
        .into_iter()
        .find(|invitation| *invitation.kind() == AddressKind::Connect)
        .expect(NO_CONNECT_INVITATION)
}

fn connect_link(host: &str) -> String {
    format!("{SECURE_WEBSOCKET_SCHEME}{host}{LINK_PATH}")
}

fn has_connect(pin: &HubPin) -> bool {
    pin.addresses
        .iter()
        .any(|address| address.kind == AddressKind::Connect)
}

/// Pairs over `invitation`, then links to that hub on `node` until `stop`.
fn pair_and_link(
    node: &Runtime,
    state: &Path,
    invitation: &Invitation,
    stop: &CancellationToken,
) -> (HubPin, Arc<Dialer>, Linking) {
    let store = LinkStore::open(state).unwrap();
    let pin = node
        .block_on(dial::pair(&store, invitation, HUB_LABEL))
        .unwrap();
    let dialer = dialer(store, state, stop.clone());
    let linking = node.spawn(Arc::clone(&dialer).link(Hub::Paired {
        id: pin.id.clone(),
        label: pin.label.clone(),
    }));
    (pin, dialer, linking)
}

fn changed_connect(rig: &Rig, path: &str) -> ConnectStatus {
    let current = rig.send(Method::GET, CONNECT_PATH, None);
    let status: ConnectStatus = serde_json::from_str(&current.body).unwrap();
    let reply = rig.send(
        Method::POST,
        path,
        Some(json!({"expected_device_id": status.device_id})),
    );
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    serde_json::from_str(&reply.body).unwrap()
}

/// A browser cannot trust the hub before the CA issues its certificate, yet
/// a node pairs over the connect link alone, since the link handshake, not
/// the certificate, authenticates the hub.
#[test]
fn a_node_pairs_through_the_relay_before_the_hub_is_certified() {
    let relay = LocalRelay::holding_orders();
    let rig = Rig::around(TestServer::start_with_access(relay.access()));
    let host = relay.online(&rig.hub);
    resolve(&host, relay.addr());
    let invitation = connect_invitation(&rig);
    let (node, state, stop) = (node_runtime(), private_dir(), CancellationToken::new());

    let (pin, dialer, linking) = pair_and_link(&node, state.path(), &invitation, &stop);

    let id = dialer.store.identity().public().node_id().to_string();
    rig.until_online(&id, true);
    stop.cancel();
    assert_eq!(node.block_on(linking).unwrap().unwrap(), HubEnd::Stopped);
    assert_eq!(invitation.dial_address().as_str(), connect_link(&host));
    assert_eq!(pin.url, connect_link(&host));
    assert_eq!(pin.url_kind, AddressKind::Connect);
    assert!(has_connect(&pin), "{pin:?}");
    assert_eq!(relay.status(&rig.hub).certificate_valid_until, None);
    let browsed = relay.browse(relay.browser(&host).get(https_url(&host, PAGE_PATH)));
    assert!(browsed.is_err(), "{SELF_SIGNED_TRUSTED}");
}

/// A node paired over the hub's direct address keeps the connect address
/// the hub pushes, drops it while connect is off, and links through it once
/// the hub comes back on another port, where the direct address is dead.
#[test]
fn a_node_falls_back_to_the_relay_once_the_direct_address_is_dead() {
    let relay = LocalRelay::start();
    let rig = Rig::around(TestServer::start_with_access(relay.access()));
    let host = relay.online(&rig.hub);
    resolve(&host, relay.addr());
    let direct = Invitation::parse(&rig.invite()).unwrap();
    let (node, state, stop) = (node_runtime(), private_dir(), CancellationToken::new());
    let (pin, dialer, linking) = pair_and_link(&node, state.path(), &direct, &stop);
    let id = dialer.store.identity().public().node_id().to_string();
    let kept = || dialer.store.pin(&pin.id).unwrap().unwrap();
    rig.until_online(&id, true);
    eventually(NO_CONNECT_ADDRESS, || has_connect(&kept()));

    assert_eq!(
        changed_connect(&rig, CONNECT_DISABLE_PATH).state,
        ConnectState::Off
    );
    eventually(CONNECT_ADDRESS_KEPT, || !has_connect(&kept()));
    assert_eq!(
        changed_connect(&rig, CONNECT_PATH).state,
        ConnectState::Online
    );
    eventually(NO_CONNECT_ADDRESS, || has_connect(&kept()));
    let Rig { hub, .. } = rig;
    let rig = Rig::around(hub.restart_with_access(relay.access()));

    rig.until_online(&id, true);
    stop.cancel();
    assert_eq!(node.block_on(linking).unwrap().unwrap(), HubEnd::Stopped);
    assert_eq!(*direct.kind(), AddressKind::Direct);
    let linked = kept();
    assert_eq!(linked.url, connect_link(&host));
    assert_eq!(linked.url_kind, AddressKind::Connect);
}

/// A node that reaches the hub only through connect keeps its link across a
/// rotation, hears the new address over it, and links through that address
/// once the hub comes back.
#[test]
fn a_node_paired_through_the_relay_follows_a_rotated_address() {
    let relay = LocalRelay::start();
    let rig = Rig::around(TestServer::start_with_access(relay.access()));
    let old = relay.online(&rig.hub);
    resolve(&old, relay.addr());
    let invitation = connect_invitation(&rig);
    let (node, state, stop) = (node_runtime(), private_dir(), CancellationToken::new());
    let (pin, dialer, linking) = pair_and_link(&node, state.path(), &invitation, &stop);
    let id = dialer.store.identity().public().node_id().to_string();
    let kept = || dialer.store.pin(&pin.id).unwrap().unwrap();
    rig.until_online(&id, true);

    let reply = rig.send(Method::POST, CONNECT_ROTATE_PATH, None);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let new = serde_json::from_str::<ConnectStatus>(&reply.body)
        .unwrap()
        .host
        .unwrap();
    resolve(&new, relay.addr());

    let followed = connect_link(&new);
    eventually(NEVER_TOLD, || {
        let connect: Vec<_> = kept()
            .addresses
            .into_iter()
            .filter(|address| address.kind == AddressKind::Connect)
            .map(|address| address.url)
            .collect();
        connect == [followed.clone()]
    });
    rig.until_online(&id, true);
    let Rig { hub, .. } = rig;
    let rig = Rig::around(hub.restart_with_access(relay.access()));
    rig.until_online(&id, true);
    eventually(NEVER_FOLLOWED, || kept().url == followed);
    stop.cancel();
    assert_eq!(node.block_on(linking).unwrap().unwrap(), HubEnd::Stopped);
}

/// A dialer for `node`, with `store`, that serves the hub what `node` holds
/// until `stop`.
fn serving(node: &TestNode, store: LinkStore, stop: CancellationToken) -> Arc<Dialer> {
    let (instance, served_node) = (node.instance.clone(), Arc::clone(&node.node));
    let (sessions, projects) = (Arc::clone(&node.sessions), Arc::clone(&node.projects));
    let node_key = node.id().parse().unwrap();
    Arc::new(Dialer {
        activity: Default::default(),
        hello: hello(
            store.identity().public(),
            instance.clone(),
            ProcessKind::Headless,
        ),
        store: Arc::new(store),
        policy: NodePolicy {
            roots: Arc::new(Roots::new(&[node.root().to_owned()]).unwrap()),
            allow_new_sessions: true,
            max_permission_mode: PermissionMode::Ask,
            services: LinkService::ALL.into(),
        }
        .into(),
        served: Box::new(move || Served {
            node: Arc::clone(&served_node),
            sessions: Arc::clone(&sessions),
            holder: Holder {
                instance: instance.clone(),
                kind: ProcessKind::Headless,
            },
            projects: Arc::clone(&projects),
            node_key,
            moves: Moves {
                instance: instance.clone(),
                tenures: Arc::default(),
                releases: None,
            },
            relayed: None,
        }),
        mail: None,
        memory: None,
        stop,
    })
}

/// Raises its flag once dropped, as when the test ends or fails.
struct Raised<'a>(&'a AtomicBool);

impl Drop for Raised<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Whether the node's agent answers `initialize` over `socket`.
fn initializes(rig: &Rig, socket: &mut Socket) -> bool {
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": INITIALIZE,
        "params": { "protocolVersion": PROTOCOL_VERSION },
    });
    rig.exchange(socket, request)
        .last()
        .is_some_and(|answer| answer["result"].is_object())
}

/// A node linked through the relay moves its link to the hub's direct
/// address once the hub lists one, making the new link before the hub
/// closes the old: the hub never marks the node's session offline, and a
/// page's socket to the node, which the old link carried, closes as a lost
/// link does and opens again over the new one.
#[test]
fn a_node_linked_through_the_relay_moves_to_a_direct_address() {
    let relay = LocalRelay::start();
    let rig = Rig::around(TestServer::start_with_access(Access {
        allowed_hosts: vec![Host::Domain(DIRECT_HOST.to_owned())],
        ..relay.access()
    }));
    let host = relay.online(&rig.hub);
    resolve(&host, relay.addr());
    let hub_addr = rig.hub.server.url().addr();
    resolve(DIRECT_HOST, hub_addr);
    let invitation = connect_invitation(&rig);
    let session = SessionId::generate();
    let node = TestNode::local(Agent::holding(session));
    let stop = CancellationToken::new();
    let store = LinkStore::open(node.root())
        .unwrap()
        .with_first_probe(Duration::ZERO);
    let pin = node
        .runtime
        .block_on(dial::pair(&store, &invitation, HUB_LABEL))
        .unwrap();
    let dialer = serving(&node, store, stop.clone());
    let linking = node.runtime.spawn(Arc::clone(&dialer).link(Hub::Paired {
        id: pin.id.clone(),
        label: pin.label.clone(),
    }));
    let (id, links) = (node.id(), Arc::clone(rig.hub.server.links().unwrap()));
    let offline = || {
        links
            .statuses()
            .into_iter()
            .find(|status| status.session == session && status.node == id)
            .map(|status| status.offline)
    };
    eventually(NEVER_HELD, || offline() == Some(false));
    let kept = || dialer.store.pin(&pin.id).unwrap().unwrap();
    let path = || dialer.activity.hubs()[0].path;
    assert_eq!(kept().url_kind, AddressKind::Connect);
    assert_eq!(path(), Some(LinkPath::Relay));
    let mut socket = rig.open_acp(&id);
    assert!(initializes(&rig, &mut socket), "{NOT_INITIALIZED}");
    let (moved, went_offline) = (AtomicBool::new(false), AtomicBool::new(false));

    thread::scope(|scope| {
        scope.spawn(|| {
            while !moved.load(Ordering::SeqCst) {
                went_offline.fetch_or(offline() != Some(false), Ordering::SeqCst);
                thread::yield_now();
            }
        });
        let _moved = Raised(&moved);
        let direct = format!("ws://{DIRECT_HOST}:{}{LINK_PATH}", hub_addr.port());
        links
            .set_addresses(&[Url::parse(&direct).unwrap()])
            .unwrap();
        eventually(NEVER_MOVED, || kept().url == direct);
        let closed = rig.close_code(&mut socket);
        let mut reopened = rig.open_acp(&id);
        assert_eq!(closed, Some(LINK_LOST), "{SOCKET_KEPT}");
        assert!(initializes(&rig, &mut reopened), "{NOT_INITIALIZED}");
    });

    assert!(!went_offline.load(Ordering::SeqCst), "{WENT_OFFLINE}");
    assert_eq!(kept().url_kind, AddressKind::Direct);
    eventually(NEVER_MOVED, || path() == Some(LinkPath::Direct));
    stop.cancel();
    assert_eq!(
        node.runtime.block_on(linking).unwrap().unwrap(),
        HubEnd::Stopped
    );
}

/// A node linked through the relay to a hub with `[connect] direct` moves
/// its link to the hub's direct endpoint, at the address the relay saw the
/// hub's tunnel arrive from, over QUIC. The hub never marks the node's
/// session offline, the node's agent answers over the new link, and the
/// node keeps dialing the connect address first, since the candidates live
/// only in memory.
#[test]
fn a_node_linked_through_the_relay_moves_to_the_hubs_direct_endpoint() {
    let relay = LocalRelay::start();
    let mut access = relay.access();
    access.connect.as_mut().unwrap().direct = true;
    let rig = Rig::around(TestServer::start_with_access(access));
    let host = relay.online(&rig.hub);
    resolve(&host, relay.addr());
    let invitation = connect_invitation(&rig);
    let session = SessionId::generate();
    let node = TestNode::local(Agent::holding(session));
    let stop = CancellationToken::new();
    let store = LinkStore::open(node.root())
        .unwrap()
        .with_first_probe(Duration::ZERO);
    let pin = node
        .runtime
        .block_on(dial::pair(&store, &invitation, HUB_LABEL))
        .unwrap();
    let dialer = serving(&node, store, stop.clone());
    let (id, links) = (node.id(), Arc::clone(rig.hub.server.links().unwrap()));
    let offline = || {
        links
            .statuses()
            .into_iter()
            .find(|status| status.session == session && status.node == id)
            .map(|status| status.offline)
    };
    let carried = || {
        dialer
            .activity
            .hubs()
            .first()
            .map(|hub| (hub.path, hub.transport))
    };
    let (moved, went_offline) = (AtomicBool::new(false), AtomicBool::new(false));

    let linking = thread::scope(|scope| {
        scope.spawn(|| {
            let mut held = false;
            while !moved.load(Ordering::SeqCst) {
                let now = offline();
                held |= now == Some(false);
                went_offline.fetch_or(held && now != Some(false), Ordering::SeqCst);
                thread::yield_now();
            }
        });
        let _moved = Raised(&moved);
        let linking = node.runtime.spawn(Arc::clone(&dialer).link(Hub::Paired {
            id: pin.id.clone(),
            label: pin.label.clone(),
        }));
        eventually(NEVER_MOVED_DIRECT, || {
            carried() == Some((Some(LinkPath::Direct), Some(LinkTransport::Quic)))
        });
        linking
    });

    assert!(!went_offline.load(Ordering::SeqCst), "{WENT_OFFLINE}");
    assert_eq!(offline(), Some(false), "{NEVER_HELD}");
    let mut socket = rig.open_acp(&id);
    assert!(initializes(&rig, &mut socket), "{NOT_INITIALIZED}");
    let kept = dialer.store.pin(&pin.id).unwrap().unwrap();
    assert_eq!(kept.url, connect_link(&host));
    assert_eq!(kept.url_kind, AddressKind::Connect);
    stop.cancel();
    assert_eq!(
        node.runtime.block_on(linking).unwrap().unwrap(),
        HubEnd::Stopped
    );
}

/// A node linked over QUIC through the relay to a hub with `[connect]
/// direct` whose endpoint sits behind a NAT that filters, so it drops a
/// direct dial it did not ask for: behind `nat`, and with UDP to the relay
/// blocked when `udp_blocked`, the node either punches through both NATs
/// and moves its link to the hub's direct endpoint, which counts it as
/// punched, or stays on the relay once a whole probe failed.
#[test_case(Nat::Filtering, false, LinkPath::Direct, LinkTransport::Quic, RoutePath::Direct, Some(DirectVia::Punched) ; "punches_through_a_filtering_nat")]
#[test_case(Nat::Symmetric, false, LinkPath::Relay, LinkTransport::Quic, RoutePath::Relay, None ; "stays_relayed_behind_a_symmetric_nat")]
#[test_case(Nat::Filtering, true, LinkPath::Relay, LinkTransport::Tcp, RoutePath::Relay, None ; "stays_relayed_with_udp_blocked")]
fn a_node_behind_a_nat_punches_through_to_the_hubs_direct_endpoint(
    nat: Nat,
    udp_blocked: bool,
    path: LinkPath,
    transport: LinkTransport,
    route_path: RoutePath,
    via: Option<DirectVia>,
) {
    let relay = LocalRelay::start();
    let mut access = relay.access();
    access.connect.as_mut().unwrap().direct = true;
    access.connect_network.as_mut().unwrap().direct_nat = Some(Nat::Filtering);
    let rig = Rig::around(TestServer::start_with_access(access));
    let host = relay.online_over_http3(&rig.hub);
    let gate =
        udp_blocked.then(|| relay.block_on(UdpGate::start(relay.relay().udp_addr(), Gate::Closed)));
    resolve(&host, relay.addr());
    resolve_udp(
        &host,
        gate.as_ref()
            .map_or_else(|| relay.relay().udp_addr(), |gate| gate.address),
    );
    let invitation = connect_invitation(&rig);
    let node = TestNode::local(Agent::holding(SessionId::generate()));
    let stop = CancellationToken::new();
    let store = LinkStore::open(node.root())
        .unwrap()
        .with_first_probe(Duration::ZERO)
        .behind(nat);
    let pin = node
        .runtime
        .block_on(dial::pair(&store, &invitation, HUB_LABEL))
        .unwrap();
    let dialer = serving(&node, store, stop.clone());
    let linking = node.runtime.spawn(Arc::clone(&dialer).link(Hub::Paired {
        id: pin.id.clone(),
        label: pin.label.clone(),
    }));
    let (id, links) = (node.id(), Arc::clone(rig.hub.server.links().unwrap()));
    let carried = || {
        dialer
            .activity
            .hubs()
            .first()
            .map(|hub| (hub.path, hub.transport))
    };
    let route = || {
        rig.hub
            .block_on(links.views())
            .unwrap()
            .into_iter()
            .find(|view| view.id == id)
            .and_then(|view| view.instances.first()?.route.clone())
            .map(|route| (route.path, route.direct_via))
    };

    if path == LinkPath::Relay {
        eventually(NEVER_PROBED, || *dialer.store.failed_probes().borrow() > 0);
    }

    eventually(NOT_CARRIED, || {
        carried() == Some((Some(path), Some(transport)))
    });
    eventually(NOT_ROUTED, || route() == Some((route_path, via)));
    stop.cancel();
    assert_eq!(
        node.runtime.block_on(linking).unwrap().unwrap(),
        HubEnd::Stopped
    );
}

/// A node about to ask a hub with `[connect] direct` for a punch round
/// gathers for that round through the relay in each address family the
/// relay's name resolves to: the hub keeps, for that round alone, where the
/// relay saw the node's link socket, and a family where nothing answers
/// counts as unreached.
#[test_case(false ; "in_one_family")]
#[test_case(true ; "past_a_family_where_nothing_answers")]
fn a_node_gathers_for_its_round_in_each_family_the_relay_answers_in(silent_ipv6: bool) {
    let relay = LocalRelay::start();
    let mut access = relay.access();
    access.connect.as_mut().unwrap().direct = true;
    let hub = TestServer::start_with_access(access);
    let host = relay.online_over_http3(&hub);
    relay.until(&hub, NEVER_PUBLISHED, |status| {
        status
            .direct_candidates
            .iter()
            .any(|candidate| candidate.via == DirectVia::Public)
    });
    let silent = UdpSocket::bind((Ipv6Addr::LOCALHOST, ANY_PORT)).unwrap();
    let mut answering = vec![relay.relay().udp_addr()];
    if silent_ipv6 {
        answering.push(silent.local_addr().unwrap());
    }
    resolve_udp_to(&host, &answering);
    let node = node_runtime();
    let endpoint = node.block_on(async { LinkEndpoint::open() }).unwrap();
    let relay_url = Url::parse(&connect_link(&host)).unwrap();

    let reached = node.block_on(quic::gather(&relay_url, GATHERED_ROUND, &endpoint));

    let port = endpoint.endpoint.local_addr().unwrap().port();
    let seen = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let round_gathers = &hub.server.links().unwrap().punches().round_gathers;
    assert!(
        round_gathers
            .take(&(GATHERED_ROUND + 1), Instant::now())
            .is_empty()
    );
    assert_eq!(round_gathers.take(&GATHERED_ROUND, Instant::now()), [seen]);
    assert_eq!(reached, Families::of([seen]));
}

/// A node linked over TCP to the hub's direct address on loopback, which it
/// counts as its LAN, dials the hub's direct endpoint over QUIC once the
/// hub names a LAN candidate at the same IP. When the endpoint `answers`
/// there, the link moves to QUIC, and a page's socket to the node closes as
/// a lost link does and opens again over the new link. When nothing
/// answers there, the link stays on TCP. Either way the node keeps dialing
/// the address it paired at first.
#[test_case(true ; "moves_to_quic")]
#[test_case(false ; "stays_on_tcp_when_quic_fails")]
fn a_node_linked_over_tcp_on_its_lan_moves_to_quic_at_the_hubs_nearby_candidate(answers: bool) {
    let relay = LocalRelay::start();
    let mut access = relay.access();
    access.connect.as_mut().unwrap().direct = true;
    let rig = Rig::around(TestServer::start_with_access(access));
    let host = relay.online(&rig.hub);
    resolve(&host, relay.addr());
    let published = relay.until(&rig.hub, NEVER_PUBLISHED, |status| {
        !status.direct_candidates.is_empty()
    });
    let endpoint = published
        .direct_candidates
        .iter()
        .find(|candidate| candidate.via == DirectVia::Public)
        .expect(NO_PUBLIC_CANDIDATE)
        .address;
    let silent = UdpSocket::bind((endpoint.ip(), ANY_PORT)).unwrap();
    let nearby = if answers {
        endpoint
    } else {
        silent.local_addr().unwrap()
    };
    let invitation = Invitation::parse(&rig.invite()).unwrap();
    let session = SessionId::generate();
    let node = TestNode::local(Agent::holding(session));
    let stop = CancellationToken::new();
    let store = LinkStore::open(node.root())
        .unwrap()
        .with_first_probe(Duration::ZERO);
    let pin = node
        .runtime
        .block_on(dial::pair(&store, &invitation, HUB_LABEL))
        .unwrap();
    let dialer = serving(&node, store, stop.clone());
    let linking = node.runtime.spawn(Arc::clone(&dialer).link(Hub::Paired {
        id: pin.id.clone(),
        label: pin.label.clone(),
    }));
    let (id, links) = (node.id(), Arc::clone(rig.hub.server.links().unwrap()));
    let held = || {
        links
            .statuses()
            .into_iter()
            .any(|status| status.session == session && status.node == id && !status.offline)
    };
    let kept = || dialer.store.pin(&pin.id).unwrap().unwrap();
    let carried = || {
        dialer
            .activity
            .hubs()
            .first()
            .map(|hub| (hub.path, hub.transport))
    };
    let routed = || {
        rig.hub
            .block_on(links.views())
            .unwrap()
            .into_iter()
            .find(|view| view.id == id)
            .and_then(|view| view.instances.first()?.route.clone())
            .map(|route| route.transport)
    };
    eventually(NEVER_LINKED_NEARBY, || {
        carried() == Some((Some(LinkPath::Lan), None))
    });
    eventually(NO_CONNECT_ADDRESS, || has_connect(&kept()));
    eventually(NEVER_HELD, held);
    let mut socket = rig.open_acp(&id);
    assert!(initializes(&rig, &mut socket), "{NOT_INITIALIZED}");

    links.direct_candidates().send_modify(|candidates| {
        candidates.push(DirectCandidate {
            address: nearby,
            via: DirectVia::Lan,
        });
    });

    if answers {
        eventually(NEVER_MOVED_NEARBY, || {
            carried() == Some((Some(LinkPath::Lan), Some(LinkTransport::Quic)))
        });
        let closed = rig.close_code(&mut socket);
        let mut reopened = rig.open_acp(&id);
        assert_eq!(closed, Some(LINK_LOST), "{SOCKET_KEPT}");
        assert!(initializes(&rig, &mut reopened), "{NOT_INITIALIZED}");
        eventually(NOT_ROUTED, || routed() == Some(RouteTransport::Quic));
    } else {
        eventually(NEVER_PROBED, || *dialer.store.failed_probes().borrow() > 0);
        assert_eq!(carried(), Some((Some(LinkPath::Lan), None)), "{LEFT_TCP}");
        assert_eq!(routed(), Some(RouteTransport::Tcp), "{LEFT_TCP}");
        assert!(initializes(&rig, &mut socket), "{NOT_INITIALIZED}");
    }
    assert_eq!(kept().url, pin.url);
    stop.cancel();
    assert_eq!(
        node.runtime.block_on(linking).unwrap().unwrap(),
        HubEnd::Stopped
    );
}

/// A node linked with a hub that `relay` certified, and the hub's host.
fn linked_behind(relay: &LocalRelay) -> (Linked, String) {
    let rig = Rig::around(TestServer::start_with_access(relay.access()));
    let host = relay.certified(&rig.hub);
    (Linked::around(rig, TestNode::local(Arc::default())), host)
}

/// The hub carries an HTTP/2 opening to a linked node as the `CONNECT` it
/// was, so the node refuses it as the hub's own node does.
#[test_case(TERMINALS_PATH, WEBSOCKET, StatusCode::METHOD_NOT_ALLOWED ; "connect_to_an_ordinary_route")]
#[test_case(TERMINAL_CONNECT_PATH, OTHER_PROTOCOL, StatusCode::BAD_REQUEST ; "another_protocol")]
fn a_linked_node_refuses_http2_openings_as_the_hubs_own_node_does(
    path: &str,
    protocol: &'static str,
    expected: StatusCode,
) {
    let relay = LocalRelay::start();
    let (linked, host) = linked_behind(&relay);
    let mut browser = relay.http2(&host);
    let path = path.replace(ID_PLACEHOLDER, ANY_TERMINAL);
    let mut answer = |at: &str| {
        let mut request = opening(
            &host,
            at,
            TERMINAL_PROTOCOL,
            WRONG_TICKET,
            WEBSOCKET_VERSION,
        );
        request
            .extensions_mut()
            .insert(Protocol::from_static(protocol));
        request.headers_mut().insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("{BEARER}{}", linked.rig.token)).unwrap(),
        );
        relay.exchange(&mut browser, request).status()
    };

    assert_eq!(answer(&self_path(&path)), expected);
    assert_eq!(answer(&linked.path(&path)), expected);
}

#[cfg(unix)]
#[test]
fn a_linked_node_terminal_streams_over_an_http2_socket() {
    let relay = LocalRelay::start();
    let (linked, host) = linked_behind(&relay);
    let mut browser = relay.http2(&host);
    let (path, ticket) = linked.echoing_terminal();

    let opened = relay.exchange(
        &mut browser,
        opening(&host, &path, TERMINAL_PROTOCOL, &ticket, WEBSOCKET_VERSION),
    );

    assert_eq!(opened.status(), StatusCode::OK);
    assert_eq!(opened.headers()[SEC_WEBSOCKET_PROTOCOL], TERMINAL_PROTOCOL);
    let echoed = relay.block_on(async {
        let upgraded = hyper::upgrade::on(opened).await.unwrap();
        let mut socket =
            WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Client, None).await;
        echoes(&mut socket).await
    });
    assert!(echoed, "{NEVER_ECHOED}");
}
