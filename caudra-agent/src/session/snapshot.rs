use std::path::PathBuf;
use std::sync::Arc;

use caudra_storage::id::CaudraId;
use caudra_storage::sessions::PermissionMode;
use caudra_workspace::PlanRef;
use serde::Serialize;

use crate::session::control::QueueListing;
use crate::tools::native::plan::PlanWriteResult;
use crate::types::{AgentEvent, AutopilotEvent, Envelope};
use crate::{AgentMode, GoalSnapshot};

/// State at a subscription's publication boundary. The first stream item follows `sequence`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub session_id: Option<CaudraId>,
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

impl SessionState {
    pub(crate) fn observe(&mut self, envelope: &Arc<Envelope>) {
        let main = envelope.subagent.is_none() && envelope.task.is_none();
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
            _ => {}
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
    use test_case::test_case;

    use super::{SessionGoal, SessionState, SessionStateChange};
    use crate::types::{
        AgentEvent, Answerer, AutopilotEvent, Envelope, HOST_EVENT_RUN_ID, QuestionEvent,
    };

    const FIRST_ASK: &str = "first";
    const SECOND_ASK: &str = "second";
    const CONDITION: &str = "the tests pass";
    const ENGAGEMENT: u32 = 3;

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
}
