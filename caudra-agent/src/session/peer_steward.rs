//! Keeps a session's peer registration in step with its runtime: what the session tells its
//! peers, the consumer-group work it takes or gives back, and the turn a lost item stops.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use arc_swap::ArcSwap;
use event_listener::{Event, EventListener};
use futures_lite::future;
use smol::Task;
use tracing::warn;

use crate::AgentMode;
use crate::headless::peer_name;
use crate::peers::PeerSession;
use crate::permissions::PermissionManager;

/// What only a session's front end knows of whether its peer may take messages and work. The
/// front end sets it, and the session's runtime tells its peers.
#[derive(Clone, Default)]
pub struct PeerHold(Arc<HoldState>);

#[derive(Default)]
struct HoldState {
    blocked: AtomicBool,
    paused: AtomicBool,
    changed: Event,
}

impl PeerHold {
    /// `blocked` holds what peers send and refuses the session's own sends, as for a session
    /// that waits on its person. `paused` only keeps the session from starting a turn for a
    /// peer message or group work, as while its front end shows a dialog.
    pub fn set(&self, blocked: bool, paused: bool) {
        let was_blocked = self.0.blocked.swap(blocked, Ordering::AcqRel);
        let was_paused = self.0.paused.swap(paused, Ordering::AcqRel);
        if was_blocked != blocked || was_paused != paused {
            self.0.changed.notify(usize::MAX);
        }
    }

    fn blocked(&self) -> bool {
        self.0.blocked.load(Ordering::Acquire)
    }

    fn paused(&self) -> bool {
        self.0.paused.load(Ordering::Acquire)
    }
}

/// The runtime's side of the session's peer registration.
pub(crate) struct PeerSteward {
    peer: PeerSession,
    hold: PeerHold,
    suppressed: AtomicBool,
    busy: AtomicBool,
    mode: Arc<ArcSwap<AgentMode>>,
    permissions: Arc<PermissionManager>,
}

impl PeerSteward {
    pub(crate) fn new(
        peer: PeerSession,
        hold: Option<PeerHold>,
        suppressed: bool,
        mode: Arc<ArcSwap<AgentMode>>,
        permissions: Arc<PermissionManager>,
    ) -> Arc<Self> {
        let steward = Arc::new(Self {
            peer,
            hold: hold.unwrap_or_default(),
            suppressed: AtomicBool::new(suppressed),
            busy: AtomicBool::new(false),
            mode,
            permissions,
        });
        steward.sync();
        steward
    }

    pub(crate) fn peer(&self) -> &PeerSession {
        &self.peer
    }

    /// Whether the session holds what its peers send and refuses its own sends.
    fn blocked(&self) -> bool {
        self.suppressed.load(Ordering::Acquire) || self.hold.blocked()
    }

    /// Whether a peer message or group work may start a turn, as far as the peer knows.
    pub(crate) fn takes_turns(&self) -> bool {
        !self.blocked() && !self.hold.paused()
    }

    /// Resolves once the front end changes its hold.
    pub(crate) fn changed(&self) -> EventListener {
        self.hold.0.changed.listen()
    }

    /// Tells the session's peers what it does now: busy, blocked, its mode and its permission
    /// mode. Nothing is sent while none of them changed.
    pub(crate) fn sync(&self) {
        self.publish(None);
    }

    /// Tells the session's peers it rests under `title`, its wakes held while `suppressed`.
    pub(crate) fn rest(&self, title: &str, suppressed: bool) {
        self.busy.store(false, Ordering::Release);
        self.suppressed.store(suppressed, Ordering::Release);
        self.publish(Some(peer_name(title)));
    }

    fn publish(&self, name: Option<String>) {
        let mut descriptor = self.peer.descriptor();
        let busy = self.busy.load(Ordering::Acquire);
        let blocked = self.blocked();
        let mode = AgentMode::clone(&self.mode.load());
        let permission_mode = self.permissions.mode();
        let name = name.unwrap_or_else(|| descriptor.name.clone());
        if descriptor.name == name
            && descriptor.busy == busy
            && descriptor.blocked == blocked
            && descriptor.mode == mode
            && descriptor.permission_mode == permission_mode
        {
            return;
        }
        descriptor.name = name;
        descriptor.busy = busy;
        descriptor.blocked = blocked;
        descriptor.mode = mode;
        descriptor.permission_mode = permission_mode;
        if let Err(error) = self.peer.update(descriptor) {
            warn!(%error, session = %self.peer.session_id(), "peer session update failed");
        }
    }

    /// Between runs: looks for group work while a turn for it may start (`admitted` by the
    /// scheduler, and nothing holds the peer), and gives back work no turn took in otherwise.
    pub(crate) fn offer_work(&self, admitted: bool) {
        if !admitted || !self.takes_turns() {
            self.peer.release_offered_work();
        } else if !self.peer.has_pending() {
            self.peer.poll_work();
        }
    }

    /// Tells the session's peers it is busy with a run it starts, its wakes held while
    /// `suppressed`. A run no peer woke gives back the work it was offered, which a run a peer
    /// woke takes in itself.
    pub(crate) fn started(&self, peer_woken: bool, suppressed: bool) {
        self.busy.store(true, Ordering::Release);
        self.suppressed.store(suppressed, Ordering::Release);
        if !peer_woken {
            self.peer.release_offered_work();
        }
        self.sync();
    }

    /// While the session runs, keeps its peers told of a changed hold and calls `stop` when the
    /// history takes back the item a turn works on.
    pub(crate) fn watch(self: &Arc<Self>, stop: impl Fn() + Send + 'static) -> Task<()> {
        let steward = Arc::clone(self);
        smol::spawn(async move {
            loop {
                let changed = steward.peer.notified();
                let held = steward.changed();
                if steward.peer.take_stop() && steward.busy.load(Ordering::Acquire) {
                    stop();
                }
                steward.sync();
                future::or(changed, held).await;
            }
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use caudra_config::PermissionsConfig;
    use smol::Timer;
    use test_case::test_case;

    use super::*;
    use crate::peers::{WorkSource, held_work};

    const TITLE: &str = "Nightly triage";
    const DEADLINE: Duration = Duration::from_secs(30);
    const TOLD: &str = "the descriptor must say what the session does";
    const MODE_TOLD: &str = "the descriptor must carry the session's mode";
    const OFFERED: &str = "offered work must wait only for a turn that may take it in";
    const STOPPED: &str = "a lost item must stop the run working on it";

    #[derive(Clone, Copy)]
    enum Change {
        Run,
        Rest,
        Hold,
        Pause,
        Suppress,
        Prompt,
    }

    fn build_mode() -> Arc<ArcSwap<AgentMode>> {
        Arc::new(ArcSwap::from_pointee(AgentMode::Build))
    }

    fn steward(peer: PeerSession, hold: Option<PeerHold>) -> Arc<PeerSteward> {
        steward_in(peer, hold, build_mode())
    }

    fn steward_in(
        peer: PeerSession,
        hold: Option<PeerHold>,
        mode: Arc<ArcSwap<AgentMode>>,
    ) -> Arc<PeerSteward> {
        PeerSteward::new(
            peer,
            hold,
            false,
            mode,
            Arc::new(PermissionManager::new_nonpersistent(
                PermissionsConfig::default(),
                PathBuf::new(),
                Arc::default(),
            )),
        )
    }

    #[test_case(Change::Run, (true, false, true) ; "a_run_marks_it_busy")]
    #[test_case(Change::Rest, (false, false, true) ; "a_rest_marks_it_idle")]
    #[test_case(Change::Hold, (false, true, false) ; "a_front_end_hold_blocks_it")]
    #[test_case(Change::Pause, (false, false, false) ; "a_front_end_pause_only_keeps_turns_off")]
    #[test_case(Change::Suppress, (false, true, false) ; "held_wakes_block_it")]
    #[test_case(Change::Prompt, (true, false, true) ; "a_prompted_run_unblocks_it")]
    fn the_descriptor_follows_the_session(change: Change, expected: (bool, bool, bool)) {
        smol::block_on(async {
            let held = held_work().await;
            let hold = PeerHold::default();
            let steward = steward(held.worker.clone(), Some(hold.clone()));
            match change {
                Change::Run => steward.started(true, false),
                Change::Rest => {
                    steward.started(true, false);
                    steward.rest(TITLE, false);
                }
                Change::Hold => hold.set(true, false),
                Change::Pause => hold.set(false, true),
                Change::Suppress => steward.rest(TITLE, true),
                Change::Prompt => {
                    steward.rest(TITLE, true);
                    steward.started(false, false);
                }
            }
            steward.sync();

            let descriptor = held.worker.descriptor();
            assert_eq!(
                (descriptor.busy, descriptor.blocked, steward.takes_turns()),
                expected,
                "{TOLD}"
            );
        });
    }

    #[test]
    fn the_descriptor_takes_the_sessions_mode() {
        smol::block_on(async {
            let held = held_work().await;
            let mode = build_mode();
            let steward = steward_in(held.worker.clone(), None, Arc::clone(&mode));
            mode.store(Arc::new(AgentMode::ReadOnly));
            steward.sync();

            assert_eq!(
                held.worker.descriptor().mode,
                AgentMode::ReadOnly,
                "{MODE_TOLD}"
            );
        });
    }

    #[test_case(true, false, true ; "kept_while_a_turn_may_take_it")]
    #[test_case(false, false, false ; "given_back_while_the_scheduler_starts_no_turn")]
    #[test_case(true, true, false ; "given_back_while_the_front_end_pauses_turns")]
    fn offered_work_waits_only_for_a_turn_that_may_take_it(
        admitted: bool,
        paused: bool,
        kept: bool,
    ) {
        smol::block_on(async {
            let source = WorkSource::new().await;
            let worker = source.member();
            source.publish().await;
            assert!(worker.acquire_work().await.unwrap());
            let hold = PeerHold::default();
            hold.set(false, paused);

            steward(worker.clone(), Some(hold)).offer_work(admitted);

            assert_eq!(worker.has_pending(), kept, "{OFFERED}");
        });
    }

    #[test_case(true ; "a_run_a_peer_woke_takes_it_in")]
    #[test_case(false ; "a_run_no_peer_woke_gives_it_back")]
    fn a_run_keeps_offered_work_only_when_a_peer_woke_it(peer_woken: bool) {
        smol::block_on(async {
            let source = WorkSource::new().await;
            let worker = source.member();
            source.publish().await;
            assert!(worker.acquire_work().await.unwrap());

            steward(worker.clone(), None).started(peer_woken, false);

            assert_eq!(worker.has_pending(), peer_woken, "{OFFERED}");
        });
    }

    #[test]
    fn a_lost_item_stops_the_run_working_on_it() {
        smol::block_on(async {
            let held = held_work().await;
            let steward = steward(held.worker.clone(), None);
            steward.started(true, false);
            let (stopped, stops) = flume::bounded(1);
            let _watch = steward.watch(move || {
                let _ = stopped.try_send(());
            });

            held.lose().await;

            let deadline = async {
                Timer::after(DEADLINE).await;
                panic!("{STOPPED} within {DEADLINE:?}");
            };
            future::or(async { stops.recv_async().await.unwrap() }, deadline).await;
        });
    }
}
