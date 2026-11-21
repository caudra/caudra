//! Links through `caudra connect`: a node pairs and links with a hub over
//! the relay at the hub's device name, which no DNS knows here, so the
//! node's dials to that name reach the in-process relay instead.

use std::path::Path;
use std::sync::Arc;

use caudra_link::testing::resolve;
use caudra_link::{AddressKind, HubPin, Invitation, LinkError};
use http::header::{AUTHORIZATION, SEC_WEBSOCKET_PROTOCOL};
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

use super::{
    HUB_LABEL, ID_PLACEHOLDER, Linked, NODE_THREADS, Rig, TestNode, URLS_FIELD, dialer, eventually,
};
#[cfg(unix)]
use super::{NEVER_ECHOED, echoes};
use crate::connect::relay_tests::{
    LocalRelay, WEBSOCKET_VERSION, WRONG_TICKET, https_url, opening,
};
use crate::connect::{
    CONNECT_DISABLE_PATH, CONNECT_PATH, CONNECT_ROTATE_PATH, ConnectState, ConnectStatus,
};
use crate::link::LINK_PATH;
use crate::link::api::INVITATIONS_PATH;
use crate::link::dial::{self, Dialer, Hub, HubEnd, LinkStore};
use crate::link::registry::node_id;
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

    let id = node_id(dialer.store.identity().public());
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
    let id = node_id(dialer.store.identity().public());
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
    let id = node_id(dialer.store.identity().public());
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
