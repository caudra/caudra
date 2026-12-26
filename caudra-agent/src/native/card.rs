//! Tool cards on the wire.
//!
//! A [`ToolOutput`] rides in its stored form except where that form drops
//! what a live card draws: an answered form's questions, a batch child's
//! refusal and accounting, an MCP answer's helper. Those variants, and the
//! `code` run whose calls nest whole cards, are mirrored.

use caudra_config::limits::Refusal;
use caudra_providers::DocumentSource;
use caudra_storage::tool_ledger::ToolOutcome;
use caudra_storage::tool_outputs::ToolOutputRef;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::frame::NativeError;
use super::payload::{WireBufferSnapshot, WireLarge};
use super::project::Project;
use super::unproject::{FromWire, inline};
use crate::code::output::{
    CodeCall, CodeCallStatus, CodeOutcome, CodeOutput, CodeProgressEvent, HostedResult, Unobserved,
};
use crate::mcp::output::{McpHelper, McpInteraction, McpOutput};
use crate::tools::{ToolEffect, ToolFailure};
use crate::types::{
    Answer, AnswerSheet, Answerer, BatchProgressEvent, BatchToolEntry, BatchToolStatus, Provenance,
    QuestionOption, ToolAccounting, ToolDoneEvent, ToolInput, ToolOutput, ToolOutputLimits,
    ToolStartEvent,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WireToolOutput {
    /// Every variant whose stored form loses nothing.
    Card(ToolOutput),
    Answers(WireAnswerSheet),
    Batch {
        entries: Vec<WireBatchToolEntry>,
        text: String,
    },
    Mcp(WireMcpOutput),
    Code(Box<WireCodeOutput>),
}

impl Project for ToolOutput {
    type Wire = WireToolOutput;

    fn project(&self) -> WireToolOutput {
        match self {
            Self::Answers(sheet) => WireToolOutput::Answers(sheet.project()),
            Self::Batch { entries, text } => WireToolOutput::Batch {
                entries: entries.project(),
                text: text.clone(),
            },
            Self::Mcp(output) => WireToolOutput::Mcp(output.project()),
            Self::Code(output) => WireToolOutput::Code(Box::new(output.project())),
            Self::Plain(_)
            | Self::Markdown(_)
            | Self::ReadCode { .. }
            | Self::ReadDir(_)
            | Self::Diff { .. }
            | Self::TodoList(_)
            | Self::WriteCode { .. }
            | Self::Patch { .. }
            | Self::GrepResult { .. }
            | Self::Index(_)
            | Self::Memory(_)
            | Self::Skill(_)
            | Self::SourceCodeGraph { .. }
            | Self::Shell(_)
            | Self::Environment { .. }
            | Self::Instructions { .. }
            | Self::Image { .. }
            | Self::SavedImage { .. }
            | Self::HtmlRender { .. }
            | Self::SvgRender { .. }
            | Self::Sheet(_)
            | Self::Drawing(_)
            | Self::Graph(_)
            | Self::Typst(_)
            | Self::Pdf(_)
            | Self::Docs(_)
            | Self::Tasks(_)
            | Self::Peers(_) => WireToolOutput::Card(self.clone()),
        }
    }
}

impl FromWire for ToolOutput {
    fn from_wire(wire: WireToolOutput) -> Result<Self, NativeError> {
        Ok(match wire {
            WireToolOutput::Answers(sheet) => Self::Answers(FromWire::from_wire(sheet)?),
            WireToolOutput::Batch { entries, text } => Self::Batch {
                entries: FromWire::from_wire(entries)?,
                text,
            },
            WireToolOutput::Mcp(output) => Self::Mcp(FromWire::from_wire(output)?),
            WireToolOutput::Code(output) => Self::Code(FromWire::from_wire(*output)?),
            WireToolOutput::Card(output) => output,
        })
    }
}

wire_struct!(
    /// An answer with the form it was picked against, which its stored form
    /// leaves to the tool call's input.
    WireAnswer from Answer {
        header: String,
        labels: Vec<String>,
        question: String,
        options: Vec<QuestionOption>,
        by: Answerer,
    }
);

wire_struct!(WireAnswerSheet from AnswerSheet {
    answers: Vec<WireAnswer>,
    note: String,
});

/// An MCP answer and the helper its stored form drops.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireMcpOutput {
    pub output: McpOutput,
    pub helper: Option<McpHelper>,
}

impl Project for McpOutput {
    type Wire = WireMcpOutput;

    fn project(&self) -> WireMcpOutput {
        WireMcpOutput {
            output: self.clone(),
            helper: self.helper,
        }
    }
}

impl FromWire for McpOutput {
    fn from_wire(wire: WireMcpOutput) -> Result<Self, NativeError> {
        let WireMcpOutput { mut output, helper } = wire;
        output.helper = helper;
        Ok(output)
    }
}

wire_struct!(WireToolAccounting from ToolAccounting {
    duration_ms: u64,
    source: Option<String>,
    outcome: Option<ToolOutcome>,
    model_tokens: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result_tokens: Option<u32>,
});

wire_struct!(WireToolOutputLimits from ToolOutputLimits {
    max_lines: usize,
    max_bytes: usize,
});

wire_struct!(WireBatchToolEntry from BatchToolEntry {
    tool: String,
    effect: ToolEffect,
    summary: String,
    status: BatchToolStatus,
    input: Option<ToolInput>,
    raw_input: Option<Value>,
    output: Option<WireToolOutput>,
    annotation: Option<String>,
    model_suffix: Option<String>,
    refused: bool,
    accounting: WireToolAccounting,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provenance: Option<Provenance>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    revised: bool,
});

wire_struct!(WireBatchProgress from BatchProgressEvent {
    id: String,
    index: usize,
    entry: WireBatchToolEntry,
});

wire_struct!(WireHostedResult from HostedResult {
    tool: String,
    source: Option<String>,
    effect: ToolEffect,
    input: Option<ToolInput>,
    output: Option<WireToolOutput>,
    annotation: Option<String>,
});

wire_struct!(WireCodeCall from CodeCall {
    server: String,
    tool: String,
    called_as: String,
    title: Option<String>,
    input: Value,
    status: CodeCallStatus,
    output: Option<WireMcpOutput>,
    error: Option<String>,
    failure: Option<ToolFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refusal: Option<Box<Refusal>>,
    duration_ms: u64,
    interactions: Vec<McpInteraction>,
    helper: Option<McpHelper>,
    hosted: Option<Box<WireHostedResult>>,
    #[serde(skip)]
    connection: Option<String>,
    #[serde(skip)]
    module: Option<String>,
});

wire_struct!(WireCodeOutput from CodeOutput {
    code: String,
    calls: Vec<WireCodeCall>,
    stdout: String,
    result: Option<String>,
    outcome: CodeOutcome,
    state_note: Option<String>,
    printed_repeats: Vec<usize>,
    result_repeats: Option<usize>,
    duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Unobserved::is_empty")]
    unobserved: Unobserved,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    printed_truncated: bool,
    #[serde(skip)]
    external: bool,
});

wire_struct!(WireCodeProgress from CodeProgressEvent {
    id: String,
    index: usize,
    call: WireCodeCall,
});

wire_struct!(WireToolStart from ToolStartEvent {
    id: String,
    tool: String,
    effect: ToolEffect,
    summary: String,
    render_header: Option<WireBufferSnapshot>,
    annotation: Option<String>,
    input: Option<ToolInput>,
    raw_input: Option<Value>,
    output: Option<WireToolOutput>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    early: bool,
});

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireToolDone {
    pub id: String,
    pub tool: String,
    pub output: WireToolOutput,
    pub is_error: bool,
    pub annotation: Option<String>,
    pub written_path: Option<String>,
    pub written_paths: Vec<String>,
    pub output_ref: Option<ToolOutputRef>,
    pub output_limits: Option<WireToolOutputLimits>,
    pub model_suffix: Option<String>,
    pub model_output: Option<WireLarge<String>>,
    pub model_output_from_ref: bool,
    pub documents: Vec<DocumentSource>,
    pub accounting: WireToolAccounting,
}

impl Project for ToolDoneEvent {
    type Wire = WireToolDone;

    fn project(&self) -> WireToolDone {
        let Self {
            id,
            tool,
            output,
            is_error,
            annotation,
            written_path,
            written_paths,
            output_ref,
            output_limits,
            model_suffix,
            model_output,
            model_output_from_ref,
            documents,
            accounting,
        } = self;
        WireToolDone {
            id: id.clone(),
            tool: tool.project(),
            output: output.project(),
            is_error: *is_error,
            annotation: annotation.clone(),
            written_path: written_path.clone(),
            written_paths: written_paths.clone(),
            output_ref: output_ref.clone(),
            output_limits: output_limits.project(),
            model_suffix: model_suffix.clone(),
            model_output: model_output.clone().map(WireLarge::Inline),
            model_output_from_ref: *model_output_from_ref,
            documents: documents.project(),
            accounting: accounting.project(),
        }
    }
}

impl FromWire for ToolDoneEvent {
    fn from_wire(wire: WireToolDone) -> Result<Self, NativeError> {
        let WireToolDone {
            id,
            tool,
            output,
            is_error,
            annotation,
            written_path,
            written_paths,
            output_ref,
            output_limits,
            model_suffix,
            model_output,
            model_output_from_ref,
            documents,
            accounting,
        } = wire;
        Ok(Self {
            id,
            tool: FromWire::from_wire(tool)?,
            output: FromWire::from_wire(output)?,
            is_error,
            annotation,
            written_path,
            written_paths,
            output_ref,
            output_limits: FromWire::from_wire(output_limits)?,
            model_suffix,
            model_output: model_output.map(inline).transpose()?,
            model_output_from_ref,
            documents,
            accounting: FromWire::from_wire(accounting)?,
        })
    }
}
