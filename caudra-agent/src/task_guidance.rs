use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use flume::Receiver;

use crate::background::GuidanceAttachments;
use crate::headless::Broadcast;
use crate::{
    AgentEvent, AgentInput, Envelope, GuidanceOrigin, QueueChangeRefusal, QueueDelivery,
    QueueItemId, QueueRevision, Replacement, SteeringQueue, SteeringQueueEntry,
};

/// What becomes of a user's guidance a task never read once the task ends.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum GuidanceEnd {
    /// It goes back to the agent with the task's result.
    #[default]
    HandBack,
    /// It comes off the task and its change says so. The agent's own still goes back.
    Withdraw,
}

impl GuidanceEnd {
    /// Whether guidance from `origin` the task never read goes back to the agent with its result.
    pub(crate) fn hands_back(self, origin: GuidanceOrigin) -> bool {
        self == Self::HandBack || origin == GuidanceOrigin::Agent
    }
}

/// What waits for one task, under the revision read before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskGuidanceListing {
    pub revision: u64,
    pub items: Vec<SteeringQueueEntry>,
    pub delivery: QueueDelivery,
}

/// A user's guidance taken off a task that ended without reading it.
#[derive(Clone)]
pub struct WithdrawnGuidance {
    pub id: QueueItemId,
    pub text: String,
    pub attachments: GuidanceAttachments,
}

#[derive(Clone)]
pub struct TaskGuidanceChange {
    pub task_id: String,
    pub listing: TaskGuidanceListing,
    pub withdrawn: Vec<WithdrawnGuidance>,
}

/// The steering queue each running task's guidance reaches, by task id, so guidance follows
/// a task across its invocations and its end settles what it never read.
///
/// Its lock comes after the background state's and before a queue's and the change broadcast's.
/// A change is published under it, so they arrive in the order their revisions moved.
#[derive(Clone, Default)]
pub struct TaskGuidance(Arc<Inner>);

#[derive(Default)]
struct Inner {
    tasks: Mutex<Registry>,
    end: GuidanceEnd,
    changes: Broadcast<TaskGuidanceChange>,
}

#[derive(Default)]
struct Registry {
    held: HashMap<String, Held>,
    /// The tool calls whose invocation closed, so a late event of one never reopens its queue.
    /// It grows by one id per closed invocation for the session's life, which is accepted.
    closed: HashSet<String>,
}

struct Held {
    queue: SteeringQueue,
    opener: Opener,
}

enum Opener {
    /// The background runtime, which alone ends it.
    Runtime,
    /// A live subagent's events, under the tool call that runs that invocation.
    Observed { parent_tool_use_id: String },
}

impl Registry {
    /// The queue `task_id` holds while its task still reads it.
    fn read(&self, task_id: &str) -> Option<&SteeringQueue> {
        self.held
            .get(task_id)
            .map(|held| &held.queue)
            .filter(|queue| !queue.is_closed())
    }
}

impl Held {
    fn observed_under(&self, call: &str) -> bool {
        matches!(&self.opener, Opener::Observed { parent_tool_use_id } if parent_tool_use_id == call)
    }
}

type Tasks<'a> = MutexGuard<'a, Registry>;

impl TaskGuidance {
    pub fn new(end: GuidanceEnd) -> Self {
        Self(Arc::new(Inner {
            end,
            ..Inner::default()
        }))
    }

    pub(crate) fn end_rule(&self) -> GuidanceEnd {
        self.0.end
    }

    pub fn changes(&self) -> Receiver<TaskGuidanceChange> {
        self.0.changes.subscribe()
    }

    /// What waits for `task_id`, `None` unless it holds a queue its task still reads.
    pub fn listing(&self, task_id: &str) -> Option<TaskGuidanceListing> {
        self.lock().read(task_id).map(listing)
    }

    /// What waits for every task holding a queue its task still reads, by task id.
    pub fn listings(&self) -> Vec<(String, TaskGuidanceListing)> {
        let tasks = self.lock();
        let mut listings: Vec<_> = tasks
            .held
            .keys()
            .filter_map(|task_id| Some((task_id.clone(), listing(tasks.read(task_id)?))))
            .collect();
        listings.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        listings
    }

    /// The revisions of the queues [`Self::listings`] lists, which move on a claim too.
    pub fn revisions(&self) -> Vec<QueueRevision> {
        let tasks = self.lock();
        tasks
            .held
            .keys()
            .filter_map(|task_id| Some(tasks.read(task_id)?.revision()))
            .collect()
    }

    /// Makes `queue`, read by a task the background runtime admitted, the one `task_id`'s
    /// guidance reaches.
    pub(crate) fn open(&self, task_id: &str, queue: &SteeringQueue) {
        self.hold(task_id, queue, None);
    }

    /// Makes `queue` the one `task_id`'s guidance reaches, opened by the runtime or, with
    /// `observed`, by the events of the invocation that tool call runs. Under
    /// [`GuidanceEnd::Withdraw`] what still waits on the queue it held moves onto `queue`. A
    /// queue nobody reads any more is never opened, and an observed queue never displaces the
    /// runtime's.
    fn hold(&self, task_id: &str, queue: &SteeringQueue, observed: Option<&str>) {
        let mut tasks = self.lock();
        if tasks.held.get(task_id).is_some_and(|held| {
            held.queue.same(queue) || matches!(held.opener, Opener::Runtime) && observed.is_some()
        }) || queue.is_closed()
            || observed.is_some_and(|call| tasks.closed.contains(call))
        {
            return;
        }
        let opener = match observed {
            None => Opener::Runtime,
            Some(parent_tool_use_id) => Opener::Observed {
                parent_tool_use_id: parent_tool_use_id.to_owned(),
            },
        };
        let previous = tasks.held.insert(
            task_id.to_owned(),
            Held {
                queue: queue.clone(),
                opener,
            },
        );
        if self.0.end == GuidanceEnd::Withdraw
            && let Some(previous) = previous
        {
            previous.queue.carry_into(queue);
        }
        self.publish(&tasks, change(task_id, queue, Vec::new()));
    }

    /// Sends `input` from `origin` onto `queue`, `task_id`'s.
    pub(crate) fn send(
        &self,
        task_id: &str,
        queue: &SteeringQueue,
        origin: GuidanceOrigin,
        input: AgentInput,
        interrupt: bool,
    ) -> Replacement {
        let tasks = self.lock();
        let sent = queue.send(origin, input, interrupt);
        self.publish(&tasks, change(task_id, queue, Vec::new()));
        sent
    }

    /// Sends a user's `input` to the queue `task_id` holds open, `None` when it holds none. A
    /// held queue nobody reads any more counts as none, and its task ends.
    pub fn guide(&self, task_id: &str, input: AgentInput, interrupt: bool) -> Option<Replacement> {
        self.guide_from(task_id, GuidanceOrigin::User, input, interrupt)
    }

    /// Sends `input` as the agent's own guidance, as a test of a front end stages it.
    #[cfg(debug_assertions)]
    pub fn guide_as_agent(
        &self,
        task_id: &str,
        input: AgentInput,
        interrupt: bool,
    ) -> Option<Replacement> {
        self.guide_from(task_id, GuidanceOrigin::Agent, input, interrupt)
    }

    /// Follows `envelope` as the session's run loop does, as a test of a front end stages it.
    #[cfg(debug_assertions)]
    pub fn observe_as_session(&self, envelope: &Envelope) {
        self.observe(envelope);
    }

    fn guide_from(
        &self,
        task_id: &str,
        origin: GuidanceOrigin,
        input: AgentInput,
        interrupt: bool,
    ) -> Option<Replacement> {
        let mut tasks = self.lock();
        let queue = tasks.held.get(task_id)?.queue.clone();
        if queue.is_closed() {
            self.settle(&mut tasks, task_id);
            return None;
        }
        let sent = queue.send(origin, input, interrupt);
        self.publish(&tasks, change(task_id, &queue, Vec::new()));
        Some(sent)
    }

    /// Whether `task_id` holds a queue its task still reads.
    pub fn holds(&self, task_id: &str) -> bool {
        self.lock().read(task_id).is_some()
    }

    /// Takes a user's waiting `id` off `task_id`'s queue.
    pub fn remove(&self, task_id: &str, id: QueueItemId) -> Result<AgentInput, QueueChangeRefusal> {
        self.change_item(task_id, id, |queue| {
            queue.remove(id).ok_or(QueueChangeRefusal::Gone)
        })
    }

    /// Starts editing a user's waiting `id`, answering its text.
    pub fn begin_edit(&self, task_id: &str, id: QueueItemId) -> Result<String, QueueChangeRefusal> {
        self.change_item(task_id, id, |queue| {
            queue.begin_edit(id).ok_or(QueueChangeRefusal::BeingEdited)
        })
    }

    /// Lands the edit of `id` on the queue `task_id` holds now, which may be a later
    /// invocation's than the one the edit began on.
    pub fn finish_edit(
        &self,
        task_id: &str,
        id: QueueItemId,
        text: String,
    ) -> Result<(), QueueChangeRefusal> {
        self.change_item(task_id, id, |queue| {
            applied(queue.finish_edit(id, text), QueueChangeRefusal::Gone)
        })
    }

    pub fn cancel_edit(&self, task_id: &str, id: QueueItemId) -> Result<(), QueueChangeRefusal> {
        self.change_item(task_id, id, |queue| {
            applied(queue.cancel_edit(id), QueueChangeRefusal::Gone)
        })
    }

    /// Moves a user's waiting `id` one place up, or down, within its lane, never past guidance
    /// the agent sent.
    pub fn move_item(
        &self,
        task_id: &str,
        id: QueueItemId,
        up: bool,
    ) -> Result<(), QueueChangeRefusal> {
        self.change_item(task_id, id, |queue| {
            if lane_neighbour(&queue.entries(), id, up).is_some_and(|entry| entry.from_agent) {
                return Err(QueueChangeRefusal::FromAgent);
            }
            let moved = if up {
                queue.move_up(id)
            } else {
                queue.move_down(id)
            };
            applied(moved, QueueChangeRefusal::OtherLane)
        })
    }

    /// Makes a user's waiting `id` the task's replacement, answering the replacement it dropped.
    pub fn promote(
        &self,
        task_id: &str,
        id: QueueItemId,
    ) -> Result<Option<QueueItemId>, QueueChangeRefusal> {
        self.change_item(task_id, id, |queue| {
            queue.promote(id).ok_or(QueueChangeRefusal::BeingEdited)
        })
    }

    /// Switches whether `task_id`'s waiting guidance arrives together, answering the delivery
    /// now in force.
    pub fn toggle_delivery(&self, task_id: &str) -> Result<QueueDelivery, QueueChangeRefusal> {
        let tasks = self.lock();
        let queue = &tasks
            .held
            .get(task_id)
            .ok_or(QueueChangeRefusal::Gone)?
            .queue;
        let delivery = queue.toggle_delivery();
        self.publish(&tasks, change(task_id, queue, Vec::new()));
        Ok(delivery)
    }

    /// Makes `delivery` the one in force for `task_id`'s waiting guidance, publishing a change
    /// only when it was not already.
    pub fn set_delivery(
        &self,
        task_id: &str,
        delivery: QueueDelivery,
    ) -> Result<(), QueueChangeRefusal> {
        let tasks = self.lock();
        let queue = tasks.read(task_id).ok_or(QueueChangeRefusal::Gone)?;
        if queue.delivery() != delivery {
            queue.set_delivery(delivery);
            self.publish(&tasks, change(task_id, queue, Vec::new()));
        }
        Ok(())
    }

    /// Applies `apply` to a user's waiting `id` on `task_id`'s queue and publishes the change
    /// it made, refusing guidance the agent sent.
    fn change_item<T>(
        &self,
        task_id: &str,
        id: QueueItemId,
        apply: impl FnOnce(&SteeringQueue) -> Result<T, QueueChangeRefusal>,
    ) -> Result<T, QueueChangeRefusal> {
        let tasks = self.lock();
        let queue = &tasks
            .held
            .get(task_id)
            .ok_or(QueueChangeRefusal::Gone)?
            .queue;
        match queue.origin(id) {
            None => return Err(QueueChangeRefusal::Gone),
            Some(GuidanceOrigin::Agent) => return Err(QueueChangeRefusal::FromAgent),
            Some(GuidanceOrigin::User) => {}
        }
        let applied = apply(queue)?;
        self.publish(&tasks, change(task_id, queue, Vec::new()));
        Ok(applied)
    }

    /// Ends `task_id` when `queue` is still the one it holds, settling what waits as the end
    /// rule says.
    pub(crate) fn end(&self, task_id: &str, queue: &SteeringQueue) {
        let mut tasks = self.lock();
        if tasks
            .held
            .get(task_id)
            .is_some_and(|held| held.queue.same(queue))
        {
            self.settle(&mut tasks, task_id);
        }
    }

    /// Follows the live subagents a session's events announce, which no runtime manages. A
    /// closing invocation ends its task only while the queue held is its own, so an invocation
    /// that continues the task before the earlier one's close arrives keeps its queue.
    pub(crate) fn observe(&self, envelope: &Envelope) {
        if let AgentEvent::SubagentHistory {
            task_id,
            parent_tool_use_id: closing,
            ..
        } = &envelope.event
        {
            let mut tasks = self.lock();
            tasks.closed.insert(closing.clone());
            if tasks
                .held
                .get(task_id)
                .is_some_and(|held| held.observed_under(closing))
            {
                self.settle(&mut tasks, task_id);
            }
        } else if let Some(task) = &envelope.subagent
            && let Some(queue) = &task.steer_tx
        {
            self.hold(&task.task_id, queue, Some(&task.parent_tool_use_id));
        }
    }

    /// Removes `task_id`'s queue, withdrawing what a user sent that still waits on it under
    /// [`GuidanceEnd::Withdraw`].
    fn settle(&self, tasks: &mut Tasks<'_>, task_id: &str) {
        let Some(Held { queue, .. }) = tasks.held.remove(task_id) else {
            return;
        };
        let withdrawn = match self.0.end {
            GuidanceEnd::HandBack => Vec::new(),
            GuidanceEnd::Withdraw => queue
                .withdraw(GuidanceOrigin::User)
                .into_iter()
                .map(withdrawn)
                .collect(),
        };
        self.publish(tasks, change(task_id, &queue, withdrawn));
    }

    /// Publishes `change` under the map lock `_tasks` proves held. The broadcast takes only its
    /// own lock and sends on unbounded channels, so it never blocks the map.
    fn publish(&self, _tasks: &Tasks<'_>, change: TaskGuidanceChange) {
        self.0.changes.publish(&change);
    }

    fn lock(&self) -> Tasks<'_> {
        self.0.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn applied(changed: bool, refusal: QueueChangeRefusal) -> Result<(), QueueChangeRefusal> {
    changed.then_some(()).ok_or(refusal)
}

/// The entry `id` would swap places with moving up, or down, within its lane.
pub(crate) fn lane_neighbour(
    entries: &[SteeringQueueEntry],
    id: QueueItemId,
    up: bool,
) -> Option<&SteeringQueueEntry> {
    let index = entries.iter().position(|entry| entry.id == id)?;
    let lane = entries[index].admission;
    let same_lane = |entry: &&SteeringQueueEntry| entry.admission == lane;
    if up {
        entries[..index].iter().rev().find(same_lane)
    } else {
        entries[index + 1..].iter().find(same_lane)
    }
}

fn listing(queue: &SteeringQueue) -> TaskGuidanceListing {
    let revision = queue.revision().get();
    TaskGuidanceListing {
        revision,
        items: queue.entries(),
        delivery: queue.delivery(),
    }
}

fn change(
    task_id: &str,
    queue: &SteeringQueue,
    withdrawn: Vec<WithdrawnGuidance>,
) -> TaskGuidanceChange {
    TaskGuidanceChange {
        task_id: task_id.to_owned(),
        listing: listing(queue),
        withdrawn,
    }
}

fn withdrawn((id, input): (QueueItemId, AgentInput)) -> WithdrawnGuidance {
    WithdrawnGuidance {
        id,
        text: input.message,
        attachments: GuidanceAttachments {
            images: input.images,
            mentions: input.mentions,
            commits: input.commits,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use test_case::test_case;

    use super::*;
    use crate::editable_queue::input;
    use crate::{PromptAdmission, SteeringQueueReceiver, SubagentInfo, steering_queue};

    #[derive(Debug, Clone, Copy)]
    enum PanelChange {
        Remove,
        BeginEdit,
        FinishEdit,
        CancelEdit,
        MoveUp,
        Promote,
        ToggleDelivery,
    }

    impl PanelChange {
        fn apply(self, registry: &TaskGuidance, id: QueueItemId) -> Result<(), QueueChangeRefusal> {
            match self {
                Self::Remove => registry.remove(TASK, id).map(drop),
                Self::BeginEdit => registry.begin_edit(TASK, id).map(drop),
                Self::FinishEdit => registry.finish_edit(TASK, id, EDITED.into()),
                Self::CancelEdit => registry.cancel_edit(TASK, id),
                Self::MoveUp => registry.move_item(TASK, id, true),
                Self::Promote => registry.promote(TASK, id).map(drop),
                Self::ToggleDelivery => registry.toggle_delivery(TASK).map(drop),
            }
        }

        fn edits(self) -> bool {
            matches!(self, Self::FinishEdit | Self::CancelEdit)
        }
    }

    const TASK: &str = "task";
    const FIRST: &str = "first";
    const SECOND: &str = "second";
    const FROM_AGENT: &str = "from the agent";
    const ONE_CHANGE: &str = "an end must tell its withdrawal in one change";
    const STALE_REVISION: &str = "a withdrawal must report the revision after it";
    const NO_QUEUE_HELD: &str = "the task holds a queue";
    const EARLIER_CALL: &str = "earlier call";
    const LATER_CALL: &str = "later call";
    const CONTINUATION_LOST: &str =
        "an earlier invocation's close must leave the queue of the one continuing the task";
    const OUT_OF_ORDER: &str = "changes must arrive in the order their revisions moved";
    const EDITED: &str = "edited";
    const ONE_PANEL_CHANGE: &str = "a panel change must publish exactly one change";
    const REOPENED: &str = "a late event of a closed invocation must not reopen its queue";
    const CLAIM_UNWATCHED: &str = "a claim must move a revision the guidance watch reads";
    const UNHELD: &str = "unheld";
    const PUBLISHERS: usize = 4;
    const SENDS_EACH: usize = 50;

    fn opened(end: GuidanceEnd) -> (TaskGuidance, SteeringQueue, SteeringQueueReceiver) {
        let registry = TaskGuidance::new(end);
        let (queue, receiver) = steering_queue();
        registry.open(TASK, &queue);
        (registry, queue, receiver)
    }

    fn guided(registry: &TaskGuidance, text: &str, interrupt: bool) -> QueueItemId {
        registry
            .guide(TASK, input(text), interrupt)
            .expect(NO_QUEUE_HELD)
            .id
    }

    fn waiting(entries: &[SteeringQueueEntry]) -> Vec<(QueueItemId, PromptAdmission, bool)> {
        entries
            .iter()
            .map(|entry| (entry.id, entry.admission, entry.from_agent))
            .collect()
    }

    fn withdrawn_texts(change: &TaskGuidanceChange) -> Vec<(QueueItemId, &str)> {
        change
            .withdrawn
            .iter()
            .map(|guidance| (guidance.id, guidance.text.as_str()))
            .collect()
    }

    #[test_case(false; "guide")]
    #[test_case(true; "replace")]
    fn ending_a_task_withdraws_every_unread_user_item_in_one_change(interrupt: bool) {
        let (registry, queue, _receiver) = opened(GuidanceEnd::Withdraw);
        let first = guided(&registry, FIRST, false);
        let second = guided(&registry, SECOND, interrupt);
        queue.begin_edit(first);
        let changes = registry.changes();

        registry.end(TASK, &queue);

        let changes = changes.try_iter().collect::<Vec<_>>();
        assert_eq!(changes.len(), 1, "{ONE_CHANGE}");
        assert_eq!(
            withdrawn_texts(&changes[0]),
            [(first, FIRST), (second, SECOND)]
        );
        assert!(queue.entries().is_empty());
        assert_eq!(registry.listing(TASK), None);
    }

    #[test]
    fn ending_a_task_leaves_agent_guidance_queued() {
        let (registry, queue, _receiver) = opened(GuidanceEnd::Withdraw);
        let agent = registry
            .send(
                TASK,
                &queue,
                GuidanceOrigin::Agent,
                input(FROM_AGENT),
                false,
            )
            .id;
        let user = guided(&registry, FIRST, false);
        let changes = registry.changes();

        registry.end(TASK, &queue);

        let change = changes.try_recv().unwrap();
        assert_eq!(withdrawn_texts(&change), [(user, FIRST)]);
        let kept = [(agent, PromptAdmission::Steer, true)];
        assert_eq!(waiting(&change.listing.items), kept);
        assert_eq!(waiting(&queue.entries()), kept);
    }

    #[test]
    fn ending_under_the_hand_back_rule_removes_nothing() {
        let (registry, queue, _receiver) = opened(GuidanceEnd::HandBack);
        let sent = guided(&registry, FIRST, false);
        let changes = registry.changes();

        registry.end(TASK, &queue);

        assert!(changes.try_recv().unwrap().withdrawn.is_empty());
        assert_eq!(
            waiting(&queue.entries()),
            [(sent, PromptAdmission::Steer, false)]
        );
        assert_eq!(registry.listing(TASK), None);
    }

    #[test]
    fn ending_an_earlier_invocation_leaves_the_current_one_alone() {
        let (registry, earlier, _earlier_receiver) = opened(GuidanceEnd::Withdraw);
        let (current, _current_receiver) = steering_queue();
        registry.open(TASK, &current);
        let sent = guided(&registry, FIRST, false);
        let changes = registry.changes();

        registry.end(TASK, &earlier);

        assert!(changes.try_recv().is_err());
        assert_eq!(
            registry
                .listing(TASK)
                .map(|listing| waiting(&listing.items)),
            Some(vec![(sent, PromptAdmission::Steer, false)])
        );
    }

    #[test]
    fn a_new_invocation_takes_waiting_guidance_in_order_keeping_ids() {
        let (registry, earlier, _earlier_receiver) = opened(GuidanceEnd::Withdraw);
        let first = guided(&registry, FIRST, false);
        let second = guided(&registry, SECOND, true);
        let (next, _next_receiver) = steering_queue();

        registry.open(TASK, &next);

        assert!(earlier.entries().is_empty());
        assert_eq!(
            waiting(&next.entries()),
            [
                (first, PromptAdmission::Steer, false),
                (second, PromptAdmission::Interrupt, false)
            ]
        );
    }

    #[test]
    fn a_new_invocation_under_the_hand_back_rule_carries_nothing() {
        let (registry, earlier, _earlier_receiver) = opened(GuidanceEnd::HandBack);
        let sent = guided(&registry, FIRST, false);
        let (next, _next_receiver) = steering_queue();

        registry.open(TASK, &next);

        assert_eq!(
            waiting(&earlier.entries()),
            [(sent, PromptAdmission::Steer, false)]
        );
        assert!(next.entries().is_empty());
    }

    #[test]
    fn a_withdrawal_reports_the_revision_after_it() {
        let (registry, queue, _receiver) = opened(GuidanceEnd::Withdraw);
        guided(&registry, FIRST, false);
        let before = queue.revision().get();
        let changes = registry.changes();

        registry.end(TASK, &queue);

        let revision = changes.try_recv().unwrap().listing.revision;
        assert!(
            revision != before && revision == queue.revision().get(),
            "{STALE_REVISION}"
        );
    }

    /// An event of the live subagent the tool call `call` runs, which reads `queue`.
    fn announced(queue: &SteeringQueue, call: &str) -> Envelope {
        Envelope {
            event: AgentEvent::TextDelta { text: FIRST.into() },
            subagent: Some(SubagentInfo {
                parent_tool_use_id: call.into(),
                task_id: TASK.into(),
                name: TASK.into(),
                prompt: None,
                model: None,
                thinking: None,
                fast: false,
                steer_tx: Some(queue.clone()),
                control: None,
            }),
            run_id: 0,
            task: None,
            workflow: None,
        }
    }

    /// The close of the invocation the tool call `call` ran.
    fn closed(call: &str) -> Envelope {
        Envelope {
            event: AgentEvent::SubagentHistory {
                task_id: TASK.into(),
                parent_tool_use_id: call.into(),
                root_tool_use_id: call.into(),
                name: TASK.into(),
                model: TASK.into(),
                messages: Vec::new(),
                spec: None,
            },
            subagent: None,
            run_id: 0,
            task: None,
            workflow: None,
        }
    }

    fn reaches(registry: &TaskGuidance, queue: &SteeringQueue) -> bool {
        let before = queue.entries().len();
        registry.guide(TASK, input(FIRST), false).is_some() && queue.entries().len() > before
    }

    #[test_case(true; "a_managed_queue_is_held")]
    #[test_case(false; "the_queue_is_no_longer_read")]
    fn an_observed_queue_is_not_opened(managed_held: bool) {
        let registry = TaskGuidance::new(GuidanceEnd::Withdraw);
        let (managed, _managed_receiver) = steering_queue();
        if managed_held {
            registry.open(TASK, &managed);
        }
        let (observed, observed_receiver) = steering_queue();
        if !managed_held {
            drop(observed_receiver);
        }

        registry.observe(&announced(&observed, EARLIER_CALL));

        assert_eq!(
            registry.guide(TASK, input(FIRST), false).is_some(),
            managed_held
        );
        assert!(observed.entries().is_empty());
    }

    #[test_case(false; "observed")]
    #[test_case(true; "managed")]
    fn a_closed_subagent_ends_only_what_no_runtime_manages(managed: bool) {
        let registry = TaskGuidance::new(GuidanceEnd::Withdraw);
        let (queue, _receiver) = steering_queue();
        if managed {
            registry.open(TASK, &queue);
        }
        registry.observe(&announced(&queue, EARLIER_CALL));
        assert!(registry.listing(TASK).is_some());

        registry.observe(&closed(EARLIER_CALL));

        assert_eq!(registry.listing(TASK).is_some(), managed);
    }

    #[test_case(true; "close_arrives_after_the_continuation")]
    #[test_case(false; "close_arrives_first")]
    fn an_earlier_invocations_close_leaves_the_continuations_queue(close_late: bool) {
        let registry = TaskGuidance::new(GuidanceEnd::Withdraw);
        let (earlier, _earlier_receiver) = steering_queue();
        let (continuation, _continuation_receiver) = steering_queue();
        registry.observe(&announced(&earlier, EARLIER_CALL));
        if !close_late {
            registry.observe(&closed(EARLIER_CALL));
        }
        registry.observe(&announced(&continuation, LATER_CALL));

        if close_late {
            registry.observe(&closed(EARLIER_CALL));
        }

        assert!(reaches(&registry, &continuation), "{CONTINUATION_LOST}");
        registry.observe(&closed(LATER_CALL));
        assert_eq!(registry.listing(TASK), None);
    }

    #[test]
    fn a_guide_to_a_queue_nobody_reads_ends_its_task() {
        let registry = TaskGuidance::new(GuidanceEnd::Withdraw);
        let (queue, receiver) = steering_queue();
        registry.observe(&announced(&queue, EARLIER_CALL));
        let unread = guided(&registry, FIRST, false);
        drop(receiver);
        let changes = registry.changes();

        assert_eq!(registry.guide(TASK, input(SECOND), false), None);

        assert_eq!(registry.listing(TASK), None);
        assert_eq!(
            withdrawn_texts(&changes.try_recv().unwrap()),
            [(unread, FIRST)]
        );
        assert!(queue.entries().is_empty());
    }

    #[test_case(PanelChange::Remove; "remove")]
    #[test_case(PanelChange::BeginEdit; "begin_edit")]
    #[test_case(PanelChange::FinishEdit; "finish_edit")]
    #[test_case(PanelChange::CancelEdit; "cancel_edit")]
    #[test_case(PanelChange::MoveUp; "move_up")]
    #[test_case(PanelChange::Promote; "promote")]
    #[test_case(PanelChange::ToggleDelivery; "toggle_delivery")]
    fn each_panel_change_publishes_one_change(panel: PanelChange) {
        let (registry, _queue, _receiver) = opened(GuidanceEnd::Withdraw);
        guided(&registry, FIRST, false);
        let second = guided(&registry, SECOND, false);
        if panel.edits() {
            registry.begin_edit(TASK, second).unwrap();
        }
        let before = registry.listing(TASK);
        let changes = registry.changes();

        panel.apply(&registry, second).unwrap();

        let changes = changes.try_iter().collect::<Vec<_>>();
        assert_eq!(changes.len(), 1, "{ONE_PANEL_CHANGE}");
        assert_eq!(Some(&changes[0].listing), registry.listing(TASK).as_ref());
        assert_ne!(registry.listing(TASK), before);
    }

    #[test_case(PanelChange::Remove; "remove")]
    #[test_case(PanelChange::BeginEdit; "begin_edit")]
    #[test_case(PanelChange::FinishEdit; "finish_edit")]
    #[test_case(PanelChange::CancelEdit; "cancel_edit")]
    #[test_case(PanelChange::MoveUp; "move_up")]
    #[test_case(PanelChange::Promote; "promote")]
    fn a_change_naming_agent_guidance_is_refused(panel: PanelChange) {
        let (registry, queue, _receiver) = opened(GuidanceEnd::Withdraw);
        guided(&registry, FIRST, false);
        let agent = registry
            .send(
                TASK,
                &queue,
                GuidanceOrigin::Agent,
                input(FROM_AGENT),
                false,
            )
            .id;
        let before = registry.listing(TASK);
        let changes = registry.changes();

        assert_eq!(
            panel.apply(&registry, agent),
            Err(QueueChangeRefusal::FromAgent)
        );

        assert!(changes.try_recv().is_err());
        assert_eq!(registry.listing(TASK), before);
    }

    #[test_case(true; "up")]
    #[test_case(false; "down")]
    fn a_move_past_agent_guidance_is_refused(up: bool) {
        let (registry, queue, _receiver) = opened(GuidanceEnd::Withdraw);
        let first = guided(&registry, FIRST, false);
        registry.send(
            TASK,
            &queue,
            GuidanceOrigin::Agent,
            input(FROM_AGENT),
            false,
        );
        let last = guided(&registry, SECOND, false);
        let before = registry.listing(TASK);

        let moved = registry.move_item(TASK, if up { last } else { first }, up);

        assert_eq!(moved, Err(QueueChangeRefusal::FromAgent));
        assert_eq!(registry.listing(TASK), before);
    }

    #[test]
    fn a_closed_queue_is_neither_held_nor_listed() {
        let (registry, _queue, receiver) = opened(GuidanceEnd::Withdraw);
        guided(&registry, FIRST, false);
        assert!(registry.holds(TASK));
        assert!(registry.listing(TASK).is_some());

        drop(receiver);

        assert!(!registry.holds(TASK));
        assert_eq!(registry.listing(TASK), None);
    }

    #[test]
    fn the_listing_carries_the_delivery() {
        let (registry, _queue, _receiver) = opened(GuidanceEnd::Withdraw);
        guided(&registry, FIRST, false);
        let changes = registry.changes();

        let delivery = registry.toggle_delivery(TASK).unwrap();

        assert_eq!(delivery, QueueDelivery::TogetherNextTurn);
        assert_eq!(changes.try_recv().unwrap().listing.delivery, delivery);
        assert_eq!(
            registry.listing(TASK).map(|listing| listing.delivery),
            Some(delivery)
        );
    }

    #[test]
    fn a_claim_moves_the_guidance_watch() {
        let (registry, _queue, receiver) = opened(GuidanceEnd::Withdraw);
        guided(&registry, FIRST, true);
        let watched = registry.revisions();
        let seen: Vec<u64> = watched.iter().map(QueueRevision::get).collect();
        let changes = registry.changes();

        receiver.take_replacement();

        assert!(changes.try_recv().is_err());
        let moved: Vec<u64> = watched.iter().map(QueueRevision::get).collect();
        assert!(
            seen.len() == 1 && moved != seen,
            "{CLAIM_UNWATCHED}: {seen:?} then {moved:?}"
        );
        let listed = registry.listings();
        assert_eq!(listed.len(), 1);
        assert_eq!(
            (listed[0].0.as_str(), listed[0].1.revision),
            (TASK, moved[0])
        );
        assert!(listed[0].1.items.is_empty());
    }

    #[test]
    fn set_delivery_publishes_one_change() {
        let (registry, _queue, _receiver) = opened(GuidanceEnd::Withdraw);
        guided(&registry, FIRST, false);
        let changes = registry.changes();

        for _ in 0..2 {
            registry
                .set_delivery(TASK, QueueDelivery::TogetherNextTurn)
                .unwrap();
        }

        let changes = changes.try_iter().collect::<Vec<_>>();
        assert_eq!(changes.len(), 1, "{ONE_PANEL_CHANGE}");
        assert_eq!(changes[0].listing.delivery, QueueDelivery::TogetherNextTurn);
        assert_eq!(
            registry.set_delivery(UNHELD, QueueDelivery::Separate),
            Err(QueueChangeRefusal::Gone)
        );
    }

    #[test]
    fn a_late_event_of_a_closed_invocation_never_reopens_its_queue() {
        let registry = TaskGuidance::new(GuidanceEnd::Withdraw);
        let (queue, _receiver) = steering_queue();
        registry.observe(&announced(&queue, EARLIER_CALL));
        registry.observe(&closed(EARLIER_CALL));

        registry.observe(&announced(&queue, EARLIER_CALL));

        assert_eq!(registry.listing(TASK), None, "{REOPENED}");
    }

    #[test]
    fn changes_arrive_in_the_order_their_revisions_moved() {
        let (registry, _queue, _receiver) = opened(GuidanceEnd::HandBack);
        let changes = registry.changes();

        thread::scope(|scope| {
            for _ in 0..PUBLISHERS {
                scope.spawn(|| {
                    for _ in 0..SENDS_EACH {
                        guided(&registry, FIRST, false);
                    }
                });
            }
        });

        let revisions = changes
            .try_iter()
            .map(|change| change.listing.revision)
            .collect::<Vec<_>>();
        assert_eq!(revisions.len(), PUBLISHERS * SENDS_EACH);
        assert!(
            revisions.is_sorted_by(|earlier, later| earlier < later),
            "{OUT_OF_ORDER}"
        );
    }
}
