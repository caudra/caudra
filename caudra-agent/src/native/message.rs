//! Provider messages on the wire, with every field their stored form skips.

use std::collections::BTreeMap;

use caudra_providers::{
    AutopilotOrigin, ContentBlock, DocumentSource, HarnessNotice, HookEventOrigin, ImageSource,
    Message, MessageKind, PeerMessageOrigin, ReasoningSource, ResponsesReasoning, Role,
    StandingReminderKind, SteeringOrigin, TaskEventOrigin,
};
use caudra_storage::tool_outputs::ToolOutputRef;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::frame::NativeError;
use super::project::Project;
use super::unproject::FromWire;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum WireContentBlock {
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
        signature: Option<String>,
        duration_ms: Option<u64>,
        interrupted: bool,
        responses: Option<ResponsesReasoning>,
    },
    RedactedThinking {
        data: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
        thought_signature: Option<String>,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        is_error: bool,
        output_ref: Option<ToolOutputRef>,
    },
    Image {
        source: ImageSource,
    },
}

impl Project for ContentBlock {
    type Wire = WireContentBlock;

    fn project(&self) -> WireContentBlock {
        match self {
            Self::Text { text } => WireContentBlock::Text { text: text.clone() },
            Self::Thinking {
                thinking,
                signature,
                duration_ms,
                interrupted,
                responses,
            } => WireContentBlock::Thinking {
                thinking: thinking.clone(),
                signature: signature.clone(),
                duration_ms: *duration_ms,
                interrupted: *interrupted,
                responses: responses.clone(),
            },
            Self::RedactedThinking { data } => {
                WireContentBlock::RedactedThinking { data: data.clone() }
            }
            Self::ToolUse {
                id,
                name,
                input,
                thought_signature,
            } => WireContentBlock::ToolUse {
                id: id.clone(),
                name: name.clone(),
                input: input.clone(),
                thought_signature: thought_signature.clone(),
            },
            Self::ToolResult {
                tool_use_id,
                content,
                is_error,
                output_ref,
            } => WireContentBlock::ToolResult {
                tool_use_id: tool_use_id.clone(),
                content: content.clone(),
                is_error: *is_error,
                output_ref: output_ref.clone(),
            },
            Self::Image { source } => WireContentBlock::Image {
                source: source.clone(),
            },
        }
    }
}

impl FromWire for ContentBlock {
    fn from_wire(wire: WireContentBlock) -> Result<Self, NativeError> {
        Ok(match wire {
            WireContentBlock::Text { text } => Self::Text { text },
            WireContentBlock::Thinking {
                thinking,
                signature,
                duration_ms,
                interrupted,
                responses,
            } => Self::Thinking {
                thinking,
                signature,
                duration_ms,
                interrupted,
                responses,
            },
            WireContentBlock::RedactedThinking { data } => Self::RedactedThinking { data },
            WireContentBlock::ToolUse {
                id,
                name,
                input,
                thought_signature,
            } => Self::ToolUse {
                id,
                name,
                input,
                thought_signature,
            },
            WireContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                output_ref,
            } => Self::ToolResult {
                tool_use_id,
                content,
                is_error,
                output_ref,
            },
            WireContentBlock::Image { source } => Self::Image { source },
        })
    }
}

wire_struct!(
    #[derive(PartialEq)]
    WireMessage from Message {
    role: Role,
    content: Vec<WireContentBlock>,
    display_text: Option<String>,
    kind: MessageKind,
    steering: Option<SteeringOrigin>,
    task_event: Option<TaskEventOrigin>,
    #[serde(rename = "automation_event")]
    hook_event: Option<HookEventOrigin>,
    autopilot_event: Option<AutopilotOrigin>,
    peer_event: Option<PeerMessageOrigin>,
    standing_reminder: Option<StandingReminderKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    harness_notice: Option<HarnessNotice>,
    reasoning_source: Option<ReasoningSource>,
    tool_result_image_owners: Vec<String>,
    refused_tool_calls: BTreeMap<String, Vec<usize>>,
    tool_result_documents: BTreeMap<String, Vec<DocumentSource>>,
    documents: Vec<DocumentSource>,
    retained_output_refs: Vec<ToolOutputRef>,
    retained_subagent_ids: Vec<String>,
    is_compaction_summary: bool,
    padding: bool,
});
