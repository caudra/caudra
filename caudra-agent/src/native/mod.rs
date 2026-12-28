//! The owned wire form of a session's events, for a front end attached over a
//! link channel of kind `native`.
//!
//! Nothing in the event graph derives `Deserialize`, and some of it never
//! serializes at all: fields kept off the ACP wire, handles that only mean
//! something inside the process. This module is the one place that turns an
//! [`Envelope`](crate::types::Envelope) into data a remote front end can read
//! back. Every type here is owned, carries every field a front end draws from,
//! and decodes again.
//!
//! Types that already read back from their own serde form, such as stored
//! session records and provider leaves, ride the wire in that form. The list is
//! in [`project`]. Everything else has a `Wire*` mirror built by an exhaustive
//! destructure, so a field added to the source type fails to compile here
//! until the wire carries it.
//!
//! The wire is versioned by one exact [`NATIVE_PROTOCOL_VERSION`]: both ends
//! come from the same release. A frame says whether its event is optional, so
//! a reader that does not know the event skips an optional one and counts it,
//! and refuses a mandatory one.

macro_rules! wire_struct {
    (
        $(#[$meta:meta])*
        $wire:ident from $source:ident {
            $($(#[$field_meta:meta])* $field:ident: $ty:ty),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Serialize, Deserialize)]
        pub struct $wire {
            $($(#[$field_meta])* pub $field: $ty),+
        }

        impl Project for $source {
            type Wire = $wire;

            fn project(&self) -> $wire {
                let $source { $($field),+ } = self;
                $wire { $($field: $field.project()),+ }
            }
        }

        impl $crate::native::FromWire for $source {
            fn from_wire(wire: $wire) -> Result<Self, $crate::native::NativeError> {
                let $wire { $($field),+ } = wire;
                Ok($source { $($field: $crate::native::FromWire::from_wire($field)?),+ })
            }
        }
    };
}

macro_rules! wire_unit_enum {
    (
        $(#[$meta:meta])*
        $wire:ident from $source:ident { $($variant:ident $(| $alias:ident)*),+ $(,)? }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $wire {
            $($variant),+
        }

        impl Project for $source {
            type Wire = $wire;

            fn project(&self) -> $wire {
                match self {
                    $($source::$variant $(| $source::$alias)* => $wire::$variant),+
                }
            }
        }

        impl $crate::native::FromWire for $source {
            fn from_wire(wire: $wire) -> Result<Self, $crate::native::NativeError> {
                Ok(match wire {
                    $($wire::$variant => $source::$variant),+
                })
            }
        }
    };
}

mod buffer;
mod card;
mod client;
mod directory;
mod event;
mod frame;
#[cfg(debug_assertions)]
pub mod frozen;
mod goal;
mod hooks;
mod host;
mod mcp;
mod message;
mod payload;
mod peer;
pub mod project;
mod query;
mod queue;
mod report;
mod snapshot;
mod stream;
mod tasks;
mod unproject;

pub(crate) use buffer::carried;
pub use buffer::{
    BUFFER_CLICK_ACTION, BufferFeed, BufferHost, BufferTap, LinkBuffers, RemoteClick, SentBuffers,
    WireBuffer, WireBufferChange, WireBufferUpdate,
};
pub use card::{
    WireAnswer, WireAnswerSheet, WireBatchProgress, WireBatchToolEntry, WireCodeCall,
    WireCodeOutput, WireCodeProgress, WireHostedResult, WireMcpOutput, WireToolAccounting,
    WireToolDone, WireToolOutput, WireToolOutputLimits, WireToolStart,
};
pub use client::{CopiedReads, CopiedReopened, HeldReader, SessionCopy, StandIns, TakenReopened};
pub use directory::{
    WireBlockKind, WireDirectory, WireDirectoryNode, WireDirectorySession, WirePaneState,
};
pub use event::{WireEnvelope, WireEvent, WireQueueConsumedItem, WireSubagentInfo};
pub use frame::{
    DecodedFrame, NATIVE_CHANNEL_FRAME_BYTES, NATIVE_PROTOCOL_VERSION, NativeDecoder, NativeError,
    WireFrame, check_version, read_frame, write_frame,
};
pub use goal::{
    GoalChanges, GoalReads, GoalWatch, WireAutopilotLimits, WireAutopilotState, WireGoalSections,
    WireGoalState,
};
pub use hooks::{CopiedHooks, HookFeed, WireHooks, hook_section};
pub use host::{
    HostReads, TRANSCRIPT_CHUNK_ITEMS, WireHostSections, WireInterruptedJob, WireModelRoute,
    WirePeerDescriptor, WireRestored, WireStopCause, WireTasks, WireTranscriptChunk,
    WireTranscriptRef,
};
pub use mcp::{
    CopiedMcp, McpFeed, WireMcp, WireMcpCapabilities, WireMcpConfigSource, WireMcpDiscovery,
    WireMcpKind, WireMcpListCapability, WireMcpPrompt, WireMcpPromptArg, WireMcpResource,
    WireMcpResourceLists, WireMcpResources, WireMcpReview, WireMcpServer, WireMcpServerInfo,
    WireMcpStatus, WireMcpTemplate,
};
pub use message::{WireContentBlock, WireMessage};
pub use payload::{
    WireActionName, WireActivityChild, WireAsideChange, WireAsideDelta, WireAsideEnd,
    WireAsideEvent, WireAsideOutcome, WireAsideStep, WireAsideStepKind, WireAsideToolStatus,
    WireAutopilotCaveat, WireAutopilotDecision, WireAutopilotEvent, WireBoundary,
    WireBufferSnapshot, WireCacheWarmEpisode, WireCalibration, WireCallStage, WireCompactOutcome,
    WireController, WireConversationMark, WireDecisionFeature, WireDecisionKind, WireDecisionNote,
    WireDelegation, WireDoneReason, WireEngagementSpend, WireEpisodeKind, WireEpisodeOutcome,
    WireGoalResult, WireGuidanceOrigin, WireHitSamples, WireLarge, WireLearnerActivity,
    WireLearnerStep, WireLedgerPurpose, WireNoteAnchor, WireNoteOutcome, WirePendingDecision,
    WirePendingPhase, WireScreeningVerdict, WireSelectedMode, WireSessionGoal,
    WireSessionSelection, WireSessionStateChange, WireSnapshotLine, WireStoodDown,
    WireSubagentActivity, WireSubagentEnd, WireSubagentProgress, WireValueChunk, WireValueRef,
    WireWakeSuppression,
};
pub use peer::{
    CopiedPeer, PeerCopy, PeerFeed, RemotePeerHost, WireChannelMessage, WireChannelPage,
    WireChannelSummary, WireGroupPolicy, WireHeldMessage, WireHeldReview, WireManagedWork,
    WireMessageChannel, WirePeerAnswer, WirePeerCommand, WirePeerDecision, WirePeerDecisionResult,
    WirePeerFrame, WirePeerInbox, WirePeerRead, WirePeerState, WirePolicyHold, WireRecipientStatus,
    WireSkippedWork, WireWorkAction, WireWorkCounts, WireWorkGroup, WireWorkNotice, WireWorkPause,
    WireWorkReported,
};
pub use project::Project;
pub use query::{
    WireBoundPrefix, WireContextBuiltinInventory, WireContextBuiltinState, WireContextBuiltinTool,
    WireContextInventory, WireContextMcpInventory, WireContextMcpStatus, WireContextMcpTool,
    WireContextMemoryFile, WireContextMemoryInventory, WireContextModel, WireContextProfile,
    WireContextProfileInventory, WireContextProfileSource, WireContextReadiness,
    WireContextReserve, WireContextSkill, WireContextSkillInventory, WireContextSnapshot,
    WireContextUsage, WireContextWindow, WirePrefix, WireSubagentHistory, WireSubagentRecord,
};
pub use queue::{Asked, CopiedQueue, HostId, QueueAsk, QueueNotice, RefusedTaskAsk, TaskAsk};
pub use report::{
    TabReportChannels, TabReports, TabSections, WireAdopted, WireDeliveryReport,
    WireReconcileReport, WireRecovered, WireResumeOffer, WireRunStarted, WireScheduledRetry,
    WireStopLatch, WireTabReport, WireTabReportFrame, WireTabSections,
};
pub use snapshot::{
    WireBoundaryFrame, WireGuidanceAdmission, WireGuidanceEntry, WireOpenAside, WirePendingAsk,
    WireQueueDelivery, WireQueueEntry, WireQueueFrame, WireQueueLane, WireQueueListing,
    WireRunBoundary, WireSessionSnapshot, WireSessionState, WireSnapshot, WireTaskGuidanceListing,
    WireTaskQueue,
};
pub use stream::{
    BoundarySections, MirrorError, Mirrored, NATIVE_FRAME_BYTES, NativeEncoder, NativeMirror,
    StreamFrame, WireFrameRef, frame_chunks, resolve_frame,
};
pub use tasks::{
    RemoteTaskHost, RemoteTasks, ShellOutputRead, TaskArchive, TaskWatch, UNKNOWN_SHELL,
    WireSessionWork, WireShellKept, WireShellOutput, WireShellView, WireTaskPage, WireTaskSections,
    read_transcript, task_change, wire_transcript,
};
pub use unproject::{FromWire, inline};

#[cfg(test)]
pub(crate) use event::tests::wire_json;
