//! The native protocol's control RPC, which a native client drives a session through. It
//! never reaches ACP or `_caudra`.

mod answers;
mod backlog;
mod channel;
mod client;
#[cfg(test)]
mod frozen;
mod host;
mod intents;
mod ledger;
mod peer;
mod proxy;
mod rpc;
mod tasks;

#[cfg(test)]
pub(crate) use backlog::LinkLimits;
#[cfg(test)]
pub(crate) use channel::COPY_NOT_SERVED;
pub use channel::{LinkControllers, NativeLink, WireChannelFrame};
pub use client::{OperationIds, attach};
pub(crate) use host::SAVE_PERMISSION_RULE;
pub use host::{
    CHANGE_PRIVACY, CLICK_BUFFER, CONTINUATION_ENDED, HOLD_TRANSITION, HostIntents, HostRpc,
    OperationRegistry, PLAN_IN_FILE, RUN_MCP_PROMPT, Resolving, START_MCP_SERVER, TRUST_MCP_SERVER,
    UNCOUNTABLE_SPEND, VACATE_WORKTREE,
};
pub(crate) use intents::NodeSession;
pub use intents::{
    BUFFER_ACTION_INTENT, FORK_ADOPTION_INTENT, HostLua, HostPlanHandoff, IMAGE_NOT_HELD,
    IMPLEMENT_INTENT, LOCAL_ON_REMOTE, NO_HOST_LUA, NOT_ON_HOST, NodeIntents, PLAN_NOT_ON_HOST,
    REMOTE_ON_LOCAL,
};
pub use ledger::{OperationLedger, Settled};
pub use rpc::{
    OperationId, WireAgentCommand, WireAsideAdmission, WireAsideKind, WireAsideRefusal,
    WireAutomationSignal, WireAutopilotRequest, WireBeforePrompt, WireCancelOutcome, WireChunk,
    WireClientSpend, WireControlError, WireConversationMove, WireDraft, WireGoalAdmission,
    WireMcpCommand, WireOperation, WireOperationStatus, WireOutcome, WirePrompt, WireQuery,
    WireQueryAnswer, WireQueueOutcome, WireQueueRefusal, WireQueueRemoval, WireRead, WireReply,
    WireRequest, WireRestoreMode, WireRestoreOutcome, WireRestoreRefusal, WireRestoreReport,
    WireRestored, WireResult, WireSessionModel, WireTaskGuideState, WireTaskSwitched,
    WireTransition,
};
