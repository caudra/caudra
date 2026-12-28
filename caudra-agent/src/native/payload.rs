//! Mirrors of the event payloads that serialize only one way.

use std::path::PathBuf;
use std::time::Duration;

use caudra_config::decisions::FeatureMode;
use caudra_providers::{Billing, TokenUsage};
use caudra_storage::autopilot::{AutopilotEnd, DecisionOutcome, DecisionPayload};
use caudra_storage::cache_warming::{
    Boundary, CacheWarmEpisode, EpisodeKind, EpisodeOutcome, HitSamples,
};
use caudra_storage::id::ControllerId;
use caudra_storage::sessions::{PermissionMode, StoredTokenUsage};
use caudra_storage::token_calibration::StoredCalibration;
use caudra_storage::usage_ledger::LedgerPurpose;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use strum::VariantNames;

use super::event::WireEvent;
use super::frame::NativeError;
use super::project::Project;
use super::unproject::FromWire;
use crate::agent::aside::{
    AsideChange, AsideDelta, AsideEnd, AsideEvent, AsideOutcome, AsideStep, AsideStepKind,
    AsideToolStatus, ConversationMark, Suggestion,
};
use crate::agent::{GoalResult, GoalVerdict};
use crate::autopilot::{
    ActionName, AutopilotCaveat, AutopilotDecision, DecisionKind, EngagementSpend, StoodDown,
};
use crate::decisions::{
    DecisionFeature, DecisionNote, NoteAnchor, NoteOutcome, PendingDecision, PendingPhase,
    ScreeningVerdict,
};
use crate::learning::{LearnerActivity, LearnerStep};
use crate::session::control::Controller;
use crate::session::scheduler::WakeSuppression;
use crate::session::{SelectedMode, SessionGoal, SessionSelection, SessionStateChange};
use crate::tools::native::plan::PlanWriteResult;
use crate::types::{
    ActivityChild, AutopilotEvent, BatchToolStatus, BufferSnapshot, CallStage, CompactOutcome,
    Delegation, DoneReason, GuidanceOrigin, SnapshotLine, SnapshotSpan, SubagentActivity,
    SubagentEnd, SubagentProgress,
};

/// The most of an answer's frame one value takes inline.
pub const INLINE_VALUE_BYTES: usize = super::stream::NATIVE_FRAME_BYTES / 2;

wire_unit_enum!(WireDoneReason from DoneReason {
    EndTurn,
    MaxTokens,
    MaxTurns,
    Cancelled,
    Refusal,
});

wire_unit_enum!(
    #[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
    WireLedgerPurpose from LedgerPurpose {
        Chat,
        Goal,
        Compaction,
        Title,
        Btw,
        Extract | Structured,
        ChangeRequest,
        ToolJsonRepair,
        Decision | Embedding,
        Image,
        Memory,
        Autopilot,
        CacheWarm,
        Learning,
        Browser,
        Computer,
        App,
        Incognito,
    }
);

wire_unit_enum!(WireGuidanceOrigin from GuidanceOrigin { User, Agent });

wire_unit_enum!(WireCallStage from CallStage { Drafting, AwaitingApproval });

wire_unit_enum!(WireAsideToolStatus from AsideToolStatus { Running, Completed, Failed });

wire_unit_enum!(WireAsideOutcome from AsideOutcome { Answered, Cancelled, Failed });

wire_unit_enum!(WireScreeningVerdict from ScreeningVerdict {
    Flagged,
    TimedOut,
    Unreachable,
    Busy,
    OutOfTime,
    Failed,
    Partial,
    TooLarge,
    Interrupted,
    Unreadable,
});

wire_unit_enum!(WireNoteOutcome from NoteOutcome { Acted, Shadow, FellBack });

wire_unit_enum!(WirePendingPhase from PendingPhase { Queued, Retrying });

wire_unit_enum!(WireDecisionKind from DecisionKind {
    Permission,
    Question,
    Reply,
    Plan,
    Review,
    SecondOpinion,
});

wire_unit_enum!(WireActionName from ActionName {
    Allow,
    Deny,
    Escalate,
    Answer,
    Reply,
    Done,
    Implement,
    Revise,
    Continue,
    Agree,
});

wire_unit_enum!(WireEpisodeKind from EpisodeKind { Real, Shadow });

wire_unit_enum!(WireBoundary from Boundary { WithinRun, NewRun });

wire_unit_enum!(WireEpisodeOutcome from EpisodeOutcome {
    Saved,
    Marginal,
    Unneeded,
    Missed,
    Lapsed,
    Unused,
    Wrote,
});

wire_unit_enum!(WireDecisionFeature from DecisionFeature {
    Code,
    PermissionAdvice,
    AutoScreening,
    ShellEffect,
    ContentScreening,
    SkillSuggestions,
    GoalPrescreen,
    SubagentRouting,
    QuestionToolNudge,
    MemorySearch,
    HistorySearch,
    MemoryRecall,
    MemoryDuplicates,
    MemoryNudge,
    MemoryPlacement,
    CompactionRetention,
    OutputPointers,
    SourceCodeContext,
    CodeSuggestions,
    LearningSalience,
    MemoryVolatility,
    MemoryStillTrue,
    MemoryIndex,
    SkillCandidate,
    TodoNudge,
    Browser,
    Computer,
    TaskOutcome,
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireCompactOutcome {
    Done,
    Failed { reason: String },
    Cancelled,
}

impl Project for CompactOutcome {
    type Wire = WireCompactOutcome;

    fn project(&self) -> WireCompactOutcome {
        match self {
            Self::Done => WireCompactOutcome::Done,
            Self::Failed { reason } => WireCompactOutcome::Failed {
                reason: reason.clone(),
            },
            Self::Cancelled => WireCompactOutcome::Cancelled,
        }
    }
}

impl FromWire for CompactOutcome {
    fn from_wire(wire: WireCompactOutcome) -> Result<Self, NativeError> {
        Ok(match wire {
            WireCompactOutcome::Done => Self::Done,
            WireCompactOutcome::Failed { reason } => Self::Failed { reason },
            WireCompactOutcome::Cancelled => Self::Cancelled,
        })
    }
}

wire_struct!(WireGoalResult from GoalResult {
    goal: u32,
    set_at_ms: u64,
    condition: String,
    verdict: GoalVerdict,
    reason: String,
    evaluations: u32,
    duration: Duration,
    usage: TokenUsage,
    cost: Option<f64>,
    subscription_cost: Option<f64>,
});

wire_struct!(WireEngagementSpend from EngagementSpend {
    continuations: u32,
    cost_usd: f64,
    subscription_cost_usd: f64,
    elapsed_ms: u64,
    retries: u32,
});

wire_struct!(WireAutopilotDecision from AutopilotDecision {
    seq: u32,
    at_ms: u64,
    kind: WireDecisionKind,
    action: WireActionName,
    subject: String,
    reason: String,
    agent: Option<String>,
    tool_use_id: Option<String>,
    history_len: usize,
    model: Option<String>,
    usage: Option<StoredTokenUsage>,
    cost: Option<f64>,
    engagement: Option<u32>,
    item: Option<String>,
    payload: Option<DecisionPayload>,
    outcome: Option<DecisionOutcome>,
});

wire_struct!(WireStoodDown from StoodDown {
    seq: u32,
    at_ms: u64,
    kind: WireDecisionKind,
    subject: String,
    item: Option<String>,
    agent: Option<String>,
    tool_use_id: Option<String>,
    history_len: usize,
    engagement: Option<u32>,
    outcome: DecisionOutcome,
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireAutopilotCaveat {
    NoDecisionEndpoint,
    ContentScreeningOff,
    DelegateUnavailable { model: String, reason: String },
}

impl Project for AutopilotCaveat {
    type Wire = WireAutopilotCaveat;

    fn project(&self) -> WireAutopilotCaveat {
        match self {
            Self::NoDecisionEndpoint => WireAutopilotCaveat::NoDecisionEndpoint,
            Self::ContentScreeningOff => WireAutopilotCaveat::ContentScreeningOff,
            Self::DelegateUnavailable { model, reason } => {
                WireAutopilotCaveat::DelegateUnavailable {
                    model: model.clone(),
                    reason: reason.clone(),
                }
            }
        }
    }
}

impl FromWire for AutopilotCaveat {
    fn from_wire(wire: WireAutopilotCaveat) -> Result<Self, NativeError> {
        Ok(match wire {
            WireAutopilotCaveat::NoDecisionEndpoint => Self::NoDecisionEndpoint,
            WireAutopilotCaveat::ContentScreeningOff => Self::ContentScreeningOff,
            WireAutopilotCaveat::DelegateUnavailable { model, reason } => {
                Self::DelegateUnavailable { model, reason }
            }
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WireAutopilotEvent {
    Engaged {
        engagement: u32,
        goal: Option<String>,
    },
    Deciding {
        seq: u32,
        kind: WireDecisionKind,
        subject: String,
    },
    Decided(Box<WireAutopilotDecision>),
    StoodDown(Box<WireStoodDown>),
    Settled {
        seq: u32,
        outcome: DecisionOutcome,
    },
    Retrying {
        attempt: u32,
        limit: u32,
        delay_ms: u64,
        error: String,
    },
    ImplementPlan {
        seq: u32,
    },
    Caveat {
        engagement: u32,
        caveat: WireAutopilotCaveat,
    },
    Ended {
        reason: AutopilotEnd,
        engagement: u32,
        spend: WireEngagementSpend,
    },
}

impl Project for AutopilotEvent {
    type Wire = WireAutopilotEvent;

    fn project(&self) -> WireAutopilotEvent {
        match self {
            Self::Engaged { engagement, goal } => WireAutopilotEvent::Engaged {
                engagement: *engagement,
                goal: goal.clone(),
            },
            Self::Deciding { seq, kind, subject } => WireAutopilotEvent::Deciding {
                seq: *seq,
                kind: kind.project(),
                subject: subject.clone(),
            },
            Self::Decided(decision) => WireAutopilotEvent::Decided(decision.project()),
            Self::StoodDown(stood_down) => WireAutopilotEvent::StoodDown(stood_down.project()),
            Self::Settled { seq, outcome } => WireAutopilotEvent::Settled {
                seq: *seq,
                outcome: outcome.clone(),
            },
            Self::Retrying {
                attempt,
                limit,
                delay_ms,
                error,
            } => WireAutopilotEvent::Retrying {
                attempt: *attempt,
                limit: *limit,
                delay_ms: *delay_ms,
                error: error.clone(),
            },
            Self::ImplementPlan { seq } => WireAutopilotEvent::ImplementPlan { seq: *seq },
            Self::Caveat { engagement, caveat } => WireAutopilotEvent::Caveat {
                engagement: *engagement,
                caveat: caveat.project(),
            },
            Self::Ended {
                reason,
                engagement,
                spend,
            } => WireAutopilotEvent::Ended {
                reason: reason.clone(),
                engagement: *engagement,
                spend: spend.project(),
            },
        }
    }
}

impl FromWire for AutopilotEvent {
    fn from_wire(wire: WireAutopilotEvent) -> Result<Self, NativeError> {
        Ok(match wire {
            WireAutopilotEvent::Engaged { engagement, goal } => Self::Engaged { engagement, goal },
            WireAutopilotEvent::Deciding { seq, kind, subject } => Self::Deciding {
                seq,
                kind: FromWire::from_wire(kind)?,
                subject,
            },
            WireAutopilotEvent::Decided(decision) => Self::Decided(FromWire::from_wire(decision)?),
            WireAutopilotEvent::StoodDown(stood_down) => {
                Self::StoodDown(FromWire::from_wire(stood_down)?)
            }
            WireAutopilotEvent::Settled { seq, outcome } => Self::Settled { seq, outcome },
            WireAutopilotEvent::Retrying {
                attempt,
                limit,
                delay_ms,
                error,
            } => Self::Retrying {
                attempt,
                limit,
                delay_ms,
                error,
            },
            WireAutopilotEvent::ImplementPlan { seq } => Self::ImplementPlan { seq },
            WireAutopilotEvent::Caveat { engagement, caveat } => Self::Caveat {
                engagement,
                caveat: FromWire::from_wire(caveat)?,
            },
            WireAutopilotEvent::Ended {
                reason,
                engagement,
                spend,
            } => Self::Ended {
                reason,
                engagement,
                spend: FromWire::from_wire(spend)?,
            },
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireNoteAnchor {
    History(usize),
    Tool(String),
}

impl Project for NoteAnchor {
    type Wire = WireNoteAnchor;

    fn project(&self) -> WireNoteAnchor {
        match self {
            Self::History(index) => WireNoteAnchor::History(*index),
            Self::Tool(id) => WireNoteAnchor::Tool(id.clone()),
        }
    }
}

impl FromWire for NoteAnchor {
    fn from_wire(wire: WireNoteAnchor) -> Result<Self, NativeError> {
        Ok(match wire {
            WireNoteAnchor::History(index) => Self::History(FromWire::from_wire(index)?),
            WireNoteAnchor::Tool(id) => Self::Tool(FromWire::from_wire(id)?),
        })
    }
}

wire_struct!(WireDecisionNote from DecisionNote {
    feature: WireDecisionFeature,
    mode: FeatureMode,
    outcome: WireNoteOutcome,
    summary: String,
    details: Vec<String>,
    anchor: WireNoteAnchor,
    screening: Option<WireScreeningVerdict>,
});

wire_struct!(WirePendingDecision from PendingDecision {
    feature: WireDecisionFeature,
    anchor: WireNoteAnchor,
    cause: Option<String>,
    details: Vec<String>,
    phase: Option<WirePendingPhase>,
});

wire_struct!(WireCacheWarmEpisode from CacheWarmEpisode {
    session_id: String,
    agent: String,
    kind: WireEpisodeKind,
    mode: String,
    provider: String,
    #[serde(rename = "account")]
    provider_account: String,
    model: String,
    cwd: String,
    started_at: u64,
    ended_at: u64,
    gap_ms: Option<u64>,
    boundary: Option<WireBoundary>,
    prompt_tokens: u32,
    warms: u32,
    input_tokens: u32,
    cache_read: u32,
    cache_creation: u32,
    warm_cost: f64,
    subscription: bool,
    outcome: WireEpisodeOutcome,
    next_cache_read: Option<u32>,
    saved_tokens: u32,
    saved_cost: f64,
    stop_reason: String,
});

wire_struct!(WireHitSamples from HitSamples {
    provider: String,
    model: String,
    boundary: WireBoundary,
    pairs: u64,
    hits: u64,
});

wire_struct!(WireCalibration from StoredCalibration {
    provider: String,
    model: String,
    ratio: f64,
    weight: f64,
    samples: u64,
    updated_at: u64,
});

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WireLearnerStep {
    Started { prompt: String },
    Event(Box<WireEvent>),
    Finished { outcome: String },
}

impl Project for LearnerStep {
    type Wire = WireLearnerStep;

    fn project(&self) -> WireLearnerStep {
        match self {
            Self::Started { prompt } => WireLearnerStep::Started {
                prompt: prompt.clone(),
            },
            Self::Event(event) => WireLearnerStep::Event(WireEvent::nested(event)),
            Self::Finished { outcome } => WireLearnerStep::Finished {
                outcome: outcome.clone(),
            },
        }
    }
}

impl FromWire for LearnerStep {
    fn from_wire(wire: WireLearnerStep) -> Result<Self, NativeError> {
        Ok(match wire {
            WireLearnerStep::Started { prompt } => Self::Started { prompt },
            WireLearnerStep::Event(event) => Self::Event(FromWire::from_wire(event)?),
            WireLearnerStep::Finished { outcome } => Self::Finished { outcome },
        })
    }
}

wire_struct!(WireLearnerActivity from LearnerActivity {
    run_id: i64,
    step: WireLearnerStep,
});

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireSelectedMode {
    #[default]
    Build,
    ReadOnly,
    Plan {
        path: PathBuf,
    },
}

impl Project for SelectedMode {
    type Wire = WireSelectedMode;

    fn project(&self) -> WireSelectedMode {
        match self {
            Self::Build => WireSelectedMode::Build,
            Self::ReadOnly => WireSelectedMode::ReadOnly,
            Self::Plan { path } => WireSelectedMode::Plan { path: path.clone() },
        }
    }
}

impl FromWire for SelectedMode {
    fn from_wire(wire: WireSelectedMode) -> Result<Self, NativeError> {
        Ok(match wire {
            WireSelectedMode::Build => Self::Build,
            WireSelectedMode::ReadOnly => Self::ReadOnly,
            WireSelectedMode::Plan { path } => Self::Plan { path },
        })
    }
}

wire_struct!(WireSessionSelection from SessionSelection {
    mode: Option<WireSelectedMode>,
    model: String,
    thinking: Option<String>,
    fast: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    in_force: Option<WireSelectedMode>,
});

wire_struct!(WireSessionGoal from SessionGoal {
    number: u32,
    condition: String,
});

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WireWakeSuppression {
    pub suppressed: bool,
    pub reason: Option<String>,
}

impl WireWakeSuppression {
    pub fn is_free(&self) -> bool {
        !self.suppressed
    }
}

impl Project for WakeSuppression {
    type Wire = WireWakeSuppression;

    fn project(&self) -> WireWakeSuppression {
        WireWakeSuppression {
            suppressed: self.suppressed,
            reason: self.reason.clone(),
        }
    }
}

impl FromWire for WakeSuppression {
    fn from_wire(wire: WireWakeSuppression) -> Result<Self, NativeError> {
        let WireWakeSuppression { suppressed, reason } = wire;
        Ok(Self { suppressed, reason })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WireSessionStateChange {
    Selection(WireSessionSelection),
    PermissionMode { mode: PermissionMode },
    Goal { goal: Option<WireSessionGoal> },
    Title { title: String },
    Plan { plan: PlanWriteResult },
    Wakes(WireWakeSuppression),
}

impl Project for SessionStateChange {
    type Wire = WireSessionStateChange;

    fn project(&self) -> WireSessionStateChange {
        match self {
            Self::Selection(selection) => WireSessionStateChange::Selection(selection.project()),
            Self::PermissionMode { mode } => {
                WireSessionStateChange::PermissionMode { mode: mode.clone() }
            }
            Self::Goal { goal } => WireSessionStateChange::Goal {
                goal: goal.project(),
            },
            Self::Title { title } => WireSessionStateChange::Title {
                title: title.clone(),
            },
            Self::Plan { plan } => WireSessionStateChange::Plan { plan: plan.clone() },
            Self::Wakes(wakes) => WireSessionStateChange::Wakes(wakes.project()),
        }
    }
}

impl FromWire for SessionStateChange {
    fn from_wire(wire: WireSessionStateChange) -> Result<Self, NativeError> {
        Ok(match wire {
            WireSessionStateChange::Selection(selection) => {
                Self::Selection(FromWire::from_wire(selection)?)
            }
            WireSessionStateChange::PermissionMode { mode } => Self::PermissionMode { mode },
            WireSessionStateChange::Goal { goal } => Self::Goal {
                goal: FromWire::from_wire(goal)?,
            },
            WireSessionStateChange::Title { title } => Self::Title { title },
            WireSessionStateChange::Plan { plan } => Self::Plan { plan },
            WireSessionStateChange::Wakes(wakes) => Self::Wakes(FromWire::from_wire(wakes)?),
        })
    }
}

wire_struct!(WireController from Controller {
    id: ControllerId,
    label: String,
});

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum WireAsideDelta {
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    Tool {
        tool_call_id: String,
        tool: String,
        status: WireAsideToolStatus,
        summary: Option<String>,
    },
}

impl Project for AsideDelta {
    type Wire = WireAsideDelta;

    fn project(&self) -> WireAsideDelta {
        match self {
            Self::Text { text } => WireAsideDelta::Text { text: text.clone() },
            Self::Thinking { text } => WireAsideDelta::Thinking { text: text.clone() },
            Self::Tool {
                tool_call_id,
                tool,
                status,
                summary,
            } => WireAsideDelta::Tool {
                tool_call_id: tool_call_id.clone(),
                tool: tool.clone(),
                status: status.project(),
                summary: summary.clone(),
            },
        }
    }
}

impl FromWire for AsideDelta {
    fn from_wire(wire: WireAsideDelta) -> Result<Self, NativeError> {
        Ok(match wire {
            WireAsideDelta::Text { text } => Self::Text { text },
            WireAsideDelta::Thinking { text } => Self::Thinking { text },
            WireAsideDelta::Tool {
                tool_call_id,
                tool,
                status,
                summary,
            } => Self::Tool {
                tool_call_id,
                tool,
                status: FromWire::from_wire(status)?,
                summary,
            },
        })
    }
}

wire_struct!(WireAsideEnd from AsideEnd {
    outcome: WireAsideOutcome,
    answer: Option<String>,
    error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    suggestion: Option<Suggestion>,
});

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WireAsideChange {
    Started { question: String },
    Update { delta: WireAsideDelta },
    Ended { end: WireAsideEnd },
}

impl Project for AsideChange {
    type Wire = WireAsideChange;

    fn project(&self) -> WireAsideChange {
        match self {
            Self::Started { question } => WireAsideChange::Started {
                question: question.clone(),
            },
            Self::Update { delta } => WireAsideChange::Update {
                delta: delta.project(),
            },
            Self::Ended { end } => WireAsideChange::Ended { end: end.project() },
        }
    }
}

impl FromWire for AsideChange {
    fn from_wire(wire: WireAsideChange) -> Result<Self, NativeError> {
        Ok(match wire {
            WireAsideChange::Started { question } => Self::Started { question },
            WireAsideChange::Update { delta } => Self::Update {
                delta: FromWire::from_wire(delta)?,
            },
            WireAsideChange::Ended { end } => Self::Ended {
                end: FromWire::from_wire(end)?,
            },
        })
    }
}

wire_struct!(WireAsideEvent from AsideEvent {
    aside_id: u64,
    thread_id: u64,
    task_id: Option<String>,
    controller: Option<WireController>,
    clarifying: bool,
    change: WireAsideChange,
});

/// How far the conversation had got when a side question's thread read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireConversationMark {
    pub epoch: Option<u64>,
    pub len: usize,
}

impl Project for ConversationMark {
    type Wire = WireConversationMark;

    fn project(&self) -> WireConversationMark {
        let (epoch, len) = self.parts();
        WireConversationMark { epoch, len }
    }
}

impl FromWire for ConversationMark {
    fn from_wire(wire: WireConversationMark) -> Result<Self, NativeError> {
        Ok(Self::from_parts(wire.epoch, wire.len))
    }
}

/// A side question's run as the session's own front ends draw it. `Event`
/// carries a whole event, projected like any other.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WireAsideStepKind {
    Opened {
        mark: WireConversationMark,
        model: String,
        rebased: bool,
    },
    Event(Box<WireEvent>),
    Spent {
        usage: TokenUsage,
        cost: Option<f64>,
        billing: Billing,
    },
}

impl Project for AsideStepKind {
    type Wire = WireAsideStepKind;

    fn project(&self) -> WireAsideStepKind {
        match self {
            Self::Opened {
                mark,
                model,
                rebased,
            } => WireAsideStepKind::Opened {
                mark: mark.project(),
                model: model.clone(),
                rebased: *rebased,
            },
            Self::Event(event) => WireAsideStepKind::Event(WireEvent::nested(event)),
            Self::Spent {
                usage,
                cost,
                billing,
            } => WireAsideStepKind::Spent {
                usage: *usage,
                cost: *cost,
                billing: *billing,
            },
        }
    }
}

impl FromWire for AsideStepKind {
    fn from_wire(wire: WireAsideStepKind) -> Result<Self, NativeError> {
        Ok(match wire {
            WireAsideStepKind::Opened {
                mark,
                model,
                rebased,
            } => Self::Opened {
                mark: FromWire::from_wire(mark)?,
                model,
                rebased,
            },
            WireAsideStepKind::Event(event) => Self::Event(FromWire::from_wire(event)?),
            WireAsideStepKind::Spent {
                usage,
                cost,
                billing,
            } => Self::Spent {
                usage,
                cost,
                billing,
            },
        })
    }
}

wire_struct!(
    /// The versioned wire form of [`AsideStep`], which never leaves the
    /// process otherwise.
    WireAsideStep from AsideStep {
        aside_id: u64,
        thread_id: u64,
        task_id: Option<String>,
        clarifying: bool,
        step: WireAsideStepKind,
    }
);

wire_struct!(WireActivityChild from ActivityChild {
    tool: String,
    summary: String,
    status: BatchToolStatus,
    host_call: bool,
});

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WireSubagentActivity {
    Thinking {
        title: Option<String>,
    },
    Responding,
    Tool {
        name: String,
        summary: String,
        call_id: Option<String>,
        stage: Option<WireCallStage>,
        children: Vec<WireActivityChild>,
    },
    Compacting,
    Retrying,
    AwaitingPermission,
}

impl Project for SubagentActivity {
    type Wire = WireSubagentActivity;

    fn project(&self) -> WireSubagentActivity {
        match self {
            Self::Thinking { title } => WireSubagentActivity::Thinking {
                title: title.clone(),
            },
            Self::Responding => WireSubagentActivity::Responding,
            Self::Tool {
                name,
                summary,
                call_id,
                stage,
                children,
            } => WireSubagentActivity::Tool {
                name: name.project(),
                summary: summary.clone(),
                call_id: call_id.clone(),
                stage: stage.project(),
                children: children.project(),
            },
            Self::Compacting => WireSubagentActivity::Compacting,
            Self::Retrying => WireSubagentActivity::Retrying,
            Self::AwaitingPermission => WireSubagentActivity::AwaitingPermission,
        }
    }
}

impl FromWire for SubagentActivity {
    fn from_wire(wire: WireSubagentActivity) -> Result<Self, NativeError> {
        Ok(match wire {
            WireSubagentActivity::Thinking { title } => Self::Thinking { title },
            WireSubagentActivity::Responding => Self::Responding,
            WireSubagentActivity::Tool {
                name,
                summary,
                call_id,
                stage,
                children,
            } => Self::Tool {
                name: FromWire::from_wire(name)?,
                summary,
                call_id,
                stage: FromWire::from_wire(stage)?,
                children: FromWire::from_wire(children)?,
            },
            WireSubagentActivity::Compacting => Self::Compacting,
            WireSubagentActivity::Retrying => Self::Retrying,
            WireSubagentActivity::AwaitingPermission => Self::AwaitingPermission,
        })
    }
}

wire_struct!(WireSubagentProgress from SubagentProgress {
    activity: WireSubagentActivity,
    tools: u32,
    elapsed: Duration,
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireSubagentEnd {
    Completed {
        output: String,
    },
    Failed {
        error: String,
        partial: Option<String>,
    },
    Cancelled {
        partial: Option<String>,
    },
}

impl Project for SubagentEnd {
    type Wire = WireSubagentEnd;

    fn project(&self) -> WireSubagentEnd {
        match self {
            Self::Completed { output } => WireSubagentEnd::Completed {
                output: output.clone(),
            },
            Self::Failed { error, partial } => WireSubagentEnd::Failed {
                error: error.clone(),
                partial: partial.clone(),
            },
            Self::Cancelled { partial } => WireSubagentEnd::Cancelled {
                partial: partial.clone(),
            },
        }
    }
}

impl FromWire for SubagentEnd {
    fn from_wire(wire: WireSubagentEnd) -> Result<Self, NativeError> {
        Ok(match wire {
            WireSubagentEnd::Completed { output } => Self::Completed { output },
            WireSubagentEnd::Failed { error, partial } => Self::Failed { error, partial },
            WireSubagentEnd::Cancelled { partial } => Self::Cancelled { partial },
        })
    }
}

wire_struct!(WireDelegation from Delegation {
    parent_tool_use_id: String,
    name: Option<String>,
    prompt: Option<String>,
    task_id: Option<String>,
});

wire_struct!(WireSnapshotLine from SnapshotLine {
    spans: Vec<SnapshotSpan>,
});

wire_struct!(WireBufferSnapshot from BufferSnapshot {
    lines: Vec<WireSnapshotLine>,
});

/// A value a frame carries inline, which reads exactly as the bare value, or a reference to its
/// JSON when inline it would take the frame over
/// [`NATIVE_FRAME_BYTES`](crate::native::NATIVE_FRAME_BYTES). The host holds a
/// referenced value for the link it sent the reference on, and a front end reads it a chunk at
/// a time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WireLarge<T> {
    Inline(T),
    Reference(WireValueRef),
}

/// A value's JSON the host holds for one link: `length` bytes under `id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireValueRef {
    pub id: u64,
    pub length: usize,
}

/// A held value's JSON from byte `start`, as much of it as one frame carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireValueChunk {
    pub start: usize,
    pub text: String,
}

impl<T: DeserializeOwned> WireLarge<T> {
    /// Sends the value by reference, held with `hold`, when inline it would take more than
    /// [`INLINE_VALUE_BYTES`] of an answer's frame.
    pub fn fit(&mut self, hold: impl FnOnce(String) -> WireValueRef) -> serde_json::Result<()>
    where
        T: Serialize,
    {
        let Self::Inline(value) = self else {
            return Ok(());
        };
        let json = serde_json::to_string(value)?;
        if json.len() > INLINE_VALUE_BYTES {
            *self = Self::Reference(hold(json));
        }
        Ok(())
    }

    /// The value, reading a referenced one from its first byte to its last with `read`, one
    /// chunk at a time.
    pub fn resolve(
        self,
        mut read: impl FnMut(&WireValueRef, usize) -> Option<WireValueChunk>,
    ) -> Result<T, NativeError> {
        let reference = match self {
            Self::Inline(value) => return Ok(value),
            Self::Reference(reference) => reference,
        };
        let mut json = String::with_capacity(reference.length);
        while json.len() < reference.length {
            let chunk = read(&reference, json.len())
                .filter(|chunk| chunk.start == json.len() && !chunk.text.is_empty())
                .ok_or(NativeError::Released { id: reference.id })?;
            json.push_str(&chunk.text);
        }
        Ok(serde_json::from_str(&json)?)
    }
}
