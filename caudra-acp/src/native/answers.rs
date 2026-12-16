//! What a native host answers, read back as the session's own answer: the reverse of each
//! projection in `rpc.rs`, for a front end whose session runs on another host.

use std::sync::Arc;

use caudra_agent::AgentMode;
use caudra_agent::context::ContextSnapshot;
use caudra_agent::headless::{GuideError, RewindError, TitleError};
use caudra_agent::native::{FromWire, WireContextSnapshot};
use caudra_agent::session::ModelSlot;
use caudra_agent::session::anchor::AnchorError;
use caudra_agent::session::changes::{ConversationMove, RestoreReport};
use caudra_agent::session::control::{
    AsideAdmission, AsideRefusal, CancelOutcome, ContinuationOutcome, ControlError, GoalAdmission,
    ModeSelected, QueueAdmission, QueueDraft, QueueOutcome, QueueReceipt, QueueRefusal,
    QueueRemoval, QueueWithdrawal, RestoreMode, RestoreOutcome, RestoreRefusal, Restored,
    SessionModel, TaskGuideReceipt, TaskGuideState, TaskSwitched, UnsupportedControl,
};
use caudra_agent::session::query::{QueryAnswer, Revisioned};
use caudra_agent::session::snapshot::SelectedMode;
use caudra_agent::session_fork::BeforePrompt;
use caudra_providers::ThinkingConfig;
use caudra_providers::model::Model;
use caudra_storage::thinking::StoredThinking;
use strum::IntoEnumIterator;

use super::rpc::{
    WireAsideAdmission, WireAsideRefusal, WireBeforePrompt, WireCancelOutcome, WireControlError,
    WireConversationMove, WireDraft, WireGoalAdmission, WireInvalid, WireOutcome, WireQueryAnswer,
    WireQueueOutcome, WireQueueRefusal, WireQueueRemoval, WireRestoreMode, WireRestoreOutcome,
    WireRestoreRefusal, WireRestoreReport, WireRestored, WireSessionModel, WireTaskGuideState,
    WireTaskSwitched,
};

/// Why an answer is refused: the host answered with an outcome its operation never has.
pub const UNEXPECTED_OUTCOME: &str = "The host answered with an outcome this request never has";

/// An outcome the request that `T` answers never has.
pub(super) fn unexpected<T>(outcome: WireOutcome) -> Result<T, ControlError> {
    tracing::warn!(
        ?outcome,
        "a native host answered with an outcome its request never has"
    );
    Err(ControlError::Failed(UNEXPECTED_OUTCOME.into()))
}

impl From<WireControlError> for ControlError {
    fn from(error: WireControlError) -> Self {
        match error {
            WireControlError::Closed => Self::Closed,
            WireControlError::Unsupported { capability } => UnsupportedControl::iter()
                .find(|named| named.to_string() == capability)
                .map_or(Self::Failed(capability), Self::Unsupported),
            WireControlError::Reentrant => Self::Reentrant,
            WireControlError::Busy { session_id } => Self::Busy { session_id },
            WireControlError::BeingRemoved => Self::BeingRemoved,
            WireControlError::StaleTask => Self::StaleTask,
            WireControlError::StaleQueue { expected, actual } => {
                Self::StaleQueue { expected, actual }
            }
            WireControlError::QueueEditing { id } => Self::QueueEditing { id },
            WireControlError::Failed { message } | WireControlError::Refused { message } => {
                Self::Failed(message)
            }
            error @ WireControlError::Duplicate { .. } => Self::Failed(error.to_string()),
            WireControlError::Invalid { error } => error.into(),
        }
    }
}

impl From<WireInvalid> for ControlError {
    fn from(error: WireInvalid) -> Self {
        match error {
            WireInvalid::TitleEnded => Self::Title(TitleError::Ended),
            WireInvalid::TitleUnstored => Self::Title(TitleError::Unstored),
            WireInvalid::TitleTooLong => Self::Title(TitleError::TooLong),
            WireInvalid::GuideEmpty => Self::Guide(GuideError::Empty),
            WireInvalid::GuideTooLarge => Self::Guide(GuideError::TooLarge),
            WireInvalid::GuideUnknownTask { task } => Self::Guide(GuideError::UnknownTask(task)),
            WireInvalid::GuideRefused { message } => Self::Guide(GuideError::Refused(message)),
            WireInvalid::RewindUnknownPrompt { prompt } => {
                Self::Rewind(RewindError::UnknownPrompt(prompt))
            }
            WireInvalid::RewindNoPrompt => Self::Rewind(RewindError::NoPrompt),
            WireInvalid::RewindPromptsWaiting => Self::Rewind(RewindError::PromptsWaiting),
            WireInvalid::RewindBusy => Self::Rewind(RewindError::Busy),
            WireInvalid::RewindEnded => Self::Rewind(RewindError::Ended),
            WireInvalid::RewindUnstored => Self::Rewind(RewindError::Unstored),
            WireInvalid::RewindUnknownAnchor { message } => {
                Self::Rewind(RewindError::UnknownAnchor(AnchorError::Target(message)))
            }
        }
    }
}

/// What a host's answer to a query reads as, a prefix on `shown`'s provider, the front end's own.
pub(super) fn query_answer(
    outcome: WireOutcome,
    shown: &ModelSlot,
) -> Result<Revisioned<QueryAnswer>, ControlError> {
    let WireOutcome::Query { revision, answer } = outcome else {
        return unexpected(outcome);
    };
    let value = match *answer {
        WireQueryAnswer::ToolsPreview { snapshot } => QueryAnswer::ToolsPreview(context(snapshot)?),
        WireQueryAnswer::Context { snapshot } => QueryAnswer::Context(context(snapshot)?),
        WireQueryAnswer::SubagentHistory { history } => QueryAnswer::SubagentHistory(
            history
                .read(revision)
                .map_err(|error| ControlError::Failed(error.to_string()))?,
        ),
        WireQueryAnswer::RequestPrefix { prefix } => {
            QueryAnswer::RequestPrefix(prefix.read(revision, shown))
        }
        WireQueryAnswer::PendingRequest { request } => QueryAnswer::PendingRequest(request),
        answer @ (WireQueryAnswer::TaskHistory { .. }
        | WireQueryAnswer::TaskStatus { .. }
        | WireQueryAnswer::TaskTranscript { .. }
        | WireQueryAnswer::ShellOutput { .. }) => {
            return unexpected(WireOutcome::Query {
                revision,
                answer: Box::new(answer),
            });
        }
    };
    Ok(Revisioned { revision, value })
}

fn context(
    snapshot: Option<WireContextSnapshot>,
) -> Result<Option<Arc<ContextSnapshot>>, ControlError> {
    snapshot
        .map(|snapshot| ContextSnapshot::from_wire(snapshot).map(Arc::new))
        .transpose()
        .map_err(|error| ControlError::Failed(error.to_string()))
}

pub(super) fn thinking_config(thinking: &str) -> Result<ThinkingConfig, ControlError> {
    StoredThinking::parse_setting(thinking)
        .map(Into::into)
        .map_err(|error| ControlError::Failed(error.to_string()))
}

impl TryFrom<WireSessionModel> for SessionModel {
    type Error = ControlError;

    fn try_from(model: WireSessionModel) -> Result<Self, ControlError> {
        let WireSessionModel {
            spec,
            thinking,
            fast,
        } = model;
        Ok(Self {
            model: Model::from_spec(&spec)
                .map_err(|error| ControlError::Failed(error.to_string()))?,
            thinking: thinking_config(&thinking)?,
            fast,
        })
    }
}

impl TryFrom<WireOutcome> for ModeSelected {
    type Error = ControlError;

    fn try_from(outcome: WireOutcome) -> Result<Self, ControlError> {
        let WireOutcome::ModeSelected { mode, model } = outcome else {
            return unexpected(outcome);
        };
        Ok(Self {
            mode: SelectedMode::from_wire(mode)
                .map(AgentMode::from)
                .map_err(|error| ControlError::Failed(error.to_string()))?,
            model: model.try_into()?,
        })
    }
}

impl From<RestoreMode> for WireRestoreMode {
    fn from(mode: RestoreMode) -> Self {
        match mode {
            RestoreMode::Conversation => Self::Conversation,
            RestoreMode::Files => Self::Files,
            RestoreMode::Both => Self::Both,
        }
    }
}

impl From<WireRestored> for Restored {
    fn from(restored: WireRestored) -> Self {
        let WireRestored { outcome, report } = restored;
        Self {
            outcome: outcome.into(),
            report: report.map(Into::into),
        }
    }
}

impl From<WireRestoreOutcome> for RestoreOutcome {
    fn from(outcome: WireRestoreOutcome) -> Self {
        match outcome {
            WireRestoreOutcome::Applied => Self::Applied,
            WireRestoreOutcome::Rewound { before } => Self::Rewound(Box::new(before.into())),
            WireRestoreOutcome::Preview => Self::Preview,
            WireRestoreOutcome::Unchanged => Self::Unchanged,
            WireRestoreOutcome::Refused { refusal } => Self::Refused(refusal.into()),
        }
    }
}

impl From<WireBeforePrompt> for BeforePrompt {
    fn from(before: WireBeforePrompt) -> Self {
        let WireBeforePrompt {
            message,
            head,
            first,
            text,
            images,
            documents,
        } = before;
        Self {
            message,
            head,
            first,
            text,
            images,
            documents,
        }
    }
}

impl From<WireRestoreRefusal> for RestoreRefusal {
    fn from(refusal: WireRestoreRefusal) -> Self {
        match refusal {
            WireRestoreRefusal::Busy => Self::Busy,
            WireRestoreRefusal::Target { detail } => Self::Target(detail),
            WireRestoreRefusal::Files { detail } => Self::Files(detail),
            WireRestoreRefusal::Unsettled { detail } => Self::Unsettled(detail),
            WireRestoreRefusal::History { detail } => Self::History(detail),
        }
    }
}

impl From<WireRestoreReport> for RestoreReport {
    fn from(report: WireRestoreReport) -> Self {
        let WireRestoreReport {
            notice,
            files_moved,
            history_head,
            pending_revert,
            conversation,
        } = report;
        Self {
            notice,
            files_moved,
            history_head,
            pending_revert,
            conversation: conversation.map(Into::into),
        }
    }
}

impl From<WireConversationMove> for ConversationMove {
    fn from(moved: WireConversationMove) -> Self {
        let WireConversationMove {
            head,
            pending,
            draft,
        } = moved;
        Self {
            head,
            pending,
            draft: draft.map(|WireDraft { text, images, .. }| (text, images)),
        }
    }
}

impl From<WireDraft> for QueueDraft {
    fn from(draft: WireDraft) -> Self {
        let WireDraft {
            text,
            images,
            paste_ranges,
        } = draft;
        Self {
            text,
            images,
            paste_ranges,
        }
    }
}

/// A side question the host admitted streams its answer as the session's aside events, which
/// the session's copy hears: no completion comes on the admission itself.
impl From<WireAsideAdmission> for AsideAdmission {
    fn from(admission: WireAsideAdmission) -> Self {
        match admission {
            WireAsideAdmission::Started { run_id } => Self::Started {
                run_id,
                completion: flume::bounded(1).1,
            },
            WireAsideAdmission::Busy => Self::Busy,
            WireAsideAdmission::Unready => Self::Unready,
            WireAsideAdmission::Refused { refusal } => Self::Refused(refusal.into()),
        }
    }
}

impl From<WireAsideRefusal> for AsideRefusal {
    fn from(refusal: WireAsideRefusal) -> Self {
        match refusal {
            WireAsideRefusal::NoConversation => Self::NoConversation,
            WireAsideRefusal::Unreadable { detail } => Self::Unreadable(detail),
            WireAsideRefusal::NothingToCatchUp => Self::NothingToCatchUp,
        }
    }
}

impl From<WireQueueRefusal> for QueueRefusal {
    fn from(refusal: WireQueueRefusal) -> Self {
        match refusal {
            WireQueueRefusal::PlanChoice => Self::PlanChoice,
            WireQueueRefusal::Closed => Self::Closed,
            WireQueueRefusal::Held => Self::Held,
            WireQueueRefusal::Busy => Self::Busy,
            WireQueueRefusal::AdmissionBlocked { reason } => Self::AdmissionBlocked(reason),
        }
    }
}

impl From<WireGoalAdmission> for GoalAdmission {
    fn from(admission: WireGoalAdmission) -> Self {
        match admission {
            WireGoalAdmission::Started { run_id } => Self::Started { run_id },
            WireGoalAdmission::Pending => Self::Pending,
            WireGoalAdmission::Refused { refusal } => Self::Refused(refusal.into()),
        }
    }
}

impl From<WireQueueOutcome> for QueueOutcome {
    fn from(outcome: WireQueueOutcome) -> Self {
        match outcome {
            WireQueueOutcome::Started { id, run_id } => Self::Started { id, run_id },
            WireQueueOutcome::Queued { id, position } => {
                Self::Queued(QueueReceipt { id, position })
            }
            WireQueueOutcome::Steered { id, position } => {
                Self::Steered(QueueReceipt { id, position })
            }
            WireQueueOutcome::Replaced { id, run_id } => Self::Replaced { id, run_id },
            WireQueueOutcome::Refused { refusal } => Self::Refused(refusal.into()),
        }
    }
}

impl TryFrom<WireOutcome> for QueueAdmission {
    type Error = ControlError;

    fn try_from(outcome: WireOutcome) -> Result<Self, ControlError> {
        let WireOutcome::QueueAdmission { outcome, sequence } = outcome else {
            return unexpected(outcome);
        };
        Ok(Self {
            outcome: outcome.into(),
            sequence,
        })
    }
}

impl TryFrom<WireOutcome> for QueueWithdrawal {
    type Error = ControlError;

    fn try_from(outcome: WireOutcome) -> Result<Self, ControlError> {
        let WireOutcome::QueueWithdrawal { revision, removed } = outcome else {
            return unexpected(outcome);
        };
        Ok(Self {
            revision,
            removed: removed.into_iter().map(Into::into).collect(),
        })
    }
}

impl From<WireQueueRemoval> for QueueRemoval {
    fn from(removal: WireQueueRemoval) -> Self {
        let WireQueueRemoval { id, message_id } = removal;
        Self { id, message_id }
    }
}

impl TryFrom<WireOutcome> for TaskGuideReceipt {
    type Error = ControlError;

    fn try_from(outcome: WireOutcome) -> Result<Self, ControlError> {
        let WireOutcome::TaskGuided { task_id, state } = outcome else {
            return unexpected(outcome);
        };
        Ok(Self {
            task_id,
            state: state.into(),
        })
    }
}

/// A continuation the host settled before it answered, so its outcome is already in.
impl From<WireTaskGuideState> for TaskGuideState {
    fn from(state: WireTaskGuideState) -> Self {
        match state {
            WireTaskGuideState::Managed { state } => Self::Managed(state),
            WireTaskGuideState::LiveSubagent => Self::LiveSubagent,
            WireTaskGuideState::Continuing { call_id, admitted } => {
                let (admit, outcome) = ContinuationOutcome::channel();
                let _ = admit.send(admitted.map(|card| *card));
                Self::Continuing { call_id, outcome }
            }
        }
    }
}

impl From<WireTaskSwitched> for TaskSwitched {
    fn from(switched: WireTaskSwitched) -> Self {
        match switched {
            WireTaskSwitched::Live => Self::Live,
            WireTaskSwitched::Retargeted { spec } => Self::Retargeted(*spec),
        }
    }
}

impl From<WireCancelOutcome> for CancelOutcome {
    fn from(outcome: WireCancelOutcome) -> Self {
        match outcome {
            WireCancelOutcome::Cancelled { run_id } => Self::Cancelled { run_id },
            WireCancelOutcome::Stale { current } => Self::Stale { current },
            WireCancelOutcome::NotIssued => Self::NotIssued,
            WireCancelOutcome::Idle => Self::Idle,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use caudra_agent::QueueItemId;
    use caudra_agent::context::{
        ContextInventory, ContextModel, ContextReadiness, ContextReserve, ContextUsage,
        ContextWindow,
    };
    use caudra_agent::native::{
        Project, WireBoundPrefix, WireLarge, WirePrefix, WireShellOutput, WireSubagentHistory,
        WireSubagentRecord, WireTaskPage,
    };
    use caudra_agent::session::query::BoundPrefix;
    use caudra_agent::tools::ToolAudience;
    use caudra_providers::Message;
    use caudra_storage::id::{ItemId, MessageId, SessionId};
    use caudra_storage::sessions::PendingConversationRevert;
    use serde::Serialize;
    use serde_json::{Value, json};
    use strum::VariantNames;
    use test_case::test_case;

    use super::*;
    use crate::native::OperationId;
    use crate::test_support::{OFFLINE_SPEC, SELECTED_SPEC, shown};

    const DETAIL: &str = "the detail the host gave";
    const TASK: &str = "task-1";
    const THINKING: &str = "high";
    const VARIANT_MISSED: &str = "every variant has a sample that reads back";
    const TASK_READ_AS_SESSION: &str = "a task read's answer is no answer of the session's";
    const REVISION: u64 = 7;
    const SYSTEM: &str = "the host's system prompt";
    const UNKNOWN_SPEC: &str = "nowhere/no-such-model";

    /// Whether `samples` hold every variant of `W`, by the tag each serializes under.
    fn variants<W: Serialize + VariantNames>(samples: &[W], tag: &str) -> bool {
        let tagged: BTreeSet<String> = samples
            .iter()
            .map(|sample| match serde_json::to_value(sample).unwrap() {
                Value::String(name) => name,
                value => value[tag].as_str().unwrap().to_owned(),
            })
            .collect();
        tagged == W::VARIANTS.iter().map(|name| (*name).to_owned()).collect()
    }

    /// Reading `samples` back and projecting them again gives what the host sent.
    fn read_back<W, T>(samples: Vec<W>, tag: &str)
    where
        W: Serialize + VariantNames + Clone + PartialEq + std::fmt::Debug + From<T>,
        T: From<W>,
    {
        assert!(variants(&samples, tag), "{VARIANT_MISSED}");
        for sample in samples {
            assert_eq!(W::from(T::from(sample.clone())), sample);
        }
    }

    fn id() -> QueueItemId {
        QueueItemId::new()
    }

    fn before() -> WireBeforePrompt {
        WireBeforePrompt {
            message: MessageId::generate(),
            head: Some(ItemId::generate()),
            first: ItemId::generate(),
            text: DETAIL.into(),
            images: Vec::new(),
            documents: Vec::new(),
        }
    }

    fn pending() -> PendingConversationRevert {
        PendingConversationRevert {
            original_head: Some(ItemId::generate()),
            target_head: None,
            file_status: None,
        }
    }

    fn draft() -> WireDraft {
        WireDraft {
            text: DETAIL.into(),
            images: Vec::new(),
            paste_ranges: Vec::new(),
        }
    }

    fn refusals() -> Vec<WireQueueRefusal> {
        vec![
            WireQueueRefusal::PlanChoice,
            WireQueueRefusal::Closed,
            WireQueueRefusal::Held,
            WireQueueRefusal::Busy,
            WireQueueRefusal::AdmissionBlocked {
                reason: DETAIL.into(),
            },
        ]
    }

    #[test]
    fn each_restore_answer_reads_back_as_the_host_sent_it() {
        read_back::<_, RestoreRefusal>(
            vec![
                WireRestoreRefusal::Busy,
                WireRestoreRefusal::Target {
                    detail: DETAIL.into(),
                },
                WireRestoreRefusal::Files {
                    detail: DETAIL.into(),
                },
                WireRestoreRefusal::Unsettled {
                    detail: DETAIL.into(),
                },
                WireRestoreRefusal::History {
                    detail: DETAIL.into(),
                },
            ],
            "type",
        );
        read_back::<_, RestoreOutcome>(
            vec![
                WireRestoreOutcome::Applied,
                WireRestoreOutcome::Rewound { before: before() },
                WireRestoreOutcome::Preview,
                WireRestoreOutcome::Unchanged,
                WireRestoreOutcome::Refused {
                    refusal: WireRestoreRefusal::Busy,
                },
            ],
            "type",
        );
        read_back::<_, RestoreMode>(
            vec![
                WireRestoreMode::Conversation,
                WireRestoreMode::Files,
                WireRestoreMode::Both,
            ],
            "type",
        );
        let report = WireRestoreReport {
            notice: Some(DETAIL.into()),
            files_moved: true,
            history_head: Some(ItemId::generate()),
            pending_revert: Some(pending()),
            conversation: Some(WireConversationMove {
                head: Some(ItemId::generate()),
                pending: Some(pending()),
                draft: Some(draft()),
            }),
        };
        assert_eq!(
            WireRestoreReport::from(RestoreReport::from(report.clone())),
            report
        );
        assert_eq!(WireDraft::from(QueueDraft::from(draft())), draft());
    }

    #[test]
    fn each_admission_reads_back_as_the_host_sent_it() {
        read_back::<_, QueueRefusal>(refusals(), "type");
        read_back::<_, QueueOutcome>(
            vec![
                WireQueueOutcome::Started {
                    id: id(),
                    run_id: 1,
                },
                WireQueueOutcome::Queued {
                    id: id(),
                    position: 2,
                },
                WireQueueOutcome::Steered {
                    id: id(),
                    position: 3,
                },
                WireQueueOutcome::Replaced {
                    id: id(),
                    run_id: 4,
                },
                WireQueueOutcome::Refused {
                    refusal: WireQueueRefusal::Held,
                },
            ],
            "type",
        );
        read_back::<_, GoalAdmission>(
            vec![
                WireGoalAdmission::Started { run_id: 5 },
                WireGoalAdmission::Pending,
                WireGoalAdmission::Refused {
                    refusal: WireQueueRefusal::Busy,
                },
            ],
            "type",
        );
        read_back::<_, AsideRefusal>(
            vec![
                WireAsideRefusal::NoConversation,
                WireAsideRefusal::Unreadable {
                    detail: DETAIL.into(),
                },
                WireAsideRefusal::NothingToCatchUp,
            ],
            "type",
        );
        read_back::<_, AsideAdmission>(
            vec![
                WireAsideAdmission::Started { run_id: 6 },
                WireAsideAdmission::Busy,
                WireAsideAdmission::Unready,
                WireAsideAdmission::Refused {
                    refusal: WireAsideRefusal::NothingToCatchUp,
                },
            ],
            "type",
        );
        read_back::<_, CancelOutcome>(
            vec![
                WireCancelOutcome::Cancelled { run_id: 7 },
                WireCancelOutcome::Stale { current: Some(8) },
                WireCancelOutcome::NotIssued,
                WireCancelOutcome::Idle,
            ],
            "type",
        );
        read_back::<_, TaskSwitched>(
            vec![
                WireTaskSwitched::Live,
                WireTaskSwitched::Retargeted {
                    spec: Box::default(),
                },
            ],
            "type",
        );
        let removal = WireQueueRemoval {
            id: id(),
            message_id: Some(MessageId::generate()),
        };
        assert_eq!(
            WireQueueRemoval::from(QueueRemoval::from(removal.clone())),
            removal
        );
    }

    /// A settled continuation reads back with its admission already in, so a front end
    /// polling it hears it at once.
    #[test]
    fn a_settled_continuation_reads_back_admitted() {
        let TaskGuideState::Continuing { call_id, outcome } =
            TaskGuideState::from(WireTaskGuideState::Continuing {
                call_id: TASK.into(),
                admitted: Err(DETAIL.into()),
            })
        else {
            panic!("a continuation reads back as one");
        };
        assert_eq!(call_id, TASK);
        assert_eq!(outcome.try_recv().ok(), Some(Err(DETAIL.to_owned())));
        assert!(matches!(
            TaskGuideState::from(WireTaskGuideState::Managed {
                state: DETAIL.into()
            }),
            TaskGuideState::Managed(state) if state == DETAIL
        ));
    }

    #[test]
    fn a_selected_model_reads_back_as_the_host_picked_it() {
        let model = WireSessionModel {
            spec: OFFLINE_SPEC.into(),
            thinking: THINKING.into(),
            fast: true,
        };
        let picked = SessionModel::try_from(model.clone()).unwrap();
        assert_eq!(WireSessionModel::from(picked), model);
    }

    /// Every refusal the host's session gave reads back as it, and one only the host gives
    /// reads back by its message.
    #[test]
    fn each_control_error_reads_back_as_the_session_gave_it() {
        let session_id = SessionId::generate();
        let given = vec![
            WireControlError::Closed,
            WireControlError::Unsupported {
                capability: UnsupportedControl::Fork.to_string(),
            },
            WireControlError::Reentrant,
            WireControlError::Busy { session_id },
            WireControlError::BeingRemoved,
            WireControlError::StaleTask,
            WireControlError::StaleQueue {
                expected: 1,
                actual: 2,
            },
            WireControlError::QueueEditing { id: id() },
            WireControlError::Failed {
                message: DETAIL.into(),
            },
        ];
        let invalid = vec![
            WireInvalid::TitleEnded,
            WireInvalid::TitleUnstored,
            WireInvalid::TitleTooLong,
            WireInvalid::GuideEmpty,
            WireInvalid::GuideTooLarge,
            WireInvalid::GuideUnknownTask {
                task: DETAIL.into(),
            },
            WireInvalid::GuideRefused {
                message: DETAIL.into(),
            },
            WireInvalid::RewindUnknownPrompt {
                prompt: MessageId::generate(),
            },
            WireInvalid::RewindNoPrompt,
            WireInvalid::RewindPromptsWaiting,
            WireInvalid::RewindBusy,
            WireInvalid::RewindEnded,
            WireInvalid::RewindUnstored,
            WireInvalid::RewindUnknownAnchor {
                message: DETAIL.into(),
            },
        ];
        assert!(variants(&invalid, "type"), "{VARIANT_MISSED}");
        let given: Vec<_> = given
            .into_iter()
            .chain(invalid.into_iter().map(|error| {
                let wire = WireControlError::Invalid {
                    error: error.clone(),
                };
                assert_eq!(wire.to_string(), ControlError::from(error).to_string());
                wire
            }))
            .collect();
        let host_only = [
            WireControlError::Refused {
                message: DETAIL.into(),
            },
            WireControlError::Duplicate { op: OperationId(9) },
        ];
        let all: Vec<_> = given.iter().chain(&host_only).cloned().collect();
        assert!(variants(&all, "kind"), "{VARIANT_MISSED}");
        for error in given {
            assert_eq!(
                WireControlError::from(ControlError::from(error.clone())),
                error
            );
        }
        for error in host_only {
            let message = error.to_string();
            assert!(
                matches!(ControlError::from(error), ControlError::Failed(read) if read == message)
            );
        }
    }

    fn prefix(model: &str) -> WirePrefix {
        WirePrefix {
            model: model.into(),
            system: SYSTEM.into(),
            tools: Value::Array(Vec::new()),
            thinking: THINKING.into(),
            fast: true,
            plan: None,
        }
    }

    fn context_snapshot() -> ContextSnapshot {
        ContextSnapshot {
            readiness: ContextReadiness::CapturedCurrentRequest,
            mode: AgentMode::ReadOnly,
            audience: ToolAudience::MAIN,
            model: ContextModel {
                spec: OFFLINE_SPEC.into(),
                provider_display_name: DETAIL.into(),
            },
            window: ContextWindow {
                tokens: 1_000,
                reserve: ContextReserve::Enabled(100),
            },
            usage: ContextUsage::default(),
            measured: Some(12),
            inventory: ContextInventory::default(),
        }
    }

    fn query(answer: WireQueryAnswer) -> WireOutcome {
        WireOutcome::Query {
            revision: REVISION,
            answer: Box::new(answer),
        }
    }

    #[test]
    fn every_query_answer_reads_back_at_the_hosts_revision() {
        let samples = vec![
            WireQueryAnswer::ToolsPreview {
                snapshot: Some(context_snapshot().project()),
            },
            WireQueryAnswer::Context { snapshot: None },
            WireQueryAnswer::SubagentHistory {
                history: WireSubagentHistory {
                    records: BTreeMap::from([(
                        TASK.to_owned(),
                        WireSubagentRecord {
                            messages: vec![Message::user(SYSTEM.into()).project()],
                            spec: None,
                            version_id: Some(DETAIL.into()),
                        },
                    )]),
                    deferred: BTreeMap::new(),
                },
            },
            WireQueryAnswer::RequestPrefix {
                prefix: WireBoundPrefix::Task {
                    prefix: prefix(OFFLINE_SPEC),
                },
            },
            WireQueryAnswer::RequestPrefix {
                prefix: WireBoundPrefix::Main {
                    prefix: prefix(OFFLINE_SPEC),
                    profile: None,
                    edited: true,
                },
            },
            WireQueryAnswer::PendingRequest { request: None },
        ];
        let task_reads = vec![
            WireQueryAnswer::TaskHistory {
                page: WireTaskPage {
                    tasks: WireLarge::Inline(Vec::new()),
                    next: None,
                },
            },
            WireQueryAnswer::TaskStatus {
                card: Box::new(
                    serde_json::from_value(json!({
                        "task_id": TASK, "invocation_id": TASK, "call_id": TASK,
                        "root_call_id": TASK, "label": DETAIL, "state": "running",
                        "background": true, "mode": "build", "generation": 1,
                        "created_at": 0, "updated_at": 0,
                    }))
                    .unwrap(),
                ),
            },
            WireQueryAnswer::TaskTranscript { transcript: None },
            WireQueryAnswer::ShellOutput {
                output: WireShellOutput::Missing,
            },
        ];
        assert!(
            variants(&[samples.clone(), task_reads.clone()].concat(), "type"),
            "{VARIANT_MISSED}"
        );
        for read in task_reads {
            assert!(
                query_answer(query(read), &shown().load()).is_err(),
                "{TASK_READ_AS_SESSION}"
            );
        }
        for sample in samples {
            let outcome = query(sample);
            let read = query_answer(outcome.clone(), &shown().load()).unwrap();
            assert_eq!(WireOutcome::from(read), outcome);
        }
    }

    /// A prefix runs on the front end's own provider, under a model this build knows: the host's,
    /// else the one the front end shows. The host's profile stays on the host.
    #[test_case(OFFLINE_SPEC, OFFLINE_SPEC ; "a_model_this_build_knows")]
    #[test_case(UNKNOWN_SPEC, SELECTED_SPEC ; "one_it_does_not")]
    fn a_prefix_reads_on_the_front_ends_provider(spec: &str, read_as: &str) {
        let shown = shown().load_full();
        let read = query_answer(
            query(WireQueryAnswer::RequestPrefix {
                prefix: WireBoundPrefix::Main {
                    prefix: prefix(spec),
                    profile: Some(DETAIL.into()),
                    edited: false,
                },
            }),
            &shown,
        )
        .unwrap();

        let Revisioned {
            revision,
            value: QueryAnswer::RequestPrefix(BoundPrefix::Main { prompt, .. }),
        } = read
        else {
            panic!("{VARIANT_MISSED}");
        };
        assert_eq!(revision, REVISION);
        assert_eq!(prompt.model.spec(), read_as);
        assert!(Arc::ptr_eq(&prompt.provider, &shown.provider));
        assert!(prompt.profile.is_none());
        assert_eq!(prompt.revision, REVISION);
    }

    #[test]
    fn an_unexpected_outcome_is_refused_by_name() {
        let refused = QueueAdmission::try_from(WireOutcome::Done).err().unwrap();
        assert_eq!(refused.to_string(), UNEXPECTED_OUTCOME);
    }
}
