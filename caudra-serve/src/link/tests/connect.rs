//! Links through `caudra connect`: a node pairs and links with a hub over
//! the relay at the hub's device name, which no DNS knows here, so the
//! node's dials to that name reach the in-process relay instead.

use std::path::Path;
use std::sync::Arc;

use caudra_link::testing::resolve;
use caudra_link::{AddressKind, HubPin, Invitation, LinkError};
use http::{Method, StatusCode};
use serde_json::Value;
use tokio::runtime::{Builder, Runtime};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::{HUB_LABEL, NODE_THREADS, Rig, URLS_FIELD, dialer, eventually};
use crate::connect::relay_tests::{LocalRelay, https_url};
use crate::connect::{CONNECT_DISABLE_PATH, CONNECT_PATH, ConnectState, ConnectStatus};
use crate::link::LINK_PATH;
use crate::link::api::INVITATIONS_PATH;
use crate::link::dial::{self, Dialer, Hub, HubEnd, LinkStore};
use crate::link::registry::node_id;
use crate::test_server::{PAGE_PATH, TestServer, private_dir};

const SECURE_WEBSOCKET_SCHEME: &str = "wss://";
const NO_CONNECT_INVITATION: &str = "the invitation offered no connect URL";
const SELF_SIGNED_TRUSTED: &str = "a browser trusted the self-signed certificate";
const NO_CONNECT_ADDRESS: &str = "the node never kept the hub's connect address";
const CONNECT_ADDRESS_KEPT: &str = "the node kept the connect address the hub withdrew";

type Linking = JoinHandle<Result<HubEnd, LinkError>>;

fn node_runtime() -> Runtime {
    Builder::new_multi_thread()
        .worker_threads(NODE_THREADS)
        .enable_all()
        .build()
        .unwrap()
}

/// What a fresh invitation offers, the connect link among them.
fn invitations(rig: &Rig) -> Vec<Invitation> {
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
    let reply = rig.send(Method::POST, path, None);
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
    let invitation = invitations(&rig)
        .into_iter()
        .find(|invitation| *invitation.kind() == AddressKind::Connect)
        .expect(NO_CONNECT_INVITATION);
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
