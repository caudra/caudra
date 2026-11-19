//! The session's state at one sequence, as a remote front end installs it, and the fold that
//! keeps it current from the events published after it.
//!
//! [`WireSessionSnapshot`] is what the session's event hub captured under its publication lock.
//! A front end folds every later event into it with [`WireSessionSnapshot::observe`], the same
//! way the hub folds them into its own, so the two never disagree. The queue, where the session
//! works and which session it is change without an event: a front end reads the queue again by
//! its revision, and takes the rest from the next boundary.

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use caudra_storage::commission_spans::CommissionSpan;
use caudra_storage::id::{MessageId, SessionId};
use caudra_storage::sessions::PermissionMode;
use serde::{Deserialize, Serialize, de};
#[cfg(test)]
use strum::VariantNames;

use super::buffer::WireBuffer;
use super::event::{WireEnvelope, WireEvent};
use super::frame::NativeError;
use super::host::WireHostSections;
use super::payload::{
    WireAsideChange, WireAsideEvent, WireAutopilotEvent, WireController, WireSessionGoal,
    WireSessionSelection, WireSessionStateChange, WireWakeSuppression,
};
use super::project::Project;
use super::report::WireTabSections;
use super::unproject::FromWire;
use crate::editable_queue::QueueItemId;
use crate::session::control::{
    QueueAttachments, QueueEntrySnapshot, QueueLane, QueueListing, QueuedMode,
};
use crate::session::{
    HeldBuffer, OpenAside, PendingAsk, RunBoundary, RunningBuffer, RunningBuffers, SessionSnapshot,
    SessionState,
};
use crate::task_guidance::{TaskGuidance, TaskGuidanceListing};
use crate::tools::native::plan::PlanWriteResult;
use crate::types::{Envelope, LEARNING_EVENT_RUN_ID};
use crate::{PromptAdmission, QueueDelivery, SteeringQueueEntry};

const NOT_A_BUFFER: &str = "a running buffer's event carries no live buffer";

impl Project for Envelope {
    type Wire = WireEnvelope;

    fn project(&self) -> WireEnvelope {
        WireEnvelope::from(self)
    }
}

impl FromWire for Envelope {
    fn from_wire(wire: WireEnvelope) -> Result<Self, NativeError> {
        let WireEnvelope {
            event,
            subagent,
            run_id,
            workflow,
            task,
        } = wire;
        Ok(Self {
            event: FromWire::from_wire(event)?,
            subagent: FromWire::from_wire(subagent)?,
            run_id,
            workflow,
            task: FromWire::from_wire(task)?,
        })
    }
}

wire_struct!(
    /// A question or permission prompt nobody answered yet, with the event that opened it.
    WirePendingAsk from PendingAsk {
        request_id: String,
        envelope: WireEnvelope,
    }
);

/// The events that carried the buffers the hub's calls still write, each with the buffer as it
/// stands, leaving out one nothing holds any more.
impl Project for RunningBuffers {
    type Wire = Vec<WireEnvelope>;

    fn project(&self) -> Vec<WireEnvelope> {
        self.envelopes()
            .map(|envelope| envelope.project())
            .collect()
    }
}

/// A front end holds each copy until the call that writes it settles.
impl FromWire for RunningBuffers {
    fn from_wire(wire: Vec<WireEnvelope>) -> Result<Self, NativeError> {
        wire.into_iter()
            .map(|envelope| {
                RunningBuffer::carried(&Envelope::from_wire(envelope)?, |body| {
                    HeldBuffer::Copied(Arc::clone(body))
                })
                .ok_or_else(|| NativeError::Malformed(de::Error::custom(NOT_A_BUFFER)))
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

wire_struct!(
    /// The event that last ended the main agent's run or started its next from the queue.
    WireRunBoundary from RunBoundary {
        sequence: u64,
        envelope: WireEnvelope,
    }
);

wire_unit_enum!(
    #[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
    WireQueueLane from QueueLane {
        Submitted,
        Queue,
        Steer,
        Interrupt,
        Held,
        Compact,
    }
);

wire_unit_enum!(
    #[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
    WireQueueDelivery from QueueDelivery {
        Separate,
        TogetherNextTurn,
    }
);

wire_unit_enum!(
    #[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
    WireQueuedMode from QueuedMode { Build, Plan }
);

wire_struct!(
    #[derive(Default, PartialEq, Eq)]
    WireQueueAttachments from QueueAttachments {
        images: usize,
        documents: usize,
        commits: usize,
        mentions: usize,
    }
);

impl WireQueueAttachments {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

wire_struct!(WireQueueEntry from QueueEntrySnapshot {
    id: QueueItemId,
    message_id: Option<MessageId>,
    lane: WireQueueLane,
    controller: Option<WireController>,
    summary: String,
    editing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<WireQueuedMode>,
    #[serde(default, skip_serializing_if = "WireQueueAttachments::is_empty")]
    attachments: WireQueueAttachments,
});

wire_struct!(
    /// What waits in the queue at `revision`.
    WireQueueListing from QueueListing {
        revision: u64,
        delivery: WireQueueDelivery,
        entries: Vec<WireQueueEntry>,
    }
);

wire_unit_enum!(WireGuidanceAdmission from PromptAdmission {
    Queue,
    Steer,
    Interrupt,
});

wire_struct!(WireGuidanceEntry from SteeringQueueEntry {
    id: QueueItemId,
    text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    paste_ranges: Vec<Range<usize>>,
    editing: bool,
    admission: WireGuidanceAdmission,
    from_agent: bool,
});

wire_struct!(
    /// What waits for one task at `revision`.
    WireTaskGuidanceListing from TaskGuidanceListing {
        revision: u64,
        items: Vec<WireGuidanceEntry>,
        delivery: WireQueueDelivery,
    }
);

/// What waits for one of the session's running tasks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireTaskQueue {
    pub task_id: String,
    #[serde(flatten)]
    pub listing: WireTaskGuidanceListing,
}

/// What a `Queue` frame carries: the session's queue, and what waits for each running task
/// once the host mirrors task guidance. `None` from a host that mirrors none.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireQueueFrame {
    #[serde(flatten)]
    pub listing: WireQueueListing,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tasks: Option<Vec<WireTaskQueue>>,
}

impl WireQueueFrame {
    pub fn of(listing: &QueueListing, guidance: Option<&TaskGuidance>) -> Self {
        Self {
            listing: listing.project(),
            tasks: guidance.map(|guidance| {
                guidance
                    .listings()
                    .into_iter()
                    .map(|(task_id, listing)| WireTaskQueue {
                        task_id,
                        listing: listing.project(),
                    })
                    .collect()
            }),
        }
    }
}

wire_struct!(WireOpenAside from OpenAside {
    aside_id: u64,
    thread_id: u64,
    task_id: Option<String>,
    clarifying: bool,
    controller: Option<WireController>,
    question: String,
});

wire_struct!(WireSessionState from SessionState {
    title: Option<String>,
    selection: WireSessionSelection,
    permission_mode: Option<PermissionMode>,
    goal: Option<WireSessionGoal>,
    autopilot: Option<u32>,
    plan: Option<PlanWriteResult>,
    pending_asks: Vec<WirePendingAsk>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    running_buffers: Vec<WireEnvelope>,
    asides: Vec<WireOpenAside>,
    #[serde(default, skip_serializing_if = "WireWakeSuppression::is_free")]
    wakes: WireWakeSuppression,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    commission: Option<CommissionSpan>,
});

wire_struct!(
    /// The session as its event hub held it once the event at `sequence` was published.
    WireSessionSnapshot from SessionSnapshot {
        session_id: Option<SessionId>,
        sequence: u64,
        run_id: u64,
        first_run_id: u64,
        epoch: u64,
        history_revision: u64,
        queue_revision: Option<u64>,
        cwd: Option<PathBuf>,
        queue: Option<Box<WireQueueListing>>,
        state: Box<WireSessionState>,
        run_boundary: Option<Box<WireRunBoundary>>,
    }
);

impl WireSessionSnapshot {
    /// Folds in the event the session published at `sequence`, the next after this snapshot's.
    pub fn observe(&mut self, sequence: u64, envelope: &WireEnvelope) {
        let main = envelope.run_id >= self.first_run_id
            && envelope.run_id < LEARNING_EVENT_RUN_ID
            && envelope.subagent.is_none()
            && envelope.task.is_none()
            && envelope.workflow.is_none();
        self.sequence = sequence;
        if main {
            self.run_id = self.run_id.max(envelope.run_id);
            if let WireEvent::CompactionDone { rewrite_generation } = envelope.event {
                self.epoch = rewrite_generation;
                self.history_revision = rewrite_generation;
            }
            if marks_run_boundary(&envelope.event) {
                self.run_boundary = Some(Box::new(WireRunBoundary {
                    sequence,
                    envelope: envelope.clone(),
                }));
            }
        }
        self.state.observe(envelope);
    }
}

/// Everything a front end installs to show the session: what the event hub held at
/// `session.sequence`, what the host read beside it, and what the tab reports left at
/// `tab.reports`. The two sequences are independent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireSnapshot {
    pub session: WireSessionSnapshot,
    pub host: WireHostSections,
    pub tab: WireTabSections,
}

impl WireSnapshot {
    pub fn new(session: &SessionSnapshot, host: WireHostSections, tab: WireTabSections) -> Self {
        Self {
            session: session.project(),
            host,
            tab,
        }
    }

    /// Takes the boundary's snapshot in place of this one: the session changed what it shows
    /// in a way no event folds in.
    pub fn install(&mut self, boundary: WireBoundaryFrame) {
        *self = boundary.snapshot;
    }
}

/// A boundary the session opened: another conversation, a rewrite or a move. It carries the
/// whole snapshot as of the boundary, read once the session's new resources were installed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireBoundaryFrame {
    pub snapshot: WireSnapshot,
}

/// The live buffer `envelope` carries with the call that writes it, `None` for any other event.
pub(super) fn carried_buffer(envelope: &WireEnvelope) -> Option<(&str, &WireBuffer)> {
    match &envelope.event {
        WireEvent::LiveToolBuf { id, buffer } => Some((id, buffer)),
        _ => None,
    }
}

fn marks_run_boundary(event: &WireEvent) -> bool {
    matches!(
        event,
        WireEvent::Done { .. }
            | WireEvent::Error { .. }
            | WireEvent::QueueItemConsumed { .. }
            | WireEvent::QueueBatchConsumed { .. }
    )
}

impl WireSessionState {
    fn observe(&mut self, envelope: &WireEnvelope) {
        let main = envelope.subagent.is_none() && envelope.task.is_none();
        self.follow_buffer(envelope);
        match &envelope.event {
            WireEvent::SessionState(change) => self.apply(change),
            WireEvent::SessionTitle {
                title: Some(title), ..
            } => self.title = Some(title.clone()),
            WireEvent::SettingsChanged { model, thinking } if main => {
                self.selection.model.clone_from(model);
                self.selection.thinking.clone_from(thinking);
            }
            WireEvent::GoalFinished { .. } | WireEvent::GoalClearedAfterError { .. } if main => {
                self.goal = None;
            }
            WireEvent::Autopilot(event) => match event.as_ref() {
                WireAutopilotEvent::Engaged { engagement, .. } => {
                    self.autopilot = Some(*engagement);
                }
                WireAutopilotEvent::Ended { .. } => self.autopilot = None,
                _ => {}
            },
            WireEvent::Question(question) => self.ask(&question.request_id, envelope),
            WireEvent::PermissionRequest(request)
            | WireEvent::PermissionRequestUpdated(request) => {
                self.ask(&request.id, envelope);
            }
            WireEvent::QuestionClosed { request_id }
            | WireEvent::QuestionResolved { request_id, .. }
            | WireEvent::PermissionRequestResolved { request_id, .. } => {
                self.pending_asks
                    .retain(|ask| ask.request_id != *request_id);
            }
            WireEvent::Aside(aside) => self.follow_aside(aside),
            WireEvent::CommissionSpan(span) => {
                self.commission = span.kind.opens().then_some(**span);
            }
            _ => {}
        }
    }

    fn apply(&mut self, change: &WireSessionStateChange) {
        match change {
            WireSessionStateChange::Selection(selection) => self.selection.clone_from(selection),
            WireSessionStateChange::PermissionMode { mode } => {
                self.permission_mode = Some(mode.clone());
            }
            WireSessionStateChange::Goal { goal } => self.goal.clone_from(goal),
            WireSessionStateChange::Title { title } => self.title = Some(title.clone()),
            WireSessionStateChange::Plan { plan } => self.plan = Some(plan.clone()),
            WireSessionStateChange::Wakes(wakes) => self.wakes.clone_from(wakes),
        }
    }

    fn ask(&mut self, request_id: &str, envelope: &WireEnvelope) {
        let ask = WirePendingAsk {
            request_id: request_id.to_owned(),
            envelope: envelope.clone(),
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

    fn follow_buffer(&mut self, envelope: &WireEnvelope) {
        let settled = match &envelope.event {
            WireEvent::LiveToolBuf { buffer, .. } => {
                self.running_buffers.retain(|running| {
                    carried_buffer(running).map(|(_, carried)| carried.buffer_id)
                        != Some(buffer.buffer_id)
                });
                self.running_buffers.push(envelope.clone());
                return;
            }
            WireEvent::ToolDone(done) => &done.id,
            WireEvent::ToolAbandoned { id, .. } => id,
            _ => return,
        };
        self.running_buffers.retain(|running| {
            carried_buffer(running).map(|(call_id, _)| call_id) != Some(settled.as_str())
        });
    }

    fn follow_aside(&mut self, aside: &WireAsideEvent) {
        let WireAsideEvent {
            aside_id,
            thread_id,
            task_id,
            controller,
            clarifying,
            change,
        } = aside;
        match change {
            WireAsideChange::Started { question } => {
                self.asides.retain(|open| open.aside_id != *aside_id);
                self.asides.push(WireOpenAside {
                    aside_id: *aside_id,
                    thread_id: *thread_id,
                    task_id: task_id.clone(),
                    clarifying: *clarifying,
                    controller: controller.clone(),
                    question: question.clone(),
                });
            }
            WireAsideChange::Update { .. } => {}
            WireAsideChange::Ended { .. } => {
                self.asides.retain(|open| open.aside_id != *aside_id);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::iter;

    use caudra_storage::commission_spans::SpanKind;
    use caudra_storage::id::{CommissionId, ControllerId, ItemId};
    use caudra_storage::tool_calls::AbandonReason;
    use serde_json::Value;
    use test_case::test_case;

    use super::*;
    use crate::agent::aside::{AsideChange, AsideEnd, AsideEvent};
    use crate::native::{
        WireGoalState, WireModelRoute, WireRestored, WireResumeOffer, WireSelectedMode,
        WireStopLatch, WireTranscriptRef,
    };
    use crate::session::control::Controller;
    use crate::session::scheduler::{WAKES_SUPPRESSED_RUN_ERROR, WakeSuppression};
    use crate::session::{
        SessionEvent, SessionEvents, SessionGoal, SessionSelection, SessionStateChange,
    };
    use crate::tools::native::plan::PlanTarget;
    use crate::types::{AgentEvent, AutopilotEvent, DoneReason, QuestionEvent, SharedBuf};

    const FIRST_RUN: u64 = 3;
    const NEXT_RUN: u64 = 4;
    const LATER_RUN: u64 = 5;
    const REWRITE_GENERATION: u64 = 9;
    const ENGAGEMENT: u32 = 2;
    const TITLE: &str = "a later title";
    const MODEL: &str = "claude-opus";
    const LATER_MODEL: &str = "claude-sonnet";
    const CONDITION: &str = "the tests pass";
    const PLAN_PATH: &str = "/plans/next.md";
    const PLAN: &str = "1. write the fold";
    const FIRST_ASK: &str = "first";
    const SECOND_ASK: &str = "second";
    const LATER_ASK: &str = "later";
    const QUESTION: &str = "why?";
    const ASKER: &str = "phone";
    const FIRST_ASIDE: u64 = 1;
    const SECOND_ASIDE: u64 = 2;
    const LATER_ASIDE: u64 = 3;
    const THREAD: u64 = 7;
    const FOLD_DIVERGED: &str =
        "a snapshot folded with the events after it must match the snapshot taken after them";
    const SECTION_UNCHANGED: &str = "the events after the snapshot must change every section";
    const BOUNDARY_LOST: &str = "a front end must hold what the boundary it installed carried";
    const BOUNDARY_RUN: u64 = 20;
    const FIRST_CWD: &str = "/projects/main";
    const MOVED_TO: &str = "/projects/moved";
    const FIRST_CALL: &str = "toolu_first";
    const SECOND_CALL: &str = "toolu_second";
    const LATER_CALL: &str = "toolu_later";
    const RUNNING_SECTION: &str = "/state/running_buffers";

    fn published(run_id: u64, event: AgentEvent) -> Envelope {
        Envelope {
            event,
            subagent: None,
            run_id,
            workflow: None,
            task: None,
        }
    }

    fn question(request_id: &str) -> AgentEvent {
        AgentEvent::Question(Box::new(QuestionEvent {
            request_id: request_id.into(),
            ..QuestionEvent::default()
        }))
    }

    fn aside(aside_id: u64, change: AsideChange) -> AgentEvent {
        AgentEvent::Aside(Box::new(AsideEvent {
            aside_id,
            thread_id: THREAD,
            task_id: None,
            controller: Some(Controller {
                id: ControllerId::generate(),
                label: ASKER.to_owned(),
            }),
            clarifying: false,
            change,
        }))
    }

    fn started(aside_id: u64) -> AgentEvent {
        aside(
            aside_id,
            AsideChange::Started {
                question: QUESTION.to_owned(),
            },
        )
    }

    fn selection(model: &str) -> AgentEvent {
        SessionStateChange::Selection(SessionSelection {
            model: model.to_owned(),
            ..SessionSelection::default()
        })
        .into()
    }

    /// What the session publishes before a front end attaches, so the events after it have
    /// something to replace and to take away.
    fn before_attach() -> Vec<Envelope> {
        vec![
            published(FIRST_RUN, selection(MODEL)),
            published(
                FIRST_RUN,
                SessionStateChange::Goal {
                    goal: Some(SessionGoal {
                        number: 1,
                        condition: CONDITION.to_owned(),
                    }),
                }
                .into(),
            ),
            published(FIRST_RUN, question(FIRST_ASK)),
            published(FIRST_RUN, question(SECOND_ASK)),
            published(FIRST_RUN, started(FIRST_ASIDE)),
            published(FIRST_RUN, started(SECOND_ASIDE)),
            published(
                FIRST_RUN,
                AgentEvent::Done {
                    usage: Default::default(),
                    num_turns: 1,
                    reason: DoneReason::EndTurn,
                },
            ),
        ]
    }

    /// What the session publishes after a front end attached: every section changes.
    fn after_attach() -> Vec<Envelope> {
        vec![
            published(
                NEXT_RUN,
                SessionStateChange::Title {
                    title: TITLE.to_owned(),
                }
                .into(),
            ),
            published(
                NEXT_RUN,
                AgentEvent::SettingsChanged {
                    model: LATER_MODEL.to_owned(),
                    thinking: None,
                },
            ),
            published(
                NEXT_RUN,
                SessionStateChange::PermissionMode {
                    mode: PermissionMode::Auto,
                }
                .into(),
            ),
            published(
                NEXT_RUN,
                AgentEvent::GoalClearedAfterError {
                    condition: CONDITION.to_owned(),
                    message: CONDITION.to_owned(),
                    autopilot_owned: false,
                },
            ),
            published(
                NEXT_RUN,
                AgentEvent::Autopilot(AutopilotEvent::Engaged {
                    engagement: ENGAGEMENT,
                    goal: None,
                }),
            ),
            published(
                NEXT_RUN,
                SessionStateChange::Plan {
                    plan: PlanWriteResult::new(
                        PlanTarget::Local(PathBuf::from(PLAN_PATH)),
                        PLAN.to_owned(),
                    ),
                }
                .into(),
            ),
            published(
                NEXT_RUN,
                SessionStateChange::Wakes(WakeSuppression {
                    suppressed: true,
                    reason: Some(WAKES_SUPPRESSED_RUN_ERROR.to_owned()),
                })
                .into(),
            ),
            published(
                NEXT_RUN,
                AgentEvent::QuestionResolved {
                    request_id: FIRST_ASK.to_owned(),
                    by: Default::default(),
                },
            ),
            published(NEXT_RUN, question(LATER_ASK)),
            published(
                NEXT_RUN,
                aside(
                    FIRST_ASIDE,
                    AsideChange::Ended {
                        end: AsideEnd::cancelled(),
                    },
                ),
            ),
            published(NEXT_RUN, started(LATER_ASIDE)),
            published(
                NEXT_RUN,
                AgentEvent::CommissionSpan(Box::new(CommissionSpan {
                    anchor: ItemId::generate(),
                    commission: CommissionId::generate(),
                    attempt: 1,
                    kind: SpanKind::Claim,
                    at_ms: 0,
                })),
            ),
            published(
                LATER_RUN,
                AgentEvent::CompactionDone {
                    rewrite_generation: REWRITE_GENERATION,
                },
            ),
            published(
                LATER_RUN,
                AgentEvent::Error {
                    message: CONDITION.to_owned(),
                },
            ),
        ]
    }

    fn json(snapshot: &WireSessionSnapshot) -> Value {
        serde_json::to_value(snapshot).expect("a wire snapshot serializes")
    }

    /// The snapshot a front end attaching after [`before_attach`] takes, that snapshot folded
    /// with the events after it, and the hub's own snapshot once they are all published.
    fn folded_and_taken() -> (Value, Value, Value) {
        let hub = SessionEvents::new(SessionSnapshot {
            first_run_id: FIRST_RUN,
            run_id: FIRST_RUN,
            ..SessionSnapshot::default()
        });
        for envelope in before_attach() {
            hub.publish(envelope).expect("the hub is open");
        }
        let attached = hub.subscribe();
        for envelope in after_attach() {
            hub.publish(envelope).expect("the hub is open");
        }
        let at_attach = attached.snapshot.project();
        let mut mirror = at_attach.clone();
        while let Ok(event) = attached.try_recv_sequenced() {
            mirror.observe(event.sequence, &event.envelope.project());
        }
        (
            json(&at_attach),
            json(&mirror),
            json(&hub.snapshot().project()),
        )
    }

    #[test_case("/sequence" ; "sequence")]
    #[test_case("/run_id" ; "run_id")]
    #[test_case("/epoch" ; "epoch")]
    #[test_case("/history_revision" ; "history_revision")]
    #[test_case("/run_boundary" ; "run_boundary")]
    #[test_case("/state/title" ; "title")]
    #[test_case("/state/selection" ; "selection")]
    #[test_case("/state/permission_mode" ; "permission_mode")]
    #[test_case("/state/goal" ; "goal")]
    #[test_case("/state/autopilot" ; "autopilot")]
    #[test_case("/state/plan" ; "plan")]
    #[test_case("/state/pending_asks" ; "pending_asks")]
    #[test_case("/state/asides" ; "asides")]
    #[test_case("/state/wakes" ; "wakes")]
    #[test_case("/state/commission" ; "commission")]
    fn a_snapshot_folded_with_the_events_after_it_matches_the_later_snapshot(section: &str) {
        let (at_attach, folded, taken) = folded_and_taken();
        assert_ne!(
            at_attach.pointer(section),
            taken.pointer(section),
            "{SECTION_UNCHANGED}"
        );
        assert_eq!(
            folded.pointer(section),
            taken.pointer(section),
            "{FOLD_DIVERGED}"
        );
    }

    pub(crate) fn host_sections() -> WireHostSections {
        WireHostSections {
            effective_model: WireModelRoute {
                model: MODEL.to_owned(),
                home: None,
            },
            execution_mode: WireSelectedMode::Build,
            restored: WireRestored { reopened: None },
            tasks: None,
            workflows: None,
            automations: None,
            transcript: WireTranscriptRef {
                epoch: 0,
                rewrite_generation: 0,
                length: 0,
            },
            goal: WireGoalState {
                phase: Default::default(),
                active: None,
                result: None,
                continuation_limit: 0,
            },
            autopilot: None,
        }
    }

    pub(crate) fn tab_sections() -> WireTabSections {
        WireTabSections {
            reports: 0,
            stop_latch: WireStopLatch { failed: false },
            reconcile: None,
            run_started: None,
            resume_offer: WireResumeOffer::Open,
            revert_pending: false,
        }
    }

    fn boundary_frame(snapshot: &SessionSnapshot) -> WireBoundaryFrame {
        let sent = serde_json::to_value(WireBoundaryFrame {
            snapshot: WireSnapshot::new(snapshot, host_sections(), tab_sections()),
        })
        .expect("a boundary frame serializes");
        serde_json::from_value(sent).expect("a boundary frame decodes")
    }

    #[test_case("/session_id" ; "session_id")]
    #[test_case("/first_run_id" ; "first_run_id")]
    #[test_case("/history_revision" ; "history_revision")]
    #[test_case("/cwd" ; "cwd")]
    #[test_case("/sequence" ; "sequence")]
    #[test_case("/run_boundary" ; "run_boundary")]
    fn a_boundary_frame_carries_the_snapshot_a_front_end_installs(section: &str) {
        let hub = SessionEvents::new(SessionSnapshot {
            session_id: Some(SessionId::generate()),
            first_run_id: FIRST_RUN,
            run_id: FIRST_RUN,
            cwd: Some(PathBuf::from(FIRST_CWD)),
            ..SessionSnapshot::default()
        });
        for envelope in before_attach() {
            hub.publish(envelope).expect("the hub is open");
        }
        let tab = hub.subscribe();
        let mut mirror = WireSnapshot::new(&tab.snapshot, host_sections(), tab_sections());
        let at_attach = json(&mirror.session);
        hub.reset_with(
            Some(SessionId::generate()),
            BOUNDARY_RUN,
            REWRITE_GENERATION,
            Some(PathBuf::from(MOVED_TO)),
            || {},
        );
        hub.publish(published(
            BOUNDARY_RUN,
            AgentEvent::Error {
                message: CONDITION.to_owned(),
            },
        ))
        .expect("the hub is open");

        while let Ok(event) = tab.try_recv_event() {
            match event {
                SessionEvent::Envelope(event) => {
                    mirror
                        .session
                        .observe(event.sequence, &event.envelope.project());
                }
                SessionEvent::Boundary(snapshot) => mirror.install(boundary_frame(&snapshot)),
            }
        }

        let taken = json(&hub.snapshot().project());
        assert_ne!(
            at_attach.pointer(section),
            taken.pointer(section),
            "{SECTION_UNCHANGED}"
        );
        assert_eq!(
            json(&mirror.session).pointer(section),
            taken.pointer(section),
            "{BOUNDARY_LOST}"
        );
    }

    /// A front end that missed every event before a boundary holds what the boundary carried
    /// once it installs it, with no event after it to fold the sequence or run boundary in.
    #[test_case("/sequence" ; "sequence")]
    #[test_case("/run_boundary" ; "run_boundary")]
    fn installing_a_boundary_alone_takes_its_place_in_the_session(section: &str) {
        let hub = SessionEvents::new(SessionSnapshot {
            first_run_id: FIRST_RUN,
            run_id: FIRST_RUN,
            ..SessionSnapshot::default()
        });
        let tab = hub.subscribe();
        let mut mirror = WireSnapshot::new(&tab.snapshot, host_sections(), tab_sections());
        let at_attach = json(&mirror.session);
        for envelope in before_attach() {
            hub.publish(envelope).expect("the hub is open");
        }
        hub.reset_with(None, BOUNDARY_RUN, REWRITE_GENERATION, None, || {});

        let boundary = iter::from_fn(|| tab.try_recv_event().ok())
            .find_map(|event| match event {
                SessionEvent::Boundary(snapshot) => Some(snapshot),
                SessionEvent::Envelope(_) => None,
            })
            .expect("the tab hears the boundary");
        mirror.install(boundary_frame(&boundary));

        let taken = json(&hub.snapshot().project());
        assert_ne!(
            at_attach.pointer(section),
            taken.pointer(section),
            "{SECTION_UNCHANGED}"
        );
        assert_eq!(
            json(&mirror.session).pointer(section),
            taken.pointer(section),
            "{BOUNDARY_LOST}"
        );
    }

    fn live(call_id: &str, buffer: &Arc<SharedBuf>) -> Envelope {
        published(
            FIRST_RUN,
            AgentEvent::LiveToolBuf {
                id: call_id.to_owned(),
                body: Arc::clone(buffer),
            },
        )
    }

    /// FU-ATTACHBUFFERS: a front end folds the buffers calls start and settle after its
    /// snapshot as the hub folds them into its own.
    #[test]
    fn a_snapshot_folds_running_buffers_as_the_hub_does() {
        let buffers = [(); 3].map(|()| Arc::new(SharedBuf::new()));
        let hub = SessionEvents::new(SessionSnapshot {
            first_run_id: FIRST_RUN,
            run_id: FIRST_RUN,
            ..SessionSnapshot::default()
        });
        hub.publish(live(FIRST_CALL, &buffers[0])).unwrap();
        hub.publish(live(SECOND_CALL, &buffers[1])).unwrap();
        let attached = hub.subscribe();
        hub.publish(published(
            FIRST_RUN,
            AgentEvent::ToolAbandoned {
                id: FIRST_CALL.to_owned(),
                reason: AbandonReason::TurnEnded,
                finished: false,
            },
        ))
        .unwrap();
        hub.publish(live(LATER_CALL, &buffers[2])).unwrap();
        let mut folded = attached.snapshot.project();
        let at_attach = json(&folded);
        while let Ok(event) = attached.try_recv_sequenced() {
            folded.observe(event.sequence, &event.envelope.project());
        }
        let taken = json(&hub.snapshot().project());

        assert_ne!(
            at_attach.pointer(RUNNING_SECTION),
            taken.pointer(RUNNING_SECTION),
            "{SECTION_UNCHANGED}"
        );
        assert_eq!(
            json(&folded).pointer(RUNNING_SECTION),
            taken.pointer(RUNNING_SECTION),
            "{FOLD_DIVERGED}"
        );
    }

    #[test]
    fn a_pending_ask_carries_the_event_that_opened_it() {
        let (_, _, taken) = folded_and_taken();
        let asks = taken["state"]["pending_asks"]
            .as_array()
            .expect("pending asks are a list");
        let opened: Vec<_> = asks
            .iter()
            .map(|ask| {
                (
                    ask["request_id"].as_str(),
                    ask["envelope"]["event"]["body"]["request_id"].as_str(),
                )
            })
            .collect();
        assert_eq!(
            opened,
            [
                (Some(SECOND_ASK), Some(SECOND_ASK)),
                (Some(LATER_ASK), Some(LATER_ASK))
            ]
        );
    }
}
