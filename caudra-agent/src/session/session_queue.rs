//! The queue of a session whose runtime numbers its own runs, as its hosts
//! submit to it. Items wait under a generation instead of a run id: a cancel
//! moves past the generation its run started in, so everything queued behind
//! that run is dropped at the next claim, as the TUI drops what waited behind
//! a cancelled run.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_storage::id::CaudraId;
use caudra_storage::sessions::{SessionMeta, StoredPromptAdmission};

use crate::session::control::{
    ControlError, Controller, PendingPrompt, QueueControl, QueueEntrySnapshot, QueueItem,
    QueueLane, QueueListing, QueueRemoval, QueueWithdrawal,
};
use crate::session::queue::{QueueReceiver, QueueSender};
use crate::{AgentInput, AgentMode, PromptAdmission, QueueDelivery, QueueItemId};

#[derive(Default)]
pub struct QueueGenerations {
    current: AtomicU64,
    running: AtomicU64,
}

impl QueueGenerations {
    /// The generation new items wait under, and the oldest a claim takes.
    pub fn current(&self) -> u64 {
        self.current.load(Ordering::Acquire)
    }

    /// Records that a run starts now, under the current generation.
    pub fn run_started(&self) -> u64 {
        let generation = self.current();
        self.running.store(generation, Ordering::Release);
        generation
    }

    /// Calls off everything queued behind the running run.
    pub fn call_off(&self) {
        self.advance_to(self.running.load(Ordering::Acquire) + 1);
    }

    fn advance_to(&self, generation: u64) {
        self.current.fetch_max(generation, Ordering::AcqRel);
    }
}

/// A prompt a reopened session brought back from its saved queue. The run it
/// waited behind is gone, so it waits for a host to send it again.
struct HeldPrompt {
    id: QueueItemId,
    prompt: PendingPrompt,
}

/// The mode the session runs its next prompt in, when one was selected.
pub type ModeRoute = Arc<dyn Fn() -> Option<AgentMode> + Send + Sync>;

#[derive(Clone)]
pub struct SessionQueue {
    sender: QueueSender,
    generations: Arc<QueueGenerations>,
    route: ModeRoute,
    held: Arc<Mutex<Vec<HeldPrompt>>>,
    /// Set while a removal holds the session's worktree.
    removing: Arc<AtomicBool>,
    /// How many times a removal began or ended holding the runs the session starts on its own
    /// account: odd while one holds them.
    vacates: Arc<AtomicU64>,
    /// The controllers that gate each queued turn on facts only they hold, and whether each
    /// let the next one go.
    turn_gates: Arc<Mutex<HashMap<CaudraId, bool>>>,
    /// The controllers that say apart from their turn gate whether a run nobody prompted may
    /// start. One that never says follows its turn gate.
    automatic_gates: Arc<Mutex<AutomaticGates>>,
}

#[derive(Default)]
struct AutomaticGates {
    /// Whether each controller lets the next run nobody prompted go.
    ready: HashMap<CaudraId, bool>,
    /// The run that started last, which a controller must have heard of to let the next go.
    started: Option<u64>,
}

impl AutomaticGates {
    fn hold(&mut self) {
        self.ready.values_mut().for_each(|ready| *ready = false);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SessionQueue {
    /// Prompts wait in the mode `route` selects when they are queued, so a
    /// steer reaches a run only in the mode the session was in when it came.
    pub fn new(sender: QueueSender, generations: Arc<QueueGenerations>, route: ModeRoute) -> Self {
        Self {
            sender,
            generations,
            route,
            held: Arc::default(),
            removing: Arc::default(),
            vacates: Arc::default(),
            turn_gates: Arc::default(),
            automatic_gates: Arc::default(),
        }
    }

    fn routed(&self, mut input: AgentInput) -> AgentInput {
        if let Some(mode) = (self.route)() {
            input.mode = mode;
        }
        input
    }

    pub fn sender(&self) -> &QueueSender {
        &self.sender
    }

    pub fn generations(&self) -> &Arc<QueueGenerations> {
        &self.generations
    }

    /// Queues `input` to wait its turn, or to steer the running run.
    pub fn submit(
        &self,
        input: AgentInput,
        admission: PromptAdmission,
        controller: Option<Controller>,
    ) -> Result<QueueItemId, ControlError> {
        self.ensure_open()?;
        Ok(self.sender.push(QueueItem::prepared(
            self.routed(input),
            self.generations.current(),
            admission,
            controller,
        )))
    }

    /// Queues `input` to replace the running run: it takes the place of any
    /// interrupt still waiting and keeps the rest of the queue through the
    /// cancel that ends that run.
    pub fn interrupt(
        &self,
        input: AgentInput,
        controller: Option<Controller>,
    ) -> Result<QueueItemId, ControlError> {
        self.ensure_open()?;
        let generation = self.generations.current();
        let item = QueueItem::prepared(
            self.routed(input),
            generation,
            PromptAdmission::Interrupt,
            controller,
        );
        let (id, _) = self.sender.replace(generation, generation + 1, item);
        self.generations.advance_to(generation + 1);
        Ok(id)
    }

    pub fn prompt(&self, input: AgentInput) -> Result<QueueItemId, ControlError> {
        self.submit(input, PromptAdmission::Queue, None)
    }

    pub fn steer(&self, input: AgentInput) -> Result<QueueItemId, ControlError> {
        self.submit(input, PromptAdmission::Steer, None)
    }

    pub fn compact(
        &self,
        message_id: Option<CaudraId>,
        controller: Option<Controller>,
    ) -> Result<QueueItemId, ControlError> {
        self.ensure_open()?;
        Ok(self.sender.push(QueueItem::Compact {
            run_id: self.generations.current(),
            message_id,
            controller,
        }))
    }

    fn ensure_open(&self) -> Result<(), ControlError> {
        if self.sender.is_closed() {
            return Err(ControlError::Closed);
        }
        if self.removing.load(Ordering::Acquire) {
            return Err(ControlError::BeingRemoved);
        }
        Ok(())
    }

    /// Refuses every prompt from now on with [`ControlError::BeingRemoved`].
    /// False when a removal already did.
    pub fn fence(&self) -> bool {
        !self.removing.swap(true, Ordering::AcqRel)
    }

    pub fn lift_fence(&self) {
        self.removing.store(false, Ordering::Release);
    }

    /// Holds every run the session would start on its own account (wakes, automation
    /// deliveries, goal check-ins and kickoffs) while a removal decides whether the session
    /// leaves, until [`Self::end_vacate`].
    pub fn begin_vacate(&self) {
        self.step_vacate(false);
    }

    /// Lets the runs [`Self::begin_vacate`] held go, the session staying, and wakes the runtime
    /// to start what they owe.
    pub fn end_vacate(&self) {
        self.step_vacate(true);
    }

    fn step_vacate(&self, from_vacating: bool) {
        let stepped = self
            .vacates
            .try_update(Ordering::AcqRel, Ordering::Acquire, |vacates| {
                (vacates % 2 == u64::from(from_vacating)).then_some(vacates + 1)
            });
        if stepped.is_ok() {
            self.sender.wake_dispatch();
        }
    }

    /// Whether a removal holds the runs the session starts on its own account.
    pub fn vacating(&self) -> bool {
        self.vacate_steps() % 2 == 1
    }

    /// How many times a removal began or ended its hold, so a runtime waiting through both
    /// still sees the hold was lifted.
    pub(crate) fn vacate_steps(&self) -> u64 {
        self.vacates.load(Ordering::Acquire)
    }

    /// Where `id` stands among what will run, counting from one.
    pub fn position(&self, id: QueueItemId) -> usize {
        self.sender
            .entries(|candidate, _, _| candidate)
            .iter()
            .position(|candidate| *candidate == id)
            .map_or(0, |index| index + 1)
    }

    /// Calls off everything queued behind the running run, and drops it now.
    pub fn call_off(&self) {
        self.generations.call_off();
        self.sender.drop_below(self.generations.current());
    }

    pub fn remove(&self, id: QueueItemId) -> Option<QueueRemoval> {
        if let Some(item) = self.sender.remove_id(id) {
            let removal = QueueRemoval {
                id,
                message_id: item.message_id(),
            };
            self.sender.announce_removal(removal.clone());
            return Some(removal);
        }
        let mut held = lock(&self.held);
        let index = held.iter().position(|held| held.id == id)?;
        held.remove(index);
        drop(held);
        self.sender.revision().advance();
        Some(QueueRemoval {
            id,
            message_id: None,
        })
    }

    /// Takes back every prompt no run has started, and says how many.
    pub fn withdraw_prompts(&self) -> usize {
        self.sender
            .entries(|id, item, _| {
                matches!(
                    item,
                    QueueItem::Message {
                        admission: PromptAdmission::Queue,
                        ..
                    }
                )
                .then_some(id)
            })
            .into_iter()
            .flatten()
            .filter(|id| self.remove(*id).is_some())
            .count()
    }

    pub fn withdraw_controller(&self, controller: CaudraId) -> QueueWithdrawal {
        let removed = self
            .entries()
            .into_iter()
            .filter(|entry| {
                entry
                    .controller
                    .as_ref()
                    .is_some_and(|owner| owner.id == controller)
            })
            .filter_map(|entry| self.remove(entry.id))
            .collect();
        let mut gates = lock(&self.turn_gates);
        if gates.remove(&controller).is_some() {
            if gates.is_empty() {
                self.sender.release_next_turn_locked();
            } else {
                self.sender
                    .allow_next_turn_locked(gates.values().all(|ready| *ready));
            }
        }
        drop(gates);
        lock(&self.automatic_gates).ready.remove(&controller);
        self.sender.wake_dispatch();
        QueueWithdrawal {
            revision: self.sender.revision().get(),
            removed,
        }
    }

    /// Gates queued turns on `controller`, which lets the next one go once `ready`: from then on
    /// each claim holds the turn after it until every gating controller lets it go again, as
    /// the TUI's own loop does. Withdrawing the controller lifts its gate.
    pub fn allow_next_turn(&self, controller: CaudraId, ready: bool) {
        let _dispatch = self.sender.lock_dispatch();
        let mut gates = lock(&self.turn_gates);
        gates.insert(controller, ready);
        self.sender
            .allow_next_turn_locked(gates.values().all(|ready| *ready));
    }

    /// Whether any controller gates the session's turns.
    pub fn turn_gated(&self) -> bool {
        !lock(&self.turn_gates).is_empty()
    }

    /// Whether a gating controller holds the next queued turn.
    pub fn turn_held(&self) -> bool {
        lock(&self.turn_gates).values().any(|ready| !ready)
    }

    /// Lets `controller` say whether a run nobody prompted may start, apart from what it says
    /// of the next queued turn: a front end that holds its queued turns while session work
    /// settles still lets the wake that delivers that work go. It lets one go only once it has
    /// `heard` of the run that started last, so a word it said before that run is not taken
    /// for one about what the run left.
    pub fn allow_automatic_runs(&self, controller: CaudraId, ready: bool, heard: Option<u64>) {
        let mut gates = lock(&self.automatic_gates);
        let ready = ready && heard >= gates.started;
        let previous = gates.ready.insert(controller, ready);
        drop(gates);
        if ready && previous != Some(true) {
            self.sender.wake_dispatch();
        }
    }

    /// Whether a gating controller holds the next run nobody prompted: by what it said of
    /// those runs, else by what it said of the next queued turn.
    pub fn automatic_held(&self) -> bool {
        let automatic = lock(&self.automatic_gates);
        automatic.ready.values().any(|ready| !ready)
            || lock(&self.turn_gates)
                .iter()
                .any(|(controller, ready)| !ready && !automatic.ready.contains_key(controller))
    }

    /// Holds the turn after the one just claimed until every gating controller lets it go,
    /// and the next run nobody prompted with it.
    pub fn hold_gated_turn(&self, receiver: &QueueReceiver) {
        let mut gates = lock(&self.turn_gates);
        if gates.is_empty() {
            return;
        }
        gates.values_mut().for_each(|ready| *ready = false);
        receiver.hold_next_turn();
        drop(gates);
        lock(&self.automatic_gates).hold();
    }

    /// Holds the next run nobody prompted until every controller that gates those runs heard
    /// of `run_id`, which starts now, and lets it go.
    pub fn hold_automatic_runs(&self, run_id: u64) {
        let mut gates = lock(&self.automatic_gates);
        gates.started = gates.started.max(Some(run_id));
        gates.hold();
    }

    /// Moves a waiting prompt to the held lane, where it waits for a host.
    pub fn hold(&self, id: QueueItemId) -> bool {
        let holdable = self.sender.entries(|candidate, item, editing| {
            candidate == id
                && !editing
                && matches!(
                    item,
                    QueueItem::Message {
                        admission: PromptAdmission::Queue | PromptAdmission::Steer,
                        displayed: false,
                        ..
                    }
                )
        });
        if !holdable.into_iter().any(|holdable| holdable) {
            return false;
        }
        let Some(item) = self.sender.remove_id(id) else {
            return false;
        };
        let Some(prompt) = item.pending_prompt() else {
            return false;
        };
        lock(&self.held).push(HeldPrompt { id, prompt });
        true
    }

    pub fn entries(&self) -> Vec<QueueEntrySnapshot> {
        let mut entries = self.sender.snapshot_entries();
        entries.extend(lock(&self.held).iter().map(|held| QueueEntrySnapshot {
            id: held.id,
            message_id: None,
            lane: QueueLane::Held,
            controller: held.prompt.controller.clone(),
            summary: held.prompt.text.clone(),
            editing: false,
        }));
        entries
    }

    pub fn listing(&self) -> QueueListing {
        QueueListing {
            revision: self.sender.revision().get(),
            delivery: self.sender.delivery(),
            entries: self.entries(),
        }
    }

    /// Writes what waits into `meta`, the way the TUI saves its queue.
    pub fn save(&self, meta: &mut SessionMeta) {
        let queued = self.sender.pending_prompts();
        meta.queued_messages = queued.iter().map(PendingPrompt::stored).collect();
        meta.queued_message_admissions =
            queued.iter().map(PendingPrompt::stored_admission).collect();
        meta.queued_messages_together = self.sender.delivery() == QueueDelivery::TogetherNextTurn;
        meta.held_queued_messages = lock(&self.held)
            .iter()
            .map(|held| held.prompt.stored())
            .collect();
    }

    /// Brings back what `meta` saved, all of it held: the runs it waited
    /// behind are gone, so only a host decides when it is sent.
    pub fn restore(&self, meta: &SessionMeta) {
        let queued = meta
            .queued_messages
            .iter()
            .enumerate()
            .map(|(index, prompt)| {
                let admission = meta
                    .queued_message_admissions
                    .get(index)
                    .copied()
                    .unwrap_or_default();
                PendingPrompt::from_stored(prompt, admission)
            });
        let held = meta
            .held_queued_messages
            .iter()
            .map(|prompt| PendingPrompt::from_stored(prompt, StoredPromptAdmission::Queue))
            .chain(queued)
            .map(|prompt| HeldPrompt {
                id: QueueItemId::new(),
                prompt,
            });
        lock(&self.held).extend(held);
        self.sender.set_delivery(if meta.queued_messages_together {
            QueueDelivery::TogetherNextTurn
        } else {
            QueueDelivery::Separate
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::thread;

    use test_case::test_case;

    use super::*;
    use crate::session::queue::{QueueReceiver, queue};
    use crate::session::{SessionEvents, SessionSnapshot};

    const CONTENDERS: usize = 2;
    const STARTED_RUN: u64 = 5;
    const LISTED: &str = "an attach snapshot must list the queue as it stood, held lane included";

    fn input() -> AgentInput {
        AgentInput {
            message: String::new(),
            message_id: Some(CaudraId::generate()),
            mode: AgentMode::Build,
            plan: None,
            images: Vec::new(),
            documents: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            preamble: Vec::new(),
            thinking: Default::default(),
            fast: false,
            prompt: None,
            resume: false,
        }
    }

    /// A queue that records every removal it announces.
    fn announcing() -> (SessionQueue, QueueReceiver, Arc<Mutex<Vec<QueueItemId>>>) {
        let (sender, receiver) = queue();
        let announced = Arc::<Mutex<Vec<QueueItemId>>>::default();
        sender.announce_removals({
            let announced = Arc::clone(&announced);
            Arc::new(move |removal: QueueRemoval| lock(&announced).push(removal.id))
        });
        let queue = SessionQueue::new(sender, Arc::default(), Arc::new(|| None));
        (queue, receiver, announced)
    }

    fn claimed_ids(receiver: &QueueReceiver) -> Vec<QueueItemId> {
        receiver
            .claim_idle(0)
            .into_iter()
            .map(|(id, _)| id)
            .collect()
    }

    #[test]
    fn a_cancel_announces_what_waited_behind_the_run_and_keeps_what_came_after() {
        let (queue, receiver, announced) = announcing();
        queue.generations().run_started();
        let behind = queue.prompt(input()).unwrap();
        let compact = queue.compact(None, None).unwrap();

        queue.call_off();
        let after = queue.prompt(input()).unwrap();

        assert_eq!(*lock(&announced), [behind, compact]);
        assert_eq!(claimed_ids(&receiver), [after]);
    }

    #[test]
    fn a_removal_racing_a_claim_leaves_the_item_to_exactly_one() {
        let (queue, receiver, announced) = announcing();
        let id = queue.prompt(input()).unwrap();
        let start = Barrier::new(CONTENDERS);

        let (removed, claimed) = thread::scope(|scope| {
            let remover = scope.spawn(|| {
                start.wait();
                queue.remove(id).is_some()
            });
            start.wait();
            let claimed = claimed_ids(&receiver);
            (remover.join().unwrap(), claimed)
        });

        assert_ne!(removed, claimed == [id]);
        assert_eq!(*lock(&announced) == [id], removed);
    }

    #[test]
    fn a_second_interrupt_announces_the_first_and_runs_ahead_of_the_queue() {
        let (queue, receiver, announced) = announcing();
        let queued = queue.prompt(input()).unwrap();
        let first = queue.interrupt(input(), None).unwrap();

        let second = queue.interrupt(input(), None).unwrap();

        assert_eq!(*lock(&announced), [first]);
        assert_eq!(claimed_ids(&receiver), [second]);
        assert_eq!(claimed_ids(&receiver), [queued]);
    }

    #[test]
    fn an_attach_snapshot_lists_the_queue_its_hub_tracks() {
        let (queue, receiver, _) = announcing();
        let hub = SessionEvents::new(SessionSnapshot::default());
        hub.list_queue(queue.clone());
        let held = queue.prompt(input()).unwrap();
        assert!(queue.hold(held));
        let waiting = queue.prompt(input()).unwrap();
        let rows = |snapshot: SessionSnapshot| {
            let listing = snapshot.queue.expect(LISTED);
            assert_eq!(snapshot.queue_revision, Some(listing.revision), "{LISTED}");
            let lanes: Vec<_> = listing
                .entries
                .iter()
                .map(|entry| (entry.id, entry.lane.clone()))
                .collect();
            (listing.revision, lanes)
        };

        let (attached, lanes) = rows(hub.subscribe().snapshot);
        assert_eq!(
            lanes,
            [(waiting, QueueLane::Queue), (held, QueueLane::Held)],
            "{LISTED}"
        );
        assert_eq!(claimed_ids(&receiver), [waiting]);
        let (claimed, lanes) = rows(hub.subscribe().snapshot);

        assert_eq!(lanes, [(held, QueueLane::Held)], "{LISTED}");
        assert!(claimed > attached, "{LISTED}");
    }

    #[test_case(true, None => false ; "a_controller_that_says_nothing_follows_its_ready_turn")]
    #[test_case(false, None => true ; "a_controller_that_says_nothing_follows_its_held_turn")]
    #[test_case(false, Some(true) => false ; "a_held_turn_lets_a_ready_automatic_run_go")]
    #[test_case(true, Some(false) => true ; "a_ready_turn_keeps_a_held_automatic_run")]
    fn an_automatic_run_waits_on_what_its_controller_said(
        turn_ready: bool,
        automatic_ready: Option<bool>,
    ) -> bool {
        let (queue, _receiver, _) = announcing();
        let controller = CaudraId::generate();
        queue.allow_next_turn(controller, turn_ready);
        if let Some(ready) = automatic_ready {
            queue.allow_automatic_runs(controller, ready, None);
        }
        queue.automatic_held()
    }

    #[test]
    fn a_started_run_holds_the_next_automatic_one_only_for_a_controller_that_gates_them() {
        let (queue, receiver, _) = announcing();
        let (turns, automatic) = (CaudraId::generate(), CaudraId::generate());
        queue.allow_next_turn(turns, true);
        queue.allow_automatic_runs(automatic, true, None);

        queue.hold_automatic_runs(STARTED_RUN);
        let held_by_a_start = queue.automatic_held();
        queue.withdraw_controller(automatic);
        let held_once_withdrawn = queue.automatic_held();
        queue.allow_automatic_runs(automatic, true, Some(STARTED_RUN));
        queue.hold_gated_turn(&receiver);
        queue.allow_next_turn(turns, true);
        let held_by_a_claim = queue.automatic_held();
        queue.allow_automatic_runs(automatic, true, Some(STARTED_RUN));

        assert!(held_by_a_start);
        assert!(!held_once_withdrawn);
        assert!(held_by_a_claim);
        assert!(!queue.automatic_held());
    }

    #[test_case(None => true ; "a_controller_that_heard_of_no_run_keeps_them_held")]
    #[test_case(Some(STARTED_RUN - 1) => true ; "a_controller_that_heard_of_an_earlier_run_keeps_them_held")]
    #[test_case(Some(STARTED_RUN) => false ; "a_controller_that_heard_of_the_run_lets_them_go")]
    fn a_started_run_holds_automatic_runs_until_its_controller_heard_of_it(
        heard: Option<u64>,
    ) -> bool {
        let (queue, _receiver, _) = announcing();
        let controller = CaudraId::generate();
        queue.hold_automatic_runs(STARTED_RUN);

        queue.allow_automatic_runs(controller, true, heard);

        queue.automatic_held()
    }
}
