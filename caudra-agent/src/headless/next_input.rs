use caudra_storage::id::MessageId;

use super::TransitionRequest;
use crate::restart::is_resume_nudge;
use crate::session::control::QueueItem;
use crate::session::queue::QueueReceiver;
use crate::session::session_queue::SessionQueue;
use crate::{
    AgentEvent, AgentInput, AgentMode, EventSender, PromptAdmission, QueueConsumedItem, QueueItemId,
};

/// What the session loop handles next.
pub(super) enum NextInput {
    Prompt(QueuedPrompts),
    Compact {
        id: QueueItemId,
        message_id: Option<MessageId>,
        /// The run its client queued it under.
        queued_run: u64,
    },
    /// Every host let go of the session, and nothing it can claim waits.
    Closed,
    Transition(TransitionRequest),
    Stop,
    /// A controller lifted its pause or its turn hold, so what waits on it is weighed again.
    PauseLifted,
    /// A save that failed after a delivery is due another try.
    RetrySave,
    Background,
    Workflow,
    /// A notification asked the session to wake.
    Mailbox,
    /// A peer message or consumer-group work waits for a turn.
    Peer,
    /// The turn a restart cut off, picked back up.
    Resume,
    /// The first run of a goal set while the session was busy, which the queue starts as the
    /// prompt it would have been had the session been idle.
    GoalKickoff,
    GoalCheckin,
    Implement,
    Automation,
    /// A settled session's selection, put in force without a turn.
    Adopt(Box<AgentInput>),
    /// The work a move into plan waited on finished.
    PlanSettled,
}

impl NextInput {
    /// Whether the session starts this run on its own, with no prompt behind it.
    pub(super) fn is_automatic(&self) -> bool {
        matches!(
            self,
            Self::Background
                | Self::Workflow
                | Self::Mailbox
                | Self::Peer
                | Self::Resume
                | Self::GoalCheckin
                | Self::Implement
                | Self::Automation
        )
    }

    /// Whether the run stays on the route already in force. Implementing a
    /// plan leaves the planning route behind for a freshly selected one, and
    /// a front end's resume carries on in the cut-off turn's route as the
    /// session's own does.
    pub(super) fn keeps_route(&self) -> bool {
        match self {
            Self::Prompt(prompts) => prompts.resume_cut_off_work(),
            Self::Implement => false,
            _ => self.is_automatic(),
        }
    }

    /// Whether this may become a run, under the next run id.
    pub(super) fn starts_run(&self) -> bool {
        !matches!(
            self,
            Self::Stop
                | Self::Closed
                | Self::Transition(_)
                | Self::RetrySave
                | Self::PauseLifted
                | Self::GoalKickoff
                | Self::Adopt(_)
                | Self::PlanSettled
        )
    }

    /// The newest item the queue handed over for this, `None` when it handed over nothing.
    pub(super) fn newest_item(&self) -> Option<QueueItemId> {
        match self {
            Self::Prompt(prompts) => prompts.taken.iter().map(|(id, _)| *id).max(),
            Self::Compact { id, .. } => Some(*id),
            _ => None,
        }
    }

    /// The run id the client queued what the session claimed under: the last prompt's, when
    /// one run takes several.
    fn queued_run(&self) -> Option<u64> {
        match self {
            Self::Prompt(prompts) => Some(prompts.queued_run),
            Self::Compact { queued_run, .. } => Some(*queued_run),
            _ => None,
        }
    }

    /// What the queue let the session take: a compaction alone, or prompts
    /// one run takes in order. A prompt its client already shows runs unannounced when claimed
    /// alone, and never joins a batch.
    fn claimed(claimed: Vec<(QueueItemId, QueueItem)>) -> Self {
        let alone = claimed.len() == 1;
        let mut prompts = QueuedPrompts::default();
        for (id, item) in claimed {
            match item {
                QueueItem::Compact {
                    message_id, run_id, ..
                } => {
                    return Self::Compact {
                        id,
                        message_id,
                        queued_run: run_id,
                    };
                }
                QueueItem::Message {
                    text,
                    input,
                    admission,
                    run_id,
                    displayed,
                    ..
                } => {
                    prompts.taken.push((id, input.message_id));
                    prompts.queued_run = run_id;
                    prompts.interrupting |= admission == PromptAdmission::Interrupt;
                    if displayed && !alone {
                        continue;
                    }
                    if !displayed {
                        prompts.consumed.push(QueueConsumedItem {
                            id,
                            message_id: input.message_id,
                            text,
                            images: input.images.clone(),
                        });
                    }
                    prompts.inputs.push(*input);
                }
            }
        }
        Self::Prompt(prompts)
    }
}

/// Prompts claimed together, which one run takes in order.
#[derive(Default)]
pub(super) struct QueuedPrompts {
    inputs: Vec<AgentInput>,
    consumed: Vec<QueueConsumedItem>,
    /// Every item the queue handed over, those its clients already show included.
    pub(super) taken: Vec<(QueueItemId, Option<MessageId>)>,
    /// An interrupt took the place of the run before it.
    pub(super) interrupting: bool,
    queued_run: u64,
}

impl QueuedPrompts {
    /// The mode the prompts were stamped with, one for all of them.
    pub(super) fn mode(&self) -> Option<&AgentMode> {
        self.inputs.first().map(|input| &input.mode)
    }

    /// Whether every prompt carries the reminder of what a restart cut off, as a front end's
    /// resume does.
    fn resume_cut_off_work(&self) -> bool {
        !self.inputs.is_empty()
            && self.inputs.iter().all(|input| {
                input
                    .preamble
                    .iter()
                    .any(|message| message.first_text_content().is_some_and(is_resume_nudge))
            })
    }

    /// Tells the session's hosts the run took these prompts.
    pub(super) fn announce(self, event_tx: &EventSender) -> Vec<AgentInput> {
        if self.consumed.is_empty() {
            return self.inputs;
        }
        let event = match <[QueueConsumedItem; 1]>::try_from(self.consumed) {
            Ok(
                [
                    QueueConsumedItem {
                        id,
                        message_id,
                        text,
                        images,
                    },
                ],
            ) => AgentEvent::QueueItemConsumed {
                id,
                message_id,
                text,
                images,
                replaced: false,
            },
            Err(items) => AgentEvent::QueueBatchConsumed { items },
        };
        let _ = event_tx.send(event);
        self.inputs
    }
}

/// A run as the queue sees it, from its start until it ends, whatever ends it.
pub(super) struct QueuedRun<'a> {
    queue: &'a QueueReceiver,
    generation: u64,
    /// The tag its prompts waited under, which the interrupts its client queues behind it
    /// count from; [`Self::generation`] when no prompt started it.
    queued_as: u64,
    /// Whether the run failed while a controller gated the session's turns, which pauses the
    /// queue as the run ends.
    failed: bool,
}

impl<'a> QueuedRun<'a> {
    /// `next` started under `generation`.
    pub(super) fn start(queue: &'a QueueReceiver, next: &NextInput, generation: u64) -> Self {
        Self {
            queue,
            generation,
            queued_as: next.queued_run().unwrap_or(generation),
            failed: false,
        }
    }

    /// Steers queued in `mode` reach the run at its boundaries from now on.
    pub(super) fn steer_in(&self, mode: AgentMode) {
        self.queue.begin_run(self.generation, mode);
    }

    /// Only a controller that gates the session's turns lifts the pause a failure leaves, by
    /// clearing the queue once it saw the error, so the queue pauses only while one does.
    pub(super) fn fail(&mut self, session_queue: &SessionQueue) {
        self.failed = session_queue.turn_gated();
    }
}

impl Drop for QueuedRun<'_> {
    /// Pauses the queue after a failure that paused it, unless an interrupt queued after the
    /// run waits.
    fn drop(&mut self) {
        self.queue.finish_run(self.queued_as, self.failed);
    }
}

/// Waits for what the queue lets the session start next, for a controller to lift its pause,
/// its turn hold or its hold on runs nobody prompted, to reply on an implement or stop deciding
/// them, for a removal to begin or end its hold,
/// or for every host to let go of the session while nothing it can claim waits. It claims
/// nothing queued below `floor`, and calls `unclaimed` when a `floor` it got found nothing.
/// While `gate_closed`, it claims no gated prompt in plan and no queued prompt behind one at the
/// front.
/// Once the queue is fenced for a stop it claims nothing at all, so what waits stays queued.
#[allow(clippy::too_many_arguments)]
pub(super) async fn next_claim(
    queue: &QueueReceiver,
    session_queue: &SessionQueue,
    closed: &flume::Receiver<()>,
    paused: impl Fn() -> bool,
    automatic_held: impl Fn() -> bool,
    gate_closed: impl Fn() -> bool,
    floor: impl Fn() -> Option<u64>,
    unclaimed: impl Fn(),
) -> NextInput {
    let held = || paused() || session_queue.turn_held();
    let held_before = (held(), automatic_held());
    let vacate_steps = session_queue.vacate_steps();
    let implement_steps = session_queue.implement_steps();
    let gate_releases = session_queue.gate_releases();
    loop {
        if session_queue.stopping() {
            return NextInput::Closed;
        }
        if let Some(input) = queue.claim_adoption() {
            return NextInput::Adopt(Box::new(input));
        }
        if let Some(floor) = floor() {
            let claimed = queue.claim_idle_gated(floor, gate_closed());
            if !claimed.is_empty() {
                session_queue.hold_gated_turn(queue);
                return NextInput::claimed(claimed);
            }
            unclaimed();
        }
        if closed.is_disconnected() {
            return NextInput::Closed;
        }
        if (held_before.0 && !held())
            || (held_before.1 && !automatic_held())
            || session_queue.vacate_steps() != vacate_steps
            || session_queue.implement_steps() != implement_steps
            || session_queue.gate_releases() != gate_releases
        {
            return NextInput::PauseLifted;
        }
        futures_lite::future::or(
            async {
                if queue.recv_notify().await.is_err() {
                    futures_lite::future::pending::<()>().await;
                }
            },
            async {
                let _ = closed.recv_async().await;
            },
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::control::{QueueControl, Transition};
    use crate::session::queue::queue;
    use caudra_storage::id::ControllerId;

    use std::path::PathBuf;
    use std::pin::pin;
    use std::sync::Arc;

    use futures_lite::future::{block_on, poll_once};
    use test_case::test_case;

    use crate::PermissionsConfig;
    use crate::headless::test_support::{PROMPT, SECOND_PROMPT, displayed, prompt};
    use crate::session::control::{ClientImplement, ControlReply, WorkspaceRebindTarget};

    fn rewind_request() -> TransitionRequest {
        TransitionRequest::Rewind {
            message: None,
            response: flume::unbounded().0,
        }
    }

    #[test_case(NextInput::Background, true, true ; "background_work_keeps_the_route")]
    #[test_case(NextInput::Workflow, true, true ; "a_workflow_keeps_the_route")]
    #[test_case(NextInput::Mailbox, true, true ; "a_mailbox_wake_keeps_the_route")]
    #[test_case(NextInput::Peer, true, true ; "a_peer_wake_keeps_the_route")]
    #[test_case(NextInput::Resume, true, true ; "a_resume_keeps_the_route")]
    #[test_case(NextInput::RetrySave, false, false ; "a_save_retry_is_not_a_continuation")]
    #[test_case(NextInput::GoalCheckin, true, true ; "a_goal_checkin_keeps_the_route")]
    #[test_case(NextInput::Automation, true, true ; "an_automation_keeps_the_route")]
    #[test_case(NextInput::Implement, true, false ; "implementing_a_plan_picks_a_fresh_route")]
    #[test_case(NextInput::Prompt(QueuedPrompts::default()), false, false ; "a_prompt_picks_a_fresh_route")]
    #[test_case(NextInput::Compact { id: QueueItemId::new(), message_id: None, queued_run: 0 }, false, false ; "a_compaction_is_not_a_continuation")]
    #[test_case(NextInput::Transition(rewind_request()), false, false ; "a_rewind_is_not_a_continuation")]
    #[test_case(NextInput::Transition(TransitionRequest::Apply { transition: Transition::Rebind(Box::new(WorkspaceRebindTarget::Local { cwd: PathBuf::new(), permissions: PermissionsConfig::default() })), reply: ControlReply::ignored() }), false, false ; "a_workspace_change_is_not_a_continuation")]
    #[test_case(NextInput::Stop, false, false ; "a_stop_is_not_a_continuation")]
    #[test_case(NextInput::PauseLifted, false, false ; "a_lifted_pause_is_not_a_continuation")]
    fn only_automatic_continuations_keep_the_route_in_force(
        next: NextInput,
        automatic: bool,
        keeps_route: bool,
    ) {
        assert_eq!(next.is_automatic(), automatic);
        assert_eq!(next.keeps_route(), keeps_route);
    }

    const INTERRUPT_MISCOUNTED: &str =
        "a failed run counts the interrupts behind it from the run id its client queued it under";

    const CLIENT_QUEUED_RUN: u64 = 5;

    /// The generation a runtime that numbers no client's runs starts in.
    const FIRST_GENERATION: u64 = 0;

    #[test_case(0, false ; "an_interrupt_queued_under_the_run_waits_for_the_client")]
    #[test_case(1, true ; "an_interrupt_queued_after_it_runs_next")]
    fn a_failed_run_counts_interrupts_from_the_id_its_client_queued_it_under(
        behind: u64,
        proceeds: bool,
    ) {
        let (sender, receiver) = queue();
        sender.push(QueueItem::prepared(
            prompt(SECOND_PROMPT),
            CLIENT_QUEUED_RUN + behind,
            PromptAdmission::Interrupt,
            None,
        ));
        let next = NextInput::Prompt(QueuedPrompts {
            queued_run: CLIENT_QUEUED_RUN,
            ..QueuedPrompts::default()
        });
        let mut run = QueuedRun::start(&receiver, &next, FIRST_GENERATION);
        run.failed = true;
        drop(run);

        assert_eq!(
            !receiver.claim_idle(FIRST_GENERATION).is_empty(),
            proceeds,
            "{INTERRUPT_MISCOUNTED}"
        );
    }

    const DISPLAYED_UNBATCHED: &str = "a prompt its client already shows never joins a batch";

    #[test]
    fn a_batch_leaves_out_a_prompt_its_client_already_shows() {
        let claimed = NextInput::claimed(vec![
            (QueueItemId::new(), displayed(prompt(PROMPT), 1)),
            (
                QueueItemId::new(),
                QueueItem::prepared(prompt(SECOND_PROMPT), 1, PromptAdmission::Queue, None),
            ),
        ]);

        let NextInput::Prompt(prompts) = claimed else {
            panic!("{DISPLAYED_UNBATCHED}");
        };
        let messages: Vec<_> = prompts
            .inputs
            .iter()
            .map(|input| input.message.as_str())
            .collect();
        assert_eq!(messages, [SECOND_PROMPT], "{DISPLAYED_UNBATCHED}");
        assert_eq!(prompts.consumed.len(), 1, "{DISPLAYED_UNBATCHED}");
    }

    const IMPLEMENT_UNWOKEN: &str =
        "a controller's reply on an implement, or its letting go, wakes the session waiting on it";

    #[test_case(true; "a_reply")]
    #[test_case(false; "letting_go")]
    fn an_implement_decision_wakes_the_waiting_session(replies: bool) {
        let (sender, receiver) = queue();
        let session_queue = SessionQueue::new(sender, Arc::default(), Arc::new(|| None));
        let controller = ControllerId::generate();
        session_queue.decides_implement(controller, true);
        let (_open, closed) = flume::bounded::<()>(1);
        let mut waiting = pin!(next_claim(
            &receiver,
            &session_queue,
            &closed,
            || false,
            || false,
            || false,
            || None,
            || {},
        ));
        let parked = block_on(poll_once(&mut waiting)).is_none();
        if replies {
            session_queue.decide_implement(
                controller,
                ClientImplement {
                    chosen_by: 0,
                    opening: None,
                },
            );
        } else {
            session_queue.decides_implement(controller, false);
        }

        assert!(parked, "{IMPLEMENT_UNWOKEN}");
        assert!(
            matches!(
                block_on(poll_once(&mut waiting)),
                Some(NextInput::PauseLifted)
            ),
            "{IMPLEMENT_UNWOKEN}"
        );
    }

    const LATE_HOLD_UNWOKEN: &str = "a hold a controller set after the pick began and then let \
        go must have the pick look again, since a wake it judged held waits on nothing else";

    fn hold_and_release_automatic_runs(queue: &SessionQueue, controller: ControllerId) {
        queue.allow_automatic_runs(controller, false, None);
        queue.allow_automatic_runs(controller, true, None);
    }

    fn hold_and_release_the_next_turn(queue: &SessionQueue, controller: ControllerId) {
        queue.allow_next_turn(controller, false);
        queue.allow_next_turn(controller, true);
    }

    #[test_case(hold_and_release_automatic_runs; "automatic_runs")]
    #[test_case(hold_and_release_the_next_turn; "the_next_turn")]
    fn a_hold_set_and_lifted_after_the_pick_began_has_it_look_again(
        hold_and_release: fn(&SessionQueue, ControllerId),
    ) {
        let (sender, receiver) = queue();
        let session_queue = SessionQueue::new(sender, Arc::default(), Arc::new(|| None));
        let controller = ControllerId::generate();
        session_queue.allow_automatic_runs(controller, true, None);
        session_queue.allow_next_turn(controller, true);
        let (_open, closed) = flume::bounded::<()>(1);
        let mut waiting = pin!(next_claim(
            &receiver,
            &session_queue,
            &closed,
            || false,
            || session_queue.automatic_held(),
            || false,
            || None,
            || {},
        ));
        let parked = block_on(poll_once(&mut waiting)).is_none();

        hold_and_release(&session_queue, controller);

        assert!(parked, "{LATE_HOLD_UNWOKEN}");
        assert!(
            matches!(
                block_on(poll_once(&mut waiting)),
                Some(NextInput::PauseLifted)
            ),
            "{LATE_HOLD_UNWOKEN}"
        );
    }

    const STARTED_WHILE_STOPPING: &str =
        "a session fenced for a stop must start nothing it holds and keep it queued";

    /// A host stopping the session fences its queue before the cancel that ends the running
    /// turn, so the claim after that turn finds the session closing with the prompt still
    /// waiting, while every host still holds it open.
    #[test]
    fn a_queue_fenced_for_a_stop_is_closed_with_its_prompt_still_waiting() {
        let (sender, receiver) = queue();
        let session_queue = SessionQueue::new(sender, Arc::default(), Arc::new(|| None));
        session_queue
            .submit(prompt(PROMPT), PromptAdmission::Queue, None)
            .unwrap();
        session_queue.fence_for_stop();
        let (_open, closed) = flume::bounded::<()>(1);

        let next = block_on(next_claim(
            &receiver,
            &session_queue,
            &closed,
            || false,
            || false,
            || false,
            || Some(FIRST_GENERATION),
            || {},
        ));

        assert!(
            matches!(next, NextInput::Closed),
            "{STARTED_WHILE_STOPPING}"
        );
        let waiting: Vec<_> = session_queue
            .entries()
            .into_iter()
            .map(|entry| entry.summary)
            .collect();
        assert_eq!(waiting, [PROMPT], "{STARTED_WHILE_STOPPING}");
    }
}
