//! A disk that stalls the paired nodes' file, or a node's pins, as a slow
//! fsync does, holds only the call that waits on it, never a worker of the
//! hub's or the node's runtime.

use std::net::Ipv4Addr;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::task::{Context, Poll, Wake, Waker};
use std::thread;

use caudra_link::control::{Counter, Hello, ProcessKind};
use caudra_link::identity::random_id;
use caudra_link::invitation::INVITATION_TTL;
use caudra_link::transport::memory_pair;
use caudra_link::{
    CloseCode, HubAuthenticator, HubTrust, Invitation, Link, LinkOptions, NodeIdentity,
    PublicIdentity, Session,
};
use test_case::test_case;
use tokio::net::TcpListener;
use tokio::runtime::Builder;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::{
    ANY_PORT, FIRST_EPOCH, HUB_LABEL, PAIRED_AT, WAIT, WEBSOCKET_SCHEME, accepted, dialer, link_hub,
};
use crate::link::dial::{self, Dialer, Hub, HubEnd, LinkStore};
use crate::link::linked::HubLink;
use crate::link::registry::Grant;
use crate::link::{Carries, LINK_PATH, LinkHub, NodeKind, Selection, Trust, hello, now_ms};
use crate::node::NodeLookup;
use crate::route::tests::loopback;
use crate::test_server::private_dir;

const SELF_NAMED: &str = "gpu-01";
const RENAMED: &str = "Build box";
const HUB_ADDRESS: &str = "127.0.0.1:1";
const HELD_THE_RUNTIME: &str = "a stalled registry call held the hub's only worker";
const NEVER_ADMITTED: &str = "the hub never finished admitting the link";
const LINKED_REFUSED: &str = "the hub added a link it should refuse";
const LATER_EPOCH: u64 = FIRST_EPOCH + 1;
const PINS_ON_THE_WORKER: &str = "a node read or wrote its pins on its runtime's only worker";

/// Every read of the registry's file waits here until the test releases
/// it, or for [`WAIT`] at most, as a call on the only worker of the runtime
/// that should release it must.
#[derive(Default)]
struct StalledDisk {
    released: Mutex<bool>,
    release: Condvar,
    reached: Notify,
    outwaited: AtomicBool,
}

impl StalledDisk {
    fn stall(&self) {
        self.reached.notify_one();
        let held = self.released.lock().unwrap_or_else(PoisonError::into_inner);
        let (_released, waited) = self
            .release
            .wait_timeout_while(held, WAIT, |released| !*released)
            .unwrap_or_else(PoisonError::into_inner);
        if waited.timed_out() {
            self.outwaited.store(true, Ordering::SeqCst);
        }
    }

    fn release(&self) {
        *self.released.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.release.notify_all();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Call {
    Pair,
    Authorize,
    Admit,
    LinkEnded,
    Revoke,
    Relabel,
    List,
    Lookup,
}

impl Call {
    /// Makes the call on `hub` for `node`, paired already unless the call
    /// pairs it, and checks what it answered once the disk let it go.
    async fn make(self, hub: Arc<LinkHub>, node: PublicIdentity) {
        let id = node.node_id().to_string();
        let registry = &hub.pairing.registry;
        match self {
            Self::Pair => {
                let address =
                    Url::parse(&format!("{WEBSOCKET_SCHEME}{HUB_ADDRESS}{LINK_PATH}")).unwrap();
                let invited = hub
                    .invite(&[address], INVITATION_TTL, Grant::default())
                    .await
                    .unwrap();
                let invitation = Invitation::parse(&invited.urls[0]).unwrap();
                Trust(Arc::clone(&hub.pairing))
                    .commit_pair(&invitation.locator, &node)
                    .await
                    .unwrap();
                assert!(
                    registry
                        .list()
                        .unwrap()
                        .iter()
                        .any(|paired| paired.id == id)
                );
            }
            Self::Authorize => Trust(Arc::clone(&hub.pairing))
                .authorize(&node)
                .await
                .unwrap(),
            Self::Admit => {
                assert!(hub.admit(&id, Some(named(&node))).await.is_ok());
                assert_eq!(registry.list().unwrap()[0].label(), SELF_NAMED);
            }
            Self::LinkEnded => {
                hub.note_link_ended(&id).await;
                assert!(registry.list().unwrap()[0].last_seen > PAIRED_AT);
            }
            Self::Revoke => {
                assert!(hub.revoke(&id).await.unwrap());
                let refused = registry.authorize(&node, now_ms()).unwrap_err();
                assert_eq!(refused.close_code(), CloseCode::Revoked);
            }
            Self::Relabel => {
                let view = hub
                    .change(&id, Some(RENAMED.to_owned()), None)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(view.label, RENAMED);
            }
            Self::List => assert_eq!(hub.views().await.unwrap().len(), 1),
            Self::Lookup => assert!(matches!(
                hub.lookup(&id, &Selection::default()).await,
                NodeLookup::Offline
            )),
        }
    }
}

/// Each call the hub makes on its registry runs off the workers: on a
/// runtime with one worker, the test releases the stalled disk only once
/// that worker is free while the call waits.
#[test_case(Call::Pair ; "pairing")]
#[test_case(Call::Authorize ; "authorizing")]
#[test_case(Call::Admit ; "admitting_a_link")]
#[test_case(Call::LinkEnded ; "noting_a_link_ended")]
#[test_case(Call::Revoke ; "revoking")]
#[test_case(Call::Relabel ; "renaming")]
#[test_case(Call::List ; "listing")]
#[test_case(Call::Lookup ; "looking_up_an_offline_node")]
fn a_stalled_disk_never_holds_the_hubs_runtime(call: Call) {
    let state = private_dir();
    let hub = Arc::new(link_hub(&state.path().canonicalize().unwrap()));
    let node = NodeIdentity::generate().unwrap().public().clone();
    if call != Call::Pair {
        hub.pairing
            .registry
            .trust(&node, PAIRED_AT, &Grant::default())
            .unwrap();
    }
    let disk = Arc::new(StalledDisk::default());
    let stalled = Arc::clone(&disk);
    assert!(
        hub.pairing
            .registry
            .stall
            .set(Box::new(move || stalled.stall()))
            .is_ok()
    );
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();

    runtime.block_on(async {
        let called = tokio::spawn(call.make(Arc::clone(&hub), node));
        disk.reached.notified().await;
        disk.release();
        called.await.unwrap();
    });

    assert!(!disk.outwaited.load(Ordering::SeqCst), "{HELD_THE_RUNTIME}");
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NodeCall {
    Pair,
    Link,
    DialRevoked,
}

impl NodeCall {
    /// Makes the call with `dialer` to the hub `invitation` names, paired
    /// already unless the call pairs it, and checks how it ended.
    async fn make(self, dialer: Arc<Dialer>, invitation: Invitation) {
        let hub = Hub::Paired {
            id: invitation.hub_id().to_string(),
            label: HUB_LABEL.to_owned(),
        };
        match self {
            Self::Pair => {
                let pin = dial::pair(&dialer.store, &invitation, HUB_LABEL)
                    .await
                    .unwrap();
                assert_eq!(pin.label, HUB_LABEL);
            }
            Self::Link => assert_eq!(dialer.link(hub).await.unwrap(), HubEnd::Stopped),
            Self::DialRevoked => assert_eq!(dialer.link(hub).await.unwrap(), HubEnd::Revoked),
        }
    }

    /// Answers the node's dial at `listener` as the call needs, and stops
    /// the node by `stop` once it linked.
    async fn answer(
        self,
        hub: Arc<LinkHub>,
        listener: TcpListener,
        node: String,
        stop: CancellationToken,
    ) {
        let accepted = hub.accept(accepted(&listener).await).await;
        match self {
            Self::Pair => assert!(accepted.is_ok(), "{:?}", accepted.err()),
            Self::Link => {
                tokio::spawn(Arc::clone(&hub).serve(accepted.unwrap(), loopback(), None));
                while !hub.linked().contains_key(&node) {
                    hub.changed().await;
                }
                stop.cancel();
            }
            Self::DialRevoked => assert!(accepted.is_err()),
        }
    }
}

/// Each read and write of a node's pins runs off the workers: on a runtime
/// with one worker, the test releases the stalled disk only once that
/// worker is free while the first call waits, and no call runs on it.
#[test_case(NodeCall::Pair ; "pairing")]
#[test_case(NodeCall::Link ; "linking")]
#[test_case(NodeCall::DialRevoked ; "dialing_a_hub_that_revoked_it")]
fn a_stalled_disk_never_holds_the_nodes_runtime(call: NodeCall) {
    let (hub_state, node_state) = (private_dir(), private_dir());
    let hub = Arc::new(link_hub(&hub_state.path().canonicalize().unwrap()));
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let listener = runtime
        .block_on(TcpListener::bind((Ipv4Addr::LOCALHOST, ANY_PORT)))
        .unwrap();
    let address = Url::parse(&format!(
        "{WEBSOCKET_SCHEME}{}{LINK_PATH}",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let invitation = Invitation::parse(
        &runtime
            .block_on(hub.invite(&[address], INVITATION_TTL, Grant::default()))
            .unwrap()
            .urls[0],
    )
    .unwrap();
    let store = LinkStore::open(node_state.path()).unwrap();
    let node = store.identity().public().node_id().to_string();
    if call != NodeCall::Pair {
        let (paired, accepted) = runtime.block_on(async {
            futures_util::join!(dial::pair(&store, &invitation, HUB_LABEL), async {
                hub.accept(accepted(&listener).await).await
            })
        });
        paired.unwrap();
        accepted.unwrap();
    }
    if call == NodeCall::DialRevoked {
        assert!(runtime.block_on(hub.revoke(&node)).unwrap());
    }
    let disk = Arc::new(StalledDisk::default());
    let on_worker = Arc::new(AtomicBool::new(false));
    let (stalled, held, worker) = (
        Arc::clone(&disk),
        Arc::clone(&on_worker),
        thread::current().id(),
    );
    assert!(
        store
            .stall()
            .set(Box::new(move || {
                held.fetch_or(thread::current().id() == worker, Ordering::SeqCst);
                stalled.stall();
                Ok(())
            }))
            .is_ok()
    );
    let stop = CancellationToken::new();
    let dialer = dialer(store, node_state.path(), stop.clone());

    runtime.block_on(async {
        let called = tokio::spawn(call.make(dialer, invitation));
        let answered = tokio::spawn(call.answer(hub, listener, node, stop));
        disk.reached.notified().await;
        disk.release();
        called.await.unwrap();
        answered.await.unwrap();
    });

    assert!(!disk.outwaited.load(Ordering::SeqCst), "{HELD_THE_RUNTIME}");
    assert!(!on_worker.load(Ordering::SeqCst), "{PINS_ON_THE_WORKER}");
}

/// Wakes the test that polls a future by hand once the future can go on.
#[derive(Default)]
struct Woken {
    woke: Mutex<bool>,
    wake: Condvar,
}

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        *self.woke.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.wake.notify_all();
    }
}

impl Woken {
    /// Whether the future woke within [`WAIT`].
    fn waited(&self) -> bool {
        let woke = self.woke.lock().unwrap_or_else(PoisonError::into_inner);
        let (_woke, waited) = self
            .wake
            .wait_timeout_while(woke, WAIT, |woke| !*woke)
            .unwrap_or_else(PoisonError::into_inner);
        !waited.timed_out()
    }
}

/// The hello of a process of `node`, which names it.
fn named(node: &PublicIdentity) -> Hello {
    Hello {
        label: SELF_NAMED.parse().ok(),
        ..hello(node, random_id().unwrap(), ProcessKind::Headless)
    }
}

/// The hub's end of a link that `node` opened by pairing with `hub`, over
/// memory, pinned in `pins`.
async fn paired_link(hub: &LinkHub, node: &NodeIdentity, pins: &HubTrust) -> HubLink {
    let address = Url::parse(&format!("{WEBSOCKET_SCHEME}{HUB_ADDRESS}{LINK_PATH}")).unwrap();
    let invited = hub
        .invite(&[address], INVITATION_TTL, Grant::default())
        .await
        .unwrap();
    let invitation = Invitation::parse(&invited.urls[0]).unwrap();
    let (node_frames, hub_frames) = memory_pair();
    let (_, session) = futures_util::try_join!(
        Session::pair(node_frames, node, &invitation, pins, now_ms()),
        hub.accept(hub_frames),
    )
    .unwrap();
    let options = LinkOptions {
        addresses: Vec::new(),
        hello: hub.hello.clone(),
        link_epoch: Counter(FIRST_EPOCH),
        authorize: Arc::new(|_| Ok(())),
    };
    HubLink::new(Link::start(session, options).unwrap().0, loopback())
}

/// Runs `meanwhile` once the hub admitted a node's link, which carries
/// `carries`, but before the hub adds the link, which it then refuses: the
/// link's attach is polled by hand. Answers the hub and the node's id.
fn refused_after(
    carries: Carries,
    meanwhile: impl AsyncFnOnce(&Arc<LinkHub>, &str, &Hello, &HubLink),
) -> (Arc<LinkHub>, String) {
    let (hub_state, node_state) = (private_dir(), private_dir());
    let hub = Arc::new(link_hub(&hub_state.path().canonicalize().unwrap()));
    let node = NodeIdentity::generate().unwrap();
    let pins = HubTrust::open(&node_state.path().canonicalize().unwrap()).unwrap();
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let link = runtime.block_on(paired_link(&hub, &node, &pins));
    let id = node.public().node_id().to_string();
    let hello = named(node.public());
    let disk = Arc::new(StalledDisk::default());
    let stalled = Arc::clone(&disk);
    assert!(
        hub.pairing
            .registry
            .stall
            .set(Box::new(move || stalled.stall()))
            .is_ok()
    );
    let woken = Arc::new(Woken::default());
    let waker = Waker::from(Arc::clone(&woken));
    let mut context = Context::from_waker(&waker);
    let _entered = runtime.enter();
    let mut attaching =
        pin!(hub.attach(&id, NodeKind::Remote, FIRST_EPOCH, &hello, &link, carries));

    assert!(attaching.as_mut().poll(&mut context).is_pending());
    disk.release();
    assert!(woken.waited(), "{NEVER_ADMITTED}");
    runtime.block_on(meanwhile(&hub, &id, &hello, &link));
    let attached = attaching.as_mut().poll(&mut context);

    assert_eq!(attached, Poll::Ready(false), "{LINKED_REFUSED}");
    (Arc::clone(&hub), id.clone())
}

#[test]
fn a_revoke_while_a_link_is_admitted_refuses_it() {
    let (hub, id) = refused_after(Carries::Channels, async |hub, id, _, _| {
        assert!(hub.revoke(id).await.unwrap());
    });

    assert!(!hub.linked().contains_key(&id), "{LINKED_REFUSED}");
    assert!(hub.presences()[&id].revoked);
}

/// The node uses the later link by then, and would lose it.
#[test_case(Carries::Channels, true ; "of_a_node_that_started_again")]
#[test_case(Carries::Mail, false ; "of_a_process_that_links_for_mail_alone")]
fn a_link_admitted_late_never_takes_the_place_of_a_later_one(carries: Carries, restarted: bool) {
    let (hub, id) = refused_after(carries, async |hub, id, hello, link| {
        let mut later = hello.clone();
        if restarted {
            later.instance = random_id().unwrap();
        }
        let attached = hub.attach(id, NodeKind::Remote, LATER_EPOCH, &later, link, carries);
        assert!(attached.await);
    });

    let linked = hub.linked();
    let epochs: Vec<_> = (linked[&id].instances.iter())
        .map(|attached| attached.epoch)
        .collect();
    assert_eq!(epochs, [LATER_EPOCH]);
}
