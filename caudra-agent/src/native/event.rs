//! [`WireEvent`] and [`WireEnvelope`]: one owned variant per
//! [`AgentEvent`] variant, built by an exhaustive match, so a new event fails
//! to compile until the wire carries it.

use caudra_hooks::snapshot::HookEvent;
use caudra_providers::provider_accounts::{
    ProviderAccountExhaustion, ProviderAccountSwitch, RefusedProviderAccount, Reroute,
    RoutedProviderAccount,
};
use caudra_providers::{
    AutopilotOrigin, Billing, DocumentSource, HookEventOrigin, ImageSource, PeerMessageOrigin,
    TaskEventOrigin, TokenUsage,
};
use caudra_storage::commission_spans::CommissionSpan;
use caudra_storage::goal_log::GoalEvaluationOutcome;
use caudra_storage::id::MessageId;
use caudra_storage::present;
use caudra_storage::sessions::{StoredSubagentTaskSpec, UnrecordedCall};
use caudra_storage::usage_ledger::LedgerPurpose;
use serde::{Deserialize, Serialize};
use strum::VariantNames;

use super::buffer::WireBuffer;
use super::card::{
    WireBatchProgress, WireBatchToolEntry, WireCodeProgress, WireToolDone, WireToolStart,
};
use super::frame::NativeError;
use super::message::WireMessage;
use super::payload::{
    WireAsideEvent, WireAsideStep, WireAutopilotEvent, WireBufferSnapshot, WireCacheWarmEpisode,
    WireCalibration, WireCompactOutcome, WireDecisionNote, WireDelegation, WireDoneReason,
    WireGoalResult, WireGuidanceOrigin, WireHitSamples, WireLarge, WireLearnerActivity,
    WireLedgerPurpose, WirePendingDecision, WireSessionStateChange, WireSubagentEnd,
    WireSubagentProgress,
};
use super::project::Project;
use super::unproject::{FromWire, inline};
use crate::agent::GoalVerdict;
use crate::editable_queue::QueueItemId;
use crate::learning::LearnedNotice;
use crate::permissions::PermissionRequest;
use crate::types::{
    AbandonReason, AgentEvent, Answerer, Envelope, PatchedFile, ProviderStall, QuestionEvent,
    QueueConsumedItem, RequestWait, SubagentInfo, TaskCard, TaskProvenance, TodoItem,
};

/// An [`AgentEvent`] as a remote front end reads it. The tag is `type`, and
/// [`WireEvent::VARIANTS`] lists every tag this build knows.
#[derive(Debug, Clone, Serialize, Deserialize, VariantNames)]
#[serde(tag = "type", content = "body", rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum WireEvent {
    UserExchangeAdmitted {
        group_id: MessageId,
    },
    ChildUserMessage {
        id: MessageId,
        text: String,
    },
    UserDocumentsStored {
        group_id: MessageId,
        documents: Vec<DocumentSource>,
    },
    TaskAdmitted(TaskCard),
    MessageStarted {
        id: MessageId,
        model: String,
        thinking: Option<String>,
    },
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        text: String,
    },
    ThinkingProgress {
        estimated_tokens: Option<u64>,
    },
    ThinkingBoundary,
    ToolPending {
        id: String,
        name: String,
    },
    ToolInputDelta {
        id: String,
        name: String,
        delta: String,
        preview: Option<String>,
        size: Option<String>,
        body: Option<String>,
        roster: Option<Vec<WireBatchToolEntry>>,
        todos: Option<Vec<TodoItem>>,
        patch: Option<Vec<PatchedFile>>,
        delegations: Vec<WireDelegation>,
        complete: bool,
    },
    ToolStart(Box<WireToolStart>),
    ToolOutput {
        id: String,
        content: WireLarge<String>,
    },
    ToolDone(Box<WireToolDone>),
    ToolAdopted {
        id: String,
        revised: bool,
    },
    ToolAbandoned {
        id: String,
        reason: AbandonReason,
        /// The reason itself where `reason` names it as v1 did, which a v1 reader skips.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<AbandonReason>,
        finished: bool,
    },
    BatchProgress(Box<WireBatchProgress>),
    CodeProgress(Box<WireCodeProgress>),
    Question(Box<QuestionEvent>),
    QuestionClosed {
        request_id: String,
    },
    QuestionResolved {
        request_id: String,
        by: Answerer,
    },
    GoalEvaluating {
        evaluation: u32,
    },
    GoalEvaluation {
        seq: u64,
        goal: u32,
        started_at_ms: u64,
        at_ms: u64,
        verdict: GoalVerdict,
        reason: String,
        evaluation: u32,
        applied: bool,
        outcome: GoalEvaluationOutcome,
        usage: TokenUsage,
        cost: Option<f64>,
        billing: Billing,
        model: String,
        #[serde(rename = "account")]
        provider_account: Option<String>,
    },
    GoalFinished {
        result: WireGoalResult,
        autopilot_owned: bool,
    },
    GoalDeferred {
        active_background_tasks: usize,
    },
    GoalLoopCap {
        evaluations: u32,
        continuations: u32,
        limit: u32,
        autopilot_owned: bool,
    },
    GoalStalled {
        evaluations: u32,
        turns: u32,
        autopilot_owned: bool,
    },
    GoalWaiting {
        evaluations: u32,
        attempt: u32,
        limit: u32,
        delay_ms: u64,
    },
    GoalTurnLimit {
        evaluations: u32,
    },
    GoalSkipped {
        seq: u64,
        goal: u32,
        evaluation: u32,
        probability: f64,
        at_ms: u64,
    },
    GoalEvaluationFailed {
        seq: u64,
        goal: u32,
        started_at_ms: u64,
        at_ms: u64,
        evaluation: u32,
        message: String,
        applied: bool,
        usage: TokenUsage,
        cost: Option<f64>,
        billing: Billing,
        model: String,
        #[serde(rename = "account")]
        provider_account: Option<String>,
    },
    GoalClearedAfterError {
        condition: String,
        message: String,
        autopilot_owned: bool,
    },
    Autopilot(Box<WireAutopilotEvent>),
    Decision(Box<WireDecisionNote>),
    DecisionPending(Box<WirePendingDecision>),
    DecisionSettled(Box<WirePendingDecision>),
    TurnComplete(Box<WireTurnComplete>),
    ModelUsage {
        usage: TokenUsage,
        cost: Option<f64>,
        billing: Billing,
        provider: String,
        model: String,
        purpose: WireLedgerPurpose,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exact_purpose: Option<String>,
        #[serde(rename = "account")]
        provider_account: Option<String>,
    },
    CacheWarmEpisode(Box<WireCacheWarmEpisode>),
    CacheHitSamples(Vec<WireHitSamples>),
    TokenCalibration(WireCalibration),
    Learned(Box<LearnedNotice>),
    LearnerActivity(Box<WireLearnerActivity>),
    ToolResultsSubmitted {
        message: Box<WireMessage>,
    },
    QueueItemConsumed {
        id: QueueItemId,
        message_id: Option<MessageId>,
        text: String,
        images: Vec<ImageSource>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        replaced: bool,
    },
    QueueBatchConsumed {
        items: Vec<WireQueueConsumedItem>,
    },
    QueueItemRemoved {
        id: QueueItemId,
        message_id: Option<MessageId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<String>,
    },
    QueueChanged {
        revision: u64,
    },
    QueueCompactStarted {
        id: QueueItemId,
        message_id: MessageId,
    },
    QueueCompactFinished {
        id: QueueItemId,
        message_id: MessageId,
        outcome: WireCompactOutcome,
    },
    TaskGuidanceQueued {
        task_id: String,
        id: QueueItemId,
        text: String,
        interrupt: bool,
        superseded: Option<QueueItemId>,
        origin: WireGuidanceOrigin,
    },
    QueueDrained,
    Done {
        usage: TokenUsage,
        num_turns: u32,
        reason: WireDoneReason,
    },
    Compacting,
    CompactionDone {
        rewrite_generation: u64,
    },
    MemoryChanged,
    SessionTitle {
        title: Option<String>,
        usage: TokenUsage,
        cost: Option<f64>,
        billing: Billing,
        model: String,
        provider: String,
        #[serde(rename = "account")]
        provider_account: Option<String>,
    },
    Retry {
        attempt: u32,
        message: String,
        delay_ms: u64,
    },
    #[serde(rename = "account_routed")]
    #[strum(serialize = "account_routed")]
    ProviderAccountRouted {
        #[serde(rename = "account")]
        provider_account: RoutedProviderAccount,
        switch: Option<ProviderAccountSwitch>,
    },
    #[serde(rename = "account_exhausted")]
    #[strum(serialize = "account_exhausted")]
    ProviderAccountExhausted(Box<ProviderAccountExhaustion>),
    SettingsChanged {
        model: String,
        thinking: Option<String>,
    },
    SessionState(Box<WireSessionStateChange>),
    Hook(Box<HookEvent>),
    ModelRerouted(Box<Reroute>),
    Error {
        message: String,
    },
    PermissionRequest(Box<PermissionRequest>),
    PermissionRequestUpdated(Box<PermissionRequest>),
    /// A withdrawn side-question approval resolves twice: once from the
    /// withdrawal with `source_request_id` equal to `request_id`, then from the
    /// broker's release with it empty. Applying either is idempotent.
    PermissionRequestResolved {
        request_id: String,
        source_request_id: String,
        by: Option<Answerer>,
    },
    StreamReset,
    AuthRequired {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refused: Option<Box<RefusedProviderAccount>>,
    },
    AuthRestored,
    Aside(Box<WireAsideEvent>),
    AsideStep(Box<WireAsideStep>),
    Nudge {
        attempt: u32,
        limit: u32,
    },
    Injected {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<MessageId>,
        task_event: Option<TaskEventOrigin>,
        peer_event: Option<PeerMessageOrigin>,
        #[serde(rename = "automation_event")]
        hook_event: Option<HookEventOrigin>,
        autopilot_event: Option<AutopilotOrigin>,
    },
    Unrecorded {
        gap: UnrecordedCall,
        notice: bool,
    },
    SubagentProgress {
        progress: WireSubagentProgress,
    },
    SubagentFinished {
        end: WireSubagentEnd,
    },
    SubagentHistory {
        task_id: String,
        parent_tool_use_id: String,
        root_tool_use_id: String,
        name: String,
        model: String,
        messages: WireLarge<Vec<WireMessage>>,
        spec: Option<StoredSubagentTaskSpec>,
    },
    ToolSnapshot {
        id: String,
        snapshot: WireBufferSnapshot,
        theme_gen: Option<u64>,
    },
    ToolHeaderSnapshot {
        id: String,
        snapshot: WireBufferSnapshot,
        theme_gen: Option<u64>,
    },
    LiveToolBuf {
        id: String,
        buffer: WireBuffer,
    },
    ToolAnnotation {
        id: String,
        annotation: String,
    },
    PromptProgress {
        processed: u32,
        total: u32,
        cache: u32,
    },
    RequestWait {
        wait: Option<Box<RequestWait>>,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        stall: Option<Option<Box<ProviderStall>>>,
    },
    ProviderStall(Option<Box<ProviderStall>>),
    CommissionSpan(Box<CommissionSpan>),
}

impl WireEvent {
    /// Only a whole frame can be skipped. Inside another event, Preview 3 needs a
    /// known tag even for a stall. A present but null `stall` reports recovery.
    pub(super) fn nested(event: &AgentEvent) -> Box<Self> {
        Box::new(match event {
            AgentEvent::ProviderStall(stall) => Self::RequestWait {
                wait: None,
                stall: Some(stall.clone()),
            },
            _ => event.project(),
        })
    }

    /// Whether a reader that does not know this event may skip it. Only
    /// events that feed counters and never change what a front end draws or
    /// decides are optional, and the two that say where an early call ended
    /// up: a reader without them draws the call as it did before they existed.
    /// Older frontends also omit the child-session user-message stream, and the news that a
    /// host changed the queue, which its next listing shows anyway, and the markers that scope
    /// a commission's live view.
    pub fn is_optional(&self) -> bool {
        matches!(
            self,
            Self::CacheWarmEpisode(_)
                | Self::CacheHitSamples(_)
                | Self::TokenCalibration(_)
                | Self::PromptProgress { .. }
                | Self::RequestWait { .. }
                | Self::ProviderStall(_)
                | Self::ThinkingProgress { .. }
                | Self::ToolAdopted { .. }
                | Self::ToolAbandoned { .. }
                | Self::ChildUserMessage { .. }
                | Self::QueueChanged { .. }
                | Self::CommissionSpan(_)
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireTurnComplete {
    pub message: WireMessage,
    pub usage: TokenUsage,
    pub model: String,
    pub provider: String,
    pub purpose: WireLedgerPurpose,
    pub interrupted: bool,
    pub cost: Option<f64>,
    pub billing: Billing,
    #[serde(rename = "account")]
    pub provider_account: Option<String>,
    pub context_size: Option<u32>,
    pub context_window: u32,
}

impl Project for crate::types::TurnCompleteEvent {
    type Wire = WireTurnComplete;

    fn project(&self) -> WireTurnComplete {
        let Self {
            message,
            usage,
            model,
            provider,
            purpose,
            interrupted,
            cost,
            billing,
            provider_account,
            context_size,
            context_window,
        } = self;
        WireTurnComplete {
            message: message.project(),
            usage: *usage,
            model: model.clone(),
            provider: provider.clone(),
            purpose: purpose.project(),
            interrupted: *interrupted,
            cost: *cost,
            billing: *billing,
            provider_account: provider_account.clone(),
            context_size: *context_size,
            context_window: *context_window,
        }
    }
}

impl FromWire for crate::types::TurnCompleteEvent {
    fn from_wire(wire: WireTurnComplete) -> Result<Self, NativeError> {
        let WireTurnComplete {
            message,
            usage,
            model,
            provider,
            purpose,
            interrupted,
            cost,
            billing,
            provider_account,
            context_size,
            context_window,
        } = wire;
        Ok(Self {
            message: FromWire::from_wire(message)?,
            usage,
            model,
            provider,
            purpose: FromWire::from_wire(purpose)?,
            interrupted,
            cost,
            billing,
            provider_account,
            context_size,
            context_window,
        })
    }
}

wire_struct!(WireQueueConsumedItem from QueueConsumedItem {
    id: QueueItemId,
    message_id: Option<MessageId>,
    text: String,
    images: Vec<ImageSource>,
});

/// Which task an event belongs to. The steering queue and conversation
/// control stay on the host: a remote front end addresses a task by
/// `task_id` and `parent_tool_use_id`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireSubagentInfo {
    pub parent_tool_use_id: String,
    pub task_id: String,
    pub name: String,
    pub prompt: Option<String>,
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub fast: bool,
}

impl Project for SubagentInfo {
    type Wire = WireSubagentInfo;

    fn project(&self) -> WireSubagentInfo {
        let Self {
            parent_tool_use_id,
            task_id,
            name,
            prompt,
            model,
            thinking,
            fast,
            steer_tx: _,
            control: _,
        } = self;
        WireSubagentInfo {
            parent_tool_use_id: parent_tool_use_id.clone(),
            task_id: task_id.clone(),
            name: name.clone(),
            prompt: prompt.clone(),
            model: model.clone(),
            thinking: thinking.clone(),
            fast: *fast,
        }
    }
}

/// A task as a front end sees it: its steering queue and conversation control stay on the
/// host, so both come back empty.
impl FromWire for SubagentInfo {
    fn from_wire(wire: WireSubagentInfo) -> Result<Self, NativeError> {
        let WireSubagentInfo {
            parent_tool_use_id,
            task_id,
            name,
            prompt,
            model,
            thinking,
            fast,
        } = wire;
        Ok(Self {
            parent_tool_use_id,
            task_id,
            name,
            prompt,
            model,
            thinking,
            fast,
            steer_tx: None,
            control: None,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireEnvelope {
    pub event: WireEvent,
    pub subagent: Option<WireSubagentInfo>,
    pub run_id: u64,
    pub task: Option<TaskProvenance>,
}

impl From<&Envelope> for WireEnvelope {
    fn from(envelope: &Envelope) -> Self {
        let Envelope {
            event,
            subagent,
            run_id,
            task,
        } = envelope;
        Self {
            event: event.project(),
            subagent: subagent.project(),
            run_id: *run_id,
            task: task.project(),
        }
    }
}

impl Project for AgentEvent {
    type Wire = WireEvent;

    fn project(&self) -> WireEvent {
        match self {
            Self::UserExchangeAdmitted { group_id } => WireEvent::UserExchangeAdmitted {
                group_id: *group_id,
            },
            Self::ChildUserMessage { id, text } => WireEvent::ChildUserMessage {
                id: *id,
                text: text.clone(),
            },
            Self::UserDocumentsStored {
                group_id,
                documents,
            } => WireEvent::UserDocumentsStored {
                group_id: *group_id,
                documents: documents.clone(),
            },
            Self::TaskAdmitted(card) => WireEvent::TaskAdmitted(card.clone()),
            Self::MessageStarted {
                id,
                model,
                thinking,
            } => WireEvent::MessageStarted {
                id: *id,
                model: model.clone(),
                thinking: thinking.clone(),
            },
            Self::TextDelta { text } => WireEvent::TextDelta { text: text.clone() },
            Self::ThinkingDelta { text } => WireEvent::ThinkingDelta { text: text.clone() },
            Self::ThinkingProgress { estimated_tokens } => WireEvent::ThinkingProgress {
                estimated_tokens: *estimated_tokens,
            },
            Self::ThinkingBoundary => WireEvent::ThinkingBoundary,
            Self::ToolPending { id, name } => WireEvent::ToolPending {
                id: id.clone(),
                name: name.clone(),
            },
            Self::ToolInputDelta {
                id,
                name,
                delta,
                preview,
                size,
                body,
                roster,
                todos,
                patch,
                delegations,
                complete,
            } => WireEvent::ToolInputDelta {
                id: id.clone(),
                name: name.clone(),
                delta: delta.clone(),
                preview: preview.clone(),
                size: size.clone(),
                body: body.clone(),
                roster: roster.project(),
                todos: todos.clone(),
                patch: patch.clone(),
                delegations: delegations.project(),
                complete: *complete,
            },
            Self::ToolStart(start) => WireEvent::ToolStart(start.project()),
            Self::ToolOutput { id, content } => WireEvent::ToolOutput {
                id: id.clone(),
                content: WireLarge::Inline(content.clone()),
            },
            Self::ToolDone(done) => WireEvent::ToolDone(done.project()),
            Self::ToolAdopted { id, revised } => WireEvent::ToolAdopted {
                id: id.clone(),
                revised: *revised,
            },
            Self::ToolAbandoned {
                id,
                reason,
                finished,
            } => {
                // A v1 reader fails a reason it does not know, and v1 sent a
                // turn's end as a reset.
                let v1_unknown = matches!(reason, AbandonReason::TurnEnded | AbandonReason::Other);
                WireEvent::ToolAbandoned {
                    id: id.clone(),
                    reason: if v1_unknown {
                        AbandonReason::StreamReset
                    } else {
                        *reason
                    },
                    cause: v1_unknown.then_some(*reason),
                    finished: *finished,
                }
            }
            Self::BatchProgress(progress) => WireEvent::BatchProgress(progress.project()),
            Self::CodeProgress(progress) => WireEvent::CodeProgress(progress.project()),
            Self::Question(question) => WireEvent::Question(question.clone()),
            Self::QuestionClosed { request_id } => WireEvent::QuestionClosed {
                request_id: request_id.clone(),
            },
            Self::QuestionResolved { request_id, by } => WireEvent::QuestionResolved {
                request_id: request_id.clone(),
                by: by.clone(),
            },
            Self::GoalEvaluating { evaluation } => WireEvent::GoalEvaluating {
                evaluation: *evaluation,
            },
            Self::GoalEvaluation {
                seq,
                goal,
                started_at_ms,
                at_ms,
                verdict,
                reason,
                evaluation,
                applied,
                outcome,
                usage,
                cost,
                billing,
                model,
                provider_account,
            } => WireEvent::GoalEvaluation {
                seq: *seq,
                goal: *goal,
                started_at_ms: *started_at_ms,
                at_ms: *at_ms,
                verdict: *verdict,
                reason: reason.clone(),
                evaluation: *evaluation,
                applied: *applied,
                outcome: outcome.clone(),
                usage: *usage,
                cost: *cost,
                billing: *billing,
                model: model.clone(),
                provider_account: provider_account.clone(),
            },
            Self::GoalFinished {
                result,
                autopilot_owned,
            } => WireEvent::GoalFinished {
                result: result.project(),
                autopilot_owned: *autopilot_owned,
            },
            Self::GoalDeferred {
                active_background_tasks,
            } => WireEvent::GoalDeferred {
                active_background_tasks: *active_background_tasks,
            },
            Self::GoalLoopCap {
                evaluations,
                continuations,
                limit,
                autopilot_owned,
            } => WireEvent::GoalLoopCap {
                evaluations: *evaluations,
                continuations: *continuations,
                limit: *limit,
                autopilot_owned: *autopilot_owned,
            },
            Self::GoalStalled {
                evaluations,
                turns,
                autopilot_owned,
            } => WireEvent::GoalStalled {
                evaluations: *evaluations,
                turns: *turns,
                autopilot_owned: *autopilot_owned,
            },
            Self::GoalWaiting {
                evaluations,
                attempt,
                limit,
                delay_ms,
            } => WireEvent::GoalWaiting {
                evaluations: *evaluations,
                attempt: *attempt,
                limit: *limit,
                delay_ms: *delay_ms,
            },
            Self::GoalTurnLimit { evaluations } => WireEvent::GoalTurnLimit {
                evaluations: *evaluations,
            },
            Self::GoalSkipped {
                seq,
                goal,
                evaluation,
                probability,
                at_ms,
            } => WireEvent::GoalSkipped {
                seq: *seq,
                goal: *goal,
                evaluation: *evaluation,
                probability: *probability,
                at_ms: *at_ms,
            },
            Self::GoalEvaluationFailed {
                seq,
                goal,
                started_at_ms,
                at_ms,
                evaluation,
                message,
                applied,
                usage,
                cost,
                billing,
                model,
                provider_account,
            } => WireEvent::GoalEvaluationFailed {
                seq: *seq,
                goal: *goal,
                started_at_ms: *started_at_ms,
                at_ms: *at_ms,
                evaluation: *evaluation,
                message: message.clone(),
                applied: *applied,
                usage: *usage,
                cost: *cost,
                billing: *billing,
                model: model.clone(),
                provider_account: provider_account.clone(),
            },
            Self::GoalClearedAfterError {
                condition,
                message,
                autopilot_owned,
            } => WireEvent::GoalClearedAfterError {
                condition: condition.clone(),
                message: message.clone(),
                autopilot_owned: *autopilot_owned,
            },
            Self::Autopilot(event) => WireEvent::Autopilot(Box::new(event.project())),
            Self::Decision(note) => WireEvent::Decision(note.project()),
            Self::DecisionPending(pending) => WireEvent::DecisionPending(pending.project()),
            Self::DecisionSettled(pending) => WireEvent::DecisionSettled(pending.project()),
            Self::TurnComplete(turn) => WireEvent::TurnComplete(turn.project()),
            Self::ModelUsage {
                usage,
                cost,
                billing,
                provider,
                model,
                purpose,
                provider_account,
            } => {
                let fallback = purpose.project();
                WireEvent::ModelUsage {
                    usage: *usage,
                    cost: *cost,
                    billing: *billing,
                    provider: provider.clone(),
                    model: model.clone(),
                    purpose: fallback,
                    exact_purpose: LedgerPurpose::from_wire(fallback)
                        .is_ok_and(|known| known != *purpose)
                        .then(|| purpose.storage_name().to_owned()),
                    provider_account: provider_account.clone(),
                }
            }
            Self::CacheWarmEpisode(episode) => WireEvent::CacheWarmEpisode(episode.project()),
            Self::CacheHitSamples(samples) => WireEvent::CacheHitSamples(samples.project()),
            Self::TokenCalibration(calibration) => {
                WireEvent::TokenCalibration(calibration.project())
            }
            Self::Learned(notice) => WireEvent::Learned(notice.clone()),
            Self::LearnerActivity(activity) => WireEvent::LearnerActivity(activity.project()),
            Self::ToolResultsSubmitted { message } => WireEvent::ToolResultsSubmitted {
                message: message.project(),
            },
            Self::QueueItemConsumed {
                id,
                message_id,
                text,
                images,
                replaced,
            } => WireEvent::QueueItemConsumed {
                id: *id,
                message_id: *message_id,
                text: text.clone(),
                images: images.clone(),
                replaced: *replaced,
            },
            Self::QueueBatchConsumed { items } => WireEvent::QueueBatchConsumed {
                items: items.project(),
            },
            Self::QueueItemRemoved {
                id,
                message_id,
                failure,
            } => WireEvent::QueueItemRemoved {
                id: *id,
                message_id: *message_id,
                failure: failure.clone(),
            },
            Self::QueueChanged { revision } => WireEvent::QueueChanged {
                revision: *revision,
            },
            Self::QueueCompactStarted { id, message_id } => WireEvent::QueueCompactStarted {
                id: *id,
                message_id: *message_id,
            },
            Self::QueueCompactFinished {
                id,
                message_id,
                outcome,
            } => WireEvent::QueueCompactFinished {
                id: *id,
                message_id: *message_id,
                outcome: outcome.project(),
            },
            Self::TaskGuidanceQueued {
                task_id,
                id,
                text,
                interrupt,
                superseded,
                origin,
            } => WireEvent::TaskGuidanceQueued {
                task_id: task_id.clone(),
                id: *id,
                text: text.clone(),
                interrupt: *interrupt,
                superseded: *superseded,
                origin: origin.project(),
            },
            Self::QueueDrained => WireEvent::QueueDrained,
            Self::Done {
                usage,
                num_turns,
                reason,
            } => WireEvent::Done {
                usage: *usage,
                num_turns: *num_turns,
                reason: reason.project(),
            },
            Self::Compacting => WireEvent::Compacting,
            Self::CompactionDone { rewrite_generation } => WireEvent::CompactionDone {
                rewrite_generation: *rewrite_generation,
            },
            Self::MemoryChanged => WireEvent::MemoryChanged,
            Self::SessionTitle {
                title,
                usage,
                cost,
                billing,
                model,
                provider,
                provider_account,
            } => WireEvent::SessionTitle {
                title: title.clone(),
                usage: *usage,
                cost: *cost,
                billing: *billing,
                model: model.clone(),
                provider: provider.clone(),
                provider_account: provider_account.clone(),
            },
            Self::Retry {
                attempt,
                message,
                delay_ms,
            } => WireEvent::Retry {
                attempt: *attempt,
                message: message.clone(),
                delay_ms: *delay_ms,
            },
            Self::ProviderAccountRouted {
                provider_account,
                switch,
            } => WireEvent::ProviderAccountRouted {
                provider_account: provider_account.clone(),
                switch: switch.clone(),
            },
            Self::ProviderAccountExhausted(exhaustion) => {
                WireEvent::ProviderAccountExhausted(exhaustion.clone())
            }
            Self::SettingsChanged { model, thinking } => WireEvent::SettingsChanged {
                model: model.clone(),
                thinking: thinking.clone(),
            },
            Self::SessionState(change) => WireEvent::SessionState(change.project()),
            Self::Hook(event) => WireEvent::Hook(event.clone()),
            Self::ModelRerouted(reroute) => WireEvent::ModelRerouted(reroute.clone()),
            Self::Error { message } => WireEvent::Error {
                message: message.clone(),
            },
            Self::PermissionRequest(request) => WireEvent::PermissionRequest(request.clone()),
            Self::PermissionRequestUpdated(request) => {
                WireEvent::PermissionRequestUpdated(request.clone())
            }
            Self::PermissionRequestResolved {
                request_id,
                source_request_id,
                by,
            } => WireEvent::PermissionRequestResolved {
                request_id: request_id.clone(),
                source_request_id: source_request_id.clone(),
                by: by.clone(),
            },
            Self::StreamReset => WireEvent::StreamReset,
            Self::AuthRequired {
                request_id,
                refused,
            } => WireEvent::AuthRequired {
                request_id: request_id.clone(),
                refused: refused.clone(),
            },
            Self::AuthRestored => WireEvent::AuthRestored,
            Self::Aside(event) => WireEvent::Aside(event.project()),
            Self::AsideStep(step) => WireEvent::AsideStep(Box::new(step.project())),
            Self::Nudge { attempt, limit } => WireEvent::Nudge {
                attempt: *attempt,
                limit: *limit,
            },
            Self::Injected {
                text,
                message_id,
                task_event,
                peer_event,
                hook_event,
                autopilot_event,
            } => WireEvent::Injected {
                text: text.clone(),
                message_id: *message_id,
                task_event: task_event.clone(),
                peer_event: peer_event.clone(),
                hook_event: hook_event.clone(),
                autopilot_event: autopilot_event.clone(),
            },
            Self::Unrecorded { gap, notice } => WireEvent::Unrecorded {
                gap: gap.clone(),
                notice: *notice,
            },
            Self::SubagentProgress { progress } => WireEvent::SubagentProgress {
                progress: progress.project(),
            },
            Self::SubagentFinished { end } => WireEvent::SubagentFinished { end: end.project() },
            Self::SubagentHistory {
                task_id,
                parent_tool_use_id,
                root_tool_use_id,
                name,
                model,
                messages,
                spec,
            } => WireEvent::SubagentHistory {
                task_id: task_id.clone(),
                parent_tool_use_id: parent_tool_use_id.clone(),
                root_tool_use_id: root_tool_use_id.clone(),
                name: name.clone(),
                model: model.clone(),
                messages: WireLarge::Inline(messages.project()),
                spec: spec.clone(),
            },
            Self::ToolSnapshot {
                id,
                snapshot,
                theme_gen,
            } => WireEvent::ToolSnapshot {
                id: id.clone(),
                snapshot: snapshot.project(),
                theme_gen: *theme_gen,
            },
            Self::ToolHeaderSnapshot {
                id,
                snapshot,
                theme_gen,
            } => WireEvent::ToolHeaderSnapshot {
                id: id.clone(),
                snapshot: snapshot.project(),
                theme_gen: *theme_gen,
            },
            Self::LiveToolBuf { id, body } => WireEvent::LiveToolBuf {
                id: id.clone(),
                buffer: body.project(),
            },
            Self::ToolAnnotation { id, annotation } => WireEvent::ToolAnnotation {
                id: id.clone(),
                annotation: annotation.clone(),
            },
            Self::PromptProgress {
                processed,
                total,
                cache,
            } => WireEvent::PromptProgress {
                processed: *processed,
                total: *total,
                cache: *cache,
            },
            Self::RequestWait { wait } => WireEvent::RequestWait {
                wait: wait.clone(),
                stall: None,
            },
            Self::ProviderStall(stall) => WireEvent::ProviderStall(stall.clone()),
            Self::CommissionSpan(span) => WireEvent::CommissionSpan(span.clone()),
        }
    }
}

impl FromWire for AgentEvent {
    fn from_wire(wire: WireEvent) -> Result<Self, NativeError> {
        Ok(match wire {
            WireEvent::UserExchangeAdmitted { group_id } => Self::UserExchangeAdmitted { group_id },
            WireEvent::ChildUserMessage { id, text } => Self::ChildUserMessage { id, text },
            WireEvent::UserDocumentsStored {
                group_id,
                documents,
            } => Self::UserDocumentsStored {
                group_id,
                documents,
            },
            WireEvent::TaskAdmitted(card) => Self::TaskAdmitted(FromWire::from_wire(card)?),
            WireEvent::MessageStarted {
                id,
                model,
                thinking,
            } => Self::MessageStarted {
                id,
                model,
                thinking,
            },
            WireEvent::TextDelta { text } => Self::TextDelta { text },
            WireEvent::ThinkingDelta { text } => Self::ThinkingDelta { text },
            WireEvent::ThinkingProgress { estimated_tokens } => {
                Self::ThinkingProgress { estimated_tokens }
            }
            WireEvent::ThinkingBoundary => Self::ThinkingBoundary,
            WireEvent::ToolPending { id, name } => Self::ToolPending { id, name },
            WireEvent::ToolInputDelta {
                id,
                name,
                delta,
                preview,
                size,
                body,
                roster,
                todos,
                patch,
                delegations,
                complete,
            } => Self::ToolInputDelta {
                id,
                name,
                delta,
                preview,
                size,
                body,
                roster: FromWire::from_wire(roster)?,
                todos,
                patch,
                delegations: FromWire::from_wire(delegations)?,
                complete,
            },
            WireEvent::ToolStart(start) => Self::ToolStart(FromWire::from_wire(start)?),
            WireEvent::ToolOutput { id, content } => Self::ToolOutput {
                id,
                content: inline(content)?,
            },
            WireEvent::ToolDone(done) => Self::ToolDone(FromWire::from_wire(done)?),
            WireEvent::ToolAdopted { id, revised } => Self::ToolAdopted { id, revised },
            WireEvent::ToolAbandoned {
                id,
                reason,
                cause,
                finished,
            } => Self::ToolAbandoned {
                id,
                reason: cause.unwrap_or(reason),
                finished,
            },
            WireEvent::BatchProgress(progress) => {
                Self::BatchProgress(FromWire::from_wire(progress)?)
            }
            WireEvent::CodeProgress(progress) => Self::CodeProgress(FromWire::from_wire(progress)?),
            WireEvent::Question(question) => Self::Question(FromWire::from_wire(question)?),
            WireEvent::QuestionClosed { request_id } => Self::QuestionClosed { request_id },
            WireEvent::QuestionResolved { request_id, by } => {
                Self::QuestionResolved { request_id, by }
            }
            WireEvent::GoalEvaluating { evaluation } => Self::GoalEvaluating { evaluation },
            WireEvent::GoalEvaluation {
                seq,
                goal,
                started_at_ms,
                at_ms,
                verdict,
                reason,
                evaluation,
                applied,
                outcome,
                usage,
                cost,
                billing,
                model,
                provider_account,
            } => Self::GoalEvaluation {
                seq,
                goal,
                started_at_ms,
                at_ms,
                verdict,
                reason,
                evaluation,
                applied,
                outcome,
                usage,
                cost,
                billing,
                model,
                provider_account,
            },
            WireEvent::GoalFinished {
                result,
                autopilot_owned,
            } => Self::GoalFinished {
                result: FromWire::from_wire(result)?,
                autopilot_owned,
            },
            WireEvent::GoalDeferred {
                active_background_tasks,
            } => Self::GoalDeferred {
                active_background_tasks,
            },
            WireEvent::GoalLoopCap {
                evaluations,
                continuations,
                limit,
                autopilot_owned,
            } => Self::GoalLoopCap {
                evaluations,
                continuations,
                limit,
                autopilot_owned,
            },
            WireEvent::GoalStalled {
                evaluations,
                turns,
                autopilot_owned,
            } => Self::GoalStalled {
                evaluations,
                turns,
                autopilot_owned,
            },
            WireEvent::GoalWaiting {
                evaluations,
                attempt,
                limit,
                delay_ms,
            } => Self::GoalWaiting {
                evaluations,
                attempt,
                limit,
                delay_ms,
            },
            WireEvent::GoalTurnLimit { evaluations } => Self::GoalTurnLimit { evaluations },
            WireEvent::GoalSkipped {
                seq,
                goal,
                evaluation,
                probability,
                at_ms,
            } => Self::GoalSkipped {
                seq,
                goal,
                evaluation,
                probability,
                at_ms,
            },
            WireEvent::GoalEvaluationFailed {
                seq,
                goal,
                started_at_ms,
                at_ms,
                evaluation,
                message,
                applied,
                usage,
                cost,
                billing,
                model,
                provider_account,
            } => Self::GoalEvaluationFailed {
                seq,
                goal,
                started_at_ms,
                at_ms,
                evaluation,
                message,
                applied,
                usage,
                cost,
                billing,
                model,
                provider_account,
            },
            WireEvent::GoalClearedAfterError {
                condition,
                message,
                autopilot_owned,
            } => Self::GoalClearedAfterError {
                condition,
                message,
                autopilot_owned,
            },
            WireEvent::Autopilot(event) => Self::Autopilot(FromWire::from_wire(*event)?),
            WireEvent::Decision(note) => Self::Decision(FromWire::from_wire(note)?),
            WireEvent::DecisionPending(pending) => {
                Self::DecisionPending(FromWire::from_wire(pending)?)
            }
            WireEvent::DecisionSettled(pending) => {
                Self::DecisionSettled(FromWire::from_wire(pending)?)
            }
            WireEvent::TurnComplete(turn) => Self::TurnComplete(FromWire::from_wire(turn)?),
            WireEvent::ModelUsage {
                usage,
                cost,
                billing,
                provider,
                model,
                purpose,
                exact_purpose,
                provider_account,
            } => Self::ModelUsage {
                usage,
                cost,
                billing,
                provider,
                model,
                purpose: exact_purpose
                    .as_deref()
                    .and_then(LedgerPurpose::from_storage_name)
                    .unwrap_or(LedgerPurpose::from_wire(purpose)?),
                provider_account,
            },
            WireEvent::CacheWarmEpisode(episode) => {
                Self::CacheWarmEpisode(FromWire::from_wire(episode)?)
            }
            WireEvent::CacheHitSamples(samples) => {
                Self::CacheHitSamples(FromWire::from_wire(samples)?)
            }
            WireEvent::TokenCalibration(calibration) => {
                Self::TokenCalibration(FromWire::from_wire(calibration)?)
            }
            WireEvent::Learned(notice) => Self::Learned(FromWire::from_wire(notice)?),
            WireEvent::LearnerActivity(activity) => {
                Self::LearnerActivity(FromWire::from_wire(activity)?)
            }
            WireEvent::ToolResultsSubmitted { message } => Self::ToolResultsSubmitted {
                message: FromWire::from_wire(message)?,
            },
            WireEvent::QueueItemConsumed {
                id,
                message_id,
                text,
                images,
                replaced,
            } => Self::QueueItemConsumed {
                id,
                message_id,
                text,
                images,
                replaced,
            },
            WireEvent::QueueBatchConsumed { items } => Self::QueueBatchConsumed {
                items: FromWire::from_wire(items)?,
            },
            WireEvent::QueueItemRemoved {
                id,
                message_id,
                failure,
            } => Self::QueueItemRemoved {
                id,
                message_id,
                failure,
            },
            WireEvent::QueueChanged { revision } => Self::QueueChanged { revision },
            WireEvent::QueueCompactStarted { id, message_id } => {
                Self::QueueCompactStarted { id, message_id }
            }
            WireEvent::QueueCompactFinished {
                id,
                message_id,
                outcome,
            } => Self::QueueCompactFinished {
                id,
                message_id,
                outcome: FromWire::from_wire(outcome)?,
            },
            WireEvent::TaskGuidanceQueued {
                task_id,
                id,
                text,
                interrupt,
                superseded,
                origin,
            } => Self::TaskGuidanceQueued {
                task_id,
                id,
                text,
                interrupt,
                superseded,
                origin: FromWire::from_wire(origin)?,
            },
            WireEvent::QueueDrained => Self::QueueDrained,
            WireEvent::Done {
                usage,
                num_turns,
                reason,
            } => Self::Done {
                usage,
                num_turns,
                reason: FromWire::from_wire(reason)?,
            },
            WireEvent::Compacting => Self::Compacting,
            WireEvent::CompactionDone { rewrite_generation } => {
                Self::CompactionDone { rewrite_generation }
            }
            WireEvent::MemoryChanged => Self::MemoryChanged,
            WireEvent::SessionTitle {
                title,
                usage,
                cost,
                billing,
                model,
                provider,
                provider_account,
            } => Self::SessionTitle {
                title,
                usage,
                cost,
                billing,
                model,
                provider,
                provider_account,
            },
            WireEvent::Retry {
                attempt,
                message,
                delay_ms,
            } => Self::Retry {
                attempt,
                message,
                delay_ms,
            },
            WireEvent::ProviderAccountRouted {
                provider_account,
                switch,
            } => Self::ProviderAccountRouted {
                provider_account,
                switch,
            },
            WireEvent::ProviderAccountExhausted(exhaustion) => {
                Self::ProviderAccountExhausted(FromWire::from_wire(exhaustion)?)
            }
            WireEvent::SettingsChanged { model, thinking } => {
                Self::SettingsChanged { model, thinking }
            }
            WireEvent::SessionState(change) => Self::SessionState(FromWire::from_wire(change)?),
            WireEvent::Hook(event) => Self::Hook(FromWire::from_wire(event)?),
            WireEvent::ModelRerouted(reroute) => Self::ModelRerouted(FromWire::from_wire(reroute)?),
            WireEvent::Error { message } => Self::Error { message },
            WireEvent::PermissionRequest(request) => {
                Self::PermissionRequest(FromWire::from_wire(request)?)
            }
            WireEvent::PermissionRequestUpdated(request) => {
                Self::PermissionRequestUpdated(FromWire::from_wire(request)?)
            }
            WireEvent::PermissionRequestResolved {
                request_id,
                source_request_id,
                by,
            } => Self::PermissionRequestResolved {
                request_id,
                source_request_id,
                by,
            },
            WireEvent::StreamReset => Self::StreamReset,
            WireEvent::AuthRequired {
                request_id,
                refused,
            } => Self::AuthRequired {
                request_id,
                refused,
            },
            WireEvent::AuthRestored => Self::AuthRestored,
            WireEvent::Aside(event) => Self::Aside(FromWire::from_wire(event)?),
            WireEvent::AsideStep(step) => Self::AsideStep(FromWire::from_wire(*step)?),
            WireEvent::Nudge { attempt, limit } => Self::Nudge { attempt, limit },
            WireEvent::Injected {
                text,
                message_id,
                task_event,
                peer_event,
                hook_event,
                autopilot_event,
            } => Self::Injected {
                text,
                message_id,
                task_event,
                peer_event,
                hook_event,
                autopilot_event,
            },
            WireEvent::Unrecorded { gap, notice } => Self::Unrecorded { gap, notice },
            WireEvent::SubagentProgress { progress } => Self::SubagentProgress {
                progress: FromWire::from_wire(progress)?,
            },
            WireEvent::SubagentFinished { end } => Self::SubagentFinished {
                end: FromWire::from_wire(end)?,
            },
            WireEvent::SubagentHistory {
                task_id,
                parent_tool_use_id,
                root_tool_use_id,
                name,
                model,
                messages,
                spec,
            } => Self::SubagentHistory {
                task_id,
                parent_tool_use_id,
                root_tool_use_id,
                name,
                model,
                messages: FromWire::from_wire(inline(messages)?)?,
                spec,
            },
            WireEvent::ToolSnapshot {
                id,
                snapshot,
                theme_gen,
            } => Self::ToolSnapshot {
                id,
                snapshot: FromWire::from_wire(snapshot)?,
                theme_gen,
            },
            WireEvent::ToolHeaderSnapshot {
                id,
                snapshot,
                theme_gen,
            } => Self::ToolHeaderSnapshot {
                id,
                snapshot: FromWire::from_wire(snapshot)?,
                theme_gen,
            },
            WireEvent::LiveToolBuf { id, buffer } => Self::LiveToolBuf {
                id,
                body: FromWire::from_wire(buffer)?,
            },
            WireEvent::ToolAnnotation { id, annotation } => Self::ToolAnnotation { id, annotation },
            WireEvent::PromptProgress {
                processed,
                total,
                cache,
            } => Self::PromptProgress {
                processed,
                total,
                cache,
            },
            WireEvent::RequestWait { wait, stall: None } => Self::RequestWait { wait },
            WireEvent::RequestWait {
                stall: Some(stall), ..
            }
            | WireEvent::ProviderStall(stall) => Self::ProviderStall(stall),
            WireEvent::CommissionSpan(span) => Self::CommissionSpan(span),
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use caudra_config::ToolKey;
    use caudra_config::decisions::FeatureMode;
    use caudra_providers::{ContentBlock, ImageMediaType, Message};
    use caudra_storage::cache_warming::{
        Boundary, CacheWarmEpisode, EpisodeKind, EpisodeOutcome, HitSamples,
    };
    use caudra_storage::token_calibration::StoredCalibration;
    use caudra_storage::tool_ledger::ToolOutcome;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::*;
    use crate::agent::GoalResult;
    use crate::agent::aside::{
        AsideChange, AsideEvent, AsideStep, AsideStepKind, ConversationMark,
    };
    use crate::autopilot::EngagementSpend;
    use crate::code::output::{CodeCall, CodeProgressEvent};
    use crate::decisions::{
        DecisionFeature, DecisionNote, NoteAnchor, NoteOutcome, PendingDecision,
    };
    use crate::learning::{LearnerActivity, LearnerStep};
    use crate::native::{NativeDecoder, WireFrame, WireValueRef};
    use crate::session::control::Controller;
    use crate::session::{SequencedEnvelope, SessionStateChange};
    use crate::types::{
        Answer, AnswerSheet, AutopilotEvent, BatchProgressEvent, BatchToolEntry, BatchToolStatus,
        BufferSnapshot, CompactOutcome, DoneReason, GuidanceOrigin, ProviderStall, QuestionOption,
        RequestWait, SharedBuf, SnapshotLine, SnapshotSpan, SpanStyle, SubagentActivity,
        SubagentEnd, SubagentProgress, ToolAccounting, ToolDoneEvent, ToolOutput, ToolOutputLimits,
        ToolStartEvent, TurnCompleteEvent,
    };
    use caudra_storage::commission_spans::SpanKind;
    use caudra_storage::id::{CommissionId, ControllerId, ItemId, SessionId};
    use caudra_terminal_host::status::StallCause;

    pub(crate) const FRAME_SEQUENCE: u64 = 42;
    pub(crate) const FRAME_EPOCH: u64 = 3;
    const RUN_ID: u64 = 7;
    const TOOL_ID: &str = "toolu_1";
    const TOOL_NAME: &str = "bash";
    const MODEL: &str = "claude-opus";
    const PROVIDER: &str = "anthropic";
    const TEXT: &str = "hello";
    const REQUEST_ID: &str = "request-1";
    const TASK_ID: &str = "task-1";
    const QUESTION: &str = "Which branch?";
    const OPTION_LABEL: &str = "main";
    const MODEL_OUTPUT: &str = "what the model read";
    const MODEL_SUFFIX: &str = "(suffix)";
    const DOCUMENT_URL: &str = "https://example.com/a.pdf";
    const DECISION_CAUSE: &str = "slow engine";
    const STOP_FAILURE: &str = "the background runtime is unavailable";
    const REWRITE_GENERATION: u64 = 4;
    const DURATION_MS: u64 = 1_500;
    const MODEL_TOKENS: u32 = 321;
    const RESULT_TOKENS: u32 = 123;
    const MAX_LINES: usize = 40;
    const MAX_BYTES: usize = 4_096;
    const COST: f64 = 0.25;
    const HELD_VALUE_ID: u64 = 9;
    /// Tool done, tool output and subagent history.
    const LARGE_EVENT_KINDS: usize = 3;

    pub(crate) fn envelope(event: AgentEvent) -> Envelope {
        Envelope {
            event,
            subagent: None,
            run_id: RUN_ID,
            task: None,
        }
    }

    /// The frame an envelope goes out as, after checking it decodes back to
    /// exactly what was sent.
    pub(crate) fn wire_json(envelope: &Envelope) -> Value {
        let frame = WireFrame::from(&SequencedEnvelope {
            sequence: FRAME_SEQUENCE,
            epoch: FRAME_EPOCH,
            envelope: Arc::new(envelope.clone()),
        });
        let bytes = serde_json::to_vec(&frame).expect("a wire frame serializes");
        let decoded = NativeDecoder::default()
            .decode(&bytes)
            .expect("a wire frame decodes");
        let sent = serde_json::to_value(&frame).expect("a wire frame serializes");
        assert_eq!(
            serde_json::to_value(decoded.envelope.expect("this build knows its own events"))
                .expect("a decoded envelope serializes"),
            sent["envelope"],
        );
        sent
    }

    fn line(text: &str) -> SnapshotLine {
        SnapshotLine {
            spans: vec![SnapshotSpan {
                text: text.to_owned(),
                style: SpanStyle::Default,
            }],
        }
    }

    fn model_usage(purpose: LedgerPurpose) -> AgentEvent {
        AgentEvent::ModelUsage {
            usage: usage(),
            cost: Some(COST),
            billing: Billing::Api,
            provider: PROVIDER.to_owned(),
            model: MODEL.to_owned(),
            purpose,
            provider_account: None,
        }
    }

    fn usage() -> TokenUsage {
        TokenUsage {
            input: 10,
            output: 5,
            cache_creation: 1,
            cache_read: 2,
            reasoning: 0,
        }
    }

    fn accounting() -> ToolAccounting {
        ToolAccounting {
            duration_ms: DURATION_MS,
            source: Some(Arc::from(TOOL_NAME)),
            outcome: Some(ToolOutcome::Denied),
            model_tokens: MODEL_TOKENS,
            result_tokens: Some(RESULT_TOKENS),
        }
    }

    fn document() -> DocumentSource {
        DocumentSource {
            url: DOCUMENT_URL.to_owned(),
            filename: None,
            page_count: 2,
            stored: None,
            data: None,
        }
    }

    fn image() -> ImageSource {
        ImageSource::new(ImageMediaType::Png, Arc::from("aGVsbG8="))
    }

    fn batch_entry() -> BatchToolEntry {
        BatchToolEntry {
            tool: TOOL_NAME.to_owned(),
            effect: Default::default(),
            summary: TEXT.to_owned(),
            status: BatchToolStatus::Error,
            input: None,
            raw_input: None,
            output: Some(ToolOutput::Plain(TEXT.into())),
            annotation: None,
            model_suffix: None,
            refused: true,
            accounting: accounting(),
            provenance: None,
            revised: false,
        }
    }

    fn answers() -> ToolOutput {
        ToolOutput::Answers(AnswerSheet::from(vec![Answer {
            header: TEXT.to_owned(),
            labels: vec![OPTION_LABEL.to_owned()],
            question: QUESTION.to_owned(),
            options: vec![QuestionOption {
                label: OPTION_LABEL.to_owned(),
                description: TEXT.to_owned(),
            }],
            by: Answerer::User,
        }]))
    }

    pub(crate) fn tool_done(output: ToolOutput) -> ToolDoneEvent {
        ToolDoneEvent {
            id: TOOL_ID.to_owned(),
            tool: Arc::from(TOOL_NAME),
            output,
            is_error: false,
            annotation: None,
            written_path: None,
            written_paths: Vec::new(),
            output_ref: None,
            output_limits: Some(ToolOutputLimits {
                max_lines: MAX_LINES,
                max_bytes: MAX_BYTES,
            }),
            model_suffix: Some(MODEL_SUFFIX.to_owned()),
            model_output: Some(MODEL_OUTPUT.to_owned()),
            model_output_from_ref: true,
            documents: vec![document()],
            accounting: accounting(),
        }
    }

    fn turn_complete() -> TurnCompleteEvent {
        TurnCompleteEvent {
            message: Message {
                content: vec![ContentBlock::Text {
                    text: TEXT.to_owned(),
                }],
                is_compaction_summary: true,
                ..Message::default()
            },
            usage: usage(),
            model: MODEL.to_owned(),
            provider: PROVIDER.to_owned(),
            purpose: LedgerPurpose::Btw,
            interrupted: true,
            cost: Some(COST),
            billing: Billing::Subscription,
            provider_account: None,
            context_size: None,
            context_window: 200_000,
        }
    }

    fn pending_decision() -> PendingDecision {
        PendingDecision {
            feature: DecisionFeature::PermissionAdvice,
            anchor: NoteAnchor::Tool(TOOL_ID.to_owned()),
            cause: Some(DECISION_CAUSE),
            details: Vec::new(),
            phase: None,
        }
    }

    fn task_guidance(origin: GuidanceOrigin) -> AgentEvent {
        AgentEvent::TaskGuidanceQueued {
            task_id: TASK_ID.to_owned(),
            id: QueueItemId::new(),
            text: TEXT.to_owned(),
            interrupt: false,
            superseded: None,
            origin,
        }
    }

    fn queue_item_consumed() -> AgentEvent {
        AgentEvent::QueueItemConsumed {
            id: QueueItemId::new(),
            message_id: Some(MessageId::generate()),
            text: TEXT.to_owned(),
            images: vec![image()],
            replaced: false,
        }
    }

    fn queue_batch_consumed() -> AgentEvent {
        AgentEvent::QueueBatchConsumed {
            items: vec![QueueConsumedItem {
                id: QueueItemId::new(),
                message_id: None,
                text: TEXT.to_owned(),
                images: vec![image()],
            }],
        }
    }

    fn task_card() -> TaskCard {
        serde_json::from_value(json!({
            "task_id": TASK_ID, "invocation_id": "i", "call_id": "c", "root_call_id": "c",
            "label": "build", "state": "running", "background": true, "mode": "build",
            "generation": 0, "created_at": 0, "updated_at": 0,
        }))
        .expect("a task card reads")
    }

    fn routed_provider_account() -> RoutedProviderAccount {
        serde_json::from_value(json!({
            "provider": PROVIDER, "name": "work", "billing": "subscription", "mode": "auto",
            "tier": "healthy", "pool_size": 2,
        }))
        .expect("a routed provider account reads")
    }

    fn permission_request() -> PermissionRequest {
        PermissionRequest::from_legacy(
            REQUEST_ID.to_owned(),
            ToolKey::native(TOOL_NAME),
            vec![TEXT.to_owned()],
            json!({ "command": TEXT }),
            Path::new("/tmp"),
            false,
        )
    }

    fn resolved(source_request_id: &str) -> AgentEvent {
        AgentEvent::PermissionRequestResolved {
            request_id: REQUEST_ID.to_owned(),
            source_request_id: source_request_id.to_owned(),
            by: None,
        }
    }

    fn live_buffer() -> Arc<SharedBuf> {
        let buffer = Arc::new(SharedBuf::new());
        buffer.append(line(TEXT));
        buffer
    }

    fn snapshot() -> BufferSnapshot {
        BufferSnapshot::from_arc(Arc::new(vec![line(TEXT)]))
    }

    fn goal_result() -> GoalResult {
        GoalResult {
            goal: 1,
            set_at_ms: 2,
            condition: Arc::from(TEXT),
            verdict: GoalVerdict::Met,
            reason: Arc::from(TEXT),
            evaluations: 3,
            duration: Duration::from_millis(DURATION_MS),
            usage: usage(),
            cost: Some(COST),
            subscription_cost: None,
        }
    }

    fn cache_warm_episode() -> CacheWarmEpisode {
        CacheWarmEpisode {
            session_id: TASK_ID.to_owned(),
            agent: TEXT.to_owned(),
            kind: EpisodeKind::Shadow,
            mode: TEXT.to_owned(),
            provider: PROVIDER.to_owned(),
            provider_account: TEXT.to_owned(),
            model: MODEL.to_owned(),
            cwd: TEXT.to_owned(),
            started_at: 1,
            ended_at: 2,
            gap_ms: Some(3),
            boundary: Some(Boundary::NewRun),
            prompt_tokens: 4,
            warms: 5,
            input_tokens: 6,
            cache_read: 7,
            cache_creation: 8,
            warm_cost: COST,
            subscription: true,
            outcome: EpisodeOutcome::Saved,
            next_cache_read: None,
            saved_tokens: 9,
            saved_cost: COST,
            stop_reason: TEXT.to_owned(),
        }
    }

    fn aside_step(step: AsideStepKind) -> AgentEvent {
        AgentEvent::AsideStep(AsideStep {
            aside_id: 1,
            thread_id: 2,
            task_id: Some(TASK_ID.to_owned()),
            clarifying: false,
            step,
        })
    }

    /// One event of every variant.
    pub(crate) fn samples() -> Vec<AgentEvent> {
        vec![
            AgentEvent::UserExchangeAdmitted {
                group_id: MessageId::generate(),
            },
            AgentEvent::ChildUserMessage {
                id: MessageId::generate(),
                text: TEXT.to_owned(),
            },
            AgentEvent::UserDocumentsStored {
                group_id: MessageId::generate(),
                documents: vec![document()],
            },
            AgentEvent::TaskAdmitted(task_card()),
            AgentEvent::MessageStarted {
                id: MessageId::generate(),
                model: MODEL.to_owned(),
                thinking: Some(TEXT.to_owned()),
            },
            AgentEvent::TextDelta {
                text: TEXT.to_owned(),
            },
            AgentEvent::ThinkingDelta {
                text: TEXT.to_owned(),
            },
            AgentEvent::ThinkingProgress {
                estimated_tokens: Some(1350),
            },
            AgentEvent::ThinkingBoundary,
            AgentEvent::ToolPending {
                id: TOOL_ID.to_owned(),
                name: TOOL_NAME.to_owned(),
            },
            AgentEvent::ToolInputDelta {
                id: TOOL_ID.to_owned(),
                name: TOOL_NAME.to_owned(),
                delta: TEXT.to_owned(),
                preview: None,
                size: None,
                body: None,
                roster: Some(vec![batch_entry()]),
                todos: None,
                patch: None,
                delegations: Vec::new(),
                complete: true,
            },
            AgentEvent::ToolStart(Box::new(ToolStartEvent {
                id: TOOL_ID.to_owned(),
                tool: Arc::from(TOOL_NAME),
                effect: Default::default(),
                summary: TEXT.to_owned(),
                render_header: Some(snapshot()),
                annotation: None,
                input: None,
                raw_input: Some(json!({ "command": TEXT })),
                output: None,
                early: false,
            })),
            AgentEvent::ToolOutput {
                id: TOOL_ID.to_owned(),
                content: TEXT.to_owned(),
            },
            AgentEvent::ToolDone(Box::new(tool_done(answers()))),
            AgentEvent::BatchProgress(Box::new(BatchProgressEvent {
                id: TOOL_ID.to_owned(),
                index: 0,
                entry: batch_entry(),
            })),
            AgentEvent::CodeProgress(Box::new(CodeProgressEvent {
                id: TOOL_ID.to_owned(),
                index: 0,
                call: CodeCall::default(),
            })),
            AgentEvent::Question(Box::default()),
            AgentEvent::QuestionClosed {
                request_id: REQUEST_ID.to_owned(),
            },
            AgentEvent::QuestionResolved {
                request_id: REQUEST_ID.to_owned(),
                by: Answerer::Autopilot,
            },
            AgentEvent::GoalEvaluating { evaluation: 1 },
            AgentEvent::GoalEvaluation {
                seq: 1,
                goal: 2,
                started_at_ms: 3,
                at_ms: 4,
                verdict: GoalVerdict::NotMet,
                reason: TEXT.to_owned(),
                evaluation: 5,
                applied: true,
                outcome: GoalEvaluationOutcome::Applied,
                usage: usage(),
                cost: Some(COST),
                billing: Billing::Api,
                model: MODEL.to_owned(),
                provider_account: Some(TEXT.to_owned()),
            },
            AgentEvent::GoalFinished {
                result: goal_result(),
                autopilot_owned: true,
            },
            AgentEvent::GoalDeferred {
                active_background_tasks: 2,
            },
            AgentEvent::GoalLoopCap {
                evaluations: 1,
                continuations: 2,
                limit: 3,
                autopilot_owned: false,
            },
            AgentEvent::GoalStalled {
                evaluations: 1,
                turns: 2,
                autopilot_owned: false,
            },
            AgentEvent::GoalWaiting {
                evaluations: 1,
                attempt: 2,
                limit: 3,
                delay_ms: 4,
            },
            AgentEvent::GoalTurnLimit { evaluations: 1 },
            AgentEvent::GoalSkipped {
                seq: 1,
                goal: 2,
                evaluation: 3,
                probability: COST,
                at_ms: 4,
            },
            AgentEvent::GoalEvaluationFailed {
                seq: 1,
                goal: 2,
                started_at_ms: 3,
                at_ms: 4,
                evaluation: 5,
                message: TEXT.to_owned(),
                applied: false,
                usage: usage(),
                cost: None,
                billing: Billing::Api,
                model: MODEL.to_owned(),
                provider_account: None,
            },
            AgentEvent::GoalClearedAfterError {
                condition: TEXT.to_owned(),
                message: TEXT.to_owned(),
                autopilot_owned: true,
            },
            AgentEvent::Autopilot(AutopilotEvent::Ended {
                reason: caudra_storage::autopilot::AutopilotEnd::GoalMet,
                engagement: 1,
                spend: EngagementSpend::default(),
            }),
            AgentEvent::Decision(Box::new(DecisionNote {
                feature: DecisionFeature::ContentScreening,
                mode: FeatureMode::Enforce,
                outcome: NoteOutcome::Acted,
                summary: TEXT.to_owned(),
                details: vec![TEXT.to_owned()],
                anchor: NoteAnchor::History(3),
                screening: None,
            })),
            AgentEvent::DecisionPending(Box::new(pending_decision())),
            AgentEvent::DecisionSettled(Box::new(pending_decision())),
            AgentEvent::TurnComplete(Box::new(turn_complete())),
            model_usage(LedgerPurpose::Title),
            AgentEvent::CacheWarmEpisode(Box::new(cache_warm_episode())),
            AgentEvent::CacheHitSamples(vec![HitSamples {
                provider: PROVIDER.to_owned(),
                model: MODEL.to_owned(),
                boundary: Boundary::WithinRun,
                pairs: 2,
                hits: 1,
            }]),
            AgentEvent::TokenCalibration(StoredCalibration {
                provider: PROVIDER.to_owned(),
                model: MODEL.to_owned(),
                ratio: COST,
                weight: COST,
                samples: 3,
                updated_at: 4,
            }),
            AgentEvent::Learned(Box::default()),
            AgentEvent::LearnerActivity(Box::new(LearnerActivity {
                run_id: 1,
                step: LearnerStep::Event(Box::new(AgentEvent::TextDelta {
                    text: TEXT.to_owned(),
                })),
            })),
            AgentEvent::ToolResultsSubmitted {
                message: Box::new(Message::default()),
            },
            queue_item_consumed(),
            queue_batch_consumed(),
            AgentEvent::QueueItemRemoved {
                id: QueueItemId::new(),
                message_id: None,
                failure: None,
            },
            AgentEvent::QueueChanged { revision: 2 },
            AgentEvent::QueueCompactStarted {
                id: QueueItemId::new(),
                message_id: MessageId::generate(),
            },
            AgentEvent::QueueCompactFinished {
                id: QueueItemId::new(),
                message_id: MessageId::generate(),
                outcome: CompactOutcome::Failed {
                    reason: TEXT.to_owned(),
                },
            },
            task_guidance(GuidanceOrigin::Agent),
            AgentEvent::QueueDrained,
            AgentEvent::Done {
                usage: usage(),
                num_turns: 2,
                reason: DoneReason::MaxTurns,
            },
            AgentEvent::Compacting,
            AgentEvent::CompactionDone {
                rewrite_generation: REWRITE_GENERATION,
            },
            AgentEvent::MemoryChanged,
            AgentEvent::SessionTitle {
                title: Some(TEXT.to_owned()),
                usage: usage(),
                cost: None,
                billing: Billing::Api,
                model: MODEL.to_owned(),
                provider: PROVIDER.to_owned(),
                provider_account: Some(TEXT.to_owned()),
            },
            AgentEvent::Retry {
                attempt: 1,
                message: TEXT.to_owned(),
                delay_ms: 2,
            },
            AgentEvent::ProviderAccountRouted {
                provider_account: routed_provider_account(),
                switch: None,
            },
            AgentEvent::ProviderAccountExhausted(Box::new(
                serde_json::from_value(json!({
                    "provider": PROVIDER, "account": "work", "mode": "pinned", "alternatives": [],
                }))
                .expect("an exhaustion reads"),
            )),
            AgentEvent::SettingsChanged {
                model: MODEL.to_owned(),
                thinking: None,
            },
            AgentEvent::SessionState(Box::new(SessionStateChange::Title {
                title: TEXT.to_owned(),
            })),
            AgentEvent::Hook(Box::new(HookEvent::SaveSession)),
            AgentEvent::ModelRerouted(Box::new(
                serde_json::from_value(json!({
                    "from": MODEL, "to": MODEL, "reason": { "reason": "home" }, "cached_tokens": 3,
                }))
                .expect("a reroute reads"),
            )),
            AgentEvent::Error {
                message: TEXT.to_owned(),
            },
            AgentEvent::PermissionRequest(Box::new(permission_request())),
            AgentEvent::PermissionRequestUpdated(Box::new(permission_request())),
            resolved(REQUEST_ID),
            AgentEvent::StreamReset,
            AgentEvent::ToolAdopted {
                id: TOOL_ID.to_owned(),
                revised: true,
            },
            AgentEvent::ToolAbandoned {
                id: TOOL_ID.to_owned(),
                reason: AbandonReason::StreamReset,
                finished: false,
            },
            AgentEvent::AuthRequired {
                request_id: REQUEST_ID.to_owned(),
                refused: Some(Box::new(RefusedProviderAccount {
                    provider: TEXT.to_owned(),
                    name: TEXT.to_owned(),
                    hub_name: Some(TEXT.to_owned()),
                    renewable: true,
                })),
            },
            AgentEvent::AuthRestored,
            AgentEvent::Aside(Box::new(AsideEvent {
                aside_id: 1,
                thread_id: 2,
                task_id: None,
                controller: Some(Controller {
                    id: ControllerId::generate(),
                    label: TEXT.to_owned(),
                }),
                clarifying: true,
                change: AsideChange::Started {
                    question: QUESTION.to_owned(),
                },
            })),
            aside_step(AsideStepKind::Opened {
                mark: ConversationMark::kept(3),
                model: MODEL.to_owned(),
                rebased: true,
            }),
            AgentEvent::Nudge {
                attempt: 1,
                limit: 2,
            },
            AgentEvent::Injected {
                text: TEXT.to_owned(),
                message_id: Some(MessageId::generate()),
                task_event: None,
                peer_event: None,
                hook_event: None,
                autopilot_event: None,
            },
            AgentEvent::Unrecorded {
                gap: UnrecordedCall {
                    at: ItemId::generate(),
                    call_id: TOOL_ID.to_owned(),
                    reason: TEXT.to_owned(),
                },
                notice: true,
            },
            AgentEvent::SubagentProgress {
                progress: SubagentProgress {
                    activity: SubagentActivity::Tool {
                        name: Arc::from(TOOL_NAME),
                        summary: TEXT.to_owned(),
                        call_id: Some(TOOL_ID.to_owned()),
                        stage: None,
                        children: Vec::new(),
                    },
                    tools: 1,
                    elapsed: Duration::from_millis(DURATION_MS),
                },
            },
            AgentEvent::SubagentFinished {
                end: SubagentEnd::Failed {
                    error: TEXT.to_owned(),
                    partial: None,
                },
            },
            AgentEvent::SubagentHistory {
                task_id: TASK_ID.to_owned(),
                parent_tool_use_id: TOOL_ID.to_owned(),
                root_tool_use_id: TOOL_ID.to_owned(),
                name: TEXT.to_owned(),
                model: MODEL.to_owned(),
                messages: vec![Message::default()],
                spec: Some(serde_json::from_value(json!({})).expect("a default spec reads")),
            },
            AgentEvent::ToolSnapshot {
                id: TOOL_ID.to_owned(),
                snapshot: snapshot(),
                theme_gen: Some(1),
            },
            AgentEvent::ToolHeaderSnapshot {
                id: TOOL_ID.to_owned(),
                snapshot: snapshot(),
                theme_gen: None,
            },
            AgentEvent::LiveToolBuf {
                id: TOOL_ID.to_owned(),
                body: live_buffer(),
            },
            AgentEvent::ToolAnnotation {
                id: TOOL_ID.to_owned(),
                annotation: TEXT.to_owned(),
            },
            AgentEvent::PromptProgress {
                processed: 1,
                total: 2,
                cache: 0,
            },
            AgentEvent::RequestWait {
                wait: Some(Box::new(RequestWait {
                    provider: PROVIDER.to_owned(),
                    model: MODEL.to_owned(),
                    accepted: true,
                    elapsed_ms: 1,
                    slow_after_ms: 2,
                })),
            },
            AgentEvent::ProviderStall(Some(Box::new(ProviderStall {
                provider: PROVIDER.to_owned(),
                model: MODEL.to_owned(),
                cause: StallCause::Spent,
                message: TEXT.to_owned(),
                until_ms: Some(1),
            }))),
            AgentEvent::CommissionSpan(Box::new(CommissionSpan {
                anchor: ItemId::generate(),
                commission: CommissionId::generate(),
                attempt: 1,
                kind: SpanKind::Claim,
                at_ms: 2,
            })),
        ]
    }

    #[test]
    fn every_event_variant_round_trips() {
        let tags: BTreeSet<String> = samples()
            .into_iter()
            .map(|event| {
                let sent = wire_json(&envelope(event));
                sent["envelope"]["event"]["type"]
                    .as_str()
                    .expect("every event is tagged")
                    .to_owned()
            })
            .collect();
        let known: BTreeSet<String> = WireEvent::VARIANTS
            .iter()
            .map(|v| (*v).to_owned())
            .collect();
        assert_eq!(tags, known);
    }

    fn task_envelope() -> Envelope {
        Envelope {
            event: AgentEvent::TextDelta {
                text: TEXT.to_owned(),
            },
            subagent: Some(SubagentInfo {
                parent_tool_use_id: TOOL_ID.to_owned(),
                task_id: TASK_ID.to_owned(),
                name: TEXT.to_owned(),
                prompt: None,
                model: Some(MODEL.to_owned()),
                thinking: None,
                fast: true,
                steer_tx: None,
                control: None,
            }),
            run_id: RUN_ID,
            task: Some(Arc::new(TaskProvenance {
                session_id: SessionId::generate(),
                task_id: TASK_ID.to_owned(),
                invocation_id: TEXT.to_owned(),
            })),
        }
    }

    fn reversed(envelope: &Envelope) -> Envelope {
        Envelope::from_wire(WireEnvelope::from(envelope)).expect("a projected envelope reverses")
    }

    #[test]
    fn a_known_usage_purpose_needs_no_second_name() {
        let sent = wire_json(&envelope(model_usage(LedgerPurpose::Title)));
        assert!(
            sent["envelope"]["event"]["body"]
                .get("exact_purpose")
                .is_none()
        );
    }

    #[test_case(LedgerPurpose::Embedding, LedgerPurpose::Decision ; "embedding")]
    #[test_case(LedgerPurpose::Structured, LedgerPurpose::Extract ; "structured")]
    fn a_new_usage_purpose_round_trips_alongside_its_fallback(
        purpose: LedgerPurpose,
        fallback: LedgerPurpose,
    ) {
        let mut sent = wire_json(&envelope(model_usage(purpose)));
        let event = &mut sent["envelope"]["event"];
        let read = |event: &Value| {
            let wire = serde_json::from_value(event.clone()).unwrap();
            let AgentEvent::ModelUsage { purpose, .. } = AgentEvent::from_wire(wire).unwrap()
            else {
                panic!("expected model usage");
            };
            purpose
        };
        assert_eq!(event["body"]["purpose"], fallback.storage_name());
        assert_eq!(read(event), purpose);
        assert_eq!(event["body"]["exact_purpose"], purpose.storage_name());
        event["body"]["exact_purpose"] = json!("future_purpose");
        assert_eq!(read(event), fallback);
    }

    #[test]
    fn every_event_variant_reverses_to_what_was_projected() {
        for event in samples() {
            let sent = envelope(event);
            assert_eq!(wire_json(&reversed(&sent)), wire_json(&sent));
        }
    }

    #[test]
    fn a_reversed_task_envelope_keeps_its_task_without_its_handles() {
        let sent = task_envelope();
        let back = reversed(&sent);
        assert_eq!(wire_json(&back), wire_json(&sent));
        let subagent = back.subagent.expect("the task survives the reverse");
        assert!(subagent.steer_tx.is_none());
        assert!(subagent.control.is_none());
    }

    fn held<T>() -> WireLarge<T> {
        WireLarge::Reference(WireValueRef {
            id: HELD_VALUE_ID,
            length: MODEL_OUTPUT.len(),
        })
    }

    /// Every large value an event can carry fails the reverse while the front end holds only
    /// its reference.
    #[test]
    fn an_unread_reference_fails_the_reverse() {
        let mut unread = 0;
        for event in samples() {
            let mut wire = WireEnvelope::from(&envelope(event));
            match &mut wire.event {
                WireEvent::ToolDone(done) => done.model_output = Some(held()),
                WireEvent::ToolOutput { content, .. } => *content = held(),
                WireEvent::SubagentHistory { messages, .. } => *messages = held(),
                _ => continue,
            }
            assert!(matches!(
                Envelope::from_wire(wire),
                Err(NativeError::Unread { id: HELD_VALUE_ID })
            ));
            unread += 1;
        }
        assert_eq!(unread, LARGE_EVENT_KINDS);
    }

    #[test]
    fn every_tool_done_field_survives_the_reverse() {
        let sent = envelope(AgentEvent::ToolDone(Box::new(ToolDoneEvent {
            is_error: true,
            annotation: Some(TEXT.to_owned()),
            written_path: Some(TEXT.to_owned()),
            written_paths: vec![TEXT.to_owned()],
            ..tool_done(answers())
        })));
        assert_eq!(wire_json(&reversed(&sent)), wire_json(&sent));
    }

    #[test]
    fn an_envelope_carries_its_task() {
        let sent = wire_json(&task_envelope());
        assert_eq!(sent["envelope"]["subagent"]["task_id"], TASK_ID);
        assert_eq!(sent["envelope"]["subagent"]["fast"], true);
        assert_eq!(sent["envelope"]["task"]["task_id"], TASK_ID);
        assert_eq!(sent["envelope"]["run_id"], RUN_ID);
    }

    /// Each field the event's own serde form skips is on the wire.
    #[test_case(queue_item_consumed(), "/images/0/media_type", json!("image/png") ; "queue_item_images")]
    #[test_case(queue_batch_consumed(), "/items/0/images/0/media_type", json!("image/png") ; "queue_batch_images")]
    #[test_case(AgentEvent::CompactionDone { rewrite_generation: REWRITE_GENERATION }, "/rewrite_generation", json!(REWRITE_GENERATION) ; "compaction_rewrite_generation")]
    #[test_case(AgentEvent::ToolDone(Box::new(tool_done(answers()))), "/output/Answers/answers/0/question", json!(QUESTION) ; "answer_question")]
    #[test_case(AgentEvent::ToolDone(Box::new(tool_done(answers()))), "/output/Answers/answers/0/options/0/label", json!(OPTION_LABEL) ; "answer_options")]
    #[test_case(AgentEvent::ToolDone(Box::new(tool_done(answers()))), "/output_limits/max_bytes", json!(MAX_BYTES) ; "tool_done_output_limits")]
    #[test_case(AgentEvent::ToolDone(Box::new(tool_done(answers()))), "/model_suffix", json!(MODEL_SUFFIX) ; "tool_done_model_suffix")]
    #[test_case(AgentEvent::ToolDone(Box::new(tool_done(answers()))), "/model_output", json!(MODEL_OUTPUT) ; "tool_done_model_output")]
    #[test_case(AgentEvent::ToolDone(Box::new(tool_done(answers()))), "/model_output_from_ref", json!(true) ; "tool_done_model_output_from_ref")]
    #[test_case(AgentEvent::ToolDone(Box::new(tool_done(answers()))), "/documents/0/url", json!(DOCUMENT_URL) ; "tool_done_documents")]
    #[test_case(AgentEvent::ToolDone(Box::new(tool_done(answers()))), "/accounting/model_tokens", json!(MODEL_TOKENS) ; "tool_done_accounting")]
    #[test_case(AgentEvent::ToolDone(Box::new(tool_done(answers()))), "/accounting/result_tokens", json!(RESULT_TOKENS) ; "tool_done_result_tokens")]
    #[test_case(AgentEvent::BatchProgress(Box::new(BatchProgressEvent { id: TOOL_ID.to_owned(), index: 0, entry: batch_entry() })), "/entry/refused", json!(true) ; "batch_entry_refused")]
    #[test_case(AgentEvent::BatchProgress(Box::new(BatchProgressEvent { id: TOOL_ID.to_owned(), index: 0, entry: batch_entry() })), "/entry/accounting/outcome", json!("denied") ; "batch_entry_accounting")]
    #[test_case(AgentEvent::ToolDone(Box::new(tool_done(ToolOutput::Batch { entries: vec![batch_entry()], text: TEXT.to_owned() }))), "/output/Batch/entries/0/refused", json!(true) ; "nested_batch_entry_refused")]
    #[test_case(AgentEvent::TurnComplete(Box::new(turn_complete())), "/purpose", json!("btw") ; "turn_purpose")]
    #[test_case(AgentEvent::TurnComplete(Box::new(turn_complete())), "/interrupted", json!(true) ; "turn_interrupted")]
    #[test_case(AgentEvent::TurnComplete(Box::new(turn_complete())), "/cost", json!(COST) ; "turn_cost")]
    #[test_case(AgentEvent::TurnComplete(Box::new(turn_complete())), "/billing", json!("subscription") ; "turn_billing")]
    #[test_case(AgentEvent::TurnComplete(Box::new(turn_complete())), "/message/is_compaction_summary", json!(true) ; "turn_message_compaction_summary")]
    #[test_case(task_guidance(GuidanceOrigin::Agent), "/origin", json!("agent") ; "guidance_origin_agent")]
    #[test_case(task_guidance(GuidanceOrigin::User), "/origin", json!("user") ; "guidance_origin_user")]
    #[test_case(AgentEvent::DecisionPending(Box::new(pending_decision())), "/cause", json!(DECISION_CAUSE) ; "decision_cause")]
    fn a_field_kept_off_the_event_serde_is_on_the_wire(
        event: AgentEvent,
        pointer: &str,
        expected: Value,
    ) {
        let sent = wire_json(&envelope(event));
        let body = &sent["envelope"]["event"]["body"];
        assert_eq!(body.pointer(pointer), Some(&expected), "{body}");
    }

    #[test_case(true, Some(json!(true)) ; "a_replacement")]
    #[test_case(false, None ; "guidance")]
    fn a_consumed_replacement_says_so(replaced: bool, sent_as: Option<Value>) {
        let sent = envelope(AgentEvent::QueueItemConsumed {
            id: QueueItemId::new(),
            message_id: None,
            text: TEXT.to_owned(),
            images: Vec::new(),
            replaced,
        });

        let body = &wire_json(&sent)["envelope"]["event"]["body"];

        assert_eq!(body.get("replaced"), sent_as.as_ref(), "{body}");
        assert!(matches!(
            reversed(&sent).event,
            AgentEvent::QueueItemConsumed { replaced: read, .. } if read == replaced
        ));
    }

    #[test_case(None, None ; "a_withdrawal_leaves_it_out")]
    #[test_case(Some(STOP_FAILURE), Some(json!(STOP_FAILURE)) ; "a_failed_start_names_why")]
    fn a_removal_carries_its_failure_only_when_it_has_one(
        failure: Option<&str>,
        sent_as: Option<Value>,
    ) {
        let sent = wire_json(&envelope(AgentEvent::QueueItemRemoved {
            id: QueueItemId::new(),
            message_id: None,
            failure: failure.map(str::to_owned),
        }));
        let body = &sent["envelope"]["event"]["body"];
        assert_eq!(body.get("failure"), sent_as.as_ref(), "{body}");
    }

    #[test_case(AbandonReason::StreamReset, "stream_reset" ; "a_reset_response")]
    #[test_case(AbandonReason::NotClaimed, "not_claimed" ; "an_unclaimed_call")]
    #[test_case(AbandonReason::TurnEnded, "stream_reset" ; "an_ended_turn_as_v1_sent_it")]
    #[test_case(AbandonReason::Other, "stream_reset" ; "a_reason_from_a_newer_build")]
    fn an_abandonment_names_a_reason_v1_readers_know(reason: AbandonReason, sent_as: &str) {
        let sent = wire_json(&envelope(AgentEvent::ToolAbandoned {
            id: TOOL_ID.to_owned(),
            reason,
            finished: true,
        }));
        assert_eq!(sent["envelope"]["event"]["body"]["reason"], json!(sent_as));
    }

    /// R-CSMALL: a copy reads an abandoned call's own reason, which a v1 reader reads as a
    /// reset.
    #[test_case(AbandonReason::StreamReset, None ; "a_reset_response")]
    #[test_case(AbandonReason::NotClaimed, None ; "an_unclaimed_call")]
    #[test_case(AbandonReason::TurnEnded, Some("turn_ended") ; "an_ended_turn")]
    #[test_case(AbandonReason::Other, Some("other") ; "a_reason_from_a_newer_build")]
    fn a_copy_reads_the_reason_a_call_was_abandoned(
        reason: AbandonReason,
        cause_sent: Option<&str>,
    ) {
        let sent = wire_json(&envelope(AgentEvent::ToolAbandoned {
            id: TOOL_ID.to_owned(),
            reason,
            finished: true,
        }));
        assert_eq!(
            sent["envelope"]["event"]["body"]["cause"],
            json!(cause_sent)
        );
        let wire: WireEnvelope =
            serde_json::from_value(sent["envelope"].clone()).expect("a sent envelope reads");

        let read = Envelope::from_wire(wire).expect("a read envelope reverses");

        assert!(
            matches!(read.event, AgentEvent::ToolAbandoned { reason: taken, .. } if taken == reason),
            "{:?}",
            read.event
        );
    }

    #[test_case(true ; "stalled")]
    #[test_case(false ; "recovered")]
    fn a_nested_stall_uses_a_tag_preview_three_reads(stalled: bool) {
        let stall = stalled.then(|| {
            Box::new(ProviderStall {
                provider: PROVIDER.to_owned(),
                model: MODEL.to_owned(),
                cause: StallCause::Spent,
                message: TEXT.to_owned(),
                until_ms: None,
            })
        });
        let nested = || Box::new(AgentEvent::ProviderStall(stall.clone()));
        for event in [
            aside_step(AsideStepKind::Event(nested())),
            AgentEvent::LearnerActivity(Box::new(LearnerActivity {
                run_id: 1,
                step: LearnerStep::Event(nested()),
            })),
        ] {
            let sent = wire_json(&envelope(event));
            let nested = &sent["envelope"]["event"]["body"]["step"]["Event"];
            assert_eq!(nested["type"], "request_wait");
            let wire = serde_json::from_value(nested.clone()).unwrap();
            let read = AgentEvent::from_wire(wire).unwrap();
            assert!(matches!(read, AgentEvent::ProviderStall(value) if value == stall));
        }
    }

    #[test]
    fn a_learner_step_carries_its_whole_event() {
        let sent = wire_json(&envelope(AgentEvent::LearnerActivity(Box::new(
            LearnerActivity {
                run_id: 1,
                step: LearnerStep::Event(Box::new(task_guidance(GuidanceOrigin::Agent))),
            },
        ))));
        let nested = &sent["envelope"]["event"]["body"]["step"]["Event"];
        assert_eq!(nested["type"], "task_guidance_queued");
        assert_eq!(nested["body"]["origin"], "agent");
    }

    #[test]
    fn a_side_step_carries_a_live_buffer_as_a_wire_buffer() {
        let buffer = live_buffer();
        let sent = wire_json(&envelope(aside_step(AsideStepKind::Event(Box::new(
            AgentEvent::LiveToolBuf {
                id: TOOL_ID.to_owned(),
                body: Arc::clone(&buffer),
            },
        )))));
        let nested = &sent["envelope"]["event"]["body"]["step"]["Event"];
        assert_eq!(nested["type"], "live_tool_buf");
        assert_eq!(nested["body"]["buffer"]["buffer_id"], buffer.id());
        assert_eq!(
            nested["body"]["buffer"]["revision"],
            buffer.state().revision
        );
        assert_eq!(
            nested["body"]["buffer"]["lines"][0]["spans"][0]["text"],
            TEXT
        );
    }

    /// A withdrawn side-question approval resolves twice, and the wire keeps
    /// both: the withdrawal's own pair (`aside/session.rs` `withdraw`) names
    /// the request as its source, and the broker's release
    /// (`PendingRegistration::drop`) names none.
    #[test]
    fn a_withdrawn_approval_resolves_twice_on_the_wire() {
        let withdrawn = [
            resolved(REQUEST_ID),
            aside_step(AsideStepKind::Event(Box::new(resolved(REQUEST_ID)))),
            resolved(""),
        ];
        let sources: Vec<Value> = withdrawn
            .into_iter()
            .map(|event| wire_json(&envelope(event))["envelope"]["event"].clone())
            .filter(|event| event["type"] == "permission_request_resolved")
            .map(|event| {
                assert_eq!(event["body"]["request_id"], REQUEST_ID);
                event["body"]["source_request_id"].clone()
            })
            .collect();
        assert_eq!(sources, [json!(REQUEST_ID), json!("")]);
    }

    #[test]
    fn optional_events_preserve_older_frontends() {
        let optional: BTreeMap<String, bool> = samples()
            .iter()
            .map(|event| {
                let wire = event.project();
                let tag = serde_json::to_value(&wire).expect("serializes")["type"]
                    .as_str()
                    .expect("tagged")
                    .to_owned();
                (tag, wire.is_optional())
            })
            .filter(|(_, optional)| *optional)
            .collect();
        assert_eq!(
            optional.into_keys().collect::<Vec<_>>(),
            [
                "cache_hit_samples",
                "cache_warm_episode",
                "child_user_message",
                "commission_span",
                "prompt_progress",
                "provider_stall",
                "queue_changed",
                "request_wait",
                "thinking_progress",
                "token_calibration",
                "tool_abandoned",
                "tool_adopted",
            ]
        );
    }
}
