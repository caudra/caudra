//! [`Project`] turns an in-process value into its owned wire form.
//!
//! The types [`carried!`] lists ride the wire in their own serde form: each
//! reads back from it and skips no field a front end draws from. Any other
//! type needs a `Wire*` mirror.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use caudra_automation::event::WorkOutcome;
use caudra_automation::snapshot::AutomationEvent;
use caudra_config::InboundPolicy;
use caudra_config::decisions::FeatureMode;
use caudra_providers::accounts::{AccountExhaustion, AccountSwitch, Reroute, RoutedAccount};
use caudra_providers::{
    AutomationEventOrigin, AutopilotOrigin, Billing, DocumentSource, HistoryItem, ImageSource,
    MessageKind, PeerAudience, PeerMessageOrigin, PeerScreening, ReasoningSource,
    ResponsesReasoning, Role, StandingReminderKind, SteeringOrigin, TaskEventOrigin, TokenUsage,
    WorkflowEventOrigin,
};
use caudra_storage::autopilot::{AutopilotEnd, DecisionOutcome, DecisionPayload};
use caudra_storage::background::{JobKind, JobOwner};
use caudra_storage::commission_spans::CommissionSpan;
use caudra_storage::goal_log::GoalEvaluationOutcome;
use caudra_storage::id::{Id, IdKind};
use caudra_storage::sessions::{
    PendingConversationRevert, PermissionMode, StoredPeerControls, StoredSubagentTaskSpec,
    StoredTokenUsage, UnrecordedCall,
};
use caudra_storage::shell_history::ShellExecutionRecord;
use caudra_storage::tool_ledger::ToolOutcome;
use caudra_storage::tool_outputs::ToolOutputRef;
use caudra_workflow::{WorkflowEvent, WorkflowState};
use caudra_workspace::PlanRef;
use serde_json::Value;

use super::frame::NativeError;
use super::unproject::FromWire;
use crate::agent::GoalVerdict;
use crate::code::output::{CodeCallStatus, CodeOutcome};
use crate::editable_queue::QueueItemId;
use crate::learning::LearnedNotice;
use crate::mcp::output::{McpHelper, McpInteraction};
use crate::peers::{AssignedWork, HistoryVersion, PeerInfo, PeerSummary};
use crate::permissions::PermissionRequest;
use crate::tools::native::plan::PlanWriteResult;
use crate::tools::{ToolEffect, ToolFailure};
use crate::types::{
    AbandonReason, Answerer, BatchToolStatus, PatchedFile, Provenance, QuestionEvent,
    QuestionOption, SnapshotSpan, TaskCard, TaskProvenance, TodoItem, ToolInput,
    WorkflowProvenance,
};

pub trait Project {
    type Wire;

    fn project(&self) -> Self::Wire;
}

impl<T: Project> Project for Vec<T> {
    type Wire = Vec<T::Wire>;

    fn project(&self) -> Self::Wire {
        self.iter().map(Project::project).collect()
    }
}

impl<T: Project> Project for Option<T> {
    type Wire = Option<T::Wire>;

    fn project(&self) -> Self::Wire {
        self.as_ref().map(Project::project)
    }
}

impl<T: Project> Project for Box<T> {
    type Wire = Box<T::Wire>;

    fn project(&self) -> Self::Wire {
        Box::new(self.as_ref().project())
    }
}

impl<T: Project> Project for Arc<T> {
    type Wire = T::Wire;

    fn project(&self) -> Self::Wire {
        self.as_ref().project()
    }
}

impl Project for Arc<str> {
    type Wire = String;

    fn project(&self) -> String {
        self.to_string()
    }
}

impl Project for &'static str {
    type Wire = String;

    fn project(&self) -> String {
        (*self).to_owned()
    }
}

impl<V: Project> Project for BTreeMap<String, V> {
    type Wire = BTreeMap<String, V::Wire>;

    fn project(&self) -> Self::Wire {
        self.iter()
            .map(|(key, value)| (key.clone(), value.project()))
            .collect()
    }
}

impl<K: IdKind> Project for Id<K> {
    type Wire = Self;

    fn project(&self) -> Self {
        *self
    }
}

impl<K: IdKind> FromWire for Id<K> {
    fn from_wire(wire: Self) -> Result<Self, NativeError> {
        Ok(wire)
    }
}

macro_rules! carried {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl Project for $ty {
                type Wire = Self;

                fn project(&self) -> Self {
                    self.clone()
                }
            }

            impl FromWire for $ty {
                fn from_wire(wire: Self) -> Result<Self, NativeError> {
                    Ok(wire)
                }
            }
        )+
    };
}

carried!(
    bool,
    u8,
    u32,
    u64,
    i64,
    usize,
    Range<usize>,
    f64,
    String,
    PathBuf,
    Duration,
    Value,
    (u8, u8, u8),
);

carried!(
    QueueItemId,
    TokenUsage,
    Billing,
    Answerer,
    QuestionOption,
    GoalVerdict,
    GoalEvaluationOutcome,
    TaskCard,
    TodoItem,
    PatchedFile,
    QuestionEvent,
    PermissionRequest,
    ToolEffect,
    ToolInput,
    ToolOutputRef,
    ToolOutcome,
    ToolFailure,
    BatchToolStatus,
    Provenance,
    AbandonReason,
    SnapshotSpan,
    CodeCallStatus,
    CodeOutcome,
    McpHelper,
    McpInteraction,
    AutomationEvent,
    WorkflowEvent,
    RoutedAccount,
    AccountSwitch,
    AccountExhaustion,
    Reroute,
    LearnedNotice,
    UnrecordedCall,
    StoredSubagentTaskSpec,
    StoredTokenUsage,
    AutopilotEnd,
    DecisionOutcome,
    DecisionPayload,
    FeatureMode,
    PermissionMode,
    PlanRef,
    PlanWriteResult,
    TaskProvenance,
    WorkflowProvenance,
    TaskEventOrigin,
    PeerMessageOrigin,
    AutomationEventOrigin,
    AutopilotOrigin,
    WorkflowEventOrigin,
    SteeringOrigin,
    StandingReminderKind,
    ReasoningSource,
    ResponsesReasoning,
    MessageKind,
    Role,
);

carried!(
    CommissionSpan,
    PeerAudience,
    PeerScreening,
    WorkOutcome,
    AssignedWork,
    HistoryVersion,
    PeerSummary,
    PeerInfo,
);

carried!(
    SystemTime,
    HistoryItem,
    JobKind,
    JobOwner,
    ShellExecutionRecord,
    StoredPeerControls,
    InboundPolicy,
    WorkflowState,
    PendingConversationRevert,
);

// A document rides as its stored reference: `data`, the inline bytes its
// serde form skips, is read from the media store by `stored`.
carried!(DocumentSource);

// An image in the store rides as its hash, and one that never reached the
// store rides inline, so its serde form loses nothing.
carried!(ImageSource);
