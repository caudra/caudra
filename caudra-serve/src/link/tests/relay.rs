//! A linked process opens a `native` channel through its hub to a session
//! addressed by node key and session id. The hub admits it only from a
//! process sharing its state, joins a session its own host shows, and relays
//! any other, byte for byte, to the process that announced it, until either
//! side drops. A session no process announced is refused before any node
//! hears of it.

use std::sync::Arc;

use caudra_link::control::{
    Counter, Hello, Holder, InventorySession, Message, Policy, ProcessKind,
};
use caudra_link::identity::{Locator, random_id};
use caudra_link::invitation::INVITATION_TTL;
use caudra_link::testing::{awaiting_close_advisory, verified_local};
use caudra_link::transport::memory_pair;
use caudra_link::{
    Channel, ChannelKind, CloseCode, HubTrust, Invitation, Link, LinkError, LinkOptions,
    NodeIdentity, OpenHeader, Session,
};
use caudra_storage::id::SessionId;
use futures_lite::io::split;
use futures_lite::io::{AsyncReadExt, AsyncWriteExt};
use futures_util::join;
use tempfile::TempDir;
use test_case::test_case;
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;
use tokio::time;
use url::Url;

use super::native::{Echo, Shown};
use super::{FIRST_EPOCH, POLL, WAIT, WEBSOCKET_SCHEME, link_hub};
use crate::link::channels::open_native;
use crate::link::dial::LinkStore;
use crate::link::mail_client::mail_only_options;
use crate::link::registry::Grant;
use crate::link::{LINK_PATH, LinkHub, hello, now_ms};
use crate::route::tests::loopback;
use crate::test_server::private_dir;

const HUB_ADDRESS: &str = "127.0.0.1:1";
const CONTROLLER: &str = "controller";
const ANNOUNCED_REVISION: u64 = 1;
/// Larger than a link record, so the relay copies it in many pieces.
const RELAYED_BYTES: usize = 256 * 1024;
const NEVER_ANSWERED: &str = "the hub never answered the channel";
const NEVER_ANNOUNCED: &str = "the hub never heard the holder's session";
const NEVER_ENDED: &str = "the relayed channel outlived a side that dropped";
const NEVER_HELD: &str = "the holder never heard the relayed channel";
const NEVER_AWAITED: &str =
    "the hub's read of the holder's ended channel never awaited its advisory";
const OPENED_REFUSED: &str = "the hub opened a channel it should refuse";
const ECHOED: &[u8] = b"frames both ways";
const UP_SEED: u8 = 3;
const DOWN_SEED: u8 = 7;

type Held = (OpenHeader, Channel);

/// A new node paired with a hub, and the two ends of its first session.
pub(super) struct Paired {
    pub(super) state: TempDir,
    pub(super) identity: NodeIdentity,
    pub(super) node_session: Session,
    pub(super) hub_session: Session,
}

impl Paired {
    pub(super) async fn with(hub: &Arc<LinkHub>) -> Self {
        let state = private_dir();
        let root = state.path().canonicalize().unwrap();
        let identity = NodeIdentity::load_or_create(&root).unwrap();
        let pins = HubTrust::open(&root).unwrap();
        let address = Url::parse(&format!("{WEBSOCKET_SCHEME}{HUB_ADDRESS}{LINK_PATH}")).unwrap();
        let invited = hub
            .invite(&[address], INVITATION_TTL, Grant::default())
            .await
            .unwrap();
        let invitation = Invitation::parse(&invited.urls[0]).unwrap();
        let (node_frames, hub_frames) = memory_pair();
        let (node_session, hub_session) = futures_util::try_join!(
            Session::pair(node_frames, &identity, &invitation, &pins, now_ms()),
            hub.accept(hub_frames),
        )
        .unwrap();
        Self {
            state,
            identity,
            node_session,
            hub_session,
        }
    }
}

/// A process linked to the hub over memory, which accepts every channel the
/// hub opens to it, as a node that checks nothing would, and hands it to
/// the test.
pub(super) struct Process {
    pub(super) link: Link,
    pub(super) key: String,
    pub(super) instance: Locator,
    held: UnboundedReceiver<Held>,
    driven: JoinHandle<caudra_link::Result<()>>,
    pub(super) state: Option<TempDir>,
}

impl Process {
    /// Pairs a new node with `hub`, and links a process of it.
    pub(super) async fn link(hub: &Arc<LinkHub>) -> Self {
        Self::link_under(hub, Policy::default()).await
    }

    /// [`Self::link`] for a process whose hello tells `policy`.
    pub(super) async fn link_under(hub: &Arc<LinkHub>, policy: Policy) -> Self {
        Self::link_saying(hub, |hello| hello.policy = policy).await
    }

    /// [`Self::link`] for a process too old to offer `feature`.
    pub(super) async fn link_older(hub: &Arc<LinkHub>, feature: &str) -> Self {
        Self::link_saying(hub, |hello| {
            hello.features.remove(feature);
        })
        .await
    }

    /// [`Self::link`] for a process whose hello `says` changes.
    pub(super) async fn link_saying(hub: &Arc<LinkHub>, says: impl FnOnce(&mut Hello)) -> Self {
        let Paired {
            state,
            identity,
            node_session,
            hub_session,
        } = Paired::with(hub).await;
        Self::started(hub, &identity, node_session, hub_session, Some(state), says).await
    }

    /// Links a new process of this paired node, as one that dialed back after
    /// the hub ended its link would.
    pub(super) async fn relinked(&self, hub: &Arc<LinkHub>, policy: Policy) -> Self {
        self.relinked_saying(hub, |hello| hello.policy = policy)
            .await
    }

    /// [`Self::relinked`] for a process whose hello `says` changes.
    pub(super) async fn relinked_saying(
        &self,
        hub: &Arc<LinkHub>,
        says: impl FnOnce(&mut Hello),
    ) -> Self {
        let state = self.state.as_ref().unwrap();
        let root = state.path().canonicalize().unwrap();
        let identity = NodeIdentity::load_or_create(&root).unwrap();
        let pins = HubTrust::open(&root).unwrap();
        let pin = pins.list().unwrap().pop().unwrap();
        let (node_frames, hub_frames) = memory_pair();
        let (node_session, hub_session) = futures_util::try_join!(
            Session::reconnect(node_frames, &identity, &pins, &pin.id, now_ms()),
            hub.accept(hub_frames),
        )
        .unwrap();
        Self::started(hub, &identity, node_session, hub_session, None, says).await
    }

    /// [`Self::relinked`] for a process that links for mail alone.
    pub(super) async fn relinked_for_mail(&self, hub: &Arc<LinkHub>) -> Self {
        let store = LinkStore::open(self.state.as_ref().unwrap().path()).unwrap();
        self.relinked_saying(hub, |hello| {
            *hello = mail_only_options(&store, hello.instance.clone(), FIRST_EPOCH).hello;
        })
        .await
    }

    /// Links a process that shares the hub's state `state`, and so its key, as a TUI on
    /// its machine does over the server's local socket.
    pub(super) async fn sharing(hub: &Arc<LinkHub>, state: &TempDir) -> Self {
        Self::sharing_under(hub, state, Policy::default()).await
    }

    /// [`Self::sharing`] for a process whose hello tells `policy`.
    pub(super) async fn sharing_under(hub: &Arc<LinkHub>, state: &TempDir, policy: Policy) -> Self {
        let identity = NodeIdentity::load_or_create(&state.path().canonicalize().unwrap()).unwrap();
        let (node_frames, hub_frames) = memory_pair();
        let (node_session, hub_session) = futures_util::try_join!(
            Session::local(verified_local(node_frames), &identity, true),
            hub.accept_local(verified_local(hub_frames)),
        )
        .unwrap();
        Self::started(hub, &identity, node_session, hub_session, None, |hello| {
            hello.policy = policy;
        })
        .await
    }

    async fn started(
        hub: &Arc<LinkHub>,
        identity: &NodeIdentity,
        node_session: Session,
        hub_session: Session,
        state: Option<TempDir>,
        says: impl FnOnce(&mut Hello),
    ) -> Self {
        tokio::spawn(Arc::clone(hub).serve(hub_session, loopback(), None));
        let instance = random_id().unwrap();
        let mut hello = hello(identity.public(), instance.clone(), ProcessKind::Headless);
        says(&mut hello);
        let options = LinkOptions {
            addresses: Vec::new(),
            hello,
            link_epoch: Counter(FIRST_EPOCH),
            authorize: Arc::new(|_| Ok(())),
        };
        let (link, driver) = Link::start(node_session, options).unwrap();
        let driven = tokio::spawn(driver);
        link.ready().await.unwrap();
        let (holding, held) = mpsc::unbounded_channel();
        tokio::spawn(hold(link.clone(), holding));
        Self {
            link,
            key: identity.public().node_id().to_string(),
            instance,
            held,
            driven,
            state,
        }
    }

    /// Announces `session` as held here, and waits until the hub heard it.
    pub(super) async fn announce(&self, hub: &LinkHub, session: SessionId) {
        self.announce_titled(hub, session, "", None).await;
    }

    /// [`Self::announce`], the session titled `title`, else named by the
    /// first line of its first prompt, `prompt`.
    pub(super) async fn announce_titled(
        &self,
        hub: &LinkHub,
        session: SessionId,
        title: &str,
        prompt: Option<&str>,
    ) {
        let announced = InventorySession {
            session: session.to_string(),
            title: title.to_owned(),
            prompt: prompt.map(str::to_owned),
            project: String::new(),
            holder: Holder {
                instance: self.instance.clone(),
                kind: ProcessKind::Headless,
            },
            private: false,
            epoch: Counter(1),
            space: None,
        };
        self.link
            .control()
            .send(Message::Inventory {
                revision: Counter(ANNOUNCED_REVISION),
                part: Counter(0),
                last: true,
                sessions: vec![announced],
            })
            .unwrap();
        time::timeout(WAIT, async {
            while !hub
                .statuses()
                .iter()
                .any(|status| status.session == session && status.node == self.key)
            {
                time::sleep(POLL).await;
            }
        })
        .await
        .expect(NEVER_ANNOUNCED);
    }

    /// Opens a native channel through the hub to `session` on the node
    /// whose key is `node_key`.
    pub(super) async fn open(
        &self,
        node_key: &str,
        session: SessionId,
    ) -> Result<Channel, LinkError> {
        time::timeout(
            WAIT,
            open_native(&self.link, node_key, session, CONTROLLER, false),
        )
        .await
        .expect(NEVER_ANSWERED)
    }

    pub(super) async fn held(&mut self) -> Held {
        time::timeout(WAIT, self.held.recv())
            .await
            .expect(NEVER_HELD)
            .expect(NEVER_HELD)
    }

    pub(super) fn held_none(&mut self) -> bool {
        matches!(self.held.try_recv(), Err(TryRecvError::Empty))
    }

    /// Drops the transport as a crash or a network loss would.
    pub(super) fn lose(&self) {
        self.driven.abort();
    }
}

/// Accepts every channel opened on `link` and hands it to `holding`, but
/// refuses each request, as the hub asks for the node's lists by itself.
async fn hold(link: Link, holding: UnboundedSender<Held>) {
    while let Ok((header, responder)) = link.accept().await {
        if header.kind == ChannelKind::Http.as_str() {
            let _ = responder.refuse(CloseCode::PolicyDenied);
        } else if let Ok(channel) = responder.accept().await {
            let _ = holding.send((header, channel));
        }
    }
}

fn pattern(seed: u8) -> Vec<u8> {
    (0..RELAYED_BYTES)
        .map(|index| (index as u8).wrapping_mul(seed).wrapping_add(seed))
        .collect()
}

pub(super) fn refusal(opened: Result<Channel, LinkError>) -> CloseCode {
    match opened {
        Ok(_) => panic!("{OPENED_REFUSED}"),
        Err(error) => error.close_code(),
    }
}

/// A hub and its own host, which shows `shown` and echoes every channel.
pub(super) fn hub_hosting(shown: SessionId) -> (Arc<LinkHub>, Arc<Echo>, TempDir) {
    let state = private_dir();
    let hub = Arc::new(link_hub(&state.path().canonicalize().unwrap()));
    let host = Arc::new(Echo::default());
    hub.host_natively(Arc::clone(&host) as _, Arc::new(Shown(shown)));
    (hub, host, state)
}

/// What `channel` sends until it ends, once it said all of `said`.
async fn exchange(channel: Channel, said: &[u8]) -> Vec<u8> {
    let (mut reader, mut writer) = split(channel);
    let mut heard = Vec::new();
    let (written, read) = join!(
        async {
            writer.write_all(said).await?;
            writer.close().await
        },
        reader.read_to_end(&mut heard),
    );
    written.unwrap();
    read.unwrap();
    heard
}

/// Why `channel` ended, once its far side did.
pub(super) async fn ended(channel: &mut Channel) -> Option<CloseCode> {
    let mut rest = Vec::new();
    let read = time::timeout(WAIT, channel.read_to_end(&mut rest))
        .await
        .expect(NEVER_ENDED);
    read.err()?
        .get_ref()?
        .downcast_ref::<LinkError>()
        .map(LinkError::close_code)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_links_native_channel_is_refused_before_any_host_hears_of_it() {
    let shown = SessionId::generate();
    let (hub, host, _state) = hub_hosting(shown);
    let mut holder = Process::link(&hub).await;
    let held = SessionId::generate();
    holder.announce(&hub, held).await;
    let opener = Process::link(&hub).await;

    let to_hub = opener
        .open(&hub.acceptor.identity().node_id().to_string(), shown)
        .await;
    let to_holder = opener.open(&holder.key, held).await;

    assert_eq!(
        [refusal(to_hub), refusal(to_holder)],
        [CloseCode::PolicyDenied, CloseCode::PolicyDenied]
    );
    assert!(host.joined().is_empty());
    assert!(holder.held_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relayed_channel_carries_its_header_and_every_byte_unchanged() {
    let (hub, _host, state) = hub_hosting(SessionId::generate());
    let mut holder = Process::link(&hub).await;
    let session = SessionId::generate();
    holder.announce(&hub, session).await;
    let opener = Process::sharing(&hub, &state).await;
    let (up, down) = (pattern(UP_SEED), pattern(DOWN_SEED));

    let opened = opener.open(&holder.key, session).await.unwrap();
    let (header, relayed) = holder.held().await;
    let (opener_heard, holder_heard) = join!(exchange(opened, &up), exchange(relayed, &down));

    assert_eq!(
        (header.session, header.controller.as_str()),
        (Some(format!("{}/{session}", holder.key)), CONTROLLER)
    );
    assert!(
        opener_heard == down,
        "the opener heard other bytes than the holder sent"
    );
    assert!(
        holder_heard == up,
        "the holder heard other bytes than the opener sent"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_guessed_private_id_is_refused_before_the_holder_hears_of_it() {
    let (hub, _host, state) = hub_hosting(SessionId::generate());
    let mut holder = Process::link(&hub).await;
    holder.announce(&hub, SessionId::generate()).await;
    let opener = Process::sharing(&hub, &state).await;

    let guessed = opener.open(&holder.key, SessionId::generate()).await;

    assert_eq!(refusal(guessed), CloseCode::PolicyDenied);
    assert!(holder.held_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_hubs_own_session_is_joined_on_its_own_host() {
    let shown = SessionId::generate();
    let (hub, host, state) = hub_hosting(shown);
    let opener = Process::sharing(&hub, &state).await;

    let mut opened = opener
        .open(&hub.acceptor.identity().node_id().to_string(), shown)
        .await
        .unwrap();
    opened.write_all(ECHOED).await.unwrap();
    let mut echoed = vec![0; ECHOED.len()];
    time::timeout(WAIT, opened.read_exact(&mut echoed))
        .await
        .expect(NEVER_ANSWERED)
        .unwrap();

    assert_eq!(echoed, ECHOED);
    assert_eq!(host.joined(), vec![(shown, CONTROLLER.to_owned())]);
}

/// A process sharing the server's state and key announces a session. Moving the session to the
/// server opens it on the server's own host before that process sends the inventory that drops
/// it. A channel opened in between joins the session where its lease is, and is never relayed
/// to the process that let it go, which would refuse it. One the process still runs is relayed.
#[test_case(true ; "moved_to_the_server")]
#[test_case(false ; "still_held_by_the_process")]
#[tokio::test(flavor = "multi_thread")]
async fn a_session_on_the_servers_key_is_opened_where_its_lease_is(moved: bool) {
    let session = SessionId::generate();
    let shown = if moved {
        session
    } else {
        SessionId::generate()
    };
    let (hub, host, state) = hub_hosting(shown);
    let hub_key = hub.acceptor.identity().node_id().to_string();
    let mut holder = Process::sharing(&hub, &state).await;
    holder.announce(&hub, session).await;
    let opener = Process::sharing(&hub, &state).await;

    let opened = opener.open(&hub_key, session).await;

    assert_eq!(holder.key, hub_key);
    assert!(opened.is_ok(), "{:?}", opened.err());
    if moved {
        assert_eq!(host.joined(), vec![(session, CONTROLLER.to_owned())]);
        assert!(holder.held_none());
    } else {
        assert_eq!(
            holder.held().await.0.session,
            Some(format!("{hub_key}/{session}"))
        );
        assert!(host.joined().is_empty());
    }
}

#[test_case(true ; "the_opener")]
#[test_case(false ; "the_holder")]
#[tokio::test(flavor = "multi_thread")]
async fn a_relay_ends_when_either_side_drops(opener_drops: bool) {
    let (hub, _host, state) = hub_hosting(SessionId::generate());
    let mut holder = Process::link(&hub).await;
    let session = SessionId::generate();
    holder.announce(&hub, session).await;
    let opener = Process::sharing(&hub, &state).await;
    let mut opened = opener.open(&holder.key, session).await.unwrap();
    let (_, mut relayed) = holder.held().await;

    let code = if opener_drops {
        opener.lose();
        ended(&mut relayed).await
    } else {
        holder.lose();
        ended(&mut opened).await
    };

    assert_eq!(code, Some(CloseCode::LinkLost));
}

/// The race a holder's link going down runs: its channels end before the
/// link does, so the hub's read of the relayed one can see the end first
/// and wait out the close deadline for an advisory that never comes. The
/// hub's clocks stand still, so that deadline never passes: only the link
/// ending can end the wait and tell the opener.
#[tokio::test(flavor = "multi_thread")]
async fn a_relay_ends_with_its_holders_link_while_its_read_awaits_an_advisory() {
    let (hub, _host, state) = hub_hosting(SessionId::generate());
    hub.hold_link_clocks();
    let mut holder = Process::link(&hub).await;
    let session = SessionId::generate();
    holder.announce(&hub, session).await;
    let opener = Process::sharing(&hub, &state).await;
    let mut opened = opener.open(&holder.key, session).await.unwrap();
    let (_, relayed) = holder.held().await;
    let awaiting = awaiting_close_advisory(relayed.id());

    drop(relayed);
    time::timeout(WAIT, awaiting)
        .await
        .expect(NEVER_AWAITED)
        .expect(NEVER_AWAITED);
    holder.lose();
    let code = ended(&mut opened).await;

    assert_eq!(code, Some(CloseCode::LinkLost));
}
