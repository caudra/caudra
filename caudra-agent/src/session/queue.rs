//! A session's queue of work for its runtime: prompts, steers, interrupts and
//! compactions in one FIFO, claimed between runs and at a run's boundaries.
//!
//! Shutdown rides on `Drop`: when the last [`QueueSender`] goes away, flume
//! closes the notify channel, so the receiver's `recv_notify` wakes with an
//! `Err` and the runtime falls out of its main loop on its own. That way
//! nobody needs a separate "please stop" flag, and callers can't forget to
//! set it.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};

use caudra_storage::id::{ControllerId, MessageId};
use caudra_storage::sessions::{
    StoredImage, StoredMode, StoredPasteRange, StoredPromptAdmission, StoredQueuedPrompt,
};
use flume::{Receiver, Sender};
use tracing::warn;

use crate::session::control::{
    Controller, PendingPrompt, QueueAttachments, QueueControl, QueueDraft, QueueEntrySnapshot,
    QueueItem, QueueLane, QueueRemoval, QueuedMessage, QueuedMode,
};
use crate::{
    AgentInput, AgentMode, EditableQueue, EditableQueueReceiver, ExtractedCommand, ImageSource,
    InterruptSource, PromptAdmission, QueueChangeRefusal, QueueDelivery, QueueItemId,
    QueueRevision, QueuedInterrupt, editable_queue,
};

pub const COMPACT_LABEL: &str = "/compact";
const PAUSED_AFTER_FAILURE: u8 = 1;
const PAUSED_BY_CONTROLLER: u8 = 2;

/// Whether the host holds every dispatch for a while, such as during a
/// sandbox transfer, whatever the session's own guard says.
pub type DispatchHold = fn() -> bool;

/// Tells the session's hosts of an item that left the queue without a run
/// taking it, so a host that owes its sender an answer gives one.
pub type RemovalAnnouncer = Arc<dyn Fn(QueueRemoval) + Send + Sync>;

type RemovalSlot = Arc<Mutex<Option<RemovalAnnouncer>>>;

fn announce(slot: &RemovalSlot, removal: QueueRemoval) {
    let announcer = lock(slot).clone();
    if let Some(announcer) = announcer {
        announcer(removal);
    }
}

#[derive(PartialEq, Eq)]
enum MovementLane {
    Visible(PromptAdmission),
    Hidden,
}

impl QueueItem {
    /// A prompt the caller built in full, waiting under `run_id`.
    pub fn prepared(
        input: AgentInput,
        run_id: u64,
        admission: PromptAdmission,
        controller: Option<Controller>,
    ) -> Self {
        Self::built(input, run_id, admission, controller, false)
    }

    /// A prompt the caller built in full and shows already, waiting under `run_id`.
    pub fn shown(input: AgentInput, run_id: u64, controller: Option<Controller>) -> Self {
        Self::built(input, run_id, PromptAdmission::Queue, controller, true)
    }

    fn built(
        input: AgentInput,
        run_id: u64,
        admission: PromptAdmission,
        controller: Option<Controller>,
        displayed: bool,
    ) -> Self {
        Self::Message {
            text: input.message.clone(),
            image_count: input.images.len(),
            paste_ranges: Vec::new(),
            input: Box::new(input),
            run_id,
            admission,
            displayed,
            prepared: true,
            controller,
        }
    }

    pub fn set_run_id(&mut self, next: u64) {
        match self {
            Self::Message { run_id, .. } | Self::Compact { run_id, .. } => *run_id = next,
        }
    }

    /// Moves an item waiting under a run before `boundary` over to it.
    fn carry_over_to(&mut self, boundary: u64) {
        if self.run_id() < boundary {
            self.set_run_id(boundary);
        }
    }

    pub fn admission(&self) -> PromptAdmission {
        match self {
            Self::Message { admission, .. } => *admission,
            Self::Compact { .. } => PromptAdmission::Queue,
        }
    }

    pub fn mode(&self) -> Option<&AgentMode> {
        match self {
            Self::Message { input, .. } => Some(&input.mode),
            Self::Compact { .. } => None,
        }
    }

    fn movement_lane(&self) -> Option<MovementLane> {
        match self {
            Self::Message {
                admission,
                displayed: false,
                ..
            } => Some(MovementLane::Visible(*admission)),
            Self::Message {
                displayed: true, ..
            } => Some(MovementLane::Hidden),
            Self::Compact { .. } => None,
        }
    }

    fn guide_ready(&self, next_ready: bool, execution_mode: &AgentMode) -> bool {
        self.admission() == PromptAdmission::Steer
            && (next_ready || self.mode() == Some(execution_mode))
    }

    /// Whether a closed gate holds it: a prompt in plan that neither shows already nor takes
    /// over, which waits while the work outside plan can still finish.
    fn gated(&self) -> bool {
        matches!(
            self,
            Self::Message {
                displayed: false,
                ..
            }
        ) && self.admission() != PromptAdmission::Interrupt
            && self.mode().is_some_and(AgentMode::is_planning)
    }

    fn is_priority(&self, next_ready: bool, execution_mode: &AgentMode) -> bool {
        matches!(
            self,
            Self::Message {
                displayed: true,
                ..
            }
        ) || self.admission() == PromptAdmission::Interrupt
            || self.guide_ready(next_ready, execution_mode)
    }

    /// The prompt as a save keeps it; `None` for one already shown or a compaction.
    pub fn pending_prompt(&self) -> Option<PendingPrompt> {
        match self {
            Self::Message {
                text,
                paste_ranges,
                input,
                admission,
                displayed: false,
                controller,
                ..
            } => Some(PendingPrompt {
                text: text.clone(),
                images: input.images.clone(),
                paste_ranges: paste_ranges.clone(),
                admission: *admission,
                controller: controller.clone(),
                mode: Some(if input.mode.is_planning() {
                    StoredMode::Plan
                } else {
                    StoredMode::Build
                }),
            }),
            Self::Message { .. } | Self::Compact { .. } => None,
        }
    }

    fn into_extracted_command(self, id: QueueItemId) -> ExtractedCommand {
        match self {
            Self::Message { input, run_id, .. } => ExtractedCommand::Interrupt(input, run_id, id),
            Self::Compact {
                run_id, message_id, ..
            } => ExtractedCommand::Compact {
                run_id,
                id,
                message_id,
            },
        }
    }
}

#[derive(Clone)]
pub struct QueueSender {
    dispatch_guard: SharedDispatchGuard,
    next_ready: Arc<AtomicBool>,
    owed_next_turn: Arc<AtomicBool>,
    queue: EditableQueue<QueueItem>,
    paused: Arc<AtomicU8>,
    claim_gate: Arc<Mutex<()>>,
    admission: Arc<Mutex<()>>,
    active: Arc<AtomicBool>,
    active_run_id: Arc<AtomicU64>,
    execution_mode: Arc<Mutex<AgentMode>>,
    processing: Arc<AtomicBool>,
    adoption: AdoptionSlot,
    run_finished: Receiver<()>,
    removals: RemovalSlot,
}

pub struct QueueReceiver {
    dispatch_guard: SharedDispatchGuard,
    hold: DispatchHold,
    next_ready: Arc<AtomicBool>,
    /// Readiness a controller across a link asserted while a run processed, which it hears no
    /// finish to assert again: finishing the run lets the next turn go for it.
    owed_next_turn: Arc<AtomicBool>,
    queue: EditableQueueReceiver<QueueItem>,
    paused: Arc<AtomicU8>,
    claim_gate: Arc<Mutex<()>>,
    active: Arc<AtomicBool>,
    active_run_id: Arc<AtomicU64>,
    execution_mode: Arc<Mutex<AgentMode>>,
    processing: Arc<AtomicBool>,
    adoption: AdoptionSlot,
    /// A run's `Done` reaches the owner before [`Self::finish_run`] clears
    /// `processing`, so readiness the owner asserts on seeing it is refused.
    /// Finishing the run wakes the owner to assert it again.
    run_finished: Sender<()>,
    removals: RemovalSlot,
}

/// What may hold the session's queued work: the guard its own front end installs, and every
/// other controller that holds it now.
#[derive(Default)]
struct DispatchGuards {
    local: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    held_by: HashSet<ControllerId>,
}

type SharedDispatchGuard = Arc<Mutex<DispatchGuards>>;

fn guard_allows(guard: &SharedDispatchGuard) -> bool {
    guard.lock().is_ok_and(|guard| {
        guard.held_by.is_empty() && guard.local.as_ref().is_none_or(|local| local())
    })
}

type AdoptionSlot = Arc<Mutex<Adoption>>;

/// A selection the session settled on without a message to carry it, waiting
/// for the runtime to put it in force.
#[derive(Default)]
struct Adoption {
    next: Option<AgentInput>,
    applying: bool,
}

pub fn queue() -> (QueueSender, QueueReceiver) {
    queue_held_by(|| false)
}

pub fn queue_held_by(hold: DispatchHold) -> (QueueSender, QueueReceiver) {
    let (queue, receiver) = editable_queue();
    let paused = Arc::new(AtomicU8::new(0));
    let claim_gate = Arc::new(Mutex::new(()));
    let active = Arc::new(AtomicBool::new(false));
    let active_run_id = Arc::new(AtomicU64::new(0));
    let execution_mode = Arc::new(Mutex::new(AgentMode::Build));
    let processing = Arc::new(AtomicBool::new(false));
    let dispatch_guard = SharedDispatchGuard::default();
    let next_ready = Arc::new(AtomicBool::new(true));
    let owed_next_turn = Arc::new(AtomicBool::new(false));
    let adoption = AdoptionSlot::default();
    let (run_finished_tx, run_finished_rx) = flume::bounded(1);
    let removals = RemovalSlot::default();
    (
        QueueSender {
            dispatch_guard: dispatch_guard.clone(),
            next_ready: Arc::clone(&next_ready),
            owed_next_turn: Arc::clone(&owed_next_turn),
            queue,
            paused: Arc::clone(&paused),
            claim_gate: Arc::clone(&claim_gate),
            admission: Arc::default(),
            active: Arc::clone(&active),
            active_run_id: Arc::clone(&active_run_id),
            execution_mode: Arc::clone(&execution_mode),
            processing: Arc::clone(&processing),
            adoption: Arc::clone(&adoption),
            run_finished: run_finished_rx,
            removals: Arc::clone(&removals),
        },
        QueueReceiver {
            dispatch_guard,
            hold,
            next_ready,
            owed_next_turn,
            queue: receiver,
            paused,
            claim_gate,
            active,
            active_run_id,
            execution_mode,
            processing,
            adoption,
            run_finished: run_finished_tx,
            removals,
        },
    )
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl PendingPrompt {
    pub fn from_stored(prompt: &StoredQueuedPrompt, admission: StoredPromptAdmission) -> Self {
        Self {
            text: prompt.text.clone(),
            images: prompt
                .images
                .iter()
                .filter_map(|image| {
                    ImageSource::try_from(image.clone())
                        .inspect_err(|error| warn!(%error, "skipping stored queued image"))
                        .ok()
                })
                .collect(),
            paste_ranges: prompt
                .paste_ranges
                .iter()
                .map(|range| range.start..range.end)
                .collect(),
            admission: match admission {
                StoredPromptAdmission::Queue => PromptAdmission::Queue,
                StoredPromptAdmission::Steer => PromptAdmission::Steer,
                StoredPromptAdmission::Interrupt => PromptAdmission::Interrupt,
            },
            mode: prompt.mode,
            controller: None,
        }
    }

    pub fn stored(&self) -> StoredQueuedPrompt {
        StoredQueuedPrompt {
            mode: self.mode,
            text: self.text.clone(),
            images: self.images.iter().map(StoredImage::from).collect(),
            paste_ranges: self
                .paste_ranges
                .iter()
                .map(|range| StoredPasteRange {
                    start: range.start,
                    end: range.end,
                })
                .collect(),
        }
    }

    pub fn stored_admission(&self) -> StoredPromptAdmission {
        match self.admission {
            PromptAdmission::Queue => StoredPromptAdmission::Queue,
            PromptAdmission::Steer => StoredPromptAdmission::Steer,
            PromptAdmission::Interrupt => StoredPromptAdmission::Interrupt,
        }
    }
}

impl QueueControl for QueueSender {
    fn wake_dispatch(&self) {
        self.queue.wake();
    }

    fn allow_next_turn(&self, ready: bool) {
        let _claim = self.lock_dispatch();
        self.allow_next_turn_locked(ready);
    }

    fn set_execution_mode(&self, mode: AgentMode) {
        let _claim = self.lock_dispatch();
        *lock(&self.execution_mode) = mode;
        self.queue.wake();
    }

    /// Hands a settled session's selection to the runtime. A later request
    /// replaces one not yet applied: only the newest selection matters.
    fn request_adoption(&self, input: AgentInput) {
        lock(&self.adoption).next = Some(input);
        self.queue.wake();
    }

    fn push(&self, entry: QueueItem) -> QueueItemId {
        if matches!(
            entry,
            QueueItem::Message {
                displayed: true,
                ..
            }
        ) {
            let run_id = entry.run_id();
            self.queue.retain_mut_and_push(entry, |_, item| {
                item.carry_over_to(run_id);
                true
            })
        } else {
            self.queue.push(entry)
        }
    }

    fn restore_pending(
        &self,
        entries: &mut dyn Iterator<Item = QueueItem>,
        delivery: QueueDelivery,
        ready: bool,
    ) {
        let _claim = self.lock_dispatch();
        self.next_ready
            .store(ready && !self.is_processing(), Ordering::Release);
        self.queue.set_delivery(delivery);
        for entry in entries {
            self.queue.push(entry);
        }
        self.queue.wake();
    }

    fn remove_id(&self, id: QueueItemId) -> Option<QueueItem> {
        self.queue.remove_with_delivery_guard(id, |item| {
            matches!(
                item,
                QueueItem::Message {
                    admission: PromptAdmission::Queue,
                    displayed: false,
                    ..
                }
            )
        })
    }

    fn begin_edit(&self, id: QueueItemId) -> Option<QueueDraft> {
        self.queue.begin_edit(id, |item| match item {
            QueueItem::Message {
                text,
                paste_ranges,
                input,
                ..
            } => Some(QueueDraft {
                text: text.clone(),
                paste_ranges: paste_ranges.clone(),
                images: input.images.clone(),
            }),
            QueueItem::Compact { .. } => None,
        })
    }

    fn finish_edit(&self, id: QueueItemId, message: QueuedMessage) -> bool {
        self.queue.finish_edit(id, move |item| {
            if let QueueItem::Message {
                text: display,
                image_count,
                paste_ranges,
                input,
                ..
            } = item
            {
                display.clone_from(&message.text);
                *image_count = message.images.len();
                paste_ranges.clone_from(&message.paste_ranges);
                input.message = message.text;
                input.images = message.images;
                input.mentions = message.mentions;
                input.commits = message.commits;
            }
        })
    }

    fn cancel_edit(&self, id: QueueItemId) -> bool {
        self.queue.cancel_edit(id)
    }

    /// Moves a queued or steering prompt between those two lanes. An interrupt
    /// is only ever queued with the cancel that makes room for it.
    fn set_admission(&self, id: QueueItemId, admission: PromptAdmission) -> bool {
        if admission == PromptAdmission::Interrupt
            || !self
                .queue
                .entries(|candidate, item, _| {
                    candidate == id
                        && matches!(
                            item,
                            QueueItem::Message {
                                admission: PromptAdmission::Queue | PromptAdmission::Steer,
                                displayed: false,
                                ..
                            }
                        )
                })
                .contains(&true)
        {
            return false;
        }
        self.queue.update_with_delivery_guard(
            id,
            |item| {
                if let QueueItem::Message {
                    admission: current, ..
                } = item
                {
                    *current = admission;
                }
            },
            |item| {
                matches!(
                    item,
                    QueueItem::Message {
                        admission: PromptAdmission::Queue,
                        displayed: false,
                        ..
                    }
                )
            },
        )
    }

    fn move_up(&self, id: QueueItemId) -> bool {
        self.queue.move_up_by(id, QueueItem::movement_lane)
    }

    fn move_down(&self, id: QueueItemId) -> bool {
        self.queue.move_down_by(id, QueueItem::movement_lane)
    }

    fn clear(&self) {
        self.queue.clear();
        self.paused
            .fetch_and(!PAUSED_AFTER_FAILURE, Ordering::AcqRel);
    }

    fn replace(
        &self,
        cancelled_run_id: u64,
        run_id: u64,
        mut replacement: QueueItem,
    ) -> (QueueItemId, bool) {
        let _claim = self.lock_dispatch();
        let active = self.active.load(Ordering::Acquire)
            && self.active_run_id.load(Ordering::Relaxed) == cancelled_run_id;
        replacement.set_run_id(run_id);
        let mut superseded = Vec::new();
        let id = self.queue.retain_mut_and_push(replacement, |id, item| {
            if item.admission() == PromptAdmission::Interrupt {
                superseded.push(QueueRemoval {
                    id,
                    message_id: item.message_id(),
                });
                return false;
            }
            if matches!(
                item,
                QueueItem::Message {
                    run_id,
                    displayed: true,
                    ..
                } if *run_id == cancelled_run_id
            ) {
                return false;
            }
            item.set_run_id(run_id);
            true
        });
        superseded
            .into_iter()
            .for_each(|removal| self.announce_removal(removal));
        (id, active)
    }

    fn update_pending_replacement(
        &self,
        run_id: u64,
        replacement: QueueItem,
    ) -> Result<QueueItemId, Box<QueueItem>> {
        let _claim = self.lock_dispatch();
        if !self
            .queue
            .has_matching(|item| item.admission() == PromptAdmission::Interrupt)
        {
            return Err(Box::new(replacement));
        }
        let mut superseded = Vec::new();
        let id = self.queue.retain_mut_and_push(replacement, |id, item| {
            if item.admission() == PromptAdmission::Interrupt {
                superseded.push(QueueRemoval {
                    id,
                    message_id: item.message_id(),
                });
                return false;
            }
            item.set_run_id(run_id);
            true
        });
        superseded
            .into_iter()
            .for_each(|removal| self.announce_removal(removal));
        Ok(id)
    }

    fn resume(&self) {
        self.paused
            .fetch_and(!PAUSED_AFTER_FAILURE, Ordering::AcqRel);
        self.queue.wake();
    }

    fn set_paused(&self, paused: bool) {
        let _claim = self.lock_dispatch();
        if paused {
            self.paused.fetch_or(PAUSED_BY_CONTROLLER, Ordering::AcqRel);
        } else {
            self.paused
                .fetch_and(!PAUSED_BY_CONTROLLER, Ordering::AcqRel);
            self.queue.wake();
        }
    }

    fn set_delivery(&self, delivery: QueueDelivery) {
        self.queue.set_delivery(delivery);
    }

    fn toggle_delivery(&self) -> QueueDelivery {
        self.queue.toggle_delivery()
    }
}

impl QueueSender {
    pub(crate) fn mirror(
        &self,
        items: impl IntoIterator<Item = (QueueItemId, QueueItem, bool)>,
        delivery: QueueDelivery,
    ) {
        self.queue.mirror(items, delivery);
    }

    /// Puts `item` back under `id` right behind the entries of `ahead` still waiting, as
    /// [`EditableQueue::reinsert`] does.
    pub(crate) fn reinsert(&self, id: QueueItemId, item: QueueItem, ahead: &[QueueItemId]) {
        self.queue.reinsert(id, item, ahead);
    }

    /// The ids of the entries waiting ahead of `id`.
    pub fn ahead_of(&self, id: QueueItemId) -> Vec<QueueItemId> {
        self.queue
            .entries(|candidate, _, _| candidate)
            .into_iter()
            .take_while(|candidate| *candidate != id)
            .collect()
    }

    pub fn edit_prepared(&self, id: QueueItemId, replacement: AgentInput) -> bool {
        if replacement.is_blank()
            || self
                .queue
                .begin_edit(id, |item| {
                    matches!(item, QueueItem::Message { .. }).then_some(())
                })
                .is_none()
        {
            return false;
        }
        self.queue.finish_edit(id, |item| {
            if let QueueItem::Message {
                text,
                image_count,
                paste_ranges,
                input,
                prepared,
                ..
            } = item
            {
                text.clone_from(&replacement.message);
                *image_count = replacement.images.len();
                paste_ranges.clear();
                input.replace_content(replacement);
                *prepared = true;
            }
        })
    }

    /// Whether an entry still waiting carries `message` as its message id.
    pub fn waits_under(&self, message: MessageId) -> bool {
        self.queue
            .has_matching(|item| item.message_id() == Some(message))
    }

    /// Whether a prompt waits here stamped with a mode `stamped` accepts.
    pub fn has_stamped(&self, stamped: impl Fn(&AgentMode) -> bool) -> bool {
        self.queue.has_matching(
            |item| matches!(item, QueueItem::Message { input, .. } if stamped(&input.mode)),
        )
    }

    /// Maps every item in queue order, with whether it is being edited.
    pub fn entries<R>(&self, map: impl FnMut(QueueItemId, &QueueItem, bool) -> R) -> Vec<R> {
        self.queue.entries(map)
    }

    pub fn snapshot_entries(&self) -> Vec<QueueEntrySnapshot> {
        self.queue.entries(|id, item, editing| {
            let (lane, controller, summary) = match item {
                QueueItem::Message {
                    text,
                    admission,
                    displayed,
                    controller,
                    ..
                } => (
                    if *displayed {
                        QueueLane::Submitted
                    } else {
                        match admission {
                            PromptAdmission::Queue => QueueLane::Queue,
                            PromptAdmission::Steer => QueueLane::Steer,
                            PromptAdmission::Interrupt => QueueLane::Interrupt,
                        }
                    },
                    controller.clone(),
                    text.clone(),
                ),
                QueueItem::Compact { controller, .. } => {
                    (QueueLane::Compact, controller.clone(), COMPACT_LABEL.into())
                }
            };
            let (mode, attachments) = match item {
                QueueItem::Message { input, .. } => (
                    Some(QueuedMode::from(&input.mode)),
                    QueueAttachments::from(&**input),
                ),
                QueueItem::Compact { .. } => (None, QueueAttachments::default()),
            };
            QueueEntrySnapshot {
                id,
                message_id: item.message_id(),
                lane,
                controller,
                summary,
                editing,
                mode,
                attachments,
            }
        })
    }

    /// Puts `id` before `before` in its own lane, as [`EditableQueue::place_by`] does.
    pub fn place(
        &self,
        id: QueueItemId,
        before: Option<QueueItemId>,
    ) -> Result<bool, QueueChangeRefusal> {
        self.queue.place_by(id, before, QueueItem::movement_lane)
    }

    /// The whole input of the prompt `id` waiting here.
    pub fn input(&self, id: QueueItemId) -> Option<AgentInput> {
        self.queue
            .entries(|candidate, item, _| match item {
                QueueItem::Message { input, .. } if candidate == id => Some((**input).clone()),
                QueueItem::Message { .. } | QueueItem::Compact { .. } => None,
            })
            .into_iter()
            .flatten()
            .next()
    }

    pub fn revision(&self) -> QueueRevision {
        self.queue.revision()
    }

    pub fn announce_removals(&self, announcer: RemovalAnnouncer) {
        *lock(&self.removals) = Some(announcer);
    }

    pub fn announce_removal(&self, removal: QueueRemoval) {
        announce(&self.removals, removal);
    }

    /// Carries every item waiting under a run before `boundary` over to it.
    pub fn carry_over(&self, boundary: u64) {
        self.queue
            .update_unlisted(|item| item.carry_over_to(boundary));
    }

    /// Drops at once, announcing each, what a claim would drop for waiting
    /// under a run older than `min_run_id`.
    pub fn drop_below(&self, min_run_id: u64) {
        let stale = self
            .queue
            .entries(|id, item, _| (item.run_id() < min_run_id).then_some(id));
        for id in stale.into_iter().flatten() {
            if let Some(item) = self.queue.remove(id) {
                self.announce_removal(QueueRemoval {
                    id,
                    message_id: item.message_id(),
                });
            }
        }
    }

    /// [`QueueControl::allow_next_turn`] under the dispatch lock its caller holds.
    pub fn allow_next_turn_locked(&self, ready: bool) {
        if !ready {
            self.owed_next_turn.store(false, Ordering::Release);
        }
        let ready = ready && !self.is_processing();
        self.set_next_ready(ready);
    }

    /// [`Self::allow_next_turn_locked`] for a controller across a link, which hears no finish
    /// to assert readiness again: readiness the run still processing refuses is owed to it once
    /// the run finishes.
    pub fn allow_next_turn_unwoken_locked(&self, ready: bool) {
        self.allow_next_turn_locked(ready);
        if ready && self.is_processing() {
            self.owed_next_turn.store(true, Ordering::Release);
        }
    }

    /// Lets the next turn go even while a run is still processing, for a hold no one is left
    /// to lift, under the dispatch lock its caller holds.
    pub fn release_next_turn_locked(&self) {
        self.set_next_ready(true);
    }

    fn set_next_ready(&self, ready: bool) {
        if self.next_ready.swap(ready, Ordering::AcqRel) != ready && ready {
            self.queue.wake();
        }
    }

    pub fn controller_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire) & PAUSED_BY_CONTROLLER != 0
    }

    pub fn lock_dispatch(&self) -> MutexGuard<'_, ()> {
        lock(&self.claim_gate)
    }

    /// Holds a controller's admission from the check that no entry waits under its message id
    /// through the push of its own entry.
    pub fn lock_admission(&self) -> MutexGuard<'_, ()> {
        lock(&self.admission)
    }

    /// [`Self::lock_dispatch`] for a caller that must not wait on the runtime, as a tab's own
    /// thread: none while the runtime holds it to pick a run.
    pub fn try_lock_dispatch(&self) -> Option<MutexGuard<'_, ()>> {
        match self.claim_gate.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn dispatch_locked(&self) -> bool {
        self.claim_gate.try_lock().is_err()
    }

    pub fn has_priority_input(&self) -> bool {
        let execution_mode = lock(&self.execution_mode);
        let next_ready = self.next_ready.load(Ordering::Acquire);
        self.queue
            .has_matching(|item| item.is_priority(next_ready, &execution_mode))
    }

    pub fn is_closed(&self) -> bool {
        self.queue.is_closed()
    }

    /// Held until the runtime has finished applying, so the session never
    /// reads as settled while the selection is half in force.
    pub fn adoption_pending(&self) -> bool {
        let adoption = lock(&self.adoption);
        adoption.applying || adoption.next.is_some()
    }

    /// Reads as pending while a host the copy cannot see into puts the selection in force,
    /// until [`Self::host_adopted`].
    pub fn await_host_adoption(&self) {
        lock(&self.adoption).applying = true;
    }

    pub fn host_adopted(&self) {
        lock(&self.adoption).applying = false;
    }

    pub fn set_dispatch_guard(&self, guard: Arc<dyn Fn() -> bool + Send + Sync>) {
        if let Ok(mut guards) = self.dispatch_guard.lock() {
            guards.local = Some(guard);
        }
    }

    /// Holds queued work while `controller` says so, waking the dispatch once it lets go.
    pub fn hold_dispatch(&self, controller: ControllerId, held: bool) {
        let Ok(mut guards) = self.dispatch_guard.lock() else {
            return;
        };
        if held {
            guards.held_by.insert(controller);
        } else if guards.held_by.remove(&controller) {
            drop(guards);
            self.queue.wake();
        }
    }

    /// Whether the session's own dispatch guard lets queued work go now.
    #[cfg(debug_assertions)]
    pub fn dispatch_guard_allows(&self) -> bool {
        guard_allows(&self.dispatch_guard)
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_processing(&self) -> bool {
        self.processing.load(Ordering::Acquire)
    }

    pub fn run_finished(&self) -> &Receiver<()> {
        &self.run_finished
    }

    pub fn delivery(&self) -> QueueDelivery {
        self.queue.delivery()
    }

    #[cfg(debug_assertions)]
    pub fn text_messages(&self) -> Vec<String> {
        self.pending_prompts()
            .into_iter()
            .map(|prompt| prompt.text)
            .collect()
    }

    pub fn pending_prompts(&self) -> Vec<PendingPrompt> {
        self.queue
            .entries(|_, item, _| item.pending_prompt())
            .into_iter()
            .flatten()
            .collect()
    }
}

impl QueueReceiver {
    /// Claims the newest selection. It stays pending until
    /// [`Self::finish_adoption`], and a request made meanwhile waits its turn.
    pub fn claim_adoption(&self) -> Option<AgentInput> {
        let mut adoption = lock(&self.adoption);
        let next = adoption.next.take();
        adoption.applying |= next.is_some();
        next
    }

    pub fn finish_adoption(&self) {
        lock(&self.adoption).applying = false;
    }

    pub fn set_execution_mode(&self, mode: AgentMode) {
        let _claim = lock(&self.claim_gate);
        *lock(&self.execution_mode) = mode;
    }

    pub fn hold_next_turn(&self) {
        self.owed_next_turn.store(false, Ordering::Release);
        self.next_ready.store(false, Ordering::Release);
    }

    fn dispatch_allowed(&self) -> bool {
        !(self.hold)() && guard_allows(&self.dispatch_guard)
    }

    pub fn claim_idle(&self, min_run_id: u64) -> Vec<(QueueItemId, QueueItem)> {
        self.claim_idle_gated(min_run_id, false)
    }

    /// [`Self::claim_idle`], where a `gate_closed` holds every gated prompt and, while one is at
    /// the front, the queued prompts and compactions behind it. Steers it does not gate,
    /// interrupts, and shown prompts are still claimed.
    pub fn claim_idle_gated(
        &self,
        min_run_id: u64,
        gate_closed: bool,
    ) -> Vec<(QueueItemId, QueueItem)> {
        let held = |item: &QueueItem| gate_closed && item.gated();
        let _claim = lock(&self.claim_gate);
        if self.paused.load(Ordering::Acquire) != 0 || !self.dispatch_allowed() {
            return Vec::new();
        }
        if self.is_empty() {
            // A wake with nothing queued never shows as processing, so a prompt
            // submitted meanwhile starts instead of queueing behind no one.
            self.processing.store(false, Ordering::Release);
            return Vec::new();
        }
        self.processing.store(true, Ordering::Release);
        let next_ready = self.next_ready.load(Ordering::Acquire);
        let mut execution_mode = lock(&self.execution_mode);
        loop {
            let immediate = self.queue.claim_one_matching(|item| {
                matches!(
                    item,
                    QueueItem::Message {
                        displayed: true,
                        ..
                    }
                )
            });
            let claimed = if !immediate.is_empty() {
                immediate
            } else if self
                .queue
                .has_matching(|item| item.admission() == PromptAdmission::Interrupt)
            {
                let mut replacement = self.queue.claim_matching_with_anchor(
                    |item| item.admission() == PromptAdmission::Interrupt,
                    |replacement, item| {
                        matches!(
                            item.admission(),
                            PromptAdmission::Steer | PromptAdmission::Interrupt
                        ) && item.mode() == replacement.mode()
                    },
                );
                replacement.sort_by_key(|(_, item)| {
                    usize::from(item.admission() == PromptAdmission::Interrupt)
                });
                replacement
            } else {
                let guide =
                    |item: &QueueItem| item.guide_ready(next_ready, &execution_mode) && !held(item);
                let steered = self.queue.claim_one_matching(guide);
                if !steered.is_empty() {
                    steered
                } else if self.queue.has_matching(guide) {
                    self.processing.store(false, Ordering::Release);
                    return Vec::new();
                } else if self.queue.front_matches(held) {
                    Vec::new()
                } else if next_ready {
                    self.queue.claim_compatible(
                        |item| {
                            matches!(
                                item,
                                QueueItem::Message {
                                    admission: PromptAdmission::Queue,
                                    displayed: false,
                                    ..
                                }
                            )
                        },
                        |first, item| first.mode() == item.mode(),
                    )
                } else {
                    self.queue
                        .claim_front_matching(|item| matches!(item, QueueItem::Compact { .. }))
                }
            };
            if claimed.is_empty() {
                self.processing.store(false, Ordering::Release);
                return claimed;
            }
            let (claimed, dropped): (Vec<_>, Vec<_>) = claimed
                .into_iter()
                .partition(|(_, item)| item.run_id() >= min_run_id);
            for (id, item) in dropped {
                announce(
                    &self.removals,
                    QueueRemoval {
                        id,
                        message_id: item.message_id(),
                    },
                );
            }
            if claimed.is_empty() {
                continue;
            }
            if let Some((run_id, mode)) = claimed.iter().rev().find_map(|(_, item)| match item {
                QueueItem::Message { run_id, input, .. } => Some((*run_id, &input.mode)),
                QueueItem::Compact { .. } => None,
            }) {
                execution_mode.clone_from(mode);
                self.active_run_id.store(run_id, Ordering::Relaxed);
                self.active.store(true, Ordering::Release);
            }
            return claimed;
        }
    }

    pub fn claim_steers(&self) -> Vec<(QueueItemId, QueueItem)> {
        let _claim = lock(&self.claim_gate);
        if self.paused.load(Ordering::Acquire) != 0 || !self.dispatch_allowed() {
            return Vec::new();
        }
        if !self.active.load(Ordering::Acquire) {
            return Vec::new();
        }
        let run_id = self.active_run_id.load(Ordering::Relaxed);
        let execution_mode = lock(&self.execution_mode);
        self.queue.claim_all_matching(|item| {
            item.admission() == PromptAdmission::Steer
                && item.run_id() == run_id
                && item.mode() == Some(&*execution_mode)
        })
    }

    pub fn pause(&self) {
        self.paused.fetch_or(PAUSED_AFTER_FAILURE, Ordering::AcqRel);
    }

    #[cfg(debug_assertions)]
    pub fn set_active_run(&self, run_id: u64) {
        *lock(&self.execution_mode) = AgentMode::Build;
        self.active_run_id.store(run_id, Ordering::Relaxed);
        self.active.store(true, Ordering::Release);
        self.processing.store(true, Ordering::Release);
    }

    /// Marks a run the queue did not start as running under `run_id` in
    /// `mode`, so steers queued under that id reach it at its boundaries.
    pub fn begin_run(&self, run_id: u64, mode: AgentMode) {
        let _claim = lock(&self.claim_gate);
        *lock(&self.execution_mode) = mode;
        self.active_run_id.store(run_id, Ordering::Relaxed);
        self.active.store(true, Ordering::Release);
        self.processing.store(true, Ordering::Release);
    }

    /// Shows a run the session picked as processing from its pick on, under the dispatch lock
    /// its caller holds, so a front end that reads the queue sees the session busy before
    /// [`Self::begin_run`].
    pub fn mark_picked_run_locked(&self) {
        self.processing.store(true, Ordering::Release);
    }

    pub fn clear_active_run(&self) {
        self.active.store(false, Ordering::Release);
        self.processing.store(false, Ordering::Release);
    }

    pub fn is_empty(&self) -> bool {
        !self.queue.has_matching(|_| true)
    }

    /// Whether a claim under `gate_closed` would take something now: a priority prompt the gate
    /// does not hold, or, unless its controller holds the turn, the front.
    pub fn has_claimable(&self, gate_closed: bool, turn_held: bool) -> bool {
        let held = |item: &QueueItem| gate_closed && item.gated();
        let execution_mode = lock(&self.execution_mode);
        let next_ready = self.next_ready.load(Ordering::Acquire);
        self.queue
            .has_matching(|item| item.is_priority(next_ready, &execution_mode) && !held(item))
            || (!turn_held && self.queue.front_matches(|item| !held(item)))
    }

    pub fn finish_run(&self, run_id: u64, failed: bool) -> bool {
        let _claim = lock(&self.claim_gate);
        let proceed = !failed || self.has_newer_interrupt(run_id);
        if !proceed {
            self.pause();
        }
        self.clear_active_run();
        if self.owed_next_turn.swap(false, Ordering::AcqRel) {
            self.next_ready.store(true, Ordering::Release);
        }
        let _ = self.run_finished.try_send(());
        proceed
    }

    pub fn has_newer_interrupt(&self, run_id: u64) -> bool {
        self.dispatch_allowed()
            && self.queue.has_matching(|item| {
                item.admission() == PromptAdmission::Interrupt && item.run_id() > run_id
            })
    }

    /// Runs `publish` under the queue lock, so a drain event can never
    /// interleave with a concurrent push.
    pub fn publish_if_empty(&self, publish: impl FnOnce()) -> bool {
        self.queue.publish_if_empty(publish)
    }

    pub async fn recv_notify(&self) -> Result<(), flume::RecvError> {
        self.queue.recv_notify().await
    }
}

impl InterruptSource for QueueReceiver {
    fn has_pending_input(&self) -> bool {
        self.queue.has_matching(|item| {
            matches!(
                item,
                QueueItem::Message {
                    displayed: false,
                    ..
                }
            )
        })
    }

    fn poll(&self) -> Option<ExtractedCommand> {
        let mut claimed = self.claim_steers();
        match claimed.len() {
            0 => None,
            1 => claimed
                .pop()
                .map(|(id, item)| item.into_extracted_command(id)),
            _ => Some(ExtractedCommand::InterruptBatch(
                claimed
                    .into_iter()
                    .filter_map(|(id, item)| match item {
                        QueueItem::Message { input, run_id, .. } => Some(QueuedInterrupt {
                            id,
                            input: *input,
                            run_id,
                        }),
                        QueueItem::Compact { .. } => None,
                    })
                    .collect(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::iter::once;
    use std::path::PathBuf;
    use std::sync::{Arc, Barrier, Mutex};
    use std::thread;

    use super::*;
    use caudra_workspace::PlanRef;
    use test_case::test_case;

    const PLAN_PATH: &str = ".caudra/plans/test.md";
    const OTHER_PLAN_PATH: &str = ".caudra/plans/other.md";
    const REMOTE_PLAN: &str = "plan-1";
    const OTHER_REMOTE_PLAN: &str = "plan-2";
    const EDITED_PROMPT: &str = "edited prompt";
    const ADOPTION_RELEASED_EARLY: &str =
        "the session must not read as settled while an adoption is outstanding";

    fn remote_plan(reference: &str) -> AgentMode {
        AgentMode::RemotePlan(PlanRef::new(reference).unwrap())
    }

    #[test_case(PromptAdmission::Interrupt, QueueDelivery::Separate, true, &[&[2, 3], &[0], &[1]]; "replacement_priority")]
    #[test_case(PromptAdmission::Interrupt, QueueDelivery::Separate, false, &[&[2, 3], &[0], &[1]]; "replacement_while_next_held")]
    #[test_case(PromptAdmission::Interrupt, QueueDelivery::TogetherNextTurn, true, &[&[2, 3], &[0, 1]]; "replacement_preserves_together")]
    #[test_case(PromptAdmission::Interrupt, QueueDelivery::TogetherNextTurn, false, &[&[2, 3], &[0, 1]]; "held_replacement_preserves_together")]
    #[test_case(PromptAdmission::Steer, QueueDelivery::Separate, true, &[&[2], &[3], &[0], &[1]]; "guide_priority")]
    #[test_case(PromptAdmission::Steer, QueueDelivery::Separate, false, &[&[], &[2], &[3], &[0], &[1]]; "incompatible_guides_wait")]
    #[test_case(PromptAdmission::Queue, QueueDelivery::Separate, true, &[&[0], &[1], &[2], &[3]]; "separate_mixed_modes")]
    #[test_case(PromptAdmission::Queue, QueueDelivery::TogetherNextTurn, true, &[&[0, 1], &[2, 3]]; "together_mixed_modes")]
    #[test_case(PromptAdmission::Queue, QueueDelivery::TogetherNextTurn, false, &[&[], &[0, 1], &[2, 3]]; "together_waits_for_readiness")]
    fn restore_is_atomic_for_live_receiver(
        admission: PromptAdmission,
        delivery: QueueDelivery,
        ready: bool,
        expected_batches: &[&[u64]],
    ) {
        let (sender, receiver) = queue();
        let (notified_tx, notified_rx) = flume::bounded(0);
        let (receiver, mut claimed) = thread::scope(|scope| {
            let worker = scope.spawn(move || {
                smol::block_on(receiver.recv_notify()).unwrap();
                assert!(receiver.claim_gate.try_lock().is_err());
                assert_eq!(receiver.next_ready.load(Ordering::Acquire), ready);
                notified_tx.send(()).unwrap();
                let claimed = receiver.claim_idle(0);
                (receiver, claimed)
            });
            let mut entries = [
                AgentMode::Build,
                AgentMode::Build,
                AgentMode::Plan(PLAN_PATH.into()),
                AgentMode::Plan(PLAN_PATH.into()),
            ]
            .into_iter()
            .enumerate()
            .map(|(index, mode)| {
                if index == 1 {
                    notified_rx.recv().unwrap();
                }
                let planning = mode.is_planning();
                let mut item = msg_with_mode(false, mode);
                item.set_run_id(index as u64);
                if planning
                    && let QueueItem::Message {
                        admission: current, ..
                    } = &mut item
                {
                    *current = admission;
                }
                item
            });
            sender.restore_pending(&mut entries, delivery, ready);
            worker.join().unwrap()
        });

        for (index, expected) in expected_batches.iter().enumerate() {
            if index != 0 {
                receiver.hold_next_turn();
                receiver.clear_active_run();
                sender.allow_next_turn(true);
                claimed = receiver.claim_idle(0);
            }
            assert_eq!(
                claimed
                    .iter()
                    .map(|(_, item)| item.run_id())
                    .collect::<Vec<_>>(),
                *expected
            );
            if let Some((_, first)) = claimed.first() {
                assert!(claimed.iter().all(|(_, item)| item.mode() == first.mode()));
            }
        }
        assert!(sender.is_empty());
        assert_eq!(sender.delivery(), QueueDelivery::Separate);
    }

    #[test_case(false; "idle")]
    #[test_case(true; "processing")]
    fn restore_cannot_reopen_next_while_processing(processing: bool) {
        let (sender, receiver) = queue();
        if processing {
            sender.push(msg(false));
            assert_eq!(receiver.claim_idle(0).len(), 1);
        }

        sender.restore_pending(&mut once(msg(false)), QueueDelivery::Separate, true);
        assert_eq!(sender.next_ready.load(Ordering::Acquire), !processing);
        receiver.clear_active_run();
        assert_eq!(receiver.claim_idle(0).is_empty(), processing);
        if processing {
            sender.allow_next_turn(true);
            assert_eq!(receiver.claim_idle(0).len(), 1);
        }
        assert!(sender.is_empty());
    }

    #[test_case(AgentMode::Build, AgentMode::Plan(PLAN_PATH.into()); "build_then_plan")]
    #[test_case(AgentMode::Plan(PLAN_PATH.into()), AgentMode::Build; "plan_then_build")]
    #[test_case(AgentMode::Plan(PLAN_PATH.into()), AgentMode::Plan(OTHER_PLAN_PATH.into()); "local_targets")]
    #[test_case(remote_plan(REMOTE_PLAN), remote_plan(OTHER_REMOTE_PLAN); "remote_targets")]
    #[test_case(AgentMode::Plan(PLAN_PATH.into()), remote_plan(REMOTE_PLAN); "local_and_remote")]
    #[test_case(AgentMode::ReadOnly, AgentMode::Build; "read_only_and_build")]
    fn together_batches_partition_at_captured_mode(first_mode: AgentMode, second_mode: AgentMode) {
        let (sender, receiver) = queue();
        let modes = [
            first_mode.clone(),
            first_mode.clone(),
            second_mode.clone(),
            second_mode.clone(),
            first_mode.clone(),
        ];
        let ids = modes
            .iter()
            .map(|mode| sender.push(msg_with_mode(false, mode.clone())))
            .collect::<Vec<_>>();
        sender.set_delivery(QueueDelivery::TogetherNextTurn);

        for partition in [0..2, 2..4, 4..5] {
            let claimed = receiver.claim_idle(0);
            assert_eq!(
                claimed.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
                ids[partition.clone()]
            );
            assert!(
                claimed
                    .iter()
                    .all(|(_, item)| item.mode() == Some(&modes[partition.start]))
            );
            receiver.hold_next_turn();
            receiver.clear_active_run();
            assert!(receiver.claim_idle(0).is_empty());
            sender.allow_next_turn(true);
        }
        assert!(sender.is_empty());
        assert_eq!(sender.delivery(), QueueDelivery::Separate);
    }

    #[test_case(AgentMode::Build, AgentMode::Plan(PLAN_PATH.into()); "build_replacement")]
    #[test_case(AgentMode::Plan(PLAN_PATH.into()), AgentMode::Build; "plan_replacement")]
    #[test_case(AgentMode::Plan(PLAN_PATH.into()), AgentMode::Plan(OTHER_PLAN_PATH.into()); "local_targets")]
    #[test_case(remote_plan(REMOTE_PLAN), remote_plan(OTHER_REMOTE_PLAN); "remote_targets")]
    fn replacement_batches_only_compatible_guides(mode: AgentMode, other_mode: AgentMode) {
        let (sender, receiver) = queue();
        let next = sender.push(msg_with_mode(false, mode.clone()));
        let other_guide = sender.push(steer(other_mode.clone()));
        let first_guide = sender.push(steer(mode.clone()));
        let later_other_guide = sender.push(steer(other_mode.clone()));
        let second_guide = sender.push(steer(mode.clone()));
        let mut replacement = steer(mode.clone());
        if let QueueItem::Message { admission, .. } = &mut replacement {
            *admission = PromptAdmission::Interrupt;
        }
        let (replacement, _) = sender.replace(0, 1, replacement);

        let claimed = receiver.claim_idle(0);
        assert_eq!(
            claimed.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            [first_guide, second_guide, replacement]
        );
        assert!(claimed.iter().all(|(_, item)| item.mode() == Some(&mode)));
        receiver.hold_next_turn();
        assert!(receiver.poll().is_none());
        receiver.clear_active_run();
        assert!(!sender.has_priority_input());
        assert!(receiver.claim_idle(0).is_empty());
        sender.allow_next_turn(true);
        assert_eq!(receiver.claim_idle(0)[0].0, other_guide);
        assert_eq!(receiver.claim_idle(0)[0].0, later_other_guide);
        assert_eq!(receiver.claim_idle(0)[0].0, next);
        assert!(sender.is_empty());
    }

    #[test_case(false; "editing_incompatible_guide")]
    #[test_case(true; "editing_replacement")]
    fn incompatible_guides_cannot_outrun_replacement(edit_replacement: bool) {
        let (sender, receiver) = queue();
        let guide = sender.push(steer(AgentMode::Build));
        let mut replacement = steer(AgentMode::Plan(PLAN_PATH.into()));
        if let QueueItem::Message { admission, .. } = &mut replacement {
            *admission = PromptAdmission::Interrupt;
        }
        let (replacement, _) = sender.replace(0, 1, replacement);
        let editing = if edit_replacement { replacement } else { guide };
        assert!(sender.begin_edit(editing).is_some());
        if edit_replacement {
            assert!(receiver.claim_idle(0).is_empty());
            assert!(sender.cancel_edit(editing));
        }
        let claimed = receiver.claim_idle(0);
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].0, replacement);
        assert_eq!(sender.len(), 1);
        if !edit_replacement {
            assert!(sender.cancel_edit(editing));
        }
        assert_eq!(receiver.claim_idle(0)[0].0, guide);
    }

    #[test_case(false; "submitted_guide")]
    #[test_case(true; "moved_from_next")]
    fn mode_transition_guides_wait_for_next_ready(move_from_next: bool) {
        let (sender, receiver) = queue();
        sender.set_execution_mode(AgentMode::Build);
        receiver.set_active_run(0);
        receiver.hold_next_turn();
        let mode = AgentMode::Plan(PLAN_PATH.into());
        let plan = sender.push(if move_from_next {
            msg_with_mode(false, mode.clone())
        } else {
            steer(mode.clone())
        });
        if move_from_next {
            assert!(sender.set_admission(plan, PromptAdmission::Steer));
        }
        assert!(!sender.has_priority_input());
        assert!(receiver.poll().is_none());
        receiver.clear_active_run();
        assert!(receiver.claim_idle(0).is_empty());

        let guide = sender.push(steer(AgentMode::Build));
        assert!(sender.has_priority_input());
        assert_eq!(receiver.claim_idle(0)[0].0, guide);
        receiver.clear_active_run();
        let result = sender.push(msg(true));
        assert_eq!(receiver.claim_idle(0)[0].0, result);
        sender.allow_next_turn(true);
        receiver.clear_active_run();
        assert!(receiver.claim_idle(0).is_empty());
        sender.allow_next_turn(false);
        assert!(receiver.claim_idle(0).is_empty());
        sender.allow_next_turn(true);
        let claimed = receiver.claim_idle(0);
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].0, plan);
        assert_eq!(claimed[0].1.mode(), Some(&mode));
        assert!(sender.is_empty());
    }

    #[test_case(AgentMode::Build, StoredMode::Build; "build")]
    #[test_case(AgentMode::ReadOnly, StoredMode::Build; "read_only")]
    #[test_case(AgentMode::Plan(PLAN_PATH.into()), StoredMode::Plan; "local_plan")]
    #[test_case(remote_plan(REMOTE_PLAN), StoredMode::Plan; "remote_target")]
    fn edit_reorder_and_snapshot_preserve_captured_mode(mode: AgentMode, stored: StoredMode) {
        let (sender, _receiver) = queue();
        sender.push(msg(false));
        let id = sender.push(msg_with_mode(false, mode.clone()));
        assert!(sender.move_up(id));
        assert!(sender.begin_edit(id).is_some());
        assert_eq!(sender.pending_prompts()[0].mode, Some(stored));
        assert!(sender.finish_edit(
            id,
            QueuedMessage {
                text: EDITED_PROMPT.into(),
                images: Vec::new(),
                mentions: Vec::new(),
                commits: Vec::new(),
                paste_ranges: once(0..EDITED_PROMPT.len()).collect(),
            },
        ));
        assert!(sender.move_down(id));
        assert!(sender.set_admission(id, PromptAdmission::Steer));
        assert_eq!(
            sender.pending_prompts()[1],
            PendingPrompt {
                text: EDITED_PROMPT.into(),
                images: Vec::new(),
                paste_ranges: once(0..EDITED_PROMPT.len()).collect(),
                admission: PromptAdmission::Steer,
                mode: Some(stored),
                controller: None,
            }
        );
        let item = sender.remove_id(id).unwrap();
        assert_eq!(item.mode(), Some(&mode));
    }

    #[test_case(QueueDelivery::Separate, 1; "separate")]
    #[test_case(QueueDelivery::TogetherNextTurn, 2; "together")]
    fn next_waits_for_handoff_without_blocking_guidance_or_results(
        delivery: QueueDelivery,
        count: usize,
    ) {
        let (sender, receiver) = queue();
        receiver.hold_next_turn();
        sender.set_delivery(delivery);
        let first = sender.push(msg(false));
        sender.push(msg(false));
        assert!(receiver.claim_idle(0).is_empty());
        assert!(!sender.has_priority_input());
        assert!(receiver.has_pending_input());
        let guide = sender.push(steer(AgentMode::Build));
        assert!(sender.has_priority_input());
        assert_eq!(receiver.claim_idle(0)[0].0, guide);
        receiver.clear_active_run();
        let mut result = msg(true);
        result.set_run_id(1);
        let result = sender.push(result);
        assert_eq!(receiver.claim_idle(0)[0].0, result);
        sender.allow_next_turn(true);
        receiver.clear_active_run();
        assert!(receiver.claim_idle(0).is_empty());
        sender.allow_next_turn(true);
        let claimed = receiver.claim_idle(0);
        assert_eq!(claimed.len(), count);
        assert_eq!(claimed[0].0, first);
        assert!(claimed.iter().all(|(_, item)| item.run_id() == 1));
    }

    #[test]
    fn readiness_refused_before_the_run_finishes_is_asked_for_again() {
        let (sender, receiver) = queue();
        sender.push(msg(false));
        let next = sender.push(msg(false));
        assert_eq!(receiver.claim_idle(0).len(), 1);
        receiver.hold_next_turn();
        sender.allow_next_turn(true);
        assert!(sender.run_finished().is_empty());

        assert!(receiver.finish_run(0, false));
        assert!(receiver.claim_idle(0).is_empty());
        sender.run_finished().try_recv().unwrap();
        sender.allow_next_turn(true);
        assert_eq!(receiver.claim_idle(0)[0].0, next);
    }

    #[test_case(false; "compact_before_next")]
    #[test_case(true; "compact_after_next")]
    fn parked_queue_preserves_compact_barriers(next_first: bool) {
        let (sender, receiver) = queue();
        receiver.hold_next_turn();
        if next_first {
            sender.push(msg(false));
        }
        sender.push(QueueItem::compact(0));
        assert_eq!(receiver.claim_idle(0).is_empty(), next_first);
    }

    #[test_case(false; "idle")]
    #[test_case(true; "steer")]
    fn network_dispatch_guard_retains_queued_work_until_verified(steering: bool) {
        let (sender, receiver) = queue();
        let allowed = Arc::new(AtomicBool::new(false));
        let guard = allowed.clone();
        sender.set_dispatch_guard(Arc::new(move || guard.load(Ordering::Acquire)));
        sender.push(if steering {
            steer(AgentMode::Build)
        } else {
            msg(false)
        });
        receiver.set_active_run(0);
        if steering {
            assert!(receiver.claim_steers().is_empty());
        } else {
            assert!(receiver.claim_idle(0).is_empty());
        }
        assert_eq!(sender.len(), 1);
        allowed.store(true, Ordering::Release);
        sender.wake_dispatch();
        let claimed = if steering {
            receiver.claim_steers()
        } else {
            receiver.claim_idle(0)
        };
        assert_eq!(claimed.len(), 1);
        assert!(sender.is_empty());
    }

    fn msg(displayed: bool) -> QueueItem {
        msg_with_mode(displayed, AgentMode::Build)
    }

    fn input(mode: AgentMode) -> AgentInput {
        AgentInput {
            message: String::new(),
            mode,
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
            message_id: None,
        }
    }

    fn msg_with_mode(displayed: bool, mode: AgentMode) -> QueueItem {
        QueueItem::Message {
            text: "t".into(),
            image_count: 0,
            paste_ranges: Vec::new(),
            input: Box::new(input(mode)),
            run_id: 0,
            admission: PromptAdmission::Queue,
            displayed,
            prepared: false,
            controller: None,
        }
    }

    #[test_case(msg(false), PromptAdmission::Interrupt => false ; "a_queued_prompt_is_not_made_an_interrupt")]
    #[test_case(QueueItem::Compact { run_id: 0, message_id: None, controller: None }, PromptAdmission::Steer => false ; "a_compaction_is_not_made_a_steer")]
    #[test_case(msg(true), PromptAdmission::Steer => false ; "a_shown_prompt_keeps_its_lane")]
    #[test_case(msg(false), PromptAdmission::Steer => true ; "a_queued_prompt_is_made_a_steer")]
    #[test_case(steer(AgentMode::Build), PromptAdmission::Queue => true ; "a_steer_is_queued")]
    fn only_a_waiting_prompt_moves_between_the_queue_and_the_steers(
        item: QueueItem,
        admission: PromptAdmission,
    ) -> bool {
        let (sender, _receiver) = queue();
        let id = sender.push(item);

        sender.set_admission(id, admission)
    }

    #[test]
    fn adoption_stays_pending_until_the_loop_finishes_applying() {
        let (tx, rx) = queue();
        tx.request_adoption(input(AgentMode::ReadOnly));
        assert!(tx.adoption_pending());

        let claimed = rx.claim_adoption().map(|input| input.mode);
        assert_eq!(claimed, Some(AgentMode::ReadOnly));
        assert!(tx.adoption_pending(), "{ADOPTION_RELEASED_EARLY}");

        rx.finish_adoption();
        assert!(!tx.adoption_pending());
        assert!(rx.claim_adoption().is_none());
    }

    #[test]
    fn a_newer_adoption_replaces_one_not_yet_claimed() {
        let (tx, rx) = queue();
        tx.request_adoption(input(AgentMode::Build));
        tx.request_adoption(input(AgentMode::ReadOnly));

        let claimed = rx.claim_adoption().map(|input| input.mode);
        assert_eq!(claimed, Some(AgentMode::ReadOnly));
        rx.finish_adoption();
        assert!(rx.claim_adoption().is_none());
    }

    #[test]
    fn an_adoption_requested_while_applying_waits_its_turn() {
        let (tx, rx) = queue();
        tx.request_adoption(input(AgentMode::Build));
        rx.claim_adoption();
        tx.request_adoption(input(AgentMode::ReadOnly));
        rx.finish_adoption();

        assert!(tx.adoption_pending(), "{ADOPTION_RELEASED_EARLY}");
        let claimed = rx.claim_adoption().map(|input| input.mode);
        assert_eq!(claimed, Some(AgentMode::ReadOnly));
    }

    #[test]
    fn an_adoption_request_wakes_the_agent_loop() {
        let (tx, rx) = queue();
        tx.request_adoption(input(AgentMode::ReadOnly));

        let woken = smol::block_on(smol::future::poll_once(rx.recv_notify()));
        assert!(matches!(woken, Some(Ok(()))));
    }

    fn steer(mode: AgentMode) -> QueueItem {
        let mut item = msg_with_mode(false, mode);
        if let QueueItem::Message { admission, .. } = &mut item {
            *admission = PromptAdmission::Steer;
        }
        item
    }

    #[test]
    fn nonempty_queue_does_not_publish_drain() {
        let (tx, rx) = queue();
        tx.push(msg(false));
        let called = Cell::new(false);

        rx.publish_if_empty(|| called.set(true));
        assert!(!called.get());
    }

    #[test]
    fn drain_publication_is_serialized_with_push() {
        let (tx, rx) = queue();
        let barrier = Arc::new(Barrier::new(2));
        let order = Arc::new(Mutex::new(Vec::new()));
        let worker_barrier = Arc::clone(&barrier);
        let worker_order = Arc::clone(&order);
        let worker = thread::spawn(move || {
            worker_barrier.wait();
            tx.push(msg(false));
            worker_order.lock().unwrap().push("push");
        });

        rx.publish_if_empty(|| {
            barrier.wait();
            order.lock().unwrap().push("drain");
        });
        worker.join().unwrap();

        assert_eq!(*order.lock().unwrap(), ["drain", "push"]);
    }

    #[test]
    fn together_claim_waits_past_hidden_immediate_item_then_takes_deferred_run() {
        let (tx, rx) = queue();
        tx.push(msg(true));
        tx.push(msg(false));
        tx.push(msg(false));
        tx.set_delivery(QueueDelivery::TogetherNextTurn);

        assert_eq!(rx.claim_idle(0).len(), 1);
        assert_eq!(tx.delivery(), QueueDelivery::TogetherNextTurn);
        assert_eq!(rx.claim_idle(0).len(), 2);
        assert_eq!(tx.delivery(), QueueDelivery::Separate);
    }

    #[test]
    fn compact_is_a_hard_barrier_for_together_claim() {
        let (tx, rx) = queue();
        tx.push(QueueItem::compact(0));
        tx.push(msg(false));
        tx.push(msg(false));
        tx.set_delivery(QueueDelivery::TogetherNextTurn);

        assert!(matches!(
            rx.claim_idle(0).as_slice(),
            [(_, QueueItem::Compact { .. })]
        ));
        assert_eq!(tx.delivery(), QueueDelivery::TogetherNextTurn);
        assert_eq!(rx.claim_idle(0).len(), 2);
    }

    #[test]
    fn claimed_work_stays_processing_until_cleared() {
        let (tx, rx) = queue();
        tx.push(QueueItem::compact(0));

        assert!(!tx.is_processing());
        assert_eq!(rx.claim_idle(0).len(), 1);
        assert!(tx.is_processing());
        rx.clear_active_run();
        assert!(!tx.is_processing());
    }

    #[test]
    fn active_poll_claims_steers_without_consuming_queued_prompts() {
        let (tx, rx) = queue();
        tx.push(msg(false));
        let mut steer = msg(false);
        if let QueueItem::Message { admission, .. } = &mut steer {
            *admission = PromptAdmission::Steer;
        }
        tx.push(steer);
        rx.set_active_run(0);

        assert!(matches!(rx.poll(), Some(ExtractedCommand::Interrupt(..))));
        assert_eq!(tx.len(), 1);
        assert_eq!(rx.claim_idle(0).len(), 1);
    }

    #[test]
    fn active_poll_batches_all_current_steers() {
        let (tx, rx) = queue();
        for _ in 0..2 {
            let mut item = msg(false);
            if let QueueItem::Message { admission, .. } = &mut item {
                *admission = PromptAdmission::Steer;
            }
            tx.push(item);
        }
        rx.set_active_run(0);

        let Some(ExtractedCommand::InterruptBatch(inputs)) = rx.poll() else {
            panic!("expected steering batch");
        };
        assert_eq!(inputs.len(), 2);
        assert!(tx.is_empty());
    }

    #[test]
    fn active_plan_run_only_claims_plan_steers() {
        let (tx, rx) = queue();
        tx.push(msg_with_mode(
            false,
            AgentMode::Plan(PathBuf::from(PLAN_PATH)),
        ));
        assert_eq!(rx.claim_idle(0).len(), 1);
        tx.push(steer(AgentMode::Build));
        tx.push(steer(AgentMode::Plan(PathBuf::from(PLAN_PATH))));

        let Some(ExtractedCommand::Interrupt(input, ..)) = rx.poll() else {
            panic!("expected a plan steer");
        };
        assert!(matches!(input.mode, AgentMode::Plan(_)));
        assert_eq!(tx.len(), 1);
    }

    #[test]
    fn immediate_dispatch_is_claimed_before_later_priority_work() {
        let (tx, rx) = queue();
        tx.push(msg(true));
        let mut interrupt = msg(false);
        if let QueueItem::Message { admission, .. } = &mut interrupt {
            *admission = PromptAdmission::Interrupt;
        }
        tx.push(interrupt);

        let claimed = rx.claim_idle(0);

        assert!(matches!(
            claimed[0].1,
            QueueItem::Message {
                displayed: true,
                ..
            }
        ));
        assert_eq!(
            rx.claim_idle(0)[0].1.admission(),
            PromptAdmission::Interrupt
        );
    }

    #[test]
    fn active_poll_cannot_claim_steers_for_a_newer_run() {
        let (tx, rx) = queue();
        let mut steer = msg(false);
        if let QueueItem::Message {
            admission, run_id, ..
        } = &mut steer
        {
            *admission = PromptAdmission::Steer;
            *run_id = 2;
        }
        tx.push(steer);
        rx.set_active_run(1);

        assert!(rx.poll().is_none());
        assert_eq!(tx.len(), 1);
    }

    #[test]
    fn replacement_removes_unclaimed_immediate_dispatch_and_retags_pending_work() {
        let (tx, rx) = queue();
        let mut immediate = msg(true);
        immediate.set_run_id(1);
        tx.push(immediate);
        let mut pending = msg(false);
        pending.set_run_id(1);
        tx.push(pending);
        let mut old_replacement = msg(false);
        old_replacement.set_run_id(1);
        if let QueueItem::Message { admission, .. } = &mut old_replacement {
            *admission = PromptAdmission::Interrupt;
        }
        tx.push(old_replacement);
        let mut replacement = msg(false);
        replacement.set_run_id(2);
        if let QueueItem::Message { admission, .. } = &mut replacement {
            *admission = PromptAdmission::Interrupt;
        }

        tx.replace(1, 2, replacement);

        assert!(rx.has_newer_interrupt(1));
        let replacement = rx.claim_idle(0);
        assert_eq!(replacement[0].1.admission(), PromptAdmission::Interrupt);
        let pending = rx.claim_idle(0);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].1.run_id(), 2);
        assert!(tx.is_empty());
    }

    #[test]
    fn replacement_claim_batches_guidance_before_interrupt() {
        let (tx, rx) = queue();
        tx.push(msg(false));
        for admission in [PromptAdmission::Steer, PromptAdmission::Interrupt] {
            let mut item = msg(false);
            if let QueueItem::Message {
                admission: current, ..
            } = &mut item
            {
                *current = admission;
            }
            tx.push(item);
        }
        let mut late_steer = msg(false);
        if let QueueItem::Message { admission, .. } = &mut late_steer {
            *admission = PromptAdmission::Steer;
        }
        tx.push(late_steer);

        let replacement = rx.claim_idle(0);
        assert_eq!(replacement.len(), 3);
        assert_eq!(replacement[0].1.admission(), PromptAdmission::Steer);
        assert_eq!(replacement[1].1.admission(), PromptAdmission::Steer);
        assert_eq!(replacement[2].1.admission(), PromptAdmission::Interrupt);
        assert_eq!(rx.claim_idle(0)[0].1.admission(), PromptAdmission::Queue);
    }

    #[test]
    fn paused_queue_waits_for_ui_clear_before_accepting_new_work() {
        let (tx, rx) = queue();
        tx.push(msg(false));
        rx.pause();

        assert!(rx.claim_idle(0).is_empty());
        assert_eq!(tx.len(), 1);

        tx.clear();
        tx.push(msg(false));
        assert_eq!(rx.claim_idle(0).len(), 1);
    }

    #[test_case(false; "host_resume")]
    #[test_case(true; "host_clear")]
    fn controller_pause_survives_host_failure_recovery(clear: bool) {
        let (tx, rx) = queue();
        tx.set_paused(true);
        rx.pause();
        if clear {
            tx.clear();
        } else {
            tx.resume();
        }
        tx.push(msg(false));

        assert!(rx.claim_idle(0).is_empty());
        tx.set_paused(false);
        assert_eq!(rx.claim_idle(0).len(), 1);
    }

    #[test]
    fn releasing_controller_pause_does_not_clear_a_failed_run() {
        let (tx, rx) = queue();
        tx.push(msg(false));
        rx.pause();
        tx.set_paused(true);
        tx.set_paused(false);

        assert!(rx.claim_idle(0).is_empty());
        tx.resume();
        assert_eq!(rx.claim_idle(0).len(), 1);
    }

    const GATE_LET_THROUGH: &str =
        "a closed gate must hold a prompt in plan, and what waits behind it, until it opens";
    const GATE_HELD_TOO_MUCH: &str =
        "a closed gate must hold only prompts in plan that neither show already nor take over";
    const CLAIMABLE_DISAGREES: &str =
        "has_claimable must say whether a claim under the same gate would take something";

    #[derive(Debug, PartialEq)]
    enum Claimed {
        Compact,
        Build,
        Plan,
    }

    fn claimed_kind(item: &QueueItem) -> Claimed {
        match item.mode() {
            None => Claimed::Compact,
            Some(mode) if mode.is_planning() => Claimed::Plan,
            Some(_) => Claimed::Build,
        }
    }

    fn planning() -> AgentMode {
        AgentMode::Plan(PLAN_PATH.into())
    }

    fn plan_msg() -> QueueItem {
        msg_with_mode(false, planning())
    }

    fn with_admission(mut item: QueueItem, admission: PromptAdmission) -> QueueItem {
        if let QueueItem::Message { admission: set, .. } = &mut item {
            *set = admission;
        }
        item
    }

    /// Claims under `gate_closed` until a claim takes nothing.
    fn claim_all(receiver: &QueueReceiver, gate_closed: bool) -> Vec<Vec<Claimed>> {
        let mut claims = Vec::new();
        loop {
            let claimed = receiver.claim_idle_gated(0, gate_closed);
            if claimed.is_empty() {
                return claims;
            }
            receiver.clear_active_run();
            claims.push(claimed.iter().map(|(_, item)| claimed_kind(item)).collect());
        }
    }

    #[test_case(vec![plan_msg(), msg(false)], &[] ; "a_build_prompt_behind_waits")]
    #[test_case(vec![plan_msg(), QueueItem::compact(0)], &[] ; "a_compaction_behind_waits")]
    #[test_case(vec![QueueItem::compact(0), plan_msg()], &[Claimed::Compact] ; "a_compaction_ahead_is_claimed")]
    #[test_case(vec![msg(false), plan_msg()], &[Claimed::Build] ; "a_build_prompt_ahead_is_claimed")]
    fn a_closed_gate_holds_a_plan_front_and_what_follows(
        items: Vec<QueueItem>,
        through: &[Claimed],
    ) {
        let (sender, receiver) = queue();
        let waiting = items.len() - through.len();
        for item in items {
            sender.push(item);
        }

        let closed: Vec<_> = claim_all(&receiver, true).into_iter().flatten().collect();

        assert_eq!(closed, through, "{GATE_LET_THROUGH}");
        assert!(!sender.is_processing(), "{GATE_LET_THROUGH}");
        let opened = claim_all(&receiver, false);
        assert_eq!(
            (opened.first().and_then(|claim| claim.first()), opened.len()),
            (Some(&Claimed::Plan), waiting),
            "{GATE_LET_THROUGH}"
        );
    }

    #[test_case(vec![plan_msg()], true, false => false ; "a_plan_front_under_a_closed_gate")]
    #[test_case(vec![plan_msg()], false, false => true ; "a_plan_front_under_an_open_gate")]
    #[test_case(vec![msg(false)], true, false => true ; "a_build_front_under_a_closed_gate")]
    #[test_case(vec![msg(false)], false, true => false ; "a_front_whose_turn_is_held")]
    #[test_case(vec![steer(planning())], true, false => false ; "a_plan_steer_under_a_closed_gate")]
    #[test_case(vec![steer(planning())], false, true => true ; "a_plan_steer_under_an_open_gate")]
    #[test_case(vec![plan_msg(), steer(AgentMode::Build)], true, true => true ; "a_build_steer_behind_a_plan_front")]
    #[test_case(vec![plan_msg(), with_admission(plan_msg(), PromptAdmission::Interrupt)], true, false => true ; "an_interrupt_behind_a_plan_front")]
    #[test_case(vec![msg_with_mode(true, planning())], true, false => true ; "a_shown_plan_prompt")]
    #[test_case(vec![], false, false => false ; "an_empty_queue")]
    fn has_claimable_answers_what_a_claim_would_take(
        items: Vec<QueueItem>,
        gate_closed: bool,
        turn_held: bool,
    ) -> bool {
        let (sender, receiver) = queue();
        for item in items {
            sender.push(item);
        }

        let claimable = receiver.has_claimable(gate_closed, turn_held);

        if !turn_held {
            assert_eq!(
                claimable,
                !receiver.claim_idle_gated(0, gate_closed).is_empty(),
                "{CLAIMABLE_DISAGREES}"
            );
        }
        claimable
    }

    #[test_case(msg_with_mode(true, planning()) ; "a_shown_plan_prompt")]
    #[test_case(with_admission(plan_msg(), PromptAdmission::Interrupt) ; "a_plan_takeover")]
    fn a_closed_gate_leaves_interrupts_and_displayed_items_alone(item: QueueItem) {
        let (sender, receiver) = queue();
        sender.push(item);

        let claimed = receiver.claim_idle_gated(0, true);

        assert_eq!(claimed.len(), 1, "{GATE_HELD_TOO_MUCH}");
    }

    #[test]
    fn a_build_batch_stops_at_a_gated_plan_prompt() {
        let (sender, receiver) = queue();
        sender.push(msg(false));
        sender.push(msg(false));
        sender.push(plan_msg());
        sender.set_delivery(QueueDelivery::TogetherNextTurn);

        let closed = claim_all(&receiver, true);

        assert_eq!(
            closed,
            [vec![Claimed::Build, Claimed::Build]],
            "{GATE_LET_THROUGH}"
        );
        assert_eq!(sender.len(), 1, "{GATE_LET_THROUGH}");
    }

    #[test_case(vec![steer(planning())] ; "alone")]
    #[test_case(vec![steer(planning()), msg(false)] ; "ahead_of_a_build_prompt")]
    fn a_gated_steer_waits_as_a_queued_prompt_does(items: Vec<QueueItem>) {
        let (sender, receiver) = queue();
        let waiting = items.len();
        for item in items {
            sender.push(item);
        }

        let closed = claim_all(&receiver, true);

        assert!(closed.is_empty(), "{GATE_LET_THROUGH}");
        assert!(!sender.is_processing(), "{GATE_LET_THROUGH}");
        let opened = claim_all(&receiver, false);
        assert_eq!(
            (
                opened.first().and_then(|claim| claim.first()),
                opened.iter().map(Vec::len).sum::<usize>()
            ),
            (Some(&Claimed::Plan), waiting),
            "{GATE_LET_THROUGH}"
        );
    }
}
