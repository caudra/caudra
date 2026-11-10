//! The native protocol's control RPC, which a native client drives a session through. It
//! never reaches ACP or `_caudra`.

mod host;
mod ledger;
mod rpc;

pub use host::{
    CONTINUATION_ENDED, HostIntents, HostRpc, OperationRegistry, Resolving, UNCOUNTABLE_SPEND,
};
pub use ledger::{OperationLedger, Settled};
pub use rpc::{
    OperationId, WireAgentCommand, WireAsideAdmission, WireAsideKind, WireAsideRefusal,
    WireAutomationSignal, WireAutopilotRequest, WireBeforePrompt, WireCancelOutcome,
    WireClientSpend, WireControlError, WireConversationMove, WireDraft, WireGoalAdmission,
    WireMcpCommand, WireOperation, WireOperationStatus, WireOutcome, WirePrompt, WireQueueOutcome,
    WireQueueRefusal, WireQueueRemoval, WireReply, WireRequest, WireRestoreMode,
    WireRestoreOutcome, WireRestoreRefusal, WireRestoreReport, WireRestored, WireResult,
    WireSessionModel, WireTaskGuideState, WireTaskSwitched, WireTransition,
};
