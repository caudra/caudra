use std::path::PathBuf;
use std::sync::{Arc, Weak};

use caudra_storage::commission_spans::CommissionSpan;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::PermissionMode;
use caudra_workspace::PlanRef;
use serde::Serialize;

use crate::agent::aside::{AsideChange, AsideEvent};
use crate::session::control::{Controller, QueueListing};
use crate::session::scheduler::WakeSuppression;
use crate::tools::native::plan::PlanWriteResult;
use crate::types::{
    AgentEvent, AutopilotEvent, Envelope, SharedBuf, SubagentInfo, TaskProvenance,
    WorkflowProvenance,
};
use crate::{AgentMode, GoalSnapshot};

/// State at a subscription's publication boundary. The first stream item follows `sequence`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub session_id: Option<SessionId>,
    pub sequence: u64,
    pub run_id: u64,
    pub first_run_id: u64,
    pub epoch: u64,
    pub history_revision: u64,
    pub queue_revision: Option<u64>,
    /// Where the session works: where its runtime started it, or where a
    /// boundary last moved it. `None` while the hub knows neither, as for a
    /// session it took up running.
    pub cwd: Option<PathBuf>,
    /// What waited in the queue at `queue_revision`, where the session's runtime lists it.
    pub queue: Option<Box<QueueListing>>,
    /// What the session showed its controllers once the events before `sequence` landed.
    pub state: Box<SessionState>,
    /// Where the main agent last ended a run or started a queued one.
    pub run_boundary: Option<Box<RunBoundary>>,
}

/// The event that ended the main agent's run or started its next from the queue, and the
/// sequence it was published at, so a reader that missed it can still take it.
#[derive(Debug, Clone)]
pub struct RunBoundary {
    pub sequence: u64,
    pub envelope: Arc<Envelope>,
}

impl RunBoundary {
    pub(crate) fn marks(event: &AgentEvent) -> bool {
        matches!(
            event,
            AgentEvent::Done { .. }
                | AgentEvent::Error { .. }
                | AgentEvent::QueueItemConsumed { .. }
                | AgentEvent::QueueBatchConsumed { .. }
        )
    }
}

impl PartialEq for RunBoundary {
    fn eq(&self, other: &Self) -> bool {
        self.sequence == other.sequence && Arc::ptr_eq(&self.envelope, &other.envelope)
    }
}

impl Eq for RunBoundary {}

/// What a controller mirrors to show the session as every other controller does. The events
/// that change it fold into it as they are published, so a snapshot and the events after it
/// never disagree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionState {
    pub title: Option<String>,
    pub selection: SessionSelection,
    pub permission_mode: Option<PermissionMode>,
    pub goal: Option<SessionGoal>,
    /// The engagement autopilot is on, while it is engaged.
    pub autopilot: Option<u32>,
    /// The plan the main agent last wrote, since the session started.
    pub plan: Option<PlanWriteResult>,
    /// Questions and permission prompts nobody answered yet, oldest first.
    pub pending_asks: Vec<PendingAsk>,
    /// The live tool buffers whose calls have yet to settle, oldest first.
    pub running_buffers: RunningBuffers,
    /// Side questions still being answered, oldest first.
    pub asides: Vec<OpenAside>,
    /// The automatic wakes the runtime holds, and why.
    pub wakes: WakeSuppression,
    /// The marker that opened the commission the session works on, while it does.
    pub commission: Option<CommissionSpan>,
}

/// A side question whose run has not ended, as its `Started` event told it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenAside {
    pub aside_id: u64,
    pub thread_id: u64,
    pub task_id: Option<String>,
    pub clarifying: bool,
    pub controller: Option<Controller>,
    pub question: String,
}

/// A change one controller made that every other controller shows. Each carries the whole of
/// its part, so a mirror replaces what it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SessionStateChange {
    Selection(SessionSelection),
    PermissionMode { mode: PermissionMode },
    Goal { goal: Option<SessionGoal> },
    Title { title: String },
    Plan { plan: PlanWriteResult },
    Wakes(WakeSuppression),
}

/// What the session's next prompted run starts with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SessionSelection {
    /// `None` while no controller picked one, so each prompt runs in its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<SelectedMode>,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    pub fast: bool,
    /// The mode runs keep starting in while a move into plan waits for the session's work to
    /// finish, `None` once `mode` is in force.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_force: Option<SelectedMode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SelectedMode {
    Build,
    ReadOnly,
    Plan { path: PathBuf },
    RemotePlan { plan: PlanRef },
}

impl From<&AgentMode> for SelectedMode {
    fn from(mode: &AgentMode) -> Self {
        match mode {
            AgentMode::Build => Self::Build,
            AgentMode::ReadOnly => Self::ReadOnly,
            AgentMode::Plan(path) => Self::Plan { path: path.clone() },
            AgentMode::RemotePlan(plan) => Self::RemotePlan { plan: plan.clone() },
        }
    }
}

impl From<SelectedMode> for AgentMode {
    fn from(mode: SelectedMode) -> Self {
        match mode {
            SelectedMode::Build => Self::Build,
            SelectedMode::ReadOnly => Self::ReadOnly,
            SelectedMode::Plan { path } => Self::Plan(path),
            SelectedMode::RemotePlan { plan } => Self::RemotePlan(plan),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionGoal {
    /// The goal's number in the session's goal log.
    pub number: u32,
    pub condition: String,
}

impl From<&GoalSnapshot> for SessionGoal {
    fn from(goal: &GoalSnapshot) -> Self {
        Self {
            number: goal.goal,
            condition: goal.condition.to_string(),
        }
    }
}

/// The event that opened a question or a permission prompt, as every subscriber received it.
#[derive(Debug, Clone)]
pub struct PendingAsk {
    pub request_id: String,
    pub envelope: Arc<Envelope>,
}

impl PartialEq for PendingAsk {
    fn eq(&self, other: &Self) -> bool {
        self.request_id == other.request_id && Arc::ptr_eq(&self.envelope, &other.envelope)
    }
}

impl Eq for PendingAsk {}

/// The live tool buffers a session's calls write, each until its call settles. A host's hub
/// holds each weakly, so it keeps no buffer alive past the call that writes it, and leaves out
/// one nothing holds any more.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunningBuffers(pub Vec<RunningBuffer>);

/// A live tool buffer with what the event that carried it named besides.
#[derive(Debug, Clone)]
pub struct RunningBuffer {
    pub call_id: String,
    pub buffer: HeldBuffer,
    pub subagent: Option<SubagentInfo>,
    pub run_id: u64,
    pub workflow: Option<WorkflowProvenance>,
    pub task: Option<Arc<TaskProvenance>>,
}

#[derive(Debug, Clone)]
pub enum HeldBuffer {
    /// The host's own, which the call that writes it holds.
    Live(Weak<SharedBuf>),
    /// A front end's copy of a host's buffer, which it holds until the call settles.
    Copied(Arc<SharedBuf>),
}

impl HeldBuffer {
    pub fn upgrade(&self) -> Option<Arc<SharedBuf>> {
        match self {
            Self::Live(buffer) => buffer.upgrade(),
            Self::Copied(buffer) => Some(Arc::clone(buffer)),
        }
    }

    fn as_ptr(&self) -> *const SharedBuf {
        match self {
            Self::Live(buffer) => buffer.as_ptr(),
            Self::Copied(buffer) => Arc::as_ptr(buffer),
        }
    }
}

impl RunningBuffer {
    /// The buffer `envelope` carries, held as `hold` holds it.
    pub fn carried(
        envelope: &Envelope,
        hold: impl FnOnce(&Arc<SharedBuf>) -> HeldBuffer,
    ) -> Option<Self> {
        let AgentEvent::LiveToolBuf { id, body } = &envelope.event else {
            return None;
        };
        Some(Self {
            call_id: id.clone(),
            buffer: hold(body),
            subagent: envelope.subagent.clone(),
            run_id: envelope.run_id,
            workflow: envelope.workflow.clone(),
            task: envelope.task.clone(),
        })
    }

    /// The event that carried the buffer, while anything still holds the buffer.
    pub fn envelope(&self) -> Option<Envelope> {
        Some(Envelope {
            event: AgentEvent::LiveToolBuf {
                id: self.call_id.clone(),
                body: self.buffer.upgrade()?,
            },
            subagent: self.subagent.clone(),
            run_id: self.run_id,
            workflow: self.workflow.clone(),
            task: self.task.clone(),
        })
    }
}

impl PartialEq for RunningBuffer {
    fn eq(&self, other: &Self) -> bool {
        self.call_id == other.call_id && self.buffer.as_ptr() == other.buffer.as_ptr()
    }
}

impl Eq for RunningBuffer {}

impl RunningBuffers {
    /// The events that carried the buffers something still holds, oldest first.
    pub fn envelopes(&self) -> impl Iterator<Item = Envelope> + '_ {
        self.0.iter().filter_map(RunningBuffer::envelope)
    }

    /// Follows the buffer `envelope` carries, or lets go of the ones of the call it settles.
    fn observe(&mut self, envelope: &Envelope) {
        if let Some(running) =
            RunningBuffer::carried(envelope, |body| HeldBuffer::Live(Arc::downgrade(body)))
        {
            self.0.retain(|held| {
                held.buffer.as_ptr() != running.buffer.as_ptr() && held.buffer.upgrade().is_some()
            });
            self.0.push(running);
            return;
        }
        let settled = match &envelope.event {
            AgentEvent::ToolDone(done) => &done.id,
            AgentEvent::ToolAbandoned { id, .. } => id,
            _ => return,
        };
        self.0.retain(|held| held.call_id != *settled);
    }
}

impl SessionState {
    pub(crate) fn observe(&mut self, envelope: &Arc<Envelope>) {
        let main = envelope.subagent.is_none() && envelope.task.is_none();
        self.running_buffers.observe(envelope);
        match &envelope.event {
            AgentEvent::SessionState(change) => self.apply(change),
            AgentEvent::SessionTitle {
                title: Some(title), ..
            } => self.title = Some(title.clone()),
            AgentEvent::SettingsChanged { model, thinking } if main => {
                self.selection.model.clone_from(model);
                self.selection.thinking.clone_from(thinking);
            }
            AgentEvent::GoalFinished { .. } | AgentEvent::GoalClearedAfterError { .. } if main => {
                self.goal = None;
            }
            AgentEvent::Autopilot(AutopilotEvent::Engaged { engagement, .. }) => {
                self.autopilot = Some(*engagement);
            }
            AgentEvent::Autopilot(AutopilotEvent::Ended { .. }) => self.autopilot = None,
            AgentEvent::Question(question) => self.ask(&question.request_id, envelope),
            AgentEvent::PermissionRequest(request)
            | AgentEvent::PermissionRequestUpdated(request) => self.ask(&request.id, envelope),
            AgentEvent::QuestionClosed { request_id }
            | AgentEvent::QuestionResolved { request_id, .. }
            | AgentEvent::PermissionRequestResolved { request_id, .. } => {
                self.pending_asks
                    .retain(|ask| ask.request_id != *request_id);
            }
            AgentEvent::Aside(aside) => self.follow_aside(aside),
            AgentEvent::CommissionSpan(span) => {
                self.commission = span.kind.opens().then_some(**span);
            }
            _ => {}
        }
    }

    fn follow_aside(&mut self, aside: &AsideEvent) {
        let AsideEvent {
            aside_id,
            thread_id,
            task_id,
            controller,
            clarifying,
            change,
        } = aside;
        match change {
            AsideChange::Started { question } => {
                self.asides.retain(|open| open.aside_id != *aside_id);
                self.asides.push(OpenAside {
                    aside_id: *aside_id,
                    thread_id: *thread_id,
                    task_id: task_id.clone(),
                    clarifying: *clarifying,
                    controller: controller.clone(),
                    question: question.clone(),
                });
            }
            AsideChange::Update { .. } => {}
            AsideChange::Ended { .. } => self.asides.retain(|open| open.aside_id != *aside_id),
        }
    }

    fn apply(&mut self, change: &SessionStateChange) {
        match change {
            SessionStateChange::Selection(selection) => self.selection.clone_from(selection),
            SessionStateChange::PermissionMode { mode } => {
                self.permission_mode = Some(mode.clone());
            }
            SessionStateChange::Goal { goal } => self.goal.clone_from(goal),
            SessionStateChange::Title { title } => self.title = Some(title.clone()),
            SessionStateChange::Plan { plan } => self.plan = Some(plan.clone()),
            SessionStateChange::Wakes(wakes) => self.wakes.clone_from(wakes),
        }
    }

    fn ask(&mut self, request_id: &str, envelope: &Arc<Envelope>) {
        let ask = PendingAsk {
            request_id: request_id.to_owned(),
            envelope: Arc::clone(envelope),
        };
        match self
            .pending_asks
            .iter_mut()
            .find(|pending| pending.request_id == request_id)
        {
            Some(pending) => *pending = ask,
            None => self.pending_asks.push(ask),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_storage::autopilot::AutopilotEnd;
    use caudra_storage::tool_calls::AbandonReason;
    use test_case::test_case;

    use super::{SessionGoal, SessionState, SessionStateChange};
    use crate::agent::aside::{AsideChange, AsideEnd, AsideEvent};
    use crate::session::scheduler::{WAKES_SUPPRESSED_RUN_ERROR, WakeSuppression};
    use crate::types::{
        AgentEvent, Answerer, AutopilotEvent, Envelope, HOST_EVENT_RUN_ID, QuestionEvent, SharedBuf,
    };

    const FIRST_ASK: &str = "first";
    const SECOND_ASK: &str = "second";
    const CONDITION: &str = "the tests pass";
    const ENGAGEMENT: u32 = 3;
    const FIRST_SIDE: u64 = 1;
    const SECOND_SIDE: u64 = 2;
    const RUNNING_CALL: &str = "toolu_running";
    const DROPPED_CALL: &str = "toolu_dropped";
    const RUNNING_LOST: &str = "the hub must keep a buffer something holds once, until it settles";
    const RUNNING_KEPT_ALIVE: &str = "the hub must keep no live buffer alive";
    const SETTLED_KEPT: &str = "the hub must let go of a buffer whose call settled";

    fn published(event: AgentEvent) -> Arc<Envelope> {
        Arc::new(Envelope {
            event,
            subagent: None,
            run_id: HOST_EVENT_RUN_ID,
            workflow: None,
            task: None,
        })
    }

    fn question(request_id: &str) -> Arc<Envelope> {
        published(AgentEvent::Question(Box::new(QuestionEvent {
            request_id: request_id.into(),
            ..QuestionEvent::default()
        })))
    }

    #[test_case(AgentEvent::QuestionClosed { request_id: FIRST_ASK.into() }; "closed")]
    #[test_case(AgentEvent::QuestionResolved { request_id: FIRST_ASK.into(), by: Answerer::default() }; "resolved")]
    fn an_answered_ask_leaves_the_pending_ones(answer: AgentEvent) {
        let mut state = SessionState::default();
        let first = question(FIRST_ASK);
        let second = question(SECOND_ASK);
        let asked_again = question(FIRST_ASK);
        state.observe(&first);
        state.observe(&second);
        state.observe(&asked_again);
        assert_eq!(state.pending_asks.len(), 2);
        assert!(Arc::ptr_eq(&state.pending_asks[0].envelope, &asked_again));

        state.observe(&published(answer));

        let pending: Vec<_> = state
            .pending_asks
            .iter()
            .map(|ask| ask.request_id.as_str())
            .collect();
        assert_eq!(pending, [SECOND_ASK]);
    }

    fn aside(aside_id: u64, change: AsideChange) -> Arc<Envelope> {
        published(AgentEvent::Aside(Box::new(AsideEvent {
            aside_id,
            thread_id: aside_id,
            task_id: None,
            controller: None,
            clarifying: false,
            change,
        })))
    }

    #[test]
    fn an_ended_aside_leaves_the_open_ones() {
        let mut state = SessionState::default();
        for aside_id in [FIRST_SIDE, SECOND_SIDE] {
            state.observe(&aside(
                aside_id,
                AsideChange::Started {
                    question: CONDITION.into(),
                },
            ));
        }
        state.observe(&aside(
            FIRST_SIDE,
            AsideChange::Ended {
                end: AsideEnd::cancelled(),
            },
        ));

        let open: Vec<_> = state.asides.iter().map(|open| open.aside_id).collect();
        assert_eq!(open, [SECOND_SIDE]);
    }

    #[test]
    fn an_ended_goal_and_autopilot_leave_the_mirror() {
        let mut state = SessionState::default();
        state.observe(&published(
            SessionStateChange::Goal {
                goal: Some(SessionGoal {
                    number: 1,
                    condition: CONDITION.into(),
                }),
            }
            .into(),
        ));
        state.observe(&published(AgentEvent::Autopilot(AutopilotEvent::Engaged {
            engagement: ENGAGEMENT,
            goal: Some(CONDITION.into()),
        })));
        assert_eq!(state.autopilot, Some(ENGAGEMENT));
        assert!(state.goal.is_some());

        state.observe(&published(AgentEvent::GoalClearedAfterError {
            condition: CONDITION.into(),
            message: CONDITION.into(),
            autopilot_owned: true,
        }));
        state.observe(&published(AgentEvent::Autopilot(AutopilotEvent::Ended {
            reason: AutopilotEnd::Error {
                message: CONDITION.into(),
            },
            engagement: ENGAGEMENT,
            spend: Default::default(),
        })));

        assert_eq!(state.goal, None);
        assert_eq!(state.autopilot, None);
    }

    #[test]
    fn the_mirror_holds_the_wakes_the_runtime_published_last() {
        let mut state = SessionState::default();
        let mut held = WakeSuppression::default();
        held.suppress(WAKES_SUPPRESSED_RUN_ERROR);

        state.observe(&published(SessionStateChange::Wakes(held.clone()).into()));
        let while_held = state.wakes.clone();
        state.observe(&published(
            SessionStateChange::Wakes(WakeSuppression::default()).into(),
        ));

        assert_eq!(while_held, held);
        assert!(!state.wakes.suppressed());
    }

    fn live(call_id: &str, buffer: &Arc<SharedBuf>) -> Arc<Envelope> {
        published(AgentEvent::LiveToolBuf {
            id: call_id.into(),
            body: Arc::clone(buffer),
        })
    }

    fn running_calls(state: &SessionState) -> Vec<String> {
        state
            .running_buffers
            .0
            .iter()
            .map(|running| running.call_id.clone())
            .collect()
    }

    /// FU-ATTACHBUFFERS: the hub keeps each live buffer until its call settles, holding it
    /// weakly, and lets go of one nothing else holds.
    #[test]
    fn a_running_buffer_stays_until_its_call_settles() {
        let mut state = SessionState::default();
        let running = Arc::new(SharedBuf::new());
        let dropped = Arc::new(SharedBuf::new());
        state.observe(&live(RUNNING_CALL, &running));
        state.observe(&live(DROPPED_CALL, &dropped));
        drop(dropped);
        state.observe(&live(RUNNING_CALL, &running));
        let before = running_calls(&state);

        state.observe(&published(AgentEvent::ToolAbandoned {
            id: RUNNING_CALL.into(),
            reason: AbandonReason::TurnEnded,
            finished: false,
        }));

        assert_eq!(before, [RUNNING_CALL], "{RUNNING_LOST}");
        assert_eq!(Arc::strong_count(&running), 1, "{RUNNING_KEPT_ALIVE}");
        assert!(running_calls(&state).is_empty(), "{SETTLED_KEPT}");
    }
}
