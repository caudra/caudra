//! Keeps a session's peer registration in step with its runtime: what the session tells its
//! peers, the consumer-group work it takes or gives back, the turn a lost item stops, and the
//! registration itself as the session moves.

use std::collections::HashMap;
use std::mem;
use std::path::Path;
#[cfg(all(test, unix))]
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use arc_swap::ArcSwap;
use caudra_config::MessagingConfig;
#[cfg(all(test, unix))]
use caudra_config::PermissionsConfig;
use caudra_config::spaces::SpaceContext;
use caudra_storage::id::ControllerId;
use caudra_storage::sessions::StoredPeerControls;
use event_listener::{Event, EventListener};
use futures_lite::future;
use serde_json::json;
use smol::Task;
use tracing::warn;

use crate::AgentMode;
use crate::headless::{Live, peer_name};
use crate::hooks::handle::HookHandle;
use crate::peers::hub::ControlSaver;
use crate::peers::{PeerAgent, PeerDescriptor, PeerHost, PeerSession, ScreenerSource, SpanSink};
use crate::permissions::PermissionManager;

const MAIL_SURFACE_KEY: &str = "surface";
const MAIL_SURFACE: &str = "peer_mail";

/// What only a session's front end and its other controllers know of whether its peer may take
/// messages and work. They set it, and the session's runtime tells its peers.
#[derive(Clone, Default)]
pub struct PeerHold(Arc<HoldState>);

#[derive(Default)]
struct HoldState {
    blocked: AtomicBool,
    paused: AtomicBool,
    /// What each other controller holds, as `(blocked, paused)`, while it holds anything.
    controllers: Mutex<HashMap<ControllerId, (bool, bool)>>,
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

    /// [`Self::set`] for `controller`, other than the front end, until it sets neither.
    pub fn hold(&self, controller: ControllerId, blocked: bool, paused: bool) {
        let mut controllers = self.controllers();
        let previous = if blocked || paused {
            controllers.insert(controller, (blocked, paused))
        } else {
            controllers.remove(&controller)
        };
        drop(controllers);
        if previous.unwrap_or_default() != (blocked, paused) {
            self.0.changed.notify(usize::MAX);
        }
    }

    fn controllers(&self) -> MutexGuard<'_, HashMap<ControllerId, (bool, bool)>> {
        self.0
            .controllers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn blocked(&self) -> bool {
        self.0.blocked.load(Ordering::Acquire)
            || self.controllers().values().any(|(blocked, _)| *blocked)
    }

    pub fn paused(&self) -> bool {
        self.0.paused.load(Ordering::Acquire)
            || self.controllers().values().any(|(_, paused)| *paused)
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

    /// Tells the session's peers it rests under `title`, its wakes held while `suppressed`. A
    /// session whose first real title this is answers to the name it spells from now on.
    pub(crate) fn rest(&self, title: &str, suppressed: bool) {
        self.busy.store(false, Ordering::Release);
        self.suppressed.store(suppressed, Ordering::Release);
        let name = peer_name(title);
        if let Err(error) = self.peer.adopt_title(&name) {
            warn!(%error, session = %self.peer.session_id(), "messaging name not taken from the title");
        }
        self.publish(Some(name));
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
    /// history takes back the item a turn works on, or guidance interrupts its commission.
    fn watch(self: &Arc<Self>, stop: impl Fn(RunStop) + Send + 'static) -> Task<()> {
        let steward = Arc::clone(self);
        smol::spawn(async move {
            loop {
                let changed = steward.peer.notified();
                let held = steward.changed();
                let running = steward.busy.load(Ordering::Acquire);
                let lost = steward.peer.take_stop() && running;
                if lost {
                    stop(RunStop::Lost);
                }
                if steward.peer.take_interrupt(running && !lost) {
                    stop(RunStop::Guided);
                }
                steward.sync();
                future::or(changed, held).await;
            }
        })
    }

    fn suppressed(&self) -> bool {
        self.suppressed.load(Ordering::Acquire)
    }
}

/// Why the run working on `peer`'s work stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunStop {
    /// The history took back the item it works on.
    Lost,
    /// Guidance on its commission stops only its step: the work and the
    /// queue behind the run stay.
    Guided,
}

/// Stops the run working on `peer`'s work.
pub(crate) type PeerStop = Arc<dyn Fn(&PeerSession, RunStop) + Send + Sync>;

/// What the session registers its peer with, each time it does.
pub(crate) struct PeerRegistrar {
    pub(crate) host: Arc<PeerHost>,
    pub(crate) messaging: MessagingConfig,
    pub(crate) hold: Option<PeerHold>,
    pub(crate) mode: Arc<ArcSwap<AgentMode>>,
    pub(crate) permissions: Arc<PermissionManager>,
    pub(crate) hooks: Live<HookHandle>,
    /// The persistent agent the session runs as.
    pub(crate) agent: Option<PeerAgent>,
    pub(crate) stop: PeerStop,
    /// Publishes the commission markers the registration writes.
    pub(crate) spans: SpanSink,
    /// Saves the memberships the hub's owner changes, as the session saves
    /// its own.
    pub(crate) control_saver: ControlSaver,
}

impl PeerRegistrar {
    /// Registers `descriptor` under `controls`, so its peers reach the session. A failure leaves
    /// the session without peers, which the log and `notices` say.
    fn register(
        &self,
        descriptor: PeerDescriptor,
        controls: Option<StoredPeerControls>,
        suppressed: bool,
        notices: &mut Vec<PeerNotice>,
    ) -> Option<LivePeer> {
        let session_id = descriptor.session_id;
        let permissions = Arc::clone(&self.permissions);
        let screener: ScreenerSource = Arc::new(move || {
            let decisions = permissions.decisions()?;
            Some((
                decisions,
                permissions.decision_context(json!({MAIL_SURFACE_KEY: MAIL_SURFACE})),
            ))
        });
        let registered = self.host.register_in(
            descriptor,
            &self.messaging,
            controls,
            self.agent.as_ref(),
            Some(screener),
            self.permissions
                .space()
                .unwrap_or_else(SpaceContext::detached),
        );
        let peer = registered
            .inspect_err(|error| {
                warn!(%error, session = %session_id, "agent messaging registration unavailable");
                notices.push(PeerNotice::Unregistered(error.clone()));
            })
            .ok()?;
        if self.agent.is_some() {
            let restoring = peer.clone();
            smol::spawn(async move {
                if let Err(error) = restoring.restore_admitted().await {
                    warn!(%error, session = %session_id, "kept hub mail not restored; the hub delivers it again");
                }
            })
            .detach();
        }
        peer.set_span_sink(Arc::clone(&self.spans));
        peer.set_control_saver(Arc::clone(&self.control_saver));
        if let Err(error) = peer.claim_handle() {
            warn!(%error, session = %session_id, "agent messaging name unavailable");
            notices.push(PeerNotice::Unnamed(error));
        }
        if let Some(hooks) = self.hooks.current() {
            hooks.attach_messaging(Some(peer.clone()));
            peer.set_observer(Some(hooks.message_observer()));
        }
        let steward = PeerSteward::new(
            peer.clone(),
            self.hold.clone(),
            suppressed,
            Arc::clone(&self.mode),
            Arc::clone(&self.permissions),
        );
        let stop = Arc::clone(&self.stop);
        let watch = steward.watch(move |why| stop(&peer, why));
        Some(LivePeer {
            steward,
            _watch: watch,
        })
    }
}

struct LivePeer {
    steward: Arc<PeerSteward>,
    _watch: Task<()>,
}

/// What went wrong as the session registered its peer, for its front end to show.
#[derive(Debug, PartialEq, Eq)]
pub enum PeerNotice {
    /// The session has no peer: why its registration failed.
    Unregistered(String),
    /// The session's peer took no messaging name, or another than its own: why.
    Unnamed(String),
}

/// What a closed registration leaves for the next one.
struct ClosedPeer {
    descriptor: PeerDescriptor,
    controls: StoredPeerControls,
    suppressed: bool,
    wakes_suppressed: bool,
}

#[derive(Default)]
struct SlotState {
    registrar: Option<PeerRegistrar>,
    live: Option<LivePeer>,
    closed: Option<ClosedPeer>,
    notices: Vec<PeerNotice>,
}

/// The session's live peer registration, which follows the session as it moves: a move
/// registers it again where the session works.
/// A session that never messages has an empty slot.
#[derive(Clone, Default)]
pub struct PeerSlot(Arc<SlotInner>);

#[derive(Default)]
struct SlotInner {
    state: Mutex<SlotState>,
    changed: Event,
}

impl PeerSlot {
    /// Registers the session's peer through `registrar`, which every later registration uses.
    pub(crate) fn start(
        registrar: PeerRegistrar,
        descriptor: PeerDescriptor,
        controls: Option<StoredPeerControls>,
        suppressed: bool,
    ) -> Self {
        let mut notices = Vec::new();
        let live = registrar.register(descriptor, controls, suppressed, &mut notices);
        Self(Arc::new(SlotInner {
            state: Mutex::new(SlotState {
                registrar: Some(registrar),
                live,
                closed: None,
                notices,
            }),
            changed: Event::new(),
        }))
    }

    /// The registration the session has now.
    pub fn current(&self) -> Option<PeerSession> {
        self.state()
            .live
            .as_ref()
            .map(|live| live.steward.peer().clone())
    }

    /// The controls the session's registration has, or had when it closed.
    pub fn controls(&self) -> Option<StoredPeerControls> {
        let state = self.state();
        match (&state.live, &state.closed) {
            (Some(live), _) => Some(live.steward.peer().controls()),
            (None, closed) => closed.as_ref().map(|closed| closed.controls.clone()),
        }
    }

    pub(crate) fn steward(&self) -> Option<Arc<PeerSteward>> {
        self.state()
            .live
            .as_ref()
            .map(|live| Arc::clone(&live.steward))
    }

    /// What went wrong as the session registered its peer since the last call.
    pub fn take_notices(&self) -> Vec<PeerNotice> {
        mem::take(&mut self.state().notices)
    }

    /// Resolves once the session registers or closes its peer.
    pub(crate) fn changed(&self) -> EventListener {
        self.0.changed.listen()
    }

    /// Closes the registration, so no peer reaches the session until [`Self::open`]. What waits
    /// for it is dropped and its senders told so. Returns the registration it closed.
    pub fn close(&self) -> Option<PeerSession> {
        let mut state = self.state();
        let live = state.live.take()?;
        let peer = live.steward.peer().clone();
        let mut descriptor = peer.descriptor();
        descriptor.blocked = true;
        if let Err(error) = peer.update(descriptor.clone()) {
            warn!(%error, session = %peer.session_id(), "peer session update failed");
        }
        state.closed = Some(ClosedPeer {
            descriptor,
            controls: peer.controls(),
            suppressed: live.steward.suppressed(),
            wakes_suppressed: peer.wakes_suppressed(),
        });
        if let Some(hooks) = state
            .registrar
            .as_ref()
            .and_then(|registrar| registrar.hooks.current())
        {
            hooks.attach_messaging(None);
        }
        peer.set_observer(None);
        peer.close();
        drop(state);
        self.0.changed.notify(usize::MAX);
        Some(peer)
    }

    /// Registers the session again where [`Self::close`] left it, with the controls it had.
    pub fn open(&self) {
        self.reopen(None);
    }

    /// Registers the session again at `cwd`, closing the registration it has.
    pub(crate) fn relocate(&self, cwd: &Path) {
        self.close();
        self.reopen(Some(cwd));
    }

    fn reopen(&self, cwd: Option<&Path>) {
        let mut state = self.state();
        let SlotState {
            registrar: Some(registrar),
            live: live @ None,
            closed: Some(closed),
            notices,
        } = &mut *state
        else {
            return;
        };
        if let Some(cwd) = cwd {
            closed.descriptor.cwd = cwd.to_path_buf();
        }
        let Some(registered) = registrar.register(
            closed.descriptor.clone(),
            Some(closed.controls.clone()),
            closed.suppressed,
            notices,
        ) else {
            return;
        };
        if closed.wakes_suppressed {
            registered.steward.peer().suppress_wakes();
        }
        *live = Some(registered);
        state.closed = None;
        drop(state);
        self.0.changed.notify(usize::MAX);
    }

    /// Closes the registration for good, as the session ends.
    pub(crate) fn shut(&self) {
        let mut state = self.state();
        state.registrar = None;
        if let Some(live) = state.live.take() {
            let peer = live.steward.peer();
            peer.set_observer(None);
            peer.close();
        }
    }

    fn state(&self) -> MutexGuard<'_, SlotState> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(all(test, unix))]
impl PeerSlot {
    /// A slot whose registration is `peer`, as a session that registered it holds it.
    pub(crate) fn holding(peer: PeerSession) -> Self {
        let steward = PeerSteward::new(
            peer,
            None,
            false,
            Arc::new(ArcSwap::from_pointee(AgentMode::Build)),
            Arc::new(PermissionManager::new_nonpersistent(
                PermissionsConfig::default(),
                PathBuf::new(),
                Arc::default(),
            )),
        );
        Self(Arc::new(SlotInner {
            state: Mutex::new(SlotState {
                live: Some(LivePeer {
                    _watch: steward.watch(|_| {}),
                    steward,
                }),
                ..SlotState::default()
            }),
            changed: Event::new(),
        }))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::Duration;

    use caudra_storage::sessions::DEFAULT_TITLE;
    use smol::Timer;
    use test_case::test_case;

    use super::*;
    use crate::peers::{WorkSource, held_work};

    const TITLE: &str = "Nightly triage";
    const TITLED_HANDLE: &str = "peer_nightly-triage";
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
    fn a_rest_under_the_first_real_title_takes_the_name_it_spells() {
        smol::block_on(async {
            let held = held_work().await;
            let mut untitled = held.worker.descriptor();
            untitled.name = DEFAULT_TITLE.into();
            held.worker.update(untitled).unwrap();
            held.worker.claim_handle().unwrap();
            let steward = steward(held.worker.clone(), None);

            steward.rest(TITLE, false);

            assert_eq!(held.worker.handle().as_deref(), Some(TITLED_HANDLE));
            assert_eq!(held.worker.descriptor().name, TITLE);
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
            let _watch = steward.watch(move |why| {
                let _ = stopped.try_send(why);
            });

            held.lose().await;

            let deadline = async {
                Timer::after(DEADLINE).await;
                panic!("{STOPPED} within {DEADLINE:?}");
            };
            let why = future::or(async { stops.recv_async().await.unwrap() }, deadline).await;
            assert_eq!(why, RunStop::Lost, "{STOPPED}");
        });
    }

    #[test]
    fn guidance_stops_only_the_running_step() {
        smol::block_on(async {
            let held = held_work().await;
            let steward = steward(held.worker.clone(), None);
            steward.started(true, false);
            let (stopped, stops) = flume::bounded(1);
            let _watch = steward.watch(move |why| {
                let _ = stopped.try_send(why);
            });

            held.worker.interrupt_turn();

            let deadline = async {
                Timer::after(DEADLINE).await;
                panic!("{STOPPED} within {DEADLINE:?}");
            };
            let why = future::or(async { stops.recv_async().await.unwrap() }, deadline).await;
            assert_eq!(why, RunStop::Guided, "{STOPPED}");
            assert!(held.worker.take_interrupted(), "{STOPPED}");
        });
    }
}
