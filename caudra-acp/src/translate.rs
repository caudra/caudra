use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_client_protocol_schema::v1::{
    BlobResourceContents, CompactionId, CompactionStatus, CompactionUpdate, Content, ContentBlock,
    ContentChunk, Cost, Diff, EmbeddedResource, EmbeddedResourceResource, ImageContent, Meta,
    Notice, NoticeSeverity, Plan, PlanEntry, PlanEntryPriority, PlanEntryStatus, PromptResponse,
    ResourceLink, SessionInfoUpdate, SessionUpdate, StopReason, TextContent, ToolCall,
    ToolCallContent, ToolCallId, ToolCallLocation, ToolCallStatus, ToolCallUpdate,
    ToolCallUpdateFields, ToolKind, Usage, UsageUpdate,
};
use caudra_agent::mentions;
use caudra_agent::restart::is_task_nudge;
use caudra_agent::session::anchor::ThoughtRuns;
use caudra_agent::tools::ToolRegistry;
use caudra_agent::types::{
    TodoItem, TodoPriority, TodoStatus, ToolDoneEvent, ToolOutput, ToolStartEvent,
    TurnCompleteEvent,
};
use caudra_agent::{DoneReason, History};
use caudra_providers::{
    ContentBlock as MsgBlock, DocumentSource, ImageMediaType, ImageSource, Message, PDF_MEDIA_TYPE,
    Role as MsgRole, TokenUsage, add_cost,
};
use caudra_storage::id::MessageId;
use caudra_storage::media::MediaStore;
use caudra_storage::tool_calls::{Provenance, ToolCallRecord};
use caudra_storage::tool_ledger::ToolOutcome;
use serde_json::{Map, Value, json};
use tracing::warn;
use url::Url;

use crate::paste;
use crate::structured::{
    self, ABANDONED, ANNOTATION, MODEL, OUTCOME, PROVENANCE, RESULT_TOKENS, REVISED,
    STRUCTURED_ONLY, THINKING,
};
use crate::turn::{META_DURATION_MS, META_USAGE, PromptIdentity};

/// Where Caudra's own fields live in an ACP `_meta`.
pub(crate) const META_NAMESPACE: &str = "caudra";
pub(crate) const MESSAGE_INDEX: &str = "messageIndex";
pub(crate) const MESSAGE_ID: &str = "messageId";
pub(crate) const META_RETRY: &str = "retry";
pub(crate) const META_ATTEMPT: &str = "attempt";
pub(crate) const META_DELAY_MS: &str = "delayMs";
pub(crate) const RETRY_TITLE: &str = "Retrying request, attempt";
/// The tool a call ran, which the title and kind only describe.
pub(crate) const META_TOOL_NAME: &str = "toolName";
/// The commission an update's output was produced for.
pub(crate) const META_COMMISSION: &str = "commission";
/// The commission a peer's report or outcome is about, on the user message that delivered it.
pub(crate) const META_PEER_COMMISSION: &str = "peerCommission";
/// The PDFs a user's message carried, under [`META_NAMESPACE`].
pub(crate) const META_DOCUMENTS: &str = "documents";
/// What a call still open when its turn ended reports.
pub(crate) const CANCELLED_TOOL_TEXT: &str = "Cancelled";
/// A thinking block's id is its message's id, this, and its position.
pub(crate) const THOUGHT_ID_INFIX: &str = ":thought:";
const RAW_STDOUT: &str = "stdout";
const RAW_STDERR: &str = "stderr";
const RAW_EXIT_CODE: &str = "exitCode";
const MIN_FENCE_LEN: usize = 3;
/// Model pricing is quoted in US dollars, so that is the reported currency.
const CURRENCY: &str = "USD";
/// `_meta` keys mirroring the ACP `Usage` field names, so a client reading
/// either source sees the same spelling and the same numbers.
const META_INPUT_TOKENS: &str = "inputTokens";
const META_OUTPUT_TOKENS: &str = "outputTokens";
const META_TOTAL_TOKENS: &str = "totalTokens";
const META_CACHED_READ_TOKENS: &str = "cachedReadTokens";
const META_CACHED_WRITE_TOKENS: &str = "cachedWriteTokens";
/// Cost has no home in ACP's `Usage`, and it is the number a spend cap needs.
const META_COST_USD: &str = "costUsd";

/// File-level tools report a location so the client can follow along. Directory
/// scoped tools (glob, grep, list) and commands (bash) target no single file.
const FILE_TOOLS: &[&str] = &[
    "read",
    "write",
    "edit",
    "multiedit",
    "edit_lines",
    "insert_lines",
    "file_edit",
    "file_read",
    "file_write",
    "file_index",
    "view_image",
];

/// Zed renders tool output as markdown, so bare text loses its newlines.
/// We wrap it in a backtick fence (longer than any run inside the text)
/// to keep the original formatting.
fn fenced(text: &str) -> String {
    let longest_backtick_run = text
        .split(|c: char| c != '`')
        .map(str::len)
        .max()
        .unwrap_or(0);
    let fence = "`".repeat(MIN_FENCE_LEN.max(longest_backtick_run + 1));
    format!("{fence}\n{text}\n{fence}")
}

pub fn tool_kind(registry: &ToolRegistry, name: &str) -> ToolKind {
    let entry = match registry.get(name) {
        Some(e) => e,
        None => return ToolKind::Other,
    };
    entry
        .tool
        .tool_kind()
        .map(parse_tool_kind)
        .unwrap_or(ToolKind::Other)
}

fn parse_tool_kind(s: &str) -> ToolKind {
    match s {
        "read" => ToolKind::Read,
        "edit" => ToolKind::Edit,
        "delete" => ToolKind::Delete,
        "move" => ToolKind::Move,
        "search" => ToolKind::Search,
        "execute" => ToolKind::Execute,
        "think" => ToolKind::Think,
        "fetch" => ToolKind::Fetch,
        "switch_mode" => ToolKind::SwitchMode,
        _ => ToolKind::Other,
    }
}

/// Tool calls the client was told about and that have not finished, by id,
/// with the tool each runs.
pub type OpenCalls = HashMap<String, Arc<str>>;

/// Names the chunks of one assistant message. Text carries the message's own
/// id, and each run of thinking `<id>:thought:<n>`, so a live stream and a
/// replay of the stored message number them alike.
pub struct MessageCursor {
    id: String,
    thoughts: ThoughtRuns,
    progress: bool,
    /// The model and thinking level the message's request carried, until its
    /// first chunk has said them.
    stamp: Option<Meta>,
}

impl MessageCursor {
    pub(crate) fn id(&self) -> &str {
        &self.id
    }
    pub fn new(id: String) -> Self {
        Self {
            id,
            thoughts: ThoughtRuns::default(),
            progress: false,
            stamp: None,
        }
    }

    /// A cursor whose first chunk says the message came of a request to
    /// `model` at `thinking`. A message whose model is not known says neither.
    pub fn stamped(id: String, model: &str, thinking: Option<&str>) -> Self {
        let stamp = (!model.is_empty()).then(|| {
            Meta::from_iter([(
                META_NAMESPACE.to_owned(),
                json!({ MODEL: model, THINKING: thinking }),
            )])
        });
        Self {
            stamp,
            ..Self::new(id)
        }
    }

    pub fn text(&mut self, text: &str) -> SessionUpdate {
        self.interrupt();
        let chunk = chunk(ContentBlock::Text(TextContent::new(text)), &self.id);
        SessionUpdate::AgentMessageChunk(self.stamp(chunk))
    }

    pub fn thought(&mut self, text: &str) -> SessionUpdate {
        let run = self.thoughts.chunk(text);
        self.thought_chunk(text, run)
    }

    pub(crate) fn thinking_progress(&mut self, estimated_tokens: Option<u64>) -> SessionUpdate {
        self.progress = true;
        self.progress_chunk(json!({"estimatedTokens": estimated_tokens}))
    }

    pub(crate) fn thinking_boundary(&mut self) -> Option<SessionUpdate> {
        let done = self
            .progress
            .then(|| self.progress_chunk(json!({"done": true})));
        self.interrupt();
        done
    }

    fn progress_chunk(&self, progress: Value) -> SessionUpdate {
        let mut update =
            SessionUpdate::AgentThoughtChunk(self.thought_content("", self.thoughts.chunk_index()));
        structured::extend(
            &mut update,
            json!({STRUCTURED_ONLY: true, "thinkingProgress": progress}),
        );
        update
    }

    /// A stored reasoning block, numbered as [`ThoughtRuns::block`] numbers it, which a
    /// revert's `thought` anchor resolves by too.
    pub(crate) fn thought_block(&mut self, text: &str) -> SessionUpdate {
        let run = self.thoughts.block(text);
        self.thought_chunk(text, run)
    }

    fn thought_chunk(&mut self, text: &str, run: usize) -> SessionUpdate {
        let chunk = self.thought_content(text, run);
        SessionUpdate::AgentThoughtChunk(self.stamp(chunk))
    }

    fn thought_content(&self, text: &str, run: usize) -> ContentChunk {
        let id = format!("{}{THOUGHT_ID_INFIX}{run}", self.id);
        chunk(ContentBlock::Text(TextContent::new(text)), &id)
    }

    fn stamp(&mut self, chunk: ContentChunk) -> ContentChunk {
        match self.stamp.take() {
            Some(stamp) => chunk.meta(stamp),
            None => chunk,
        }
    }

    /// Something other than thinking came between, so the next thought is a
    /// new block.
    pub fn interrupt(&mut self) {
        self.progress = false;
        self.thoughts.interrupt();
    }
}

fn chunk(content: ContentBlock, message_id: &str) -> ContentChunk {
    ContentChunk::new(content).message_id(message_id)
}

/// A prompt stored under `message_id` as a replay of the stored conversation
/// shows it, without its PDFs: its text, then its images, read back from
/// `store` when they carry no bytes. Its PDFs, mentioned ones included,
/// follow as [`documents_update`] once the agent stores them.
pub(crate) fn prompt_echo(
    message_id: MessageId,
    text: &str,
    images: &[ImageSource],
    store: &MediaStore,
) -> Vec<SessionUpdate> {
    let id = message_id.to_string();
    let mut blocks = Vec::new();
    push_text(&mut blocks, text, 0, &[]);
    blocks.extend(images.iter().map(|image| {
        let mut source = image.clone();
        let _ = source.store_in(store);
        image_block(&source, Some(store))
    }));
    user_blocks(blocks, &id)
}

/// The PDFs a user's message carried, as one empty chunk whose `_meta` lists
/// them without their bytes, which a client fetches from the media store.
/// Only a structured client reads that list, so no other is sent the chunk.
pub(crate) fn documents_update(
    documents: &[DocumentSource],
    message_id: &str,
) -> Option<SessionUpdate> {
    (!documents.is_empty()).then(|| {
        let meta = Meta::from_iter([(
            META_NAMESPACE.to_owned(),
            json!({ META_DOCUMENTS: documents, STRUCTURED_ONLY: true }),
        )]);
        SessionUpdate::UserMessageChunk(
            chunk(ContentBlock::Text(TextContent::new("")), message_id).meta(meta),
        )
    })
}

fn image_content(source: &ImageSource, data: &str) -> ContentBlock {
    let mut content = ImageContent::new(data.to_owned(), mime_type(&source.media_type));
    if let Some(media) = source.stored() {
        content.meta = Some(Meta::from_iter([(
            META_NAMESPACE.into(),
            json!({"media": media}),
        )]));
    }
    ContentBlock::Image(content)
}

/// The text of a user's prompt, as a replay shows it, under the id it is
/// stored with.
pub(crate) fn user_text(text: &str, message_id: &str) -> SessionUpdate {
    SessionUpdate::UserMessageChunk(chunk(
        ContentBlock::Text(TextContent::new(text)),
        message_id,
    ))
}

/// The commission a peer's message reports on or says the outcome of, which the owner watches
/// from it.
fn reported_commission(msg: &Message) -> Option<&str> {
    let commission = msg.peer_event.as_ref()?.commission.as_deref()?;
    (commission.report.is_some() || commission.outcome.is_some()).then_some(commission.id.as_str())
}

fn tool_meta(name: &str) -> Meta {
    Meta::from_iter([(META_NAMESPACE.to_owned(), json!({ META_TOOL_NAME: name }))])
}

fn call_update(id: &str, name: Option<&str>, fields: ToolCallUpdateFields) -> SessionUpdate {
    let update = ToolCallUpdate::new(ToolCallId::from(id.to_owned()), fields);
    SessionUpdate::ToolCallUpdate(match name {
        Some(name) => update.meta(tool_meta(name)),
        None => update,
    })
}

/// ACP treats `tool_call` as the creation and `tool_call_update` as a change to
/// one that exists, so a call is announced exactly once. Announcement waits for
/// the arguments to reveal a title, because a card labelled with the bare tool
/// name tells the user nothing, and clients that read the creation alone would
/// never learn what the call actually does.
///
/// The call is still `Pending`: only its title has firmed up.
pub fn tool_preview(
    registry: &ToolRegistry,
    id: &str,
    name: &str,
    preview: String,
    first: bool,
) -> SessionUpdate {
    if !first {
        return call_update(id, Some(name), ToolCallUpdateFields::new().title(preview));
    }
    SessionUpdate::ToolCall(
        ToolCall::new(ToolCallId::from(id.to_string()), preview)
            .kind(tool_kind(registry, name))
            .status(ToolCallStatus::Pending)
            .meta(tool_meta(name)),
    )
}

pub fn tool_start(
    registry: &ToolRegistry,
    event: &ToolStartEvent,
    cwd: &Path,
    home: Option<&Path>,
    first: bool,
) -> SessionUpdate {
    let locations = tool_locations(&event.tool, event.raw_input.as_ref(), cwd, home);
    let id = ToolCallId::from(event.id.clone());

    if first {
        let mut call = ToolCall::new(id, event.summary.clone())
            .kind(tool_kind(registry, &event.tool))
            .status(ToolCallStatus::InProgress)
            .locations(locations)
            .meta(tool_meta(&event.tool));
        if let Some(raw) = &event.raw_input {
            call = call.raw_input(raw.clone());
        }
        return SessionUpdate::ToolCall(call);
    }

    let mut fields = ToolCallUpdateFields::new()
        .status(ToolCallStatus::InProgress)
        .title(event.summary.clone());
    if let Some(raw) = &event.raw_input {
        fields = fields.raw_input(raw.clone());
    }
    if !locations.is_empty() {
        fields = fields.locations(locations);
    }
    SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(id, fields).meta(tool_meta(&event.tool)))
}

/// File locations the tool call touches, per ACP "Following the Agent". The
/// client expects absolute paths, so `~` and relative paths are resolved
/// against the session's home and cwd.
fn tool_locations(
    tool: &str,
    raw_input: Option<&serde_json::Value>,
    cwd: &Path,
    home: Option<&Path>,
) -> Vec<ToolCallLocation> {
    if !FILE_TOOLS.contains(&tool) {
        return Vec::new();
    }
    let Some(raw) = raw_input else {
        return Vec::new();
    };
    let Some(path) = input_path(raw) else {
        return Vec::new();
    };
    let Some(resolved) = resolve_path(path, cwd, home) else {
        return Vec::new();
    };
    vec![location(resolved, input_line(tool, raw))]
}

/// The target file under the native or legacy schema spelling.
fn input_path(raw_input: &serde_json::Value) -> Option<&str> {
    raw_input
        .get("path")
        .or_else(|| raw_input.get("file_path"))
        .or_else(|| raw_input.get("filePath"))?
        .as_str()
        .filter(|s| !s.is_empty())
}

/// `~`, `~/x`, and relative paths become absolute; other `~` spellings
/// (`~user`) have no expansion. ACP clients require absolute paths in
/// locations, so anything unresolvable yields None instead of a bogus path.
fn resolve_path(raw: &str, cwd: &Path, home: Option<&Path>) -> Option<PathBuf> {
    if raw.starts_with('~') {
        if raw == "~" {
            return home.map(Path::to_path_buf);
        }
        let rest = raw.strip_prefix("~/")?;
        return home.map(|h| h.join(rest));
    }
    let p = Path::new(raw);
    Some(if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    })
}

/// The line a tool call focuses on, when its input says so. ACP `line` is
/// 0-based (Zed uses it as a buffer row), but tool inputs are 1-based.
fn input_line(tool: &str, raw_input: &serde_json::Value) -> Option<u32> {
    let key = match tool {
        "read" | "file_read" => "offset",
        "edit_lines" => "start",
        // insert_lines writes *after* `line`, so the new text's 0-based row
        // is the raw value itself, and 0 (insert at the top) is valid.
        "insert_lines" => return raw_input.get("line").and_then(as_number),
        _ => return None,
    };
    raw_input.get(key).and_then(as_line).map(|l| l - 1)
}

fn as_line(v: &serde_json::Value) -> Option<u32> {
    as_number(v).filter(|&l| l >= 1)
}

/// raw_input is pre-validation, so models sometimes send numbers as strings.
fn as_number(v: &serde_json::Value) -> Option<u32> {
    let n = v
        .as_u64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))?;
    u32::try_from(n).ok()
}

fn location(path: PathBuf, line: Option<u32>) -> ToolCallLocation {
    let mut loc = ToolCallLocation::new(path);
    if let Some(l) = line {
        loc = loc.line(l);
    }
    loc
}

/// A finished call's location comes from what it wrote. File tools already
/// reported that path at start, sometimes with a line, and an update replaces
/// locations instead of merging them, so re-reporting would drop the line the
/// client is following. Paths are already absolute (the plugins abspath them),
/// so resolve_path is a no-op here; it only guards against a relative slip.
fn done_locations(event: &ToolDoneEvent, cwd: &Path, home: Option<&Path>) -> Vec<ToolCallLocation> {
    if event.is_error || FILE_TOOLS.contains(&&*event.tool) {
        return Vec::new();
    }
    event
        .written_paths()
        .filter_map(|path| resolve_path(path, cwd, home))
        .map(|path| location(path, None))
        .collect()
}

pub fn tool_output(id: &str, name: Option<&str>, content: &str) -> SessionUpdate {
    let fields = ToolCallUpdateFields::new().content(vec![ToolCallContent::Content(Content::new(
        ContentBlock::Text(TextContent::new(fenced(content))),
    ))]);
    call_update(id, name, fields)
}

/// A call the turn ended or was cancelled under before it finished, which a
/// client would otherwise keep showing as running.
/// A call a terminal runs, as it moves on. It never announces the call,
/// which its stored message does, so whichever lands first leaves the card
/// as far on as the other said.
pub fn tool_status(id: &str, name: Option<&str>, status: ToolCallStatus) -> SessionUpdate {
    call_update(id, name, ToolCallUpdateFields::new().status(status))
}

pub(crate) fn tool_delta(id: &str, name: &str) -> SessionUpdate {
    call_update(id, Some(name), ToolCallUpdateFields::new())
}

pub fn tool_cancelled(id: &str, name: &str) -> SessionUpdate {
    let fields = ToolCallUpdateFields::new()
        .status(ToolCallStatus::Failed)
        .content(vec![ToolCallContent::Content(Content::new(
            ContentBlock::Text(TextContent::new(CANCELLED_TOOL_TEXT)),
        ))]);
    let mut update = call_update(id, Some(name), fields);
    structured::extend(
        &mut update,
        json!({ OUTCOME: ToolOutcome::Cancelled.storage_name() }),
    );
    update
}

/// Settles every call in `open`, in id order.
pub fn cancel_open_calls(open: &mut OpenCalls) -> Vec<SessionUpdate> {
    let mut calls: Vec<_> = open.drain().collect();
    calls.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    calls
        .iter()
        .map(|(id, name)| tool_cancelled(id, name))
        .collect()
}

/// A shell's streams and exit code as the structured output a client reads,
/// any other output as the text the model read, its paths named from `cwd`.
fn raw_output(output: &ToolOutput, cwd: &Path) -> Option<Value> {
    if let ToolOutput::Shell(shell) = output {
        return Some(json!({
            RAW_STDOUT: shell.stdout,
            RAW_STDERR: shell.stderr,
            RAW_EXIT_CODE: shell.exit_code,
        }));
    }
    let text = output.as_text_in(cwd);
    (!text.is_empty()).then_some(Value::String(text))
}

pub fn tool_done(event: &ToolDoneEvent, cwd: &Path, home: Option<&Path>) -> SessionUpdate {
    let status = if event.is_error {
        ToolCallStatus::Failed
    } else {
        ToolCallStatus::Completed
    };

    let content = match &event.output {
        ToolOutput::Diff {
            path,
            before,
            after,
            ..
        } => {
            let diff = if before.is_empty() {
                Diff::new(path.as_str(), after.clone())
            } else {
                Diff::new(path.as_str(), after.clone()).old_text(before.clone())
            };
            vec![ToolCallContent::Diff(diff)]
        }
        _ => {
            let text = event.output.as_text_in(cwd);
            if text.is_empty() {
                vec![]
            } else {
                vec![ToolCallContent::Content(Content::new(ContentBlock::Text(
                    TextContent::new(fenced(&text)),
                )))]
            }
        }
    };

    let mut fields = ToolCallUpdateFields::new().status(status).content(content);
    if let Some(raw) = raw_output(&event.output, cwd) {
        fields = fields.raw_output(raw);
    }

    let locations = done_locations(event, cwd, home);
    if !locations.is_empty() {
        fields = fields.locations(locations);
    }

    let mut update = call_update(&event.id, Some(&event.tool), fields);
    structured::extend(&mut update, settlement(event));
    update
}

/// How a finished call ended, how long it ran, and the token estimate its
/// card quotes, as a structured client reads them. A call that ended well
/// states no outcome, and one its dispatch never timed, such as a refused
/// repeat, states no duration.
fn settlement(event: &ToolDoneEvent) -> Value {
    ended(
        Some(event.outcome()),
        event.timed_ms(),
        event.accounting.result_tokens,
    )
    .into()
}

/// What `record` kept of a stored call, as the call's live updates said it.
/// Only an adoption or an abandonment is replayed: `early` describes a
/// start, and a replayed call has ended.
pub(crate) fn recorded(record: &ToolCallRecord) -> Map<String, Value> {
    let mut fields = ended(record.outcome, record.duration_ms, record.result_tokens);
    if let Some(annotation) = &record.annotation {
        fields.insert(ANNOTATION.to_owned(), annotation.as_str().into());
    }
    if let Some(provenance) = record
        .provenance
        .filter(|provenance| *provenance != Provenance::Early)
    {
        fields.insert(PROVENANCE.to_owned(), json!(provenance));
    }
    if record.revised {
        fields.insert(REVISED.to_owned(), true.into());
    }
    if let Some(abandonment) = &record.abandoned {
        fields.insert(ABANDONED.to_owned(), json!(abandonment));
    }
    fields
}

/// [`settlement`] from what was kept of a call: its outcome when it did not
/// end well, how long it ran when that was timed, and the estimate its card
/// quotes when it quotes one.
fn ended(
    outcome: Option<ToolOutcome>,
    duration_ms: Option<u64>,
    result_tokens: Option<u32>,
) -> Map<String, Value> {
    let mut fields = Map::new();
    if let Some(outcome) = outcome.filter(|outcome| outcome.is_error()) {
        fields.insert(OUTCOME.to_owned(), outcome.storage_name().into());
    }
    if let Some(duration_ms) = duration_ms {
        fields.insert(META_DURATION_MS.to_owned(), duration_ms.into());
    }
    if let Some(result_tokens) = result_tokens {
        fields.insert(RESULT_TOKENS.to_owned(), result_tokens.into());
    }
    fields
}

pub fn map_done_reason(reason: DoneReason) -> StopReason {
    match reason {
        DoneReason::EndTurn => StopReason::EndTurn,
        DoneReason::MaxTokens => StopReason::MaxTokens,
        DoneReason::MaxTurns => StopReason::MaxTurnRequests,
        DoneReason::Cancelled => StopReason::Cancelled,
        DoneReason::Refusal => StopReason::Refusal,
    }
}

/// One prompt spans however many provider calls the agent loop needs, and each
/// reports its own `TurnComplete`. The client bills the prompt, so the shares
/// accumulate here until the turn ends.
#[derive(Default)]
pub struct TurnSpend {
    usage: TokenUsage,
    cost: Option<f64>,
}

impl TurnSpend {
    pub fn add(&mut self, event: &TurnCompleteEvent) {
        self.usage += event.usage;
        add_cost(&mut self.cost, event.cost);
    }

    /// Reports the turn both ways on purpose: `usage` is the ACP field, but it
    /// rides an unstable feature the spec may change or drop, while `_meta` is
    /// stable extensibility any client can read. Both carry the same numbers,
    /// which `_meta.caudra` repeats beside the prompt's id and duration.
    pub(crate) fn into_response(self, stop: StopReason, prompt: &PromptIdentity) -> PromptResponse {
        let input = self.usage.input;
        let output = self.usage.output;
        let cached_read = self.usage.cache_read;
        let cached_write = self.usage.cache_creation;
        let total = input + output + cached_read + cached_write;

        let mut meta = Meta::new();
        meta.insert(META_INPUT_TOKENS.to_string(), input.into());
        meta.insert(META_OUTPUT_TOKENS.to_string(), output.into());
        meta.insert(META_TOTAL_TOKENS.to_string(), total.into());
        meta.insert(META_CACHED_READ_TOKENS.to_string(), cached_read.into());
        meta.insert(META_CACHED_WRITE_TOKENS.to_string(), cached_write.into());
        if let Some(cost) = self.cost {
            meta.insert(META_COST_USD.to_string(), cost.into());
        }
        let mut caudra = prompt.answer_meta();
        caudra.insert(META_USAGE.to_owned(), Value::Object(meta.clone()));
        meta.insert(META_NAMESPACE.to_owned(), Value::Object(caudra));

        let usage = Usage::new(total, input, output)
            .cached_read_tokens(cached_read)
            .cached_write_tokens(cached_write);

        PromptResponse::new(stop).usage(usage).meta(meta)
    }
}

/// The agent's todo list is what ACP calls a plan. `Cancelled` has no ACP
/// spelling, and reporting it as completed would claim work that never
/// happened, so those entries are dropped rather than misreported.
pub fn plan_update(output: &ToolOutput) -> Option<SessionUpdate> {
    let ToolOutput::TodoList(items) = output else {
        return None;
    };
    Some(plan(items))
}

/// The plan `items` spell, by the rules of [`plan_update`].
pub(crate) fn plan(items: &[TodoItem]) -> SessionUpdate {
    let entries = items
        .iter()
        .filter_map(|item| {
            let status = match item.status {
                TodoStatus::Pending => PlanEntryStatus::Pending,
                TodoStatus::InProgress => PlanEntryStatus::InProgress,
                TodoStatus::Completed => PlanEntryStatus::Completed,
                TodoStatus::Cancelled => return None,
            };
            let priority = match item.priority {
                TodoPriority::High => PlanEntryPriority::High,
                TodoPriority::Medium => PlanEntryPriority::Medium,
                TodoPriority::Low => PlanEntryPriority::Low,
            };
            Some(PlanEntry::new(item.content.clone(), priority, status))
        })
        .collect();
    SessionUpdate::Plan(Plan::new(entries))
}

/// Per ACP "Session Usage Updates": the current context gauge plus the
/// session's cumulative cost. Each turn's event only carries its own turn's
/// share, so the caller tracks the running total across turns.
pub fn usage_update(event: &TurnCompleteEvent, cost_total: Option<f64>) -> SessionUpdate {
    context_usage(event.context_used(), event.context_window, cost_total)
}

/// The gauge and spend as they stand, `used` of a `size` token window.
pub fn context_usage(used: u32, size: u32, cost_total: Option<f64>) -> SessionUpdate {
    let mut update = UsageUpdate::new(u64::from(used), u64::from(size));
    if let Some(cost) = cost_total {
        update = update.cost(Cost::new(cost, CURRENCY));
    }
    SessionUpdate::UsageUpdate(update)
}

/// The session's name, and when the session last changed when that is known.
pub fn session_info(title: String, updated_at: Option<String>) -> SessionInfoUpdate {
    let update = SessionInfoUpdate::new().title(title);
    match updated_at {
        Some(updated_at) => update.updated_at(updated_at),
        None => update,
    }
}

/// Where compaction `id` stands; `error` says why a failed one failed.
pub fn compaction_update(
    id: &CompactionId,
    status: CompactionStatus,
    error: Option<String>,
) -> SessionUpdate {
    let mut update = CompactionUpdate::new(id.clone(), status);
    if let Some(error) = error {
        update = update.error(error);
    }
    SessionUpdate::CompactionUpdate(update)
}

/// How a compaction ended, from how the run that carried it did.
pub fn compaction_outcome(reason: &DoneReason) -> CompactionStatus {
    match reason {
        DoneReason::Cancelled => CompactionStatus::Cancelled,
        DoneReason::EndTurn
        | DoneReason::MaxTokens
        | DoneReason::MaxTurns
        | DoneReason::Refusal => CompactionStatus::Completed,
    }
}

/// A provider request failed and is retried after `delay_ms`.
pub fn retry_notice(attempt: u32, message: String, delay_ms: u64) -> SessionUpdate {
    let meta = Meta::from_iter([(
        META_NAMESPACE.to_owned(),
        json!({ META_RETRY: { META_ATTEMPT: attempt, META_DELAY_MS: delay_ms } }),
    )]);
    let notice = Notice::new(NoticeSeverity::Warning, format!("{RETRY_TITLE} {attempt}"))
        .description(message)
        .meta(meta);
    SessionUpdate::Notice(notice)
}

/// The id each message of `history` was committed under: the group its
/// items share, which is also the id its live chunks carried. A history whose
/// items do not line up with its messages has none.
fn message_ids(history: &History) -> Option<Vec<MessageId>> {
    message_spans(history).map(|spans| spans.into_iter().map(|(id, _)| id).collect())
}

/// Each message of `history` as the id it was committed under and how many
/// items it holds, which grows as a message gains items.
pub fn message_spans(history: &History) -> Option<Vec<(MessageId, usize)>> {
    let spans: Vec<_> = history
        .active_items()
        .chunk_by(|a, b| a.group_id == b.group_id)
        .map(|group| (group[0].group_id, group.len()))
        .collect();
    (spans.len() == history.len()).then_some(spans)
}

pub fn replay_history(
    registry: &ToolRegistry,
    history: &History,
    cwd: &Path,
    home: Option<&Path>,
    media: Option<&MediaStore>,
) -> Vec<SessionUpdate> {
    replay_history_from(registry, history, cwd, home, media, 0)
}

/// What [`replay_history`] shows of the messages from index `from` on.
pub fn replay_history_from(
    registry: &ToolRegistry,
    history: &History,
    cwd: &Path,
    home: Option<&Path>,
    media: Option<&MediaStore>,
    from: usize,
) -> Vec<SessionUpdate> {
    replay_messages(
        registry,
        history,
        cwd,
        home,
        media,
        from..history.len(),
        ReplayOf::Session(Media::Inline),
    )
    .0
}

/// Whether a replay carries its stored images inline, or leaves their data
/// out for clients that fetch them by the hash it names.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Media {
    Inline,
    Referenced,
}

/// What [`replay_history_from`] shows of a task's conversation.
pub(crate) fn replay_task_history_from(
    registry: &ToolRegistry,
    history: &History,
    cwd: &Path,
    home: Option<&Path>,
    media: Option<&MediaStore>,
    from: usize,
) -> Vec<SessionUpdate> {
    let task = ReplayOf::Task { indexed: false };
    replay_messages(
        registry,
        history,
        cwd,
        home,
        media,
        from..history.len(),
        task,
    )
    .0
}

/// Whose conversation a replay shows: a session's, carrying its images as it says, or a
/// task's, whose updates may each name the index of their message.
#[derive(Clone, Copy)]
enum ReplayOf {
    Session(Media),
    Task { indexed: bool },
}

/// What [`replay_task_history_from`] shows, each update naming the index of
/// its message, and how many of its updates are shown once each message is.
pub(crate) fn replay_history_indexed(
    registry: &ToolRegistry,
    history: &History,
    cwd: &Path,
    home: Option<&Path>,
    media: Option<&MediaStore>,
    from: usize,
) -> (Vec<SessionUpdate>, Vec<usize>) {
    let task = ReplayOf::Task { indexed: true };
    replay_messages(
        registry,
        history,
        cwd,
        home,
        media,
        from..history.len(),
        task,
    )
}

/// What [`replay_history`] shows of the messages `shown`, and how many of its
/// updates are shown once each message up to the end of `shown` is.
pub(crate) fn replay_history_ends(
    registry: &ToolRegistry,
    history: &History,
    cwd: &Path,
    home: Option<&Path>,
    media: Option<&MediaStore>,
    inline: Media,
    shown: Range<usize>,
) -> (Vec<SessionUpdate>, Vec<usize>) {
    replay_messages(
        registry,
        history,
        cwd,
        home,
        media,
        shown,
        ReplayOf::Session(inline),
    )
}

/// The messages before `shown` are not translated, only read for the tools
/// their calls ran, which a result shown later names.
fn replay_messages(
    registry: &ToolRegistry,
    history: &History,
    cwd: &Path,
    home: Option<&Path>,
    media: Option<&MediaStore>,
    shown: Range<usize>,
    of: ReplayOf,
) -> (Vec<SessionUpdate>, Vec<usize>) {
    let mut ends = Vec::with_capacity(shown.end);
    let ids = message_ids(history);
    let indexed = matches!(of, ReplayOf::Task { indexed: true });
    let mut replay = Replay {
        registry,
        cwd,
        home,
        media,
        inline: match of {
            ReplayOf::Session(inline) => inline,
            ReplayOf::Task { .. } => Media::Inline,
        },
        task: matches!(of, ReplayOf::Task { .. }),
        names: HashMap::new(),
        updates: Vec::new(),
    };
    for (index, msg) in history.as_slice()[..shown.end].iter().enumerate() {
        if index < shown.start {
            replay.name_calls(msg);
            ends.push(0);
            continue;
        }
        let id = ids
            .as_ref()
            .map_or_else(MessageId::generate, |ids| ids[index])
            .to_string();
        let before = replay.updates.len();
        match msg.role {
            MsgRole::User => replay.user(msg, &id),
            MsgRole::Assistant => replay.assistant(msg, id.clone()),
        }
        if indexed {
            for update in &mut replay.updates[before..] {
                let mut fields = json!({ MESSAGE_INDEX: index });
                if matches!(update, SessionUpdate::ToolCall(_)) {
                    fields[MESSAGE_ID] = json!(id);
                }
                structured::extend(update, fields);
            }
        }
        ends.push(replay.updates.len());
    }
    (replay.updates, ends)
}

struct Replay<'a> {
    registry: &'a ToolRegistry,
    cwd: &'a Path,
    home: Option<&'a Path>,
    /// Where the images a restored session references are read back from,
    /// since the protocol carries them inline.
    media: Option<&'a MediaStore>,
    inline: Media,
    /// The conversation is a task's, whose prompt can be the reminder a restart wrote.
    task: bool,
    /// The tool each replayed call ran, which its result names again.
    names: HashMap<&'a str, &'a str>,
    updates: Vec<SessionUpdate>,
}

/// `source` as the protocol carries it, inline, read back from `media` when
/// it is stored; a note says so when it cannot be.
fn image_block(source: &ImageSource, media: Option<&MediaStore>) -> ContentBlock {
    let data = source.data().map(Arc::clone).or_else(|| {
        let (store, stored) = (media?, source.stored()?);
        store
            .base64(&stored.sha256)
            .inspect_err(|error| warn!(sha256 = %stored.sha256, %error, "stored image unreadable"))
            .ok()
            .flatten()
    });
    match data {
        Some(data) => image_content(source, &data),
        None => ContentBlock::Text(TextContent::new(source.unavailable_note())),
    }
}

/// `document` as the resource block it was attached as, read back from
/// `media`; a note says so when it cannot be.
fn document_block(document: &DocumentSource, media: &MediaStore) -> ContentBlock {
    let data = document.data.clone().or_else(|| {
        let stored = document.stored.as_ref()?;
        media
            .base64(&stored.sha256)
            .inspect_err(|error| warn!(sha256 = %stored.sha256, %error, "stored PDF unreadable"))
            .ok()
            .flatten()
    });
    match data {
        Some(data) => ContentBlock::Resource(EmbeddedResource::new(
            EmbeddedResourceResource::BlobResourceContents(
                BlobResourceContents::new(data.as_ref(), document.url.as_str())
                    .mime_type(PDF_MEDIA_TYPE.to_owned()),
            ),
        )),
        None => ContentBlock::Text(TextContent::new(document.unavailable_note())),
    }
}

/// A prompt handed back for its client to edit: its text, then its images,
/// then its PDFs. With a `root`, each line that is only an `@` mention of a
/// whole file in it comes back as a resource link, the block that line was
/// written from.
pub(crate) fn prompt_blocks(
    text: &str,
    mut paste_ranges: &[Range<usize>],
    images: &[ImageSource],
    documents: &[DocumentSource],
    media: &MediaStore,
    root: Option<&Path>,
) -> Vec<ContentBlock> {
    let mut blocks = Vec::new();
    let mut rest = 0;
    for (span, link) in root.map_or_else(Vec::new, |root| linked_files(text, root)) {
        let before = &text[rest..span.start];
        let before = before.strip_suffix('\n').unwrap_or(before);
        let after = (span.end + 1).min(text.len());
        let split = paste_ranges.partition_point(|r| r.end <= rest + before.len());
        // A paste covering the mention or its separator must remain one editable text block.
        if paste_ranges.get(split).is_some_and(|r| r.start < after) {
            continue;
        }
        push_text(&mut blocks, before, rest, &paste_ranges[..split]);
        paste_ranges = &paste_ranges[split..];
        blocks.push(ContentBlock::ResourceLink(link));
        rest = after;
    }
    push_text(&mut blocks, &text[rest..], rest, paste_ranges);
    blocks.extend(images.iter().map(|image| image_block(image, Some(media))));
    blocks.extend(
        documents
            .iter()
            .map(|document| document_block(document, media)),
    );
    blocks
}

/// Each line of `text` that is only an `@` mention of a whole file in
/// `root`: where it stands, and the link it reads as.
fn linked_files(text: &str, root: &Path) -> Vec<(Range<usize>, ResourceLink)> {
    let alone = |span: &Range<usize>| {
        (span.start == 0 || text[..span.start].ends_with('\n'))
            && (span.end == text.len() || text[span.end..].starts_with('\n'))
    };
    mentions::scan(text, |path| root.join(path).is_file())
        .into_iter()
        .filter(|(span, mention)| mention.lines.is_none() && alone(span))
        .filter_map(|(span, mention)| {
            let uri = Url::from_file_path(root.join(mention.local_path()?)).ok()?;
            Some((
                span,
                ResourceLink::new(mention.display_path(), uri.to_string()),
            ))
        })
        .collect()
}

fn push_text(blocks: &mut Vec<ContentBlock>, text: &str, base: usize, ranges: &[Range<usize>]) {
    if !text.is_empty() {
        blocks.push(ContentBlock::Text(paste::text_block(text, base, ranges)));
    }
}

/// `blocks` as the user's message `message_id` names.
pub(crate) fn user_blocks(blocks: Vec<ContentBlock>, message_id: &str) -> Vec<SessionUpdate> {
    blocks
        .into_iter()
        .map(|block| SessionUpdate::UserMessageChunk(chunk(block, message_id)))
        .collect()
}

impl<'a> Replay<'a> {
    fn name_calls(&mut self, msg: &'a Message) {
        for block in &msg.content {
            if let MsgBlock::ToolUse { id, name, .. } = block {
                self.names.insert(id, name);
            }
        }
    }

    fn user(&mut self, msg: &'a Message, id: &str) {
        if msg.is_observation() {
            return;
        }
        if let Some(text) = msg
            .user_text()
            .filter(|text| !(self.task && is_task_nudge(text)))
        {
            let mut update = user_text(text, id);
            if let Some(commission) = reported_commission(msg) {
                structured::extend(&mut update, json!({ META_PEER_COMMISSION: commission }));
            }
            self.updates.push(update);
        }
        for block in &msg.content {
            match block {
                MsgBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                    ..
                } => {
                    let name = self.names.get(tool_use_id.as_str()).copied();
                    self.updates
                        .push(replay_tool_result(tool_use_id, name, content, *is_error));
                }
                MsgBlock::Image { source } => {
                    let block = match (self.inline, source.stored()) {
                        (Media::Referenced, Some(_)) => image_content(source, ""),
                        _ => image_block(source, self.media),
                    };
                    self.updates
                        .push(SessionUpdate::UserMessageChunk(chunk(block, id)));
                }
                _ => {}
            }
        }
        self.updates.extend(documents_update(&msg.documents, id));
    }

    fn assistant(&mut self, msg: &'a Message, id: String) {
        let mut cursor = match &msg.reasoning_source {
            Some(source) => MessageCursor::stamped(id, &source.spec(), source.thinking.as_deref()),
            None => MessageCursor::new(id),
        };
        for block in &msg.content {
            match block {
                MsgBlock::Text { text } => self.updates.push(cursor.text(text)),
                MsgBlock::Thinking { thinking, .. } => {
                    self.updates.push(cursor.thought_block(thinking));
                }
                MsgBlock::ToolUse {
                    id, name, input, ..
                } => {
                    cursor.interrupt();
                    self.names.insert(id, name);
                    self.updates.push(replay_tool_call(
                        self.registry,
                        id,
                        name,
                        input,
                        self.cwd,
                        self.home,
                    ));
                }
                _ => cursor.interrupt(),
            }
        }
    }
}

fn replay_tool_call(
    registry: &ToolRegistry,
    id: &str,
    name: &str,
    input: &serde_json::Value,
    cwd: &Path,
    home: Option<&Path>,
) -> SessionUpdate {
    let call = ToolCall::new(ToolCallId::from(id.to_string()), name.to_string())
        .kind(tool_kind(registry, name))
        .status(ToolCallStatus::Pending)
        .raw_input(input.clone())
        .locations(tool_locations(name, Some(input), cwd, home))
        .meta(tool_meta(name));
    SessionUpdate::ToolCall(call)
}

fn replay_tool_result(
    id: &str,
    name: Option<&str>,
    content: &str,
    is_error: bool,
) -> SessionUpdate {
    let status = if is_error {
        ToolCallStatus::Failed
    } else {
        ToolCallStatus::Completed
    };
    let mut fields = ToolCallUpdateFields::new().status(status);
    if !content.is_empty() {
        fields = fields.content(vec![ToolCallContent::Content(Content::new(
            ContentBlock::Text(TextContent::new(fenced(content))),
        ))]);
    }
    call_update(id, name, fields)
}

fn mime_type(media: &ImageMediaType) -> &'static str {
    match media {
        ImageMediaType::Png => "image/png",
        ImageMediaType::Jpeg => "image/jpeg",
        ImageMediaType::Gif => "image/gif",
        ImageMediaType::Webp => "image/webp",
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use caudra_agent::session::anchor::HistoryAnchor;
    use caudra_agent::tools::{VIEW_IMAGE_TOOL_NAME, native};
    use caudra_agent::types::{ShellOutput, TodoItem, ToolAccounting};
    use caudra_providers::{
        HistoryItem, HistoryItemKind, ImageSource, ReasoningSource, ReasoningTransport,
        expand_message_in,
    };
    use caudra_storage::StateDir;
    use caudra_storage::usage_ledger::LedgerPurpose;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::test_support::{FIXTURE_MESSAGE_ID, PDF_DATA, PDF_QUESTION, PDF_URI, web_fixture};

    const CWD: &str = "/home/user/project";
    const HOME: &str = "/home/user";
    const OMITTED_STATUS_IS_PENDING: &str = "a created call must be pending, which the wire omits";
    const SHELL_TOOL: &str = "shell";
    const SHELL_STDOUT: &str = "compiled";
    const SHELL_STDERR: &str = "warning: unused";
    const SHELL_EXIT: i32 = 101;
    const SHELL_MODEL_TEXT: &str = "compiled\n[shell status: exit code 101]";
    const TOOL_SOURCE: &str = "native";
    const RAN_MS: u64 = 42;
    const ESTIMATED_TOKENS: u32 = 37;
    const REPLY_PROVIDER: &str = "anthropic";
    const REPLY_MODEL: &str = "claude-test";
    const REPLY_SPEC: &str = "anthropic/claude-test";
    const REPLY_THINKING: &str = "high";
    pub(crate) const FIRST_PART: &str = "**First**\n\nOne.";
    pub(crate) const SECOND_PART: &str = "**Second**\n\nTwo.";

    #[test_case("1: mod render\n2: mod segment", "```\n1: mod render\n2: mod segment\n```" ; "plain_text_gets_default_fence")]
    #[test_case("has ```rust\ncode\n``` inside", "````\nhas ```rust\ncode\n``` inside\n````" ; "fence_longer_than_inner_backticks")]
    fn fenced_wraps_in_code_block(input: &str, expected: &str) {
        assert_eq!(fenced(input), expected);
    }

    /// The only pair whose names disagree, and the one ACP clients read to tell
    /// "the model stopped" from "the agent ran out of turns".
    #[test]
    fn max_turns_maps_to_max_turn_requests() {
        assert_eq!(
            map_done_reason(DoneReason::MaxTurns),
            StopReason::MaxTurnRequests
        );
    }

    fn assistant(content: Vec<MsgBlock>) -> Message {
        Message {
            role: MsgRole::Assistant,
            content,
            display_text: None,
            ..Default::default()
        }
    }

    fn updates_json(messages: &[Message]) -> Vec<serde_json::Value> {
        replay_history(
            &ToolRegistry::default(),
            &History::new(messages.to_vec()),
            Path::new(CWD),
            Some(Path::new(HOME)),
            None,
        )
        .iter()
        .map(|u| serde_json::to_value(u).unwrap())
        .collect()
    }

    #[test]
    fn replay_full_conversation_in_order() {
        let messages = vec![
            Message::user("hello".into()),
            assistant(vec![
                MsgBlock::thinking("hmm".into(), None),
                MsgBlock::Text {
                    text: "let me check".into(),
                },
                MsgBlock::tool_use("tu-1", "bash", serde_json::json!({"command": "ls"})),
            ]),
            Message {
                role: MsgRole::User,
                content: vec![MsgBlock::ToolResult {
                    tool_use_id: "tu-1".into(),
                    content: "file.rs".into(),
                    is_error: false,
                    output_ref: None,
                }],
                display_text: None,
                ..Default::default()
            },
            assistant(vec![MsgBlock::Text {
                text: "done".into(),
            }]),
        ];

        let json = updates_json(&messages);
        assert_eq!(json.len(), 6);
        assert_eq!(json[0]["sessionUpdate"], "user_message_chunk");
        assert_eq!(json[0]["content"]["text"], "hello");
        assert_eq!(json[1]["sessionUpdate"], "agent_thought_chunk");
        assert_eq!(json[1]["content"]["text"], "hmm");
        assert_eq!(json[2]["sessionUpdate"], "agent_message_chunk");
        assert_eq!(json[2]["content"]["text"], "let me check");
        assert_eq!(json[3]["sessionUpdate"], "tool_call");
        assert_eq!(json[3]["toolCallId"], "tu-1");
        assert!(json[3]["kind"].is_null());
        assert_eq!(json[3]["rawInput"]["command"], "ls");
        assert_eq!(json[4]["sessionUpdate"], "tool_call_update");
        assert_eq!(json[4]["toolCallId"], "tu-1");
        assert_eq!(json[4]["status"], "completed");
        assert_eq!(
            json[4]["content"][0]["content"]["text"],
            "```\nfile.rs\n```"
        );
        assert_eq!(json[5]["sessionUpdate"], "agent_message_chunk");
        assert_eq!(json[5]["content"]["text"], "done");
    }

    #[test]
    fn replay_prefers_display_text_over_model_text() {
        let msg = Message::user_display("expanded with context".into(), "what user typed".into());
        let json = updates_json(&[msg]);
        assert_eq!(json.len(), 1);
        assert_eq!(json[0]["content"]["text"], "what user typed");
    }

    const PEER_COMMISSION: &str = "com_01m74j70wseejvse8rx38arjz7";

    #[test_case(json!({ "id": PEER_COMMISSION, "report": "progress" }), Some(PEER_COMMISSION) ; "report")]
    #[test_case(json!({ "id": PEER_COMMISSION, "outcome": "completed" }), Some(PEER_COMMISSION) ; "outcome")]
    #[test_case(json!({ "id": PEER_COMMISSION }), None ; "request")]
    #[test_case(json!({ "id": PEER_COMMISSION, "guidance": "owner" }), None ; "guidance")]
    fn a_peers_report_or_outcome_names_its_commission(
        commission: serde_json::Value,
        named: Option<&str>,
    ) {
        let mut delivered = Message::user("Halfway there".into());
        delivered.peer_event = Some(
            serde_json::from_value(json!({
                "message_id": "pmsg_brisk-calm-otter",
                "sender_name": "builder",
                "reply_target": "builder",
                "reply_to": null,
                "commission": commission,
            }))
            .unwrap(),
        );

        let json = updates_json(&[delivered]);

        assert_eq!(
            json[0]["_meta"][META_NAMESPACE][META_PEER_COMMISSION].as_str(),
            named
        );
    }

    #[test]
    fn replay_hides_synthetic_messages() {
        assert!(updates_json(&[Message::synthetic("injected".into())]).is_empty());
    }

    #[test]
    fn replay_never_speaks_an_observation_as_the_user() {
        let obs = Message::observation("[monitor] build failed".into());
        assert!(updates_json(&[obs]).is_empty());
    }

    #[test]
    fn replay_failed_tool_result_maps_to_failed_status() {
        let msg = Message {
            role: MsgRole::User,
            content: vec![MsgBlock::ToolResult {
                tool_use_id: "tu-err".into(),
                content: "boom".into(),
                is_error: true,
                output_ref: None,
            }],
            display_text: None,
            ..Default::default()
        };
        let json = updates_json(&[msg]);
        assert_eq!(json[0]["sessionUpdate"], "tool_call_update");
        assert_eq!(json[0]["status"], "failed");
    }

    #[test]
    fn replay_user_image_keeps_mime_type() {
        let msg = Message::user_with_images(
            String::new(),
            vec![ImageSource::new(
                ImageMediaType::Png,
                std::sync::Arc::from("b64data"),
            )],
        );
        let json = updates_json(&[msg]);
        assert_eq!(json.len(), 1);
        assert_eq!(json[0]["sessionUpdate"], "user_message_chunk");
        assert_eq!(json[0]["content"]["type"], "image");
        assert_eq!(json[0]["content"]["mimeType"], "image/png");
        assert_eq!(json[0]["content"]["data"], "b64data");
    }

    /// The web shows a prompt's PDF from `_meta.caudra.documents`. Its echo
    /// and the chunk sent once the agent stores the PDF match a reload's
    /// replay, with the bytes left in the store.
    #[test]
    fn a_prompts_pdf_echoes_and_replays_as_the_web_reads_it() {
        let temp = TempDir::new().unwrap();
        let store = MediaStore::new(&StateDir::from_path(temp.path().into()));
        let message_id: MessageId = FIXTURE_MESSAGE_ID.parse().unwrap();
        let mut document = DocumentSource::attached(PDF_URI, PDF_DATA).unwrap();
        document.store_in(&store).unwrap();
        let message = Message {
            documents: vec![document],
            ..Message::user(PDF_QUESTION.into())
        };
        let mut live = prompt_echo(message_id, PDF_QUESTION, &[], &store);
        live.extend(documents_update(&message.documents, FIXTURE_MESSAGE_ID));
        let live = json!(live);

        let history = History::restored(expand_message_in(&message, None, message_id)).unwrap();
        let replay = replay_history(
            &ToolRegistry::default(),
            &history,
            Path::new(CWD),
            None,
            Some(&store),
        );
        assert_eq!(json!(replay), live);
        assert!(!live.to_string().contains(PDF_DATA));
        web_fixture("prompt-echo", &live);
    }

    #[test_case("read", ToolKind::Read ; "read")]
    #[test_case("edit", ToolKind::Edit ; "edit")]
    #[test_case("delete", ToolKind::Delete ; "delete")]
    #[test_case("move", ToolKind::Move ; "move_kind")]
    #[test_case("search", ToolKind::Search ; "search")]
    #[test_case("execute", ToolKind::Execute ; "execute")]
    #[test_case("think", ToolKind::Think ; "think")]
    #[test_case("fetch", ToolKind::Fetch ; "fetch")]
    #[test_case("switch_mode", ToolKind::SwitchMode ; "switch_mode")]
    #[test_case("other", ToolKind::Other ; "other")]
    #[test_case("bogus", ToolKind::Other ; "unknown_maps_to_other")]
    fn parse_tool_kind_maps_wire_strings(input: &str, expected: ToolKind) {
        assert_eq!(parse_tool_kind(input), expected);
    }

    #[test_case(true, ToolKind::Read ; "registered_in_this_registry")]
    #[test_case(false, ToolKind::Other ; "registered_only_elsewhere")]
    fn tool_kind_reads_only_the_given_registry(own: bool, expected: ToolKind) {
        let registered = ToolRegistry::default();
        native::register(&registered).unwrap();
        let other = ToolRegistry::default();
        let registry = if own { &registered } else { &other };
        assert_eq!(tool_kind(registry, VIEW_IMAGE_TOOL_NAME), expected);
    }

    fn start_event(tool: &str, raw_input: Option<serde_json::Value>) -> ToolStartEvent {
        ToolStartEvent {
            id: "t-1".into(),
            effect: caudra_agent::tools::ToolEffect::Unknown,
            tool: Arc::from(tool),
            summary: String::new(),
            render_header: None,
            annotation: None,
            input: None,
            raw_input,
            output: None,
            early: false,
        }
    }

    fn start_locations(
        tool: &str,
        raw_input: Option<serde_json::Value>,
    ) -> Option<serde_json::Value> {
        let update = tool_start(
            &ToolRegistry::default(),
            &start_event(tool, raw_input),
            Path::new(CWD),
            Some(Path::new(HOME)),
            false,
        );
        serde_json::to_value(update)
            .unwrap()
            .get("locations")
            .cloned()
    }

    #[test_case("read", Some(json!({"path": "/a/b.rs", "offset": 42, "limit": 5})), Some(json!([{"path": "/a/b.rs", "line": 41}])) ; "read_absolute_with_offset")]
    #[test_case("read", Some(json!({"path": "/a/b.rs", "offset": 1, "limit": 5})), Some(json!([{"path": "/a/b.rs", "line": 0}])) ; "offset_one_reports_line_zero")]
    #[test_case("read", Some(json!({"path": "src/lib.rs", "offset": 1, "limit": 0})), Some(json!([{"path": "/home/user/project/src/lib.rs", "line": 0}])) ; "read_relative_resolved_against_cwd")]
    #[test_case("read", Some(json!({"path": "~/notes.md", "offset": 1, "limit": 0})), Some(json!([{"path": "/home/user/notes.md", "line": 0}])) ; "read_tilde_expanded")]
    #[test_case("read", Some(json!({"path": "~", "offset": 1, "limit": 0})), Some(json!([{"path": "/home/user", "line": 0}])) ; "read_bare_tilde_expands_to_home")]
    #[test_case("read", Some(json!({"path": "~other/x", "offset": 1, "limit": 0})), None ; "read_tilde_user_prefix_unresolvable")]
    #[test_case("read", Some(json!({"file_path": "/a/b.rs", "offset": 7, "limit": 5})), Some(json!([{"path": "/a/b.rs", "line": 6}])) ; "read_file_path_alias")]
    #[test_case("file_read", Some(json!({"filePath": "/a/b.rs", "offset": 7, "limit": 5})), Some(json!([{"path": "/a/b.rs", "line": 6}])) ; "native_read_file_path")]
    #[test_case("read", Some(json!({"path": "/a/b.rs", "offset": "42", "limit": 5})), Some(json!([{"path": "/a/b.rs", "line": 41}])) ; "read_string_offset_coerced")]
    #[test_case("write", Some(json!({"path": "/a/b.rs", "content": "x"})), Some(json!([{"path": "/a/b.rs"}])) ; "write_no_line")]
    #[test_case("edit", Some(json!({"path": "c.rs", "old_string": "a", "new_string": "b"})), Some(json!([{"path": "/home/user/project/c.rs"}])) ; "edit_relative_no_line")]
    #[test_case("file_edit", Some(json!({"filePath": "c.rs", "oldString": "a", "newString": "b"})), Some(json!([{"path": "/home/user/project/c.rs"}])) ; "native_edit_relative")]
    #[test_case("file_write", Some(json!({"filePath": "/a/b.rs", "content": "x"})), Some(json!([{"path": "/a/b.rs"}])) ; "native_write")]
    #[test_case("multiedit", Some(json!({"path": "c.rs", "edits": []})), Some(json!([{"path": "/home/user/project/c.rs"}])) ; "multiedit_relative_no_line")]
    #[test_case("edit_lines", Some(json!({"path": "/a", "start": 3, "end": 9, "new_string": "n"})), Some(json!([{"path": "/a", "line": 2}])) ; "edit_lines_start_becomes_line")]
    #[test_case("insert_lines", Some(json!({"path": "/a", "line": 5, "new_string": "n"})), Some(json!([{"path": "/a", "line": 5}])) ; "insert_lines_reports_the_inserted_row")]
    #[test_case("insert_lines", Some(json!({"path": "/a", "line": 0, "new_string": "n"})), Some(json!([{"path": "/a", "line": 0}])) ; "insert_lines_at_top")]
    #[test_case("file_index", Some(json!({"path": "/a/b.rs"})), Some(json!([{"path": "/a/b.rs"}])) ; "index_file_path")]
    #[test_case("view_image", Some(json!({"path": "img.png"})), Some(json!([{"path": "/home/user/project/img.png"}])) ; "view_image_relative")]
    #[test_case("glob", Some(json!({"pattern": "*.rs", "path": "src"})), None ; "glob_directory_path_ignored")]
    #[test_case("grep", Some(json!({"pattern": "x", "path": "src"})), None ; "grep_directory_path_ignored")]
    #[test_case("bash", Some(json!({"command": "ls", "workdir": "/tmp"})), None ; "bash_workdir_ignored")]
    #[test_case("read", None, None ; "missing_input_no_locations")]
    #[test_case("read", Some(json!({"offset": 1, "limit": 0})), None ; "missing_path_no_locations")]
    #[test_case("read", Some(json!({"path": "", "offset": 1, "limit": 0})), None ; "empty_path_no_locations")]
    fn tool_start_locations(
        tool: &str,
        input: Option<serde_json::Value>,
        expected: Option<serde_json::Value>,
    ) {
        assert_eq!(start_locations(tool, input), expected);
    }

    #[test_case(true ; "on_creation")]
    #[test_case(false ; "on_update")]
    fn tool_start_with_no_raw_input_has_no_locations_field(first: bool) {
        let update = tool_start(
            &ToolRegistry::default(),
            &start_event("read", None),
            Path::new(CWD),
            Some(Path::new(HOME)),
            first,
        );
        let json = serde_json::to_value(update).unwrap();
        assert!(
            json.get("locations").is_none(),
            "empty locations must be omitted: {json}"
        );
    }

    /// A client that reads only the creation notification still learns what the
    /// call does, which is the whole point of holding the announcement back.
    #[test]
    fn first_tool_start_creates_the_call_with_title_and_raw_input() {
        let mut event = start_event("bash", Some(json!({"command": "ls -la"})));
        event.summary = "ls -la".into();
        let json = serde_json::to_value(tool_start(
            &ToolRegistry::default(),
            &event,
            Path::new(CWD),
            Some(Path::new(HOME)),
            true,
        ))
        .unwrap();

        assert_eq!(json["sessionUpdate"], json!("tool_call"));
        assert_eq!(json["title"], json!("ls -la"));
        assert_eq!(json["rawInput"], json!({"command": "ls -la"}));
        assert_eq!(json["status"], json!("in_progress"));
    }

    #[test]
    fn later_tool_start_updates_the_existing_call() {
        let json = serde_json::to_value(tool_start(
            &ToolRegistry::default(),
            &start_event("bash", None),
            Path::new(CWD),
            Some(Path::new(HOME)),
            false,
        ))
        .unwrap();

        assert_eq!(json["sessionUpdate"], json!("tool_call_update"));
    }

    #[test]
    fn first_preview_creates_a_pending_call_titled_by_the_preview() {
        let json = serde_json::to_value(tool_preview(
            &ToolRegistry::default(),
            "t-1",
            "bash",
            "cargo test".into(),
            true,
        ))
        .unwrap();

        assert_eq!(json["sessionUpdate"], json!("tool_call"));
        assert_eq!(json["title"], json!("cargo test"));
        // `pending` is the schema default, so the wire omits it.
        assert!(json.get("status").is_none(), "{OMITTED_STATUS_IS_PENDING}");
    }

    #[test]
    fn todo_list_becomes_a_plan_without_the_cancelled_entries() {
        let todo = |content: &str, status, priority| TodoItem {
            content: content.into(),
            status,
            priority,
        };
        let output = ToolOutput::TodoList(vec![
            todo("ship it", TodoStatus::InProgress, TodoPriority::High),
            todo("drop it", TodoStatus::Cancelled, TodoPriority::Low),
            todo("done it", TodoStatus::Completed, TodoPriority::Medium),
        ]);

        let json = serde_json::to_value(plan_update(&output).unwrap()).unwrap();

        assert_eq!(json["sessionUpdate"], json!("plan"));
        assert_eq!(
            json["entries"],
            json!([
                {"content": "ship it", "priority": "high", "status": "in_progress"},
                {"content": "done it", "priority": "medium", "status": "completed"},
            ])
        );
    }

    #[test]
    fn non_todo_output_is_not_a_plan() {
        assert!(plan_update(&ToolOutput::Plain("hello".into())).is_none());
    }

    #[test]
    fn later_preview_only_retitles() {
        let json = serde_json::to_value(tool_preview(
            &ToolRegistry::default(),
            "t-1",
            "bash",
            "cargo test".into(),
            false,
        ))
        .unwrap();

        assert_eq!(json["sessionUpdate"], json!("tool_call_update"));
        assert_eq!(json["title"], json!("cargo test"));
    }

    fn done_event(
        tool: &str,
        output: ToolOutput,
        is_error: bool,
        written: Option<&str>,
    ) -> ToolDoneEvent {
        ToolDoneEvent {
            id: "t-1".into(),
            tool: Arc::from(tool),
            output,
            is_error,
            annotation: None,
            written_path: written.map(str::to_owned),
            written_paths: Vec::new(),
            output_ref: None,
            output_limits: None,
            model_suffix: None,
            model_output: None,
            model_output_from_ref: false,
            documents: Vec::new(),
            accounting: caudra_agent::types::ToolAccounting::default(),
        }
    }

    fn done_locations_of(event: &ToolDoneEvent) -> Option<serde_json::Value> {
        let update = tool_done(event, Path::new(CWD), Some(Path::new(HOME)));
        serde_json::to_value(update)
            .unwrap()
            .get("locations")
            .cloned()
    }

    const OVERWRITTEN_PATH: &str = "/home/user/project/src/lib.rs";
    const NATIVE_DIFF_MSG: &str =
        "an editor gets a diff it can render, not a fenced blob it has to parse";

    /// Now that an overwrite settles into a diff, this branch carries every
    /// `file_write` that replaced something, not just a single-match edit.
    #[test]
    fn a_two_sided_edit_crosses_as_a_native_diff() {
        let event = done_event(
            "file_write",
            ToolOutput::Diff {
                path: OVERWRITTEN_PATH.into(),
                before: "fn old() {}\n".into(),
                after: "fn new() {}\n".into(),
                summary: String::new(),
            },
            false,
            Some(OVERWRITTEN_PATH),
        );
        let json = serde_json::to_value(tool_done(&event, Path::new(CWD), Some(Path::new(HOME))))
            .expect("serialize");
        assert_eq!(
            json["content"],
            json!([{
                "type": "diff",
                "path": OVERWRITTEN_PATH,
                "oldText": "fn old() {}\n",
                "newText": "fn new() {}\n",
            }]),
            "{NATIVE_DIFF_MSG}: {json}"
        );
    }

    #[test]
    fn done_written_path_reports_location_without_line() {
        let event = done_event(
            "memory",
            ToolOutput::Plain("wrote 3 bytes".into()),
            false,
            Some("/home/user/project/a.rs"),
        );
        assert_eq!(
            done_locations_of(&event),
            Some(json!([{"path": "/home/user/project/a.rs"}]))
        );
    }

    #[test]
    fn done_plural_written_paths_report_every_location() {
        let mut event = done_event(
            "patch",
            ToolOutput::Plain("patched files".into()),
            false,
            Some("/home/user/project/a.rs"),
        );
        event.written_paths = vec![
            "/home/user/project/a.rs".into(),
            "/home/user/project/b.rs".into(),
        ];

        assert_eq!(
            done_locations_of(&event),
            Some(json!([
                {"path": "/home/user/project/a.rs"},
                {"path": "/home/user/project/b.rs"}
            ]))
        );
    }

    /// A file tool's start event already reported the path, with the line the
    /// client is following. Re-reporting it here would replace that line.
    #[test_case("edit_lines" ; "edit_lines_keeps_start_line")]
    #[test_case("insert_lines" ; "insert_lines_keeps_start_line")]
    #[test_case("write" ; "write_keeps_start_location")]
    fn done_file_tool_omits_written_path_location(tool: &str) {
        let event = done_event(
            tool,
            ToolOutput::Plain("wrote 3 bytes".into()),
            false,
            Some("/home/user/project/a.rs"),
        );
        assert_eq!(done_locations_of(&event), None);
    }

    #[test]
    fn done_error_suppresses_written_path_location() {
        let event = done_event(
            "memory",
            ToolOutput::Plain("write error: permission denied".into()),
            true,
            Some("/home/user/project/a.rs"),
        );
        assert_eq!(done_locations_of(&event), None);
    }

    #[test]
    fn done_without_file_output_has_no_locations() {
        let event = done_event("memory", ToolOutput::Plain("done".into()), false, None);
        assert_eq!(done_locations_of(&event), None);
    }

    #[test]
    fn replay_tool_use_reports_locations() {
        let msg = assistant(vec![MsgBlock::tool_use(
            "tu-1",
            "read",
            json!({"path": "src/lib.rs", "offset": 10, "limit": 0}),
        )]);
        let json = updates_json(&[msg]);
        assert_eq!(json.len(), 1);
        assert_eq!(json[0]["sessionUpdate"], "tool_call");
        assert_eq!(json[0]["toolCallId"], "tu-1");
        assert_eq!(
            json[0]["locations"],
            json!([{"path": "/home/user/project/src/lib.rs", "line": 9}])
        );
    }

    #[test]
    fn replay_non_file_tool_has_no_locations() {
        let msg = assistant(vec![MsgBlock::tool_use(
            "tu-1",
            "bash",
            json!({"command": "ls"}),
        )]);
        let json = updates_json(&[msg]);
        assert!(json[0].get("locations").is_none(), "{:?}", json[0]);
    }

    fn turn_event(
        context_size: Option<u32>,
        context_window: u32,
        cost: Option<f64>,
    ) -> TurnCompleteEvent {
        TurnCompleteEvent {
            interrupted: false,
            message: Message::default(),
            usage: caudra_providers::TokenUsage {
                input: 1_000,
                output: 200,
                cache_creation: 0,
                cache_read: 50_000,
                reasoning: 0,
            },
            model: "test-model".into(),
            provider: "test-provider".into(),
            purpose: LedgerPurpose::Chat,
            cost,
            billing: caudra_providers::Billing::Api,
            provider_account: None,
            context_size,
            context_window,
        }
    }

    #[test]
    fn usage_update_reports_gauge_and_cumulative_cost() {
        let event = turn_event(Some(60_000), 200_000, Some(0.05));
        let json = serde_json::to_value(usage_update(&event, Some(0.125))).unwrap();
        assert_eq!(json["sessionUpdate"], "usage_update");
        assert_eq!(json["used"], 60_000);
        assert_eq!(json["size"], 200_000);
        assert_eq!(json["cost"]["amount"], 0.125);
        assert_eq!(json["cost"]["currency"], CURRENCY);
    }

    #[test]
    fn usage_update_without_cost_omits_cost() {
        let event = turn_event(Some(60_000), 200_000, None);
        let json = serde_json::to_value(usage_update(&event, None)).unwrap();
        assert_eq!(json["used"], 60_000);
        assert_eq!(json["size"], 200_000);
        assert!(json.get("cost").is_none(), "{json}");
    }

    #[test]
    fn usage_update_falls_back_to_usage_when_context_size_missing() {
        let event = turn_event(None, 200_000, None);
        let json = serde_json::to_value(usage_update(&event, None)).unwrap();
        assert_eq!(json["used"], 51_200);
    }

    fn tool_name_of(update: SessionUpdate) -> Value {
        serde_json::to_value(update).unwrap()["_meta"][META_NAMESPACE][META_TOOL_NAME].clone()
    }

    fn shell_output(exit_code: Option<i32>) -> ToolOutput {
        ToolOutput::Shell(ShellOutput {
            model_text: SHELL_MODEL_TEXT.into(),
            relative_workdir: ".".into(),
            timeout_ms: 0,
            duration_ms: 0,
            exit_code,
            signal: None,
            timed_out: false,
            output_limit_exceeded: false,
            final_sequence: 0,
            stdout_utf8_bytes: 0,
            stderr_utf8_bytes: 0,
            stdout: SHELL_STDOUT.into(),
            stderr: SHELL_STDERR.into(),
            stdout_capture_truncated: false,
            stderr_capture_truncated: false,
            stdout_preview_truncated: false,
            stderr_preview_truncated: false,
            stdout_redraws_collapsed: 0,
            stderr_redraws_collapsed: 0,
            filter: None,
        })
    }

    #[test_case(tool_preview(&ToolRegistry::default(), "t-1", SHELL_TOOL, "ls".into(), true) ; "preview_creation")]
    #[test_case(tool_preview(&ToolRegistry::default(), "t-1", SHELL_TOOL, "ls".into(), false) ; "preview_update")]
    #[test_case(tool_start(&ToolRegistry::default(), &start_event(SHELL_TOOL, None), Path::new(CWD), None, true) ; "start_creation")]
    #[test_case(tool_start(&ToolRegistry::default(), &start_event(SHELL_TOOL, None), Path::new(CWD), None, false) ; "start_update")]
    #[test_case(tool_output("t-1", Some(SHELL_TOOL), SHELL_STDOUT) ; "streamed_output")]
    #[test_case(tool_done(&done_event(SHELL_TOOL, shell_output(Some(0)), false, None), Path::new(CWD), None) ; "done")]
    #[test_case(tool_cancelled("t-1", SHELL_TOOL) ; "cancelled")]
    fn every_tool_update_names_its_tool(update: SessionUpdate) {
        assert_eq!(tool_name_of(update), SHELL_TOOL);
    }

    #[test]
    fn a_replayed_call_and_its_result_name_their_tool() {
        let json = updates_json(&[
            assistant(vec![MsgBlock::tool_use(
                "tu-1",
                SHELL_TOOL,
                json!({"command": "ls"}),
            )]),
            Message {
                role: MsgRole::User,
                content: vec![MsgBlock::ToolResult {
                    tool_use_id: "tu-1".into(),
                    content: SHELL_STDOUT.into(),
                    is_error: false,
                    output_ref: None,
                }],
                ..Default::default()
            },
        ]);
        for update in &json {
            assert_eq!(update["_meta"][META_NAMESPACE][META_TOOL_NAME], SHELL_TOOL);
        }
    }

    /// Orca reads a shell's streams and exit code from `rawOutput`, and the
    /// fenced text stays for clients that only render content.
    #[test_case(Some(SHELL_EXIT), json!(SHELL_EXIT) ; "exited")]
    #[test_case(None, Value::Null ; "killed_without_a_code")]
    fn a_shell_reports_its_streams_and_exit_code(exit_code: Option<i32>, expected: Value) {
        let event = done_event(SHELL_TOOL, shell_output(exit_code), true, None);
        let json = serde_json::to_value(tool_done(&event, Path::new(CWD), None)).unwrap();

        assert_eq!(
            json["rawOutput"],
            json!({RAW_STDOUT: SHELL_STDOUT, RAW_STDERR: SHELL_STDERR, RAW_EXIT_CODE: expected})
        );
        assert_eq!(
            json["content"][0]["content"]["text"],
            fenced(&event.output.as_text())
        );
    }

    #[test]
    fn other_output_stays_raw_text() {
        let event = done_event(
            "memory",
            ToolOutput::Plain(SHELL_STDOUT.into()),
            false,
            None,
        );
        let json = serde_json::to_value(tool_done(&event, Path::new(CWD), None)).unwrap();
        assert_eq!(json["rawOutput"], SHELL_STDOUT);
    }

    const WRITTEN_PATH: &str = "/home/user/project/src/new.rs";
    const WRITTEN_TEXT: &str = "wrote 1 line to src/new.rs";

    #[test]
    fn a_write_names_its_file_from_the_session_directory() {
        let event = done_event(
            "file_write",
            ToolOutput::WriteCode {
                path: WRITTEN_PATH.into(),
                byte_count: 3,
                lines: vec!["new".into()],
            },
            false,
            Some(WRITTEN_PATH),
        );
        let json = serde_json::to_value(tool_done(&event, Path::new(CWD), None)).unwrap();
        assert_eq!(json["rawOutput"], WRITTEN_TEXT);
        assert_eq!(json["content"][0]["content"]["text"], fenced(WRITTEN_TEXT));
    }

    #[test]
    fn open_calls_fail_as_cancelled_in_id_order() {
        let mut open = OpenCalls::from([
            ("t-2".to_owned(), Arc::from(SHELL_TOOL)),
            ("t-1".to_owned(), Arc::from(VIEW_IMAGE_TOOL_NAME)),
        ]);

        let json: Vec<Value> = cancel_open_calls(&mut open)
            .into_iter()
            .map(|update| serde_json::to_value(update).unwrap())
            .collect();

        assert!(open.is_empty());
        let ids: Vec<&Value> = json.iter().map(|update| &update["toolCallId"]).collect();
        assert_eq!(ids, [&json!("t-1"), &json!("t-2")]);
        for update in &json {
            assert_eq!(update["status"], "failed");
            assert_eq!(update["content"][0]["content"]["text"], CANCELLED_TOOL_TEXT);
            assert_eq!(
                update["_meta"][META_NAMESPACE][OUTCOME],
                ToolOutcome::Cancelled.storage_name()
            );
        }
    }

    fn caudra_of(update: SessionUpdate) -> Value {
        serde_json::to_value(update).unwrap()["_meta"][META_NAMESPACE].clone()
    }

    #[test_case(false, Some(ToolOutcome::Ok), Some(RAN_MS), None ; "a_call_that_ended_well_states_no_outcome")]
    #[test_case(false, Some(ToolOutcome::Ok), Some(0), None ; "a_call_timed_at_nothing_still_states_its_duration")]
    #[test_case(true, Some(ToolOutcome::Timeout), Some(RAN_MS), Some(ToolOutcome::Timeout) ; "a_timeout")]
    #[test_case(true, Some(ToolOutcome::NotFound), Some(RAN_MS), Some(ToolOutcome::NotFound) ; "a_missing_target")]
    #[test_case(true, Some(ToolOutcome::InvalidInput), Some(RAN_MS), Some(ToolOutcome::InvalidInput) ; "invalid_input")]
    #[test_case(true, Some(ToolOutcome::Denied), Some(RAN_MS), Some(ToolOutcome::Denied) ; "a_denial")]
    #[test_case(true, Some(ToolOutcome::Cancelled), Some(RAN_MS), Some(ToolOutcome::Cancelled) ; "a_cancellation")]
    #[test_case(true, None, None, Some(ToolOutcome::Other) ; "a_failure_its_dispatch_never_accounted_for")]
    #[test_case(false, None, None, None ; "a_receipt_its_dispatch_never_accounted_for")]
    fn a_finished_call_states_how_it_ended_and_how_long_it_ran(
        is_error: bool,
        stated: Option<ToolOutcome>,
        ran_ms: Option<u64>,
        outcome: Option<ToolOutcome>,
    ) {
        let mut event = done_event(SHELL_TOOL, ToolOutput::Plain("".into()), is_error, None);
        event.accounting = ToolAccounting {
            duration_ms: ran_ms.unwrap_or_default(),
            source: ran_ms.map(|_| Arc::from(TOOL_SOURCE)),
            outcome: stated,
            ..ToolAccounting::default()
        };

        let caudra = caudra_of(tool_done(&event, Path::new(CWD), None));

        assert_eq!(
            caudra.get(OUTCOME).and_then(Value::as_str),
            outcome.map(ToolOutcome::storage_name)
        );
        assert_eq!(caudra.get(META_DURATION_MS).and_then(Value::as_u64), ran_ms);
    }

    #[test_case(Some(ESTIMATED_TOKENS) ; "a_call_whose_card_quotes_an_estimate")]
    #[test_case(None ; "a_call_whose_card_quotes_none")]
    fn a_finished_call_states_the_estimate_its_card_quotes(result_tokens: Option<u32>) {
        let mut event = done_event(SHELL_TOOL, ToolOutput::Plain("".into()), false, None);
        event.accounting.result_tokens = result_tokens;

        let caudra = caudra_of(tool_done(&event, Path::new(CWD), None));

        assert_eq!(
            caudra.get(RESULT_TOKENS).and_then(Value::as_u64),
            result_tokens.map(u64::from)
        );
    }

    #[test_case(REPLY_SPEC, Some(REPLY_THINKING), json!({ MODEL: REPLY_SPEC, THINKING: REPLY_THINKING }) ; "its_model_and_level")]
    #[test_case(REPLY_SPEC, None, json!({ MODEL: REPLY_SPEC, THINKING: null }) ; "a_model_that_does_not_reason")]
    #[test_case("", None, Value::Null ; "nothing_of_a_model_it_does_not_know")]
    fn only_the_first_chunk_of_a_message_says(model: &str, thinking: Option<&str>, stamp: Value) {
        let mut cursor = MessageCursor::stamped(FIXTURE_MESSAGE_ID.into(), model, thinking);

        let stamps = [cursor.thought("plan"), cursor.text("answer")].map(caudra_of);

        assert_eq!(stamps, [stamp, Value::Null]);
    }

    /// The model and level a message's items are stored with come back on
    /// its first chunk, and a message stored without them says neither.
    #[test_case(Some(REPLY_THINKING) ; "a_level")]
    #[test_case(None ; "no_level")]
    fn a_replayed_message_names_the_model_it_was_stored_with(thinking: Option<&str>) {
        let stamped = Message {
            reasoning_source: Some(ReasoningSource {
                provider: REPLY_PROVIDER.into(),
                model: REPLY_MODEL.into(),
                transport: ReasoningTransport::default(),
                thinking: thinking.map(str::to_owned),
            }),
            ..assistant(vec![
                MsgBlock::thinking("plan".into(), None),
                MsgBlock::Text {
                    text: "answer".into(),
                },
            ])
        };
        let unstamped = assistant(vec![MsgBlock::Text {
            text: "again".into(),
        }]);
        let mut items = Vec::new();
        for message in [
            Message::user("hello".into()),
            stamped,
            Message::user("more".into()),
            unstamped,
        ] {
            let parent = items.last().map(|item: &HistoryItem| item.id);
            items.extend(expand_message_in(&message, parent, MessageId::generate()));
        }
        let history = History::restored(items).unwrap();

        let stamps: Vec<Value> = replay_history(
            &ToolRegistry::default(),
            &history,
            Path::new(CWD),
            None,
            None,
        )
        .into_iter()
        .map(|update| serde_json::to_value(update).unwrap()["_meta"].clone())
        .collect();

        let stamp = json!({ META_NAMESPACE: { MODEL: REPLY_SPEC, THINKING: thinking } });
        assert_eq!(
            stamps,
            [Value::Null, stamp, Value::Null, Value::Null, Value::Null]
        );
    }

    /// Each stored reasoning block that says anything streamed as a thought
    /// of its own, and an empty one streamed nothing to split on.
    #[test_case(&[FIRST_PART], &[0] ; "one_block_stays_one_thought")]
    #[test_case(&[FIRST_PART, SECOND_PART], &[0, 1] ; "two_blocks_are_two_thoughts")]
    #[test_case(&["", FIRST_PART], &[0, 0] ; "an_empty_block_splits_nothing_before")]
    #[test_case(&[FIRST_PART, "", SECOND_PART], &[0, 0, 1] ; "an_empty_block_splits_nothing_between")]
    fn replayed_reasoning_blocks_are_separate_thoughts(blocks: &[&str], runs: &[usize]) {
        let reply = MessageId::generate();
        let content = blocks
            .iter()
            .map(|text| MsgBlock::thinking((*text).into(), None))
            .collect();
        let history = History::restored(expand_message_in(&assistant(content), None, reply));

        let ids: Vec<Value> = replay_history(
            &ToolRegistry::default(),
            &history.unwrap(),
            Path::new(CWD),
            None,
            None,
        )
        .into_iter()
        .map(|update| serde_json::to_value(update).unwrap()["messageId"].clone())
        .collect();

        let expected: Vec<Value> = runs
            .iter()
            .map(|run| json!(format!("{reply}{THOUGHT_ID_INFIX}{run}")))
            .collect();
        assert_eq!(ids, expected);
    }

    fn reasoning(text: &str) -> MsgBlock {
        MsgBlock::thinking(text.into(), None)
    }

    fn reply_text() -> MsgBlock {
        MsgBlock::Text {
            text: "answer".into(),
        }
    }

    fn tool_use() -> MsgBlock {
        MsgBlock::ToolUse {
            id: "call_1".into(),
            name: SHELL_TOOL.into(),
            input: json!({}),
            thought_signature: None,
        }
    }

    fn redacted() -> MsgBlock {
        MsgBlock::RedactedThinking {
            data: "sealed".into(),
        }
    }

    /// A `thought` anchor names the run a replay numbers `<message>:thought:<n>`: it resolves
    /// to the last reasoning item whose chunk carried that `n`.
    #[test_case(vec![reasoning(FIRST_PART), reasoning(SECOND_PART)] ; "two_blocks")]
    #[test_case(vec![reasoning(""), reasoning(FIRST_PART)] ; "empty_block_before")]
    #[test_case(vec![reasoning(FIRST_PART), reasoning(""), reasoning(SECOND_PART)] ; "empty_block_between")]
    #[test_case(vec![reasoning(FIRST_PART), reasoning("")] ; "empty_block_after")]
    #[test_case(vec![reasoning(FIRST_PART), reply_text(), reasoning(SECOND_PART)] ; "text_between")]
    #[test_case(vec![reasoning(FIRST_PART), reply_text(), reasoning("")] ; "empty_block_after_text")]
    #[test_case(vec![reasoning(FIRST_PART), tool_use(), reasoning(SECOND_PART)] ; "tool_between")]
    #[test_case(vec![reasoning(FIRST_PART), redacted(), reasoning(SECOND_PART)] ; "redacted_between")]
    fn a_thought_anchor_resolves_to_the_run_a_replay_numbers(content: Vec<MsgBlock>) {
        let reply = MessageId::generate();
        let items = expand_message_in(&assistant(content), None, reply);
        let history = History::restored(items.clone()).unwrap();
        let thought_ids = replay_history(
            &ToolRegistry::default(),
            &history,
            Path::new(CWD),
            None,
            None,
        )
        .into_iter()
        .filter_map(|update| match update {
            SessionUpdate::AgentThoughtChunk(chunk) => chunk.message_id,
            _ => None,
        });
        let reasoning_items = items.iter().filter(|item| {
            matches!(
                item.kind,
                HistoryItemKind::Reasoning {
                    redacted: false,
                    ..
                }
            )
        });
        let mut run_ends = BTreeMap::new();
        for (item, id) in reasoning_items.zip(thought_ids) {
            let part =
                id.0.rsplit_once(THOUGHT_ID_INFIX)
                    .and_then(|(_, part)| part.parse::<usize>().ok())
                    .unwrap();
            run_ends.insert(part, item.id);
        }
        let head = items.last().map(|item| item.id);

        for (part, end) in run_ends {
            let anchor = HistoryAnchor::Thought {
                message: reply,
                part,
            };
            assert_eq!(anchor.item(&items, head), Ok(end), "run {part}");
        }
    }

    #[test_case(DoneReason::EndTurn, StopReason::EndTurn ; "end_turn")]
    #[test_case(DoneReason::Refusal, StopReason::Refusal ; "refusal")]
    #[test_case(DoneReason::Cancelled, StopReason::Cancelled ; "cancelled")]
    fn done_reasons_map_to_stop_reasons(reason: DoneReason, expected: StopReason) {
        assert_eq!(map_done_reason(reason), expected);
    }

    /// The ids a replay gives, which must be the ones the stored groups carry.
    #[test]
    fn replayed_chunks_carry_their_stored_message_ids() {
        let user = MessageId::generate();
        let reply = MessageId::generate();
        let mut items = expand_message_in(&Message::user("hello".into()), None, user);
        let parent = items.last().map(|item| item.id);
        items.extend(expand_message_in(
            &assistant(vec![
                MsgBlock::thinking("plan".into(), None),
                MsgBlock::Text {
                    text: "answer".into(),
                },
                MsgBlock::thinking("again".into(), None),
            ]),
            parent,
            reply,
        ));
        let history = History::restored(items).unwrap();

        let ids: Vec<Value> = replay_history(
            &ToolRegistry::default(),
            &history,
            Path::new(CWD),
            None,
            None,
        )
        .into_iter()
        .map(|update| serde_json::to_value(update).unwrap()["messageId"].clone())
        .collect();

        assert_eq!(
            ids,
            [
                json!(user.to_string()),
                json!(format!("{reply}{THOUGHT_ID_INFIX}0")),
                json!(reply.to_string()),
                json!(format!("{reply}{THOUGHT_ID_INFIX}1")),
            ]
        );
    }
}
