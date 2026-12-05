use serde::{Deserialize, Serialize};

use crate::OperationId;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationHandle {
    pub preparation_id: OperationId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationError {
    pub code: OperationId,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum OperationState<T> {
    NeverSeen,
    Prepared,
    Running,
    Completed {
        result: T,
        side_effects_possible: bool,
    },
    Failed {
        error: OperationError,
        side_effects_possible: bool,
    },
    Indeterminate {
        side_effects_possible: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperationStatus<T> {
    pub handle: OperationHandle,
    pub state: OperationState<T>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancellationResult {
    pub state: OperationPhase,
    pub cancellation_requested: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseResult {
    pub state: OperationPhase,
    pub released: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationPhase {
    NeverSeen,
    Prepared,
    Running,
    Completed,
    Failed,
    Indeterminate,
}
