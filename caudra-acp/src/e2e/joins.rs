//! A native client joining a session the host already runs, beside whoever opened it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;

use arc_swap::ArcSwapOption;
use caudra_agent::AgentMode;
use caudra_agent::StoredSession;
use caudra_agent::headless::TabRuntime;
use caudra_agent::session::changes::{ChangeServiceFactory, ChangeStores};
use caudra_agent::session::{NativeSubscription, SessionEvents};
use caudra_agent::types::{AgentEvent, HOST_EVENT_RUN_ID};
use caudra_storage::StateDir;
use caudra_storage::id::CaudraId;
use caudra_storage::sessions::SessionLease;
use flume::{Receiver, Sender};
use smol::{Timer, future};
use test_case::test_case;

use super::native::PROJECT;
use super::{Host, params};
use crate::AcpParams;
use crate::errors::NOT_SERVED;
use crate::lifecycle::STOP_WITHIN;
use crate::locked;
use crate::owner::NativeAttachment;
use crate::server::{CONNECTION_BUDGET_BYTES, Open, TabParams};
use crate::tabs::Publication;
use crate::test_support::{FRAME_TIMEOUT, SELECTED_SPEC};

const BEFORE_SUBSCRIBING: usize = 8;
const RACING: usize = 256;
const RACED: &str = "raced the join";
const LAST: &str = "published after the join";
const NEVER_REACHED: &str = "the host admits the join and holds it before it subscribes";
const SNAPSHOT_STALE: &str =
    "what the session published before the join subscribed belongs to the join's snapshot";
const GAP_OR_DUPLICATE: &str = "a join hears every event after its snapshot, once and in order";
const NO_EVENT: &str = "the joined client hears the session's events";
const JOINED_WITHDRAWN: &str =
    "a join is refused when the tab withdrew its session between admission and subscription";
const PRIVATE_JOINED: &str = "a session the host does not serve is absent to a join";
const CLAIMED: &str = "a join never claims the session's change records with what it hands in";

/// How the host serves the session a client joins.
#[derive(Clone, Copy)]
enum Serving {
    /// A host serving no tabs, which serves every session it runs.
    Spawned,
    /// A host serving tabs, which serves a tab's session while the tab publishes it.
    PublishedTab,
}

/// Every join the host admits waits before it subscribes until the test lets it go, telling the
/// test it got there.
struct HeldJoins {
    reached: Receiver<CaudraId>,
    go: Sender<()>,
}

impl HeldJoins {
    fn hold(params: &mut AcpParams) -> Self {
        let (reached_tx, reached) = flume::unbounded();
        let (go, gone) = flume::unbounded::<()>();
        params.joining = Some(Arc::new(move |session| {
            let _ = reached_tx.send(session);
            let _ = gone.recv();
        }));
        Self { reached, go }
    }

    fn wait(&self) -> CaudraId {
        self.reached
            .recv_timeout(FRAME_TIMEOUT)
            .expect(NEVER_REACHED)
    }

    fn release(&self) {
        self.go.send(()).unwrap();
    }
}

fn host(serving: Serving, adjust: impl FnOnce(&mut AcpParams)) -> Host {
    match serving {
        Serving::Spawned => Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            let mut params = params(SELECTED_SPEC, models);
            adjust(&mut params);
            params
        }),
        Serving::PublishedTab => Host::for_tabs_with(None, None, STOP_WITHIN, adjust),
    }
}

/// The session a client of `host` may join, opened as `serving` says, and the publication that
/// serves it on a host serving tabs.
fn opened(host: &Host, serving: Serving, cwd: &Path) -> (NativeAttachment, Option<Publication>) {
    match serving {
        Serving::Spawned => (open(host, Open::New { cwd: cwd.into() }), None),
        Serving::PublishedTab => {
            let attachment = tab(host, cwd);
            let id = session_of(&attachment);
            (attachment, Some(publish(host, id)))
        }
    }
}

/// A tab's session never stored, which the host runs unpublished in a slot.
fn tab(host: &Host, cwd: &Path) -> NativeAttachment {
    let session = StoredSession::new(SELECTED_SPEC, &cwd.to_string_lossy());
    let lease = Arc::new(SessionLease::acquire(&StateDir::resolve().unwrap(), session.id).unwrap());
    open(
        host,
        Open::Attach {
            session: Box::new(session),
            lease,
            cwd: cwd.into(),
            plan: None,
        },
    )
}

fn open(host: &Host, open: Open) -> NativeAttachment {
    smol::block_on(host.host.open_native(open, TabParams::default())).unwrap()
}

fn publish(host: &Host, id: CaudraId) -> Publication {
    smol::block_on(host.host.publisher().publish(id, AgentMode::Build)).unwrap()
}

fn session_of(attachment: &NativeAttachment) -> CaudraId {
    attachment.events.snapshot.session_id.unwrap()
}

fn join(host: &Host, session: CaudraId) -> Result<NativeAttachment, String> {
    smol::block_on(
        host.host
            .open_native(Open::Running { session }, TabParams::default()),
    )
    .map_err(|error| error.message)
}

fn say(events: &SessionEvents, text: &str) {
    events
        .sender(HOST_EVENT_RUN_ID)
        .send(AgentEvent::TextDelta { text: text.into() })
        .unwrap();
}

/// The sequence of every event `events` hears after its snapshot, through `last`.
fn heard_through(events: &NativeSubscription, last: u64) -> Vec<u64> {
    let mut heard = Vec::new();
    while heard.last().is_none_or(|sequence| *sequence < last) {
        let event = smol::block_on(future::or(
            async { events.recv_event_async().await.expect(NO_EVENT) },
            async {
                Timer::after(FRAME_TIMEOUT).await;
                panic!("{NO_EVENT}");
            },
        ));
        heard.push(event.sequence());
    }
    heard
}

/// Closes the slot a tab's session runs in, then the host.
fn shut(host: Host, opener: NativeAttachment) {
    if let Some(session) = opener.session {
        smol::block_on(session.close());
    }
    host.shutdown();
}

/// A client joining a running session while it publishes takes the session as of one
/// sequence, then hears every event after it exactly once and in order: what the session
/// published before the join subscribed is in the snapshot, and what raced the subscription is
/// in exactly one of the two.
#[test_case(Serving::Spawned; "spawned")]
#[test_case(Serving::PublishedTab; "published_tab")]
fn a_joined_client_hears_every_event_after_its_snapshot_once(serving: Serving) {
    super::isolated(|| {
        let mut held = None;
        let host = host(serving, |params| held = Some(HeldJoins::hold(params)));
        let held = held.unwrap();
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, publication) = opened(&host, serving, &cwd);
        let events = opener.reads.events.clone();
        let barrier = Arc::new(Barrier::new(2));

        let joining = host.host.open_native(
            Open::Running {
                session: session_of(&opener),
            },
            TabParams::default(),
        );
        held.wait();
        let admitted_at = events.snapshot().sequence;
        for _ in 0..BEFORE_SUBSCRIBING {
            say(&events, RACED);
        }
        let racing = thread::spawn({
            let (barrier, events) = (Arc::clone(&barrier), events.clone());
            move || {
                barrier.wait();
                for _ in 0..RACING {
                    say(&events, RACED);
                }
            }
        });
        barrier.wait();
        held.release();
        let joined = smol::block_on(joining).unwrap();
        racing.join().unwrap();
        say(&events, LAST);
        let last = events.snapshot().sequence;
        let taken_at = joined.events.snapshot.sequence;
        let heard = heard_through(&joined.events, last);
        drop((joined, publication));
        shut(host, opener);

        assert!(
            taken_at >= admitted_at + BEFORE_SUBSCRIBING as u64,
            "{SNAPSHOT_STALE}: taken at {taken_at}, admitted at {admitted_at}"
        );
        assert_eq!(
            heard,
            (taken_at + 1..=last).collect::<Vec<_>>(),
            "{GAP_OR_DUPLICATE}"
        );
    });
}

/// A tab withdrawing its session after the host admitted a join, but before the join
/// subscribed, refuses the join, also when the tab published the session again meanwhile.
#[test_case(false; "withdrawn")]
#[test_case(true; "withdrawn_and_published_again")]
fn a_withdrawal_before_the_join_subscribed_refuses_it(published_again: bool) {
    super::isolated(|| {
        let mut held = None;
        let host = host(Serving::PublishedTab, |params| {
            held = Some(HeldJoins::hold(params));
        });
        let held = held.unwrap();
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (opener, publication) = opened(&host, Serving::PublishedTab, &cwd);
        let id = session_of(&opener);

        let joining = host
            .host
            .open_native(Open::Running { session: id }, TabParams::default());
        held.wait();
        drop(publication);
        let republished = published_again.then(|| publish(&host, id));
        held.release();
        let joined = smol::block_on(joining).map_err(|error| error.message);
        drop(republished);
        let refused = joined.as_ref().err().cloned();
        drop(joined);
        shut(host, opener);

        assert_eq!(refused.as_deref(), Some(NOT_SERVED), "{JOINED_WITHDRAWN}");
    });
}

/// A tab's session the tab never published, and a session the host does not run, are absent
/// to a join, as to every client of the host.
#[test_case(true; "unpublished_tab")]
#[test_case(false; "not_running")]
fn a_session_the_host_does_not_serve_is_absent_to_a_join(running: bool) {
    super::isolated(|| {
        let host = host(Serving::PublishedTab, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let opener = tab(&host, &cwd);
        let id = if running {
            session_of(&opener)
        } else {
            CaudraId::generate()
        };

        let refused = join(&host, id).err();
        shut(host, opener);

        assert_eq!(refused.as_deref(), Some(NOT_SERVED), "{PRIVATE_JOINED}");
    });
}

/// A join hands the host change stores and a recorder slot of its own, and the host uses
/// neither: the session the join reaches records with what its opener's runtime claimed.
#[test]
fn a_join_never_claims_the_session_with_what_it_hands_in() {
    super::isolated(|| {
        let host = host(Serving::Spawned, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let opener = open(&host, Open::New { cwd: cwd.clone() });
        let asked: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
        let asking = Arc::clone(&asked);
        let factory: ChangeServiceFactory = Arc::new(move |dir: &Path| {
            locked(&asking).push(dir.to_path_buf());
            None
        });
        let recorder = Arc::new(ArcSwapOption::empty());
        let tab = TabParams {
            runtime: TabRuntime {
                changes: Some(Arc::clone(&recorder)),
                ..TabRuntime::default()
            },
            change_stores: Some(ChangeStores::new(Some(factory))),
            ..TabParams::default()
        };

        let joined = smol::block_on(host.host.open_native(
            Open::Running {
                session: session_of(&opener),
            },
            tab,
        ));
        let refused = joined.as_ref().err().map(|error| error.message.clone());
        drop(joined);
        shut(host, opener);

        assert_eq!(refused, None);
        assert!(locked(&asked).is_empty(), "{CLAIMED}");
        assert!(recorder.load().is_none(), "{CLAIMED}");
    });
}
