//! The native protocol's control RPC, which a native client drives a session through. It
//! never reaches ACP or `_caudra`.

mod channel;
#[cfg(test)]
mod frozen;
mod host;
mod ledger;
mod rpc;

pub use channel::{
    LinkControllers, NATIVE_CHANNEL_FRAME_BYTES, NativeLink, WireChannelFrame, read_frame,
    write_frame,
};
pub use host::{
    CONTINUATION_ENDED, HostIntents, HostRpc, OperationRegistry, PROMPT_INTENT, Resolving,
    UNCOUNTABLE_SPEND, UNRESOLVED_INTENT,
};
pub use ledger::{OperationLedger, Settled};
pub use rpc::{
    OperationId, WireAgentCommand, WireAsideAdmission, WireAsideKind, WireAsideRefusal,
    WireAutomationSignal, WireAutopilotRequest, WireBeforePrompt, WireCancelOutcome, WireChunk,
    WireClientSpend, WireControlError, WireConversationMove, WireDraft, WireGoalAdmission,
    WireMcpCommand, WireOperation, WireOperationStatus, WireOutcome, WirePrompt, WireQuery,
    WireQueueOutcome, WireQueueRefusal, WireQueueRemoval, WireRead, WireReply, WireRequest,
    WireRestoreMode, WireRestoreOutcome, WireRestoreRefusal, WireRestoreReport, WireRestored,
    WireResult, WireSessionModel, WireTaskGuideState, WireTaskSwitched, WireTransition,
};
