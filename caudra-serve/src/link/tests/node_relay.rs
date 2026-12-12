//! What a `caudra node` relays for the TUIs of its state, each piece over
//! links of its own: their mail, only to the hub that holds it and only so
//! many channels at once, and what the hub that manages the machine lends,
//! each answer to the TUI that asked and each withdrawal to every TUI or
//! its link.

use std::sync::Arc;

use caudra_link::control::{
    CONTROL_LANE_BYTES, Counter, LeaseOutcome, LeaseResource, Message, ProcessKind,
};
use caudra_link::identity::{Locator, random_id};
use caudra_link::testing::verified_local;
use caudra_link::transport::memory_pair;
use caudra_link::{
    Acceptor, AddressKind, Channel, ChannelKind, CloseCode, Driver, HubPin, HubTrust, Link,
    LinkError, LinkOptions, Management, NodeIdentity, OpenHeader, Session, TrustState,
};
use tempfile::TempDir;
use test_case::test_case;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use tokio::time;

use super::WAIT;
use crate::link::dial::Hub;
use crate::link::hello;
use crate::link::hub_leases::HubLeases;
use crate::link::lending_relay::LendingRelay;
use crate::link::mail::NodeMail;
use crate::link::tui_links::{MAX_MAIL_CHANNELS_PER_TUI, StateKeyOnly, relay_mail};
use crate::manage::Managers;
use crate::test_server::private_dir;

const HELD: &str = "held";
const HELD_ID: &str = "held-id";
const OTHER: &str = "other";
const SHADOW: &str = "shadow";
const REQUEST: &str = "request";
const CONTROLLER: &str = "controller";
const PROVIDER: &str = "anthropic";
const PROVIDER_ACCOUNT: &str = "work";
const FIRST_REFUSAL: &str = "first";
const SECOND_REFUSAL: &str = "second";
const PIN_URL: &str = "https://localhost/link";
const NEVER_OPENED: &str = "the hub never heard the relayed mail channel";
const NEVER_ANSWERED: &str = "the TUI never heard the hub's answer";
const NEVER_ASKED: &str = "the hub never heard the TUI's lease request";
const NEVER_CLOSED: &str = "the node kept the link of a TUI that missed a withdrawal";
const NEVER_FULL: &str = "the TUI's control queue never filled";

type Admit = fn(&OpenHeader) -> Result<(), LinkError>;

fn refuse_all(_: &OpenHeader) -> Result<(), LinkError> {
    Err(LinkError::Closed(CloseCode::PolicyDenied))
}

fn admit_all(_: &OpenHeader) -> Result<(), LinkError> {
    Ok(())
}

/// The two ends of a link over memory with one state's key, before either
/// runs: `near`, which takes no channel, and `far`, which admits those
/// `admit` lets through, each with its driver.
async fn unstarted(admit: Admit) -> [(Link, Driver); 2] {
    let state = private_dir();
    let root = state.path().canonicalize().unwrap();
    let identity = NodeIdentity::load_or_create(&root).unwrap();
    let acceptor = Acceptor::new(NodeIdentity::load_or_create(&root).unwrap(), StateKeyOnly);
    let (near_frames, far_frames) = memory_pair();
    let (near, far) = futures_util::try_join!(
        Session::local(verified_local(near_frames), &identity, true),
        acceptor.accept_local(verified_local(far_frames), true),
    )
    .unwrap();
    let start = |session, admit: Admit| {
        Link::start(
            session,
            LinkOptions {
                addresses: Vec::new(),
                hello: hello(
                    identity.public(),
                    random_id().unwrap(),
                    ProcessKind::Headless,
                ),
                link_epoch: Counter(1),
                authorize: Arc::new(admit),
            },
        )
        .unwrap()
    };
    [start(near, refuse_all), start(far, admit)]
}

/// [`unstarted`] with both ends running.
async fn linked(admit: Admit) -> (Link, Link) {
    let [(near, near_driver), (far, far_driver)] = unstarted(admit).await;
    tokio::spawn(near_driver);
    tokio::spawn(far_driver);
    near.ready().await.unwrap();
    far.ready().await.unwrap();
    (near, far)
}

fn paired(name: &str) -> Hub {
    Hub::Paired {
        id: format!("{name}-id"),
        label: name.to_owned(),
    }
}

/// A node that sends its mail to hub [`HELD`] beside [`OTHER`] and
/// [`SHADOW`], whose id is [`HELD`]'s label, and the hub's end of its link
/// there, which takes every channel and holds each open until the test
/// ends.
struct MailNode {
    mail: Arc<NodeMail>,
    up: Link,
    opened: flume::Receiver<OpenHeader>,
    _hub: JoinHandle<()>,
}

impl MailNode {
    async fn start() -> Self {
        let mail = Arc::new(NodeMail::new(
            None,
            Some(HELD_ID.to_owned()),
            Handle::current(),
        ));
        mail.choose(&[
            paired(HELD),
            paired(OTHER),
            Hub::Paired {
                id: HELD.to_owned(),
                label: SHADOW.to_owned(),
            },
        ]);
        let (up, hub_end) = linked(admit_all).await;
        let (opening, opened) = flume::unbounded();
        let hub = tokio::spawn(async move {
            let mut held: Vec<Channel> = Vec::new();
            while let Ok((header, responder)) = hub_end.accept().await {
                held.push(responder.accept().await.unwrap());
                let _ = opening.send(header);
            }
        });
        Self {
            mail,
            up,
            opened,
            _hub: hub,
        }
    }

    /// Runs `relaying` while the node's mail goes over the link to
    /// [`HELD`].
    async fn holding<T>(&self, relaying: impl AsyncFnOnce() -> T) -> T {
        let _turn = self
            .mail
            .open(&paired(HELD), &self.up, CONTROLLER.to_owned());
        relaying().await
    }
}

fn mail_header(mail_hub: Option<&str>) -> OpenHeader {
    OpenHeader {
        session: mail_hub.map(str::to_owned),
        ..OpenHeader::new(ChannelKind::Mail, REQUEST.to_owned(), CONTROLLER.to_owned())
    }
}

#[test_case(Some(HELD_ID), true ; "the_hub_that_holds_the_mail")]
#[test_case(None, true ; "no_hub")]
#[test_case(Some(OTHER), false ; "another_hub")]
#[test_case(Some(HELD), false ; "a_hub_whose_id_the_holder_has_as_its_label")]
#[tokio::test(flavor = "multi_thread")]
async fn a_node_relays_a_tuis_mail_only_to_the_hub_it_names(named: Option<&str>, relayed: bool) {
    let node = MailNode::start().await;
    let (tui, node_end) = linked(admit_all).await;
    let mail = Arc::clone(&node.mail);
    let bridging = tokio::spawn(async move {
        let (header, responder) = node_end.accept().await.unwrap();
        mail.bridge(header, responder, node_end.control()).await;
    });

    let opened = node
        .holding(async || {
            let opened = time::timeout(WAIT, tui.open(mail_header(named)))
                .await
                .expect(NEVER_OPENED);
            let reached = if relayed {
                time::timeout(WAIT, node.opened.recv_async())
                    .await
                    .expect(NEVER_OPENED)
                    .ok()
            } else {
                None
            };
            (
                opened.map(drop).map_err(|error| error.close_code()),
                reached,
            )
        })
        .await;
    bridging.abort();

    let expected = if relayed {
        Ok(())
    } else {
        Err(CloseCode::PolicyDenied)
    };
    assert_eq!(opened.0, expected);
    assert_eq!(
        opened.1.map(|header| header.session),
        relayed.then_some(None)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_refuses_a_tui_more_mail_channels_than_it_relays_for_one() {
    let node = MailNode::start().await;
    let (tui, node_end) = linked(admit_all).await;
    let mail = Arc::clone(&node.mail);
    let relaying = tokio::spawn(async move { relay_mail(&mail, &node_end).await });

    let opened = node
        .holding(async || {
            let mut opened = Vec::new();
            for _ in 0..=MAX_MAIL_CHANNELS_PER_TUI {
                let open = time::timeout(WAIT, tui.open(mail_header(None)))
                    .await
                    .expect(NEVER_OPENED);
                opened.push(open.map_err(|error| error.close_code()));
            }
            opened
        })
        .await;
    relaying.abort();

    let (kept, refused) = opened.split_at(MAX_MAIL_CHANNELS_PER_TUI);
    assert!(kept.iter().all(Result::is_ok));
    assert!(matches!(refused, [Err(CloseCode::PolicyDenied)]));
}

/// A node that a hub manages, and what it relays of the hub's lending.
struct Lending {
    relay: LendingRelay,
    leases: Arc<HubLeases>,
    hub: String,
    _state: TempDir,
}

impl Lending {
    fn managed() -> Self {
        let state = private_dir();
        let root = state.path().canonicalize().unwrap();
        let trust = Arc::new(HubTrust::open(&root).unwrap());
        let identity = NodeIdentity::generate().unwrap().public().clone();
        let id = identity.node_id().to_string();
        trust
            .save(&HubPin {
                id: id.clone(),
                url: PIN_URL.to_owned(),
                url_kind: AddressKind::Direct,
                addresses: Vec::new(),
                label: HELD.to_owned(),
                identity,
                state: TrustState::Active,
                created_at: 0,
                expires_at: None,
                revoked_at: None,
                removed_at: None,
                management: Management::Operational,
            })
            .unwrap();
        trust.set_management(&id, Management::Managing).unwrap();
        let leases = Arc::new(HubLeases::open(&root, trust as Managers).unwrap());
        let hub = leases.managing_hub().unwrap();
        let relay = LendingRelay::new(Arc::clone(&leases));
        relay.heard(&hub, &lending());
        Self {
            relay,
            leases,
            hub,
            _state: state,
        }
    }
}

/// What the hub lends: nothing, in no tenure.
fn lending() -> Message {
    Message::HubLending {
        tenure: None,
        provider_accounts: Vec::new(),
        providers: Vec::new(),
        endpoints: Vec::new(),
        mcp: Vec::new(),
        variables: Vec::new(),
    }
}

fn lease_request(request: &Locator) -> Message {
    Message::LeaseRequest {
        request: request.clone(),
        resource: LeaseResource::ProviderAccount,
        provider: PROVIDER.to_owned(),
        name: PROVIDER_ACCOUNT.to_owned(),
        rejected: None,
        definition: None,
    }
}

fn refusal(code: &str) -> LeaseOutcome {
    LeaseOutcome::Refused {
        code: code.to_owned(),
    }
}

/// The next lease request or answer `link`'s far end heard.
async fn next_lease(link: &Link) -> Message {
    let mut control = link.control();
    time::timeout(WAIT, async {
        loop {
            let message = control.recv().await.unwrap();
            if matches!(
                message,
                Message::LeaseRequest { .. } | Message::Lease { .. }
            ) {
                return message;
            }
        }
    })
    .await
    .expect(NEVER_ANSWERED)
}

fn requested(message: Message) -> Locator {
    match message {
        Message::LeaseRequest { request, .. } => request,
        other => panic!("{NEVER_ASKED}: {other:?}"),
    }
}

/// Two TUIs ask under one request id. Each answer goes back to the TUI
/// that asked it under that id, and only from the hub it was asked of.
#[tokio::test(flavor = "multi_thread")]
async fn a_hubs_answer_reaches_only_the_tui_that_asked_it() {
    let lending = Lending::managed();
    let (up, hub_end) = linked(admit_all).await;
    let _hub = lending.leases.linked(&lending.hub, up.control());
    let (first, first_end) = linked(admit_all).await;
    let (second, second_end) = linked(admit_all).await;
    lending.relay.attach(1, first_end);
    lending.relay.attach(2, second_end);
    let request = random_id().unwrap();

    lending.relay.told_by(1, lease_request(&request));
    let first_upstream = requested(next_lease(&hub_end).await);
    lending.relay.told_by(2, lease_request(&request));
    let second_upstream = requested(next_lease(&hub_end).await);
    let elsewhere = lending
        .relay
        .answered(OTHER, &first_upstream, refusal(OTHER));
    let to_second = lending
        .relay
        .answered(&lending.hub, &second_upstream, refusal(SECOND_REFUSAL));
    let to_first = lending
        .relay
        .answered(&lending.hub, &first_upstream, refusal(FIRST_REFUSAL));

    assert_ne!(first_upstream, second_upstream);
    assert_ne!(first_upstream, request);
    assert_eq!(elsewhere, Some(refusal(OTHER)));
    assert_eq!((to_first, to_second), (None, None));
    for (tui, code) in [(&first, FIRST_REFUSAL), (&second, SECOND_REFUSAL)] {
        assert_eq!(
            next_lease(tui).await,
            Message::Lease {
                request: request.clone(),
                outcome: refusal(code),
            }
        );
    }
}

/// How the hub that manages the machine withdraws what it lent.
#[derive(Clone, Copy, Debug)]
enum Withdrawal {
    Revoked,
    Unlinked,
}

/// A TUI whose control queue is full misses no withdrawal: the node closes
/// its link, which ends what it leased as the link ends.
#[test_case(Withdrawal::Revoked ; "revoked")]
#[test_case(Withdrawal::Unlinked ; "unlinked")]
#[tokio::test(flavor = "multi_thread")]
async fn a_tui_that_cannot_hear_a_withdrawal_loses_its_link(withdrawal: Withdrawal) {
    let lending = Lending::managed();
    let [_, (tui_end, _driver)] = unstarted(admit_all).await;
    let relayed = lending.relay.linked(&lending.hub);
    lending.relay.attach(1, tui_end.clone());
    let control = tui_end.control();
    let filled = (0..CONTROL_LANE_BYTES).find(|nonce| {
        control
            .send(Message::Ping {
                nonce: nonce.to_string(),
            })
            .is_err()
    });
    assert!(filled.is_some(), "{NEVER_FULL}");

    match withdrawal {
        Withdrawal::Revoked => lending.relay.heard(
            &lending.hub,
            &Message::LeaseRevoked {
                resource: LeaseResource::ProviderAccount,
                provider: PROVIDER.to_owned(),
                name: PROVIDER_ACCOUNT.to_owned(),
            },
        ),
        Withdrawal::Unlinked => drop(relayed),
    }
    let ended = time::timeout(WAIT, tui_end.control().recv())
        .await
        .expect(NEVER_CLOSED);

    assert!(matches!(
        ended,
        Err(LinkError::Closed(CloseCode::SlowConsumer))
    ));
}
