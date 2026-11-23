//! A task is an agent chat or a supervised shell job. The main chat
//! goes by [`MAIN_TASK_ID`] and carries no status, since its work is the
//! session's own and `caudra.session.live()` already reports that. The
//! `/tasks` picker lists agents only; shell commands have their own modal.
//!
//! Both `caudra.task.list()` and the `TaskStatusChanged` autocmd serialize the
//! types below, so the two can never spell a status differently.

use caudra_agent::background::{SessionWork, ShellSnapshot, TaskSnapshot, continuable_state};
use caudra_agent::session::control::{
    ContinuationOutcome, ControlError, ControlReply, QueuedMessage, SessionCommand,
    TASK_UNAVAILABLE, TaskFuture, TaskGuideReceipt, TaskGuideState, TaskOperation, TaskTarget,
};
#[cfg(test)]
pub(crate) use caudra_agent::session::scheduler::WAKES_SUPPRESSED_RUN_CANCELLED;
pub(crate) use caudra_agent::session::scheduler::{
    WAKES_SUPPRESSED_RUNTIME_FAILED, WAKES_SUPPRESSED_STOP_FAILED, WAKES_SUPPRESSED_STOP_REQUESTED,
};
use caudra_agent::types::BACKGROUND_EVENT_RUN_ID;
use caudra_agent::{AgentEvent, Envelope, SubagentInfo, TaskCard, TaskProvenance};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use caudra_storage::background::{JobKind, JobOwner};
use caudra_storage::id::SessionId;
use caudra_storage::messages::{Commission, CommissionState};
use caudra_terminal_host::status::PaneSubagent;
use caudra_workflow::{AgentRosterEntry, RosterState, RunSnapshot, RunStatus};
use flume::{Receiver, TryRecvError};
use serde::Serialize;
use tracing::warn;

use crate::app::App;
use crate::app::session_tasks::SessionTasks;

use crate::components::command::words::{BACKGROUND_ARG, CANCEL_ARG, LIST_ARG, STATUS_ARG};
use crate::components::commission_watch::{WatchRequest, assignee_name};
use crate::components::input::{InputState, Submission};
use crate::components::shell_modal;
use crate::components::task_picker::TaskPickerAction;
use crate::components::{Action, DisplayRole};
use crate::input_document::InputDraft;
use crate::repaint::Dirty;

pub(crate) const MAIN_TASK_ID: &str = "main";
const MILLIS_PER_SECOND: u64 = 1_000;
const UNKNOWN_TASK_ERR: &str = "unknown task: ";
const TASK_NOUN: &str = "task";
const TASKS_NOUN: &str = "tasks";
const TASK_USAGE: &str = "Usage: /tasks [list | status <id> | cancel <id>]";
const AUTO_TASK_USAGE: &str = "Usage: /tasks [list | status <id> | background <id> | cancel <id>]";
const PROMOTION_UNAVAILABLE: &str = "Only agent tasks can be promoted";
/// What a row for a commission the main chat's agent requested starts with, before its assignee.
pub(crate) const REMOTE_COMMISSION: &str = "Remote commission · ";
pub(super) const CONTINUATION_PENDING: &str =
    "A task continuation is being admitted; your draft is kept";
pub(super) const CONTINUATION_TEXT_ONLY: &str = "Task continuation accepts text only; remove images, file mentions, and commit references to retry";
pub(super) const CONTINUATION_SETTLING: &str =
    "Task is still settling; your draft is kept. Submit again after it finishes";
pub(super) const CONTINUATION_UNAVAILABLE: &str =
    "This task cannot be continued right now; your draft is kept";
pub(super) const GUIDE_UNANSWERED: &str =
    "The host never answered; your guidance waits in the unsent list";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum TaskCommand<'a> {
    List,
    Status(&'a str),
    Background(&'a str),
    Cancel(&'a str),
}

/// `/tasks` with no arguments lists, as `/tasks list` does.
pub(super) fn parse_task_command(args: &str) -> Option<TaskCommand<'_>> {
    let mut words = args.split_whitespace();
    let operation = words.next().unwrap_or(LIST_ARG);
    let target = words.next();
    if words.next().is_some() {
        return None;
    }
    let is = |word: &str| operation.eq_ignore_ascii_case(word);
    match target {
        None if is(LIST_ARG) => Some(TaskCommand::List),
        Some(id) if is(STATUS_ARG) => Some(TaskCommand::Status(id)),
        Some(id) if is(BACKGROUND_ARG) => Some(TaskCommand::Background(id)),
        Some(id) if is(CANCEL_ARG) => Some(TaskCommand::Cancel(id)),
        _ => None,
    }
}

pub(super) struct TaskContinuation {
    session: SessionId,
    epoch: u64,
    task: TaskCard,
    prompt: String,
    draft: InputDraft,
    admission: Admission,
}

impl TaskContinuation {
    pub(super) fn task_id(&self) -> &str {
        &self.task.task_id
    }
}

/// Guidance a remote tab sent to a task its host runs, until the host answers. The tab shows
/// it once the host's listing does, follows the continuation it starts of a task that just
/// settled, and keeps its draft unsent if the host refuses it.
pub(super) struct RemoteGuide {
    task_id: String,
    sub: Submission,
    interrupt: bool,
    answer: Receiver<Result<TaskGuideReceipt, ControlError>>,
}

/// Where a continuation's admission stands: the session still saying whether the guidance
/// continues the task, which a joined tab hears from its host later, the task continuing
/// under `request_id` until `outcome` settles, or the continued run `task` admitted before the
/// tab lists it, as a joined tab's host can answer ahead of the tasks it sends.
enum Admission {
    Guiding(Receiver<Result<TaskGuideReceipt, ControlError>>),
    Continuing {
        request_id: String,
        outcome: ContinuationOutcome,
    },
    Admitted {
        request_id: String,
        task: Box<TaskCard>,
    },
}

impl Admission {
    fn request_id(&self) -> Option<&str> {
        match self {
            Self::Guiding(_) => None,
            Self::Continuing { request_id, .. } | Self::Admitted { request_id, .. } => {
                Some(request_id)
            }
        }
    }
}

/// The admission the session's answer to a guide starts, `None` when the guidance reached a
/// task still running.
fn continuing(
    answered: Result<TaskGuideReceipt, ControlError>,
) -> Result<Option<Admission>, ControlError> {
    Ok(match answered?.state {
        TaskGuideState::Continuing { call_id, outcome } => Some(Admission::Continuing {
            request_id: call_id,
            outcome,
        }),
        _ => None,
    })
}

fn unavailable() -> ControlError {
    ControlError::Failed(CONTINUATION_UNAVAILABLE.into())
}

/// How a chat ended, from the vaguest to the most specific. `SubagentHistory`
/// only sees the transcript close, and the `ToolDone` carrying `is_error`
/// lands after it, so [`Self::Unknown`] holds the place until then.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TaskOutcome {
    /// Ended, and nobody said how. Reads as done unless a verdict follows.
    Unknown,
    Done,
    Killed,
    Error,
}

impl TaskOutcome {
    /// Only the placeholder gives way, so a late event cannot walk a finished
    /// task back to another ending.
    pub(crate) fn refines(self, previous: Self) -> bool {
        previous == Self::Unknown && self != Self::Unknown
    }

    /// The bubble that ends the transcript. Derived from the outcome rather
    /// than passed beside it, so a green marker cannot sit on a failed task.
    pub(crate) fn role(self) -> DisplayRole {
        match self {
            Self::Killed | Self::Error => DisplayRole::Error,
            Self::Unknown | Self::Done => DisplayRole::Done,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum TaskStatus {
    Working,
    Done,
    Error,
}

impl From<Option<TaskOutcome>> for TaskStatus {
    fn from(outcome: Option<TaskOutcome>) -> Self {
        match outcome {
            None => Self::Working,
            Some(TaskOutcome::Killed | TaskOutcome::Error) => Self::Error,
            Some(TaskOutcome::Unknown | TaskOutcome::Done) => Self::Done,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct TaskState<'a> {
    pub(crate) id: &'a Arc<str>,
    pub(crate) name: &'a str,
    pub(crate) status: TaskStatus,
}

/// The wire shape of `caudra.task.list()`, and what the `/tasks` picker reads.
/// The main chat leaves `status` unset.
#[derive(Serialize)]
pub(crate) struct TaskInfo {
    pub(crate) id: Arc<str>,
    pub(crate) name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) status: Option<TaskStatus>,
    pub(crate) focused: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) runtime: Option<TaskCard>,
    /// Set only on the picker's rows for workflow agents without a chat.
    #[serde(skip)]
    pub(crate) workflow: Option<WorkflowTask>,
    /// Set only on the picker's rows for commissions the main chat's agent requested, as its
    /// latest commission call saw each.
    #[serde(skip)]
    pub(crate) commission: Option<Box<WatchRequest>>,
}

/// A workflow agent the picker lists without a chat: the run that opens in
/// the workflow inspector, and the roster state shown in place of a card's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkflowTask {
    pub(crate) run_id: String,
    pub(crate) state: &'static str,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct TaskActivity {
    pub(super) agents: usize,
    pub(super) shells: usize,
}

impl TaskActivity {
    /// Agents are counted once each, trusting the runtime over a workflow
    /// roster over a chat, the same order the `/tasks` rows use. Shells are
    /// counted as the Shell modal lists them.
    fn new<'a>(
        runtime: &[TaskCard],
        shells: Option<&ShellSnapshot>,
        workflows: &[RunSnapshot],
        chats: impl Iterator<Item = TaskState<'a>>,
    ) -> Self {
        let mut tasks: HashMap<_, _> = runtime
            .iter()
            .filter(|task| task.kind == JobKind::Agent)
            .map(|task| (task.task_id.as_str(), task.active()))
            .collect();
        for (run, agent, id) in roster_agents(workflows) {
            tasks
                .entry(id)
                .or_insert(roster_status(run, agent) == TaskStatus::Working);
        }
        for chat in chats {
            tasks
                .entry(chat.id.as_ref())
                .or_insert(chat.status == TaskStatus::Working);
        }
        Self {
            agents: tasks
                .into_iter()
                .filter(|&(id, active)| active && id != MAIN_TASK_ID)
                .count(),
            shells: shell_modal::active_count(shells, runtime),
        }
    }
}

/// Every workflow agent with a task id, newest run first.
fn roster_agents(
    workflows: &[RunSnapshot],
) -> impl Iterator<Item = (&RunSnapshot, &AgentRosterEntry, &str)> {
    workflows.iter().flat_map(|run| {
        run.roster
            .iter()
            .filter_map(move |agent| Some((run, agent, agent.task_id.as_deref()?)))
    })
}

/// Only an active run keeps its agents working: a paused or stopped one has
/// nothing running under it, whatever its roster last said.
fn roster_status(run: &RunSnapshot, agent: &AgentRosterEntry) -> TaskStatus {
    match agent.state {
        RosterState::Pending | RosterState::Running if run.status == RunStatus::Active => {
            TaskStatus::Working
        }
        RosterState::Completed => TaskStatus::Done,
        _ => TaskStatus::Error,
    }
}

/// The roster state, or the run's when the run stopped under a live agent.
fn roster_state(run: &RunSnapshot, agent: &AgentRosterEntry) -> &'static str {
    match agent.state {
        RosterState::Pending | RosterState::Running if run.status != RunStatus::Active => {
            run.status.as_str()
        }
        state => state.as_str(),
    }
}

impl App {
    pub(crate) fn task_operation(
        &self,
        target: TaskTarget,
        operation: TaskOperation,
    ) -> TaskFuture {
        let Some(tasks) = self.session_tasks() else {
            return Box::pin(async { Err(ControlError::Failed(TASK_UNAVAILABLE.into())) });
        };
        let future = tasks.task_control(target, operation);
        match &self.run_cancels {
            Some(cancels) => cancels.fence_task(future),
            None => future,
        }
    }

    pub(super) fn task_continuation_target(&self, task_id: &str) -> Option<TaskCard> {
        let runtime = self.session_tasks()?;
        if runtime.session_id() != self.state.session.id {
            return None;
        }
        self.task_history_cards().into_iter().find(|task| {
            task.task_id == task_id
                && task.kind == JobKind::Agent
                && task.owner == JobOwner::Main
                && task.background
                && (continuable_state(&task.state) || task.active())
        })
    }

    pub(super) fn start_task_continuation(
        &mut self,
        task_id: &str,
        sub: Submission,
    ) -> Result<(), &'static str> {
        self.subagent_input_box
            .set_state(InputState::new(sub.draft.clone(), sub.images.clone()));
        if self.task_continuation.is_some() {
            self.flash(CONTINUATION_PENDING.into());
            return Err(CONTINUATION_PENDING);
        }
        if !sub.images.is_empty() || !sub.mentions.is_empty() || !sub.commits.is_empty() {
            self.flash(CONTINUATION_TEXT_ONLY.into());
            return Err(CONTINUATION_TEXT_ONLY);
        }
        let Some(task) = self.task_continuation_target(task_id) else {
            self.flash(CONTINUATION_UNAVAILABLE.into());
            return Err(CONTINUATION_UNAVAILABLE);
        };
        if task.active() && self.runtime_in_process {
            self.flash(CONTINUATION_SETTLING.into());
            return Err(CONTINUATION_SETTLING);
        }
        let Some(runtime) = self.session_runtime.clone() else {
            self.flash(TASK_UNAVAILABLE.into());
            return Err(TASK_UNAVAILABLE);
        };
        let (reply, answer) = ControlReply::channel();
        let sent = runtime.request(
            SessionCommand::GuideTask {
                task_id: task_id.into(),
                message: QueuedMessage {
                    text: sub.text.clone(),
                    images: Vec::new(),
                    mentions: Vec::new(),
                    commits: Vec::new(),
                    paste_ranges: sub.trimmed_paste_ranges(),
                },
                interrupt: false,
                reply,
            }
            .into(),
        );
        let answered = match (sent, answer.try_recv()) {
            (Ok(()), Err(TryRecvError::Empty)) => None,
            (Ok(()), Ok(answered)) => Some(answered),
            _ => Some(Err(unavailable())),
        };
        let admission = match answered.map(continuing) {
            None => Admission::Guiding(answer),
            Some(Ok(Some(admission))) => admission,
            Some(Ok(None)) => {
                self.drop_sent_draft(task_id, &sub.draft);
                return Ok(());
            }
            Some(Err(error)) => {
                self.flash(error.to_string());
                return Err(CONTINUATION_UNAVAILABLE);
            }
        };
        self.track_continuation(task, sub, admission);
        Ok(())
    }

    fn track_continuation(&mut self, task: TaskCard, sub: Submission, admission: Admission) {
        self.task_continuation = Some(TaskContinuation {
            session: self.state.session.id,
            epoch: self.background_delivery.fence.epoch(),
            task,
            prompt: sub.text,
            draft: sub.draft,
            admission,
        });
    }

    /// Sends guidance to a task the tab's host runs, whose answer [`Self::poll_remote_guides`]
    /// takes up.
    pub(super) fn guide_remote_task(
        &mut self,
        task_id: &str,
        sub: Submission,
        interrupt: bool,
    ) -> Result<(), String> {
        let (reply, answer) = ControlReply::channel();
        let sent = self.session_runtime.as_ref().is_some_and(|runtime| {
            runtime
                .request(
                    SessionCommand::GuideTask {
                        task_id: task_id.into(),
                        message: QueuedMessage {
                            text: sub.text.clone(),
                            images: sub.images.clone(),
                            mentions: sub.mentions.clone(),
                            commits: sub.commits.clone(),
                            paste_ranges: sub.trimmed_paste_ranges(),
                        },
                        interrupt,
                        reply,
                    }
                    .into(),
                )
                .is_ok()
        });
        if !sent {
            self.subagent_input_box
                .set_state(InputState::new(sub.draft, sub.images));
            self.flash(TASK_UNAVAILABLE.into());
            return Err(TASK_UNAVAILABLE.into());
        }
        self.remote_guides.push(RemoteGuide {
            task_id: task_id.into(),
            sub,
            interrupt,
            answer,
        });
        Ok(())
    }

    /// Takes up the host's answers to guidance the tab sent: a replacement releases what the
    /// replaced turn held, guidance that continues a task that just settled is followed as the
    /// tab's own continuation, and refused guidance waits in the unsent list.
    pub(super) fn poll_remote_guides(&mut self) -> Dirty {
        let answered = self
            .remote_guides
            .extract_if(.., |guide| {
                !guide.answer.is_empty() || guide.answer.is_disconnected()
            })
            .collect::<Vec<_>>();
        let dirty = Dirty::from(!answered.is_empty());
        for RemoteGuide {
            task_id,
            sub,
            interrupt,
            answer,
        } in answered
        {
            let answered = answer
                .try_recv()
                .unwrap_or_else(|_| Err(ControlError::Failed(GUIDE_UNANSWERED.into())));
            match continuing(answered) {
                Ok(None) => {
                    if interrupt {
                        self.release_task_interactions(&task_id);
                    }
                }
                Ok(Some(admission)) => self.follow_remote_continuation(&task_id, sub, admission),
                Err(error) => {
                    self.keep_unsent_guidance(&task_id, sub.text, sub.draft);
                    self.flash(error.to_string());
                }
            }
        }
        dirty
    }

    /// Follows the continuation the host started of `task_id` with `sub`, as one the tab
    /// started itself, unless the tab follows another or no longer lists the task.
    fn follow_remote_continuation(&mut self, task_id: &str, sub: Submission, admission: Admission) {
        if self.task_continuation.is_some() {
            return;
        }
        if let Some(task) = self.task_continuation_target(task_id) {
            self.track_continuation(task, sub, admission);
        }
    }

    /// Takes up the session's answer to the guide a continuation still waits on.
    fn guide_answered(&mut self, answered: Result<TaskGuideReceipt, ControlError>) -> Dirty {
        match continuing(answered) {
            Ok(Some(admission)) => {
                if let Some(pending) = &mut self.task_continuation {
                    pending.admission = admission;
                }
            }
            Ok(None) => {
                if let Some(pending) = self.task_continuation.take() {
                    self.drop_sent_draft(&pending.task.task_id, &pending.draft);
                }
            }
            Err(error) => {
                self.task_continuation = None;
                self.flash(error.to_string());
            }
        }
        Dirty::YES
    }

    fn poll_guide_answer(&mut self) -> Dirty {
        let Some(TaskContinuation {
            admission: Admission::Guiding(answer),
            ..
        }) = &self.task_continuation
        else {
            return Dirty::NO;
        };
        let answered = match answer.try_recv() {
            Ok(answered) => answered,
            Err(TryRecvError::Empty) => return Dirty::NO,
            Err(TryRecvError::Disconnected) => Err(unavailable()),
        };
        self.guide_answered(answered)
    }

    pub(super) fn task_continuation_prompt(&self, task: &TaskCard) -> Option<String> {
        self.task_continuation
            .as_ref()
            .filter(|pending| {
                pending.session == self.state.session.id
                    && pending.task.generation == task.generation
                    && pending.task.task_id == task.task_id
                    && match &pending.admission {
                        Admission::Guiding(_) => task.invocation_id != pending.task.invocation_id,
                        admission => admission.request_id() == Some(task.call_id.as_str()),
                    }
            })
            .map(|pending| pending.prompt.clone())
    }

    pub(super) fn poll_task_continuation(&mut self) -> Dirty {
        let guided = self.poll_guide_answer();
        let Some(result) =
            self.task_continuation
                .as_ref()
                .and_then(|pending| match &pending.admission {
                    Admission::Guiding(_) => None,
                    Admission::Continuing { outcome, .. } => match outcome.try_recv() {
                        Ok(result) => Some(result),
                        Err(TryRecvError::Empty) => None,
                        Err(TryRecvError::Disconnected) => {
                            Some(Err(CONTINUATION_UNAVAILABLE.into()))
                        }
                    },
                    Admission::Admitted { task, .. } => Some(Ok(TaskCard::clone(task))),
                })
        else {
            return guided;
        };
        self.settle_task_continuation(result)
    }

    /// Takes the pending continuation's admission `result` up: a continued
    /// run gets its chat and drops the draft that started it, a refusal
    /// flashes. Either way another continuation may start. A run the tab does
    /// not list yet keeps the continuation until the tab lists it, unless the
    /// task moved on to another run first.
    fn settle_task_continuation(&mut self, result: Result<TaskCard, String>) -> Dirty {
        let Some(pending) = self.task_continuation.take() else {
            return Dirty::NO;
        };
        if pending.session != self.state.session.id
            || self
                .session_tasks()
                .is_none_or(|runtime| runtime.generation() != pending.task.generation)
        {
            return Dirty::YES;
        }
        match result {
            Ok(task) => {
                let listed = self.task_history_cards();
                let mut runs = listed
                    .iter()
                    .filter(|current| current.task_id == task.task_id);
                if !runs
                    .clone()
                    .any(|current| current.invocation_id == task.invocation_id)
                {
                    if runs.all(|current| current.invocation_id == pending.task.invocation_id)
                        && let Some(request_id) = pending.admission.request_id()
                    {
                        let request_id = request_id.to_owned();
                        self.task_continuation = Some(TaskContinuation {
                            admission: Admission::Admitted {
                                request_id,
                                task: Box::new(task),
                            },
                            ..pending
                        });
                        return Dirty::NO;
                    }
                    return Dirty::YES;
                }
                self.drop_sent_draft(&task.task_id, &pending.draft);
                if !self.chats.iter().any(|chat| {
                    chat.task_id().is_some_and(|id| id.as_ref() == task.task_id)
                        && chat
                            .parent_tool_use_id()
                            .is_some_and(|id| id.as_ref() == task.call_id)
                }) {
                    self.resolve_or_create_chat(&SubagentInfo {
                        task_id: task.task_id.clone(),
                        parent_tool_use_id: task.call_id.clone(),
                        name: task.label.clone(),
                        prompt: Some(pending.prompt),
                        model: None,
                        thinking: None,
                        fast: false,
                        steer_tx: None,
                        control: None,
                    });
                }
                let _ = self.reconcile_tasks();
            }
            Err(error) => {
                if self.active_subagent_id() == Some(pending.task.task_id.as_str())
                    && pending.epoch == self.background_delivery.fence.epoch()
                    && self.task_history_cards().iter().any(|task| {
                        task.task_id == pending.task.task_id
                            && task.invocation_id == pending.task.invocation_id
                    })
                {
                    self.flash(error);
                }
            }
        }
        Dirty::YES
    }

    /// Drops `sent` from the composer of `task_id` once it reached the task, unless the draft
    /// changed since.
    fn drop_sent_draft(&mut self, task_id: &str, sent: &InputDraft) {
        if self.subagent_input_task.as_deref() == Some(task_id) {
            if self.subagent_input_box.draft() == *sent
                && self.subagent_input_box.pending_images().is_empty()
            {
                self.subagent_input_box.discard();
            }
        } else if let Some(state) = self.subagent_drafts.remove(task_id) {
            let (draft, images) = state.into_parts();
            if draft != *sent || !images.is_empty() {
                self.subagent_drafts
                    .insert(task_id.to_owned(), InputState::new(draft, images));
            }
        }
    }

    #[cfg(test)]
    pub(super) async fn flush_task_continuation(&mut self) {
        if let Some(TaskContinuation {
            admission: Admission::Guiding(answer),
            ..
        }) = &self.task_continuation
        {
            let answered = answer.recv_async().await.unwrap_or(Err(unavailable()));
            let _ = self.guide_answered(answered);
        }
        let Some(TaskContinuation {
            admission: Admission::Continuing { outcome, .. },
            ..
        }) = &self.task_continuation
        else {
            return;
        };
        let result = outcome
            .recv()
            .await
            .unwrap_or_else(|_| Err(CONTINUATION_UNAVAILABLE.into()));
        let _ = self.settle_task_continuation(result);
        while let Some(tasks) = self.session_tasks().map(SessionTasks::held)
            && matches!(
                &self.task_continuation,
                Some(TaskContinuation {
                    admission: Admission::Admitted { .. },
                    ..
                })
            )
        {
            let changed = tasks.listen();
            if self.poll_task_continuation() == Dirty::NO {
                changed.await;
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn flush_task_controls(&mut self) {
        for job in std::mem::take(&mut self.task_controls.jobs) {
            job.await;
        }
        let _ = self.poll_task_controls();
    }

    /// What `modal` has selected. A closed modal selects nothing, so a reply
    /// to a control issued from it cannot land once it is gone.
    fn control_selection(&self, modal: ControlModal) -> Option<String> {
        match modal {
            ControlModal::Tasks => self.task_picker.selected_id(),
            ControlModal::Shells => self.shell_modal.selected_id(),
        }
    }

    pub(super) fn start_task_control(
        &mut self,
        task: TaskCard,
        promote: bool,
        modal: ControlModal,
    ) {
        let Some(runtime) = self.session_tasks() else {
            self.flash(TASK_UNAVAILABLE.into());
            return;
        };
        if promote && task.kind != JobKind::Agent {
            self.flash(PROMOTION_UNAVAILABLE.into());
            return;
        }
        let session = runtime.session_id();
        let generation = task.generation;
        let epoch = self.background_delivery.fence.epoch();
        let focus = self.chats[self.active_chat]
            .task_id()
            .map_or(MAIN_TASK_ID, |id| id.as_ref())
            .to_owned();
        let selection = self.control_selection(modal);
        let sender = self.task_controls.sender.clone();
        let operation = if promote {
            TaskOperation::Promote
        } else {
            TaskOperation::Kill
        };
        let future = self.task_operation(TaskTarget::from(&task), operation);
        self.task_controls.jobs.push(smol::spawn(async move {
            let result = future.await.map_err(|error| error.to_string());
            let _ = sender.send(TaskControlReply {
                session,
                generation,
                epoch,
                focus,
                modal,
                selection,
                task,
                result,
            });
        }));
    }

    /// Kills `task` without waiting on its runtime, whose gate a launch or an archive may hold.
    /// A refusal is flashed on the tick that hears it.
    pub(crate) fn kill_task(&mut self, task: &TaskCard) {
        let future = self.task_operation(TaskTarget::from(task), TaskOperation::Kill);
        self.task_controls.report_refusal(async move {
            future.await.map(drop).map_err(|error| error.to_string())
        });
    }

    pub(super) fn poll_task_controls(&mut self) -> Dirty {
        self.task_controls.jobs.retain(|job| !job.is_finished());
        let mut dirty = Dirty::NO;
        while let Ok(error) = self.task_controls.kill_failures.try_recv() {
            self.flash(error);
            dirty = Dirty::YES;
        }
        while let Ok(reply) = self.task_controls.replies.try_recv() {
            if self.state.session.id != reply.session
                || self.background_delivery.fence.epoch() != reply.epoch
                || self.chats[self.active_chat]
                    .task_id()
                    .map_or(MAIN_TASK_ID, |id| id.as_ref())
                    != reply.focus
                || self.control_selection(reply.modal) != reply.selection
                || self.session_tasks().is_none_or(|runtime| {
                    runtime.generation() != reply.generation
                        || !runtime
                            .resident_status(&reply.task.task_id)
                            .is_some_and(|task| task.invocation_id == reply.task.invocation_id)
                })
            {
                continue;
            }
            if let Err(error) = reply.result {
                self.flash(error);
                dirty = Dirty::YES;
            }
            dirty |= self.refresh_task_picker();
        }
        dirty
    }

    pub(super) fn task_response_current(&self, origin: &Arc<TaskProvenance>) -> bool {
        task_response_current(self.session_tasks(), origin)
    }
    pub(crate) fn has_session_work(&self) -> bool {
        self.stepping() || self.session_work().pending()
    }

    pub(crate) fn session_work(&self) -> SessionWork {
        let workflow = self.workflow.runtime_handle();
        let foreground_tasks = self
            .chats
            .iter()
            .filter(|chat| chat.task_id().is_some() && chat.task_status() == TaskStatus::Working)
            .count();
        let mut work = SessionWork::capture(None, workflow.as_ref(), foreground_tasks).with(
            self.session_tasks()
                .map(SessionTasks::work)
                .unwrap_or_default(),
        );
        work.running |= self
            .workflow
            .runs()
            .iter()
            .any(|run| run.status == RunStatus::Active);
        work
    }

    /// Whether a run nobody prompted may start as far as the app knows: none of its own runs or
    /// waits on a person, nothing holds the session's wakes or its runs, and what the last run
    /// took in is saved and accepted.
    pub(crate) fn automatic_runs_ready(&self, now: Instant) -> bool {
        self.status == crate::components::Status::Idle
            && !self.awaiting_input()
            && !self.automatic_wakes_suppressed
            && !self.holds_recovery_text()
            && self.sandbox_network_dispatch_blocker().is_none()
            && !crate::sandbox::transfer::active()
            && !self.background_delivery.retry_pending(now)
    }

    /// Whether this tab or the session's runtime holds automatic wakes. Only for what the tab
    /// shows or saves: telling the runtime its own hold back would keep it from ever lifting.
    pub(crate) fn wakes_held(&self) -> bool {
        self.automatic_wakes_suppressed || self.runtime_wakes.suppressed()
    }

    pub(crate) fn waiting_for_background(&self) -> bool {
        if self.status != crate::components::Status::Idle || self.wakes_held() {
            return false;
        }
        let work = self.session_work();
        work.pending() && !work.unavailable
    }

    pub(crate) fn rearm_background(&mut self) {
        let ready = self.background_delivery.rearm();
        self.automatic_wakes_suppressed = false;
        self.wakes_suppressed_reason = None;
        if ready && let Some(background) = &self.background {
            background.rearm();
        }
    }

    pub(crate) fn suppress_background_wakes(&mut self, site: &'static str) {
        warn!(
            session = %self.state.session.id,
            site,
            active_tasks = self.session_tasks().map_or(0, SessionTasks::active_count),
            "background wakes suppressed"
        );
        self.background_delivery.invalidate();
        if !self.automatic_wakes_suppressed
            || self.wakes_suppressed_reason.as_deref() == Some(WAKES_SUPPRESSED_RUNTIME_FAILED)
        {
            self.wakes_suppressed_reason = Some(site.into());
        }
        self.automatic_wakes_suppressed = true;
        if let Some(background) = &self.background {
            background.suppress_wakes();
        }
    }

    pub(super) fn execute_task_control(&mut self, args: &str) -> Vec<Action> {
        match parse_task_command(args) {
            Some(TaskCommand::List) => return self.tasks_browse(),
            Some(TaskCommand::Status(id)) => {
                if !self.show_shell(id) {
                    self.tasks_browse();
                    if !self.task_picker.select(id) {
                        if self.session_tasks().is_some() {
                            self.load_task_status(id);
                        } else {
                            self.flash(format!("{UNKNOWN_TASK_ERR}{id}"));
                        }
                    }
                    let _ = self.refresh_task_picker();
                }
            }
            Some(command @ (TaskCommand::Background(id) | TaskCommand::Cancel(id))) => {
                match self
                    .session_tasks()
                    .ok_or_else(|| TASK_UNAVAILABLE.to_owned())
                    .and_then(|runtime| {
                        runtime
                            .resident_status(id)
                            .ok_or_else(|| format!("{UNKNOWN_TASK_ERR}{id}"))
                    }) {
                    Ok(task) => self.start_task_control(
                        task,
                        matches!(command, TaskCommand::Background(_)),
                        ControlModal::Tasks,
                    ),
                    Err(error) => self.flash(error),
                }
            }
            None => self.flash(if self.session_tasks().is_some() {
                AUTO_TASK_USAGE.into()
            } else {
                TASK_USAGE.into()
            }),
        }
        Vec::new()
    }

    pub(super) fn session_owns_task(&self, task_id: &str) -> bool {
        self.session_tasks()
            .is_some_and(|tasks| tasks.resident_status(task_id).is_some())
    }

    pub(super) fn retain_session_task_routes(&mut self) {
        let owned = self
            .session_tasks()
            .map(|tasks| {
                tasks
                    .list()
                    .into_iter()
                    .map(|task| task.task_id)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        self.chat_index.retain(|id, _| owned.contains(id));
        self.subagent_controls.retain(|id, _| owned.contains(id));
    }

    /// Subagent chats only, in chat order.
    pub(crate) fn task_snapshot(&self) -> Option<Arc<TaskSnapshot>> {
        self.session_tasks().map(SessionTasks::snapshot)
    }

    pub(crate) fn task_states(&self) -> impl Iterator<Item = TaskState<'_>> {
        let runtime = self.task_snapshot();
        self.chats.iter().filter_map(move |chat| {
            let id = chat.task_id()?;
            Some(TaskState {
                id,
                name: &chat.name,
                status: runtime
                    .as_ref()
                    .and_then(|runtime| runtime.card(id))
                    .map_or_else(|| chat.task_status(), runtime_status),
            })
        })
    }

    /// The subagent chats still running, in chat order, as a terminal host
    /// lists them under the pane. The runtime is read only while a chat is
    /// unfinished, since this runs on every pass of the event loop.
    pub(crate) fn running_subagents(&self) -> Vec<PaneSubagent> {
        let mut unfinished = self
            .chats
            .iter()
            .filter(|chat| chat.task_id().is_some() && !chat.is_finished())
            .peekable();
        if unfinished.peek().is_none() {
            return Vec::new();
        }
        let runtime = self.task_snapshot();
        unfinished
            .filter_map(|chat| {
                let id = chat.task_id()?;
                let card = runtime.as_ref().and_then(|runtime| runtime.card(id));
                card.is_none_or(TaskCard::active).then(|| PaneSubagent {
                    id: id.to_string(),
                    name: chat.name.clone(),
                    started_at_ms: card
                        .map_or(0, |card| card.created_at.saturating_mul(MILLIS_PER_SECOND)),
                    background: card.map(|card| card.background),
                })
            })
            .collect()
    }

    pub(super) fn task_activity(&self) -> TaskActivity {
        let runtime = self.task_snapshot();
        TaskActivity::new(
            runtime.as_ref().map_or(&[], |runtime| runtime.cards()),
            self.shell_snapshot.get(),
            self.workflow.runs(),
            self.chats.iter().filter_map(|chat| {
                Some(TaskState {
                    id: chat.task_id()?,
                    name: &chat.name,
                    status: chat.task_status(),
                })
            }),
        )
    }

    /// The runtime's cards, the picker's selected one in full detail.
    fn runtime_tasks(&self) -> Vec<TaskCard> {
        self.task_history_cards()
    }

    /// Every chat, the main one first, with its runtime card if it has one.
    fn chat_tasks(&self, runtime: &[TaskCard]) -> Vec<TaskInfo> {
        let mut cards = HashMap::with_capacity(runtime.len());
        for card in runtime {
            cards.entry(card.task_id.as_str()).or_insert(card);
        }
        self.chats
            .iter()
            .enumerate()
            .map(|(idx, chat)| {
                let task_id = chat.task_id();
                let card = task_id.and_then(|id| cards.get(id.as_ref()).copied());
                TaskInfo {
                    id: task_id.map_or_else(|| Arc::from(MAIN_TASK_ID), Arc::clone),
                    name: chat.name.clone(),
                    status: task_id
                        .map(|_| card.map_or_else(|| chat.task_status(), runtime_status)),
                    focused: idx == self.active_chat,
                    runtime: card.cloned(),
                    workflow: None,
                    commission: None,
                }
            })
            .collect()
    }

    /// What `caudra.task.list()` reports: every chat, then every background
    /// shell job.
    pub(crate) fn tasks(&self) -> Vec<TaskInfo> {
        let runtime = self.runtime_tasks();
        let mut tasks = self.chat_tasks(&runtime);
        tasks.extend(
            runtime
                .into_iter()
                .filter(|task| task.kind == JobKind::Shell)
                .map(|task| TaskInfo {
                    id: Arc::from(task.task_id.as_str()),
                    name: task.label.clone(),
                    status: Some(runtime_status(&task)),
                    focused: false,
                    runtime: Some(task),
                    workflow: None,
                    commission: None,
                }),
        );
        tasks
    }

    /// The `/tasks` rows: every chat, then every workflow agent no chat here
    /// stands for, then every commission the main chat's agent requested. A
    /// chat without a runtime card takes its status from the roster first, as
    /// [`TaskActivity`] counts it.
    pub(crate) fn picker_tasks(&self) -> Vec<TaskInfo> {
        let runtime = self.runtime_tasks();
        let mut tasks = self.chat_tasks(&runtime);
        let mut rows: HashMap<Arc<str>, usize> = HashMap::with_capacity(tasks.len());
        for (index, task) in tasks.iter().enumerate() {
            rows.entry(Arc::clone(&task.id)).or_insert(index);
        }
        let mut seen = HashSet::new();
        let listed = |card: &&TaskCard| match card.kind {
            JobKind::Agent => true,
            JobKind::Question => card.active(),
            JobKind::Shell => false,
        };
        for card in runtime.iter().filter(listed) {
            if !rows.contains_key(card.task_id.as_str()) {
                rows.insert(Arc::from(card.task_id.as_str()), tasks.len());
                tasks.push(TaskInfo {
                    id: Arc::from(card.task_id.as_str()),
                    name: card.label.clone(),
                    status: Some(runtime_status(card)),
                    focused: false,
                    runtime: Some(card.clone()),
                    workflow: None,
                    commission: None,
                });
            }
        }
        for (run, agent, id) in roster_agents(self.workflow.runs()) {
            if !seen.insert(id) {
                continue;
            }
            let status = roster_status(run, agent);
            match rows.get(id).map(|&index| &mut tasks[index]) {
                Some(task) if task.runtime.is_none() => task.status = Some(status),
                Some(_) => {}
                None => tasks.push(TaskInfo {
                    id: Arc::from(id),
                    name: agent.label.clone(),
                    status: Some(status),
                    focused: false,
                    runtime: None,
                    workflow: Some(WorkflowTask {
                        run_id: run.run_id.clone(),
                        state: roster_state(run, agent),
                    }),
                    commission: None,
                }),
            }
        }
        tasks.extend(
            self.chats[0]
                .requested_commissions()
                .into_iter()
                .filter_map(|request| {
                    let seen = request.seen.as_deref()?;
                    Some(TaskInfo {
                        id: Arc::from(request.commission.to_string()),
                        name: format!(
                            "{REMOTE_COMMISSION}{}",
                            assignee_name(seen, request.assignee.as_deref())
                        ),
                        status: Some(commission_status(seen)),
                        focused: false,
                        runtime: None,
                        workflow: None,
                        commission: Some(Box::new(request)),
                    })
                }),
        );
        tasks
    }

    /// The only writer of `active_chat` outside the chat cycling keys. Tasks
    /// are looked up by id, never by position and never through `chat_index`,
    /// a routing cache wiped at the end of every turn. A shell command opens
    /// in the Shell modal instead.
    pub(crate) fn focus_task(&mut self, id: &str) -> Result<(), String> {
        if self.show_shell(id) {
            return Ok(());
        }
        self.leave_active_chat();
        self.task_queue_viewport = 0;
        self.active_chat = if id == MAIN_TASK_ID {
            0
        } else {
            self.chats
                .iter()
                .position(|chat| chat.task_id().is_some_and(|task_id| &**task_id == id))
                .ok_or_else(|| format!("{UNKNOWN_TASK_ERR}{id}"))?
        };
        self.sync_todo_panel();
        Ok(())
    }

    /// Back to the main chat from a subagent's, leaving the main chat as it is
    /// when it already shows.
    pub(crate) fn open_main_chat(&mut self) {
        if self.active_chat != 0 {
            let _ = self.focus_task(MAIN_TASK_ID);
        }
    }

    pub(super) fn sync_todo_panel(&mut self) {
        let chat = &self.chats[self.active_chat];
        let task = chat.task_id().map(|id| (id.as_ref(), chat.name.as_str()));
        self.todo_panel.set_source(task, chat.todos());
    }

    /// Bookkeeping every chat switch shares: an edit in flight, a queue
    /// selection and a hover all belong to the chat being left, and the
    /// navigation keys go back to the composer with it.
    pub(super) fn leave_active_chat(&mut self) {
        self.cancel_queue_edit();
        self.unfocus_active_queue();
        self.chats[self.active_chat].clear_hover();
        self.key_focus = super::KeyFocus::Composer;
    }
}

/// What the open `/tasks` rows were last built from. A pass that moved none
/// of it leaves them as they are, so an open picker costs a comparison rather
/// than a rebuild of every chat's row.
pub(super) struct PickerInputs {
    runtime: Option<(SessionId, u64, u64)>,
    stamps: [u64; 3],
    focused: usize,
    selected: Option<String>,
    chats: Vec<(Option<Arc<str>>, String, TaskStatus)>,
}

impl PickerInputs {
    fn scalars(app: &App) -> (Option<(SessionId, u64, u64)>, [u64; 3]) {
        let runtime = app.session_tasks().map(|runtime| {
            (
                runtime.session_id(),
                runtime.generation(),
                runtime.snapshot().revision(),
            )
        });
        let [cards, detail] = app.task_history.stamps();
        (runtime, [cards, detail, app.workflow.runs_stamp()])
    }

    fn capture(app: &App) -> Self {
        let (runtime, stamps) = Self::scalars(app);
        Self {
            runtime,
            stamps,
            focused: app.active_chat,
            selected: app.task_picker.selected_id(),
            chats: app
                .chats
                .iter()
                .map(|chat| {
                    (
                        chat.task_id().cloned(),
                        chat.name.clone(),
                        chat.task_status(),
                    )
                })
                .collect(),
        }
    }

    /// Compared in place, so an unchanged picker allocates nothing.
    fn current(&self, app: &App) -> bool {
        (self.runtime, self.stamps) == Self::scalars(app)
            && self.focused == app.active_chat
            && self.selected.as_deref() == app.task_picker.selected()
            && self.chats.len() == app.chats.len()
            && self
                .chats
                .iter()
                .zip(&app.chats)
                .all(|((id, name, status), chat)| {
                    id.as_ref() == chat.task_id()
                        && *name == chat.name
                        && *status == chat.task_status()
                })
    }
}

#[derive(Default)]
pub(super) struct TaskInteractions {
    pub(super) question: Option<Arc<TaskProvenance>>,
    pub(super) auth: HashMap<String, Arc<TaskProvenance>>,
    pub(super) permissions: HashMap<String, Arc<TaskProvenance>>,
}

/// The modal a control was issued from. Its reply is fenced on that modal's
/// own selection, so a stop from one never lands on the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ControlModal {
    Tasks,
    Shells,
}

struct TaskControlReply {
    session: SessionId,
    generation: u64,
    epoch: u64,
    focus: String,
    modal: ControlModal,
    selection: Option<String>,
    task: TaskCard,
    result: Result<TaskCard, String>,
}

pub(super) struct TaskControls {
    jobs: Vec<smol::Task<()>>,
    sender: flume::Sender<TaskControlReply>,
    replies: flume::Receiver<TaskControlReply>,
    kill_failed: flume::Sender<String>,
    kill_failures: flume::Receiver<String>,
}

impl TaskControls {
    /// Runs `control` off the loop. Its refusal is flashed on the tick that hears it.
    pub(super) fn report_refusal(
        &mut self,
        control: impl Future<Output = Result<(), String>> + Send + 'static,
    ) {
        let failed = self.kill_failed.clone();
        self.jobs.push(smol::spawn(async move {
            if let Err(error) = control.await {
                let _ = failed.send(error);
            }
        }));
    }
}

impl Default for TaskControls {
    fn default() -> Self {
        let (sender, replies) = flume::unbounded();
        let (kill_failed, kill_failures) = flume::unbounded();
        Self {
            jobs: Vec::new(),
            sender,
            replies,
            kill_failed,
            kill_failures,
        }
    }
}

/// The chat a job's card belongs in: the main one, or the chat of the agent
/// whose run started it.
fn owner_chat(runtime: &TaskSnapshot, chats: &[Option<usize>], task: &TaskCard) -> Option<usize> {
    match &task.owner {
        JobOwner::Main => Some(0),
        JobOwner::Child { invocation_id } => {
            let owner = runtime
                .latest_invocation(invocation_id)
                .filter(|owner| owner.kind == JobKind::Agent)?;
            chats[runtime.position(&owner.task_id)?]
        }
    }
}

/// A commission's state as a task's: working until it ends, done once completed, and an error
/// however else it ended.
fn commission_status(commission: &Commission) -> TaskStatus {
    match commission.state {
        CommissionState::Requested | CommissionState::Accepted | CommissionState::InProgress => {
            TaskStatus::Working
        }
        CommissionState::Completed => TaskStatus::Done,
        CommissionState::Failed | CommissionState::Declined | CommissionState::Cancelled => {
            TaskStatus::Error
        }
    }
}

pub(crate) fn runtime_status(task: &TaskCard) -> TaskStatus {
    if task.active() {
        TaskStatus::Working
    } else if task.state == "succeeded" {
        TaskStatus::Done
    } else {
        TaskStatus::Error
    }
}

pub(super) fn task_response_current(
    background: Option<SessionTasks<'_>>,
    origin: &Arc<TaskProvenance>,
) -> bool {
    background.is_some_and(|background| {
        background.event_is_current(&Envelope {
            event: AgentEvent::AuthRequired {
                request_id: String::new(),
            },
            subagent: None,
            run_id: BACKGROUND_EVENT_RUN_ID,
            workflow: None,
            task: Some(Arc::clone(origin)),
        })
    })
}

/// The `/tasks` picker's side of the conversation. The picker holds no task
/// state: it is opened from [`App::picker_tasks`] and refreshed from it
/// whenever a status changes, so it can never disagree with the chats it lists.
impl App {
    pub(super) fn tasks_browse(&mut self) -> Vec<Action> {
        self.shell_modal.close();
        self.load_task_history(false);
        self.task_picker
            .set_promotion_enabled(self.session_tasks().is_some());
        let _ = self.reconcile_tasks();
        if self.task_picker.is_open() {
            let _ = self.refresh_task_picker();
        } else {
            self.task_picker.open(self.picker_tasks());
            self.task_picker_inputs = Some(PickerInputs::capture(self));
        }
        Vec::new()
    }

    /// Keeps an open picker in step with the chats behind it, rebuilding its
    /// rows only once something they are built from moved.
    pub(crate) fn refresh_task_picker(&mut self) -> Dirty {
        if !self.task_picker.is_open() {
            return Dirty::NO;
        }
        if self
            .task_picker_inputs
            .as_ref()
            .is_some_and(|inputs| inputs.current(self))
        {
            return Dirty::NO;
        }
        self.task_picker
            .set_promotion_enabled(self.session_tasks().is_some());
        let tasks = self.picker_tasks();
        let dirty = Dirty::from(self.task_picker.refresh(tasks));
        self.task_picker_inputs = Some(PickerInputs::capture(self));
        dirty
    }

    pub(crate) fn reconcile_tasks(&mut self) -> Dirty {
        let Some(runtime) = self.task_snapshot() else {
            return Dirty::NO;
        };
        let mut changed = false;
        let mut chats = self.chats_by_card(&runtime);
        for (position, task) in runtime.cards().iter().enumerate() {
            if task.kind != JobKind::Agent {
                if let Some(index) = owner_chat(&runtime, &chats, task) {
                    changed |= self.update_task_card(index, task);
                }
                continue;
            }
            let index = match chats[position] {
                Some(index) => index,
                None if !task.active() => {
                    changed |= self.update_task_card(0, task);
                    continue;
                }
                None => {
                    let index = self.resolve_or_create_chat(&SubagentInfo {
                        parent_tool_use_id: task.call_id.clone(),
                        task_id: task.task_id.clone(),
                        name: task.label.clone(),
                        prompt: None,
                        model: None,
                        thinking: None,
                        fast: false,
                        steer_tx: None,
                        control: None,
                    });
                    chats = self.chats_by_card(&runtime);
                    index
                }
            };
            if !task.active() {
                let outcome = match task.state.as_str() {
                    "succeeded" => TaskOutcome::Done,
                    "cancelled" => TaskOutcome::Killed,
                    _ => TaskOutcome::Error,
                };
                let chat = &mut self.chats[index];
                if chat.task_outcome() != Some(outcome) {
                    chat.resume();
                    // A call whose end never reached this chat must not keep
                    // its clock running past the task's own end.
                    chat.cancel_in_progress();
                    chat.mark_finished(outcome, &task.state);
                    changed = true;
                    self.sync_todo_panel();
                }
            }
            changed |= self.update_task_card(0, task);
        }
        for chat in &mut self.chats {
            changed |= chat.reconcile_task_cards(&runtime);
        }
        if changed {
            self.sync_subagents();
        }
        Dirty::from(changed)
    }

    /// The first chat standing for each of the runtime's cards, by position.
    fn chats_by_card(&self, runtime: &TaskSnapshot) -> Vec<Option<usize>> {
        let mut chats = vec![None; runtime.cards().len()];
        for (index, chat) in self.chats.iter().enumerate() {
            if let Some(position) = chat.task_id().and_then(|id| runtime.position(id)) {
                chats[position].get_or_insert(index);
            }
        }
        chats
    }

    /// Clones the card only when the chat does not show it yet.
    fn update_task_card(&mut self, index: usize, task: &TaskCard) -> bool {
        let chat = &mut self.chats[index];
        !chat.has_task_card(task) && chat.task_card_update(task.clone())
    }

    pub(super) fn job_owner_chat(&self, task: &TaskCard) -> Option<usize> {
        let runtime = self.task_snapshot()?;
        owner_chat(&runtime, &self.chats_by_card(&runtime), task)
    }

    pub(super) fn handle_task_picker_action(&mut self, action: TaskPickerAction) -> Vec<Action> {
        match action {
            TaskPickerAction::History { older } => self.load_task_history(older),
            TaskPickerAction::Consumed => {}
            TaskPickerAction::Copy(text) => self.copy_to_clipboard(&text),
            TaskPickerAction::Opened(id) if self.is_question_job(&id) => {
                self.reopen_question(Some(&id));
            }
            TaskPickerAction::Opened(id) => self.preview_task(&id),
            TaskPickerAction::Control { task, promote } => {
                self.start_task_control(*task, promote, ControlModal::Tasks);
            }
            TaskPickerAction::SwitchModel(id) => {
                self.preview_task(&id);
                let task = (id != MAIN_TASK_ID).then_some(id);
                return self.open_model_picker_for(task);
            }
            // Previewing is a real focus, so the transcript behind the float is
            // the one the app already draws.
            TaskPickerAction::Preview(id) => self.preview_task(&id),
            TaskPickerAction::Closed(origin) => {
                if let Some(id) = origin {
                    self.preview_task(&id);
                }
            }
            TaskPickerAction::Inspect { run_id, origin } => {
                if let Some(id) = origin {
                    self.preview_task(&id);
                }
                self.open_workflow_inspector(Some(&run_id));
            }
            TaskPickerAction::Watch { request, origin } => {
                if let Some(id) = origin {
                    self.preview_task(&id);
                }
                return vec![Action::WatchCommission(request)];
            }
        }
        Vec::new()
    }

    /// Opening a subagent puts its transcript where the main chat was, so the
    /// composer's top row advertises the picker as the way back out to every
    /// other task. Shell commands are not tasks and stay out of the count.
    pub(crate) fn task_hint_text(&self) -> Option<String> {
        let mut roster_only: HashSet<_> = roster_agents(self.workflow.runs())
            .map(|(_, _, id)| id)
            .collect();
        for chat in &self.chats {
            if let Some(id) = chat.task_id() {
                roster_only.remove(id.as_ref());
            }
        }
        let count = self.chats.len().saturating_sub(1) + roster_only.len();
        if count == 0 {
            return None;
        }
        let noun = if count == 1 { TASK_NOUN } else { TASKS_NOUN };
        Some(format!("{count} {noun}"))
    }

    /// A deferred question has a form, never a transcript to preview.
    fn is_question_job(&self, id: &str) -> bool {
        self.session_tasks()
            .and_then(|runtime| runtime.resident_status(id))
            .is_some_and(|card| card.kind == JobKind::Question)
    }

    pub(super) fn preview_task(&mut self, id: &str) {
        if self.is_question_job(id) {
            return;
        }
        self.task_history.cancel_transcript();
        if !self
            .chats
            .iter()
            .any(|chat| chat.task_id().is_some_and(|task| task.as_ref() == id))
            && self.load_archived_chat(id)
        {
            return;
        }
        if let Err(error) = self.focus_task(id) {
            self.flash(error);
        }
    }
}

/// Fires when a known task changes status, or when a new one shows up working.
/// A task first seen already finished is recorded quietly, so a restored
/// session does not replay yesterday's tasks.
///
/// `previous` is keyed by id, because a session reset reuses positions. The
/// chats rarely move, so a task is looked for at its own position first.
pub(crate) fn diff_task_states<'a>(
    previous: &mut Vec<(Arc<str>, TaskStatus)>,
    current: impl Iterator<Item = TaskState<'a>>,
    mut emit: impl FnMut(TaskState<'a>),
) {
    let mut next = Vec::with_capacity(previous.len());
    let mut known: Option<HashMap<&str, TaskStatus>> = None;
    for (position, task) in current.enumerate() {
        let prior = match previous.get(position) {
            Some((id, status)) if id == task.id => Some(*status),
            _ => known
                .get_or_insert_with(|| {
                    let mut known = HashMap::with_capacity(previous.len());
                    for (id, status) in previous.iter() {
                        known.entry(id.as_ref()).or_insert(*status);
                    }
                    known
                })
                .get(task.id.as_ref())
                .copied(),
        };
        let announce = match prior {
            Some(status) => status != task.status,
            None => task.status == TaskStatus::Working,
        };
        if announce {
            emit(task);
        }
        next.push((Arc::clone(task.id), task.status));
    }
    *previous = next;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::{
        RESEARCH_NAME, app_with_subagent_id, cancel_app, close_subagent_transcript, end_turn,
        error_app, finish_subagent, rendered, start_subagent,
    };
    use crate::chat::{CANCELLED_TEXT, DONE_TEXT, ERROR_TEXT};
    use crate::repaint::expect::{OWED, QUIET};
    use caudra_storage::sessions::StoredSubagentOutcome;
    use test_case::test_case;

    const TASK_ID: &str = "toolu_01";
    const OTHER_ID: &str = "toolu_02";
    const ERROR_ID: &str = "toolu_03";
    const MISSING_ID: &str = "toolu_nope";
    const BUILD_NAME: &str = "build";
    const UNCHANGED_CHAT: usize = 2;

    fn activity_card(id: &str, status: &str, kind: JobKind) -> TaskCard {
        serde_json::from_value(serde_json::json!({
            "task_id": id, "invocation_id": id, "call_id": id, "root_call_id": id,
            "label": BUILD_NAME, "state": status, "kind": kind, "background": true,
            "mode": "build", "generation": 1, "created_at": 0, "updated_at": 0
        }))
        .unwrap()
    }

    #[test_case("queued", true; "queued")]
    #[test_case("running", true; "running")]
    #[test_case("cancelling", true; "cancelling")]
    #[test_case("succeeded", false; "succeeded")]
    #[test_case("failed", false; "failed")]
    #[test_case("cancelled", false; "cancelled")]
    fn activity_counts_runtime_states_without_transcripts(status: &str, active: bool) {
        let cards = [
            activity_card(TASK_ID, status, JobKind::Agent),
            activity_card(OTHER_ID, status, JobKind::Shell),
        ];
        assert_eq!(
            TaskActivity::new(&cards, None, &[], std::iter::empty()),
            TaskActivity {
                agents: usize::from(active),
                shells: usize::from(active),
            }
        );
    }

    #[test_case("running", TaskStatus::Working, 1; "deduplicate")]
    #[test_case("cancelled", TaskStatus::Working, 0; "runtime_overrides_stale_chat")]
    #[test_case("running", TaskStatus::Done, 1; "resumed_runtime_overrides_finished_chat")]
    fn activity_counts_prefer_runtime(status: &str, chat_status: TaskStatus, agents: usize) {
        let id = Arc::from(TASK_ID);
        let cards = [activity_card(TASK_ID, status, JobKind::Agent)];
        let chats = [state(&id, chat_status), state(&id, chat_status)];
        assert_eq!(
            TaskActivity::new(&cards, None, &[], chats.into_iter()),
            TaskActivity { agents, shells: 0 }
        );
    }

    #[test]
    fn activity_counts_merge_foreground_chats_and_mixed_shell_owners() {
        let main = Arc::from(MAIN_TASK_ID);
        let task = Arc::from(TASK_ID);
        let finished = Arc::from(ERROR_ID);
        let mut child_shell = activity_card(OTHER_ID, "cancelling", JobKind::Shell);
        child_shell.owner = JobOwner::Child {
            invocation_id: TASK_ID.into(),
        };
        let cards = [
            child_shell,
            activity_card(MISSING_ID, "queued", JobKind::Shell),
        ];
        let chats = [
            state(&main, TaskStatus::Working),
            state(&task, TaskStatus::Working),
            state(&finished, TaskStatus::Error),
        ];
        assert_eq!(
            TaskActivity::new(&cards, None, &[], chats.into_iter()),
            TaskActivity {
                agents: 1,
                shells: 2
            }
        );
        assert_eq!(
            TaskActivity::new(&[], None, &[], std::iter::empty()),
            TaskActivity::default()
        );
    }

    #[test_case(RosterState::Pending, true; "queued_agent")]
    #[test_case(RosterState::Running, true; "running_agent")]
    #[test_case(RosterState::Completed, false; "completed_agent")]
    #[test_case(RosterState::Failed, false; "failed_agent")]
    #[test_case(RosterState::Cancelled, false; "cancelled_agent")]
    fn activity_counts_workflow_agents_not_runs(status: RosterState, active: bool) {
        let mut run: RunSnapshot = serde_json::from_value(serde_json::json!({
            "run_id": OTHER_ID, "display_name": BUILD_NAME, "workflow_name": BUILD_NAME,
            "source_kind": "builtin", "status": "active", "revision": 1,
            "execution_epoch": 1, "agent_budget": 1, "created_at": 0, "updated_at": 0,
            "roster": [{
                "call_key": 1, "label": BUILD_NAME, "task_id": TASK_ID,
                "state": status, "tokens_used": 0, "duration_ms": 0
            }]
        }))
        .unwrap();
        let id = Arc::from(TASK_ID);
        let count = |run: &RunSnapshot, runtime: &[TaskCard]| {
            TaskActivity::new(
                runtime,
                None,
                std::slice::from_ref(run),
                [state(&id, TaskStatus::Working)].into_iter(),
            )
        };
        assert_eq!(count(&run, &[]).agents, usize::from(active));
        let terminal = [activity_card(TASK_ID, "cancelled", JobKind::Agent)];
        assert_eq!(count(&run, &terminal), TaskActivity::default());
        for status in [
            RunStatus::Paused,
            RunStatus::BudgetLimited,
            RunStatus::Interrupted,
            RunStatus::Completed,
            RunStatus::Cancelled,
            RunStatus::Failed,
        ] {
            run.status = status;
            assert_eq!(count(&run, &[]), TaskActivity::default());
        }
        run.status = RunStatus::Active;
        run.roster.clear();
        assert_eq!(
            TaskActivity::new(&[], None, &[run], std::iter::empty()),
            TaskActivity::default()
        );
    }

    fn app_with_two_subagents() -> App {
        let mut app = app_with_subagent_id(TASK_ID);
        start_subagent(&mut app, OTHER_ID, BUILD_NAME);
        app
    }

    /// Restores the two subagents in the reverse of the order their ids
    /// suggest, so a lookup guessing a position from an id lands on the wrong
    /// transcript instead of being right by accident.
    fn restored_app_with_two_subagents() -> App {
        let mut app = app_with_subagent_id(OTHER_ID);
        start_subagent(&mut app, TASK_ID, BUILD_NAME);
        // Only a subagent that handed over its transcript survives a reload,
        // so both have to close before the session is written.
        close_subagent_transcript(&mut app, OTHER_ID);
        close_subagent_transcript(&mut app, TASK_ID);
        app.reset_ui_chrome();
        app.restore_display();
        app
    }

    fn state(id: &Arc<str>, status: TaskStatus) -> TaskState<'_> {
        TaskState {
            id,
            name: "task",
            status,
        }
    }

    fn collect(
        previous: &mut Vec<(Arc<str>, TaskStatus)>,
        current: &[(Arc<str>, TaskStatus)],
    ) -> Vec<(String, TaskStatus)> {
        let mut fired = Vec::new();
        diff_task_states(
            previous,
            current.iter().map(|(id, status)| state(id, *status)),
            |task| fired.push((task.id.to_string(), task.status)),
        );
        fired
    }

    /// Identity lives on the chat, not in `chat_index`: that one is wiped at
    /// the end of every turn, while the picker keeps addressing tasks long
    /// after.
    #[test_case(MAIN_TASK_ID, Some(0) ; "main")]
    #[test_case(TASK_ID, Some(1)      ; "subagent")]
    #[test_case(MISSING_ID, None      ; "unknown_id")]
    fn focus_addresses_a_task_by_id_alone(id: &str, expected: Option<usize>) {
        let mut app = app_with_two_subagents();
        app.focus_task(OTHER_ID).unwrap();
        assert_eq!(app.active_chat, UNCHANGED_CHAT);
        app.chat_index.clear();

        let err = app.focus_task(id).err();

        assert_eq!(
            err,
            expected
                .is_none()
                .then(|| format!("{UNKNOWN_TASK_ERR}{id}"))
        );
        assert_eq!(app.active_chat, expected.unwrap_or(UNCHANGED_CHAT));
    }

    /// A reload rebuilds the chats from scratch, so the id is all the picker
    /// has left to aim with.
    #[test_case(OTHER_ID, RESEARCH_NAME, 1 ; "first_restored")]
    #[test_case(TASK_ID, BUILD_NAME, 2     ; "second_restored")]
    fn focus_addresses_a_restored_task_by_id(id: &str, name: &str, expected: usize) {
        let mut app = restored_app_with_two_subagents();
        app.focus_task(id).unwrap();

        assert_eq!(app.active_chat, expected);
        let chat = &app.chats[app.active_chat];
        assert_eq!(chat.task_id().map(|task_id| &**task_id), Some(id));
        assert_eq!(chat.name, name);
    }

    /// A subagent reaches disk when it spawns but its transcript only when it
    /// ends, so quitting mid-turn strands one with no messages. Restoring it
    /// would pin a task no agent backs at the top of the picker, running
    /// forever. The reload drops it instead.
    #[test]
    fn a_subagent_stranded_without_a_transcript_is_not_restored() {
        let mut app = app_with_subagent_id(TASK_ID);
        start_subagent(&mut app, OTHER_ID, BUILD_NAME);
        close_subagent_transcript(&mut app, OTHER_ID);

        app.reset_ui_chrome();
        app.restore_display();

        let restored: Vec<_> = app
            .task_states()
            .map(|task| (task.id.to_string(), task.status))
            .collect();
        assert_eq!(restored, vec![(OTHER_ID.to_owned(), TaskStatus::Done)]);
        let recorded: Vec<_> = app
            .state
            .session
            .subagents()
            .iter()
            .map(|sa| sa.tool_use_id.clone())
            .collect();
        assert_eq!(recorded, vec![OTHER_ID.to_owned()], "and stays dropped");
    }

    /// The `task` tool closes the subagent session before it reports a failure,
    /// so the `SubagentHistory` that only knows "it ended" always arrives before
    /// the `ToolDone` holding the verdict. Let the first one decide and every
    /// failure reads as done.
    #[test_case(
        |app: &mut App| close_subagent_transcript(app, TASK_ID),
        TaskStatus::Done, DONE_TEXT
        ; "a_close_nothing_follows_reads_as_done"
    )]
    #[test_case(
        |app| {
            close_subagent_transcript(app, TASK_ID);
            finish_subagent(app, TASK_ID, true);
        },
        TaskStatus::Error, ERROR_TEXT
        ; "a_late_verdict_corrects_the_close"
    )]
    #[test_case(
        |app| {
            finish_subagent(app, TASK_ID, true);
            close_subagent_transcript(app, TASK_ID);
        },
        TaskStatus::Error, ERROR_TEXT
        ; "a_close_never_clears_a_verdict"
    )]
    fn the_most_specific_ending_decides(end: fn(&mut App), status: TaskStatus, text: &str) {
        let mut app = app_with_subagent_id(TASK_ID);
        end(&mut app);
        assert_eq!(app.chats[1].task_status(), status);
        assert_eq!(app.chats[1].last_message_text(), text);
    }

    #[test]
    fn completion_kill_and_error_outcomes_restore_exactly() {
        let mut app = app_with_subagent_id(TASK_ID);
        start_subagent(&mut app, OTHER_ID, BUILD_NAME);
        start_subagent(&mut app, ERROR_ID, RESEARCH_NAME);

        close_subagent_transcript(&mut app, TASK_ID);
        finish_subagent(&mut app, TASK_ID, false);
        app.focus_task(OTHER_ID).unwrap();
        let actions = app.handle_subagent_cancel();
        assert!(
            matches!(actions.as_slice(), [Action::CancelSubagent { tool_use_id }] if tool_use_id == OTHER_ID)
        );
        close_subagent_transcript(&mut app, OTHER_ID);
        close_subagent_transcript(&mut app, ERROR_ID);
        finish_subagent(&mut app, ERROR_ID, true);

        let stored = app
            .state
            .session
            .subagents()
            .iter()
            .map(|subagent| (subagent.tool_use_id.as_str(), subagent.outcome))
            .collect::<Vec<_>>();
        assert_eq!(
            stored,
            [
                (TASK_ID, StoredSubagentOutcome::Done),
                (OTHER_ID, StoredSubagentOutcome::Killed),
                (ERROR_ID, StoredSubagentOutcome::Error),
            ]
        );

        app.reset_ui_chrome();
        app.restore_display();

        for (id, outcome, text, status) in [
            (TASK_ID, TaskOutcome::Done, DONE_TEXT, TaskStatus::Done),
            (
                OTHER_ID,
                TaskOutcome::Killed,
                CANCELLED_TEXT,
                TaskStatus::Error,
            ),
            (ERROR_ID, TaskOutcome::Error, ERROR_TEXT, TaskStatus::Error),
        ] {
            let chat = app
                .chats
                .iter()
                .find(|chat| chat.task_id().is_some_and(|task_id| &**task_id == id))
                .unwrap();
            assert_eq!(chat.task_outcome(), Some(outcome));
            assert_eq!(chat.last_message_text(), text);
            assert_eq!(chat.task_status(), status);
        }
    }

    /// No way of ending a turn may leave a task `working`: nothing runs after
    /// to correct it, and the picker would spin on it forever. The finished
    /// task comes along to show the sweep leaves it alone.
    #[test_case(end_turn as fn(&mut App) ; "turn_end")]
    #[test_case(error_app                ; "parent_error")]
    #[test_case(cancel_app               ; "user_cancel")]
    fn a_turn_ending_terminalizes_every_unfinished_task(terminate: fn(&mut App)) {
        let mut app = app_with_two_subagents();
        finish_subagent(&mut app, TASK_ID, false);
        assert_eq!(app.chats[2].task_status(), TaskStatus::Working);

        terminate(&mut app);

        assert_eq!(
            app.task_states().map(|t| t.status).collect::<Vec<_>>(),
            vec![TaskStatus::Done, TaskStatus::Error]
        );
    }

    /// The picker remembers the focused id before it previews anything and
    /// goes back there on cancel. With two entries claiming focus, or none,
    /// the user is stranded on a task they were only peeking at.
    #[test_case(MAIN_TASK_ID, 0 ; "main")]
    #[test_case(TASK_ID, 1      ; "first_task")]
    #[test_case(OTHER_ID, 2     ; "second_task")]
    fn exactly_one_task_reports_focused(id: &str, expected: usize) {
        let mut app = app_with_two_subagents();
        app.focus_task(OTHER_ID).unwrap();
        app.focus_task(id).unwrap();

        let tasks = app.tasks();
        let focused: Vec<_> = tasks
            .iter()
            .enumerate()
            .filter(|(_, task)| task.focused)
            .map(|(idx, task)| (idx, &*task.id))
            .collect();
        assert_eq!(focused, vec![(expected, id)]);
    }

    /// A task announces itself the moment it shows up working and on every
    /// change after, never twice for the same state. A session reset forgets
    /// it, so running the same task again reads as new.
    #[test]
    fn diff_announces_first_sight_and_every_change() {
        let id: Arc<str> = Arc::from(TASK_ID);
        let working = [(Arc::clone(&id), TaskStatus::Working)];
        let mut previous = Vec::new();

        assert_eq!(
            collect(&mut previous, &working),
            vec![(TASK_ID.to_owned(), TaskStatus::Working)]
        );
        assert!(collect(&mut previous, &working).is_empty());
        assert_eq!(
            collect(&mut previous, &[(Arc::clone(&id), TaskStatus::Done)]),
            vec![(TASK_ID.to_owned(), TaskStatus::Done)]
        );

        assert!(collect(&mut previous, &[]).is_empty());
        assert!(previous.is_empty());
        assert_eq!(
            collect(&mut previous, &working),
            vec![(TASK_ID.to_owned(), TaskStatus::Working)]
        );
    }

    /// A task first seen already finished stays quiet, so a reload does not
    /// replay old news. It is still recorded, or its next change would look
    /// like another first sight and stay quiet too.
    #[test]
    fn a_task_first_seen_finished_is_recorded_silently() {
        let one: Arc<str> = Arc::from(TASK_ID);
        let two: Arc<str> = Arc::from(OTHER_ID);
        let mut previous = Vec::new();

        assert!(collect(&mut previous, &[(Arc::clone(&one), TaskStatus::Done)]).is_empty());
        assert_eq!(
            collect(&mut previous, &[(one, TaskStatus::Error)]),
            vec![(TASK_ID.to_owned(), TaskStatus::Error)]
        );

        assert_eq!(
            collect(&mut previous, &[(Arc::clone(&two), TaskStatus::Working)]),
            vec![(OTHER_ID.to_owned(), TaskStatus::Working)]
        );
        assert_eq!(previous, vec![(two, TaskStatus::Working)]);
    }

    /// Tasks are looked for at their old position first. One that moved is
    /// still found by id, so a chat closing ahead of it announces nothing.
    #[test_case(TaskStatus::Done, false; "moved_unchanged")]
    #[test_case(TaskStatus::Error, true; "moved_and_changed")]
    fn a_moved_task_is_found_by_id(status: TaskStatus, announced: bool) {
        let one: Arc<str> = Arc::from(TASK_ID);
        let two: Arc<str> = Arc::from(OTHER_ID);
        let mut previous = Vec::new();
        collect(
            &mut previous,
            &[
                (Arc::clone(&one), TaskStatus::Working),
                (Arc::clone(&two), TaskStatus::Done),
            ],
        );

        assert_eq!(
            collect(&mut previous, &[(two, status)]),
            announced
                .then(|| (OTHER_ID.to_owned(), status))
                .into_iter()
                .collect::<Vec<_>>()
        );
    }

    /// An open picker only rebuilds once a row it shows could have moved, and
    /// then always: a rename and a new chat each reach it.
    #[test]
    fn an_open_picker_rebuilds_only_when_a_row_moved() {
        const RENAMED: &str = "renamed";
        const DEPLOY_NAME: &str = "deploy";
        let mut app = app_with_two_subagents();
        let _ = app.tasks_browse();
        assert_eq!(app.refresh_task_picker(), Dirty::NO, "{QUIET}");

        app.chats[1].name = RENAMED.into();
        assert_eq!(app.refresh_task_picker(), Dirty::YES, "{OWED}");
        assert_eq!(app.refresh_task_picker(), Dirty::NO, "{QUIET}");
        assert!(rendered(&mut app).contains(RENAMED));

        start_subagent(&mut app, ERROR_ID, DEPLOY_NAME);
        let _ = app.refresh_task_picker();
        assert_eq!(app.refresh_task_picker(), Dirty::NO, "{QUIET}");
        assert!(rendered(&mut app).contains(DEPLOY_NAME));
    }
}
