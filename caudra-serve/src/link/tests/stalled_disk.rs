//! A disk that stalls the paired nodes' file, as a slow fsync does, holds
//! only the call that waits on it, never a worker of the hub's runtime.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use caudra_link::control::NodeLabel;
use caudra_link::{CloseCode, HubAuthenticator, Invitation, NodeIdentity, PublicIdentity};
use test_case::test_case;
use tokio::runtime::Builder;
use tokio::sync::Notify;
use url::Url;

use super::{PAIRED_AT, WAIT, WEBSOCKET_SCHEME, link_hub};
use crate::link::registry::node_id;
use crate::link::{LINK_PATH, LinkHub, Selection, Trust, now_ms};
use crate::node::NodeLookup;
use crate::test_server::private_dir;

const SELF_NAMED: &str = "gpu-01";
const RENAMED: &str = "Build box";
const HUB_ADDRESS: &str = "127.0.0.1:1";
const HELD_THE_RUNTIME: &str = "a stalled registry call held the hub's only worker";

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
        let id = node_id(&node);
        let registry = &hub.pairing.registry;
        match self {
            Self::Pair => {
                let address =
                    Url::parse(&format!("{WEBSOCKET_SCHEME}{HUB_ADDRESS}{LINK_PATH}")).unwrap();
                let invited = hub.invite(&[address]).await.unwrap();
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
                assert!(hub.admit(&id, SELF_NAMED.parse::<NodeLabel>().ok()).await);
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
                let view = hub.relabel(&id, RENAMED).await.unwrap().unwrap();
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
        hub.pairing.registry.trust(&node, PAIRED_AT).unwrap();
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
