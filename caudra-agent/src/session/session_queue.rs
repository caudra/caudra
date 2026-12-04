//! The queue of a session whose runtime numbers its own runs, as its hosts
//! submit to it. Items wait under a generation instead of a run id: a cancel
//! moves past the generation its run started in, so everything queued behind
//! that run is dropped at the next claim, as the TUI drops what waited behind
//! a cancelled run.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::mem;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use caudra_providers::Message;
use caudra_storage::id::{ControllerId, MessageId};
use caudra_storage::sessions::{SessionMeta, StoredMode, StoredPromptAdmission};
use tracing::warn;

use crate::agent::{SharedHistory, holds_message};
use crate::headless::Submitting;
use crate::session::ClientAutomations;
use crate::session::control::{
    ClientImplement, ControlError, ControlReply, Controller, ControllerHold, HoldChange,
    PENDING_MESSAGE_ERR, PendingPrompt, QueueAttachments, QueueControl, QueueDraft,
    QueueEntrySnapshot, QueueItem, QueueLane, QueueListing, QueueRemoval, QueueWithdrawal,
    QueuedMessage, QueuedMode, STORED_MESSAGE_ERR,
};
use crate::session::peer_steward::PeerHold;
use crate::session::queue::{QueueReceiver, QueueSender};
use crate::{
    AgentInput, AgentMode, PromptAdmission, QueueChangeRefusal, QueueDelivery, QueueItemId,
    ThinkingConfig,
};

const VACATE_CHECK_THREAD: &str = "vacate-check";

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
        self.advance_to(self.past_running());
    }

    fn past_running(&self) -> u64 {
        self.running.load(Ordering::Acquire) + 1
    }

    fn advance_to(&self, generation: u64) {
        self.current.fetch_max(generation, Ordering::AcqRel);
    }
}

/// A prompt that waits for a host to send it: one a host held, or one a
/// reopened session brought back from its saved queue, whose run is gone.
struct HeldPrompt {
    id: QueueItemId,
    prompt: PendingPrompt,
    /// The prompt as its sender prepared it. A restored one has none.
    input: Option<AgentInput>,
    editing: bool,
    /// Whether this queue began the edit, as opposed to a listing it mirrors saying so.
    edited_here: bool,
    /// The message id its host listed of a copy's prompt, which holds no input.
    listed_message_id: Option<MessageId>,
}

type MirroredDetails = (Option<QueuedMode>, QueueAttachments);

/// The mode the session runs its next prompt in, when one was selected.
pub type ModeRoute = Arc<dyn Fn() -> Option<AgentMode> + Send + Sync>;

#[derive(Clone)]
pub struct SessionQueue {
    sender: QueueSender,
    generations: Arc<QueueGenerations>,
    route: ModeRoute,
    held: Arc<Mutex<Vec<HeldPrompt>>>,
    /// The mode and attachments a copy's host listed for each entry, which the text-only
    /// items a copy mirrors cannot carry.
    mirrored: Arc<Mutex<HashMap<QueueItemId, MirroredDetails>>>,
    /// Set while a removal holds the session's worktree.
    removing: Arc<AtomicBool>,
    /// Set once its host began stopping the session.
    stopping: Arc<AtomicBool>,
    /// How many times a removal began or ended holding the runs the session starts on its own
    /// account: odd while one holds them.
    vacates: Arc<AtomicU64>,
    /// The controllers that gate each queued turn on facts only they hold, and whether each
    /// let the next one go.
    turn_gates: Arc<Mutex<HashMap<ControllerId, bool>>>,
    /// The selection a pick asked the session to put in force, waiting for the gating
    /// controllers to let the next turn go.
    held_adoption: Arc<Mutex<Option<AgentInput>>>,
    /// The controllers that say apart from their turn gate whether a run nobody prompted may
    /// start. One that never says follows its turn gate.
    automatic_gates: Arc<Mutex<AutomaticGates>>,
    controllers: Arc<Controllers>,
    peer: PeerHold,
    automations: Option<Arc<ClientAutomations>>,
}

#[derive(Default)]
struct Controllers {
    /// The attachment generation each controller's holds stand at, and whether it let go.
    fences: Mutex<HashMap<ControllerId, (u64, bool)>>,
    /// Why each controller refuses a person's prompt and goal now.
    refusals: Mutex<HashMap<ControllerId, Refusals>>,
    /// The controllers that decide what the session implements, with what each replied last.
    implements: Mutex<HashMap<ControllerId, Option<ClientImplement>>>,
    /// How many times a controller replied on an implement or stopped deciding them.
    implement_steps: AtomicU64,
    /// How many times a controller let a turn or a run nobody prompted go, or let go of the
    /// session, so a pick that began while it held them looks again.
    gate_releases: AtomicU64,
}

#[derive(Default)]
struct Refusals {
    prompt: Option<String>,
    goal: Option<String>,
}

#[derive(Default)]
struct AutomaticGates {
    /// Whether each controller lets the next run nobody prompted go.
    ready: HashMap<ControllerId, bool>,
    /// The run that started last, which a controller must have heard of to let the next go.
    started: Option<u64>,
    /// Every controller that ever said, withdrawn or not.
    heard: HashSet<ControllerId>,
}

/// The gates on runs nobody prompted, as [`SessionQueue::automatic_held`] weighs them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutomaticGateState {
    /// The run that started last, which a controller must have heard of to let the next go.
    pub started: Option<u64>,
    /// Controllers that said whether runs nobody prompted may go.
    pub controllers: usize,
    /// Those of them that hold the next one.
    pub holding: usize,
    /// Controllers that hold it by what they said of the next queued turn.
    pub turns_holding: usize,
}

impl AutomaticGates {
    fn hold(&mut self) {
        self.ready.values_mut().for_each(|ready| *ready = false);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A prompt a host drafted, in the settings a run takes when it claims it.
pub(crate) fn drafted_input(message: QueuedMessage) -> AgentInput {
    AgentInput {
        paste_ranges: message.paste_ranges,
        message: message.text,
        mode: AgentMode::Build,
        plan: None,
        thinking: ThinkingConfig::Off,
        fast: false,
        images: message.images,
        documents: Vec::new(),
        mentions: message.mentions,
        commits: message.commits,
        preamble: Vec::new(),
        prompt: None,
        resume: false,
        message_id: None,
    }
}

/// The item a copy shows for `entry` of its host's queue.
fn mirrored_item(entry: &QueueEntrySnapshot) -> QueueItem {
    let controller = entry.controller.clone();
    let admission = match entry.lane {
        QueueLane::Compact => {
            return QueueItem::Compact {
                run_id: 0,
                message_id: entry.message_id,
                controller,
            };
        }
        QueueLane::Steer => PromptAdmission::Steer,
        QueueLane::Interrupt => PromptAdmission::Interrupt,
        QueueLane::Submitted | QueueLane::Queue | QueueLane::Held => PromptAdmission::Queue,
    };
    let input = AgentInput {
        message_id: entry.message_id,
        ..drafted_input(QueuedMessage {
            text: entry.summary.clone(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        })
    };
    QueueItem::Message {
        text: entry.summary.clone(),
        image_count: 0,
        input: Box::new(input),
        run_id: 0,
        admission,
        displayed: entry.lane == QueueLane::Submitted,
        prepared: false,
        controller,
    }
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
            mirrored: Arc::default(),
            removing: Arc::default(),
            stopping: Arc::default(),
            vacates: Arc::default(),
            turn_gates: Arc::default(),
            held_adoption: Arc::default(),
            automatic_gates: Arc::default(),
            controllers: Arc::default(),
            peer: PeerHold::default(),
            automations: None,
        }
    }

    /// Applies the peer and automation delivery holds of controllers to `peer` and
    /// `automations`, the session's own.
    pub fn holding(self, peer: PeerHold, automations: Option<Arc<ClientAutomations>>) -> Self {
        Self {
            peer,
            automations,
            ..self
        }
    }

    pub fn peer_hold(&self) -> &PeerHold {
        &self.peer
    }

    fn routed(&self, mut input: AgentInput) -> AgentInput {
        if let Some(mode) = (self.route)() {
            input.mode = mode;
        }
        input
    }

    /// Whether `input` runs in Plan once the session routes it to its mode.
    pub fn plans(&self, input: &AgentInput) -> bool {
        (self.route)().map_or_else(|| input.mode.is_planning(), |mode| mode.is_planning())
    }

    /// Whether `input` plans for another target than the mode the session
    /// routes its prompts to, or is read-only while that mode plans.
    pub fn misses_plan_target(&self, input: &AgentInput) -> bool {
        (self.route)().is_some_and(|routed| {
            (input.mode.is_planning() && input.mode != routed)
                || (input.mode.is_read_only() && routed.is_planning())
        })
    }

    pub fn sender(&self) -> &QueueSender {
        &self.sender
    }

    pub fn generations(&self) -> &Arc<QueueGenerations> {
        &self.generations
    }

    /// Runs `queue` unless `message` names a message the conversation in
    /// `history` holds or an entry waiting here has. Admissions take turns from
    /// that check through `queue`, so of two controllers naming one id at once
    /// the later finds the earlier waiting. Every host admits a controller's
    /// prompts and compactions through this.
    pub fn admit<T>(
        &self,
        message: Option<MessageId>,
        history: &SharedHistory,
        queue: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let _admission = self.sender.lock_admission();
        match self.message_refusal(message, history) {
            Some(refusal) => Err(refusal),
            None => queue(),
        }
    }

    fn message_refusal(
        &self,
        message: Option<MessageId>,
        history: &SharedHistory,
    ) -> Option<String> {
        let message = message?;
        let error = if holds_message(&history.load(), message) {
            STORED_MESSAGE_ERR
        } else if self.sender.waits_under(message) {
            PENDING_MESSAGE_ERR
        } else {
            return None;
        };
        Some(format!("{error}: {message}"))
    }

    /// Queues `input` to wait its turn, or to steer the running run.
    pub fn submit(
        &self,
        input: AgentInput,
        admission: PromptAdmission,
        controller: Option<Controller>,
    ) -> Result<QueueItemId, ControlError> {
        self.push(QueueItem::prepared(
            self.routed(input),
            self.generations.current(),
            admission,
            controller,
        ))
    }

    /// Queues `input`, which its client shows already, to run alone and unannounced once its
    /// turn comes.
    pub fn submit_shown(
        &self,
        input: AgentInput,
        controller: Option<Controller>,
    ) -> Result<QueueItemId, ControlError> {
        self.push(QueueItem::shown(
            self.routed(input),
            self.generations.current(),
            controller,
        ))
    }

    /// Queues an item its host built in full, in the mode the host gave it,
    /// under the generation new items wait under.
    pub fn push(&self, mut item: QueueItem) -> Result<QueueItemId, ControlError> {
        self.ensure_open()?;
        item.set_run_id(self.generations.current());
        Ok(self.pushed_here(self.sender.push(item)))
    }

    /// Queues `input` to replace the running run: it takes the place of any
    /// interrupt still waiting and keeps the rest of the queue through the
    /// cancel that ends that run.
    pub fn interrupt(
        &self,
        input: AgentInput,
        controller: Option<Controller>,
    ) -> Result<QueueItemId, ControlError> {
        self.replace_running(self.interrupt_item(input, controller)?)
            .map(|(id, _)| id)
    }

    /// Queues `item`, built in full by its host, to replace the running run,
    /// as [`Self::interrupt`] does, and says whether a run under the current
    /// generation is active for the cancel to stop.
    pub fn replace_running(&self, item: QueueItem) -> Result<(QueueItemId, bool), ControlError> {
        self.ensure_open()?;
        let generation = self.generations.current();
        let (id, active) = self.sender.replace(generation, generation + 1, item);
        self.generations.advance_to(generation + 1);
        Ok((self.pushed_here(id), active))
    }

    /// The item [`Self::interrupt`] queues for `input`, for a host that puts it
    /// in the running run's place itself.
    pub fn interrupt_item(
        &self,
        input: AgentInput,
        controller: Option<Controller>,
    ) -> Result<QueueItem, ControlError> {
        self.ensure_open()?;
        Ok(QueueItem::prepared(
            self.routed(input),
            self.generations.current(),
            PromptAdmission::Interrupt,
            controller,
        ))
    }

    /// Puts `item` in the place of the interrupt still waiting, or hands it
    /// back when none waits.
    pub fn update_interrupt(&self, mut item: QueueItem) -> Result<QueueItemId, Box<QueueItem>> {
        let generation = self.generations.current();
        item.set_run_id(generation);
        self.sender
            .update_pending_replacement(generation, item)
            .map(|id| self.pushed_here(id))
    }

    /// Moves past the running run's generation and carries what waits over,
    /// so a steer queued from now on waits for the next run and a call-off of
    /// the running run drops nothing.
    pub fn move_past_running(&self) {
        let next = self.generations.past_running();
        self.sender.carry_over(next);
        self.generations.advance_to(next);
    }

    /// Brings back the queue a host kept, waiting under the current generation.
    pub fn restore_pending(
        &self,
        entries: impl IntoIterator<Item = QueueItem>,
        delivery: QueueDelivery,
        ready: bool,
    ) {
        let generation = self.generations.current();
        self.sender.restore_pending(
            &mut entries.into_iter().map(|mut item| {
                item.set_run_id(generation);
                item
            }),
            delivery,
            ready,
        );
    }

    pub fn prompt(&self, input: AgentInput) -> Result<QueueItemId, ControlError> {
        self.submit(input, PromptAdmission::Queue, None)
    }

    pub fn steer(&self, input: AgentInput) -> Result<QueueItemId, ControlError> {
        self.submit(input, PromptAdmission::Steer, None)
    }

    pub fn compact(
        &self,
        message_id: Option<MessageId>,
        controller: Option<Controller>,
    ) -> Result<QueueItemId, ControlError> {
        self.ensure_open()?;
        Ok(self.pushed_here(self.sender.push(QueueItem::Compact {
            run_id: self.generations.current(),
            message_id,
            controller,
        })))
    }

    /// Refuses as [`Self::push`] does while the session takes no prompts.
    pub fn ensure_open(&self) -> Result<(), ControlError> {
        if self.sender.is_closed() || self.stopping.load(Ordering::Acquire) {
            return Err(ControlError::Closed);
        }
        if self.removing.load(Ordering::Acquire) {
            return Err(ControlError::BeingRemoved);
        }
        Ok(())
    }

    /// Why the session takes no work from a controller now: it is stopping, as a session that
    /// stopped answers, or a removal holds its worktree or decides whether the session leaves.
    pub fn refusal(&self) -> Option<ControlError> {
        if self.stopping.load(Ordering::Acquire) {
            Some(ControlError::Closed)
        } else if self.removing.load(Ordering::Acquire) || self.vacating() {
            Some(ControlError::BeingRemoved)
        } else {
            None
        }
    }

    /// Refuses every prompt from now on as a stopped session does, its host stopping it.
    pub fn fence_for_stop(&self) {
        self.stopping.store(true, Ordering::Release);
    }

    /// Whether [`Self::fence_for_stop`] fenced the queue, after which the session starts
    /// nothing it holds.
    pub fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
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
    /// leaves, until [`Self::end_vacate`]. Answers `reply` whether the session already had a
    /// run current or picked, which came before the hold and still runs. It never waits on the
    /// runtime: while the runtime holds the dispatch lock, whatever it picks there is answered
    /// from another thread once it lets go.
    pub fn begin_vacate(&self, reply: ControlReply<bool>) {
        let busy = match self.sender.try_lock_dispatch() {
            Some(_dispatch) => Some(self.begin_vacate_locked()),
            None => {
                self.step_vacate(false);
                self.sender.is_processing().then_some(true)
            }
        };
        if let Some(busy) = busy {
            return reply.send(Ok(busy));
        }
        let sender = self.sender.clone();
        let checking = thread::Builder::new()
            .name(VACATE_CHECK_THREAD.into())
            .spawn(move || {
                let _dispatch = sender.lock_dispatch();
                reply.send(Ok(sender.is_processing()));
            });
        if let Err(error) = checking {
            warn!(%error, "could not check for a run picked as a removal held the session's runs");
        }
    }

    /// [`Self::begin_vacate`] under the dispatch lock its caller holds.
    pub fn begin_vacate_locked(&self) -> bool {
        self.step_vacate(false);
        self.sender.is_processing()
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
        let removal = self.unhold(id)?;
        self.sender.announce_removal(removal.clone());
        Some(removal)
    }

    /// Takes the held prompt `id` back without announcing it, for a host that
    /// announces the removal itself.
    pub fn unhold(&self, id: QueueItemId) -> Option<QueueRemoval> {
        let mut held = lock(&self.held);
        let index = held.iter().position(|held| held.id == id)?;
        let message_id = held.remove(index).input.and_then(|input| input.message_id);
        drop(held);
        self.sender.revision().advance();
        Some(QueueRemoval { id, message_id })
    }

    /// The held prompt `id` and the input its sender prepared, while nobody edits it.
    pub fn held(&self, id: QueueItemId) -> Option<(PendingPrompt, Option<AgentInput>)> {
        lock(&self.held)
            .iter()
            .find(|held| held.id == id && !held.editing)
            .map(|held| (held.prompt.clone(), held.input.clone()))
    }

    pub fn held_prompts(&self) -> Vec<PendingPrompt> {
        lock(&self.held)
            .iter()
            .map(|held| held.prompt.clone())
            .collect()
    }

    /// Drops every held prompt, as a host does that leaves the session they were held in.
    pub fn discard_held(&self) {
        if !mem::take(&mut *lock(&self.held)).is_empty() {
            self.sender.revision().advance();
        }
    }

    /// Holds what `previous` holds, under the same ids, in place of what this queue holds, as
    /// a session that moves to a new runtime keeps the prompts it held as they were.
    pub fn adopt_held(&self, previous: &Self) {
        if Arc::ptr_eq(&self.held, &previous.held) {
            return;
        }
        let adopted = mem::take(&mut *lock(&previous.held));
        *lock(&self.held) = adopted;
        self.sender.revision().advance();
    }

    fn holds(&self, id: QueueItemId) -> bool {
        lock(&self.held).iter().any(|held| held.id == id)
    }

    /// Applies `edit` to the held prompt `id`, with a new revision when it
    /// edited something.
    fn edit_held<R>(
        &self,
        id: QueueItemId,
        edit: impl FnOnce(&mut HeldPrompt) -> Option<R>,
    ) -> Option<R> {
        let mut held = lock(&self.held);
        let edited = edit(held.iter_mut().find(|held| held.id == id)?);
        drop(held);
        if edited.is_some() {
            self.sender.revision().advance();
        }
        edited
    }

    pub fn begin_edit(&self, id: QueueItemId) -> Option<QueueDraft> {
        if !self.holds(id) {
            return self.sender.begin_edit(id);
        }
        self.edit_held(id, |held| {
            (!held.editing).then(|| {
                held.editing = true;
                held.edited_here = true;
                QueueDraft {
                    text: held.prompt.text.clone(),
                    images: held.prompt.images.clone(),
                    paste_ranges: held.prompt.paste_ranges.clone(),
                }
            })
        })
    }

    pub fn finish_edit(&self, id: QueueItemId, message: QueuedMessage) -> bool {
        if !self.holds(id) {
            return self.sender.finish_edit(id, message);
        }
        if message.text.trim().is_empty() {
            return false;
        }
        self.edit_held(id, |held| {
            if let Some(input) = &mut held.input {
                input.message.clone_from(&message.text);
                input.paste_ranges.clone_from(&message.paste_ranges);
                input.images.clone_from(&message.images);
                input.mentions = message.mentions;
                input.commits = message.commits;
            }
            held.prompt.text = message.text;
            held.prompt.images = message.images;
            held.prompt.paste_ranges = message.paste_ranges;
            held.editing = false;
            held.edited_here = false;
            Some(())
        })
        .is_some()
    }

    pub fn cancel_edit(&self, id: QueueItemId) -> bool {
        if !self.holds(id) {
            return self.sender.cancel_edit(id);
        }
        self.edit_held(id, |held| {
            held.editing.then(|| {
                held.editing = false;
                held.edited_here = false;
            })
        });
        true
    }

    /// Puts `replacement` in place of the content of the prompt `id`. False
    /// for a replacement with nothing to send.
    pub fn edit_prepared(&self, id: QueueItemId, replacement: AgentInput) -> bool {
        if !self.holds(id) {
            return self.sender.edit_prepared(id, replacement);
        }
        if replacement.is_blank() {
            return false;
        }
        self.edit_held(id, |held| {
            if held.editing {
                return None;
            }
            held.prompt.text.clone_from(&replacement.message);
            held.prompt.images.clone_from(&replacement.images);
            held.prompt
                .paste_ranges
                .clone_from(&replacement.paste_ranges);
            match &mut held.input {
                Some(input) => input.replace_content(replacement),
                None => held.input = Some(replacement),
            }
            Some(())
        })
        .is_some()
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

    pub fn withdraw_controller(&self, controller: ControllerId) -> QueueWithdrawal {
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
        self.release_holds(controller);
        QueueWithdrawal {
            revision: self.sender.revision().get(),
            removed,
        }
    }

    /// Lets go of every hold `controller` has on the session.
    pub fn release_holds(&self, controller: ControllerId) {
        let mut gates = lock(&self.turn_gates);
        if gates.remove(&controller).is_some() {
            if gates.is_empty() {
                self.sender.release_next_turn_locked();
            } else {
                self.sender
                    .allow_next_turn_locked(gates.values().all(|ready| *ready));
            }
        }
        self.adopt_once_released(&gates);
        drop(gates);
        lock(&self.automatic_gates).ready.remove(&controller);
        lock(&self.controllers.refusals).remove(&controller);
        self.peer.hold(controller, false, false);
        if let Some(automations) = &self.automations {
            automations.hold(controller, true);
        }
        self.sender.hold_dispatch(controller, false);
        self.decides_implement(controller, false);
        self.gate_released();
    }

    fn gate_released(&self) {
        self.controllers
            .gate_releases
            .fetch_add(1, Ordering::AcqRel);
        self.sender.wake_dispatch();
    }

    pub(crate) fn gate_releases(&self) -> u64 {
        self.controllers.gate_releases.load(Ordering::Acquire)
    }

    /// Holds the run that implements a plan for `controller`'s reply while it `decides`.
    pub fn decides_implement(&self, controller: ControllerId, decides: bool) {
        let mut implements = lock(&self.controllers.implements);
        let changed = if decides {
            match implements.entry(controller) {
                Entry::Vacant(vacant) => {
                    vacant.insert(None);
                    true
                }
                Entry::Occupied(_) => false,
            }
        } else {
            implements.remove(&controller).is_some()
        };
        drop(implements);
        if changed {
            self.implement_moved();
        }
    }

    /// `controller`'s reply on the plan a run chose to implement, if it decides them.
    pub fn decide_implement(&self, controller: ControllerId, decided: ClientImplement) {
        let mut implements = lock(&self.controllers.implements);
        let Some(reply) = implements.get_mut(&controller) else {
            return;
        };
        *reply = Some(decided);
        drop(implements);
        self.implement_moved();
    }

    fn implement_moved(&self) {
        self.controllers
            .implement_steps
            .fetch_add(1, Ordering::AcqRel);
        self.sender.wake_dispatch();
    }

    pub(crate) fn implement_steps(&self) -> u64 {
        self.controllers.implement_steps.load(Ordering::Acquire)
    }

    /// Whether the run that implements the plan run `chosen_by` chose may start: no
    /// controller decides, or one replied on that plan.
    pub fn implement_decided(&self, chosen_by: Option<u64>) -> bool {
        let implements = lock(&self.controllers.implements);
        implements.is_empty()
            || implements
                .values()
                .flatten()
                .any(|decided| Some(decided.chosen_by) == chosen_by)
    }

    /// Takes the opening a controller replied with, `None` while no controller decides.
    pub fn take_implement(&self) -> Option<Option<Message>> {
        let mut implements = lock(&self.controllers.implements);
        (!implements.is_empty()).then(|| {
            implements
                .values_mut()
                .find_map(Option::take)
                .and_then(|decided| decided.opening)
        })
    }

    /// Applies `change` from `controller`'s attachment `generation`, unless an attachment
    /// after it already spoke or that one already let go. Says whether it applied.
    pub fn change_holds(
        &self,
        controller: ControllerId,
        generation: u64,
        change: HoldChange,
    ) -> bool {
        let mut fences = lock(&self.controllers.fences);
        if let Some(&(standing, released)) = fences.get(&controller)
            && (generation < standing || (generation == standing && released))
        {
            return false;
        }
        fences.insert(
            controller,
            (generation, matches!(change, HoldChange::Release)),
        );
        let hold = match change {
            HoldChange::Release => {
                let _dispatch = self.sender.lock_dispatch();
                self.release_holds(controller);
                return true;
            }
            HoldChange::Set(hold) => hold,
        };
        match hold {
            ControllerHold::NextTurn(ready) => self.gate_next_turn(
                controller,
                ready,
                QueueSender::allow_next_turn_unwoken_locked,
            ),
            ControllerHold::AutomaticRuns { ready, heard } => {
                self.allow_automatic_runs(controller, ready, heard);
            }
            ControllerHold::AutomationDelivery(ready) => {
                if let Some(automations) = &self.automations {
                    automations.hold(controller, ready);
                }
            }
            ControllerHold::Peer { blocked, paused } => self.peer.hold(controller, blocked, paused),
            ControllerHold::Submissions { prompt, goal } => {
                let mut refusals = lock(&self.controllers.refusals);
                if prompt.is_none() && goal.is_none() {
                    refusals.remove(&controller);
                } else {
                    refusals.insert(controller, Refusals { prompt, goal });
                }
            }
            ControllerHold::Dispatch(allowed) => self.sender.hold_dispatch(controller, !allowed),
            ControllerHold::DecidesImplement(decides) => {
                self.decides_implement(controller, decides);
            }
            ControllerHold::Implement(decided) => self.decide_implement(controller, *decided),
        }
        true
    }

    /// Why a controller refuses a person `submitting` now.
    pub fn controller_refusal(&self, submitting: Submitting) -> Option<String> {
        lock(&self.controllers.refusals)
            .values()
            .find_map(|refusals| match submitting {
                Submitting::Prompt => refusals.prompt.clone(),
                Submitting::Goal => refusals.goal.clone(),
            })
    }

    /// Gates queued turns on `controller`, which lets the next one go once `ready`: from then on
    /// each claim holds the turn after it until every gating controller lets it go again, as
    /// the TUI's own loop does. Withdrawing the controller lifts its gate.
    pub fn allow_next_turn(&self, controller: ControllerId, ready: bool) {
        self.gate_next_turn(controller, ready, QueueSender::allow_next_turn_locked);
    }

    /// Records what `controller` said of the next turn, and has `allow` say what every gating
    /// controller said together. A controller across a link hears no run finish to say it
    /// again, so [`QueueSender::allow_next_turn_unwoken_locked`] speaks for it.
    fn gate_next_turn(&self, controller: ControllerId, ready: bool, allow: fn(&QueueSender, bool)) {
        let _dispatch = self.sender.lock_dispatch();
        let mut gates = lock(&self.turn_gates);
        let previous = gates.insert(controller, ready);
        allow(&self.sender, gates.values().all(|ready| *ready));
        self.adopt_once_released(&gates);
        drop(gates);
        if ready && previous != Some(true) {
            self.gate_released();
        }
    }

    /// Has the session put `input` in force once it settles, as a front end in its process asks
    /// it once nothing it holds keeps the session from settling: at once, or once every gating
    /// controller lets the next turn go.
    pub fn adopt_once_settled(&self, input: AgentInput) {
        let gates = lock(&self.turn_gates);
        *lock(&self.held_adoption) = Some(input);
        self.adopt_once_released(&gates);
    }

    fn adopt_once_released(&self, gates: &HashMap<ControllerId, bool>) {
        if gates.values().all(|ready| *ready)
            && let Some(input) = lock(&self.held_adoption).take()
        {
            self.sender.request_adoption(input);
        }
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
    pub fn allow_automatic_runs(&self, controller: ControllerId, ready: bool, heard: Option<u64>) {
        let mut gates = lock(&self.automatic_gates);
        let ready = ready && heard >= gates.started;
        gates.heard.insert(controller);
        let previous = gates.ready.insert(controller, ready);
        drop(gates);
        if ready && previous != Some(true) {
            self.gate_released();
        }
    }

    /// Whether `controller` ever said whether runs nobody prompted may go.
    pub fn heard_from(&self, controller: ControllerId) -> bool {
        lock(&self.automatic_gates).heard.contains(&controller)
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

    /// What holds runs nobody prompted, for logs.
    pub fn automatic_gates(&self) -> AutomaticGateState {
        let automatic = lock(&self.automatic_gates);
        let turns = lock(&self.turn_gates);
        AutomaticGateState {
            started: automatic.started,
            controllers: automatic.ready.len(),
            holding: automatic.ready.values().filter(|ready| !**ready).count(),
            turns_holding: turns
                .iter()
                .filter(|(controller, ready)| !**ready && !automatic.ready.contains_key(controller))
                .count(),
        }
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
        self.sender
            .remove_id(id)
            .is_some_and(|item| self.hold_item(id, item).is_ok())
    }

    /// Holds `item`, which waits under `id` no longer, or hands it back when it is no prompt
    /// waiting for its turn.
    fn hold_item(&self, id: QueueItemId, item: QueueItem) -> Result<(), QueueItem> {
        let Some(prompt) = item.pending_prompt() else {
            return Err(item);
        };
        let input = match item {
            QueueItem::Message {
                input,
                prepared: true,
                ..
            } => Some(*input),
            QueueItem::Message { .. } | QueueItem::Compact { .. } => None,
        };
        lock(&self.held).push(HeldPrompt {
            id,
            prompt,
            input,
            editing: false,
            edited_here: false,
            listed_message_id: None,
        });
        self.sender.revision().advance();
        Ok(())
    }

    /// Puts `item`, taken out of the queue as `id` for a takeover that was refused, back under
    /// `id` where it waited: right behind the last entry of `ahead`, the entries
    /// [`QueueSender::ahead_of`] named at the take, that still waits, so a `/compact` that
    /// waited behind it stays behind it. While the session takes no prompts it is held
    /// instead, so the prompt is never lost.
    pub fn restore_taken(&self, id: QueueItemId, mut item: QueueItem, ahead: &[QueueItemId]) {
        if self.ensure_open().is_err() {
            match self.hold_item(id, item) {
                Ok(()) => return,
                Err(unheld) => item = unheld,
            }
        }
        item.set_run_id(self.generations.current());
        self.sender.reinsert(id, item, ahead);
    }

    /// Sends the held prompt `id` on as a prompt queued now, in the mode the session routes
    /// prompts to. One a reopened session restored is drafted from what it saved. A prompt
    /// being edited stays held. Answers the id it waits under, `None` when nothing was sent.
    pub fn release(&self, id: QueueItemId) -> Result<Option<QueueItemId>, ControlError> {
        self.ensure_open()?;
        let mut held = lock(&self.held);
        let Some(index) = held.iter().position(|held| held.id == id && !held.editing) else {
            return Ok(None);
        };
        let HeldPrompt { prompt, input, .. } = held.remove(index);
        drop(held);
        let input = input.unwrap_or_else(|| {
            drafted_input(QueuedMessage {
                text: prompt.text,
                images: prompt.images,
                mentions: Vec::new(),
                commits: Vec::new(),
                paste_ranges: prompt.paste_ranges,
            })
        });
        Ok(Some(self.pushed_here(self.sender.push(
            QueueItem::prepared(
                self.routed(input),
                self.generations.current(),
                PromptAdmission::Queue,
                prompt.controller,
            ),
        ))))
    }

    /// Answers `id`, which this queue drew for an entry it queued itself, once no mode and
    /// attachments a host listed under the same id are shown for that entry: a copy draws ids
    /// from its own process, so they can repeat its host's.
    fn pushed_here(&self, id: QueueItemId) -> QueueItemId {
        lock(&self.mirrored).remove(&id);
        id
    }

    /// The prompts waiting in the queue, a copy's each in the mode its host listed for it,
    /// which the text-only item it mirrors cannot carry.
    pub fn pending_prompts(&self) -> Vec<PendingPrompt> {
        let prompts = self
            .sender
            .entries(|id, item, _| item.pending_prompt().map(|prompt| (id, prompt)));
        let mirrored = lock(&self.mirrored);
        prompts
            .into_iter()
            .flatten()
            .map(|(id, mut prompt)| {
                if let Some((Some(mode), _)) = mirrored.get(&id) {
                    prompt.mode = Some(match mode {
                        QueuedMode::Plan => StoredMode::Plan,
                        QueuedMode::Build => StoredMode::Build,
                    });
                }
                prompt
            })
            .collect()
    }

    pub fn entries(&self) -> Vec<QueueEntrySnapshot> {
        let mut entries = self.sender.snapshot_entries();
        entries.extend(lock(&self.held).iter().map(|held| {
            let (mode, attachments) = match &held.input {
                Some(input) => (
                    Some(QueuedMode::from(&input.mode)),
                    QueueAttachments::from(input),
                ),
                None => (
                    held.prompt.mode.map(|mode| match mode {
                        StoredMode::Plan => QueuedMode::Plan,
                        StoredMode::Build => QueuedMode::Build,
                    }),
                    QueueAttachments {
                        images: held.prompt.images.len(),
                        ..QueueAttachments::default()
                    },
                ),
            };
            QueueEntrySnapshot {
                id: held.id,
                message_id: held
                    .input
                    .as_ref()
                    .map_or(held.listed_message_id, |input| input.message_id),
                lane: QueueLane::Held,
                controller: held.prompt.controller.clone(),
                summary: held.prompt.text.clone(),
                editing: held.editing,
                mode,
                attachments,
            }
        }));
        let mirrored = lock(&self.mirrored);
        for entry in &mut entries {
            if let Some((mode, attachments)) = mirrored.get(&entry.id) {
                entry.mode = *mode;
                entry.attachments.clone_from(attachments);
            }
        }
        entries
    }

    /// The entry `id`, refused unless it waits in the next or guide lane, the lanes a
    /// controller orders and takes over from.
    pub fn movable(&self, id: QueueItemId) -> Result<QueueEntrySnapshot, QueueChangeRefusal> {
        let entry = self
            .entries()
            .into_iter()
            .find(|entry| entry.id == id)
            .ok_or(QueueChangeRefusal::Gone)?;
        if matches!(entry.lane, QueueLane::Queue | QueueLane::Steer) {
            Ok(entry)
        } else {
            Err(QueueChangeRefusal::OtherLane)
        }
    }

    /// Puts the waiting prompt `id` right before `before` in its lane, or at the end of its
    /// lane, and says whether it moved. A held prompt waits in no order, and an interrupt or a
    /// compaction in none a controller changes.
    pub fn place(
        &self,
        id: QueueItemId,
        before: Option<QueueItemId>,
    ) -> Result<bool, QueueChangeRefusal> {
        self.movable(id)?;
        if before.is_some_and(|before| self.holds(before)) {
            return Err(QueueChangeRefusal::OtherLane);
        }
        self.sender.place(id, before)
    }

    /// The whole input of the prompt `id`, waiting or held. A held prompt saved without one
    /// is drafted from what it saved.
    pub fn input(&self, id: QueueItemId) -> Option<AgentInput> {
        if let Some(input) = self.sender.input(id) {
            return Some(input);
        }
        lock(&self.held)
            .iter()
            .find(|held| held.id == id)
            .map(|held| {
                held.input.clone().unwrap_or_else(|| {
                    drafted_input(QueuedMessage {
                        text: held.prompt.text.clone(),
                        images: held.prompt.images.clone(),
                        mentions: Vec::new(),
                        commits: Vec::new(),
                        paste_ranges: held.prompt.paste_ranges.clone(),
                    })
                })
            })
    }

    /// Sends the held prompt `id` on as [`Self::release`] does, saying why when it cannot.
    pub fn send_held(&self, id: QueueItemId) -> Result<(), ControlError> {
        if let Some((_, Some(input))) = self.held(id)
            && self.misses_plan_target(&input)
        {
            return Err(QueueChangeRefusal::PlanChoice.into());
        }
        match self.release(id) {
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err(QueueChangeRefusal::NotHeld.into()),
            Err(error) => Err(error.as_queue_refusal()),
        }
    }

    /// Shows `listing` in place of what it held, as a copy's stand-in for its host's queue,
    /// marking each entry edited on the host or by an edit begun here on an id it still holds.
    /// Each entry lists the mode and attachments the host listed for it.
    pub fn mirror(&self, listing: &QueueListing) {
        *lock(&self.mirrored) = listing
            .entries
            .iter()
            .map(|entry| (entry.id, (entry.mode, entry.attachments.clone())))
            .collect();
        let (held, waiting): (Vec<_>, Vec<_>) = listing
            .entries
            .iter()
            .partition(|entry| entry.lane == QueueLane::Held);
        {
            let mut shown = lock(&self.held);
            let edited_here: Vec<QueueItemId> = shown
                .iter()
                .filter(|held| held.edited_here)
                .map(|held| held.id)
                .collect();
            *shown = held
                .into_iter()
                .map(|entry| HeldPrompt {
                    id: entry.id,
                    prompt: PendingPrompt {
                        text: entry.summary.clone(),
                        images: Vec::new(),
                        paste_ranges: Vec::new(),
                        admission: PromptAdmission::Queue,
                        mode: None,
                        controller: entry.controller.clone(),
                    },
                    input: None,
                    editing: entry.editing || edited_here.contains(&entry.id),
                    edited_here: edited_here.contains(&entry.id),
                    listed_message_id: entry.message_id,
                })
                .collect();
        }
        self.sender.mirror(
            waiting
                .into_iter()
                .map(|entry| (entry.id, mirrored_item(entry), entry.editing)),
            listing.delivery,
        );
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
                input: None,
                editing: false,
                edited_here: false,
                listed_message_id: None,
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
    use std::time::Duration;
    use std::{convert, iter, thread};

    use test_case::test_case;

    use caudra_providers::ImageMediaType;

    use super::*;
    use crate::ImageSource;
    use crate::session::queue::{QueueReceiver, queue};
    use crate::session::{SessionEvents, SessionSnapshot};

    const CONTENDERS: usize = 2;
    const RACES: usize = 64;
    const STARTED_RUN: u64 = 5;
    const LISTED: &str = "an attach snapshot must list the queue as it stood, held lane included";
    const PROMPT: &str = "queued prompt";
    const EDITED: &str = "edited prompt";
    const BLANK: &str = "   ";
    const IMAGE_DATA: &str = "aGVsbG8=";
    const AHEAD: &str = "queued ahead";
    const TAKEN: &str = "taken over";
    const BEHIND: &str = "queued behind";
    const COMPACTION: &str = "/compact";
    const PUT_BACK: &str = "a refused takeover must put the prompt back under its id where it waited, never behind a /compact";
    const ROUTED_PLAN: &str = "routed-plan.md";
    const DRAFTED: &str = "a held prompt being edited must hand out its draft";
    const RELEASED: &str = "a released held prompt must wait in the queue as one queued now";
    const OWN_DETAILS: &str =
        "a prompt queued on a copy must list its own mode and attachments, not a host entry's";
    const UNTOUCHED: &str = "a refused edit must leave the prompt and the revision as they were";
    const MISJUDGED_BY_THE_LOCK: &str = "a removal holding the runs while the runtime holds the dispatch lock must hear whether it picked a run there, and only that";
    const ANSWER_WAIT: Duration = Duration::from_secs(5);
    const FIRST_ATTACHMENT: u64 = 1;
    const LATER_ATTACHMENT: u64 = 2;
    const REFUSED: &str = "the controller's sandbox is changing its network";
    const OTHER_RELEASED: &str = "a controller letting go must leave every other controller's hold";
    const DROPPED_KEPT: &str = "a controller letting go must lift its own hold";
    const STALE_APPLIED: &str = "a change from an older or released attachment must be ignored";
    const HELD_UNLISTED: &str =
        "a hold must move the revision once its prompt is held, past a listing that missed it";

    #[derive(Clone, Copy, Debug)]
    enum Kind {
        NextTurn,
        AutomaticRuns,
        AutomationDelivery,
        Peer,
        Submissions,
        Dispatch,
    }

    fn holding(kind: Kind, held: bool) -> HoldChange {
        HoldChange::Set(match kind {
            Kind::NextTurn => ControllerHold::NextTurn(!held),
            Kind::AutomaticRuns => ControllerHold::AutomaticRuns {
                ready: !held,
                heard: None,
            },
            Kind::AutomationDelivery => ControllerHold::AutomationDelivery(!held),
            Kind::Peer => ControllerHold::Peer {
                blocked: held,
                paused: held,
            },
            Kind::Submissions => ControllerHold::Submissions {
                prompt: held.then(|| REFUSED.into()),
                goal: None,
            },
            Kind::Dispatch => ControllerHold::Dispatch(!held),
        })
    }

    fn holds(queue: &SessionQueue, automations: &ClientAutomations, kind: Kind) -> bool {
        match kind {
            Kind::NextTurn => queue.turn_held(),
            Kind::AutomaticRuns => queue.automatic_held(),
            Kind::AutomationDelivery => !automations.ready(),
            Kind::Peer => queue.peer_hold().blocked() && queue.peer_hold().paused(),
            Kind::Submissions => queue.controller_refusal(Submitting::Prompt).is_some(),
            Kind::Dispatch => !queue.sender().dispatch_guard_allows(),
        }
    }

    fn held_queue() -> (SessionQueue, Arc<ClientAutomations>) {
        let (sender, _) = queue();
        let automations = Arc::new(ClientAutomations::default());
        automations.set_ready(true);
        let queue = SessionQueue::new(sender, Arc::default(), Arc::new(|| None))
            .holding(PeerHold::default(), Some(Arc::clone(&automations)));
        (queue, automations)
    }

    #[test_case(Kind::NextTurn; "next_turn")]
    #[test_case(Kind::AutomaticRuns; "automatic_runs")]
    #[test_case(Kind::AutomationDelivery; "automation_delivery")]
    #[test_case(Kind::Peer; "peer")]
    #[test_case(Kind::Submissions; "submissions")]
    #[test_case(Kind::Dispatch; "dispatch")]
    fn a_controller_letting_go_lifts_its_own_hold_only(kind: Kind) {
        let (queue, automations) = held_queue();
        let (leaving, staying) = (ControllerId::generate(), ControllerId::generate());
        for controller in [leaving, staying] {
            queue.change_holds(controller, FIRST_ATTACHMENT, holding(kind, true));
        }

        queue.change_holds(leaving, FIRST_ATTACHMENT, HoldChange::Release);
        let held_by_the_other = holds(&queue, &automations, kind);
        queue.change_holds(staying, FIRST_ATTACHMENT, holding(kind, false));

        assert!(held_by_the_other, "{OTHER_RELEASED}");
        assert!(!holds(&queue, &automations, kind), "{DROPPED_KEPT}");
    }

    #[test]
    fn a_change_from_a_stale_attachment_is_ignored() {
        let (queue, automations) = held_queue();
        let controller = ControllerId::generate();
        queue.change_holds(controller, LATER_ATTACHMENT, holding(Kind::NextTurn, true));

        let stale = [
            queue.change_holds(controller, FIRST_ATTACHMENT, HoldChange::Release),
            queue.change_holds(controller, FIRST_ATTACHMENT, holding(Kind::NextTurn, false)),
        ];
        let held_after_stale = holds(&queue, &automations, Kind::NextTurn);
        queue.change_holds(controller, LATER_ATTACHMENT, HoldChange::Release);
        let after_release =
            queue.change_holds(controller, LATER_ATTACHMENT, holding(Kind::NextTurn, true));

        assert_eq!(stale, [false, false], "{STALE_APPLIED}");
        assert!(held_after_stale, "{STALE_APPLIED}");
        assert!(!after_release, "{STALE_APPLIED}");
        assert!(
            !holds(&queue, &automations, Kind::NextTurn),
            "{STALE_APPLIED}"
        );
    }

    #[test]
    fn an_implement_waits_for_a_reply_on_its_own_plan() {
        const CHOSEN_BY: u64 = 7;
        const DECIDED: &str =
            "an implement starts only once no controller decides it or one replied on its plan";
        let (queue, _) = held_queue();
        let controller = ControllerId::generate();
        let reply = |chosen_by| ClientImplement {
            chosen_by,
            opening: None,
        };
        let undecided = queue.implement_decided(Some(CHOSEN_BY));
        queue.decides_implement(controller, true);
        let unanswered = queue.implement_decided(Some(CHOSEN_BY));
        queue.decide_implement(controller, reply(CHOSEN_BY + 1));
        let answered_elsewhere = queue.implement_decided(Some(CHOSEN_BY));
        queue.decide_implement(controller, reply(CHOSEN_BY));

        assert!(undecided, "{DECIDED}");
        assert!(!unanswered, "{DECIDED}");
        assert!(!answered_elsewhere, "{DECIDED}");
        assert!(queue.implement_decided(Some(CHOSEN_BY)), "{DECIDED}");
    }

    fn input() -> AgentInput {
        AgentInput {
            paste_ranges: Vec::new(),
            message: String::new(),
            message_id: Some(MessageId::generate()),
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
        claimed_from(receiver, 0)
    }

    fn claimed_from(receiver: &QueueReceiver, floor: u64) -> Vec<QueueItemId> {
        receiver
            .claim_idle(floor)
            .into_iter()
            .map(|(id, _)| id)
            .collect()
    }

    fn prompt(text: &str) -> AgentInput {
        AgentInput {
            message: text.into(),
            ..input()
        }
    }

    fn interrupt() -> QueueItem {
        QueueItem::prepared(input(), 0, PromptAdmission::Interrupt, None)
    }

    fn entry(queue: &SessionQueue, id: QueueItemId) -> QueueEntrySnapshot {
        queue
            .entries()
            .into_iter()
            .find(|entry| entry.id == id)
            .expect(LISTED)
    }

    fn held(queue: &SessionQueue, input: AgentInput) -> QueueItemId {
        let id = queue.prompt(input).unwrap();
        assert!(queue.hold(id));
        id
    }

    /// A listing read while a hold moves its prompt to the held lane shows it in neither, so the
    /// hold moves the revision again once the prompt is held.
    #[test]
    fn a_hold_moves_the_revision_once_its_prompt_is_held() {
        let (queue, _receiver, _) = announcing();
        let id = queue.prompt(input()).unwrap();
        let revision = queue.sender().revision();
        let before = revision.get();
        let shown = lock(&queue.held);
        let holding = thread::spawn({
            let queue = queue.clone();
            move || queue.hold(id)
        });
        smol::block_on(revision.moved_from(before));
        let missed = revision.get();
        drop(shown);

        assert!(holding.join().unwrap());
        assert_ne!(revision.get(), missed, "{HELD_UNLISTED}");
    }

    /// A controller's withdrawal and the runtime's claim of its prompt, in either order: exactly
    /// one of them takes it.
    #[test_case(true ; "a_withdrawal_before_the_claim")]
    #[test_case(false ; "a_claim_before_the_withdrawal")]
    fn a_withdrawal_and_a_claim_take_a_prompt_once(withdraw_first: bool) {
        let (queue, receiver, _) = announcing();
        let owner = Controller {
            id: ControllerId::generate(),
            label: PROMPT.into(),
        };
        let id = queue
            .submit(prompt(PROMPT), PromptAdmission::Queue, Some(owner.clone()))
            .unwrap();

        let (withdrawn, claimed) = if withdraw_first {
            let withdrawn = queue.withdraw_controller(owner.id);
            (withdrawn, claimed_ids(&receiver))
        } else {
            let claimed = claimed_ids(&receiver);
            (queue.withdraw_controller(owner.id), claimed)
        };

        assert_ne!(
            withdrawn.removed.iter().any(|item| item.id == id),
            claimed.contains(&id)
        );
        assert!(queue.entries().is_empty());
    }

    #[test]
    fn a_steer_after_moving_past_the_running_run_waits_for_the_next() {
        let (queue, receiver, _) = announcing();
        receiver.begin_run(queue.generations().run_started(), AgentMode::Build);

        queue.move_past_running();
        let steer = queue.steer(input()).unwrap();

        assert!(receiver.claim_steers().is_empty());
        receiver.clear_active_run();
        assert_eq!(
            claimed_from(&receiver, queue.generations().current()),
            [steer]
        );
    }

    #[test]
    fn what_waited_before_moving_past_the_running_run_survives_its_call_off() {
        let (queue, receiver, announced) = announcing();
        queue.generations().run_started();
        let kept = queue.prompt(input()).unwrap();

        queue.move_past_running();
        queue.call_off();

        assert!(lock(&announced).is_empty());
        assert_eq!(
            claimed_from(&receiver, queue.generations().current()),
            [kept]
        );
    }

    #[test_case(false => true ; "a_run_under_the_current_generation_is_active")]
    #[test_case(true => false ; "a_run_already_moved_past_is_not")]
    fn a_replacement_says_whether_its_cancel_stops_a_run(moved_past: bool) -> bool {
        let (queue, receiver, _) = announcing();
        receiver.begin_run(queue.generations().run_started(), AgentMode::Build);
        if moved_past {
            queue.move_past_running();
        }

        queue.replace_running(interrupt()).unwrap().1
    }

    #[test]
    fn an_updated_interrupt_waits_with_the_queue_past_the_cancelled_run() {
        let (queue, receiver, announced) = announcing();
        queue.generations().run_started();
        let queued = queue.prompt(input()).unwrap();
        let (first, _) = queue.replace_running(interrupt()).unwrap();

        let second = queue.update_interrupt(interrupt()).ok().unwrap();

        assert_eq!(*lock(&announced), [first]);
        let floor = queue.generations().current();
        assert_eq!(claimed_from(&receiver, floor), [second]);
        assert_eq!(claimed_from(&receiver, floor), [queued]);
    }

    #[test_case(false ; "a_pushed_item")]
    #[test_case(true ; "a_restored_item")]
    fn a_host_built_item_waits_under_the_current_generation_in_its_own_mode(restored: bool) {
        let (sender, receiver) = queue();
        let queue = SessionQueue::new(
            sender,
            Arc::default(),
            Arc::new(|| Some(AgentMode::Plan(ROUTED_PLAN.into()))),
        );
        queue.generations().run_started();
        queue.call_off();
        let item = QueueItem::prepared(input(), 0, PromptAdmission::Queue, None);

        if restored {
            queue.restore_pending([item], QueueDelivery::Separate, true);
        } else {
            queue.push(item).unwrap();
        }

        let claimed = receiver.claim_idle(queue.generations().current());
        let modes: Vec<_> = claimed.iter().map(|(_, item)| item.mode()).collect();
        assert_eq!(modes, [Some(&AgentMode::Build)]);
    }

    #[test]
    fn a_held_prompt_lists_its_message_id_and_answers_its_removal() {
        let (queue, _receiver, announced) = announcing();
        let input = input();
        let message_id = input.message_id;
        let id = held(&queue, input);

        let listed = entry(&queue, id).message_id;
        let removal = queue.remove(id).unwrap();

        assert_eq!(listed, message_id);
        assert_eq!(removal.message_id, message_id);
        assert_eq!(*lock(&announced), [id]);
    }

    #[test]
    fn a_held_prompt_is_edited_where_it_waits() {
        let (queue, _receiver, _) = announcing();
        let id = held(&queue, prompt(PROMPT));

        let draft = queue.begin_edit(id).expect(DRAFTED);
        let editing = entry(&queue, id).editing;
        let again = queue.begin_edit(id);
        let finished = queue.finish_edit(
            id,
            QueuedMessage {
                text: EDITED.into(),
                images: Vec::new(),
                mentions: Vec::new(),
                commits: Vec::new(),
                paste_ranges: Vec::new(),
            },
        );
        let mut meta = SessionMeta::default();
        queue.save(&mut meta);

        assert_eq!(draft.text, PROMPT, "{DRAFTED}");
        assert!(editing);
        assert!(again.is_none());
        assert!(finished);
        let listed = entry(&queue, id);
        assert_eq!((listed.summary.as_str(), listed.editing), (EDITED, false));
        let saved: Vec<_> = meta
            .held_queued_messages
            .iter()
            .map(|held| held.text.as_str())
            .collect();
        assert_eq!(saved, [EDITED]);
    }

    #[test]
    fn a_new_runtime_adopts_the_held_prompts_under_their_ids() {
        const ADOPTED: &str =
            "a queue adopting another's held prompts holds them alone, under their ids";
        let (previous, _previous_receiver, _) = announcing();
        let (next, _next_receiver, _) = announcing();
        let id = held(&previous, prompt(PROMPT));
        held(&next, prompt(EDITED));

        next.adopt_held(&previous);
        next.adopt_held(&next);

        assert!(previous.held_prompts().is_empty(), "{ADOPTED}");
        assert_eq!(
            next.entries()
                .into_iter()
                .map(|entry| (entry.id, entry.lane))
                .collect::<Vec<_>>(),
            [(id, QueueLane::Held)],
            "{ADOPTED}"
        );
    }

    #[test]
    fn a_held_prompt_its_host_takes_back_is_not_announced() {
        const UNANNOUNCED: &str =
            "a held prompt its host takes back is left for the host to announce";
        let (queue, _receiver, announced) = announcing();
        let id = held(&queue, prompt(PROMPT));
        let revision = queue.sender().revision().get();

        let removal = queue.unhold(id);

        assert_eq!(removal.map(|removal| removal.id), Some(id), "{UNANNOUNCED}");
        assert!(lock(&announced).is_empty(), "{UNANNOUNCED}");
        assert!(queue.sender().revision().get() > revision, "{UNANNOUNCED}");
    }

    #[test_case(false ; "a_prompt_a_host_held")]
    #[test_case(true ; "a_prompt_a_reopened_session_restored")]
    fn a_released_prompt_waits_its_turn(restored: bool) {
        let (queue, receiver, _) = announcing();
        let mut id = held(&queue, prompt(PROMPT));
        if restored {
            let mut meta = SessionMeta::default();
            queue.save(&mut meta);
            queue.remove(id);
            queue.restore(&meta);
            id = queue.entries()[0].id;
        }
        let revision = queue.sender().revision().get();

        let released = queue.release(id).unwrap().expect(RELEASED);

        assert!(queue.sender().revision().get() > revision, "{RELEASED}");
        let listed = entry(&queue, released);
        assert_eq!(
            (listed.lane, listed.summary.as_str()),
            (QueueLane::Queue, PROMPT)
        );
        assert_eq!(claimed_ids(&receiver), [released], "{RELEASED}");
    }

    #[derive(Clone, Copy, Debug)]
    enum SendRefusal {
        PlanChoice,
        Stopping,
        BeingRemoved,
    }

    #[test_case(SendRefusal::PlanChoice, QueueChangeRefusal::PlanChoice ; "a_plan_choice")]
    #[test_case(SendRefusal::Stopping, QueueChangeRefusal::Closed ; "a_stopping_session")]
    #[test_case(SendRefusal::BeingRemoved, QueueChangeRefusal::Closed ; "a_session_being_removed")]
    fn a_refused_send_leaves_the_prompt_held(refusal: SendRefusal, expected: QueueChangeRefusal) {
        let (sender, receiver) = queue();
        let planning = Arc::new(AtomicBool::new(true));
        let queue = SessionQueue::new(sender, Arc::default(), {
            let planning = Arc::clone(&planning);
            Arc::new(move || {
                Some(if planning.load(Ordering::Acquire) {
                    AgentMode::Plan(ROUTED_PLAN.into())
                } else {
                    AgentMode::Build
                })
            })
        });
        let id = held(&queue, prompt(PROMPT));
        match refusal {
            SendRefusal::PlanChoice => planning.store(false, Ordering::Release),
            SendRefusal::Stopping => queue.fence_for_stop(),
            SendRefusal::BeingRemoved => assert!(queue.fence()),
        }

        let refused = queue.send_held(id);

        assert!(
            matches!(refused, Err(ControlError::QueueRefused(reason)) if reason == expected),
            "{refused:?}"
        );
        assert_eq!(entry(&queue, id).lane, QueueLane::Held);
        assert!(claimed_ids(&receiver).is_empty());
    }

    #[derive(Clone, Copy, Debug)]
    enum SinceTheTake {
        Nothing,
        AheadRan,
        BehindRemoved,
        CompactRequeued,
        Stopping,
    }

    /// A takeover refused after the take puts the prompt back under its id where it waited:
    /// behind what still waits ahead of it, and ahead of every `/compact`, one queued since
    /// included. A session that takes no prompts holds it.
    #[test_case(SinceTheTake::Nothing, &[AHEAD, TAKEN, BEHIND, COMPACTION], &[] ; "in_place")]
    #[test_case(SinceTheTake::AheadRan, &[TAKEN, BEHIND, COMPACTION], &[] ; "first_once_what_was_ahead_ran")]
    #[test_case(SinceTheTake::BehindRemoved, &[AHEAD, TAKEN, COMPACTION], &[] ; "before_the_compact_its_neighbour_left_for")]
    #[test_case(SinceTheTake::CompactRequeued, &[AHEAD, TAKEN, COMPACTION], &[] ; "before_a_compact_queued_since")]
    #[test_case(SinceTheTake::Stopping, &[AHEAD, BEHIND, COMPACTION], &[TAKEN] ; "held_once_the_session_stops")]
    fn a_refused_takeover_puts_the_prompt_back_where_it_waited(
        since: SinceTheTake,
        waiting: &[&str],
        holding: &[&str],
    ) {
        let (queue, _receiver, _) = announcing();
        let ahead_id = queue.prompt(prompt(AHEAD)).unwrap();
        let taken = queue.prompt(prompt(TAKEN)).unwrap();
        let behind = queue.prompt(prompt(BEHIND)).unwrap();
        let compact = queue.compact(None, None).unwrap();
        let ahead = queue.sender().ahead_of(taken);
        let item = queue.sender().remove_id(taken).unwrap();
        match since {
            SinceTheTake::Nothing => {}
            SinceTheTake::AheadRan => assert!(queue.remove(ahead_id).is_some()),
            SinceTheTake::BehindRemoved => assert!(queue.remove(behind).is_some()),
            SinceTheTake::CompactRequeued => {
                assert!(queue.remove(behind).is_some() && queue.remove(compact).is_some());
                queue.compact(None, None).unwrap();
            }
            SinceTheTake::Stopping => queue.fence_for_stop(),
        }

        queue.restore_taken(taken, item, &ahead);

        let listed = |lanes: fn(&QueueLane) -> bool| -> Vec<String> {
            queue
                .entries()
                .into_iter()
                .filter(|entry| lanes(&entry.lane))
                .map(|entry| match entry.lane {
                    QueueLane::Compact => COMPACTION.to_owned(),
                    _ => entry.summary,
                })
                .collect()
        };
        assert_eq!(
            listed(|lane| *lane != QueueLane::Held),
            waiting,
            "{PUT_BACK}"
        );
        assert_eq!(
            listed(|lane| *lane == QueueLane::Held),
            holding,
            "{PUT_BACK}"
        );
        assert!(
            queue.entries().iter().any(|entry| entry.id == taken),
            "{PUT_BACK}"
        );
    }

    /// A prompt a refused takeover held keeps its message id, which the `session/prompt`
    /// waiting on it is answered by once it is removed, or once it runs after it is sent on.
    #[test_case(true ; "removed")]
    #[test_case(false ; "sent_on")]
    fn a_prompt_held_after_a_refused_takeover_keeps_its_message_id(removed: bool) {
        let (queue, _receiver, announced) = announcing();
        let input = prompt(TAKEN);
        let message_id = input.message_id;
        let taken = queue.prompt(input).unwrap();
        let ahead = queue.sender().ahead_of(taken);
        let item = queue.sender().remove_id(taken).unwrap();
        assert!(queue.fence());
        queue.restore_taken(taken, item, &ahead);
        assert_eq!(entry(&queue, taken).lane, QueueLane::Held);
        queue.lift_fence();

        let kept = if removed {
            let removal = queue.remove(taken).expect(PUT_BACK);
            assert_eq!(lock(&announced).as_slice(), [taken]);
            removal.message_id
        } else {
            let sent = queue.release(taken).unwrap().expect(RELEASED);
            entry(&queue, sent).message_id
        };

        assert_eq!(kept, message_id);
    }

    /// The id after `id`, the next one this process draws when nothing draws between.
    fn following(id: QueueItemId) -> QueueItemId {
        let raw = serde_json::to_value(id).unwrap().as_u64().unwrap();
        serde_json::from_value(serde_json::Value::from(raw + 1)).unwrap()
    }

    /// A copy draws the ids of the prompts queued on it from its own process, so one can repeat
    /// an id its host listed. That prompt lists what it carries, not what the host listed.
    #[test]
    fn a_prompt_queued_on_a_copy_lists_its_own_mode_and_attachments() {
        let (host, _host_receiver, _) = announcing();
        host.prompt(AgentInput {
            mode: AgentMode::Plan(ROUTED_PLAN.into()),
            images: vec![ImageSource::new(ImageMediaType::Png, Arc::from(IMAGE_DATA))],
            ..prompt(PROMPT)
        })
        .unwrap();
        let mut listing = host.listing();
        let (copy, _receiver, _) = announcing();

        let queued_here = iter::repeat_with(|| {
            let listed = following(QueueItemId::new());
            listing.entries[0].id = listed;
            copy.mirror(&listing);
            let queued = copy.prompt(prompt(EDITED)).unwrap();
            (queued == listed).then_some(queued)
        })
        .find_map(convert::identity)
        .unwrap();

        let shown = copy
            .entries()
            .into_iter()
            .find(|entry| entry.id == queued_here && entry.summary == EDITED)
            .expect(LISTED);
        assert_eq!(shown.mode, Some(QueuedMode::Build), "{OWN_DETAILS}");
        assert_eq!(
            shown.attachments,
            QueueAttachments::default(),
            "{OWN_DETAILS}"
        );
    }

    #[test]
    fn a_held_prompt_being_edited_stays_held() {
        let (queue, _receiver, _) = announcing();
        let id = held(&queue, prompt(PROMPT));
        queue.begin_edit(id).expect(DRAFTED);

        let released = queue.release(id).unwrap();

        assert!(released.is_none());
        assert_eq!(entry(&queue, id).lane, QueueLane::Held);
    }

    #[test]
    fn a_cancelled_edit_of_a_held_prompt_lets_it_be_edited_again() {
        let (queue, _receiver, _) = announcing();
        let id = held(&queue, prompt(PROMPT));
        queue.begin_edit(id).expect(DRAFTED);

        assert!(queue.cancel_edit(id));

        assert!(!entry(&queue, id).editing);
        assert!(queue.begin_edit(id).is_some(), "{DRAFTED}");
    }

    #[test_case(false, false => false ; "a_blank_edit_of_a_waiting_prompt_is_refused")]
    #[test_case(true, false => false ; "a_blank_edit_of_a_held_prompt_is_refused")]
    #[test_case(false, true => true ; "an_image_edit_of_a_waiting_prompt_is_applied")]
    #[test_case(true, true => true ; "an_image_edit_of_a_held_prompt_is_applied")]
    fn an_edit_with_nothing_to_send_is_refused(is_held: bool, image: bool) -> bool {
        let (queue, _receiver, _) = announcing();
        let id = if is_held {
            held(&queue, prompt(PROMPT))
        } else {
            queue.prompt(prompt(PROMPT)).unwrap()
        };
        let revision = queue.listing().revision;
        let replacement = AgentInput {
            images: image
                .then(|| ImageSource::new(ImageMediaType::Png, Arc::from(IMAGE_DATA)))
                .into_iter()
                .collect(),
            ..prompt(BLANK)
        };

        let applied = queue.edit_prepared(id, replacement);

        if !applied {
            assert_eq!(entry(&queue, id).summary, PROMPT, "{UNTOUCHED}");
            assert_eq!(queue.listing().revision, revision, "{UNTOUCHED}");
        }
        applied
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

    /// Of two controllers naming one id at once, exactly one is admitted and the
    /// other hears that an entry waits under it.
    #[test]
    fn two_admissions_racing_on_one_id_admit_exactly_one() {
        let (queue, _receiver, _) = announcing();
        let history = SharedHistory::default();
        for _ in 0..RACES {
            let message = MessageId::generate();
            let start = Barrier::new(CONTENDERS);
            let admit = || {
                start.wait();
                queue.admit(Some(message), &history, || {
                    Ok(queue.prompt(AgentInput {
                        message_id: Some(message),
                        ..input()
                    }))
                })
            };

            let outcomes = thread::scope(|scope| {
                let rival = scope.spawn(admit);
                [admit(), rival.join().unwrap()]
            });

            let pending = format!("{PENDING_MESSAGE_ERR}: {message}");
            let admitted = outcomes
                .iter()
                .filter(|outcome| matches!(outcome, Ok(Ok(_))));
            assert_eq!(admitted.count(), 1, "{outcomes:?}");
            assert!(
                outcomes
                    .iter()
                    .any(|outcome| outcome.as_ref().err() == Some(&pending)),
                "{outcomes:?}"
            );
        }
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
        let controller = ControllerId::generate();
        queue.allow_next_turn(controller, turn_ready);
        if let Some(ready) = automatic_ready {
            queue.allow_automatic_runs(controller, ready, None);
        }
        queue.automatic_held()
    }

    #[test]
    fn a_started_run_holds_the_next_automatic_one_only_for_a_controller_that_gates_them() {
        let (queue, receiver, _) = announcing();
        let (turns, automatic) = (ControllerId::generate(), ControllerId::generate());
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
        let controller = ControllerId::generate();
        queue.hold_automatic_runs(STARTED_RUN);

        queue.allow_automatic_runs(controller, true, heard);

        queue.automatic_held()
    }

    /// A controller says its next turn may go once it read the run's end, which reaches it
    /// before the run stops processing. The tab in process says it again when the run finishes;
    /// a controller across a link hears no finish, so the finish lets the turn go for it.
    #[test_case(true => true ; "across_a_link_the_finish_lets_it_go")]
    #[test_case(false => false ; "in_process_it_waits_to_be_said_again")]
    fn readiness_said_while_a_run_processes(across: bool) -> bool {
        let (queue, receiver, _) = announcing();
        let controller = ControllerId::generate();
        queue.allow_next_turn(controller, true);
        queue.prompt(prompt(PROMPT)).unwrap();
        queue.prompt(prompt(EDITED)).unwrap();
        assert_eq!(claimed_ids(&receiver).len(), 1);
        queue.hold_gated_turn(&receiver);

        match across {
            true => {
                queue.change_holds(
                    controller,
                    FIRST_ATTACHMENT,
                    HoldChange::Set(ControllerHold::NextTurn(true)),
                );
            }
            false => queue.allow_next_turn(controller, true),
        }
        receiver.finish_run(0, false);

        !claimed_ids(&receiver).is_empty()
    }

    /// A removal holds the session's runs while the runtime holds the dispatch lock: a run the
    /// runtime picks there makes the session busy, a claim that picks nothing never does.
    #[test_case(true; "a_run_picked_under_the_lock_is_busy")]
    #[test_case(false; "a_claim_picking_nothing_leaves_the_session_idle")]
    fn a_removal_holding_runs_under_the_runtimes_dispatch_lock_hears_what_it_picked(picks: bool) {
        let (queue, receiver, _) = announcing();
        let dispatch = queue.sender().lock_dispatch();

        let (reply, busy) = ControlReply::channel();
        queue.begin_vacate(reply);
        if picks {
            receiver.mark_picked_run_locked();
        }
        drop(dispatch);

        assert_eq!(
            busy.recv_timeout(ANSWER_WAIT).ok().and_then(Result::ok),
            Some(picks),
            "{MISJUDGED_BY_THE_LOCK}"
        );
        assert!(queue.vacating());
    }
}
