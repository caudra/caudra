//! Links to a connect address over QUIC through the in-process relay: the
//! race against TCP, the order the last proven link sets, the fallback to
//! TCP when a handshake fails over QUIC, the deadline of a try, and a link
//! that outlives a move of the node's address.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

#[cfg(unix)]
use caudra_h3::client_socket;
use caudra_link::testing::resolve;
use caudra_link::{AddressKind, CloseCode, Invitation, LinkError};
use http::{Method, StatusCode};
use test_case::test_case;
use tokio::net::{TcpListener, UdpSocket as TokioUdpSocket};
use tokio::runtime::{Builder, Runtime};
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;
use url::Url;

use super::connect::{connect_invitation, invitations, node_runtime};
use super::{HUB_LABEL, PROBED_PATH, Rig, dialer};
#[cfg(unix)]
use super::{Linked, NEVER_ECHOED, TestNode, echoed, echoes};
#[cfg(unix)]
use crate::acp_socket::TICKET_PROTOCOL_PREFIX;
use crate::connect::relay_tests::LocalRelay;
use crate::http3::udp_gate::{Gate, UdpGate};
use crate::link::api::accepted;
use crate::link::dial::{self, Hub, HubEnd, LinkStore};
#[cfg(unix)]
use crate::link::quic;
use crate::link::quic::testing::{
    CONNECT_SETTINGS, PLAIN_SETTINGS, WINDOW, hollow, resolve_udp, scripted_hub,
};
use crate::link::quic::{Lead, LinkTransport};
use crate::node::NODES_PREFIX;
#[cfg(unix)]
use crate::terminal::TERMINAL_PROTOCOL;
use crate::test_server::{TestServer, private_dir};

/// Longer than any dial lasts, so the transport that starts second in a
/// race starts only once the first failed.
const NEVER: Duration = Duration::from_secs(3600);
/// How long a test lets one try at an address last.
const CONNECT_DEADLINE: Duration = Duration::from_secs(5);
/// The tries a pairing that links nothing makes: raced, QUIC alone, TCP alone.
const PAIRING_TRIES: u32 = 3;
const SILENT_HOST: &str = "silent-hub.test";
const CONNECT_VIA: &str = "&via=connect";
/// The one QUIC dial pairing makes before a try falls back to TCP.
const PAIRING_DIALS_OVER_QUIC: usize = 1;
/// How long a hub gets to complete a pairing's handshake once the node
/// paired: short of the handshake's deadline, which ends one never
/// completed.
const PAIRING_ACCEPTED_WITHIN: Duration = Duration::from_secs(5);
#[cfg(unix)]
const MOVED: &str = "typed after the move";

/// A hub behind `relay` that takes QUIC, the connect invitation it offers,
/// and a gate set to `gate` that the node's QUIC reaches the relay through.
fn quic_hub(relay: &LocalRelay, gate: Gate) -> (Rig, Invitation, UdpGate) {
    let rig = Rig::around(TestServer::start_with_access(relay.access()));
    let host = relay.online_over_http3(&rig.hub);
    let gate = relay.block_on(UdpGate::start(relay.relay().udp_addr(), gate));
    resolve(&host, relay.addr());
    resolve_udp(&host, gate.address);
    let invitation = connect_invitation(&rig);
    (rig, invitation, gate)
}

/// The transport that carried a link, and the one the node's next dial to
/// the same address starts with.
#[derive(Debug, PartialEq, Eq)]
struct Carried {
    link: Option<LinkTransport>,
    next: Option<Lead>,
}

/// Pairs a node whose store `prepare` sets up with the hub of `rig` over
/// `invitation`, on one thread as a headless node pairs, where nothing
/// sends what a socket dropped unclosed still holds, shows `paired` its
/// store, then links it: what carried the link once a request reached the
/// node through it.
fn linked_over(
    rig: &Rig,
    invitation: &Invitation,
    prepare: impl FnOnce(LinkStore) -> LinkStore,
    paired: impl FnOnce(&LinkStore),
) -> Carried {
    let (node, state, stop) = (node_runtime(), private_dir(), CancellationToken::new());
    let store = prepare(LinkStore::open(state.path()).unwrap());
    let pin = Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(dial::pair(&store, invitation, HUB_LABEL))
        .unwrap();
    paired(&store);
    let dialer = dialer(store, state.path(), stop.clone());
    let linking = node.spawn(Arc::clone(&dialer).link(Hub::Paired {
        id: pin.id,
        label: pin.label,
    }));
    let id = dialer.store.identity().public().node_id().to_string();
    rig.until_online(&id, true);

    let probed = rig.send(
        Method::GET,
        &format!("{NODES_PREFIX}{id}{PROBED_PATH}"),
        None,
    );

    assert_eq!(probed.status, StatusCode::NO_CONTENT, "{}", probed.body);
    let carried = Carried {
        link: dialer.activity.hubs()[0].transport,
        next: dialer
            .store
            .races()
            .lead(invitation.dial_address().as_str()),
    };
    stop.cancel();
    assert_eq!(node.block_on(linking).unwrap().unwrap(), HubEnd::Stopped);
    carried
}

/// Serves every QUIC dial to the host of `invitation` from a hub that
/// sends `control` and opens no socket a handshake gets through, one that
/// ends at once if `ends`, until the runtime it answers goes, and how many
/// QUIC dials reached it.
fn hollow_hub(
    invitation: &Invitation,
    control: &'static [u8],
    ends: bool,
) -> (Runtime, Arc<AtomicUsize>) {
    let runtime = node_runtime();
    let host = invitation.dial_address().host_str().unwrap();
    let hub = runtime.block_on(async { scripted_hub(host, WINDOW) });
    let dialed = Arc::new(AtomicUsize::new(0));
    runtime.spawn(hollow(hub, control, ends, Arc::clone(&dialed)));
    (runtime, dialed)
}

/// Over open UDP QUIC wins, given all the time it needs. Over blocked UDP
/// TCP joins once QUIC had its usual head start, and wins. Either way the
/// hub completes the pairing's handshake, whose last record the node sends
/// just before it ends the pairing's socket, and the node's next dial
/// starts with the winner.
#[test_case(Gate::Open, Some(NEVER), LinkTransport::Quic, Lead::Quic ; "over_quic")]
#[test_case(Gate::Closed, None, LinkTransport::Tcp, Lead::Tcp ; "over_tcp_with_udp_blocked")]
fn a_node_links_to_a_connect_address_over_quic_unless_udp_is_blocked(
    gate: Gate,
    head_start: Option<Duration>,
    expected: LinkTransport,
    lead: Lead,
) {
    let relay = LocalRelay::start();
    let (rig, invitation, _gate) = quic_hub(&relay, gate);
    let mut pairing_accepted = false;

    let carried = linked_over(
        &rig,
        &invitation,
        |store| match head_start {
            Some(head_start) => store.with_quic_head_start(head_start),
            None => store,
        },
        |store| {
            pairing_accepted = accepted::within(
                &store.identity().public().node_id().to_string(),
                PAIRING_ACCEPTED_WITHIN,
            );
        },
    );

    assert!(pairing_accepted);
    assert_eq!(
        carried,
        Carried {
            link: Some(expected),
            next: Some(lead),
        }
    );
}

/// A node pairs over TCP once its QUIC fails against a hub that leaves
/// extended CONNECT off, and so dials TCP first: it links even once its
/// QUIC goes where it never connects, though QUIC dials alone for as long
/// as any dial lasts.
#[test]
fn tcp_dials_first_once_it_won_the_last_race() {
    let relay = LocalRelay::start();
    let (rig, invitation, gate) = quic_hub(&relay, Gate::Closed);
    let _hollow = hollow_hub(&invitation, PLAIN_SETTINGS, true);
    let host = invitation.dial_address().host_str().unwrap();

    let carried = linked_over(
        &rig,
        &invitation,
        |store| store.with_quic_head_start(NEVER),
        |_| resolve_udp(host, gate.address),
    );

    assert_eq!(
        carried,
        Carried {
            link: Some(LinkTransport::Tcp),
            next: Some(Lead::Tcp),
        }
    );
}

/// QUIC opens a socket, but no handshake gets through it, as the socket
/// ends or stays silent past its share of what the deadline has left. The
/// same try links over TCP within the deadline, and TCP leads every try
/// after with QUIC's head start, so QUIC gets no chance to hold up a link
/// again.
#[test_case(true ; "ending_at_once")]
#[test_case(false ; "stalling")]
fn a_handshake_that_fails_over_quic_links_over_tcp_in_the_same_try(ends: bool) {
    let relay = LocalRelay::start();
    let (rig, invitation, _gate) = quic_hub(&relay, Gate::Open);
    let (_hollow, dialed) = hollow_hub(&invitation, CONNECT_SETTINGS, ends);
    let mut after_pairing = None;

    let carried = linked_over(
        &rig,
        &invitation,
        |store| {
            store
                .with_quic_head_start(NEVER)
                .with_connect_deadline(CONNECT_DEADLINE)
        },
        |store| after_pairing = store.races().lead(invitation.dial_address().as_str()),
    );

    assert_eq!(after_pairing, Some(Lead::TcpAhead));
    assert_eq!(
        carried,
        Carried {
            link: Some(LinkTransport::Tcp),
            next: Some(Lead::TcpAhead),
        }
    );
    assert_eq!(dialed.load(Ordering::SeqCst), PAIRING_DIALS_OVER_QUIC);
}

/// A link over a direct address tells no transport: only connect addresses
/// race QUIC against TCP.
#[test]
fn only_a_link_to_a_connect_address_tells_its_transport() {
    let relay = LocalRelay::start();
    let (rig, _invitation, _gate) = quic_hub(&relay, Gate::Open);
    let direct = invitations(&rig)
        .into_iter()
        .find(|invitation| *invitation.kind() == AddressKind::Direct)
        .unwrap();

    let carried = linked_over(&rig, &direct, |store| store, |_| {});

    assert_eq!(
        carried,
        Carried {
            link: None,
            next: None,
        }
    );
}

/// Pairing over a connect address whose QUIC and TCP both reach something
/// that never answers ends at the deadline of the last of its three tries:
/// raced, QUIC alone, then TCP alone.
#[tokio::test(start_paused = true)]
async fn pairing_that_neither_transport_completes_ends_at_the_deadline() {
    let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let udp = TokioUdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    resolve(SILENT_HOST, tcp.local_addr().unwrap());
    resolve_udp(SILENT_HOST, udp.local_addr().unwrap());
    let state = private_dir();
    let store = LinkStore::open(state.path())
        .unwrap()
        .with_connect_deadline(CONNECT_DEADLINE);
    let direct = Invitation::generate(
        Url::parse(&format!("https://{SILENT_HOST}")).unwrap(),
        store.identity().public().fingerprint(),
    )
    .unwrap();
    let invitation = Invitation::parse(&format!("{}{CONNECT_VIA}", direct.pairing_url())).unwrap();
    let started = Instant::now();

    let paired = time::timeout(NEVER, dial::pair(&store, &invitation, HUB_LABEL)).await;

    assert!(matches!(
        paired,
        Ok(Err(LinkError::Closed(CloseCode::LinkLost)))
    ));
    assert_eq!(started.elapsed(), CONNECT_DEADLINE * PAIRING_TRIES);
}

/// A terminal streams to the hub over a link through QUIC, and goes on
/// streaming once the node sends from another address, as a phone that
/// moves networks does, on the same link and socket.
#[cfg(unix)]
#[test]
fn a_terminal_over_a_quic_link_outlives_a_move_of_the_node() {
    let relay = LocalRelay::start();
    let (rig, invitation, _gate) = quic_hub(&relay, Gate::Open);
    let node = TestNode::local(Arc::default());
    let (open, endpoint) = node
        .runtime
        .block_on(async {
            let (frames, endpoint) = quic::dial(
                invitation.dial_address(),
                &quic::QuicHandshake::default(),
                quic::LinkEndpoint::open()?,
            )
            .await?;
            Ok::<_, LinkError>((node.pair_over(frames, &invitation).await?, endpoint))
        })
        .unwrap();
    let id = node.id();
    rig.until_online(&id, true);
    let linked = Linked {
        rig,
        node,
        open,
        id,
    };
    let (path, ticket) = linked.echoing_terminal();
    let mut socket = linked.rig.open_socket(
        &path,
        &format!("{TERMINAL_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{ticket}"),
    );
    assert!(
        linked.rig.hub.block_on(echoes(&mut socket)),
        "{NEVER_ECHOED}"
    );

    let moved = client_socket().unwrap();
    let moved_to = moved.local_addr().unwrap();
    {
        let _entered = linked.node.runtime.enter();
        endpoint.endpoint.rebind(moved).unwrap();
    }

    let echoed = linked.rig.hub.block_on(echoed(&mut socket, MOVED));
    assert!(echoed, "{NEVER_ECHOED}");
    assert_eq!(endpoint.endpoint.local_addr().unwrap(), moved_to);
    assert!(!linked.open.driven.is_finished());
}
