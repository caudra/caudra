use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use flume::Receiver;

use crate::background::GuidanceAttachments;
use crate::headless::Broadcast;
use crate::{
    AgentEvent, AgentInput, Envelope, GuidanceOrigin, QueueItemId, Replacement, SteeringQueue,
    SteeringQueueEntry,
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
    tasks: Mutex<HashMap<String, Held>>,
    end: GuidanceEnd,
    changes: Broadcast<TaskGuidanceChange>,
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

impl Held {
    fn observed_under(&self, call: &str) -> bool {
        matches!(&self.opener, Opener::Observed { parent_tool_use_id } if parent_tool_use_id == call)
    }
}

type Tasks<'a> = MutexGuard<'a, HashMap<String, Held>>;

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

    pub fn listing(&self, task_id: &str) -> Option<TaskGuidanceListing> {
        Some(listing(&self.lock().get(task_id)?.queue))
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
        if tasks.get(task_id).is_some_and(|held| {
            held.queue.same(queue) || matches!(held.opener, Opener::Runtime) && observed.is_some()
        }) || queue.is_closed()
        {
            return;
        }
        let opener = match observed {
            None => Opener::Runtime,
            Some(parent_tool_use_id) => Opener::Observed {
                parent_tool_use_id: parent_tool_use_id.to_owned(),
            },
        };
        let previous = tasks.insert(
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
    pub(crate) fn guide(
        &self,
        task_id: &str,
        input: AgentInput,
        interrupt: bool,
    ) -> Option<Replacement> {
        let mut tasks = self.lock();
        let queue = tasks.get(task_id)?.queue.clone();
        if queue.is_closed() {
            self.settle(&mut tasks, task_id);
            return None;
        }
        let sent = queue.send(GuidanceOrigin::User, input, interrupt);
        self.publish(&tasks, change(task_id, &queue, Vec::new()));
        Some(sent)
    }

    /// Ends `task_id` when `queue` is still the one it holds, settling what waits as the end
    /// rule says.
    pub(crate) fn end(&self, task_id: &str, queue: &SteeringQueue) {
        let mut tasks = self.lock();
        if tasks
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
            if tasks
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
        let Some(Held { queue, .. }) = tasks.remove(task_id) else {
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

fn listing(queue: &SteeringQueue) -> TaskGuidanceListing {
    let revision = queue.revision().get();
    TaskGuidanceListing {
        revision,
        items: queue.entries(),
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
