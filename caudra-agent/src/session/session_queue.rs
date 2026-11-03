//! The queue of a session whose runtime numbers its own runs, as its hosts
//! submit to it. Items wait under a generation instead of a run id: a cancel
//! moves past the generation its run started in, so everything queued behind
//! that run is dropped at the next claim, as the TUI drops what waited behind
//! a cancelled run.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_storage::id::CaudraId;
use caudra_storage::sessions::{SessionMeta, StoredPromptAdmission};

use crate::session::control::{
    ControlError, Controller, PendingPrompt, QueueControl, QueueEntrySnapshot, QueueItem,
    QueueLane, QueueListing, QueueRemoval, QueueWithdrawal,
};
use crate::session::queue::QueueSender;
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
        Ok(())
    }

    /// Where `id` stands among what will run, counting from one.
    pub fn position(&self, id: QueueItemId) -> usize {
        self.sender
            .entries(|candidate, _, _| candidate)
            .iter()
            .position(|candidate| *candidate == id)
            .map_or(0, |index| index + 1)
    }

    pub fn remove(&self, id: QueueItemId) -> Option<QueueRemoval> {
        if let Some(item) = self.sender.remove_id(id) {
            return Some(QueueRemoval {
                id,
                message_id: item.message_id(),
            });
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
            .filter(|id| self.sender.remove_id(*id).is_some())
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
        self.sender.wake_dispatch();
        QueueWithdrawal {
            revision: self.sender.revision().get(),
            removed,
        }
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
