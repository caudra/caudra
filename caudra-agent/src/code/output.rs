//! What one `code` run did, as a card draws it live and restored. The model reads its own text,
//! rendered from the same run.

use caudra_config::limits::Refusal;
use caudra_providers::ImageSource;
use caudra_storage::tool_ledger::ToolOutcome as LedgerOutcome;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::hosted::{Observed, holds};
use super::js::STREAM_CAPTURE_BYTES;
use super::sheet::quoted;
use crate::mcp::SEPARATOR;
use crate::mcp::output::{McpHelper, McpInteraction, McpOutput};
use crate::tools::{ToolEffect, ToolFailure};
use crate::types::{BatchToolStatus, ToolInput, ToolOutput, counted};

/// The ledger source of a call a snippet made, before the module it went through.
pub const CALL_SOURCE: &str = "code";
/// Parts a ledger source from what it adds, such as the plugin a tool came from.
pub const SOURCE_SEPARATOR: char = ':';

/// Calls a failed run lists for the model before summarising the rest.
const MAX_LISTED_CALLS: usize = 20;
/// The most images one run's calls show the model, the latest kept, so one run cannot flood the
/// conversation with images. It bounds a run, not a request: images from earlier turns add up, and
/// nothing here keeps a request within a provider's own image limit.
pub const MAX_RUN_IMAGES: usize = 20;
const IMAGE_NOUN: &str = "image";
/// The most bytes of what calls told of the other side's changes that a run's model text adds
/// for answers the snippet did not print or return. A call whose told text does not fit counts
/// nothing as seen, and neither does a call of its run that compared the file with what only it
/// left.
pub const MAX_TOLD_BYTES: usize = 16 * 1024;
const TOLD_LABEL: &str = "These calls found files changed since you last saw them. The snippet did not print or return their answers:";
const UNTOLD_LABEL: &str =
    "These files also changed since you last saw them, and the answers did not fit here:";
const UNTOLD_ADVICE: &str = "Read them again before you change them.";
const FILES_SEPARATOR: &str = ", ";
const CALL_NOUN: &str = "call";
const PRINTED_LABEL: &str = "Printed:";
const BYTES_PER_KIB: usize = 1024;
const RESULT_LABEL: &str = "Result:";
const NOTE_LABEL: &str = "Note:";
pub(crate) const SUGGESTIONS_LABEL: &str = "Did you mean:";
const NOTHING: &str = "The snippet returned nothing and printed nothing.";
pub(crate) const CANCELLED: &str = "The user cancelled the run.";
const CALLS_LABEL: &str =
    "Calls this run made before it stopped. Their effects stand, so check before repeating one:";
const SUCCEEDED: &str = "succeeded";
const FAILED: &str = "failed";
const REFUSED: &str = "refused";
const RUNNING: &str = "did not finish";
pub(crate) const UNOBSERVED_LABEL: &str = "These promises rejected and nothing awaited them:";
const COMMENT: &str = "//";
const FENCE: &str = "```";
const ELLIPSIS: char = '…';
const SUMMARY_SEPARATOR: &str = " · ";
const LINE_NOUN: &str = "line";
/// How much of a longer snippet's first statement its row shows, so the line count after it
/// survives the one-row clamp.
const MAX_SNIPPET_PREVIEW_CHARS: usize = 60;

/// `history.read({"ref":"abc","limit":5000})`: a call with the values it ran with, which a
/// permission prompt and a subagent's row both spell this way.
pub fn written_call(name: &str, input: &Value) -> String {
    format!("{name}({})", call_arguments(input))
}

fn call_arguments(input: &Value) -> String {
    match input {
        Value::Null => String::new(),
        Value::Object(arguments) if arguments.is_empty() => String::new(),
        value => value.to_string(),
    }
}

/// What a `code` run that has made no host calls is doing: a one-line snippet is its line, a
/// longer one its first statement and how long it is.
pub fn snippet_summary(code: &str) -> String {
    let count = code.lines().count();
    let first = code
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with(COMMENT) && !line.starts_with(FENCE));
    match (first, count) {
        (Some(line), 1) => line.to_owned(),
        (Some(line), _) => format!(
            "{}{SUMMARY_SEPARATOR}{}",
            preview(line),
            counted(count, LINE_NOUN)
        ),
        (None, _) => counted(count, LINE_NOUN),
    }
}

fn preview(line: &str) -> String {
    match line.char_indices().nth(MAX_SNIPPET_PREVIEW_CHARS) {
        Some((end, _)) => format!("{}{ELLIPSIS}", line[..end].trim_end()),
        None => line.to_owned(),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CodeOutput {
    pub code: String,
    /// Every host call the snippet made, in the order it made them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<CodeCall>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stdout: String,
    /// The value the snippet returned, rendered for reading. `None` when it returned nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    pub outcome: CodeOutcome,
    /// What became of the variables kept between runs, when something did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_note: Option<String>,
    /// The calls whose answers `stdout` only repeats, in the order printed, so the card can show
    /// their cards in its place. Empty when it printed anything else.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub printed_repeats: Vec<usize>,
    /// The call whose answer the snippet ended on, when it ended on nothing else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_repeats: Option<usize>,
    /// The run's wall time, for the card's clock. `None` for a run that never started and for one
    /// saved before runs were timed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Unobserved::is_empty")]
    pub unobserved: Unobserved,
    /// Whether the snippet printed more than a run keeps, so `stdout` ends where it was cut.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub printed_truncated: bool,
    /// Whether text strangers wrote may have reached the run, so its result is screened.
    #[serde(skip)]
    pub external: bool,
}

/// Promises that rejected while nothing awaited or caught them, the snippet's own excepted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unobserved {
    /// The first of them, in the order they rejected.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rejections: Vec<UnobservedRejection>,
    /// How many more rejected.
    #[serde(default, skip_serializing_if = "is_zero_count")]
    pub more: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnobservedRejection {
    /// The error's name, such as `TypeError`.
    pub name: String,
    pub message: String,
    /// The `code` the error carried, such as a failed call's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CodeOutcome {
    #[default]
    Running,
    Completed,
    /// The snippet threw and did not catch it.
    Raised {
        kind: String,
        message: String,
        /// The `code` the error carried, such as a failed call's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        suggestions: Vec<String>,
    },
    /// The snippet never ran: it did not parse or type-check.
    Rejected {
        message: String,
    },
    /// A time, memory or call budget stopped it.
    Limited {
        message: String,
    },
    /// Nothing could run it.
    Unavailable {
        message: String,
    },
    Cancelled,
    /// It ran past its `timeoutSec`.
    TimedOut {
        after_secs: u64,
    },
}

/// One host call a snippet made: a server's tool, a resource read, or a decision.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CodeCall {
    /// The MCP server, or the module the call reached, such as `decisions`.
    pub server: String,
    /// The tool's MCP name, or the helper's for any other call.
    pub tool: String,
    /// The call as the snippet wrote it, `namespace.method` for a tool, so the model reads back
    /// the names it uses.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub called_as: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub input: Value,
    pub status: CodeCallStatus,
    /// What the call answered. Its questions to the user are in `interactions` instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<McpOutput>,
    /// Why the call failed or was refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// How the tool ledger counts a call that did not succeed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<ToolFailure>,
    /// What refused the call, when that is a space, a task or a persistent agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<Box<Refusal>>,
    /// From the permission check to the answer.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub duration_ms: u64,
    /// What the server asked the user during the call, whether or not it answered.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interactions: Vec<McpInteraction>,
    /// The helper this call was, when it was not a server's tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helper: Option<McpHelper>,
    /// The registered tool a module ran for this call, and what it answered as its own card
    /// would show it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosted: Option<Box<HostedResult>>,
    /// The saved connection the call went through, by its name in the limits.
    #[serde(skip)]
    pub connection: Option<String>,
    /// The module the call went through, `mcp` for a server's tool and `apps` for an app's.
    #[serde(skip)]
    pub module: Option<String>,
}

/// A hosted tool's own card on a `code` call's row: what it shows from the moment the tool starts,
/// then what it answered.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HostedResult {
    /// The tool's registered name, which the ledger counts the call under.
    pub tool: String,
    /// Where the tool came from, as the ledger records it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default)]
    pub effect: ToolEffect,
    /// The body the tool's card draws while it runs, such as an image's prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<ToolInput>,
    /// `None` until the tool answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<ToolOutput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotation: Option<String>,
}

impl HostedResult {
    /// A tool that has not started yet: its card is its name and header.
    pub fn pending(tool: &str) -> Self {
        Self {
            tool: tool.to_owned(),
            ..Self::default()
        }
    }
}

/// `ToolOutput` has no equality of its own, so outputs compare by what they serialize to.
impl PartialEq for HostedResult {
    fn eq(&self, other: &Self) -> bool {
        (
            &self.tool,
            &self.source,
            self.effect,
            &self.input,
            &self.annotation,
        ) == (
            &other.tool,
            &other.source,
            other.effect,
            &other.input,
            &other.annotation,
        ) && serde_json::to_value(&self.output).ok() == serde_json::to_value(&other.output).ok()
    }
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

fn is_zero_count(count: &usize) -> bool {
    *count == 0
}

/// What the model reads after printed output that passed the cap.
pub(crate) fn printed_cut_notice() -> String {
    format!(
        "Printed output passed {} KiB and was cut. Print less, or return a summary.",
        STREAM_CAPTURE_BYTES / BYTES_PER_KIB
    )
}

impl Unobserved {
    pub fn is_empty(&self) -> bool {
        self.rejections.is_empty() && self.more == 0
    }

    /// How many rejected in all.
    pub fn count(&self) -> usize {
        self.rejections.len() + self.more
    }

    fn model_text(&self) -> String {
        let mut lines = vec![UNOBSERVED_LABEL.to_owned()];
        lines.extend(
            self.rejections
                .iter()
                .map(|rejection| format!("- {}", rejection.line())),
        );
        if self.more > 0 {
            lines.push(format!("- and {} more", self.more));
        }
        lines.join("\n")
    }
}

impl UnobservedRejection {
    /// `TypeError (denied): message`.
    pub fn line(&self) -> String {
        match &self.code {
            Some(code) => format!("{} ({code}): {}", self.name, self.message),
            None => format!("{}: {}", self.name, self.message),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeCallStatus {
    #[default]
    Running,
    Success,
    /// The server failed it, or it never reached the server.
    Error,
    /// Denied, or kept from running by policy or the session's mode.
    Refused,
}

/// One call of a running `code` snippet changing state. The run's own card is the only row it has.
#[derive(Debug, Clone, Serialize)]
pub struct CodeProgressEvent {
    /// The `code` call's tool-use id.
    pub id: String,
    pub index: usize,
    pub call: CodeCall,
}

impl CodeCallStatus {
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }
}

/// A call's row reads like a batch child's, and a refusal is a failure there.
impl From<CodeCallStatus> for BatchToolStatus {
    fn from(status: CodeCallStatus) -> Self {
        match status {
            CodeCallStatus::Running => Self::Running,
            CodeCallStatus::Success => Self::Success,
            CodeCallStatus::Error | CodeCallStatus::Refused => Self::Error,
        }
    }
}

impl CodeOutcome {
    pub fn is_failure(&self) -> bool {
        self.failure().is_some()
    }

    /// How the run failed, as the tool ledger counts it, or `None` when it finished.
    pub fn failure(&self) -> Option<ToolFailure> {
        match self {
            Self::Running | Self::Completed => None,
            Self::Rejected { .. } => Some(ToolFailure::InvalidInput),
            Self::Cancelled => Some(ToolFailure::Cancelled),
            Self::TimedOut { .. } => Some(ToolFailure::Timeout),
            Self::Raised { .. } | Self::Limited { .. } | Self::Unavailable { .. } => {
                Some(ToolFailure::Other)
            }
        }
    }

    /// Why the run failed, as the model reads it.
    pub fn describe(&self) -> Option<String> {
        match self {
            Self::Running | Self::Completed => None,
            Self::Raised {
                kind,
                message,
                code,
                suggestions,
            } => {
                let code = code
                    .as_ref()
                    .map(|code| format!(" ({code})"))
                    .unwrap_or_default();
                let mut text = format!("The snippet threw {kind}{code}: {message}");
                if !suggestions.is_empty() {
                    text.push_str(&format!("\n{SUGGESTIONS_LABEL} {}", suggestions.join(", ")));
                }
                Some(text)
            }
            Self::Rejected { message } => Some(format!("The snippet did not run: {message}")),
            Self::Limited { message } => Some(format!("The snippet was stopped: {message}")),
            Self::Unavailable { message } => Some(message.clone()),
            Self::Cancelled => Some(CANCELLED.to_owned()),
            Self::TimedOut { after_secs } => Some(format!(
                "The snippet ran past its timeoutSec of {after_secs}s and was stopped. Its output and stores are lost, and the stored values from before it are kept. Pass a larger timeoutSec if it needs longer."
            )),
        }
    }
}

impl CodeOutput {
    /// Whether the printed output or the ending value only repeats this call's answer, so its
    /// card stands in for them.
    pub fn stands_in(&self, call: usize) -> bool {
        self.printed_repeats.contains(&call) || self.result_repeats == Some(call)
    }

    /// The images the run's hosted calls show the model, in the order the calls were made: the
    /// latest [`MAX_RUN_IMAGES`], and how many earlier ones were left out.
    pub fn images(&self) -> (Vec<&ImageSource>, usize) {
        let mut images: Vec<&ImageSource> = self
            .calls
            .iter()
            .filter_map(|call| call.hosted.as_ref()?.output.as_ref())
            .flat_map(ToolOutput::images)
            .collect();
        let dropped = images.len().saturating_sub(MAX_RUN_IMAGES);
        (images.split_off(dropped), dropped)
    }

    /// What the model reads: printed output, the result, and for a failed run why, with the
    /// calls already made so their side effects are not blindly repeated.
    pub fn model_text(&self) -> String {
        let mut parts = Vec::new();
        if !self.stdout.trim().is_empty() {
            parts.push(format!("{PRINTED_LABEL}\n{}", self.stdout.trim_end()));
        }
        if self.printed_truncated {
            parts.push(printed_cut_notice());
        }
        if let Some(result) = &self.result {
            parts.push(format!("{RESULT_LABEL}\n{result}"));
        }
        if let Some(failure) = self.outcome.describe() {
            parts.push(failure);
            parts.extend(self.calls_made());
        }
        if !self.unobserved.is_empty() {
            parts.push(self.unobserved.model_text());
        }
        if let Some(note) = &self.state_note {
            parts.push(format!("{NOTE_LABEL} {note}"));
        }
        let (_, dropped) = self.images();
        if dropped > 0 {
            parts.push(format!(
                "{NOTE_LABEL} {} from earlier calls were left out, since a run shows you only its last {MAX_RUN_IMAGES}.",
                counted(dropped, IMAGE_NOUN)
            ));
        }
        if parts.is_empty() {
            return NOTHING.to_owned();
        }
        parts.join("\n\n")
    }

    /// What calls told of the other side's changes that the printed output and the result do
    /// not show, within [`MAX_TOLD_BYTES`], naming the files whose told text did not fit. The
    /// model reads it after [`Self::model_text`], however the snippet ended.
    pub fn told(&self) -> Option<String> {
        let mut room = MAX_TOLD_BYTES;
        let mut told = Vec::new();
        let mut untold = Vec::new();
        for (call, observed) in self
            .calls
            .iter()
            .filter_map(|call| Some((call, call.observed()?)))
        {
            let Some(text) = observed.told.filter(|text| !self.shows(text)) else {
                continue;
            };
            let entry = format!("{}:\n{text}", call.called_as);
            if entry.len() <= room {
                room -= entry.len();
                told.push(entry);
            } else if !untold.contains(&observed.path) {
                untold.push(observed.path);
            }
        }
        let mut parts = Vec::new();
        if !told.is_empty() {
            parts.push(format!("{TOLD_LABEL}\n\n{}", told.join("\n\n")));
        }
        if !untold.is_empty() {
            let files: Vec<String> = untold.into_iter().map(quoted).collect();
            parts.push(format!(
                "{UNTOLD_LABEL} {}. {UNTOLD_ADVICE}",
                files.join(FILES_SEPARATOR)
            ));
        }
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    /// Whether the printed output or the result holds `text`.
    fn shows(&self, text: &str) -> bool {
        holds(&self.stdout, text)
            || self
                .result
                .as_deref()
                .is_some_and(|result| holds(result, text))
    }

    pub fn annotation(&self) -> Option<String> {
        (!self.calls.is_empty()).then(|| counted(self.calls.len(), CALL_NOUN))
    }

    fn calls_made(&self) -> Option<String> {
        let mut listed = self.calls.iter().filter(|call| call.is_listed()).peekable();
        listed.peek()?;
        let mut lines = vec![CALLS_LABEL.to_owned()];
        lines.extend(listed.by_ref().take(MAX_LISTED_CALLS).map(CodeCall::line));
        let rest = listed.count();
        if rest > 0 {
            lines.push(format!("- and {rest} more"));
        }
        Some(lines.join("\n"))
    }
}

impl CodeCall {
    /// The `server.tool` name permission rules, the ledger and cards know the call by.
    pub fn qualified_name(&self) -> String {
        format!("{}{SEPARATOR}{}", self.server, self.tool)
    }

    /// The name the snippet called, else the qualified one.
    pub fn written_name(&self) -> String {
        match self.called_as.is_empty() {
            true => self.qualified_name(),
            false => self.called_as.clone(),
        }
    }

    /// `({"key":value, …})`, what follows [`Self::written_name`] when the call is spelled out.
    pub fn written_arguments(&self) -> String {
        format!("({})", call_arguments(&self.input))
    }

    /// The tool and source the ledger counts the call under: a hosted tool's own, as when the
    /// model called it, else the module call's.
    pub fn ledger_name(&self) -> (String, String) {
        let own_source = || match &self.module {
            Some(module) => format!("{CALL_SOURCE}{SOURCE_SEPARATOR}{module}"),
            None => CALL_SOURCE.to_owned(),
        };
        match &self.hosted {
            Some(hosted) => (
                hosted.tool.clone(),
                hosted.source.clone().unwrap_or_else(own_source),
            ),
            None => (self.qualified_name(), own_source()),
        }
    }

    /// The file version the hosted tool this call ran left or read, with what it told of the
    /// other side's changes, which the model must read before the version counts as seen.
    pub fn observed(&self) -> Option<Observed<'_>> {
        self.hosted.as_ref()?.output.as_ref()?.observed()
    }

    pub fn ledger_outcome(&self) -> LedgerOutcome {
        match (self.status, self.failure) {
            (CodeCallStatus::Success, _) => LedgerOutcome::Ok,
            (_, Some(failure)) => LedgerOutcome::from(failure),
            (CodeCallStatus::Refused, None) => LedgerOutcome::Denied,
            (CodeCallStatus::Running | CodeCallStatus::Error, None) => LedgerOutcome::Other,
        }
    }

    /// Whether the model reads of the call in a failed run. One its module refused to plan has a
    /// refusal and no failure: its row is for the user, and the model reads only what it threw.
    fn is_listed(&self) -> bool {
        self.refusal.is_none() || self.failure.is_some()
    }

    fn line(&self) -> String {
        let name = &self.called_as;
        let status = match self.status {
            CodeCallStatus::Running => RUNNING,
            CodeCallStatus::Success => SUCCEEDED,
            CodeCallStatus::Error => FAILED,
            CodeCallStatus::Refused => REFUSED,
        };
        match &self.error {
            Some(error) => format!("- {name} {status}: {error}"),
            None => format!("- {name} {status}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use caudra_providers::ImageMediaType;

    use super::*;
    use crate::code::sheet::SheetOutput;
    use crate::mcp::output::{DecisionHelper, HistoryHelper};

    const BOOK: &str = "/project/budget.xlsx";
    const OTHER_BOOK: &str = "/project/forecast.xlsx";
    const SET: &str = "sheet.set";
    const EXTRA_IMAGES: usize = 3;
    const NOTE: &str = "note";
    const REJECTION_NAME: &str = "TypeError";
    const REJECTION_MESSAGE: &str = "no such issue";
    const REJECTION_CODE: &str = "not_found";
    const MORE_REJECTIONS: usize = 3;
    /// What a call told, with a line break and quotes that JSON escapes.
    const TOLD_TEXT: &str =
        "The file changed since the version you last saw\nQ1!A1    \"draft\" → \"final\"";

    /// A `sheet.set` call that left the workbook at `path` and told `told`.
    fn telling_call(path: &str, told: &str) -> CodeCall {
        CodeCall {
            called_as: SET.to_owned(),
            hosted: Some(Box::new(HostedResult {
                output: Some(ToolOutput::Sheet(SheetOutput::left(path, b"", Some(told)))),
                ..HostedResult::default()
            })),
            ..CodeCall::default()
        }
    }

    /// What a run adds for answers the snippet dropped stays within its bound, and names the
    /// workbook whose told text did not fit in its place.
    #[test]
    fn a_told_text_past_the_bound_names_its_workbook_instead() {
        let fits = "a".repeat(MAX_TOLD_BYTES / 2);
        let too_large = "b".repeat(MAX_TOLD_BYTES / 2);
        let run = CodeOutput {
            calls: vec![
                telling_call(BOOK, &fits),
                telling_call(OTHER_BOOK, &too_large),
            ],
            ..CodeOutput::default()
        };

        let told = run.told().unwrap();

        assert!(told.contains(&fits));
        assert!(!told.contains(&too_large));
        assert!(
            told.contains(&format!("{UNTOLD_LABEL} {}.", quoted(OTHER_BOOK))),
            "{told}"
        );
    }

    /// A told text the snippet printed, as written or inside the JSON of its answer, is not
    /// added again.
    #[test_case(TOLD_TEXT.to_owned() ; "as_written")]
    #[test_case(json!({NOTE: TOLD_TEXT}).to_string() ; "inside_json")]
    fn a_told_text_the_snippet_printed_is_not_added_again(stdout: String) {
        let run = CodeOutput {
            calls: vec![telling_call(BOOK, TOLD_TEXT)],
            stdout,
            ..CodeOutput::default()
        };

        assert_eq!(run.told(), None);
    }

    /// A call that showed the model the image whose data is `data`.
    fn imaging_call(data: usize) -> CodeCall {
        let source = ImageSource::new(ImageMediaType::Png, data.to_string().into());
        CodeCall {
            hosted: Some(Box::new(HostedResult {
                output: Some(ToolOutput::Image {
                    source,
                    text: String::new(),
                }),
                ..HostedResult::default()
            })),
            ..CodeCall::default()
        }
    }

    #[test]
    fn a_run_shows_only_its_latest_images_and_counts_the_rest() {
        let made = MAX_RUN_IMAGES + EXTRA_IMAGES;
        let run = CodeOutput {
            calls: (0..made).map(imaging_call).collect(),
            ..CodeOutput::default()
        };
        let (shown, dropped) = run.images();
        let shown: Vec<&str> = shown
            .iter()
            .map(|image| image.data().unwrap().as_ref())
            .collect();
        let latest: Vec<String> = (EXTRA_IMAGES..made).map(|data| data.to_string()).collect();
        assert_eq!(shown, latest);
        assert_eq!(dropped, EXTRA_IMAGES);
        assert!(
            run.model_text()
                .contains(&counted(EXTRA_IMAGES, IMAGE_NOUN)),
            "{}",
            run.model_text()
        );
    }

    /// Rejections nothing awaited are listed however the run ended, after why it failed.
    #[test_case(CodeOutcome::Completed ; "completed")]
    #[test_case(CodeOutcome::Cancelled ; "cancelled")]
    fn unobserved_rejections_are_listed_however_the_run_ended(outcome: CodeOutcome) {
        let run = CodeOutput {
            outcome,
            unobserved: Unobserved {
                rejections: vec![UnobservedRejection {
                    name: REJECTION_NAME.to_owned(),
                    message: REJECTION_MESSAGE.to_owned(),
                    code: Some(REJECTION_CODE.to_owned()),
                }],
                more: MORE_REJECTIONS,
            },
            ..CodeOutput::default()
        };
        let listed = format!(
            "{UNOBSERVED_LABEL}\n- {REJECTION_NAME} ({REJECTION_CODE}): {REJECTION_MESSAGE}\n- and {MORE_REJECTIONS} more"
        );
        assert!(run.model_text().ends_with(&listed), "{}", run.model_text());
    }

    /// The row of a call its module refused to plan adds nothing to what the model reads.
    #[test_case(None, false ; "by_its_module")]
    #[test_case(Some(ToolFailure::Denied), true ; "by_the_gateway")]
    fn the_model_reads_of_a_refused_call(failure: Option<ToolFailure>, listed: bool) {
        let thrown = CodeOutput {
            outcome: CodeOutcome::Raised {
                kind: REJECTION_NAME.to_owned(),
                message: Refusal::Gone.to_string(),
                code: None,
                suggestions: Vec::new(),
            },
            ..CodeOutput::default()
        };
        let shown = CodeOutput {
            calls: vec![CodeCall {
                status: CodeCallStatus::Refused,
                failure,
                error: Some(Refusal::Gone.to_string()),
                refusal: Some(Box::new(Refusal::Gone)),
                ..CodeCall::default()
            }],
            ..thrown.clone()
        };
        assert_eq!(shown.model_text() != thrown.model_text(), listed);
    }

    /// Outputs saved while snippets ran as Python carried repair fields, and still load.
    #[test]
    fn an_output_saved_with_python_repairs_loads() {
        let saved = json!({"code": "x", "outcome": {"status": "completed"}, "repairs": ["r"], "ran_as": "x"});
        let output: CodeOutput = serde_json::from_value(saved).expect("loads");
        assert_eq!(output.code, "x");
    }

    const SEARCH: &str = "history.search";

    #[test_case("search", json!({"query": "flaky", "limit": 5}), "history.search({\"query\":\"flaky\",\"limit\":5})" ; "options")]
    #[test_case("search", json!(null), "history.search()" ; "no_arguments")]
    #[test_case("", json!({}), "history.search()" ; "named_by_server_and_tool")]
    #[test_case("search", json!(["a"]), "history.search([\"a\"])" ; "not_an_object")]
    fn a_call_is_written_as_the_snippet_made_it(called_as: &str, input: Value, expected: &str) {
        let call = CodeCall {
            server: "history".to_owned(),
            tool: "search".to_owned(),
            called_as: match called_as {
                "" => String::new(),
                _ => SEARCH.to_owned(),
            },
            input,
            ..CodeCall::default()
        };
        assert_eq!(
            format!("{}{}", call.written_name(), call.written_arguments()),
            expected
        );
        assert_eq!(written_call(&call.written_name(), &call.input), expected);
    }

    const LONG_STATEMENT: &str = "const rows = records.toSorted((a, b) => a.when.localeCompare(b.when) || a.who.localeCompare(b.who));";

    #[test_case("return rows.length", "return rows.length" ; "one_line")]
    #[test_case("const rows = load();\nreturn rows.length", "const rows = load(); · 2 lines" ; "several_lines")]
    #[test_case("// tally\n\nconst rows = load();\nreturn rows.length", "const rows = load(); · 4 lines" ; "after_comments_and_blanks")]
    #[test_case("```ts\nconst rows = load();\n```", "const rows = load(); · 3 lines" ; "inside_a_fence")]
    #[test_case("// only\n// comments", "2 lines" ; "nothing_but_comments")]
    fn a_snippet_without_calls_reads_as_its_first_statement(code: &str, expected: &str) {
        assert_eq!(snippet_summary(code), expected);
    }

    #[test]
    fn a_long_first_statement_is_cut_before_the_line_count() {
        let summary = snippet_summary(&format!("{LONG_STATEMENT}\nrows"));
        let (statement, count) = summary.split_once(SUMMARY_SEPARATOR).unwrap();
        assert_eq!(statement.chars().count(), MAX_SNIPPET_PREVIEW_CHARS + 1);
        assert!(statement.ends_with(ELLIPSIS), "{summary}");
        assert_eq!(count, counted(2, LINE_NOUN));
    }

    /// Calls saved before helpers were marked load as server calls, and a marked one loads as it
    /// was.
    #[test_case(json!({"server": "s", "tool": "t", "input": {}, "status": "success"}), None ; "saved_before_helpers")]
    #[test_case(json!({"server": "s", "tool": "t", "input": {}, "status": "success", "helper": "rerank"}), Some(McpHelper::Decision(DecisionHelper::Rerank)) ; "rerank")]
    #[test_case(json!({"server": "s", "tool": "t", "input": {}, "status": "success", "helper": "decide"}), Some(McpHelper::Decision(DecisionHelper::Decide)) ; "decide")]
    #[test_case(json!({"server": "s", "tool": "t", "input": {}, "status": "success", "helper": "sessions"}), Some(McpHelper::History(HistoryHelper::Sessions)) ; "history")]
    fn a_stored_call_keeps_its_helper(stored: Value, helper: Option<McpHelper>) {
        let call: CodeCall = serde_json::from_value(stored).unwrap();
        assert_eq!(call.helper, helper);
        let again: CodeCall = serde_json::from_value(serde_json::to_value(&call).unwrap()).unwrap();
        assert_eq!(again, call);
    }
}
