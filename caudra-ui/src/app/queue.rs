//! Queue for messages typed while the agent is busy.

use std::borrow::Cow;
use std::mem;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use async_lock::MutexGuardArc;
use caudra_agent::autopilot::ActionName;
use caudra_agent::headless::{SubmissionRefusal, Submitting};
use caudra_agent::native::{CopiedQueue, QueueAsk, QueueNotice, RefusedTaskAsk};
use caudra_agent::session::control::{
    BEING_REMOVED, ControlError, Controller, EMPTY_PROMPT_ERR, GoalAdmission, GoalRequest,
    PLAN_TARGET_ERR, PlanChoice, QueueControl, QueueEntrySnapshot, QueueLane, QueueReceipt,
    QueueRefusal, QueueRemoval, QueuedMode, SessionCommand, UnsupportedControl,
};
use caudra_agent::session::goal::{self as goal_admission, GOAL_SUBMISSION_ERR};
use caudra_agent::task_guidance::{GuidanceRefusal, TaskGuidance, TaskGuidanceListing};
use caudra_agent::{AgentEvent, AgentInput};
use caudra_agent::{
    PromptAdmission, QueueChangeRefusal, QueueDelivery, QueueItemId, SteeringQueueEntry,
    is_run_failure_marker,
};
use caudra_automation::event::StartedBy;
use caudra_providers::{HistoryItemKind, ImageSource};
use caudra_storage::id::{ControllerId, SessionId};

use super::session_tasks::SessionTasks;
use super::{Action, App, Status};

use caudra_agent::session::session_queue::SessionQueue;

use crate::agent::shared_queue::{PendingPrompt, QueueItem, QueuePanel, QueueSender};
use crate::chat::format_with_images;
use crate::components::input::{InputAction, InputState, Submission};
use crate::components::mode_submission::{ModeSubmissionAction, ModeSubmissionChoice};
use crate::components::queue_actions::QueueLanes;
use crate::components::queue_panel::{QueueEntry, set_movement_flags};
use crate::components::{DisplayMessage, DisplayRole};
use crate::input_document::InputDraft;
use crate::sandbox::NetworkGate;
use crate::theme;

pub(crate) use crate::agent::shared_queue::QueuedMessage;

pub(crate) const ALREADY_SENT_ERR: &str = "Queued message was already sent";
pub(crate) const AGENT_GUIDANCE_ERR: &str = "Only the agent can change guidance it sent";
pub(crate) const NO_QUEUE_ERR: &str = "session cannot queue messages";
pub(crate) const HELD_QUEUE_ERR: &str = "The queue is held";
pub(crate) const REPLACE_BUSY_ERR: &str = "session is already stopping a run";
pub(crate) const CONTINUE_BUSY_ERR: &str = "session is already working";
pub(crate) const CONTINUE_EMPTY_ERR: &str = "nothing to continue";
pub(crate) const CONTINUE_HINT: &str = "/continue resumes the turn";
pub(crate) const PERMISSION_PUBLISH_ERR: &str = "Failed to initialize conversation permissions";
pub(crate) const MODE_DECISION_ERR: &str =
    "Plan submission needs a choice: keep editing, queue in Plan, or stop work and submit in Plan";
const MODE_DECISION_STALE: &str = "Session work changed; submit again to choose how to enter Plan";
pub(crate) const GOAL_SET: &str = "Goal set";
const GOAL_CLEARED: &str = "Goal cleared";
pub(crate) const GOAL_KICKOFF_NOTICE: &str =
    "Goal set. Work on it starts once the current turn and queued messages settle.";
pub(super) const MODE_DECISION_PENDING: &str = "Finish the pending Plan submission choice first";
pub(crate) const REMOTE_PROMPT: &str = "Prompt received";
/// The run an item names before the session queue tags it with the generation it waits under.
pub(crate) const UNTAGGED_RUN: u64 = 0;

/// A waiting prompt taken out of the queue for a controller's takeover.
pub(crate) struct TakenPrompt {
    submission: PromptSubmission,
    admission: PromptAdmission,
    /// The entries that waited ahead of it, which a refused takeover puts it back behind.
    ahead: Vec<QueueItemId>,
}

/// Where a tab finds the guidance waiting for its session's running tasks: the session's own
/// registry in process, or the copy of its host's across a link, whose changes go to the host
/// as asks.
pub(crate) enum TaskQueues<'a> {
    Local(&'a TaskGuidance),
    Copied(&'a CopiedQueue),
}

impl TaskQueues<'_> {
    pub(crate) fn holds(&self, task_id: &str) -> bool {
        match self {
            Self::Local(registry) => registry.holds(task_id),
            Self::Copied(copy) => copy.holds_task(task_id),
        }
    }

    pub(crate) fn listing(&self, task_id: &str) -> Option<TaskGuidanceListing> {
        match self {
            Self::Local(registry) => registry.listing(task_id),
            Self::Copied(copy) => copy.task_listing(task_id),
        }
    }

    fn remove(&self, task_id: &str, id: QueueItemId) -> Result<(), QueueChangeRefusal> {
        match self {
            Self::Local(registry) => registry
                .remove(task_id, id, None)
                .map(drop)
                .map_err(GuidanceRefusal::unfenced),
            Self::Copied(copy) => copy.remove_task_item(task_id, id),
        }
    }

    fn begin_edit(&self, task_id: &str, id: QueueItemId) -> Result<String, QueueChangeRefusal> {
        match self {
            Self::Local(registry) => registry.begin_edit(task_id, id),
            Self::Copied(copy) => copy.begin_task_edit(task_id, id),
        }
    }

    fn finish_edit(
        &self,
        task_id: &str,
        id: QueueItemId,
        text: String,
    ) -> Result<(), QueueChangeRefusal> {
        match self {
            Self::Local(registry) => registry.finish_edit(task_id, id, text),
            Self::Copied(copy) => copy.finish_task_edit(task_id, id, text),
        }
    }

    fn cancel_edit(&self, task_id: &str, id: QueueItemId) -> Result<(), QueueChangeRefusal> {
        match self {
            Self::Local(registry) => registry.cancel_edit(task_id, id),
            Self::Copied(copy) => copy.cancel_task_edit(task_id, id),
        }
    }

    fn move_item(
        &self,
        task_id: &str,
        id: QueueItemId,
        up: bool,
    ) -> Result<(), QueueChangeRefusal> {
        match self {
            Self::Local(registry) => registry
                .move_item(task_id, id, up, None)
                .map_err(GuidanceRefusal::unfenced),
            Self::Copied(copy) => copy.move_task_item(task_id, id, up),
        }
    }

    fn promote(&self, task_id: &str, id: QueueItemId) -> Result<(), QueueChangeRefusal> {
        match self {
            Self::Local(registry) => registry
                .promote(task_id, id, None)
                .map(drop)
                .map_err(GuidanceRefusal::unfenced),
            Self::Copied(copy) => copy.promote_task_item(task_id, id),
        }
    }

    fn toggle_delivery(&self, task_id: &str) -> Result<QueueDelivery, QueueChangeRefusal> {
        match self {
            Self::Local(registry) => registry.toggle_delivery(task_id),
            Self::Copied(copy) => copy.toggle_task_delivery(task_id),
        }
    }
}

/// Where the queue took a prompt, and the lane it went in by, which a Plan choice may have
/// changed from the one asked for.
pub(crate) struct QueuedSubmission {
    pub(crate) receipt: QueueReceipt,
    pub(crate) admission: PromptAdmission,
}

pub(crate) enum SubmitOutcome {
    Started(Vec<SubmissionEffect>),
    Queued(Option<QueuedSubmission>),
    Replacing {
        effects: Vec<SubmissionEffect>,
        id: Option<QueueItemId>,
    },
    NeedsModeDecision(Box<PromptSubmission>),
    Rejected(&'static str),
    RunRefused(String),
}

pub(crate) enum SubmissionEffect {
    SendInput {
        input: Box<AgentInput>,
        controller: Option<Controller>,
    },
    CancelRun {
        run_id: u64,
    },
}

impl From<SubmissionEffect> for Action {
    fn from(effect: SubmissionEffect) -> Self {
        match effect {
            SubmissionEffect::SendInput { input, .. } => Self::SendMessage(input),
            SubmissionEffect::CancelRun { run_id } => Self::CancelAgent { run_id },
        }
    }
}

#[derive(Clone)]
pub(crate) struct PromptSubmission {
    input: Box<AgentInput>,
    prepared: bool,
    text: String,
    paste_ranges: Vec<Range<usize>>,
    goal: Option<String>,
    controller: Option<Controller>,
}

pub(super) struct PendingPlanSubmission {
    submission: PlanSubmissionSource,
    session: SessionId,
    generation: Option<u64>,
}

enum PlanSubmissionSource {
    Draft(Box<PromptSubmission>),
    Queued(QueueItemId),
}

/// A held prompt about to be sent on, and whether its input was drafted now.
struct HeldSubmission {
    submission: PromptSubmission,
    drafted: bool,
}

impl PromptSubmission {
    fn into_queue_item(self, admission: PromptAdmission) -> QueueItem {
        QueueItem::Message {
            image_count: self.input.images.len(),
            text: self.text,
            paste_ranges: self.paste_ranges,
            input: self.input,
            run_id: UNTAGGED_RUN,
            admission,
            displayed: false,
            prepared: self.prepared,
            controller: self.controller,
        }
    }
}

/// Why the session queue refused an item.
fn queue_refusal(error: ControlError) -> &'static str {
    match error {
        ControlError::BeingRemoved => BEING_REMOVED,
        _ => NO_QUEUE_ERR,
    }
}

/// Why a controller's change to a waiting prompt was refused, from what the app tells a person.
fn controller_refusal(error: &str) -> ControlError {
    match error {
        PLAN_TARGET_ERR | MODE_DECISION_PENDING => QueueChangeRefusal::PlanChoice.into(),
        REPLACE_BUSY_ERR => QueueChangeRefusal::Busy.into(),
        NO_QUEUE_ERR | BEING_REMOVED => QueueChangeRefusal::Closed.into(),
        error => ControlError::Failed(error.into()),
    }
}

/// What the tab says when a session's runtime refused a submission for `refusal`.
pub(crate) fn refusal_text(refusal: QueueRefusal) -> String {
    match refusal {
        QueueRefusal::PlanChoice => MODE_DECISION_ERR.into(),
        QueueRefusal::Closed => NO_QUEUE_ERR.into(),
        QueueRefusal::Busy => REPLACE_BUSY_ERR.into(),
        QueueRefusal::Held => HELD_QUEUE_ERR.into(),
        QueueRefusal::AdmissionBlocked(message) => message,
    }
}

pub(super) struct QueueEditor {
    target: QueueTarget,
    id: QueueItemId,
    previous_input: InputState,
}

enum QueueTarget {
    Main,
    Task(String),
}

#[derive(Default)]
pub(crate) struct MessageQueue {
    /// Its held lane is shown after the live lanes and never dispatched on its own, so the live
    /// queue's emptiness, which gates every automatic run, ignores it.
    shared: Option<SessionQueue>,
    /// The host's queue, when `shared` stands in for the queue of a session another host runs,
    /// which hears each change the tab makes to it.
    pub(crate) remote: Option<CopiedQueue>,
    /// Set by a restore from the stored session, so the next flush holds what
    /// it brings back instead of dispatching it.
    hold_next_restore: bool,
    selected: Option<QueueItemId>,
    viewport: usize,
}

impl MessageQueue {
    /// Whether a controller paused the shared queue.
    pub(super) fn controller_paused(&self) -> bool {
        self.sender().is_some_and(QueueSender::controller_paused)
    }

    pub(super) fn hold_next_restore(&mut self) {
        self.hold_next_restore = true;
    }

    pub(super) fn discard_held(&mut self) {
        if let Some(shared) = &self.shared {
            shared.discard_held();
        }
        self.hold_next_restore = false;
    }

    pub(crate) fn held_prompts(&self) -> impl Iterator<Item = PendingPrompt> {
        self.shared.iter().flat_map(SessionQueue::held_prompts)
    }

    fn held_entries(&self) -> impl Iterator<Item = QueueEntry<'static>> {
        self.snapshot_entries()
            .into_iter()
            .filter(|entry| entry.lane == QueueLane::Held)
            .map(|held| QueueEntry {
                id: held.id,
                text: Cow::Owned(held.summary),
                color: theme::current()
                    .tool_dim
                    .fg
                    .unwrap_or(theme::current().foreground),
                editable: true,
                movable: false,
                can_move_up: false,
                can_move_down: false,
                admission: None,
                held: true,
            })
    }

    /// What will run without the user sending it: every lane but the held one.
    pub(crate) fn live_entries(&self) -> Vec<QueueEntry<'static>> {
        self.sender().map_or(vec![], |s| s.panel_entries())
    }

    /// Has the session's queue on `shared` from now on. A live respawn keeps holding what it
    /// held, in place of what the new runtime restored; a restore holds what it brings back.
    pub(crate) fn set_shared(&mut self, shared: SessionQueue) {
        if !self.hold_next_restore
            && let Some(previous) = &self.shared
        {
            shared.adopt_held(previous);
        }
        self.shared = Some(shared);
    }

    pub(crate) fn sender(&self) -> Option<&QueueSender> {
        self.shared.as_ref().map(SessionQueue::sender)
    }

    /// The generation the session queue tags what is queued now with.
    #[cfg(test)]
    pub(crate) fn generation(&self) -> u64 {
        self.shared
            .as_ref()
            .map_or(UNTAGGED_RUN, |shared| shared.generations().current())
    }

    /// Has what is queued from now on wait for the run after the running one.
    pub(super) fn move_past_running(&self) {
        if let Some(shared) = &self.shared {
            shared.move_past_running();
        }
    }

    pub(crate) fn is_connected(&self) -> bool {
        self.shared.is_some()
    }

    pub(crate) fn is_processing(&self) -> bool {
        self.sender().is_some_and(QueueSender::is_processing)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.sender().is_none_or(|s| s.is_empty())
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.sender().map_or(0, |s| s.len())
    }

    /// Asks the host of a session another host runs for what the tab just did to the queue
    /// that stands in for its own.
    pub(crate) fn ask_host(&self, ask: QueueAsk) {
        if let Some(remote) = &self.remote {
            remote.ask_host(ask);
        }
    }

    /// Holds the host's listings off while the tab changes a queue another host runs and asks
    /// the host for the change, so none lands between and undoes it on screen.
    pub(crate) fn changing(&self) -> Option<MutexGuardArc<()>> {
        self.remote.as_ref().map(CopiedQueue::changing)
    }

    pub(crate) fn remove_id(&mut self, id: QueueItemId) -> Option<QueueRemoval> {
        let _changing = self.changing();
        let message_id = if let Some(item) = self.take_id(id) {
            item.message_id()
        } else {
            let removal = self.shared.as_ref()?.unhold(id)?;
            self.clamp_focus();
            removal.message_id
        };
        self.ask_host(QueueAsk::Remove(id));
        Some(QueueRemoval { id, message_id })
    }

    pub(crate) fn hold_item(&mut self, id: QueueItemId) -> bool {
        let _changing = self.changing();
        let held = self.shared.as_ref().is_some_and(|shared| shared.hold(id));
        if held {
            self.select(id);
            self.ask_host(QueueAsk::Hold(id));
        }
        held
    }

    /// Sends the held prompt `id` to wait in the queue, answering whether it was held.
    pub(crate) fn release_item(&mut self, id: QueueItemId) -> Result<bool, ControlError> {
        let Some(shared) = &self.shared else {
            return Ok(false);
        };
        let released = shared.release(id)?.is_some();
        if released {
            self.ask_host(QueueAsk::Release(id));
            self.clamp_focus();
        }
        Ok(released)
    }

    pub(crate) fn take_id(&mut self, id: QueueItemId) -> Option<QueueItem> {
        let removed = self.sender().and_then(|shared| shared.remove_id(id));
        if removed.is_some() {
            self.clamp_focus();
        }
        removed
    }

    pub(crate) fn clear(&mut self) {
        if let Some(shared) = self.sender() {
            shared.clear();
        }
        self.selected = None;
        self.viewport = 0;
    }

    /// Drops every prompt waiting behind the run a cancel stops, from the host's queue too when
    /// this one stands in for it: the host never hears the tab's own queue empty.
    pub(crate) fn drop_waiting(&mut self) {
        let _changing = self.changing();
        if self.remote.is_some()
            && let Some(shared) = self.sender()
        {
            for id in shared.entries(|id, _, _| id) {
                self.ask_host(QueueAsk::Remove(id));
            }
        }
        self.clear();
    }

    pub(crate) fn resume(&self) {
        if let Some(shared) = self.sender() {
            shared.resume();
        }
    }

    pub(crate) fn disconnect(&mut self) {
        self.clear();
        self.shared = None;
    }

    pub(crate) fn focus(&self) -> Option<usize> {
        let selected = self.selected?;
        self.panel_entries()
            .iter()
            .position(|entry| entry.id == selected)
    }

    pub(crate) fn unfocus(&mut self) {
        self.selected = None;
    }

    pub(crate) fn panel_entries(&self) -> Vec<QueueEntry<'static>> {
        let mut entries = self.live_entries();
        entries.extend(self.held_entries());
        entries
    }

    pub(crate) fn snapshot_entries(&self) -> Vec<QueueEntrySnapshot> {
        self.shared
            .as_ref()
            .map_or_else(Vec::new, SessionQueue::entries)
    }

    #[cfg(test)]
    pub(crate) fn text_messages(&self) -> Vec<String> {
        self.sender().map_or(vec![], |s| s.text_messages())
    }

    pub(crate) fn pending_prompts(&self) -> Vec<crate::agent::shared_queue::PendingPrompt> {
        self.shared
            .as_ref()
            .map_or(vec![], SessionQueue::pending_prompts)
    }

    pub(crate) fn begin_edit(&mut self, id: QueueItemId) -> Option<InputState> {
        let draft = self.shared.as_ref()?.begin_edit(id)?;
        self.ask_host(QueueAsk::BeginEdit(id));
        Some(draft.into())
    }

    pub(crate) fn edit_prepared(&mut self, id: QueueItemId, replacement: Box<AgentInput>) -> bool {
        self.shared
            .as_ref()
            .is_some_and(|shared| shared.edit_prepared(id, *replacement))
    }

    pub(crate) fn finish_edit(&mut self, id: QueueItemId, message: QueuedMessage) -> bool {
        let _changing = self.changing();
        let asked = self.remote.as_ref().map(|_| QueueAsk::FinishEdit {
            id,
            message: message.clone(),
        });
        let finished = !message.text.trim().is_empty()
            && self
                .shared
                .as_ref()
                .is_some_and(|shared| shared.finish_edit(id, message));
        if let Some(ask) = asked.filter(|_| finished) {
            self.ask_host(ask);
        }
        finished
    }

    pub(crate) fn cancel_edit(&mut self, id: QueueItemId) -> bool {
        let cancelled = self
            .shared
            .as_ref()
            .is_some_and(|shared| shared.cancel_edit(id));
        if cancelled {
            self.ask_host(QueueAsk::CancelEdit(id));
        }
        cancelled
    }

    pub(crate) fn set_admission(&self, id: QueueItemId, admission: PromptAdmission) -> bool {
        let _changing = self.changing();
        let set = self
            .sender()
            .is_some_and(|shared| shared.set_admission(id, admission));
        if set {
            self.ask_host(QueueAsk::Admission { id, admission });
        }
        set
    }

    /// Asks the host whose queue this copies to replace its running turn with the waiting
    /// prompt `id`, which it takes out of its queue in the same step, so the prompt never runs
    /// twice nor is lost when the host already started it. Says whether the copy showed it.
    pub(crate) fn take_over_on_host(&mut self, id: QueueItemId) -> bool {
        let _changing = self.changing();
        let taken = self.take_id(id).is_some();
        if taken {
            self.ask_host(QueueAsk::Admission {
                id,
                admission: PromptAdmission::Interrupt,
            });
        }
        taken
    }

    pub(crate) fn move_item(&mut self, id: QueueItemId, up: bool) -> bool {
        let _changing = self.changing();
        let moved = self.sender().is_some_and(|shared| {
            if up {
                shared.move_up(id)
            } else {
                shared.move_down(id)
            }
        });
        if moved {
            self.select(id);
            self.ask_host(QueueAsk::Move { id, up });
        }
        moved
    }

    /// Puts `id` right before `before` in its own lane, or at the end of it, and says whether it
    /// moved. A copy of a queue another host runs has no way to ask its host for it, so it
    /// refuses.
    pub(crate) fn place_item(
        &mut self,
        id: QueueItemId,
        before: Option<QueueItemId>,
    ) -> Result<bool, ControlError> {
        if self.remote.is_some() {
            return Err(ControlError::Unsupported(UnsupportedControl::QueuedPrompts));
        }
        let shared = self.shared.as_ref().ok_or(QueueChangeRefusal::Closed)?;
        let moved = shared.place(id, before)?;
        self.select(id);
        Ok(moved)
    }

    /// The whole input of the prompt `id` that waits or is held. A copy of a queue another host
    /// runs holds only the text of each prompt, so it refuses.
    pub(crate) fn input(&self, id: QueueItemId) -> Result<Option<Box<AgentInput>>, ControlError> {
        if self.remote.is_some() {
            return Err(ControlError::Unsupported(UnsupportedControl::QueuedPrompts));
        }
        Ok(self
            .shared
            .as_ref()
            .and_then(|shared| shared.input(id))
            .map(Box::new))
    }

    /// The revision the session's queue is at, which moves with every change to it.
    pub(crate) fn revision(&self) -> Option<u64> {
        self.sender().map(|shared| shared.revision().get())
    }

    pub(crate) fn delivery(&self) -> QueueDelivery {
        self.sender()
            .map_or(QueueDelivery::Separate, QueueSender::delivery)
    }

    pub(crate) fn set_delivery(&self, delivery: QueueDelivery) {
        let _changing = self.changing();
        if let Some(shared) = self.sender() {
            shared.set_delivery(delivery);
            self.ask_host(QueueAsk::Delivery(delivery));
        }
    }

    pub(crate) fn toggle_delivery(&self) -> QueueDelivery {
        let _changing = self.changing();
        let Some(shared) = self.sender() else {
            return QueueDelivery::Separate;
        };
        let delivery = shared.toggle_delivery();
        self.ask_host(QueueAsk::Delivery(delivery));
        delivery
    }

    pub(crate) fn viewport(&self) -> usize {
        self.viewport
    }

    pub(crate) fn scroll(&mut self, delta: i32) {
        let max = self
            .panel_entries()
            .len()
            .saturating_sub(crate::components::queue_panel::max_visible_entries());
        self.viewport = self
            .viewport
            .saturating_add_signed(-delta as isize)
            .min(max);
        let visible = crate::components::queue_panel::max_visible_entries();
        if let Some(index) = self.focus()
            && (index < self.viewport || index >= self.viewport + visible)
        {
            let next = if index < self.viewport {
                self.viewport
            } else {
                self.viewport + visible - 1
            };
            self.set_focus_at(next);
        }
    }

    fn clamp_focus(&mut self) {
        let entries = self.panel_entries();
        if self
            .selected
            .is_some_and(|id| entries.iter().all(|entry| entry.id != id))
        {
            self.selected = entries.first().map(|entry| entry.id);
        }
        let max = entries
            .len()
            .saturating_sub(crate::components::queue_panel::max_visible_entries());
        self.viewport = self.viewport.min(max);
    }

    pub(crate) fn set_focus_at(&mut self, index: usize) {
        if let Some(id) = self.panel_entries().get(index).map(|entry| entry.id) {
            self.selected = Some(id);
            let visible = crate::components::queue_panel::max_visible_entries();
            if index < self.viewport {
                self.viewport = index;
            } else if index >= self.viewport + visible {
                self.viewport = index + 1 - visible;
            }
        }
    }

    pub(crate) fn select(&mut self, id: QueueItemId) {
        if let Some(index) = self.panel_entries().iter().position(|entry| entry.id == id) {
            self.set_focus_at(index);
        }
    }
}

impl App {
    /// Tells the session's controllers what its queue holds when it moved past `before`, the
    /// revision it was at before what the tab just did.
    pub(crate) fn announce_queue_change(&self, before: Option<u64>) {
        if let Some(revision) = self.queue.revision().filter(|after| Some(*after) != before)
            && let Some(events) = &self.session_event_tx
        {
            events.try_send(AgentEvent::QueueChanged { revision });
        }
    }

    pub(crate) fn edit_main_queue_item(
        &mut self,
        id: QueueItemId,
        replacement: Box<AgentInput>,
    ) -> bool {
        let draft = self
            .queue
            .shared
            .as_ref()
            .and_then(|shared| shared.held(id))
            .and_then(|(prompt, input)| input.is_none().then_some(prompt));
        let replacement = if let Some(draft) = draft {
            let mut input = self.restored_submission(draft).input;
            input.replace_content(*replacement);
            input
        } else {
            replacement
        };
        self.queue.edit_prepared(id, replacement)
    }

    pub(crate) fn remove_main_queue_item(&mut self, id: QueueItemId) -> Option<QueueRemoval> {
        let removed = self.queue.remove_id(id);
        if let Some(removed) = &removed {
            self.finish_queue_removal(id);
            if let Some(events) = &self.session_event_tx {
                events.try_send(AgentEvent::QueueItemRemoved {
                    id,
                    message_id: removed.message_id,
                    failure: None,
                });
            }
        }
        removed
    }

    pub(crate) fn withdraw_controller_prompts(
        &mut self,
        controller: ControllerId,
    ) -> Vec<QueueRemoval> {
        self.queue
            .snapshot_entries()
            .into_iter()
            .filter(|entry| {
                entry
                    .controller
                    .as_ref()
                    .is_some_and(|owner| owner.id == controller)
            })
            .filter_map(|entry| self.remove_main_queue_item(entry.id))
            .collect()
    }

    pub(super) fn finish_queue_removal(&mut self, id: QueueItemId) {
        if self.replacement_item == Some(id) {
            self.replacement_item = None;
            self.status = if self.cancelling_run.is_some() || !self.queue.live_entries().is_empty()
            {
                Status::Streaming
            } else {
                Status::Idle
            };
        }
        self.clamp_active_queue_focus();
    }

    pub(super) fn cancel_main_run(&mut self) -> u64 {
        let shared = self.queue.sender().cloned();
        let _dispatch = shared.as_ref().map(QueueSender::lock_dispatch);
        self.stop_background_work();
        self.begin_main_cancel(
            false,
            self.status == Status::Streaming && self.queue.is_processing(),
        )
    }

    pub(super) fn active_queue_entries(&self) -> Vec<QueueEntry<'static>> {
        if self.is_main_chat() {
            return self.queue.panel_entries();
        }
        let Some(task_id) = self.active_subagent_id() else {
            return Vec::new();
        };
        let mut waiting = self.task_guidance_items(task_id);
        waiting.sort_by_key(|item| item.admission != PromptAdmission::Interrupt);
        // Agent guidance has no lane while the move flags are set, so no user item moves past it.
        let mut pending = waiting
            .iter()
            .map(|item| QueueEntry {
                id: item.id,
                text: Cow::Owned(item.text.clone()),
                color: theme::current().foreground,
                editable: !item.from_agent && item.admission != PromptAdmission::Interrupt,
                movable: false,
                can_move_up: false,
                can_move_down: false,
                admission: (!item.from_agent).then_some(item.admission),
                held: false,
            })
            .collect::<Vec<_>>();
        set_movement_flags(&mut pending);
        for (entry, item) in pending.iter_mut().zip(&waiting) {
            entry.admission = Some(item.admission);
        }
        let mut unsent = self
            .unsent_subagent_steers
            .get(task_id)
            .into_iter()
            .flatten()
            .map(|item| QueueEntry {
                id: item.id,
                text: Cow::Owned(item.text.clone()),
                color: theme::current().foreground,
                editable: true,
                movable: true,
                can_move_up: false,
                can_move_down: false,
                admission: Some(PromptAdmission::Steer),
                held: false,
            })
            .collect::<Vec<_>>();
        set_movement_flags(&mut unsent);
        pending.extend(unsent);
        pending
    }

    pub(super) fn active_queue_title(&self) -> String {
        let kind = if !self.is_main_chat()
            && self.active_subagent_id().is_some_and(|id| {
                self.task_guidance_items(id).is_empty()
                    && self.unsent_subagent_steers.contains_key(id)
            }) {
            "Unsent"
        } else {
            "Queue"
        };
        format!("{kind} - {}", self.chats[self.active_chat].name)
    }

    pub(super) fn active_queue_delivery(&self) -> Option<QueueDelivery> {
        if self.queue_editor_active() {
            return None;
        }
        let entries = self.active_queue_entries();
        if self.is_main_chat() {
            return entries
                .iter()
                .any(|entry| entry.admission == Some(PromptAdmission::Queue))
                .then(|| self.queue.delivery());
        }
        if !entries.iter().any(|entry| entry.editable) {
            return None;
        }
        let task_id = self.active_subagent_id()?;
        Some(self.task_queues()?.listing(task_id)?.delivery)
    }

    pub(super) fn toggle_active_queue_delivery(&mut self) {
        if self.active_queue_delivery().is_none() {
            return;
        }
        let delivery = if self.is_main_chat() {
            self.queue.toggle_delivery()
        } else {
            let Some(delivery) = self
                .active_subagent_id()
                .zip(self.task_queues())
                .and_then(|(task_id, queues)| queues.toggle_delivery(task_id).ok())
            else {
                return;
            };
            delivery
        };
        let entries = self.active_queue_entries();
        let count = entries
            .iter()
            .filter(|entry| {
                entry.editable
                    && !entry.movable
                    && (!self.is_main_chat() || entry.admission == Some(PromptAdmission::Queue))
            })
            .count();
        self.flash_queue_delivery(delivery, count);
    }

    pub(crate) fn set_main_queue_delivery(&mut self, delivery: QueueDelivery) {
        self.queue.set_delivery(delivery);
        let count = self
            .queue
            .live_entries()
            .iter()
            .filter(|entry| {
                entry.editable && !entry.movable && entry.admission == Some(PromptAdmission::Queue)
            })
            .count();
        self.flash_queue_delivery(delivery, count);
    }

    fn flash_queue_delivery(&mut self, delivery: QueueDelivery, count: usize) {
        self.flash(match delivery {
            QueueDelivery::Separate => "Queued messages will be sent separately".into(),
            QueueDelivery::TogetherNextTurn => {
                format!("{count} queued message(s) will be sent together next turn")
            }
        });
    }

    pub(super) fn active_queue_focus(&self) -> Option<usize> {
        if self.is_main_chat() {
            return self.queue.focus();
        }
        let (task_id, selected) = self.task_queue_selection.as_ref()?;
        if self.active_subagent_id()? != task_id {
            return None;
        }
        self.active_queue_entries()
            .iter()
            .position(|entry| entry.id == *selected)
    }

    pub(super) fn active_queue_viewport(&self) -> usize {
        if self.is_main_chat() {
            self.queue.viewport()
        } else {
            self.task_queue_viewport
        }
    }

    pub(super) fn select_active_queue_item(&mut self, id: QueueItemId) {
        if self.is_main_chat() {
            self.queue.select(id);
            return;
        }
        let Some(task_id) = self.active_subagent_id().map(str::to_owned) else {
            return;
        };
        if let Some(index) = self
            .active_queue_entries()
            .iter()
            .position(|entry| entry.id == id)
        {
            self.task_queue_selection = Some((task_id, id));
            self.ensure_task_queue_visible(index);
        }
    }

    pub(super) fn focus_active_queue(&mut self) {
        if let Some(id) = self.active_queue_entries().first().map(|entry| entry.id) {
            self.select_active_queue_item(id);
        }
    }

    pub(super) fn unfocus_active_queue(&mut self) {
        if self.is_main_chat() {
            self.queue.unfocus();
        } else {
            self.task_queue_selection = None;
        }
    }

    pub(super) fn active_queue_is_focused(&self) -> bool {
        self.active_queue_focus().is_some()
    }

    pub(super) fn move_active_queue_focus(&mut self, delta: isize) {
        let Some(index) = self.active_queue_focus() else {
            return;
        };
        let entries = self.active_queue_entries();
        let next = index
            .saturating_add_signed(delta)
            .min(entries.len().saturating_sub(1));
        if let Some(entry) = entries.get(next) {
            self.select_active_queue_item(entry.id);
        }
    }

    pub(super) fn move_active_queue_item(&mut self, id: QueueItemId, up: bool) -> bool {
        let allowed = self.active_queue_entries().iter().any(|entry| {
            entry.id == id
                && if up {
                    entry.can_move_up
                } else {
                    entry.can_move_down
                }
        });
        if !allowed {
            return false;
        }
        let moved = if self.is_main_chat() {
            self.queue.move_item(id, up)
        } else {
            let Some(task_id) = self.active_subagent_id().map(str::to_owned) else {
                return false;
            };
            if self.task_guidance_waits(&task_id, id) {
                self.task_queues()
                    .is_some_and(|queues| queues.move_item(&task_id, id, up).is_ok())
            } else {
                self.unsent_subagent_steers
                    .get_mut(&task_id)
                    .is_some_and(|items| swap_pending(items, id, up))
            }
        };
        if moved {
            self.select_active_queue_item(id);
        } else {
            self.clamp_active_queue_focus();
        }
        moved
    }

    pub(super) fn move_focused_queue_item(&mut self, up: bool) {
        if let Some(id) = self
            .active_queue_entries()
            .get(self.active_queue_focus().unwrap_or(0))
            .map(|entry| entry.id)
        {
            self.move_active_queue_item(id, up);
        }
    }

    pub(super) fn scroll_active_queue(&mut self, delta: i32) {
        if self.is_main_chat() {
            self.queue.scroll(delta);
            return;
        }
        let max = self
            .active_queue_entries()
            .len()
            .saturating_sub(crate::components::queue_panel::max_visible_entries());
        self.task_queue_viewport = self
            .task_queue_viewport
            .saturating_add_signed(-delta as isize)
            .min(max);
        let visible = crate::components::queue_panel::max_visible_entries();
        if let Some(index) = self.active_queue_focus()
            && (index < self.task_queue_viewport || index >= self.task_queue_viewport + visible)
        {
            let next = if index < self.task_queue_viewport {
                self.task_queue_viewport
            } else {
                self.task_queue_viewport + visible - 1
            };
            if let Some(id) = self.active_queue_entries().get(next).map(|entry| entry.id) {
                self.select_active_queue_item(id);
            }
        }
    }

    pub(super) fn delete_active_queue_item(&mut self, id: QueueItemId) -> bool {
        if self.is_main_chat() {
            return self.remove_main_queue_item(id).is_some();
        }
        let removed = {
            let Some(task_id) = self.active_subagent_id().map(str::to_owned) else {
                return false;
            };
            if self.task_guidance_waits(&task_id, id) {
                let removed = self.task_queues().map(|queues| queues.remove(&task_id, id));
                if let Some(Err(refusal)) = removed {
                    self.task_guidance_refused(refusal);
                }
                matches!(removed, Some(Ok(_)))
            } else {
                remove_pending(&mut self.unsent_subagent_steers, &task_id, id)
            }
        };
        if removed {
            self.finish_queue_removal(id);
        }
        removed
    }

    pub(super) fn delete_focused_queue_item(&mut self) {
        if let Some(id) = self.focused_queue_entry().map(|entry| entry.id) {
            self.delete_active_queue_item(id);
        }
    }

    pub(super) fn focused_queue_entry(&self) -> Option<QueueEntry<'static>> {
        self.active_queue_entries()
            .into_iter()
            .nth(self.active_queue_focus().unwrap_or(0))
    }

    pub(super) fn set_focused_queue_admission(&mut self, admission: PromptAdmission) {
        if let Some(id) = self.focused_queue_entry().map(|entry| entry.id) {
            self.set_queue_admission(id, admission);
        }
    }

    /// Only the main queue has lanes to move between, and only a prompt that
    /// is still waiting can change the one it waits in.
    pub(super) fn set_queue_admission(&mut self, id: QueueItemId, admission: PromptAdmission) {
        if !self.is_main_chat() || !self.is_lane_changeable(id) {
            return;
        }
        self.set_main_queue_admission(id, admission);
    }

    pub(crate) fn set_main_queue_admission(
        &mut self,
        id: QueueItemId,
        admission: PromptAdmission,
    ) -> bool {
        if admission == PromptAdmission::Interrupt
            || !self.queue.live_entries().iter().any(|entry| {
                entry.id == id
                    && matches!(
                        entry.admission,
                        Some(PromptAdmission::Queue | PromptAdmission::Steer)
                    )
            })
        {
            return false;
        }
        let changed = self.queue.set_admission(id, admission);
        if changed {
            self.queue.select(id);
            self.flash(match admission {
                PromptAdmission::Queue => "Prompt moved to Up next".into(),
                PromptAdmission::Steer => "Prompt will guide the current run".into(),
                PromptAdmission::Interrupt => return false,
            });
        }
        changed
    }

    fn is_lane_changeable(&self, id: QueueItemId) -> bool {
        self.active_queue_entries().iter().any(|entry| {
            entry.id == id
                && matches!(
                    entry.admission,
                    Some(PromptAdmission::Queue | PromptAdmission::Steer)
                )
        })
    }

    pub(super) fn open_focused_queue_actions(&mut self) {
        if let Some(id) = self.focused_queue_entry().map(|entry| entry.id) {
            self.open_queue_actions(id);
        }
    }

    pub(super) fn open_queue_actions(&mut self, id: QueueItemId) {
        let entries = self.active_queue_entries();
        let Some(entry) = entries.iter().find(|entry| entry.id == id) else {
            return;
        };
        let lanes = if self.is_main_chat() {
            QueueLanes::Main
        } else if self.active_task_is_steerable() && self.is_task_pending(id) {
            QueueLanes::Task
        } else {
            QueueLanes::None
        };
        self.select_active_queue_item(id);
        self.queue_actions.open(entry, lanes);
    }

    /// Whether `id` is a user's guidance waiting on the task on screen.
    fn is_task_pending(&self, id: QueueItemId) -> bool {
        self.active_subagent_id().is_some_and(|task_id| {
            self.task_guidance_items(task_id)
                .iter()
                .any(|item| item.id == id && !item.from_agent)
        })
    }

    /// What waits on `task_id`'s steering queue, in queue order.
    fn task_guidance_items(&self, task_id: &str) -> Vec<SteeringQueueEntry> {
        self.task_queues()
            .and_then(|queues| queues.listing(task_id))
            .map(|listing| listing.items)
            .unwrap_or_default()
    }

    fn task_guidance_waits(&self, task_id: &str, id: QueueItemId) -> bool {
        self.task_guidance_items(task_id)
            .iter()
            .any(|item| item.id == id)
    }

    fn task_guidance_refused(&mut self, refusal: QueueChangeRefusal) {
        self.flash(
            match refusal {
                QueueChangeRefusal::FromAgent => AGENT_GUIDANCE_ERR,
                _ => ALREADY_SENT_ERR,
            }
            .into(),
        );
        self.clamp_active_queue_focus();
    }

    pub(super) fn replace_with_focused_queue_item(&mut self) -> Vec<Action> {
        let Some(id) = self.focused_queue_entry().map(|entry| entry.id) else {
            return Vec::new();
        };
        self.replace_with_queued_item(id)
    }

    /// Takes the prompt out of the queue and applies it through the shared
    /// replacement path, so it cancels the running turn exactly the way a
    /// freshly typed replacement does. A refusal puts it back where it was.
    pub(super) fn replace_with_queued_item(&mut self, id: QueueItemId) -> Vec<Action> {
        if !self.is_main_chat() {
            self.replace_task_turn_with(id);
            return Vec::new();
        }
        if !self.is_lane_changeable(id) {
            return Vec::new();
        }
        let planning = self
            .queue
            .snapshot_entries()
            .into_iter()
            .any(|entry| entry.id == id && entry.mode == Some(QueuedMode::Plan));
        if self.plan_mode_conflicts(planning) {
            self.hold_plan_submission(Some(PendingPlanSubmission {
                submission: PlanSubmissionSource::Queued(id),
                session: self.state.session.id,
                generation: self.session_tasks().map(SessionTasks::generation),
            }));
            self.mode_submission.open();
            return Vec::new();
        }
        self.replace_queued_submission(id)
    }

    fn replace_queued_submission(&mut self, id: QueueItemId) -> Vec<Action> {
        if self.cancelling_run.is_some() && self.replacement_item.is_none() {
            self.flash(REPLACE_BUSY_ERR.into());
            return Vec::new();
        }
        if self.queue.remote.is_some() {
            if !self.queue.take_over_on_host(id) {
                self.flash(ALREADY_SENT_ERR.into());
            }
            return Vec::new();
        }
        let Some(QueueItem::Message {
            text,
            paste_ranges,
            input,
            admission,
            prepared,
            controller,
            ..
        }) = self.queue.take_id(id)
        else {
            self.flash(ALREADY_SENT_ERR.into());
            return Vec::new();
        };
        let submission = PromptSubmission {
            text,
            paste_ranges,
            input,
            prepared,
            goal: None,
            controller,
        };
        if let Some(error) = self.submission_error(&submission) {
            if let Err(refusal) = self.queue_submission(submission, admission) {
                tracing::warn!(
                    refusal,
                    "a refused replacement could not go back in the queue"
                );
            }
            self.flash(error.into());
            return Vec::new();
        }
        let outcome = self.submit_prepared(submission, PromptAdmission::Interrupt);
        self.handle_submit_outcome(outcome)
    }

    /// Takes the waiting prompt `id` out of the queue for a controller's takeover of the
    /// running turn, as Replace does for a person, once nothing that would refuse the takeover
    /// does, so a refusal leaves the prompt where it waits. A controller cannot make the Plan
    /// choice Replace asks a person for, so a mode conflict refuses it. Runs under the dispatch
    /// lock, so no claim takes the prompt between the checks and the take. A tab showing
    /// another host's queue refuses it: that host takes no takeover from a copy.
    pub(crate) fn take_for_controller_takeover(
        &mut self,
        id: QueueItemId,
    ) -> Result<TakenPrompt, ControlError> {
        if self.queue.remote.is_some() {
            return Err(ControlError::Unsupported(UnsupportedControl::QueuedPrompts));
        }
        let shared = self
            .queue
            .shared
            .clone()
            .ok_or(QueueChangeRefusal::Closed)?;
        let entry = shared.movable(id)?;
        shared
            .ensure_open()
            .map_err(ControlError::as_queue_refusal)?;
        let input = shared.input(id).ok_or(QueueChangeRefusal::Gone)?;
        if self.plan_mode_conflicts(self.plans_in(&input.mode)) {
            return Err(QueueChangeRefusal::PlanChoice.into());
        }
        if self.cancelling_run.is_some() && self.replacement_item.is_none() {
            return Err(QueueChangeRefusal::Busy.into());
        }
        if let Some(error) = self.input_error(&input, entry.controller.is_none()) {
            return Err(controller_refusal(error));
        }
        let ahead = shared.sender().ahead_of(id);
        let Some(QueueItem::Message {
            text,
            paste_ranges,
            input,
            admission,
            prepared,
            controller,
            ..
        }) = self.queue.take_id(id)
        else {
            return Err(QueueChangeRefusal::Gone.into());
        };
        let submission = PromptSubmission {
            text,
            paste_ranges,
            input,
            prepared,
            goal: None,
            controller,
        };
        Ok(TakenPrompt {
            submission,
            admission,
            ahead,
        })
    }

    /// Replaces the running turn with the prompt [`Self::take_for_controller_takeover`] took
    /// out of the queue as `id`. Only what changed since the take can refuse it, and then it
    /// goes back as [`SessionQueue::restore_taken`] keeps it.
    pub(crate) fn take_over_for_controller(
        &mut self,
        id: QueueItemId,
        TakenPrompt {
            submission,
            admission,
            ahead,
        }: TakenPrompt,
    ) -> Result<Vec<SubmissionEffect>, ControlError> {
        let refusal = match self.submit_prepared(submission.clone(), PromptAdmission::Interrupt) {
            SubmitOutcome::Started(effects) | SubmitOutcome::Replacing { effects, .. } => {
                return Ok(effects);
            }
            SubmitOutcome::Queued(_) => return Ok(Vec::new()),
            SubmitOutcome::NeedsModeDecision(_) => QueueChangeRefusal::PlanChoice.into(),
            SubmitOutcome::Rejected(error) => controller_refusal(error),
            SubmitOutcome::RunRefused(error) => ControlError::Failed(error),
        };
        if let Some(shared) = &self.queue.shared {
            shared.restore_taken(id, submission.into_queue_item(admission), &ahead);
        }
        Err(refusal)
    }

    /// Turns a running task's waiting guidance into its replacement, which
    /// stops the turn it is in and runs next.
    fn replace_task_turn_with(&mut self, id: QueueItemId) {
        let Some(task_id) = self.active_subagent_id().map(str::to_owned) else {
            return;
        };
        let replacing = self
            .task_guidance_items(&task_id)
            .iter()
            .any(|item| item.id == id && item.admission == PromptAdmission::Interrupt);
        if !self.is_task_pending(id) || replacing {
            return;
        }
        let promoted = self
            .task_queues()
            .map(|queues| queues.promote(&task_id, id));
        match promoted {
            Some(Ok(_)) => {
                self.release_task_interactions(&task_id);
                self.select_active_queue_item(id);
            }
            Some(Err(refusal)) => self.task_guidance_refused(refusal),
            None => self.flash(ALREADY_SENT_ERR.into()),
        }
    }

    pub(super) fn pop_active_queue(&mut self) {
        if let Some(id) = self.active_queue_entries().first().map(|entry| entry.id) {
            self.delete_active_queue_item(id);
        }
    }

    pub(super) fn begin_queue_edit(&mut self, id: QueueItemId) {
        if self.queue_editor.is_some() {
            return;
        }
        let (target, input) = if self.is_main_chat() {
            let Some(input) = self.queue.begin_edit(id) else {
                self.flash(ALREADY_SENT_ERR.into());
                self.clamp_active_queue_focus();
                return;
            };
            (QueueTarget::Main, input)
        } else {
            let Some(task_id) = self.active_subagent_id().map(str::to_owned) else {
                return;
            };
            let draft = if self.task_guidance_waits(&task_id, id) {
                let began = self
                    .task_queues()
                    .map(|queues| queues.begin_edit(&task_id, id));
                match began {
                    Some(Ok(text)) => InputDraft {
                        text,
                        paste_ranges: Vec::new(),
                    },
                    Some(Err(refusal)) => return self.task_guidance_refused(refusal),
                    None => return,
                }
            } else {
                let Some(item) = self
                    .unsent_subagent_steers
                    .get(&task_id)
                    .and_then(|items| items.iter().find(|item| item.id == id))
                else {
                    self.clamp_active_queue_focus();
                    return;
                };
                item.draft.clone()
            };
            (
                QueueTarget::Task(task_id),
                InputState::new(draft, Vec::new()),
            )
        };
        let previous_input = self.active_input_box_mut().take_state();
        self.active_input_box_mut().set_state(input);
        self.queue_editor = Some(QueueEditor {
            target,
            id,
            previous_input,
        });
    }

    pub(super) fn handle_queue_editor_key(
        &mut self,
        key: crossterm::event::KeyEvent,
    ) -> Vec<Action> {
        match self.active_input_box_mut().handle_editor_key(key) {
            InputAction::Submit(sub) => self.save_queue_edit(sub),
            InputAction::EditPaste(id) => {
                self.open_paste_editor(id);
                Vec::new()
            }
            InputAction::Passthrough(key) if key.code == crossterm::event::KeyCode::Esc => {
                self.cancel_queue_edit();
                Vec::new()
            }
            InputAction::Passthrough(_)
            | InputAction::ContinueLine
            | InputAction::PaletteSync(_)
            | InputAction::CaretMoved
            | InputAction::None => Vec::new(),
        }
    }

    fn save_queue_edit(&mut self, sub: Submission) -> Vec<Action> {
        if sub.text.trim().is_empty() {
            self.active_input_box_mut().set_draft(sub.draft);
            self.flash("Queued message cannot be empty".into());
            return Vec::new();
        }
        let Some(editor) = self.queue_editor.take() else {
            return Vec::new();
        };
        let saved = match &editor.target {
            QueueTarget::Main => self.queue.finish_edit(editor.id, sub.into()),
            QueueTarget::Task(task_id) => {
                let landed = self.task_queues().is_some_and(|queues| {
                    queues
                        .finish_edit(task_id, editor.id, sub.text.clone())
                        .is_ok()
                });
                if !landed {
                    keep_unsent_edit(
                        &mut self.unsent_subagent_steers,
                        task_id,
                        super::PendingSteer {
                            id: editor.id,
                            text: sub.text,
                            draft: sub.draft,
                        },
                    );
                }
                true
            }
        };
        self.active_input_box_mut().set_state(editor.previous_input);
        if !saved {
            self.flash(ALREADY_SENT_ERR.into());
        }
        Vec::new()
    }

    pub(super) fn cancel_queue_edit(&mut self) {
        let Some(editor) = self.queue_editor.take() else {
            return;
        };
        match &editor.target {
            QueueTarget::Main => {
                self.queue.cancel_edit(editor.id);
            }
            QueueTarget::Task(task_id) => {
                if let Some(queues) = self.task_queues() {
                    let _ = queues.cancel_edit(task_id, editor.id);
                }
            }
        }
        self.active_input_box_mut().set_state(editor.previous_input);
    }

    pub(super) fn move_unsent_to_main(&mut self, id: QueueItemId) {
        let Some(task_id) = self.active_subagent_id().map(str::to_owned) else {
            return;
        };
        let Some((index, item)) = self
            .unsent_subagent_steers
            .get_mut(&task_id)
            .and_then(|items| {
                let index = items.iter().position(|item| item.id == id)?;
                Some((index, items.remove(index).expect("known unsent index")))
            })
        else {
            return;
        };
        if !self.queue_with_admission(
            QueuedMessage {
                text: item.text.clone(),
                images: Vec::new(),
                mentions: Vec::new(),
                commits: Vec::new(),
                paste_ranges: Vec::new(),
            },
            PromptAdmission::Queue,
        ) {
            self.unsent_subagent_steers
                .entry(task_id)
                .or_default()
                .insert(index, item);
            self.flash(NO_QUEUE_ERR.into());
            return;
        }
        if self
            .unsent_subagent_steers
            .get(&task_id)
            .is_some_and(std::collections::VecDeque::is_empty)
        {
            self.unsent_subagent_steers.remove(&task_id);
        }
        self.clamp_active_queue_focus();
    }

    pub(super) fn queue_editor_active(&self) -> bool {
        self.queue_editor.is_some()
    }

    fn ensure_task_queue_visible(&mut self, index: usize) {
        let visible = crate::components::queue_panel::max_visible_entries();
        if index < self.task_queue_viewport {
            self.task_queue_viewport = index;
        } else if index >= self.task_queue_viewport + visible {
            self.task_queue_viewport = index + 1 - visible;
        }
    }

    pub(super) fn clamp_active_queue_focus(&mut self) {
        if self.is_main_chat() {
            self.queue.clamp_focus();
            return;
        }
        let entries = self.active_queue_entries();
        if let Some((task_id, selected)) = &self.task_queue_selection
            && (self.active_subagent_id() != Some(task_id)
                || entries.iter().all(|entry| entry.id != *selected))
        {
            self.task_queue_selection = entries.first().and_then(|entry| {
                self.active_subagent_id()
                    .map(|task_id| (task_id.to_owned(), entry.id))
            });
        }
        let max = entries
            .len()
            .saturating_sub(crate::components::queue_panel::max_visible_entries());
        self.task_queue_viewport = self.task_queue_viewport.min(max);
    }

    /// The one queue-or-start decision, shared by the keyboard and Lua
    /// paths so they cannot drift. Expects raw text: interpretation (slash
    /// commands, `exit`, `!`) is the caller's job, or skipped on purpose.
    #[cfg(test)]
    pub(crate) fn submit_prompt(&mut self, msg: QueuedMessage) -> SubmitOutcome {
        self.submit_prompt_with_admission(msg, PromptAdmission::Queue)
    }

    pub(crate) fn submit_prompt_with_admission(
        &mut self,
        msg: QueuedMessage,
        admission: PromptAdmission,
    ) -> SubmitOutcome {
        self.submit_controller_prompt(msg, admission, None, None)
    }

    pub(crate) fn submit_controller_prompt(
        &mut self,
        msg: QueuedMessage,
        admission: PromptAdmission,
        controller: Option<Controller>,
        plan_choice: Option<PlanChoice>,
    ) -> SubmitOutcome {
        let mut submission = self.prepare_submission(msg);
        submission.controller = controller;
        self.admit_submission(submission, admission, plan_choice)
    }

    pub(crate) fn submit_prepared_prompt(
        &mut self,
        input: Box<AgentInput>,
        admission: PromptAdmission,
        controller: Option<Controller>,
        plan_choice: Option<PlanChoice>,
    ) -> SubmitOutcome {
        let submission = PromptSubmission {
            text: input.message.clone(),
            input,
            prepared: true,
            paste_ranges: Vec::new(),
            goal: None,
            controller,
        };
        self.admit_submission(submission, admission, plan_choice)
    }

    fn prepare_submission(&self, msg: QueuedMessage) -> PromptSubmission {
        PromptSubmission {
            input: Box::new(self.build_agent_input(&msg)),
            prepared: false,
            text: msg.text,
            paste_ranges: msg.paste_ranges,
            goal: None,
            controller: None,
        }
    }

    pub(super) fn plan_submission_conflicts(&self, input: &AgentInput) -> bool {
        self.plan_mode_conflicts(self.plans_in(&input.mode))
    }

    fn plan_mode_conflicts(&self, planning: bool) -> bool {
        planning
            && !self.execution_agent_mode().is_planning()
            && (self.status == Status::Streaming
                || self.has_session_work()
                || self.queue.is_processing())
    }

    /// Holds `pending` for a person to choose how it runs, in place of the submission held
    /// before, which it hands back.
    pub(super) fn hold_plan_submission(
        &mut self,
        pending: Option<PendingPlanSubmission>,
    ) -> Option<PendingPlanSubmission> {
        self.plan_choice_pending
            .store(pending.is_some(), Ordering::Relaxed);
        mem::replace(&mut self.pending_plan_submission, pending)
    }

    /// Why the app refuses a submission now, as [`Self::submission_error`] checks it ahead of
    /// what the submission holds, so the session's runtime refuses alike. A pending plan choice
    /// refuses only a goal: a controller's prompt queues behind the choice.
    pub(crate) fn submission_refusal(&self) -> SubmissionRefusal {
        let choosing = Arc::clone(&self.plan_choice_pending);
        let sandbox = self
            .state
            .session
            .workspace_binding()
            .and_then(|binding| binding.sandbox_record());
        let gate = Arc::clone(&self.sandbox_live.network_gate);
        let stop_latch = Arc::clone(&self.background_delivery.stop_latch);
        Arc::new(move |submitting| {
            if submitting == Submitting::Goal && choosing.load(Ordering::Relaxed) {
                return Some(MODE_DECISION_PENDING);
            }
            stop_latch
                .refusal()
                .or_else(|| sandbox.and_then(|id| NetworkGate::shared_blocker(&gate, id)))
        })
    }

    /// Whether a plan choice waits on a person, which holds the session's next turn.
    pub(crate) fn plan_choice_pending(&self) -> bool {
        self.pending_plan_submission.is_some()
    }

    /// Whether `submission` comes from a controller while the queue is held or a plan choice
    /// waits: it queues behind the hold, where the composer's would be refused.
    fn held_controller_submission(&self, submission: &PromptSubmission) -> bool {
        submission.controller.is_some()
            && (self.queue.controller_paused() || self.plan_choice_pending())
    }

    fn submission_error(&self, submission: &PromptSubmission) -> Option<&'static str> {
        self.input_error(&submission.input, submission.controller.is_none())
    }

    /// Why the app refuses `input` now, which a person sent when `by_person`.
    fn input_error(&self, input: &AgentInput, by_person: bool) -> Option<&'static str> {
        if by_person {
            if self.queue.controller_paused() {
                return Some(HELD_QUEUE_ERR);
            }
            if self.plan_choice_pending() {
                return Some(MODE_DECISION_PENDING);
            }
        }
        if let Some(error) = self.background_delivery.stop_latch.refusal() {
            return Some(error);
        }
        if let Some(reason) = self.sandbox_network_dispatch_blocker() {
            return Some(reason);
        }
        if input.is_blank() && !input.resume {
            return Some(EMPTY_PROMPT_ERR);
        }
        if input.mode.is_read_only()
            && self.state.mode == super::Mode::Plan
            && self.runtime_in_process
        {
            return Some(PLAN_TARGET_ERR);
        }
        if input.mode.is_planning() && input.mode != self.agent_mode_for(super::Mode::Plan) {
            return Some(PLAN_TARGET_ERR);
        }
        None
    }

    /// Admits `submission`. One that would run in Plan behind work running outside Plan waits on
    /// a person's choice, unless a controller sent it, whose `plan_choice` decides it in place
    /// of the dialog. A controller that sent none has it queued next.
    fn admit_submission(
        &mut self,
        submission: PromptSubmission,
        mut admission: PromptAdmission,
        plan_choice: Option<PlanChoice>,
    ) -> SubmitOutcome {
        if let Some(error) = self.submission_error(&submission) {
            return SubmitOutcome::Rejected(error);
        }
        if self.plan_submission_conflicts(&submission.input) {
            let chosen = submission
                .controller
                .as_ref()
                .and_then(|_| plan_choice.unwrap_or(PlanChoice::Queue).admission());
            let Some(chosen) = chosen else {
                return SubmitOutcome::NeedsModeDecision(Box::new(submission));
            };
            admission = chosen;
        }
        let controller = submission
            .controller
            .as_ref()
            .map(|controller| controller.label.clone());
        let outcome = self.submit_prepared(submission, admission);
        if let Some(label) = controller
            && matches!(
                &outcome,
                SubmitOutcome::Started(_)
                    | SubmitOutcome::Queued(_)
                    | SubmitOutcome::Replacing { .. }
            )
        {
            self.controller_notice(REMOTE_PROMPT, &label);
        }
        outcome
    }

    /// Takes what the copy of a session another host runs said of the host's queue: a refused
    /// edit flashes as the tab's own refusal does. Either moved the queue the tab shows, so the
    /// session's controllers hear of it as of a change made on the tab.
    ///
    /// A refused edit of a task's guidance comes back to the tab's unsent list, as one saved
    /// after its task ended does on the host's tab, and an editor the host would not open
    /// closes.
    pub(crate) fn hear_queue_notice(&mut self, notice: QueueNotice) {
        match notice {
            QueueNotice::TaskChanged => self.clamp_active_queue_focus(),
            QueueNotice::TaskRefused => {
                let refused = self
                    .queue
                    .remote
                    .as_ref()
                    .map(CopiedQueue::take_refused)
                    .unwrap_or_default();
                for ask in refused {
                    match ask {
                        RefusedTaskAsk::Edit { task_id, text } => {
                            let draft = InputDraft {
                                text: text.clone(),
                                paste_ranges: Vec::new(),
                            };
                            self.keep_unsent_guidance(&task_id, text, draft);
                        }
                        RefusedTaskAsk::Begin(id) => self.close_refused_task_edit(id),
                    }
                }
                self.task_guidance_refused(QueueChangeRefusal::Gone);
            }
            QueueNotice::Changed | QueueNotice::Refused => {
                self.queue.clamp_focus();
                if notice == QueueNotice::Refused {
                    self.flash(ALREADY_SENT_ERR.into());
                }
                self.announce_queue_change(None);
            }
        }
    }

    /// Where the panel of a task's chat finds the guidance waiting for it: the host's copy on a
    /// remote tab, else the session's own registry.
    pub(crate) fn task_queues(&self) -> Option<TaskQueues<'_>> {
        match &self.queue.remote {
            Some(copy) => Some(TaskQueues::Copied(copy)),
            None => self.task_guidance.as_ref().map(TaskQueues::Local),
        }
    }

    /// Keeps guidance the host never took for `task_id` in the tab's unsent list, under a
    /// fresh id.
    pub(super) fn keep_unsent_guidance(&mut self, task_id: &str, text: String, draft: InputDraft) {
        keep_unsent_edit(
            &mut self.unsent_subagent_steers,
            task_id,
            super::PendingSteer {
                id: QueueItemId::new(),
                text,
                draft,
            },
        );
    }

    /// Closes the editor the tab opened on the task guidance it shows as `id`, which the host
    /// would not open as another tab opened it first, giving the composer back its draft.
    fn close_refused_task_edit(&mut self, id: QueueItemId) {
        if let Some(editor) = self
            .queue_editor
            .take_if(|editor| matches!(editor.target, QueueTarget::Task(_)) && editor.id == id)
        {
            self.active_input_box_mut().set_state(editor.previous_input);
        }
    }

    /// Hears that the session's runtime took a person's prompt from another controller,
    /// which names that controller as a prompt submitted here does.
    pub(crate) fn hear_person_prompt(&mut self, prompter: Option<&Controller>) {
        self.rearm_background();
        if let Some(prompter) = prompter {
            self.controller_notice(REMOTE_PROMPT, &prompter.label);
        }
    }

    /// True when a submitted prompt waits in the queue instead of starting a
    /// run, which is also when it can guide or replace the current one.
    pub(super) fn prompt_defers(&self) -> bool {
        self.status == Status::Streaming
            || (self.status == Status::Idle
                && (self.has_session_work()
                    || self.queue.is_processing()
                    || !self.queue.is_empty()))
    }

    fn submit_prepared(
        &mut self,
        submission: PromptSubmission,
        admission: PromptAdmission,
    ) -> SubmitOutcome {
        if let Some(error) = self.submission_error(&submission) {
            return SubmitOutcome::Rejected(error);
        }
        let deferred = self.prompt_defers() || self.held_controller_submission(&submission);
        if deferred && !self.queue.is_connected() {
            return SubmitOutcome::Rejected(NO_QUEUE_ERR);
        }
        if self.cancelling_run.is_some()
            && (!deferred
                || (admission == PromptAdmission::Interrupt && self.replacement_item.is_none()))
        {
            return SubmitOutcome::Rejected(REPLACE_BUSY_ERR);
        }
        if submission.goal.is_some()
            && !deferred
            && let Err(error) = self.publish_conversation_permissions()
        {
            tracing::warn!(%error, "failed to initialize goal conversation permissions");
            return SubmitOutcome::Rejected(PERMISSION_PUBLISH_ERR);
        }
        if let Some(goal) = &submission.goal {
            if !self.runtime_in_process {
                self.ask_host_goal(goal.clone());
            } else if goal_admission::admit(
                &self.state.goal,
                Some(&self.state.autopilot),
                goal,
                deferred,
            )
            .is_err()
            {
                return SubmitOutcome::Rejected(GOAL_SUBMISSION_ERR);
            } else {
                self.flush_goal_log();
                self.announce_own_goal();
            }
        }
        if submission.input.mode.is_planning() && self.state.plan.is_ready() {
            self.answer_plan_escalation(ActionName::Revise);
        }
        if submission.goal.is_some() && (deferred || !self.runtime_in_process) {
            if deferred && admission == PromptAdmission::Interrupt {
                return SubmitOutcome::Replacing {
                    effects: self.replace_run_with_goal_kickoff(),
                    id: None,
                };
            }
            return SubmitOutcome::Queued(None);
        }
        if deferred {
            if admission == PromptAdmission::Interrupt {
                return self.replace_submission(submission);
            }
            match self.queue_submission(submission, admission) {
                Ok(receipt) => SubmitOutcome::Queued(Some(QueuedSubmission { receipt, admission })),
                Err(error) => SubmitOutcome::Rejected(error),
            }
        } else {
            let display = if submission.input.resume {
                String::new()
            } else {
                format_with_images(&submission.text, submission.input.images.len())
            };
            match self.start_run_effects(
                *submission.input,
                display,
                StartedBy::User,
                submission.controller,
            ) {
                Ok(effects) => SubmitOutcome::Started(effects),
                Err(error) => {
                    self.flash(error.clone());
                    SubmitOutcome::RunRefused(error)
                }
            }
        }
    }

    /// Keyboard path: nobody is around to receive an `Err`, so
    /// rejections flash on screen instead.
    pub(super) fn submit_or_queue(&mut self, msg: QueuedMessage) -> Vec<Action> {
        self.submit_or_queue_with_admission(msg, PromptAdmission::Queue)
    }

    pub(super) fn submit_or_queue_with_admission(
        &mut self,
        msg: QueuedMessage,
        admission: PromptAdmission,
    ) -> Vec<Action> {
        let outcome = self.submit_prompt_with_admission(msg, admission);
        self.handle_submit_outcome(outcome)
    }

    pub(super) fn handle_submit_outcome(&mut self, outcome: SubmitOutcome) -> Vec<Action> {
        match outcome {
            SubmitOutcome::Started(effects) | SubmitOutcome::Replacing { effects, .. } => {
                effects.into_iter().map(Into::into).collect()
            }
            SubmitOutcome::Queued(_) => vec![],
            SubmitOutcome::NeedsModeDecision(submission) => {
                let text = if let Some(goal) = &submission.goal {
                    format!("/goal {goal}")
                } else if submission.input.resume {
                    "/continue".into()
                } else {
                    submission.text.clone()
                };
                self.input_box.set_state(InputState::new(
                    InputDraft {
                        text,
                        paste_ranges: submission.paste_ranges.clone(),
                    },
                    submission.input.images.clone(),
                ));
                self.hold_plan_submission(Some(PendingPlanSubmission {
                    submission: PlanSubmissionSource::Draft(submission),
                    session: self.state.session.id,
                    generation: self.session_tasks().map(SessionTasks::generation),
                }));
                self.mode_submission.open();
                Vec::new()
            }
            SubmitOutcome::Rejected(e) => {
                self.flash(e.into());
                vec![]
            }
            SubmitOutcome::RunRefused(error) => {
                self.flash(error);
                vec![]
            }
        }
    }

    pub(super) fn submit_explicit_input(&mut self, input: AgentInput, text: String) -> Vec<Action> {
        let outcome = self.admit_submission(
            PromptSubmission {
                input: Box::new(input),
                prepared: false,
                text,
                paste_ranges: Vec::new(),
                goal: None,
                controller: None,
            },
            PromptAdmission::Queue,
            None,
        );
        self.handle_submit_outcome(outcome)
    }

    pub(super) fn handle_mode_submission(&mut self, action: ModeSubmissionAction) -> Vec<Action> {
        let choice = match action {
            ModeSubmissionAction::Consumed => return Vec::new(),
            ModeSubmissionAction::Copy(text) => {
                self.copy_to_clipboard(&text);
                return Vec::new();
            }
            ModeSubmissionAction::Close => ModeSubmissionChoice::KeepEditing,
            ModeSubmissionAction::Select(choice) => choice,
        };
        self.mode_submission.close();
        let Some(pending) = self.hold_plan_submission(None) else {
            return Vec::new();
        };
        if matches!(choice, ModeSubmissionChoice::KeepEditing) {
            return Vec::new();
        }
        if pending.session != self.state.session.id
            || pending.generation != self.session_tasks().map(SessionTasks::generation)
        {
            self.flash(MODE_DECISION_STALE.into());
            return Vec::new();
        }
        let admission = match choice {
            ModeSubmissionChoice::Queue => PromptAdmission::Queue,
            ModeSubmissionChoice::Stop => PromptAdmission::Interrupt,
            ModeSubmissionChoice::KeepEditing => unreachable!(),
        };
        let submission = match pending.submission {
            PlanSubmissionSource::Draft(submission) => submission,
            PlanSubmissionSource::Queued(id) => {
                if matches!(choice, ModeSubmissionChoice::Queue) {
                    self.queue.set_admission(id, PromptAdmission::Queue);
                    return Vec::new();
                }
                return self.replace_queued_submission(id);
            }
        };
        let outcome = self.submit_prepared(*submission, admission);
        if !matches!(outcome, SubmitOutcome::Rejected(_)) {
            self.input_box.discard();
        }
        self.handle_submit_outcome(outcome)
    }

    pub(super) fn submit_goal(&mut self, condition: &str) -> Vec<Action> {
        let outcome = self.admit_goal(condition);
        self.handle_submit_outcome(outcome)
    }

    pub(crate) fn admit_goal(&mut self, condition: &str) -> SubmitOutcome {
        let msg = QueuedMessage {
            text: condition.to_owned(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        };
        let mut submission = self.prepare_submission(msg);
        submission.goal = Some(condition.into());
        submission
            .input
            .preamble
            .push(goal_admission::kickoff_preamble(condition));
        self.admit_submission(submission, PromptAdmission::Queue, None)
    }

    /// Tells the session's controllers, the tab among them, the goal the tab admitted itself.
    /// With no runtime to tell them, the tab shows it at once.
    fn announce_own_goal(&mut self) {
        if self.session_runtime.is_none() {
            return self.show_own_goal();
        }
        self.ask_runtime_then(
            |reply| SessionCommand::Goal(GoalRequest::Announce { reply }),
            |app, announced| {
                if let Err(error) = announced {
                    tracing::warn!(%error, "failed to announce the goal the tab set");
                    app.show_own_goal();
                }
            },
        );
    }

    /// Has the host a joined tab's session runs on admit `condition`, which starts or defers the
    /// goal's first run itself and tells every controller, the tab among them. The tab's copy of
    /// the goal is the host's, so the tab never admits the goal in it.
    fn ask_host_goal(&mut self, condition: String) {
        self.ask_runtime_then(
            |reply| SessionCommand::Goal(GoalRequest::Set { condition, reply }),
            |app, admitted| match admitted {
                Ok(GoalAdmission::Refused(refusal)) => app.flash(refusal_text(refusal)),
                Ok(GoalAdmission::Started { .. } | GoalAdmission::Pending) => {}
                Err(error) => app.flash(error.to_string()),
            },
        );
    }

    fn show_own_goal(&mut self) {
        if let Some(condition) = self.state.goal.active_condition() {
            self.show_goal_set(condition);
        }
    }

    /// Shows the goal the session pursues now, and that its first run waits on the work in
    /// hand when it does.
    pub(super) fn show_goal_set(&mut self, condition: String) {
        self.shown_goal = Some(condition);
        self.flash(GOAL_SET.into());
        if self.state.goal.kickoff_pending() {
            self.main_chat().push(DisplayMessage::new(
                DisplayRole::Notice,
                GOAL_KICKOFF_NOTICE.into(),
            ));
        }
    }

    pub(super) fn show_goal_cleared(&mut self) {
        let message = match self.shown_goal.take() {
            Some(condition) => format!("{GOAL_CLEARED}: {condition}"),
            None => GOAL_CLEARED.into(),
        };
        self.flash(message);
    }

    /// Deferred path: the agent is busy, so park the message and let
    /// `QueueItemConsumed` draw it once the agent picks it up. Returns
    /// false when there is no shared queue, meaning the message was dropped.
    #[cfg(test)]
    pub(super) fn queue_and_notify(&mut self, msg: QueuedMessage) -> bool {
        self.queue_with_admission(msg, PromptAdmission::Queue)
    }

    pub(super) fn queue_with_admission(
        &mut self,
        msg: QueuedMessage,
        admission: PromptAdmission,
    ) -> bool {
        let submission = self.prepare_submission(msg);
        self.queue_submission(submission, admission).is_ok()
    }

    fn queue_submission(
        &mut self,
        submission: PromptSubmission,
        admission: PromptAdmission,
    ) -> Result<QueueReceipt, &'static str> {
        let shared = self.queue.shared.clone().ok_or(NO_QUEUE_ERR)?;
        if self.automatic_wakes_suppressed {
            self.rearm_background();
        }
        self.human_input();
        let _changing = self.queue.changing();
        let _dispatch = shared.sender().lock_dispatch();
        let input = self.queue.remote.as_ref().map(|_| submission.input.clone());
        let id = shared
            .push(submission.into_queue_item(admission))
            .map_err(queue_refusal)?;
        if let Some(input) = input {
            self.queue.ask_host(QueueAsk::Submit {
                id,
                input,
                admission,
                displayed: false,
            });
        }
        let position = shared
            .sender()
            .panel_entries()
            .iter()
            .position(|entry| entry.id == id)
            .ok_or(NO_QUEUE_ERR)?
            + 1;
        Ok(QueueReceipt { id, position })
    }

    fn replace_submission(&mut self, submission: PromptSubmission) -> SubmitOutcome {
        let Some(shared) = self.queue.shared.clone() else {
            return SubmitOutcome::Rejected(NO_QUEUE_ERR);
        };
        let asked = self.queue.remote.as_ref().map(|_| submission.input.clone());
        let ask_host = |queue: &MessageQueue, id| {
            if let Some(input) = asked.clone() {
                queue.ask_host(QueueAsk::Submit {
                    id,
                    input,
                    admission: PromptAdmission::Interrupt,
                    displayed: false,
                });
            }
        };
        let mut replacement = submission.into_queue_item(PromptAdmission::Interrupt);
        if self.replacement_item.is_some() {
            match shared.update_interrupt(replacement) {
                Ok(id) => {
                    ask_host(&self.queue, id);
                    self.replacement_item = Some(id);
                    return SubmitOutcome::Replacing {
                        effects: Vec::new(),
                        id: Some(id),
                    };
                }
                Err(item) => {
                    replacement = *item;
                    self.replacement_item = None;
                    self.cancelling_run = None;
                }
            }
        }
        if self.cancelling_run.is_some() {
            return SubmitOutcome::Rejected(REPLACE_BUSY_ERR);
        }
        let cancelled_run = self.run_id;
        let replacement_run = cancelled_run + 1;
        self.stop_background_work();
        let (id, active) = match shared.replace_running(replacement) {
            Ok(replaced) => replaced,
            Err(error) => return SubmitOutcome::Rejected(queue_refusal(error)),
        };
        ask_host(&self.queue, id);
        // A joined tab's own queue runs nothing: the run it shows streaming is its host's.
        let active = active || (!self.runtime_in_process && self.status == Status::Streaming);
        let cancelled_run = self.begin_main_cancel(true, active);
        debug_assert_eq!(self.run_id, replacement_run);
        self.replacement_item = Some(id);
        SubmitOutcome::Replacing {
            effects: vec![SubmissionEffect::CancelRun {
                run_id: cancelled_run,
            }],
            id: Some(id),
        }
    }

    /// Stops the current run for a goal that replaces it. The goal's first run
    /// is owed, not queued, so it starts once the stop has settled.
    fn replace_run_with_goal_kickoff(&mut self) -> Vec<SubmissionEffect> {
        let shared = self.queue.sender().cloned();
        let _dispatch = shared.as_ref().map(QueueSender::lock_dispatch);
        self.stop_background_work();
        let await_terminal = self.status == Status::Streaming && self.queue.is_processing();
        let cancelled_run = self.begin_main_cancel(true, await_terminal);
        if await_terminal {
            self.goal_replaces_run = true;
        } else {
            self.status = Status::Idle;
            self.rearm_background();
        }
        vec![SubmissionEffect::CancelRun {
            run_id: cancelled_run,
        }]
    }

    /// Push restored queue items only here, never in `restore_display`: on
    /// load/rewind the display is restored before `respawn` swaps the shared
    /// queue, so pushing earlier would fill a queue that is about to die.
    ///
    /// A restore from the stored session holds every saved prompt: the run it
    /// was queued behind is gone, so only the user decides when it is sent. A
    /// live respawn keeps its queue live and its held prompts held.
    pub(crate) fn flush_restored_queue(&mut self) {
        // The live queue owns the prompts from here on, so the recovery
        // snapshot must stop overriding it on save.
        self.recoverable_queue.clear();
        self.recoverable_queue_together = false;
        let meta = &self.state.session.meta;
        // Read, not taken: the live queue is what the next checkpoint mirrors
        // back into the session, so emptying it here changes nothing on disk.
        let mut queued: Vec<PendingPrompt> = meta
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
            })
            .collect();
        let restoring = mem::take(&mut self.queue.hold_next_restore);
        let Some(shared) = self.queue.shared.clone() else {
            return;
        };
        if restoring {
            shared.discard_held();
            shared.restore(meta);
            queued.clear();
            self.queue.clamp_focus();
        }
        let delivery = if self.state.session.meta.queued_messages_together {
            QueueDelivery::TogetherNextTurn
        } else {
            QueueDelivery::Separate
        };
        let entries: Vec<_> = queued
            .into_iter()
            .map(|prompt| {
                let admission = prompt.admission;
                self.restored_submission(prompt).into_queue_item(admission)
            })
            .collect();
        if !entries.is_empty() && self.automatic_wakes_suppressed {
            self.rearm_background();
        }
        let ready = self.status == Status::Idle
            && !self.awaiting_input()
            && !self.has_session_work()
            && !self.automatic_wakes_suppressed
            && self.shell.active_ids().is_empty();
        if ready && !entries.is_empty() {
            self.status = Status::Streaming;
        }
        shared.restore_pending(entries, delivery, ready);
    }

    /// A saved prompt as a submission against the session as it is now, in
    /// the mode it was queued in.
    fn restored_submission(&mut self, prompt: PendingPrompt) -> PromptSubmission {
        let mode = prompt.mode.map_or(self.state.mode, Into::into);
        if mode == super::Mode::Plan && matches!(self.state.plan, super::mode::PlanState::None) {
            let selected = self.state.mode;
            self.enter_plan();
            self.state.mode = selected;
        }
        let mut submission = self.prepare_submission(QueuedMessage {
            mentions: self.scan_mentions(&prompt.text),
            commits: self.scan_commits(&prompt.text),
            text: prompt.text,
            images: prompt.images,
            paste_ranges: prompt.paste_ranges,
        });
        submission.input.mode = self.agent_mode_for(mode);
        submission.controller = prompt.controller;
        submission
    }

    /// Sends a held prompt on as one queued now, which the session starts at once when it is
    /// idle. A prompt restored without its input is drafted against the session as it is now.
    pub(super) fn send_held_queue_item(&mut self, id: QueueItemId) -> Vec<Action> {
        let Some(held) = self.held_submission(id) else {
            self.flash(ALREADY_SENT_ERR.into());
            return Vec::new();
        };
        if let Some(error) = self.submission_error(&held.submission) {
            self.flash(error.into());
            return Vec::new();
        }
        if held.submission.controller.is_none()
            && self.plan_submission_conflicts(&held.submission.input)
        {
            self.queue.remove_id(id);
            return self.handle_submit_outcome(SubmitOutcome::NeedsModeDecision(Box::new(
                held.submission,
            )));
        }
        match self.release_held(id, held) {
            Ok(()) => {}
            Err(ControlError::QueueRefused(QueueChangeRefusal::NotHeld)) => {
                self.flash(ALREADY_SENT_ERR.into());
            }
            Err(error) => self.flash(queue_refusal(error).into()),
        }
        Vec::new()
    }

    /// Sends the held prompt `id` on as Send now does, for a controller, which cannot make the
    /// Plan choice Send now asks a person for, so a mode conflict refuses it.
    pub(crate) fn send_held_for_controller(&mut self, id: QueueItemId) -> Result<(), ControlError> {
        if self.queue.remote.is_some() {
            return Err(ControlError::Unsupported(UnsupportedControl::QueuedPrompts));
        }
        let held = self
            .held_submission(id)
            .ok_or(QueueChangeRefusal::NotHeld)?;
        if self.plan_submission_conflicts(&held.submission.input) {
            return Err(QueueChangeRefusal::PlanChoice.into());
        }
        if let Some(error) = self.submission_error(&held.submission) {
            return Err(controller_refusal(error));
        }
        self.release_held(id, held)
            .map_err(ControlError::as_queue_refusal)
    }

    /// What sending the held prompt `id` on submits. A prompt restored without its input is
    /// drafted against the session as it is now.
    fn held_submission(&mut self, id: QueueItemId) -> Option<HeldSubmission> {
        let (prompt, input) = self.queue.shared.as_ref()?.held(id)?;
        let drafted = input.is_none();
        let submission = match input {
            Some(input) => PromptSubmission {
                input: Box::new(input),
                prepared: true,
                text: prompt.text,
                paste_ranges: prompt.paste_ranges,
                goal: None,
                controller: prompt.controller,
            },
            None => self.restored_submission(prompt),
        };
        Some(HeldSubmission {
            submission,
            drafted,
        })
    }

    fn release_held(&mut self, id: QueueItemId, held: HeldSubmission) -> Result<(), ControlError> {
        let HeldSubmission {
            submission,
            drafted,
        } = held;
        let shared = self
            .queue
            .shared
            .clone()
            .ok_or(QueueChangeRefusal::Closed)?;
        if drafted && !shared.edit_prepared(id, *submission.input) {
            return Err(QueueChangeRefusal::NotHeld.into());
        }
        if !self.queue.release_item(id)? {
            return Err(QueueChangeRefusal::NotHeld.into());
        }
        Ok(())
    }

    pub(super) fn queue_compact(&mut self) {
        let Some(shared) = &self.queue.shared else {
            return;
        };
        if let Err(error) = shared.compact(None, None) {
            self.flash(queue_refusal(error).into());
        }
    }

    /// Agent reached a deferred message: time to draw the bubble. The run it starts already
    /// began as the session reported starting it. Immediate-dispatch items skip this event,
    /// so no dedup needed.
    pub(super) fn on_queue_item_consumed(
        &mut self,
        id: QueueItemId,
        display: String,
        images: Arc<[ImageSource]>,
    ) {
        self.settle_replacement(|replacement| replacement == id);
        self.queue.clamp_focus();
        self.main_chat().show_user_prompt(display, images);
    }

    pub(super) fn on_queue_batch_consumed(&mut self, items: &[caudra_agent::QueueConsumedItem]) {
        self.settle_replacement(|replacement| items.iter().any(|item| item.id == replacement));
        self.queue.clamp_focus();
        self.main_chat().show_consumed_prompts(items);
    }

    /// Ends the cancel an interrupt started once its replacement is taken.
    fn settle_replacement(&mut self, taken: impl Fn(QueueItemId) -> bool) {
        if self.replacement_item.is_some_and(taken) {
            self.replacement_item = None;
            self.cancelling_run = None;
            self.rearm_background();
        }
    }

    /// Immediate path: kick off the agent and draw the bubble in the same
    /// frame, so the user sees their message land where it will stay.
    #[cfg(test)]
    pub(super) fn start_from_queue(&mut self, msg: &QueuedMessage) -> Vec<Action> {
        let display = format_with_images(&msg.text, msg.images.len());
        let input = self.build_agent_input(msg);
        self.start_run(input, display, StartedBy::User)
    }

    pub(crate) fn start_mailbox_run(
        &mut self,
        preamble: Vec<caudra_providers::Message>,
        started_by: StartedBy,
    ) -> Vec<Action> {
        if self.wakes_held() || self.status != Status::Idle {
            return Vec::new();
        }
        let mut input = self.continuation_input();
        input.preamble = preamble;
        self.start_run(input, String::new(), started_by)
    }

    /// Whether the last run died mid-turn and left a transcript a resume can pick back up. The
    /// agent closes such a run on a marker, so the marker at the tail is the signal; an error
    /// that landed before the turn wrote anything leaves none and there is nothing to offer.
    pub(super) fn died_mid_turn(&self) -> bool {
        self.shared_history.as_ref().is_some_and(|history| {
            matches!(
                history.load().messages.last().map(|item| &item.kind),
                Some(HistoryItemKind::User { text, .. }) if is_run_failure_marker(text)
            )
        })
    }

    /// Resumes with no turn of its own, so nothing the user did not type
    /// reaches the transcript. What the request tail still needs is the
    /// agent's call, since it is the only side that owns history.
    pub(super) fn continue_run(&mut self) -> Vec<Action> {
        if (self.interrupted.is_some() || self.remote_resume.is_some())
            && self.status == Status::Idle
        {
            return self.resume_interrupted();
        }
        if self.cancelling_run.is_some()
            || (self.status == Status::Streaming
                && !(self.state.mode == super::Mode::Plan
                    && !self.execution_agent_mode().is_planning()))
        {
            self.flash(CONTINUE_BUSY_ERR.into());
            return Vec::new();
        }
        if self
            .shared_history
            .as_ref()
            .is_none_or(|history| history.load().messages.is_empty())
        {
            self.flash(CONTINUE_EMPTY_ERR.into());
            return Vec::new();
        }
        let mut input = self.build_agent_input(&QueuedMessage {
            text: String::new(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        });
        input.resume = true;
        self.submit_explicit_input(input, String::new())
    }

    /// The one place a fresh run starts: every path that emits
    /// `Action::SendMessage` must go through here so `run_id` bumps exactly
    /// once per run.
    pub(super) fn start_run(
        &mut self,
        input: AgentInput,
        display: String,
        started_by: StartedBy,
    ) -> Vec<Action> {
        match self.start_run_effects(input, display, started_by, None) {
            Ok(effects) => effects.into_iter().map(Into::into).collect(),
            Err(error) => {
                self.flash(error);
                Vec::new()
            }
        }
    }

    fn start_run_effects(
        &mut self,
        input: AgentInput,
        display: String,
        started_by: StartedBy,
        controller: Option<Controller>,
    ) -> Result<Vec<SubmissionEffect>, String> {
        self.admit_run()?;
        Ok(self.start_admitted_run_effects(input, display, started_by, controller))
    }

    pub(crate) fn check_run_admission(&self) -> Result<(), String> {
        if self.being_removed {
            return Err(BEING_REMOVED.into());
        }
        if let Some(reason) = self.sandbox_network_dispatch_blocker() {
            return Err(reason.into());
        }
        if self.cancelling_run.is_some() {
            return Err(super::REVERT_BUSY_MSG.into());
        }
        Ok(())
    }

    pub(crate) fn admit_run(&mut self) -> Result<(), String> {
        self.check_run_admission()?;
        // The turn is what earns this session its row, and a conversation
        // grant cannot be published before there is one.
        self.publish_conversation_permissions()
            .map_err(|error| format!("{PERMISSION_PUBLISH_ERR}: {error}"))
    }

    pub(super) fn start_admitted_run(
        &mut self,
        input: AgentInput,
        display: String,
        started_by: StartedBy,
    ) -> Vec<Action> {
        self.start_admitted_run_effects(input, display, started_by, None)
            .into_iter()
            .map(Into::into)
            .collect()
    }

    fn start_admitted_run_effects(
        &mut self,
        input: AgentInput,
        display: String,
        started_by: StartedBy,
        controller: Option<Controller>,
    ) -> Vec<SubmissionEffect> {
        if !mem::take(&mut self.run_id_issued) {
            self.run_id += 1;
        }
        self.own_run = Some(self.run_id);
        self.begin_run(
            started_by,
            !input.message.is_empty() || !input.images.is_empty() || input.resume,
        );
        if !display.is_empty() {
            let images = Arc::from(input.images.as_slice());
            self.main_chat().show_user_prompt(display, images);
        }
        vec![SubmissionEffect::SendInput {
            input: Box::new(input),
            controller,
        }]
    }

    /// A run the session started without the app begins in the app as one the app starts does.
    pub(super) fn begin_session_run(&mut self, run_id: u64, started_by: StartedBy) {
        self.run_id = run_id;
        self.run_id_issued = false;
        self.begin_run(started_by, false);
    }

    /// What a starting run changes in the app, `from_user` when a person's input starts it.
    fn begin_run(&mut self, started_by: StartedBy, from_user: bool) {
        let implements = started_by == StartedBy::Autopilot;
        self.open_run(started_by == StartedBy::Resume);
        self.background_delivery.invalidate();
        if from_user {
            self.rearm_background();
            self.human_input();
        }
        self.automation_run_started(started_by);
        self.goal_deferred = false;
        self.autopilot_checkin_due = false;
        self.state.goal.end_wait();
        self.clear_exit_request();
        // New work supersedes text held for recovery after an agent error.
        self.recoverable_queue.clear();
        self.recoverable_queue_together = false;
        // Streaming from here, so the spinner runs and a second submit queues
        // instead of racing a second run.
        self.status = Status::Streaming;
        // No workspace capture here: the agent takes one behind the first tool
        // call that could change a file, so a turn that only reads or only
        // talks costs nothing and the run starts without waiting on a walk.
        self.fire_session_autocmd("TurnStart", serde_json::json!({}));
        // Any other run's start leaves the plan autopilot chose to the user.
        let host_implements = mem::take(&mut self.host_implements);
        let implemented = self
            .implementing
            .take()
            .or_else(|| host_implements.then(|| self.snapshot_plan().ok()).flatten());
        if let Some(snapshot) = implemented
            && implements
        {
            self.leave_plan();
            self.main_chat()
                .push(DisplayMessage::plan(snapshot.content, snapshot.source));
        }
    }
}

fn swap_pending(
    items: &mut std::collections::VecDeque<super::PendingSteer>,
    id: QueueItemId,
    up: bool,
) -> bool {
    let Some(index) = items.iter().position(|item| item.id == id) else {
        return false;
    };
    let neighbor = if up {
        index.checked_sub(1)
    } else {
        (index + 1 < items.len()).then_some(index + 1)
    };
    let Some(neighbor) = neighbor else {
        return false;
    };
    items.swap(index, neighbor);
    true
}

fn remove_pending(
    queues: &mut std::collections::HashMap<String, std::collections::VecDeque<super::PendingSteer>>,
    task_id: &str,
    id: QueueItemId,
) -> bool {
    let Some(items) = queues.get_mut(task_id) else {
        return false;
    };
    let Some(index) = items.iter().position(|item| item.id == id) else {
        return false;
    };
    items.remove(index);
    if items.is_empty() {
        queues.remove(task_id);
    }
    true
}

/// Saves `edited` over the unsent item under its id, or adds it when the task ended before its
/// withdrawal reached the tab.
fn keep_unsent_edit(
    queues: &mut std::collections::HashMap<String, std::collections::VecDeque<super::PendingSteer>>,
    task_id: &str,
    edited: super::PendingSteer,
) {
    let items = queues.entry(task_id.to_owned()).or_default();
    match items.iter_mut().find(|item| item.id == edited.id) {
        Some(item) => *item = edited,
        None => items.push_back(edited),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use caudra_agent::session::control::{
        CancelTarget, ControlCapabilities, Controller, SessionCommand, SessionController,
        SessionRequest,
    };
    use caudra_agent::session::scheduler::STOP_FAILED_REFUSAL;
    use caudra_agent::{AgentMode, McpPromptRef, PromptAdmission};
    use caudra_providers::{DocumentSource, Message};
    use caudra_storage::id::{ControllerId, MessageId};
    use caudra_storage::sessions::{SessionMeta, StoredMode, StoredQueuedPrompt};
    use test_case::test_case;

    use super::{
        QueueItem, QueueItemId, QueueLane, QueuedMessage, QueuedSubmission, SubmitOutcome,
        Submitting,
    };
    use crate::agent::shared_queue;
    use crate::app::App;
    use crate::app::session::ClientStateSink;
    use crate::app::tests::test_app;
    use crate::app::{Mode, Status};
    use crate::components::DisplayRole;

    const TEXT: &str = "prepared prompt";
    const EDITED: &str = "edited prompt";
    const CONTROLLER: &str = "remote editor";
    const DOCUMENT: &str = "held.pdf";
    const DOCUMENT_DATA: &str = "JVBERi0=";
    const PROMPT: &str = "test:held";
    const EXPECTED_QUEUED: &str = "prepared input was not queued";
    const EXPECTED_MESSAGE: &str = "held input was not delivered";
    const RUNTIME_LATCH_IGNORED: &str =
        "while the runtime's last stop failed, a submission is refused and Esc retries the stop";

    fn typed(text: &str) -> QueuedMessage {
        QueuedMessage {
            text: text.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        }
    }

    #[test_case(false; "a_stop_that_went_through")]
    #[test_case(true; "a_failed_stop")]
    fn the_runtimes_failed_stop_refuses_a_submission_until_esc_retries_it(latched: bool) {
        let (control, requests) = SessionController::channel(ControlCapabilities::all());
        let mut app = test_app();
        app.state.mode = Mode::Build;
        app.session_runtime = Some(Arc::new(control));
        if latched {
            app.background_delivery.stop_latch.settle_for_test(false);
        }

        let outcome = app.submit_prompt(typed(TEXT));
        let refusal = app.submission_refusal();
        let runtime_refusals = [Submitting::Goal, Submitting::Prompt].map(|kind| refusal(kind));
        let shown = app.run_id;
        let cancelled = app.handle_cancel();

        let refused = matches!(outcome, SubmitOutcome::Rejected(STOP_FAILED_REFUSAL));
        let stop_targets: Vec<CancelTarget> = requests
            .try_iter()
            .filter_map(|request| match request {
                SessionRequest::Command(SessionCommand::CancelRun { target, .. }) => Some(target),
                _ => None,
            })
            .collect();
        let stop_aimed_at = if latched {
            CancelTarget::Current
        } else {
            CancelTarget::Run(shown)
        };
        assert_eq!(refused, latched, "{RUNTIME_LATCH_IGNORED}");
        assert_eq!(
            runtime_refusals,
            [latched.then_some(STOP_FAILED_REFUSAL); 2],
            "{RUNTIME_LATCH_IGNORED}"
        );
        assert_eq!(stop_targets, [stop_aimed_at], "{RUNTIME_LATCH_IGNORED}");
        assert_eq!(cancelled.is_empty(), latched, "{RUNTIME_LATCH_IGNORED}");
    }

    /// Holds `text`, saved in `mode`, in the app's queue as a reopened session brings it back.
    fn hold_restored(app: &App, text: &str, mode: Option<StoredMode>) -> QueueItemId {
        app.queue.shared.as_ref().unwrap().restore(&SessionMeta {
            held_queued_messages: vec![StoredQueuedPrompt {
                text: text.into(),
                mode,
                images: Vec::new(),
                paste_ranges: Vec::new(),
            }],
            ..SessionMeta::default()
        });
        held_ids(app)[0]
    }

    fn held_ids(app: &App) -> Vec<QueueItemId> {
        app.queue
            .snapshot_entries()
            .into_iter()
            .filter(|entry| entry.lane == QueueLane::Held)
            .map(|entry| entry.id)
            .collect()
    }

    #[test_case(false; "accepted")]
    #[test_case(true; "rejected")]
    fn only_accepted_remote_prompts_get_a_controller_notice(rejected: bool) {
        let mut app = test_app();
        app.state.mode = Mode::Build;
        app.status = Status::Streaming;
        let (queue, _receiver) = shared_queue::queue();
        app.queue.set_shared(queue);
        let message = QueuedMessage {
            text: if rejected { String::new() } else { TEXT.into() },
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        };
        let controller = Controller {
            id: ControllerId::generate(),
            label: CONTROLLER.into(),
        };
        let outcome =
            app.submit_controller_prompt(message, PromptAdmission::Queue, Some(controller), None);
        assert_eq!(matches!(outcome, SubmitOutcome::Rejected(_)), rejected);
        let expected = format!("{} in ADE · {CONTROLLER}", super::REMOTE_PROMPT);
        let chat = app.main_chat();
        let notices = (0..chat.message_count())
            .filter_map(|index| chat.message_at(index))
            .filter(|message| message.role == DisplayRole::Notice && message.text == expected)
            .count();
        assert_eq!(notices, usize::from(!rejected));
    }

    #[test]
    fn a_runtime_keeping_client_state_gets_the_picked_mode_and_held_prompts() {
        const KEPT: &str =
            "the runtime writing a tab's record must get the mode it picked and what it holds";
        let (control, requests) = SessionController::channel(ControlCapabilities::all());
        let mut app = test_app();
        app.client_state_sink = Some(ClientStateSink::new(Arc::new(control)));
        hold_restored(&app, TEXT, None);
        let picked = match app.state.applied_mode {
            Mode::Build => Mode::Plan,
            Mode::Plan => Mode::Build,
        };
        app.select_mode(picked);
        app.checkpoint_with(Duration::ZERO);

        let state = requests
            .try_iter()
            .filter_map(|request| match request {
                SessionRequest::Command(SessionCommand::SaveClientState { state, .. }) => {
                    Some(*state)
                }
                _ => None,
            })
            .last()
            .expect(KEPT);
        assert_eq!(state.mode, Some(StoredMode::from(picked)), "{KEPT}");
        let mut saved = SessionMeta::default();
        app.queue.shared.as_ref().unwrap().save(&mut saved);
        assert_eq!(
            saved
                .held_queued_messages
                .iter()
                .map(|prompt| prompt.text.as_str())
                .collect::<Vec<_>>(),
            [TEXT],
            "{KEPT}"
        );
    }

    #[test]
    fn editing_a_restored_draft_uses_native_settings_and_its_held_mode() {
        let mut app = test_app();
        let (queue, _) = shared_queue::queue();
        app.queue.set_shared(queue);
        let id = hold_restored(&app, TEXT, Some(StoredMode::Build));
        let mut replacement = app.build_agent_input(&QueuedMessage {
            text: EDITED.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        });
        replacement.fast = !app.state.fast;
        replacement.message_id = Some(MessageId::generate());
        assert!(app.edit_main_queue_item(id, Box::new(replacement)));
        let (_, input) = app.queue.shared.as_ref().unwrap().held(id).unwrap();
        let input = input.unwrap();
        assert_eq!(input.mode, AgentMode::Build);
        assert_eq!(input.fast, app.state.fast);
        assert!(input.message_id.is_none());
        assert_eq!(input.message, EDITED);
    }

    #[test_case(false; "with_text")]
    #[test_case(true; "document_only")]
    fn one_shot_edit_replaces_held_content_without_reassigning_its_identity(document_only: bool) {
        let mut app = test_app();
        app.state.mode = Mode::Build;
        app.status = Status::Streaming;
        let (queue, receiver) = shared_queue::queue();
        app.queue.set_shared(queue);
        let message = QueuedMessage {
            text: TEXT.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        };
        let mut input = app.build_agent_input(&message);
        input.message_id = Some(MessageId::generate());
        let original = input.clone();
        let controller = Controller {
            id: ControllerId::generate(),
            label: CONTROLLER.into(),
        };
        let SubmitOutcome::Queued(Some(QueuedSubmission { receipt, .. })) = app
            .submit_prepared_prompt(
                Box::new(input),
                PromptAdmission::Queue,
                Some(controller.clone()),
                None,
            )
        else {
            panic!("{EXPECTED_QUEUED}");
        };
        assert!(app.queue.hold_item(receipt.id));
        let mut replacement = original.clone();
        replacement.message = if document_only {
            String::new()
        } else {
            EDITED.into()
        };
        replacement.message_id = Some(MessageId::generate());
        replacement.fast = !original.fast;
        replacement.documents.push(DocumentSource {
            url: DOCUMENT.into(),
            filename: Some(DOCUMENT.into()),
            page_count: 1,
            stored: None,
            data: Some(DOCUMENT_DATA.into()),
        });
        let expected = replacement.clone();
        assert!(app.queue.edit_prepared(receipt.id, Box::new(replacement)));
        assert!(receiver.claim_idle(app.queue.generation()).is_empty());
        assert_eq!(held_ids(&app), [receipt.id]);
        let (prompt, input) = app.queue.shared.as_ref().unwrap().held(receipt.id).unwrap();
        assert_eq!(prompt.controller.as_ref(), Some(&controller));
        assert_eq!(prompt.text, expected.message);
        let input = input.unwrap();
        assert_eq!(input.message_id, original.message_id);
        assert_eq!(input.fast, original.fast);
        assert_eq!(input.documents, expected.documents);
    }

    #[test_case(false; "held")]
    #[test_case(true; "edited_while_held")]
    fn held_prepared_inputs_keep_documents_preamble_prompt_and_identity(edit: bool) {
        let mut app = test_app();
        app.state.mode = Mode::Build;
        app.status = Status::Streaming;
        let (queue, receiver) = shared_queue::queue();
        app.queue.set_shared(queue);
        let message = QueuedMessage {
            text: TEXT.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        };
        let mut input = app.build_agent_input(&message);
        input.message_id = Some(MessageId::generate());
        input.documents.push(DocumentSource {
            url: DOCUMENT.into(),
            filename: Some(DOCUMENT.into()),
            page_count: 1,
            stored: None,
            data: Some(DOCUMENT_DATA.into()),
        });
        input.preamble.push(Message::user(TEXT.into()));
        input.prompt = Some(Box::new(McpPromptRef {
            qualified_name: PROMPT.into(),
            arguments: Default::default(),
        }));
        let expected = input.clone();
        let SubmitOutcome::Queued(Some(QueuedSubmission { receipt, .. })) = app
            .submit_prepared_prompt(
                Box::new(input),
                PromptAdmission::Queue,
                Some(Controller {
                    id: ControllerId::generate(),
                    label: CONTROLLER.into(),
                }),
                None,
            )
        else {
            panic!("{EXPECTED_QUEUED}");
        };
        assert!(app.queue.hold_item(receipt.id));
        if edit {
            assert!(app.queue.finish_edit(
                receipt.id,
                QueuedMessage {
                    text: EDITED.into(),
                    ..message
                }
            ));
        }
        app.send_held_queue_item(receipt.id);
        assert!(app.queue.held_prompts().next().is_none());
        let claimed = receiver.claim_idle(app.queue.generation());
        let [
            (
                _,
                QueueItem::Message {
                    input, controller, ..
                },
            ),
        ] = claimed.as_slice()
        else {
            panic!("{EXPECTED_MESSAGE}");
        };
        assert_eq!(input.message, if edit { EDITED } else { TEXT });
        assert_eq!(input.message_id, expected.message_id);
        assert_eq!(input.documents, expected.documents);
        assert_eq!(
            serde_json::to_value(&input.preamble).unwrap(),
            serde_json::to_value(&expected.preamble).unwrap()
        );
        assert_eq!(input.prompt.as_ref().unwrap().qualified_name, PROMPT);
        assert_eq!(controller.as_ref().unwrap().label, CONTROLLER);
    }
}
