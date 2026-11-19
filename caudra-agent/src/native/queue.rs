use std::collections::{HashMap, HashSet};
use std::mem;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_lock::{Mutex as AsyncMutex, MutexGuardArc, OnceCell};
use event_listener::{Event, EventListener};
use flume::{Receiver, Sender};

use crate::session::control::{QueueEntrySnapshot, QueueLane, QueueListing, QueuedMessage};
use crate::session::queue::{QueueReceiver, queue};
use crate::session::session_queue::SessionQueue;
use crate::task_guidance::{TaskGuidanceListing, lane_neighbour};
use crate::{
    AgentInput, InputDraft, PromptAdmission, QueueChangeRefusal, QueueDelivery, QueueItemId,
    SteeringQueueEntry,
};

/// What a copy's tab asks of its host's queue, as it asked its own.
pub enum QueueAsk {
    Remove(QueueItemId),
    Hold(QueueItemId),
    Release(QueueItemId),
    BeginEdit(QueueItemId),
    CancelEdit(QueueItemId),
    FinishEdit {
        id: QueueItemId,
        message: QueuedMessage,
    },
    /// Moves `id` to `admission`'s lane. [`PromptAdmission::Interrupt`] takes it out of the
    /// queue to replace the running turn, which the host does in one step.
    Admission {
        id: QueueItemId,
        admission: PromptAdmission,
    },
    Move {
        id: QueueItemId,
        up: bool,
    },
    Delivery(QueueDelivery),
    /// A prompt the tab queued, or started, as `id` in what it shows.
    Submit {
        id: QueueItemId,
        input: Box<AgentInput>,
        admission: PromptAdmission,
        /// Whether the tab shows the prompt already, as one it started.
        displayed: bool,
    },
    /// A compaction the tab queued as `id` in what it shows.
    Compact(QueueItemId),
    /// What the tab asked of the guidance waiting for the host's task `task_id`.
    Task {
        task_id: String,
        ask: TaskAsk,
    },
}

/// What a copy's tab asks of the guidance waiting for one of its host's tasks, naming the
/// host's ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskAsk {
    Remove(QueueItemId),
    BeginEdit(QueueItemId),
    FinishEdit {
        id: QueueItemId,
        draft: InputDraft,
    },
    CancelEdit(QueueItemId),
    Move {
        id: QueueItemId,
        up: bool,
    },
    /// Makes `id` the task's replacement.
    Promote(QueueItemId),
    Delivery(QueueDelivery),
}

impl QueueAsk {
    /// The prompt the ask names, as the tab shows it.
    fn named(&self) -> Option<QueueItemId> {
        match self {
            Self::Remove(id)
            | Self::Hold(id)
            | Self::Release(id)
            | Self::BeginEdit(id)
            | Self::CancelEdit(id)
            | Self::FinishEdit { id, .. }
            | Self::Admission { id, .. }
            | Self::Move { id, .. } => Some(*id),
            Self::Delivery(_) | Self::Submit { .. } | Self::Compact(_) | Self::Task { .. } => None,
        }
    }
}

/// An ask about a task's guidance the host refused, which the tab takes up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefusedTaskAsk {
    /// An edit the host would not save, whose text the tab keeps.
    Edit { task_id: String, draft: InputDraft },
    /// An edit the host would not open, as another tab opened it first, of the guidance the
    /// tab shows under this id.
    Begin(QueueItemId),
}

/// The id the host gives a prompt the tab queued, which the tab shows under an id of its own
/// until a listing shows the host's.
#[derive(Clone, Default)]
pub struct HostId(Arc<OnceCell<Option<QueueItemId>>>);

impl HostId {
    /// The host's id for the prompt, `None` once the host refused it or the channel ended
    /// before it answered.
    pub async fn get(&self) -> Option<QueueItemId> {
        *self.0.wait().await
    }

    fn settle(&self, id: Option<QueueItemId>) {
        let _ = self.0.set_blocking(id);
    }

    fn settled(&self) -> bool {
        self.0.is_initialized()
    }
}

/// An edit a copy's tab made to its host's queue, which the copy shows until the host's
/// listings do. Each one lands the same way again on any listing.
#[derive(Clone, Debug, PartialEq, Eq)]
enum QueueEdit {
    Remove(QueueItemId),
    Hold(QueueItemId),
    /// The held prompt `id` waits last in the queue.
    Release(QueueItemId),
    Text {
        id: QueueItemId,
        text: String,
    },
    Lane {
        id: QueueItemId,
        lane: QueueLane,
    },
    /// `id` moved to wait before `before`, or after every waiting prompt when `None`.
    Place {
        id: QueueItemId,
        before: Option<QueueItemId>,
    },
    Delivery(QueueDelivery),
    /// A prompt the tab queued, as it shows it until the host lists its message id.
    Submit(QueueEntrySnapshot),
}

impl QueueEdit {
    fn apply(&self, listing: &mut QueueListing) {
        let entries = &mut listing.entries;
        let position = |entries: &[QueueEntrySnapshot], id: QueueItemId| {
            entries.iter().position(|entry| entry.id == id)
        };
        let waiting_end = |entries: &[QueueEntrySnapshot]| {
            entries
                .iter()
                .position(|entry| entry.lane == QueueLane::Held)
                .unwrap_or(entries.len())
        };
        match self {
            Self::Remove(id) => entries.retain(|entry| entry.id != *id),
            Self::Hold(id) => {
                if let Some(index) = position(entries, *id)
                    && entries[index].lane != QueueLane::Held
                {
                    let mut held = entries.remove(index);
                    held.lane = QueueLane::Held;
                    entries.push(held);
                }
            }
            Self::Release(id) => {
                if let Some(index) = position(entries, *id)
                    && entries[index].lane == QueueLane::Held
                {
                    let mut released = entries.remove(index);
                    released.lane = QueueLane::Queue;
                    let at = waiting_end(entries);
                    entries.insert(at, released);
                }
            }
            Self::Text { id, text } => {
                if let Some(index) = position(entries, *id) {
                    entries[index].summary.clone_from(text);
                }
            }
            Self::Lane { id, lane } => {
                if let Some(index) = position(entries, *id)
                    && entries[index].lane != QueueLane::Held
                {
                    entries[index].lane = lane.clone();
                }
            }
            Self::Place { id, before } => {
                if let Some(index) = position(entries, *id) {
                    let placed = entries.remove(index);
                    let at = before
                        .and_then(|before| position(entries, before))
                        .unwrap_or_else(|| waiting_end(entries));
                    entries.insert(at, placed);
                }
            }
            Self::Delivery(delivery) => listing.delivery = *delivery,
            Self::Submit(entry) => {
                if !self.reflected(listing) {
                    let at = waiting_end(&listing.entries);
                    listing.entries.insert(at, entry.clone());
                }
            }
        }
    }

    /// Whether `listing` shows the edit already, or shows nothing it could still change.
    fn reflected(&self, listing: &QueueListing) -> bool {
        let entries = &listing.entries;
        let entry = |id: &QueueItemId| entries.iter().find(|entry| entry.id == *id);
        match self {
            Self::Remove(id) => entry(id).is_none(),
            Self::Hold(id) => entry(id).is_none_or(|entry| entry.lane == QueueLane::Held),
            Self::Release(id) => entry(id).is_none_or(|entry| entry.lane != QueueLane::Held),
            Self::Text { id, text } => entry(id).is_none_or(|entry| entry.summary == *text),
            Self::Lane { id, lane } => entry(id).is_none_or(|entry| entry.lane == *lane),
            Self::Place { id, before } => entries
                .iter()
                .position(|entry| entry.id == *id)
                .is_none_or(|index| {
                    let next = entries
                        .get(index + 1)
                        .filter(|next| next.lane != QueueLane::Held);
                    next.map(|next| next.id) == *before
                }),
            Self::Delivery(delivery) => listing.delivery == *delivery,
            Self::Submit(submitted) => submitted.message_id.is_some_and(|message_id| {
                entries
                    .iter()
                    .any(|entry| entry.message_id == Some(message_id))
            }),
        }
    }
}

/// An edit a copy's tab made to the guidance waiting for one of its host's tasks, under the
/// host's ids, which lands the same way again on any listing.
#[derive(Clone, Debug, PartialEq, Eq)]
enum TaskEdit {
    Remove(QueueItemId),
    Text {
        id: QueueItemId,
        draft: InputDraft,
    },
    /// `id` waits before `neighbour` when `up`, else after it.
    Swap {
        id: QueueItemId,
        neighbour: QueueItemId,
        up: bool,
    },
    /// `id` is the replacement: a user's earlier one drops and the agent's waits on as
    /// guidance, as the host's queue does.
    Promote(QueueItemId),
    Delivery(QueueDelivery),
}

impl TaskEdit {
    fn apply(&self, listing: &mut TaskGuidanceListing) {
        if self.reflected(listing) {
            return;
        }
        let items = &mut listing.items;
        let position = |items: &[SteeringQueueEntry], id: QueueItemId| {
            items.iter().position(|entry| entry.id == id)
        };
        match self {
            Self::Remove(id) => items.retain(|entry| entry.id != *id),
            Self::Text { id, draft } => {
                if let Some(index) = position(items, *id) {
                    items[index].text.clone_from(&draft.text);
                    items[index].paste_ranges.clone_from(&draft.paste_ranges);
                }
            }
            Self::Swap { id, neighbour, .. } => {
                if let (Some(moved), Some(passed)) =
                    (position(items, *id), position(items, *neighbour))
                {
                    items.swap(moved, passed);
                }
            }
            Self::Promote(id) => {
                items.retain(|entry| {
                    entry.id == *id
                        || entry.admission != PromptAdmission::Interrupt
                        || entry.from_agent
                });
                for entry in items.iter_mut() {
                    entry.admission = if entry.id == *id {
                        PromptAdmission::Interrupt
                    } else if entry.admission == PromptAdmission::Interrupt {
                        PromptAdmission::Steer
                    } else {
                        entry.admission
                    };
                }
            }
            Self::Delivery(delivery) => listing.delivery = *delivery,
        }
    }

    /// Whether `listing` shows the edit already, or shows nothing it could still change.
    fn reflected(&self, listing: &TaskGuidanceListing) -> bool {
        let items = &listing.items;
        let position = |id: &QueueItemId| items.iter().position(|entry| entry.id == *id);
        match self {
            Self::Remove(id) => position(id).is_none(),
            Self::Text { id, draft } => position(id).is_none_or(|index| {
                items[index].text == draft.text && items[index].paste_ranges == draft.paste_ranges
            }),
            Self::Swap { id, neighbour, up } => match (position(id), position(neighbour)) {
                (Some(moved), Some(passed)) => (moved < passed) == *up,
                _ => true,
            },
            Self::Promote(id) => position(id)
                .is_none_or(|index| items[index].admission == PromptAdmission::Interrupt),
            Self::Delivery(delivery) => listing.delivery == *delivery,
        }
    }
}

/// What one of the tab's edits changed, kept over the host's listings until they show it.
enum Overlay {
    Queue(QueueEdit),
    Task { task_id: String, edit: TaskEdit },
}

impl Overlay {
    /// Whether the listing the channel read shows the edit, or no longer lists what it
    /// changed: a task `tasks` leaves out takes its edits with it.
    fn reflected(
        &self,
        listing: &QueueListing,
        tasks: Option<&[(String, TaskGuidanceListing)]>,
    ) -> bool {
        match self {
            Self::Queue(edit) => edit.reflected(listing),
            Self::Task { task_id, edit } => tasks
                .and_then(|tasks| tasks.iter().find(|(listed, _)| listed == task_id))
                .is_none_or(|(_, listing)| edit.reflected(listing)),
        }
    }
}

/// What the tab asked, under the token the copy keeps it by.
pub struct Asked {
    pub token: u64,
    pub ask: QueueAsk,
    /// The host's id for the prompt the tab queued that `ask` names, which the channel asks
    /// by in place of the tab's own.
    pub naming: Option<HostId>,
}

/// What a copy tells its tab of the host's queue as the tab shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueNotice {
    /// The queue the tab shows changed.
    Changed,
    /// The host refused one of the tab's edits, which the tab no longer shows.
    Refused,
    /// What waits for the host's tasks changed as the tab shows it.
    TaskChanged,
    /// The host refused one of the tab's edits of a task's guidance, which the tab no longer
    /// shows. What the tab takes up of it waits in [`CopiedQueue::take_refused`].
    TaskRefused,
}

/// The host's queue as a copy shows it: the last listing the host's link sent, with the edits
/// the copy's tab made laid over it until the host's listings show them.
#[derive(Clone)]
pub struct CopiedQueue {
    shown: SessionQueue,
    /// Keeps `shown` open to the tab's prompts, which reach the host's queue as asks.
    _taken: Arc<QueueReceiver>,
    mirror: Arc<Mutex<Mirror>>,
    asks: (Sender<Asked>, Receiver<Asked>),
    /// Tells the channel the tab asked something.
    asked: Arc<Event>,
    /// Held while the asks waiting go out, so whoever sends after them sends behind them.
    flushing: Arc<Mutex<()>>,
    notices: (Sender<QueueNotice>, Receiver<QueueNotice>),
    changing: Arc<AsyncMutex<()>>,
}

#[derive(Default)]
struct Mirror {
    listing: Option<QueueListing>,
    /// How many listings the channel read, its own edits' replies numbered among them.
    read: u64,
    own: Vec<OwnEdit>,
    asked: u64,
    /// The prompts the tab queued, under the ids it shows them by.
    queued: HashMap<QueueItemId, Queued>,
    /// What waits for each of the host's running tasks under the host's ids, `None` until a
    /// listing carried it.
    tasks: Option<Vec<(String, TaskGuidanceListing)>>,
    /// The ids the tab shows the host's task guidance under, by the host's.
    shown_ids: HashMap<QueueItemId, QueueItemId>,
    /// The task asks the host has yet to answer, by token, each with what the tab takes up
    /// should the host refuse it.
    task_asks: HashMap<u64, Option<RefusedTaskAsk>>,
    refused: Vec<RefusedTaskAsk>,
}

impl Mirror {
    /// Numbers the next ask, laying `overlay` over the listings under its number.
    fn take_token(&mut self, overlay: Option<Overlay>) -> u64 {
        self.asked += 1;
        let token = self.asked;
        if let Some(edit) = overlay {
            self.own.push(OwnEdit {
                token,
                edit,
                op: None,
                replied_after: None,
            });
        }
        token
    }

    /// What waits for `task_id` under the host's ids, with the tab's own edits laid over it.
    fn shown_task(&self, task_id: &str) -> Option<TaskGuidanceListing> {
        let (_, listing) = self.tasks.as_ref()?.iter().find(|(id, _)| id == task_id)?;
        let mut shown = listing.clone();
        for own in &self.own {
            if let Overlay::Task {
                task_id: edited,
                edit,
            } = &own.edit
                && edited == task_id
            {
                edit.apply(&mut shown);
            }
        }
        Some(shown)
    }

    /// The host's id for the guidance the tab shows as `id`.
    fn host_id(&self, id: QueueItemId) -> Option<QueueItemId> {
        self.shown_ids
            .iter()
            .find_map(|(host, shown)| (*shown == id).then_some(*host))
    }

    /// Gives every id `tasks` lists one the tab shows it by, kept while it stays listed.
    fn name_listed(&mut self, tasks: Option<&[(String, TaskGuidanceListing)]>) {
        let listed: HashSet<QueueItemId> = tasks
            .into_iter()
            .flatten()
            .flat_map(|(_, listing)| listing.items.iter().map(|entry| entry.id))
            .collect();
        self.shown_ids.retain(|host, _| listed.contains(host));
        for host in listed {
            self.shown_ids.entry(host).or_default();
        }
    }
}

/// A prompt the tab queued, asked under `token` as operation `op`.
struct Queued {
    token: u64,
    op: Option<u64>,
    host_id: HostId,
}

struct OwnEdit {
    token: u64,
    edit: Overlay,
    op: Option<u64>,
    /// How many listings the channel read before the host's reply to the edit.
    replied_after: Option<u64>,
}

impl Default for CopiedQueue {
    fn default() -> Self {
        let (sender, receiver) = queue();
        Self {
            shown: SessionQueue::new(sender, Arc::default(), Arc::new(|| None)),
            _taken: Arc::new(receiver),
            mirror: Arc::default(),
            asks: flume::unbounded(),
            asked: Arc::default(),
            flushing: Arc::default(),
            notices: flume::unbounded(),
            changing: Arc::default(),
        }
    }
}

impl CopiedQueue {
    /// The queue the tab reads in place of the host's.
    pub fn shown(&self) -> &SessionQueue {
        &self.shown
    }

    pub fn notices(&self) -> &Receiver<QueueNotice> {
        &self.notices.1
    }

    /// What the tab asked, numbered, for the channel to ask of the host in the order asked.
    pub fn asks(&self) -> &Receiver<Asked> {
        &self.asks.1
    }

    /// Wakes once the tab asks something after it was made.
    pub fn listen_asks(&self) -> EventListener {
        self.asked.listen()
    }

    /// Hands `submit` every ask waiting, in the order asked. A caller that sends its own
    /// operation after this returns sends it behind every ask the tab made before.
    pub fn flush_asks(&self, mut submit: impl FnMut(Asked)) {
        let _flushing = self.flushing.lock().unwrap_or_else(PoisonError::into_inner);
        while let Ok(asked) = self.asks.1.try_recv() {
            submit(asked);
        }
    }

    /// Holds the host's listings off while the tab changes what it shows and hands the change
    /// to [`Self::ask_host`], so no listing lands between and shows the queue without it.
    pub fn changing(&self) -> MutexGuardArc<()> {
        self.changing.lock_arc_blocking()
    }

    /// Hands `ask`, which the tab already applied to what it shows, to the channel, and keeps
    /// what it changed over every listing until the host's show it.
    pub fn ask_host(&self, ask: QueueAsk) {
        let edit = self.shown_edit(&ask);
        let mut mirror = self.lock();
        let token = mirror.take_token(edit.map(Overlay::Queue));
        if let QueueAsk::Submit { id, .. } = &ask {
            mirror.queued.insert(
                *id,
                Queued {
                    token,
                    op: None,
                    host_id: HostId::default(),
                },
            );
        }
        let naming = ask
            .named()
            .and_then(|id| mirror.queued.get(&id))
            .map(|queued| queued.host_id.clone());
        self.send_ask(Asked { token, ask, naming });
    }

    fn send_ask(&self, asked: Asked) {
        let _ = self.asks.0.send(asked);
        self.asked.notify(usize::MAX);
    }

    /// Whether the host's last listing names `task_id` among the tasks whose guidance it
    /// mirrors.
    pub fn holds_task(&self, task_id: &str) -> bool {
        self.lock()
            .tasks
            .as_ref()
            .is_some_and(|tasks| tasks.iter().any(|(id, _)| id == task_id))
    }

    /// What waits for the host's task `task_id` as the tab shows it: the host's last listing
    /// under the tab's own ids, with the tab's edits laid over it.
    pub fn task_listing(&self, task_id: &str) -> Option<TaskGuidanceListing> {
        let mirror = self.lock();
        let mut shown = mirror.shown_task(task_id)?;
        shown.items = shown
            .items
            .into_iter()
            .filter_map(|entry| {
                let id = *mirror.shown_ids.get(&entry.id)?;
                Some(SteeringQueueEntry { id, ..entry })
            })
            .collect();
        Some(shown)
    }

    pub fn remove_task_item(
        &self,
        task_id: &str,
        id: QueueItemId,
    ) -> Result<(), QueueChangeRefusal> {
        self.change_task(task_id, id, |_, entry| {
            Ok((
                TaskAsk::Remove(entry.id),
                Some(TaskEdit::Remove(entry.id)),
                (),
            ))
        })
    }

    /// Starts editing the user's guidance the tab shows as `id`, answering its text. Guidance
    /// the host lists as being edited, on its tab or another, is refused.
    pub fn begin_task_edit(
        &self,
        task_id: &str,
        id: QueueItemId,
    ) -> Result<InputDraft, QueueChangeRefusal> {
        self.change_task(task_id, id, |_, entry| {
            if entry.editing {
                return Err(QueueChangeRefusal::BeingEdited);
            }
            Ok((
                TaskAsk::BeginEdit(entry.id),
                None,
                InputDraft {
                    text: entry.text.clone(),
                    paste_ranges: entry.paste_ranges.clone(),
                },
            ))
        })
    }

    pub fn finish_task_edit(
        &self,
        task_id: &str,
        id: QueueItemId,
        draft: InputDraft,
    ) -> Result<(), QueueChangeRefusal> {
        self.change_task(task_id, id, |_, entry| {
            Ok((
                TaskAsk::FinishEdit {
                    id: entry.id,
                    draft: draft.clone(),
                },
                Some(TaskEdit::Text {
                    id: entry.id,
                    draft,
                }),
                (),
            ))
        })
    }

    pub fn cancel_task_edit(
        &self,
        task_id: &str,
        id: QueueItemId,
    ) -> Result<(), QueueChangeRefusal> {
        self.change_task(task_id, id, |_, entry| {
            Ok((TaskAsk::CancelEdit(entry.id), None, ()))
        })
    }

    /// Moves the user's guidance the tab shows as `id` one place up, or down, within its
    /// lane, never past guidance the agent sent.
    pub fn move_task_item(
        &self,
        task_id: &str,
        id: QueueItemId,
        up: bool,
    ) -> Result<(), QueueChangeRefusal> {
        self.change_task(task_id, id, |items, entry| {
            let neighbour =
                lane_neighbour(items, entry.id, up).ok_or(QueueChangeRefusal::OtherLane)?;
            if neighbour.from_agent {
                return Err(QueueChangeRefusal::FromAgent);
            }
            Ok((
                TaskAsk::Move { id: entry.id, up },
                Some(TaskEdit::Swap {
                    id: entry.id,
                    neighbour: neighbour.id,
                    up,
                }),
                (),
            ))
        })
    }

    /// Makes the user's guidance the tab shows as `id` the task's replacement.
    pub fn promote_task_item(
        &self,
        task_id: &str,
        id: QueueItemId,
    ) -> Result<(), QueueChangeRefusal> {
        self.change_task(task_id, id, |_, entry| {
            if entry.editing {
                return Err(QueueChangeRefusal::BeingEdited);
            }
            Ok((
                TaskAsk::Promote(entry.id),
                Some(TaskEdit::Promote(entry.id)),
                (),
            ))
        })
    }

    /// Switches whether `task_id`'s waiting guidance arrives together, answering the delivery
    /// the tab shows now.
    pub fn toggle_task_delivery(&self, task_id: &str) -> Result<QueueDelivery, QueueChangeRefusal> {
        let mut mirror = self.lock();
        let delivery = match mirror
            .shown_task(task_id)
            .ok_or(QueueChangeRefusal::Gone)?
            .delivery
        {
            QueueDelivery::Separate => QueueDelivery::TogetherNextTurn,
            QueueDelivery::TogetherNextTurn => QueueDelivery::Separate,
        };
        self.ask_task(
            &mut mirror,
            task_id,
            TaskAsk::Delivery(delivery),
            Some(TaskEdit::Delivery(delivery)),
            None,
        );
        Ok(delivery)
    }

    /// What the host refused of the tab's asks about task guidance since the tab last took it.
    pub fn take_refused(&self) -> Vec<RefusedTaskAsk> {
        mem::take(&mut self.lock().refused)
    }

    /// Asks the host for what `change` makes of the user's guidance the tab shows as `id`,
    /// given what the tab shows waiting under the host's ids, and lays the edit over the
    /// listings in the same step. Agent guidance is refused here without asking.
    fn change_task<T>(
        &self,
        task_id: &str,
        id: QueueItemId,
        change: impl FnOnce(
            &[SteeringQueueEntry],
            &SteeringQueueEntry,
        ) -> Result<(TaskAsk, Option<TaskEdit>, T), QueueChangeRefusal>,
    ) -> Result<T, QueueChangeRefusal> {
        let mut mirror = self.lock();
        let host = mirror.host_id(id).ok_or(QueueChangeRefusal::Gone)?;
        let shown = mirror.shown_task(task_id).ok_or(QueueChangeRefusal::Gone)?;
        let entry = shown
            .items
            .iter()
            .find(|entry| entry.id == host)
            .ok_or(QueueChangeRefusal::Gone)?;
        if entry.from_agent {
            return Err(QueueChangeRefusal::FromAgent);
        }
        let (ask, edit, answer) = change(&shown.items, entry)?;
        let refused = match &ask {
            TaskAsk::FinishEdit { draft, .. } => Some(RefusedTaskAsk::Edit {
                task_id: task_id.to_owned(),
                draft: draft.clone(),
            }),
            TaskAsk::BeginEdit(_) => Some(RefusedTaskAsk::Begin(id)),
            _ => None,
        };
        self.ask_task(&mut mirror, task_id, ask, edit, refused);
        Ok(answer)
    }

    fn ask_task(
        &self,
        mirror: &mut Mirror,
        task_id: &str,
        ask: TaskAsk,
        edit: Option<TaskEdit>,
        refused: Option<RefusedTaskAsk>,
    ) {
        let token = mirror.take_token(edit.map(|edit| Overlay::Task {
            task_id: task_id.to_owned(),
            edit,
        }));
        mirror.task_asks.insert(token, refused);
        self.send_ask(Asked {
            token,
            ask: QueueAsk::Task {
                task_id: task_id.to_owned(),
                ask,
            },
            naming: None,
        });
    }

    fn shown_edit(&self, ask: &QueueAsk) -> Option<QueueEdit> {
        Some(match ask {
            QueueAsk::Remove(id) => QueueEdit::Remove(*id),
            QueueAsk::Hold(id) => QueueEdit::Hold(*id),
            QueueAsk::Release(id) => QueueEdit::Release(*id),
            QueueAsk::FinishEdit { id, message } => QueueEdit::Text {
                id: *id,
                text: message.text.clone(),
            },
            QueueAsk::Admission {
                id,
                admission: PromptAdmission::Interrupt,
            } => QueueEdit::Remove(*id),
            QueueAsk::Admission { id, admission } => QueueEdit::Lane {
                id: *id,
                lane: match admission {
                    PromptAdmission::Queue => QueueLane::Queue,
                    PromptAdmission::Steer => QueueLane::Steer,
                    PromptAdmission::Interrupt => QueueLane::Interrupt,
                },
            },
            QueueAsk::Move { id, .. } => {
                let entries = self.shown.entries();
                let index = entries.iter().position(|entry| entry.id == *id)?;
                QueueEdit::Place {
                    id: *id,
                    before: entries
                        .get(index + 1)
                        .filter(|next| next.lane != QueueLane::Held)
                        .map(|next| next.id),
                }
            }
            QueueAsk::Delivery(delivery) => QueueEdit::Delivery(*delivery),
            QueueAsk::Submit { id, .. } | QueueAsk::Compact(id) => QueueEdit::Submit(
                self.shown
                    .entries()
                    .into_iter()
                    .find(|entry| entry.id == *id)?,
            ),
            QueueAsk::BeginEdit(_) | QueueAsk::CancelEdit(_) | QueueAsk::Task { .. } => {
                return None;
            }
        })
    }

    /// Asks the host what `token` names through `submit`, which answers the request's
    /// operation id. Its reply cannot be heard before the id is kept.
    pub fn ask<E>(&self, token: u64, submit: impl FnOnce() -> Result<u64, E>) -> Result<(), E> {
        let mut mirror = self.lock();
        let queued = mirror
            .queued
            .values_mut()
            .find(|queued| queued.token == token);
        let op = match submit() {
            Ok(op) => op,
            Err(error) => {
                if let Some(queued) = queued {
                    queued.host_id.settle(None);
                }
                return Err(error);
            }
        };
        if let Some(queued) = queued {
            queued.op = Some(op);
        }
        if let Some(own) = mirror.own.iter_mut().find(|own| own.token == token) {
            own.op = Some(op);
        }
        Ok(())
    }

    /// The channel read the host's reply to `op`, which gave the prompt it queued `admitted`.
    pub fn replied(&self, op: u64, admitted: Option<QueueItemId>) {
        let mut mirror = self.lock();
        let read = mirror.read;
        if let Some(own) = mirror.own.iter_mut().find(|own| own.op == Some(op)) {
            own.replied_after = Some(read);
        }
        if let Some(queued) = mirror.queued.values().find(|queued| queued.op == Some(op)) {
            queued.host_id.settle(admitted);
        }
    }

    /// The channel ended: no prompt the host has yet to answer for gets an id.
    pub fn ended(&self) {
        for queued in self.lock().queued.values() {
            queued.host_id.settle(None);
        }
    }

    /// The channel read a listing, which it hands on under the number this answers.
    pub fn read_listing(&self) -> u64 {
        let mut mirror = self.lock();
        mirror.read += 1;
        mirror.read
    }

    /// Shows the listing the channel read as `number`. An edit stops being laid over the
    /// host's listings once one shows it, or one read after the host's reply to it arrived.
    /// `tasks`, when the host mirrors task guidance, replaces every task's guidance the copy
    /// held, and a task it leaves out takes the tab's edits of it along.
    pub fn install(
        &self,
        number: u64,
        listing: QueueListing,
        tasks: Option<Vec<(String, TaskGuidanceListing)>>,
    ) {
        let _changing = self.changing.lock_blocking();
        let mut mirror = self.lock();
        let shown_before = mirror.listing.is_some().then(|| composed(&mirror));
        mirror.own.retain(|own| {
            !own.edit.reflected(&listing, tasks.as_deref())
                && own.replied_after.is_none_or(|after| after >= number)
        });
        let Mirror { own, queued, .. } = &mut *mirror;
        queued.retain(|_, queued| {
            !queued.host_id.settled() || own.iter().any(|own| own.token == queued.token)
        });
        mirror.name_listed(tasks.as_deref());
        let tasks_changed = mirror.tasks != tasks;
        mirror.tasks = tasks;
        mirror.listing = Some(listing);
        let shown = composed(&mirror);
        if shown_before.as_ref() != Some(&shown) {
            self.shown.mirror(&shown);
            let _ = self.notices.0.send(QueueNotice::Changed);
        }
        if tasks_changed {
            let _ = self.notices.0.send(QueueNotice::TaskChanged);
        }
    }

    /// The listing the host sent last, without the tab's own edits, `None` before the first.
    pub fn host_listing(&self) -> Option<QueueListing> {
        self.lock().listing.clone()
    }

    /// The host answered what `token` names, which it refused unless `applied`.
    pub fn answered(&self, token: u64, applied: bool) {
        let task = self.lock().task_asks.remove(&token);
        if applied {
            return;
        }
        let _changing = self.changing.lock_blocking();
        let mut mirror = self.lock();
        mirror.own.retain(|own| own.token != token);
        let notice = match task {
            Some(refused) => {
                mirror.refused.extend(refused);
                QueueNotice::TaskRefused
            }
            None => {
                self.shown.mirror(&composed(&mirror));
                QueueNotice::Refused
            }
        };
        let _ = self.notices.0.send(notice);
    }

    fn lock(&self) -> MutexGuard<'_, Mirror> {
        self.mirror.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The session's queue as the tab shows it: the host's last listing with the tab's own edits
/// laid over it.
fn composed(mirror: &Mirror) -> QueueListing {
    let mut shown = mirror.listing.clone().unwrap_or(QueueListing {
        revision: 0,
        delivery: QueueDelivery::default(),
        entries: Vec::new(),
    });
    for own in &mirror.own {
        if let Overlay::Queue(edit) = &own.edit {
            edit.apply(&mut shown);
        }
    }
    shown
}

#[cfg(test)]
mod tests {
    use caudra_storage::id::MessageId;
    use test_case::test_case;

    use smol::future;

    use super::*;
    use crate::session::control::{QueueAttachments, QueueControl, QueuedMode};
    use crate::session::session_queue::drafted_input;

    const OP: u64 = 9;
    const FIRST: &str = "first";
    const LISTING_LOST: &str = "a copy must show a host prompt as its host listed it";
    const SECOND: &str = "second";
    const EDITED: &str = "edited";
    const ELSEWHERE: &str = "edited on the host's tab";
    const FLICKERED: &str = "an own edit must stay shown over a listing read before its reply";
    const KEPT: &str = "a listing read after the reply must replace an own edit";
    const UNREVERTED: &str = "a refused edit must show the host's queue again";
    const MOVED_TWICE: &str = "a move the listing already shows must not move again";
    const OVERLAID: &str = "a listing showing an own edit must end it, so a later host edit shows";
    const EDIT_KEPT: &str =
        "an edit must end with the listing that clears it unless the tab began it";
    const EDIT_LOST: &str = "an edit the tab began must show over the host's listings";
    const EDIT_REFUSED: &str = "the tab begins an edit of a prompt it shows";
    const UNNAMED: &str =
        "an ask naming a prompt the tab queued must go out under the id the host gave it";
    const NEVER_QUEUED: &str = "an ask naming a prompt the host never queued must name none";
    const ALIAS_KEPT: &str =
        "once a listing shows the host's id, the tab's own must name nothing of the host's";
    const TASK: &str = "task";
    const OTHER_TASK: &str = "other task";
    const FROM_AGENT: &str = "from the agent";
    const NOT_SHOWN_AT_ONCE: &str = "a task edit must show as soon as the tab makes it";
    const ASKED_WRONG: &str = "a task ask must name the task and the host's ids";
    const AGENT_ASKED: &str = "agent guidance must be refused without asking the host";
    const HOST_ID_SHOWN: &str = "a remote tab must never show one of the host's ids";
    const IDS_MOVED: &str = "the ids the tab shows must stay put while the host lists them";
    const HELD_UNLISTED: &str = "a copy holds only the task queues the host's last listing carried";
    const EDITED_ELSEWHERE: &str =
        "guidance the host lists as being edited must be refused without asking the host";
    const BEGIN_LOST: &str = "a refused begin of an edit must reach the tab, which closes it";
    const MAIN_UNCHANGED: &str =
        "a listing that changes only task guidance must not tell of a queue change";

    fn entry(id: QueueItemId, summary: &str) -> QueueEntrySnapshot {
        QueueEntrySnapshot {
            id,
            message_id: None,
            lane: QueueLane::Queue,
            controller: None,
            summary: summary.to_owned(),
            editing: false,
            mode: None,
            attachments: QueueAttachments::default(),
        }
    }

    fn listing(revision: u64, entries: Vec<QueueEntrySnapshot>) -> QueueListing {
        QueueListing {
            revision,
            delivery: QueueDelivery::Separate,
            entries,
        }
    }

    /// A copy showing the host's `first` then `second` prompt, under `ids`.
    fn hosting(ids: [QueueItemId; 2]) -> CopiedQueue {
        let queue = CopiedQueue::default();
        queue.install(
            queue.read_listing(),
            listing(1, vec![entry(ids[0], FIRST), entry(ids[1], SECOND)]),
            None,
        );
        queue
    }

    /// Asks the host `ask` as operation [`OP`], answering the token it went under.
    fn asked(queue: &CopiedQueue, ask: QueueAsk) -> u64 {
        queue.ask_host(ask);
        let Asked { token, .. } = queue.asks().try_recv().unwrap();
        queue.ask(token, || Ok::<_, ()>(OP)).unwrap();
        token
    }

    fn shown(queue: &CopiedQueue) -> Vec<(QueueItemId, String)> {
        queue
            .shown()
            .entries()
            .into_iter()
            .map(|entry| (entry.id, entry.summary))
            .collect()
    }

    fn edit(id: QueueItemId) -> QueueAsk {
        QueueAsk::FinishEdit {
            id,
            message: QueuedMessage {
                text: EDITED.to_owned(),
                images: Vec::new(),
                mentions: Vec::new(),
                commits: Vec::new(),
                paste_ranges: Vec::new(),
            },
        }
    }

    #[test_case(QueueLane::Queue; "waiting")]
    #[test_case(QueueLane::Held; "held")]
    fn a_copy_shows_a_host_prompt_as_its_host_listed_it(lane: QueueLane) {
        let listed = QueueEntrySnapshot {
            message_id: Some(MessageId::generate()),
            lane,
            mode: Some(QueuedMode::Plan),
            ..entry(QueueItemId::new(), FIRST)
        };
        let queue = CopiedQueue::default();
        queue.install(queue.read_listing(), listing(1, vec![listed.clone()]), None);
        assert_eq!(queue.shown().entries(), [listed], "{LISTING_LOST}");
    }

    #[test_case(false ; "a_listing_read_before_the_reply")]
    #[test_case(true ; "a_listing_read_after_the_reply")]
    fn an_own_edit_shows_until_a_listing_read_after_its_reply(after_reply: bool) {
        let ids = [QueueItemId::new(), QueueItemId::new()];
        let queue = hosting(ids);
        asked(&queue, edit(ids[0]));
        let before_reply = queue.read_listing();
        queue.replied(OP, None);
        let number = if after_reply {
            queue.read_listing()
        } else {
            before_reply
        };

        queue.install(
            number,
            listing(2, vec![entry(ids[0], ELSEWHERE), entry(ids[1], SECOND)]),
            None,
        );

        let (expected, message) = if after_reply {
            (ELSEWHERE, KEPT)
        } else {
            (EDITED, FLICKERED)
        };
        assert_eq!(shown(&queue)[0].1, expected, "{message}");
    }

    #[test]
    fn a_refused_edit_shows_the_hosts_queue_again() {
        let ids = [QueueItemId::new(), QueueItemId::new()];
        let queue = hosting(ids);
        queue.shown().sender().remove_id(ids[0]);
        let removal = asked(&queue, QueueAsk::Remove(ids[0]));

        queue.answered(removal, false);

        assert_eq!(shown(&queue)[0].0, ids[0], "{UNREVERTED}");
        assert_eq!(
            queue.notices().try_iter().last(),
            Some(QueueNotice::Refused),
            "{UNREVERTED}"
        );
    }

    /// A takeover takes the prompt out of the host's queue, so the copy keeps it out over the
    /// listings read before the host's reply, as it does a removal.
    #[test]
    fn a_takeover_keeps_the_prompt_out_of_the_listings_before_its_reply() {
        let ids = [QueueItemId::new(), QueueItemId::new()];
        let queue = hosting(ids);
        queue.shown().sender().remove_id(ids[0]);
        asked(
            &queue,
            QueueAsk::Admission {
                id: ids[0],
                admission: PromptAdmission::Interrupt,
            },
        );

        queue.install(
            queue.read_listing(),
            listing(2, vec![entry(ids[0], FIRST), entry(ids[1], SECOND)]),
            None,
        );

        assert_eq!(shown(&queue), [(ids[1], SECOND.to_owned())], "{FLICKERED}");
    }

    #[test]
    fn a_move_a_listing_already_shows_lands_once() {
        let [first, second] = [QueueItemId::new(), QueueItemId::new()];
        let queue = hosting([first, second]);
        queue.shown().sender().move_down(first);
        asked(
            &queue,
            QueueAsk::Move {
                id: first,
                up: false,
            },
        );

        queue.install(
            queue.read_listing(),
            listing(2, vec![entry(second, SECOND), entry(first, FIRST)]),
            None,
        );

        let order: Vec<_> = shown(&queue).into_iter().map(|(id, _)| id).collect();
        assert_eq!(order, [second, first], "{MOVED_TWICE}");
    }

    #[test]
    fn a_listing_showing_an_own_edit_ends_it_before_its_reply() {
        let ids = [QueueItemId::new(), QueueItemId::new()];
        let queue = hosting(ids);
        asked(&queue, edit(ids[0]));
        queue.install(
            queue.read_listing(),
            listing(2, vec![entry(ids[0], EDITED), entry(ids[1], SECOND)]),
            None,
        );

        queue.install(
            queue.read_listing(),
            listing(3, vec![entry(ids[0], ELSEWHERE), entry(ids[1], SECOND)]),
            None,
        );

        assert_eq!(shown(&queue)[0].1, ELSEWHERE, "{OVERLAID}");
    }

    /// The tab queues a prompt it shows as `shown`, which goes out as operation [`OP`], then
    /// asks the host to remove it: what the removal goes out naming.
    fn removing_unanswered(queue: &CopiedQueue, shown: QueueItemId) -> Option<HostId> {
        let submit = QueueAsk::Submit {
            id: shown,
            input: Box::new(drafted_input(QueuedMessage {
                text: FIRST.to_owned(),
                images: Vec::new(),
                mentions: Vec::new(),
                commits: Vec::new(),
                paste_ranges: Vec::new(),
            })),
            admission: PromptAdmission::Queue,
            displayed: false,
        };
        asked(queue, submit);
        queue.ask_host(QueueAsk::Remove(shown));
        queue.asks().try_recv().unwrap().naming
    }

    #[test]
    fn an_ask_naming_a_prompt_the_host_has_yet_to_queue_goes_out_under_the_hosts_id() {
        let [shown, host] = [QueueItemId::new(), QueueItemId::new()];
        let queue = CopiedQueue::default();
        let naming = removing_unanswered(&queue, shown).expect(UNNAMED);
        let early = smol::block_on(future::poll_once(naming.get()));

        queue.replied(OP, Some(host));

        assert_eq!(early, None, "{UNNAMED}");
        assert_eq!(smol::block_on(naming.get()), Some(host), "{UNNAMED}");
    }

    #[test_case(false ; "refused")]
    #[test_case(true ; "channel_ended")]
    fn an_ask_naming_a_prompt_the_host_never_queued_names_none(ended: bool) {
        let queue = CopiedQueue::default();
        let naming = removing_unanswered(&queue, QueueItemId::new()).expect(UNNAMED);

        if ended {
            queue.ended();
        } else {
            queue.replied(OP, None);
        }

        assert_eq!(smol::block_on(naming.get()), None, "{NEVER_QUEUED}");
    }

    #[test]
    fn a_listing_showing_the_hosts_id_ends_the_tabs_own() {
        let [shown, host] = [QueueItemId::new(), QueueItemId::new()];
        let queue = CopiedQueue::default();
        removing_unanswered(&queue, shown);
        queue.replied(OP, Some(host));
        queue.install(
            queue.read_listing(),
            listing(1, vec![entry(host, FIRST)]),
            None,
        );

        queue.ask_host(QueueAsk::Remove(shown));

        assert!(
            queue.asks().try_recv().unwrap().naming.is_none(),
            "{ALIAS_KEPT}"
        );
    }

    fn editing(queue: &CopiedQueue) -> Vec<bool> {
        queue
            .shown()
            .entries()
            .into_iter()
            .map(|entry| entry.editing)
            .collect()
    }

    fn in_lane(id: QueueItemId, lane: &QueueLane, edited: bool) -> QueueEntrySnapshot {
        QueueEntrySnapshot {
            lane: lane.clone(),
            editing: edited,
            ..entry(id, FIRST)
        }
    }

    /// An edit another controller began shows while the host lists it, and ends with the
    /// listing that no longer does: the copy never keeps it as its own.
    #[test_case(QueueLane::Queue ; "waiting")]
    #[test_case(QueueLane::Held ; "held")]
    fn an_edit_begun_elsewhere_ends_with_the_listing_that_clears_it(lane: QueueLane) {
        let id = QueueItemId::new();
        let queue = CopiedQueue::default();
        queue.install(
            queue.read_listing(),
            listing(1, vec![in_lane(id, &lane, true)]),
            None,
        );
        let flagged = editing(&queue);

        queue.install(
            queue.read_listing(),
            listing(2, vec![in_lane(id, &lane, false)]),
            None,
        );

        assert_eq!(flagged, [true]);
        assert_eq!(editing(&queue), [false], "{EDIT_KEPT}");
    }

    /// An edit the tab began shows over every listing until the tab ends it.
    #[test_case(QueueLane::Queue ; "waiting")]
    #[test_case(QueueLane::Held ; "held")]
    fn an_edit_begun_here_shows_over_a_listing_that_does_not_flag_it(lane: QueueLane) {
        let id = QueueItemId::new();
        let queue = CopiedQueue::default();
        queue.install(
            queue.read_listing(),
            listing(1, vec![in_lane(id, &lane, false)]),
            None,
        );
        queue.shown().begin_edit(id).expect(EDIT_REFUSED);

        queue.install(
            queue.read_listing(),
            listing(2, vec![in_lane(id, &lane, false)]),
            None,
        );
        let begun = editing(&queue);
        queue.shown().cancel_edit(id);
        queue.install(
            queue.read_listing(),
            listing(3, vec![in_lane(id, &lane, false)]),
            None,
        );

        assert_eq!(begun, [true], "{EDIT_LOST}");
        assert_eq!(editing(&queue), [false], "{EDIT_KEPT}");
    }

    #[derive(Debug, Clone, Copy)]
    enum TaskChange {
        Remove,
        Text,
        MoveDown,
        Promote,
        Delivery,
    }

    impl TaskChange {
        fn apply(self, queue: &CopiedQueue, id: QueueItemId) -> Result<(), QueueChangeRefusal> {
            match self {
                Self::Remove => queue.remove_task_item(TASK, id),
                Self::Text => queue.finish_task_edit(TASK, id, EDITED.into()),
                Self::MoveDown => queue.move_task_item(TASK, id, false),
                Self::Promote => queue.promote_task_item(TASK, id),
                Self::Delivery => queue.toggle_task_delivery(TASK).map(drop),
            }
        }

        /// What the tab asks the host naming its `first`.
        fn ask(self, [first, _]: [QueueItemId; 2]) -> TaskAsk {
            match self {
                Self::Remove => TaskAsk::Remove(first),
                Self::Text => TaskAsk::FinishEdit {
                    id: first,
                    draft: EDITED.into(),
                },
                Self::MoveDown => TaskAsk::Move {
                    id: first,
                    up: false,
                },
                Self::Promote => TaskAsk::Promote(first),
                Self::Delivery => TaskAsk::Delivery(QueueDelivery::TogetherNextTurn),
            }
        }

        /// The host's listing once it landed the change on its `first` and `second`.
        fn landed(self, host: [QueueItemId; 2], revision: u64) -> TaskGuidanceListing {
            let mut landed = guidance_listing(revision, host);
            match self {
                Self::Remove => drop(landed.items.remove(0)),
                Self::Text => landed.items[0].text = EDITED.to_owned(),
                Self::MoveDown => landed.items.swap(0, 1),
                Self::Promote => landed.items[0].admission = PromptAdmission::Interrupt,
                Self::Delivery => landed.delivery = QueueDelivery::TogetherNextTurn,
            }
            landed
        }
    }

    fn guidance(id: QueueItemId, text: &str, from_agent: bool) -> SteeringQueueEntry {
        SteeringQueueEntry {
            id,
            text: text.to_owned(),
            paste_ranges: Vec::new(),
            editing: false,
            admission: PromptAdmission::Steer,
            from_agent,
        }
    }

    fn guidance_listing(revision: u64, [first, second]: [QueueItemId; 2]) -> TaskGuidanceListing {
        TaskGuidanceListing {
            revision,
            items: vec![
                guidance(first, FIRST, false),
                guidance(second, SECOND, false),
            ],
            delivery: QueueDelivery::Separate,
        }
    }

    fn tasks(
        listings: &[(&str, TaskGuidanceListing)],
    ) -> Option<Vec<(String, TaskGuidanceListing)>> {
        Some(
            listings
                .iter()
                .map(|(task_id, listing)| ((*task_id).to_owned(), listing.clone()))
                .collect(),
        )
    }

    fn take_tasks(queue: &CopiedQueue, revision: u64, listing: TaskGuidanceListing) {
        queue.install(
            queue.read_listing(),
            self::listing(revision, Vec::new()),
            tasks(&[(TASK, listing)]),
        );
    }

    /// A copy showing the host's task guidance `first` then `second`, under `host` ids.
    fn guiding(host: [QueueItemId; 2]) -> CopiedQueue {
        let queue = CopiedQueue::default();
        take_tasks(&queue, 1, guidance_listing(1, host));
        queue
    }

    /// What the tab shows of `task_id`'s guidance, ids aside.
    fn task_view(
        queue: &CopiedQueue,
        task_id: &str,
    ) -> Option<(Vec<(String, PromptAdmission)>, QueueDelivery)> {
        queue.task_listing(task_id).map(|listing| {
            let items = listing
                .items
                .into_iter()
                .map(|entry| (entry.text, entry.admission))
                .collect();
            (items, listing.delivery)
        })
    }

    fn shown_task_ids(queue: &CopiedQueue) -> Vec<QueueItemId> {
        queue
            .task_listing(TASK)
            .map(|listing| listing.items.into_iter().map(|entry| entry.id).collect())
            .unwrap_or_default()
    }

    /// The task ask waiting for the channel, taken as operation [`OP`].
    fn task_asked(queue: &CopiedQueue) -> (u64, String, TaskAsk) {
        let Asked { token, ask, .. } = queue.asks().try_recv().expect(ASKED_WRONG);
        let QueueAsk::Task { task_id, ask } = ask else {
            panic!("{ASKED_WRONG}");
        };
        queue.ask(token, || Ok::<_, ()>(OP)).unwrap();
        (token, task_id, ask)
    }

    #[test_case(TaskChange::Remove ; "remove")]
    #[test_case(TaskChange::Text ; "text")]
    #[test_case(TaskChange::MoveDown ; "move")]
    #[test_case(TaskChange::Promote ; "promote")]
    #[test_case(TaskChange::Delivery ; "delivery")]
    fn a_task_edit_shows_at_once_and_lasts_until_a_listing_shows_it(change: TaskChange) {
        let host = [QueueItemId::new(), QueueItemId::new()];
        let queue = guiding(host);
        let before = task_view(&queue, TASK);
        let first = shown_task_ids(&queue)[0];

        change.apply(&queue, first).unwrap();
        let at_once = task_view(&queue, TASK);
        let (_, task_id, asked) = task_asked(&queue);
        take_tasks(&queue, 2, guidance_listing(2, host));
        let before_reply = task_view(&queue, TASK);
        take_tasks(&queue, 3, change.landed(host, 3));
        take_tasks(&queue, 4, guidance_listing(4, host));

        let landed = {
            let landed = CopiedQueue::default();
            take_tasks(&landed, 1, change.landed(host, 1));
            task_view(&landed, TASK)
        };
        assert_eq!(at_once, landed, "{NOT_SHOWN_AT_ONCE}");
        assert_ne!(at_once, before, "{NOT_SHOWN_AT_ONCE}");
        assert_eq!(
            (task_id.as_str(), asked),
            (TASK, change.ask(host)),
            "{ASKED_WRONG}"
        );
        assert_eq!(before_reply, at_once, "{FLICKERED}");
        assert_eq!(task_view(&queue, TASK), before, "{OVERLAID}");
    }

    #[test]
    fn a_refused_task_edit_reverts_and_keeps_a_finished_edit() {
        let queue = guiding([QueueItemId::new(), QueueItemId::new()]);
        let before = task_view(&queue, TASK);
        let first = shown_task_ids(&queue)[0];
        queue.finish_task_edit(TASK, first, EDITED.into()).unwrap();
        let (token, ..) = task_asked(&queue);

        queue.answered(token, false);

        assert_eq!(task_view(&queue, TASK), before, "{UNREVERTED}");
        assert_eq!(
            queue.notices().try_iter().last(),
            Some(QueueNotice::TaskRefused),
            "{UNREVERTED}"
        );
        assert_eq!(
            queue.take_refused(),
            [RefusedTaskAsk::Edit {
                task_id: TASK.to_owned(),
                draft: EDITED.into(),
            }]
        );
        assert!(queue.take_refused().is_empty());
    }

    #[test]
    fn guidance_the_host_lists_as_being_edited_is_refused_without_asking() {
        let host = [QueueItemId::new(), QueueItemId::new()];
        let queue = CopiedQueue::default();
        let mut listed = guidance_listing(1, host);
        listed.items[0].editing = true;
        take_tasks(&queue, 1, listed);

        let began = queue.begin_task_edit(TASK, shown_task_ids(&queue)[0]);

        assert_eq!(began, Err(QueueChangeRefusal::BeingEdited));
        assert!(queue.asks().is_empty(), "{EDITED_ELSEWHERE}");
    }

    /// Both tabs begin before either hears the other's: the host refuses the later one.
    #[test]
    fn a_refused_begin_of_an_edit_reaches_the_tab() {
        let queue = guiding([QueueItemId::new(), QueueItemId::new()]);
        let first = shown_task_ids(&queue)[0];
        queue.begin_task_edit(TASK, first).unwrap();
        let (token, ..) = task_asked(&queue);

        queue.answered(token, false);

        assert_eq!(
            queue.notices().try_iter().last(),
            Some(QueueNotice::TaskRefused),
            "{BEGIN_LOST}"
        );
        assert_eq!(
            queue.take_refused(),
            [RefusedTaskAsk::Begin(first)],
            "{BEGIN_LOST}"
        );
    }

    #[test]
    fn a_listing_changing_only_task_guidance_tells_of_no_queue_change() {
        let queue = guiding([QueueItemId::new(), QueueItemId::new()]);
        let first_notices = queue.notices().try_iter().collect::<Vec<_>>();

        take_tasks(
            &queue,
            1,
            guidance_listing(2, [QueueItemId::new(), QueueItemId::new()]),
        );

        assert!(
            first_notices.contains(&QueueNotice::Changed),
            "{LISTING_LOST}"
        );
        assert_eq!(
            queue.notices().try_iter().collect::<Vec<_>>(),
            [QueueNotice::TaskChanged],
            "{MAIN_UNCHANGED}"
        );
    }

    #[derive(Debug, Clone, Copy)]
    enum AgentChange {
        Remove,
        BeginEdit,
        FinishEdit,
        CancelEdit,
        Promote,
        MovePast,
    }

    #[test_case(AgentChange::Remove ; "remove")]
    #[test_case(AgentChange::BeginEdit ; "begin_edit")]
    #[test_case(AgentChange::FinishEdit ; "finish_edit")]
    #[test_case(AgentChange::CancelEdit ; "cancel_edit")]
    #[test_case(AgentChange::Promote ; "promote")]
    #[test_case(AgentChange::MovePast ; "move_past")]
    fn agent_guidance_is_refused_without_asking_the_host(change: AgentChange) {
        let queue = CopiedQueue::default();
        take_tasks(
            &queue,
            1,
            TaskGuidanceListing {
                revision: 1,
                items: vec![
                    guidance(QueueItemId::new(), FIRST, false),
                    guidance(QueueItemId::new(), FROM_AGENT, true),
                ],
                delivery: QueueDelivery::Separate,
            },
        );
        let [user, agent] = shown_task_ids(&queue)[..] else {
            panic!("{LISTING_LOST}");
        };
        let before = task_view(&queue, TASK);

        let refused = match change {
            AgentChange::Remove => queue.remove_task_item(TASK, agent),
            AgentChange::BeginEdit => queue.begin_task_edit(TASK, agent).map(drop),
            AgentChange::FinishEdit => queue.finish_task_edit(TASK, agent, EDITED.into()),
            AgentChange::CancelEdit => queue.cancel_task_edit(TASK, agent),
            AgentChange::Promote => queue.promote_task_item(TASK, agent),
            AgentChange::MovePast => queue.move_task_item(TASK, user, false),
        };

        assert_eq!(refused, Err(QueueChangeRefusal::FromAgent));
        assert!(queue.asks().is_empty(), "{AGENT_ASKED}");
        assert_eq!(task_view(&queue, TASK), before, "{AGENT_ASKED}");
    }

    #[test]
    fn host_ids_never_reach_the_tab() {
        let host = [QueueItemId::new(), QueueItemId::new()];
        let queue = guiding(host);
        let shown = shown_task_ids(&queue);
        let added = QueueItemId::new();

        take_tasks(
            &queue,
            2,
            TaskGuidanceListing {
                revision: 2,
                items: vec![
                    guidance(host[1], SECOND, false),
                    guidance(added, FIRST, false),
                ],
                delivery: QueueDelivery::Separate,
            },
        );
        let relisted = shown_task_ids(&queue);
        queue.remove_task_item(TASK, relisted[1]).unwrap();

        assert!(
            shown
                .iter()
                .chain(&relisted)
                .all(|id| !host.contains(id) && *id != added),
            "{HOST_ID_SHOWN}"
        );
        assert_eq!(relisted[0], shown[1], "{IDS_MOVED}");
        assert_eq!(
            task_asked(&queue).2,
            TaskAsk::Remove(added),
            "{ASKED_WRONG}"
        );
    }

    #[test_case(false ; "never_listed")]
    #[test_case(true ; "no_longer_mirrored")]
    fn a_listing_without_task_queues_holds_none(listed_before: bool) {
        let queue = CopiedQueue::default();
        if listed_before {
            take_tasks(
                &queue,
                1,
                guidance_listing(1, [QueueItemId::new(), QueueItemId::new()]),
            );
        }
        let shown = shown_task_ids(&queue);

        queue.install(queue.read_listing(), listing(2, Vec::new()), None);

        assert!(!queue.holds_task(TASK), "{HELD_UNLISTED}");
        assert_eq!(queue.task_listing(TASK), None, "{HELD_UNLISTED}");
        let removed = shown.first().map_or(Err(QueueChangeRefusal::Gone), |id| {
            queue.remove_task_item(TASK, *id)
        });
        assert_eq!(removed, Err(QueueChangeRefusal::Gone));
        assert_eq!(
            queue.toggle_task_delivery(TASK),
            Err(QueueChangeRefusal::Gone)
        );
        assert!(queue.asks().is_empty(), "{HELD_UNLISTED}");
    }

    #[test]
    fn a_snapshot_listing_drops_tasks_it_no_longer_lists() {
        let host = [QueueItemId::new(), QueueItemId::new()];
        let other = guidance_listing(1, [QueueItemId::new(), QueueItemId::new()]);
        let queue = CopiedQueue::default();
        queue.install(
            queue.read_listing(),
            listing(1, Vec::new()),
            tasks(&[
                (TASK, guidance_listing(1, host)),
                (OTHER_TASK, other.clone()),
            ]),
        );
        let before = task_view(&queue, TASK);
        queue
            .remove_task_item(TASK, shown_task_ids(&queue)[0])
            .unwrap();
        task_asked(&queue);

        queue.install(
            queue.read_listing(),
            listing(2, Vec::new()),
            tasks(&[(OTHER_TASK, other.clone())]),
        );
        let dropped = (queue.holds_task(TASK), task_view(&queue, TASK));
        queue.install(
            queue.read_listing(),
            listing(3, Vec::new()),
            tasks(&[(TASK, guidance_listing(3, host)), (OTHER_TASK, other)]),
        );

        assert_eq!(dropped, (false, None), "{HELD_UNLISTED}");
        assert!(queue.holds_task(OTHER_TASK), "{HELD_UNLISTED}");
        assert_eq!(task_view(&queue, TASK), before, "{OVERLAID}");
    }
}
