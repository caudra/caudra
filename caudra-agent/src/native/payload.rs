//! Mirrors of the event payloads that serialize only one way.

use std::path::PathBuf;
use std::time::Duration;

use caudra_config::decisions::FeatureMode;
use caudra_providers::{Billing, TokenUsage};
use caudra_storage::autopilot::{AutopilotEnd, DecisionOutcome, DecisionPayload};
use caudra_storage::cache_warming::{
    Boundary, CacheWarmEpisode, EpisodeKind, EpisodeOutcome, HitSamples,
};
use caudra_storage::id::CaudraId;
use caudra_storage::sessions::{PermissionMode, StoredTokenUsage};
use caudra_storage::token_calibration::StoredCalibration;
use caudra_storage::usage_ledger::LedgerPurpose;
use caudra_workspace::PlanRef;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::event::WireEvent;
use super::frame::NativeError;
use super::project::Project;
use crate::agent::aside::{
    AsideChange, AsideDelta, AsideEnd, AsideEvent, AsideOutcome, AsideStep, AsideStepKind,
    AsideToolStatus, ConversationMark,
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
use crate::session::{SelectedMode, SessionGoal, SessionSelection, SessionStateChange};
use crate::tools::native::plan::PlanWriteResult;
use crate::types::{
    ActivityChild, AutopilotEvent, BatchToolStatus, BufferSnapshot, CallStage, CompactOutcome,
    Delegation, DoneReason, GuidanceOrigin, SnapshotLine, SnapshotSpan, SubagentActivity,
    SubagentEnd, SubagentProgress,
};

wire_unit_enum!(WireDoneReason from DoneReason {
    EndTurn,
    MaxTokens,
    MaxTurns,
    Cancelled,
    Refusal,
});

wire_unit_enum!(WireLedgerPurpose from LedgerPurpose {
    Chat,
    Goal,
    Compaction,
    Title,
    Btw,
    Extract,
    ToolJsonRepair,
    Decision,
    Image,
    Memory,
    Autopilot,
    CacheWarm,
    Learning,
});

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
    Workflow,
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
    CompactionRetention,
    OutputPointers,
    SourceCodeContext,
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
    account: String,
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
            Self::Event(event) => WireLearnerStep::Event(event.project()),
            Self::Finished { outcome } => WireLearnerStep::Finished {
                outcome: outcome.clone(),
            },
        }
    }
}

wire_struct!(WireLearnerActivity from LearnerActivity {
    run_id: i64,
    step: WireLearnerStep,
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireSelectedMode {
    Build,
    ReadOnly,
    Plan { path: PathBuf },
    RemotePlan { plan: PlanRef },
}

impl Project for SelectedMode {
    type Wire = WireSelectedMode;

    fn project(&self) -> WireSelectedMode {
        match self {
            Self::Build => WireSelectedMode::Build,
            Self::ReadOnly => WireSelectedMode::ReadOnly,
            Self::Plan { path } => WireSelectedMode::Plan { path: path.clone() },
            Self::RemotePlan { plan } => WireSelectedMode::RemotePlan { plan: plan.clone() },
        }
    }
}

wire_struct!(WireSessionSelection from SessionSelection {
    mode: Option<WireSelectedMode>,
    model: String,
    thinking: Option<String>,
    fast: bool,
});

wire_struct!(WireSessionGoal from SessionGoal {
    number: u32,
    condition: String,
});

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WireSessionStateChange {
    Selection(WireSessionSelection),
    PermissionMode { mode: PermissionMode },
    Goal { goal: Option<WireSessionGoal> },
    Title { title: String },
    Plan { plan: PlanWriteResult },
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
        }
    }
}

wire_struct!(WireController from Controller {
    id: CaudraId,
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

wire_struct!(WireAsideEnd from AsideEnd {
    outcome: WireAsideOutcome,
    answer: Option<String>,
    error: Option<String>,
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
            Self::Event(event) => WireAsideStepKind::Event(event.project()),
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
