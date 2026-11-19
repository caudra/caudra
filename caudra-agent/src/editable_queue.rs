use std::collections::VecDeque;
use std::fmt;
use std::mem;
use std::num::ParseIntError;
use std::ops::Range;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering, fence};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use event_listener::Event;
use serde::{Deserialize, Serialize};

use crate::{
    AgentInput, CancelTrigger, ExtractedCommand, GuidanceOrigin, InputDraft, InterruptSource,
};

static NEXT_QUEUE_ITEM_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_QUEUE_REVISION: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct QueueItemId(u64);

impl QueueItemId {
    pub fn new() -> Self {
        Self(NEXT_QUEUE_ITEM_ID.fetch_add(1, Ordering::Relaxed))
    }

    /// Whether the item was queued at `position` or later.
    pub fn queued_since(self, position: QueuePosition) -> bool {
        self.0 >= position.0
    }
}

/// How far queueing had come at some moment: every item queued after it was seen has an id at
/// or past it, and every item queued before has one below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueuePosition(u64);

impl QueuePosition {
    pub fn now() -> Self {
        Self(NEXT_QUEUE_ITEM_ID.load(Ordering::Relaxed))
    }
}

impl Default for QueueItemId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for QueueItemId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

/// Reads the id [`fmt::Display`] writes.
impl FromStr for QueueItemId {
    type Err = ParseIntError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.parse().map(Self)
    }
}

struct Item<T> {
    id: QueueItemId,
    value: T,
    editing: bool,
    /// Whether this queue began the edit, as opposed to a listing it mirrors saying so.
    edited_here: bool,
}

struct State<T> {
    items: VecDeque<Item<T>>,
    delivery: QueueDelivery,
    revision: QueueRevision,
}

#[derive(Clone, Debug)]
pub struct QueueRevision(Arc<Revision>);

#[derive(Debug)]
struct Revision {
    value: AtomicU64,
    /// Set by the first waiter, so a queue nobody watches advances without allocating a wake.
    moved: OnceLock<Event>,
}

impl Default for QueueRevision {
    fn default() -> Self {
        Self(Arc::new(Revision {
            value: AtomicU64::new(NEXT_QUEUE_REVISION.fetch_add(1, Ordering::Relaxed)),
            moved: OnceLock::new(),
        }))
    }
}

impl QueueRevision {
    pub fn get(&self) -> u64 {
        self.0.value.load(Ordering::Acquire)
    }

    pub fn advance(&self) {
        self.0.value.fetch_max(
            NEXT_QUEUE_REVISION.fetch_add(1, Ordering::Relaxed),
            Ordering::AcqRel,
        );
        fence(Ordering::SeqCst);
        if let Some(moved) = self.0.moved.get() {
            moved.notify(usize::MAX);
        }
    }

    /// Returns once the revision is no longer `seen`.
    pub async fn moved_from(&self, seen: u64) {
        let moved = self.0.moved.get_or_init(Event::new);
        loop {
            let listener = moved.listen();
            fence(Ordering::SeqCst);
            if self.get() != seen {
                return;
            }
            listener.await;
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum QueueDelivery {
    #[default]
    Separate,
    TogetherNextTurn,
}

/// Why a change to one waiting entry was refused, as a controller is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(rename_all = "camelCase")]
pub enum QueueChangeRefusal {
    #[error("the entry waits in another lane")]
    OtherLane,
    #[error("the move would cross a waiting /compact")]
    CrossesCompact,
    #[error("the entry is being edited")]
    BeingEdited,
    #[error("the entry no longer waits in the queue")]
    Gone,
    #[error("the prompt needs a choice between Plan and Build")]
    PlanChoice,
    #[error("the entry is not held")]
    NotHeld,
    #[error("the session takes no more prompts")]
    Closed,
    #[error("the session is already stopping a run")]
    Busy,
    #[error("the agent sent the entry, which only it changes")]
    FromAgent,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptAdmission {
    #[default]
    Queue,
    Steer,
    Interrupt,
}

pub struct EditableQueue<T> {
    state: Arc<Mutex<State<T>>>,
    notify_tx: flume::Sender<()>,
}

impl<T> Clone for EditableQueue<T> {
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
            notify_tx: self.notify_tx.clone(),
        }
    }
}

impl<T> fmt::Debug for EditableQueue<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditableQueue")
            .field("len", &self.len())
            .finish()
    }
}

pub struct EditableQueueReceiver<T> {
    state: Arc<Mutex<State<T>>>,
    notify_rx: flume::Receiver<()>,
}

pub fn editable_queue<T>() -> (EditableQueue<T>, EditableQueueReceiver<T>) {
    let (notify_tx, notify_rx) = flume::bounded(1);
    let state = Arc::new(Mutex::new(State {
        items: VecDeque::new(),
        delivery: QueueDelivery::Separate,
        revision: QueueRevision::default(),
    }));
    (
        EditableQueue {
            state: Arc::clone(&state),
            notify_tx,
        },
        EditableQueueReceiver { state, notify_rx },
    )
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn update_unlisted<T>(state: &Mutex<State<T>>, mut update: impl FnMut(&mut T)) {
    for item in &mut lock(state).items {
        update(&mut item.value);
    }
}

fn compatible_neighbor<T, K: Eq>(
    items: &VecDeque<Item<T>>,
    candidates: impl Iterator<Item = usize>,
    target_lane: &K,
    lane: &impl Fn(&T) -> Option<K>,
) -> Option<usize> {
    for candidate in candidates {
        let candidate_lane = lane(&items[candidate].value)?;
        if candidate_lane == *target_lane {
            return Some(candidate);
        }
    }
    None
}

impl<T> EditableQueue<T> {
    pub fn revision(&self) -> QueueRevision {
        lock(&self.state).revision.clone()
    }

    pub fn push(&self, value: T) -> QueueItemId {
        let id = QueueItemId::new();
        let mut state = lock(&self.state);
        state.items.push_back(Item {
            id,
            value,
            editing: false,
            edited_here: false,
        });
        state.revision.advance();
        drop(state);
        self.notify();
        id
    }

    /// Puts `value` back under `id`, the id it waited under, right after the last item of
    /// `ahead` that still waits, or first when none does.
    pub fn reinsert(&self, id: QueueItemId, value: T, ahead: &[QueueItemId]) {
        let mut state = lock(&self.state);
        let at = state
            .items
            .iter()
            .rposition(|item| ahead.contains(&item.id))
            .map_or(0, |last| last + 1);
        state.items.insert(
            at,
            Item {
                id,
                value,
                editing: false,
                edited_here: false,
            },
        );
        state.revision.advance();
        drop(state);
        self.notify();
    }

    pub fn len(&self) -> usize {
        lock(&self.state).items.len()
    }

    /// Holds `items` in place of what it held, each marked edited when its flag says so or an
    /// edit was begun here on an id it still holds. A flag an earlier listing set ends with the
    /// listing that clears it.
    pub fn mirror(
        &self,
        items: impl IntoIterator<Item = (QueueItemId, T, bool)>,
        delivery: QueueDelivery,
    ) {
        let mut state = lock(&self.state);
        let edited_here: Vec<QueueItemId> = state
            .items
            .iter()
            .filter(|item| item.edited_here)
            .map(|item| item.id)
            .collect();
        state.items = items
            .into_iter()
            .map(|(id, value, edited)| {
                let here = edited_here.contains(&id);
                Item {
                    editing: edited || here,
                    edited_here: here,
                    id,
                    value,
                }
            })
            .collect();
        state.delivery = delivery;
        state.revision.advance();
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        let mut state = lock(&self.state);
        if !state.items.is_empty() || state.delivery != QueueDelivery::Separate {
            state.revision.advance();
        }
        state.items.clear();
        state.delivery = QueueDelivery::Separate;
        drop(state);
        self.notify();
    }

    pub fn remove(&self, id: QueueItemId) -> Option<T> {
        self.remove_with_delivery_guard(id, |_| true)
    }

    pub fn remove_with_delivery_guard(
        &self,
        id: QueueItemId,
        keeps_delivery: impl Fn(&T) -> bool,
    ) -> Option<T> {
        let mut state = lock(&self.state);
        let index = state.items.iter().position(|item| item.id == id)?;
        let value = state.items.remove(index).map(|item| item.value);
        state.revision.advance();
        if !state.items.iter().any(|item| keeps_delivery(&item.value)) {
            state.delivery = QueueDelivery::Separate;
        }
        value
    }

    pub fn update_with_delivery_guard(
        &self,
        id: QueueItemId,
        update: impl FnOnce(&mut T),
        keeps_delivery: impl Fn(&T) -> bool,
    ) -> bool {
        let mut state = lock(&self.state);
        let Some(item) = state
            .items
            .iter_mut()
            .find(|item| item.id == id && !item.editing)
        else {
            return false;
        };
        update(&mut item.value);
        state.revision.advance();
        if !state.items.iter().any(|item| keeps_delivery(&item.value)) {
            state.delivery = QueueDelivery::Separate;
        }
        drop(state);
        self.notify();
        true
    }

    /// Changes every item, those being edited too, in a way no listing
    /// shows, so the revision stays.
    pub fn update_unlisted(&self, update: impl FnMut(&mut T)) {
        update_unlisted(&self.state, update);
    }

    pub fn update(&self, id: QueueItemId, update: impl FnOnce(&mut T)) -> bool {
        self.update_with_delivery_guard(id, update, |_| true)
    }

    /// Moves the item to `index`, or to the back past the end. `false` when
    /// it is gone or being edited.
    pub fn move_to(&self, id: QueueItemId, index: usize) -> bool {
        let mut state = lock(&self.state);
        let Some(from) = state
            .items
            .iter()
            .position(|item| item.id == id && !item.editing)
        else {
            return false;
        };
        let Some(item) = state.items.remove(from) else {
            return false;
        };
        let to = index.min(state.items.len());
        state.items.insert(to, item);
        state.revision.advance();
        drop(state);
        self.notify();
        true
    }

    pub fn begin_edit<R>(
        &self,
        id: QueueItemId,
        snapshot: impl FnOnce(&T) -> Option<R>,
    ) -> Option<R> {
        let mut state = lock(&self.state);
        let item = state.items.iter_mut().find(|item| item.id == id)?;
        if item.editing {
            return None;
        }
        let snapshot = snapshot(&item.value)?;
        item.editing = true;
        item.edited_here = true;
        state.revision.advance();
        Some(snapshot)
    }

    pub fn finish_edit(&self, id: QueueItemId, update: impl FnOnce(&mut T)) -> bool {
        let mut state = lock(&self.state);
        let Some(item) = state
            .items
            .iter_mut()
            .find(|item| item.id == id && item.editing)
        else {
            return false;
        };
        update(&mut item.value);
        item.editing = false;
        item.edited_here = false;
        state.revision.advance();
        drop(state);
        self.notify();
        true
    }

    pub fn cancel_edit(&self, id: QueueItemId) -> bool {
        self.finish_edit(id, |_| {})
    }

    pub fn move_up_by<K: Eq>(&self, id: QueueItemId, lane: impl Fn(&T) -> Option<K>) -> bool {
        self.move_by(id, true, lane)
    }

    pub fn move_down_by<K: Eq>(&self, id: QueueItemId, lane: impl Fn(&T) -> Option<K>) -> bool {
        self.move_by(id, false, lane)
    }

    /// Puts `id` right before `before`, an item of its own lane, or with `None` after the last
    /// item of its lane. An item `lane` gives none is a barrier no move crosses. Says whether
    /// it moved, which it does only past an item of its own lane.
    pub fn place_by<K: Eq>(
        &self,
        id: QueueItemId,
        before: Option<QueueItemId>,
        lane: impl Fn(&T) -> Option<K>,
    ) -> Result<bool, QueueChangeRefusal> {
        let mut state = lock(&self.state);
        let items = &state.items;
        let position = |id: QueueItemId| items.iter().position(|item| item.id == id);
        let from = position(id).ok_or(QueueChangeRefusal::Gone)?;
        if items[from].editing {
            return Err(QueueChangeRefusal::BeingEdited);
        }
        let own = lane(&items[from].value).ok_or(QueueChangeRefusal::OtherLane)?;
        let to = match before {
            Some(anchor) => {
                let at = position(anchor).ok_or(QueueChangeRefusal::Gone)?;
                if lane(&items[at].value).as_ref() != Some(&own) {
                    return Err(QueueChangeRefusal::OtherLane);
                }
                at
            }
            None => {
                let last = (from + 1..items.len())
                    .map_while(|index| lane(&items[index].value).map(|lane| (index, lane)))
                    .filter(|(_, lane)| *lane == own)
                    .last();
                match last {
                    Some((last, _)) => last + 1,
                    None => return Ok(false),
                }
            }
        };
        let mut passes_its_lane = false;
        for index in if to < from { to..from } else { from + 1..to } {
            let crossed = lane(&items[index].value).ok_or(QueueChangeRefusal::CrossesCompact)?;
            passes_its_lane |= crossed == own;
        }
        if !passes_its_lane {
            return Ok(false);
        }
        let Some(item) = state.items.remove(from) else {
            return Err(QueueChangeRefusal::Gone);
        };
        state
            .items
            .insert(if to > from { to - 1 } else { to }, item);
        state.revision.advance();
        drop(state);
        self.notify();
        Ok(true)
    }

    pub fn entries<R>(&self, mut map: impl FnMut(QueueItemId, &T, bool) -> R) -> Vec<R> {
        lock(&self.state)
            .items
            .iter()
            .map(|item| map(item.id, &item.value, item.editing))
            .collect()
    }

    pub fn has_matching(&self, matches: impl Fn(&T) -> bool) -> bool {
        lock(&self.state)
            .items
            .iter()
            .any(|item| matches(&item.value))
    }

    pub fn retain_mut_and_push(
        &self,
        value: T,
        mut retain: impl FnMut(QueueItemId, &mut T) -> bool,
    ) -> QueueItemId {
        let id = QueueItemId::new();
        let mut state = lock(&self.state);
        state
            .items
            .retain_mut(|item| retain(item.id, &mut item.value));
        state.items.push_back(Item {
            id,
            value,
            editing: false,
            edited_here: false,
        });
        state.revision.advance();
        drop(state);
        self.notify();
        id
    }

    pub fn wake(&self) {
        self.notify();
    }

    /// Whether the receiver is gone, so nothing will ever claim an item.
    pub fn is_closed(&self) -> bool {
        self.notify_tx.is_disconnected()
    }

    pub fn drain(&self) -> Vec<(QueueItemId, T)> {
        let mut state = lock(&self.state);
        if !state.items.is_empty() || state.delivery != QueueDelivery::Separate {
            state.revision.advance();
        }
        state.delivery = QueueDelivery::Separate;
        state
            .items
            .drain(..)
            .map(|item| (item.id, item.value))
            .collect()
    }

    pub fn delivery(&self) -> QueueDelivery {
        lock(&self.state).delivery
    }

    pub fn set_delivery(&self, delivery: QueueDelivery) {
        let mut state = lock(&self.state);
        if state.delivery != delivery {
            state.delivery = delivery;
            state.revision.advance();
        }
    }

    pub fn toggle_delivery(&self) -> QueueDelivery {
        let mut state = lock(&self.state);
        state.delivery = match state.delivery {
            QueueDelivery::Separate => QueueDelivery::TogetherNextTurn,
            QueueDelivery::TogetherNextTurn => QueueDelivery::Separate,
        };
        state.revision.advance();
        state.delivery
    }

    fn notify(&self) {
        let _ = self.notify_tx.try_send(());
    }

    fn move_by<K: Eq>(&self, id: QueueItemId, up: bool, lane: impl Fn(&T) -> Option<K>) -> bool {
        let mut state = lock(&self.state);
        let Some(index) = state.items.iter().position(|item| item.id == id) else {
            return false;
        };
        if state.items[index].editing {
            return false;
        }
        let Some(target_lane) = lane(&state.items[index].value) else {
            return false;
        };
        let neighbor = if up {
            compatible_neighbor(&state.items, (0..index).rev(), &target_lane, &lane)
        } else {
            compatible_neighbor(
                &state.items,
                index + 1..state.items.len(),
                &target_lane,
                &lane,
            )
        };
        let Some(neighbor) = neighbor else {
            return false;
        };
        if state.items[neighbor].editing {
            return false;
        }
        state.items.swap(index, neighbor);
        state.revision.advance();
        true
    }
}

impl<T> EditableQueueReceiver<T> {
    pub fn pop(&self) -> Option<(QueueItemId, T)> {
        self.claim(|_| false).pop()
    }

    /// [`EditableQueue::update_unlisted`] from the claiming side.
    pub fn update_unlisted(&self, update: impl FnMut(&mut T)) {
        update_unlisted(&self.state, update);
    }

    pub fn claim(&self, eligible: impl Fn(&T) -> bool) -> Vec<(QueueItemId, T)> {
        self.claim_compatible(eligible, |_, _| true)
    }

    pub fn claim_compatible(
        &self,
        eligible: impl Fn(&T) -> bool,
        compatible: impl Fn(&T, &T) -> bool,
    ) -> Vec<(QueueItemId, T)> {
        let mut state = lock(&self.state);
        let Some(front) = state.items.front() else {
            return Vec::new();
        };
        if front.editing {
            return Vec::new();
        }
        if state.delivery == QueueDelivery::Separate || !eligible(&front.value) {
            state.revision.advance();
            return state
                .items
                .pop_front()
                .map(|item| vec![(item.id, item.value)])
                .unwrap_or_default();
        }

        let count = 1 + state
            .items
            .iter()
            .skip(1)
            .take_while(|item| eligible(&item.value) && compatible(&front.value, &item.value))
            .count();
        if state.items.iter().take(count).any(|item| item.editing) {
            return Vec::new();
        }
        if !state
            .items
            .get(count)
            .is_some_and(|item| eligible(&item.value))
        {
            state.delivery = QueueDelivery::Separate;
        }
        state.revision.advance();
        state
            .items
            .drain(..count)
            .map(|item| (item.id, item.value))
            .collect()
    }

    pub fn claim_one_matching(&self, matches: impl Fn(&T) -> bool) -> Vec<(QueueItemId, T)> {
        let mut state = lock(&self.state);
        let Some(index) = state.items.iter().position(|item| matches(&item.value)) else {
            return Vec::new();
        };
        if state.items[index].editing {
            return Vec::new();
        }
        state.revision.advance();
        let claimed = state
            .items
            .remove(index)
            .map(|item| vec![(item.id, item.value)])
            .unwrap_or_default();
        if state.items.is_empty() {
            state.delivery = QueueDelivery::Separate;
        }
        claimed
    }

    pub fn claim_front_matching(&self, matches: impl Fn(&T) -> bool) -> Vec<(QueueItemId, T)> {
        let mut state = lock(&self.state);
        if !state
            .items
            .front()
            .is_some_and(|item| !item.editing && matches(&item.value))
        {
            return Vec::new();
        }
        state.revision.advance();
        state
            .items
            .pop_front()
            .map(|item| vec![(item.id, item.value)])
            .unwrap_or_default()
    }

    pub fn claim_all_matching(&self, matches: impl Fn(&T) -> bool) -> Vec<(QueueItemId, T)> {
        self.claim_matching_with_anchor(|_| true, |_, item| matches(item))
    }

    pub fn claim_matching_with_anchor(
        &self,
        anchor: impl Fn(&T) -> bool,
        matches: impl Fn(&T, &T) -> bool,
    ) -> Vec<(QueueItemId, T)> {
        let mut state = lock(&self.state);
        let Some(anchor) = state.items.iter().find(|item| anchor(&item.value)) else {
            return Vec::new();
        };
        let indices = state
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| matches(&anchor.value, &item.value).then_some(index))
            .collect::<Vec<_>>();
        if indices.is_empty() || indices.iter().any(|index| state.items[*index].editing) {
            return Vec::new();
        }
        state.revision.advance();
        let mut claimed = indices
            .into_iter()
            .rev()
            .filter_map(|index| state.items.remove(index))
            .map(|item| (item.id, item.value))
            .collect::<Vec<_>>();
        claimed.reverse();
        if state.items.is_empty() {
            state.delivery = QueueDelivery::Separate;
        }
        claimed
    }

    pub fn publish_if_empty(&self, publish: impl FnOnce()) -> bool {
        let state = lock(&self.state);
        if state.items.is_empty() {
            publish();
            true
        } else {
            false
        }
    }

    pub fn has_matching(&self, matches: impl Fn(&T) -> bool) -> bool {
        lock(&self.state)
            .items
            .iter()
            .any(|item| matches(&item.value))
    }

    pub fn front_matches(&self, matches: impl Fn(&T) -> bool) -> bool {
        lock(&self.state)
            .items
            .front()
            .is_some_and(|item| matches(&item.value))
    }

    pub async fn recv_notify(&self) -> Result<(), flume::RecvError> {
        self.notify_rx.recv_async().await
    }
}

struct Steer {
    admission: PromptAdmission,
    origin: GuidanceOrigin,
    input: AgentInput,
}

/// The trigger that stops the turn a task is running right now, so a
/// replacement can end that turn without ending the task.
type TurnTrigger = Arc<Mutex<Option<CancelTrigger>>>;

fn is_replacement(steer: &Steer) -> bool {
    steer.admission == PromptAdmission::Interrupt
}

fn is_guidance(steer: &Steer) -> bool {
    steer.admission == PromptAdmission::Steer
}

fn lane(steer: &Steer) -> Option<PromptAdmission> {
    Some(steer.admission)
}

/// Removes the waiting replacement other than `keep`, returning its id. The agent's is never
/// dropped: it waits on as guidance under its id.
fn drop_replacement(items: &mut VecDeque<Item<Steer>>, keep: QueueItemId) -> Option<QueueItemId> {
    let index = items
        .iter()
        .position(|item| item.id != keep && is_replacement(&item.value))?;
    if items[index].value.origin == GuidanceOrigin::Agent {
        items[index].value.admission = PromptAdmission::Steer;
        return None;
    }
    items.remove(index).map(|item| item.id)
}

#[derive(Clone)]
pub struct SteeringQueue {
    queue: EditableQueue<Steer>,
    turn: TurnTrigger,
}

impl fmt::Debug for SteeringQueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.queue.fmt(f)
    }
}

pub struct SteeringQueueReceiver {
    queue: EditableQueueReceiver<Steer>,
    turn: TurnTrigger,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteeringQueueEntry {
    pub id: QueueItemId,
    pub text: String,
    pub paste_ranges: Vec<Range<usize>>,
    pub editing: bool,
    pub admission: PromptAdmission,
    pub from_agent: bool,
}

/// A replacement now waiting, and the earlier one it dropped, if any was
/// still unclaimed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Replacement {
    pub id: QueueItemId,
    pub superseded: Option<QueueItemId>,
}

pub fn steering_queue() -> (SteeringQueue, SteeringQueueReceiver) {
    let (queue, receiver) = editable_queue();
    let turn = TurnTrigger::default();
    (
        SteeringQueue {
            queue,
            turn: Arc::clone(&turn),
        },
        SteeringQueueReceiver {
            queue: receiver,
            turn,
        },
    )
}

impl SteeringQueue {
    pub fn push(&self, input: AgentInput) -> QueueItemId {
        self.send(GuidanceOrigin::User, input, false).id
    }

    /// Queues `input` as the task's next turn and stops the turn it is
    /// running. A user's replacement still waiting is dropped in its favour, and the agent's
    /// waits on as guidance.
    pub fn replace(&self, input: AgentInput) -> Replacement {
        self.send(GuidanceOrigin::User, input, true)
    }

    /// Queues `input` from `origin` for the task's next step, or with `interrupt` as its
    /// replacement, as [`Self::replace`] does.
    pub(crate) fn send(
        &self,
        origin: GuidanceOrigin,
        input: AgentInput,
        interrupt: bool,
    ) -> Replacement {
        let admission = match interrupt {
            true => PromptAdmission::Interrupt,
            false => PromptAdmission::Steer,
        };
        let value = Steer {
            admission,
            origin,
            input,
        };
        if !interrupt {
            return Replacement {
                id: self.queue.push(value),
                superseded: None,
            };
        }
        let id = QueueItemId::new();
        let mut state = lock(&self.queue.state);
        let superseded = drop_replacement(&mut state.items, id);
        state.items.push_back(Item {
            id,
            value,
            editing: false,
            edited_here: false,
        });
        state.revision.advance();
        drop(state);
        self.queue.wake();
        self.stop_turn();
        Replacement { id, superseded }
    }

    pub(crate) fn revision(&self) -> QueueRevision {
        self.queue.revision()
    }

    /// Whether `other` is this very queue rather than another task's or invocation's.
    pub(crate) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.queue.state, &other.queue.state)
    }

    /// Whether the task that read this queue is gone.
    pub(crate) fn is_closed(&self) -> bool {
        self.queue.is_closed()
    }

    /// Who sent `id`, while it still waits.
    pub(crate) fn origin(&self, id: QueueItemId) -> Option<GuidanceOrigin> {
        lock(&self.queue.state)
            .items
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.value.origin)
    }

    /// Takes everything still waiting that `takes` names by its id and who sent it, edits
    /// included, in queue order.
    pub(crate) fn withdraw(
        &self,
        takes: impl Fn(QueueItemId, GuidanceOrigin) -> bool,
    ) -> Vec<(QueueItemId, AgentInput)> {
        let mut state = lock(&self.queue.state);
        let (withdrawn, kept) = mem::take(&mut state.items)
            .into_iter()
            .partition::<VecDeque<_>, _>(|item| takes(item.id, item.value.origin));
        state.items = kept;
        if withdrawn.is_empty() {
            return Vec::new();
        }
        if state.items.is_empty() {
            state.delivery = QueueDelivery::Separate;
        }
        state.revision.advance();
        withdrawn
            .into_iter()
            .map(|item| (item.id, item.value.input))
            .collect()
    }

    /// Moves everything still waiting here ahead of what waits on `next`, in order and under
    /// the ids and lanes it waited under. `next` keeps at most one replacement: when it holds
    /// one already, the carried one, the older, waits on as guidance. A carried replacement
    /// stops the turn `next` runs, as one sent there does. Delivering together here delivers
    /// together on `next`. An edit in progress moves with its item, so it finishes on `next`
    /// and finishing it here answers `false`.
    pub(crate) fn carry_into(&self, next: &Self) {
        let (carried, delivery) = {
            let mut state = lock(&self.queue.state);
            if state.items.is_empty() {
                return;
            }
            state.revision.advance();
            (mem::take(&mut state.items), mem::take(&mut state.delivery))
        };
        let mut state = lock(&next.queue.state);
        let replaced = state.items.iter().any(|item| is_replacement(&item.value));
        let mut carries_replacement = false;
        for mut item in carried.into_iter().rev() {
            if is_replacement(&item.value) {
                if replaced {
                    item.value.admission = PromptAdmission::Steer;
                } else {
                    carries_replacement = true;
                }
            }
            state.items.push_front(item);
        }
        if delivery == QueueDelivery::TogetherNextTurn {
            state.delivery = delivery;
        }
        state.revision.advance();
        drop(state);
        next.queue.wake();
        if carries_replacement {
            next.stop_turn();
        }
    }

    /// Turns waiting guidance into the replacement, keeping its id. `None`
    /// when the item was already claimed, is being edited, or is not guidance.
    pub fn promote(&self, id: QueueItemId) -> Option<Option<QueueItemId>> {
        let mut state = lock(&self.queue.state);
        let index = state
            .items
            .iter()
            .position(|item| item.id == id && !item.editing && is_guidance(&item.value))?;
        state.items[index].value.admission = PromptAdmission::Interrupt;
        let superseded = drop_replacement(&mut state.items, id);
        state.revision.advance();
        drop(state);
        self.queue.wake();
        self.stop_turn();
        Some(superseded)
    }

    fn stop_turn(&self) {
        drop(lock(&self.turn).take());
    }

    pub fn entries(&self) -> Vec<SteeringQueueEntry> {
        self.queue.entries(|id, steer, editing| SteeringQueueEntry {
            id,
            text: steer.input.message.clone(),
            paste_ranges: steer.input.paste_ranges.clone(),
            editing,
            admission: steer.admission,
            from_agent: steer.origin == GuidanceOrigin::Agent,
        })
    }

    pub fn remove(&self, id: QueueItemId) -> Option<AgentInput> {
        self.queue.remove(id).map(|steer| steer.input)
    }

    pub fn begin_edit(&self, id: QueueItemId) -> Option<InputDraft> {
        self.queue.begin_edit(id, |steer| {
            Some(InputDraft {
                text: steer.input.message.clone(),
                paste_ranges: steer.input.paste_ranges.clone(),
            })
        })
    }

    pub fn finish_edit(&self, id: QueueItemId, draft: InputDraft) -> bool {
        self.queue.finish_edit(id, |steer| {
            steer.input.message = draft.text;
            steer.input.paste_ranges = draft.paste_ranges;
        })
    }

    pub fn cancel_edit(&self, id: QueueItemId) -> bool {
        self.queue.cancel_edit(id)
    }

    pub fn move_up(&self, id: QueueItemId) -> bool {
        self.queue.move_up_by(id, lane)
    }

    pub fn move_down(&self, id: QueueItemId) -> bool {
        self.queue.move_down_by(id, lane)
    }

    pub fn drain(&self) -> Vec<(QueueItemId, AgentInput)> {
        self.queue
            .drain()
            .into_iter()
            .map(|(id, steer)| (id, steer.input))
            .collect()
    }

    pub fn delivery(&self) -> QueueDelivery {
        self.queue.delivery()
    }

    pub fn set_delivery(&self, delivery: QueueDelivery) {
        self.queue.set_delivery(delivery);
    }

    pub fn toggle_delivery(&self) -> QueueDelivery {
        self.queue.toggle_delivery()
    }
}

impl SteeringQueueReceiver {
    /// Holds the trigger of the turn about to run, or fires it at once when a
    /// replacement is already waiting. Taking the turn lock first means a
    /// replacement pushed concurrently either sees this trigger or is seen here.
    pub fn arm(&self, trigger: CancelTrigger) {
        let mut turn = lock(&self.turn);
        if self.queue.has_matching(is_replacement) {
            drop(trigger);
        } else {
            *turn = Some(trigger);
        }
    }

    /// Retires the finished turn's trigger, firing it as a retired run's is.
    pub fn disarm(&self) {
        drop(lock(&self.turn).take());
    }

    pub fn take_replacement(&self) -> Option<(QueueItemId, AgentInput)> {
        self.queue
            .claim_one_matching(is_replacement)
            .pop()
            .map(|(id, steer)| (id, steer.input))
    }

    /// Guidance in queue order, skipping the replacement, which only ever
    /// starts a turn of its own.
    fn claim_guidance(&self) -> Vec<(QueueItemId, AgentInput)> {
        let mut state = lock(&self.queue.state);
        let mut indices = state
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| is_guidance(&item.value))
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let together = state.delivery == QueueDelivery::TogetherNextTurn;
        if !together {
            indices.truncate(1);
        }
        if indices.is_empty() || indices.iter().any(|index| state.items[*index].editing) {
            return Vec::new();
        }
        if together {
            state.delivery = QueueDelivery::Separate;
        }
        state.revision.advance();
        let mut claimed = indices
            .into_iter()
            .rev()
            .filter_map(|index| state.items.remove(index))
            .map(|item| (item.id, item.value.input))
            .collect::<Vec<_>>();
        claimed.reverse();
        claimed
    }
}

impl InterruptSource for SteeringQueueReceiver {
    fn poll(&self) -> Option<ExtractedCommand> {
        let mut inputs = self
            .claim_guidance()
            .into_iter()
            .map(|(id, input)| crate::QueuedInterrupt {
                id,
                input,
                run_id: 0,
            })
            .collect::<Vec<_>>();
        match inputs.len() {
            0 => None,
            1 => inputs.pop().map(|queued| {
                ExtractedCommand::Interrupt(Box::new(queued.input), queued.run_id, queued.id)
            }),
            _ => Some(ExtractedCommand::InterruptBatch(inputs)),
        }
    }
}

#[cfg(test)]
pub(crate) fn input(message: &str) -> AgentInput {
    AgentInput {
        paste_ranges: Vec::new(),
        message: message.into(),
        mode: crate::AgentMode::Build,
        plan: None,
        images: Vec::new(),
        documents: Vec::new(),
        mentions: Vec::new(),
        commits: Vec::new(),
        preamble: Vec::new(),
        thinking: crate::ThinkingConfig::default(),
        fast: false,
        prompt: None,
        resume: false,
        message_id: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_case::test_case;

    const QUEUED: char = 'q';
    const STEER: char = 's';
    const COMPACT: char = 'x';
    const PLACE_ORDER: [(char, &str); 5] = [
        (QUEUED, "a"),
        (STEER, "b"),
        (QUEUED, "c"),
        (COMPACT, "compact"),
        (QUEUED, "d"),
    ];
    const UNMOVED: [&str; 5] = ["a", "b", "c", "compact", "d"];

    /// A queue that replaces another, as a runtime swap's does, never starts at or below a
    /// revision the one before it reached, so a client that saw that revision sees the next.
    #[test]
    fn a_new_queue_starts_above_every_revision_before_it() {
        let earlier = QueueRevision::default();
        earlier.advance();

        assert!(QueueRevision::default().get() > earlier.get());
    }

    #[test_case(false; "editing_later_partition")]
    #[test_case(true; "editing_current_partition")]
    fn compatible_claim_keeps_partitions_and_edit_barriers(edit_current: bool) {
        let (queue, receiver) = editable_queue();
        let first = queue.push(false);
        let second = queue.push(false);
        let third = queue.push(true);
        let fourth = queue.push(true);
        queue.set_delivery(QueueDelivery::TogetherNextTurn);
        let editing = if edit_current { second } else { third };
        assert_eq!(queue.begin_edit(editing, |_| Some(())), Some(()));

        if edit_current {
            assert!(
                receiver
                    .claim_compatible(|_| true, |a, b| a == b)
                    .is_empty()
            );
            assert!(queue.cancel_edit(editing));
        }
        assert_eq!(
            receiver.claim_compatible(|_| true, |a, b| a == b),
            [(first, false), (second, false)]
        );
        assert_eq!(queue.delivery(), QueueDelivery::TogetherNextTurn);
        if !edit_current {
            assert!(
                receiver
                    .claim_compatible(|_| true, |a, b| a == b)
                    .is_empty()
            );
            assert!(queue.cancel_edit(editing));
        }
        assert_eq!(
            receiver.claim_compatible(|_| true, |a, b| a == b),
            [(third, true), (fourth, true)]
        );
        assert_eq!(queue.delivery(), QueueDelivery::Separate);
    }

    #[test]
    fn editing_front_blocks_consumption_until_released() {
        let (queue, receiver) = editable_queue();
        let first = queue.push("first");
        queue.push("second");

        assert_eq!(
            queue.begin_edit(first, |text| Some(text.to_string())),
            Some("first".to_string())
        );
        assert!(receiver.pop().is_none());
        assert!(queue.finish_edit(first, |text| *text = "edited"));
        assert_eq!(receiver.pop(), Some((first, "edited")));
    }

    #[test_case(0, &["third", "first", "second"]; "to_the_front")]
    #[test_case(1, &["first", "third", "second"]; "between")]
    #[test_case(9, &["first", "second", "third"]; "past_the_end")]
    fn move_to_puts_the_item_at_the_index(index: usize, order: &[&str]) {
        let (queue, _receiver) = editable_queue();
        queue.push("first");
        queue.push("second");
        let third = queue.push("third");

        assert!(queue.move_to(third, index));

        assert_eq!(queue.entries(|_, text, _| *text), order);
    }

    #[test_case("c", Some("a"), Ok(&["c", "a", "b", "compact", "d"]); "before_an_earlier_item")]
    #[test_case("a", Some("c"), Ok(&UNMOVED); "before_the_next_item_of_its_lane")]
    #[test_case("a", None, Ok(&["b", "c", "a", "compact", "d"]); "to_the_end_of_its_run")]
    #[test_case("c", None, Ok(&UNMOVED); "already_last_of_its_run")]
    #[test_case("a", Some("a"), Ok(&UNMOVED); "before_itself")]
    #[test_case("b", Some("a"), Err(QueueChangeRefusal::OtherLane); "into_another_lane")]
    #[test_case("a", Some("d"), Err(QueueChangeRefusal::CrossesCompact); "down_past_a_compact")]
    #[test_case("d", Some("a"), Err(QueueChangeRefusal::CrossesCompact); "up_past_a_compact")]
    #[test_case("compact", None, Err(QueueChangeRefusal::OtherLane); "a_compact")]
    #[test_case("a", Some("gone"), Err(QueueChangeRefusal::Gone); "before_a_gone_item")]
    fn place_keeps_an_item_in_its_lane_and_compact_run(
        name: &str,
        before: Option<&str>,
        expected: Result<&[&str], QueueChangeRefusal>,
    ) {
        let (queue, _receiver) = editable_queue();
        let ids: Vec<_> = PLACE_ORDER
            .into_iter()
            .map(|item| (item.1, queue.push(item)))
            .collect();
        let id_of = |name: &str| {
            ids.iter()
                .find(|(named, _)| *named == name)
                .map_or_else(QueueItemId::new, |(_, id)| *id)
        };
        let revision = queue.revision().get();

        let placed = queue.place_by(id_of(name), before.map(id_of), |&(lane, _)| {
            (lane != COMPACT).then_some(lane)
        });

        let order = queue.entries(|_, (_, name), _| *name);
        match expected {
            Ok(expected) => {
                assert!(placed.is_ok());
                assert_eq!(order, expected);
                assert_eq!(placed == Ok(true), expected != UNMOVED);
                assert_eq!(queue.revision().get() != revision, expected != UNMOVED);
            }
            Err(refusal) => {
                assert_eq!(placed, Err(refusal));
                assert_eq!(order, UNMOVED);
                assert_eq!(queue.revision().get(), revision);
            }
        }
    }

    #[test]
    fn an_item_being_edited_is_not_placed() {
        let (queue, _receiver) = editable_queue();
        let first = queue.push("first");
        let second = queue.push("second");
        queue.begin_edit(second, |_| Some(()));

        assert_eq!(
            queue.place_by(second, Some(first), |_| Some(())),
            Err(QueueChangeRefusal::BeingEdited)
        );
    }

    #[test]
    fn an_item_being_edited_does_not_move() {
        let (queue, _receiver) = editable_queue();
        queue.push("first");
        let second = queue.push("second");
        queue.begin_edit(second, |_| Some(()));

        assert!(!queue.move_to(second, 0));

        assert_eq!(queue.entries(|_, text, _| *text), ["first", "second"]);
    }

    #[test]
    fn stale_id_does_not_remove_next_item() {
        let (queue, receiver) = editable_queue();
        let first = queue.push("first");
        let second = queue.push("second");

        assert_eq!(receiver.pop(), Some((first, "first")));
        assert_eq!(queue.remove(first), None);
        assert_eq!(receiver.pop(), Some((second, "second")));
    }

    #[test]
    fn dropping_last_sender_disconnects_receiver() {
        let (queue, receiver) = editable_queue::<()>();
        drop(queue);

        assert!(matches!(
            receiver.notify_rx.try_recv(),
            Err(flume::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn together_claim_includes_messages_added_after_toggle_and_resets() {
        let (queue, receiver) = editable_queue();
        let first = queue.push("first");
        queue.set_delivery(QueueDelivery::TogetherNextTurn);
        let second = queue.push("second");

        assert_eq!(
            receiver.claim(|_| true),
            [(first, "first"), (second, "second")]
        );
        assert_eq!(queue.delivery(), QueueDelivery::Separate);
    }

    #[test]
    fn editing_any_batch_member_blocks_partial_claim() {
        let (queue, receiver) = editable_queue();
        queue.push("first");
        let second = queue.push("second");
        queue.set_delivery(QueueDelivery::TogetherNextTurn);
        queue.begin_edit(second, |text| Some(text.to_string()));

        assert!(receiver.claim(|_| true).is_empty());
        assert!(queue.cancel_edit(second));
        assert_eq!(receiver.claim(|_| true).len(), 2);
    }

    #[test]
    fn ineligible_front_item_is_a_barrier_without_resetting_delivery() {
        let (queue, receiver) = editable_queue();
        let barrier = queue.push(0);
        let first = queue.push(1);
        let second = queue.push(2);
        queue.set_delivery(QueueDelivery::TogetherNextTurn);

        assert_eq!(receiver.claim(|value| *value > 0), [(barrier, 0)]);
        assert_eq!(queue.delivery(), QueueDelivery::TogetherNextTurn);
        assert_eq!(
            receiver.claim(|value| *value > 0),
            [(first, 1), (second, 2)]
        );
    }

    #[test]
    fn deleting_last_item_resets_together_delivery() {
        let (queue, _receiver) = editable_queue();
        let id = queue.push("only");
        queue.set_delivery(QueueDelivery::TogetherNextTurn);

        assert_eq!(queue.remove(id), Some("only"));
        assert_eq!(queue.delivery(), QueueDelivery::Separate);
    }

    #[test]
    fn matching_claims_skip_other_items_without_reordering_them() {
        let (queue, receiver) = editable_queue();
        let queued = queue.push((PromptAdmission::Queue, "queued"));
        let first_steer = queue.push((PromptAdmission::Steer, "first steer"));
        let second_steer = queue.push((PromptAdmission::Steer, "second steer"));

        assert_eq!(
            receiver.claim_all_matching(|(admission, _)| *admission == PromptAdmission::Steer),
            [
                (first_steer, (PromptAdmission::Steer, "first steer")),
                (second_steer, (PromptAdmission::Steer, "second steer")),
            ]
        );
        assert_eq!(
            receiver.pop(),
            Some((queued, (PromptAdmission::Queue, "queued")))
        );
    }

    #[test]
    fn editing_matching_item_blocks_atomic_matching_batch() {
        let (queue, receiver) = editable_queue();
        queue.push((PromptAdmission::Steer, "first"));
        let editing = queue.push((PromptAdmission::Steer, "second"));
        queue.begin_edit(editing, |_| Some(()));

        assert!(
            receiver
                .claim_all_matching(|(admission, _)| *admission == PromptAdmission::Steer)
                .is_empty()
        );
        assert_eq!(queue.len(), 2);
    }

    #[test]
    fn matching_claim_resets_together_after_emptying_queue() {
        let (queue, receiver) = editable_queue();
        queue.push(PromptAdmission::Steer);
        queue.set_delivery(QueueDelivery::TogetherNextTurn);

        receiver.claim_all_matching(|admission| *admission == PromptAdmission::Steer);

        assert_eq!(queue.delivery(), QueueDelivery::Separate);
    }

    #[test]
    fn moves_items_in_both_directions_and_changes_claim_order() {
        let (queue, receiver) = editable_queue();
        let first = queue.push("first");
        let second = queue.push("second");
        let third = queue.push("third");

        assert!(queue.move_up_by(third, |_| Some(())));
        assert!(queue.move_down_by(first, |_| Some(())));
        queue.set_delivery(QueueDelivery::TogetherNextTurn);
        assert_eq!(
            receiver.claim(|_| true),
            [(third, "third"), (first, "first"), (second, "second")]
        );
    }

    #[test]
    fn movement_rejects_bounds_stale_ids_and_editing_items() {
        let (queue, receiver) = editable_queue();
        let first = queue.push("first");
        let second = queue.push("second");

        assert!(!queue.move_up_by(first, |_| Some(())));
        assert!(!queue.move_down_by(second, |_| Some(())));
        assert!(!queue.move_up_by(QueueItemId::new(), |_| Some(())));
        assert_eq!(queue.begin_edit(second, |_| Some(())), Some(()));
        assert!(!queue.move_up_by(second, |_| Some(())));
        assert!(!queue.move_down_by(first, |_| Some(())));
        assert!(queue.cancel_edit(second));
        assert_eq!(receiver.pop(), Some((first, "first")));
        assert_eq!(receiver.pop(), Some((second, "second")));
    }

    #[test]
    fn movement_skips_other_lanes_but_stops_at_barriers() {
        let (queue, receiver) = editable_queue();
        let first = queue.push(Some((1, "first")));
        let other = queue.push(Some((2, "other")));
        let second = queue.push(Some((1, "second")));
        queue.push(None);
        let third = queue.push(Some((1, "third")));

        assert!(queue.move_up_by(second, |item| item.map(|(lane, _)| lane)));
        assert!(!queue.move_up_by(third, |item| item.map(|(lane, _)| lane)));
        assert_eq!(
            receiver.claim_all_matching(|item| item.is_some_and(|(lane, _)| lane == 1)),
            [
                (second, Some((1, "second"))),
                (first, Some((1, "first"))),
                (third, Some((1, "third"))),
            ]
        );
        assert_eq!(receiver.pop(), Some((other, Some((2, "other")))));
    }

    const GUIDANCE: &str = "guidance";
    const FIRST_REPLACEMENT: &str = "first replacement";
    const SECOND_REPLACEMENT: &str = "second replacement";

    fn armed(receiver: &SteeringQueueReceiver) -> crate::CancelToken {
        let (trigger, turn) = crate::CancelToken::new();
        receiver.arm(trigger);
        turn
    }

    fn polled(receiver: &SteeringQueueReceiver) -> Vec<String> {
        match receiver.poll() {
            None => Vec::new(),
            Some(ExtractedCommand::Interrupt(input, _, _)) => vec![input.message],
            Some(ExtractedCommand::InterruptBatch(inputs)) => inputs
                .into_iter()
                .map(|queued| queued.input.message)
                .collect(),
            Some(ExtractedCommand::Compact { .. }) => panic!("steering never compacts"),
        }
    }

    #[test]
    fn replacement_supersedes_the_waiting_one_and_stops_the_turn() {
        let (queue, receiver) = steering_queue();
        let turn = armed(&receiver);
        let first = queue.replace(input(FIRST_REPLACEMENT));
        assert_eq!(first.superseded, None);
        assert!(turn.is_cancelled());

        let second = queue.replace(input(SECOND_REPLACEMENT));

        assert_eq!(second.superseded, Some(first.id));
        let (id, replacement) = receiver.take_replacement().expect("replacement missing");
        assert_eq!(
            (id, replacement.message.as_str()),
            (second.id, SECOND_REPLACEMENT)
        );
        assert!(receiver.take_replacement().is_none());
    }

    #[test_case(true; "replacement_waiting")]
    #[test_case(false; "nothing_waiting")]
    fn arming_fires_at_once_only_when_a_replacement_waits(waiting: bool) {
        let (queue, receiver) = steering_queue();
        if waiting {
            queue.replace(input(FIRST_REPLACEMENT));
        }

        let turn = armed(&receiver);

        assert_eq!(turn.is_cancelled(), waiting);
        receiver.disarm();
        assert!(turn.is_cancelled());
    }

    #[test_case(QueueDelivery::Separate; "separate")]
    #[test_case(QueueDelivery::TogetherNextTurn; "together")]
    fn guidance_polls_never_claim_the_replacement(delivery: QueueDelivery) {
        let (queue, receiver) = steering_queue();
        let replacement = queue.replace(input(FIRST_REPLACEMENT));
        queue.push(input(GUIDANCE));
        queue.set_delivery(delivery);

        assert_eq!(polled(&receiver), [GUIDANCE]);
        assert!(polled(&receiver).is_empty());
        assert_eq!(
            receiver.take_replacement().map(|(id, _)| id),
            Some(replacement.id)
        );
    }

    #[test]
    fn promotion_keeps_the_id_stops_the_turn_and_refuses_claimed_items() {
        let (queue, receiver) = steering_queue();
        let earlier = queue.push(input(GUIDANCE));
        let later = queue.push(input(GUIDANCE));
        let turn = armed(&receiver);

        assert_eq!(queue.promote(earlier), Some(None));
        assert!(turn.is_cancelled());
        assert_eq!(queue.promote(later), Some(Some(earlier)));

        assert_eq!(
            queue
                .entries()
                .iter()
                .map(|entry| (entry.id, entry.admission))
                .collect::<Vec<_>>(),
            [(later, PromptAdmission::Interrupt)]
        );
        assert_eq!(receiver.take_replacement().map(|(id, _)| id), Some(later));
        assert_eq!(queue.promote(later), None);
    }

    const AGENT_REPLACEMENT_DROPPED: &str =
        "a user's replacement must leave the agent's waiting as guidance";

    #[test_case(true; "promote")]
    #[test_case(false; "replace")]
    fn a_users_replacement_demotes_the_agents_to_guidance(promote: bool) {
        let (queue, receiver) = steering_queue();
        let agents = queue.send(GuidanceOrigin::Agent, input(FIRST_REPLACEMENT), true);

        let (users, superseded) = if promote {
            let id = queue.push(input(GUIDANCE));
            (id, queue.promote(id).flatten())
        } else {
            let sent = queue.replace(input(SECOND_REPLACEMENT));
            (sent.id, sent.superseded)
        };

        assert_eq!(superseded, None, "{AGENT_REPLACEMENT_DROPPED}");
        assert_eq!(
            carried(&queue),
            [
                (agents.id, PromptAdmission::Steer, true, false),
                (users, PromptAdmission::Interrupt, false, false),
            ],
            "{AGENT_REPLACEMENT_DROPPED}"
        );
        assert_eq!(receiver.take_replacement().map(|(id, _)| id), Some(users));
        assert_eq!(polled(&receiver), [FIRST_REPLACEMENT]);
    }

    const CLAIM_UNSEEN: &str = "a task claiming guidance must move the queue's revision";

    #[test_case(QueueDelivery::Separate; "separate")]
    #[test_case(QueueDelivery::TogetherNextTurn; "together")]
    fn claiming_guidance_moves_the_revision(delivery: QueueDelivery) {
        let (queue, receiver) = steering_queue();
        queue.push(input(GUIDANCE));
        queue.push(input(GUIDANCE));
        queue.set_delivery(delivery);
        let before = queue.revision().get();

        assert!(!polled(&receiver).is_empty());

        assert_ne!(queue.revision().get(), before, "{CLAIM_UNSEEN}");
    }

    #[test_case(GuidanceOrigin::User, false, PromptAdmission::Steer; "user")]
    #[test_case(GuidanceOrigin::Agent, false, PromptAdmission::Steer; "agent")]
    #[test_case(GuidanceOrigin::Agent, true, PromptAdmission::Interrupt; "agent_replace")]
    fn entries_say_which_guidance_the_agent_sent(
        origin: GuidanceOrigin,
        interrupt: bool,
        admission: PromptAdmission,
    ) {
        let (queue, _receiver) = steering_queue();

        let sent = queue.send(origin, input(GUIDANCE), interrupt);

        assert_eq!(
            queue.entries(),
            [SteeringQueueEntry {
                id: sent.id,
                text: GUIDANCE.into(),
                paste_ranges: Vec::new(),
                editing: false,
                admission,
                from_agent: origin == GuidanceOrigin::Agent,
            }]
        );
    }

    const EDITED: &str = "edited";
    const EDIT_LEFT_BEHIND: &str = "an edit begun before a carry must finish on the next queue";
    const TWO_REPLACEMENTS: &str = "a carry must leave at most one replacement waiting";

    fn carried(queue: &SteeringQueue) -> Vec<(QueueItemId, PromptAdmission, bool, bool)> {
        queue
            .entries()
            .into_iter()
            .map(|entry| (entry.id, entry.admission, entry.from_agent, entry.editing))
            .collect()
    }

    #[test]
    fn carried_guidance_keeps_ids_order_lane_and_edits() {
        let (earlier, _earlier_receiver) = steering_queue();
        let (next, next_receiver) = steering_queue();
        let guidance = earlier.push(input(GUIDANCE));
        let replacement = earlier.send(GuidanceOrigin::Agent, input(FIRST_REPLACEMENT), true);
        earlier.begin_edit(guidance);
        let waiting = next.push(input(GUIDANCE));
        let before = next.revision().get();

        earlier.carry_into(&next);

        assert!(earlier.entries().is_empty());
        assert_ne!(next.revision().get(), before);
        assert_eq!(
            carried(&next),
            [
                (guidance, PromptAdmission::Steer, false, true),
                (replacement.id, PromptAdmission::Interrupt, true, false),
                (waiting, PromptAdmission::Steer, false, false),
            ]
        );
        assert!(
            !earlier.finish_edit(guidance, EDITED.into())
                && next.finish_edit(guidance, EDITED.into()),
            "{EDIT_LEFT_BEHIND}"
        );
        assert_eq!(polled(&next_receiver), [EDITED]);
        assert_eq!(
            next_receiver.take_replacement().map(|(id, _)| id),
            Some(replacement.id)
        );
    }

    #[test]
    fn a_carried_replacement_waits_as_guidance_behind_the_next_queues_own() {
        let (earlier, _earlier_receiver) = steering_queue();
        let (next, _next_receiver) = steering_queue();
        let older = earlier.replace(input(FIRST_REPLACEMENT));
        let newer = next.replace(input(SECOND_REPLACEMENT));

        earlier.carry_into(&next);

        assert_eq!(
            carried(&next),
            [
                (older.id, PromptAdmission::Steer, false, false),
                (newer.id, PromptAdmission::Interrupt, false, false),
            ],
            "{TWO_REPLACEMENTS}"
        );
    }

    #[test_case(true; "replacement")]
    #[test_case(false; "guidance")]
    fn a_carried_replacement_stops_the_turn_the_next_queue_runs(replacement: bool) {
        let (earlier, _earlier_receiver) = steering_queue();
        let (next, next_receiver) = steering_queue();
        earlier.send(GuidanceOrigin::User, input(GUIDANCE), replacement);
        let turn = armed(&next_receiver);

        earlier.carry_into(&next);

        assert_eq!(turn.is_cancelled(), replacement);
    }

    #[test_case(QueueDelivery::TogetherNextTurn, QueueDelivery::Separate; "carried_together")]
    #[test_case(QueueDelivery::Separate, QueueDelivery::TogetherNextTurn; "next_together")]
    #[test_case(QueueDelivery::Separate, QueueDelivery::Separate; "both_separate")]
    fn carrying_keeps_delivering_together(
        earlier_delivery: QueueDelivery,
        next_delivery: QueueDelivery,
    ) {
        let (earlier, _earlier_receiver) = steering_queue();
        let (next, _next_receiver) = steering_queue();
        earlier.push(input(GUIDANCE));
        earlier.set_delivery(earlier_delivery);
        next.set_delivery(next_delivery);

        earlier.carry_into(&next);

        let together = [earlier_delivery, next_delivery].contains(&QueueDelivery::TogetherNextTurn);
        assert_eq!(next.delivery() == QueueDelivery::TogetherNextTurn, together);
        assert_eq!(earlier.delivery(), QueueDelivery::Separate);
    }

    const WAKE_ALLOCATED: &str = "a queue revision nobody watches must not allocate a wake";
    const MOVE_UNHEARD: &str = "a watched queue revision must wake its watcher when it moves";

    #[test]
    fn an_unwatched_revision_moves_without_allocating_a_wake() {
        let (queue, _receiver) = editable_queue();
        let revision = queue.revision();

        queue.push(1);
        queue.clear();

        assert!(revision.0.moved.get().is_none(), "{WAKE_ALLOCATED}");
    }

    #[test]
    fn a_watched_revision_wakes_its_watcher_when_it_moves() {
        let (queue, _receiver) = editable_queue();
        let revision = queue.revision();
        let mut moved = Box::pin(revision.moved_from(revision.get()));
        let waited = smol::block_on(futures_lite::future::poll_once(&mut moved)).is_none();

        queue.push(1);

        let woken = smol::block_on(futures_lite::future::poll_once(&mut moved)).is_some();
        assert!(waited && woken, "{MOVE_UNHEARD}");
    }
}
