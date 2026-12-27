use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_client_protocol_schema::v1::{
    Error as AcpError, Meta, SessionId, SessionUpdate, ToolCallStatus,
};
use caudra_agent::card::{CardPolicy, Tense};
use caudra_agent::decisions::{DecisionFeature, DecisionNote, Tone};
use caudra_agent::tools::{ToolEffect, ToolRegistry};
use caudra_agent::types::{Abandonment, Provenance};
use caudra_agent::{AgentEvent, History, ToolOutput};
use caudra_config::UiConfig;
use caudra_config::config_file::{
    ConfigFileError, global_config_path, load_global_config, load_project_config,
    project_config_path, resolve_config_dir,
};
use caudra_config::limits::Refusal;
use caudra_providers::{ContentBlock, HistoryItem};
use caudra_storage::engine_decisions::StoredEngineDecision;
use caudra_storage::id::{CallId, SessionRef};
use caudra_storage::sessions::{SessionDatabase, SessionError};
use caudra_storage::tool_calls::ToolCallRecord;
use caudra_storage::{StateDir, StorageError};
use caudra_terminal_host::status::RequestDelay;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tracing::warn;
use workcell_output_filter::{incomplete_escape_start, strip_escape_sequences};

use crate::errors::{internal, invalid_params};
use crate::laid_out::{LAID_OUT, laid_out};
use crate::notices::{LiveNotices, ReplayedNotice};
use crate::outbound::Outbound;
use crate::translate::{self, META_COMMISSION, META_NAMESPACE};
use crate::turn::META_DURATION_MS;

#[cfg(test)]
pub(crate) mod tests;

pub(crate) const CAPABILITY: &str = "caudra/structuredOutput";
pub(crate) const OUTPUT_METHOD: &str = "_caudra/tool/output";
pub(crate) const EVENT_METHOD: &str = "_caudra/event";
pub(crate) const TOOL_PENDING: &str = "tool_pending";
pub(crate) const STREAM_RESET: &str = "stream_reset";
pub(crate) const THINKING_DURATION: &str = "thinkingDuration";
pub(crate) const INLINE_BYTES: usize = 256 * 1024;
pub(crate) const PAGE_BYTES: usize = 64 * 1024;
/// The most lines a running shell's `tail` holds.
pub(crate) const TAIL_LINES: usize = 300;
/// What of a shell's output a tail is cut from, before its escape sequences go.
const TAIL_WINDOW_BYTES: usize = 2 * PAGE_BYTES;
const CACHE_BYTES: usize = 64 * 1024 * 1024;
const CACHE_ENTRIES: usize = 64;
const STRUCTURED_FIELDS: [&str; 13] = [
    OUTPUT,
    CARD,
    LAID_OUT,
    "preview",
    ANNOTATION,
    RESULT_TOKENS,
    "documents",
    STAGE,
    OUTCOME,
    META_DURATION_MS,
    PROVENANCE,
    REVISED,
    ABANDONED,
];
/// What the first chunk of an assistant message says of the request that
/// produced it, the only `_meta.caudra` a chunk of its text carries.
const MESSAGE_FIELDS: [&str; 2] = [MODEL, THINKING];
/// The hints a client draws a call's row with.
pub(crate) const CARD: &str = "card";
const OUTPUT: &str = "output";
/// The renders a deferred output holds, each beside its [`HELD_PATH`].
const RENDERS: &str = "renders";
/// What refused the calls of a deferred output, each beside its [`HELD_PATH`].
const REFUSALS: &str = "refusals";
const REFUSAL: &str = "refusal";
const HELD_PATH: &str = "path";
/// What a call that has not started waits on, `null` once it waits no more.
pub(crate) const STAGE: &str = "stage";
/// The text a call's card shows beside its header.
pub(crate) const ANNOTATION: &str = "annotation";
/// The token estimate a finished call's annotation quotes.
pub(crate) const RESULT_TOKENS: &str = "resultTokens";
/// How a call that did not end well ended.
pub(crate) const OUTCOME: &str = "outcome";
/// Where a call that started before its response was whole ended up. A call
/// that started once its response had arrived states none.
pub(crate) const PROVENANCE: &str = "provenance";
/// Set on a call whose arguments the provider changed after it started.
pub(crate) const REVISED: &str = "revised";
/// Why no dispatch took a call over, and whether it had finished.
pub(crate) const ABANDONED: &str = "abandoned";
pub(crate) const MODEL: &str = "model";
pub(crate) const THINKING: &str = "thinking";
/// What storage keeps of a replayed turn, both the key it rides its last
/// update under and the type of the event a structured client reads it as.
pub(crate) const TURN_TOTALS: &str = "turnTotals";
/// The `decision` events a replayed update hosts, the key they ride it under
/// until the replay is framed.
const DECISIONS: &str = "decisions";
/// The `notice` events a replayed update hosts, the key they ride it under
/// until the replay is framed, each beside its event id.
const NOTICES: &str = "notices";
const CARRIED_EVENT_ID: &str = "eventId";
const CARRIED_EVENT: &str = "event";
/// The config key a decision's title names its feature by.
const DECISION_LABEL: &str = "label";
/// What a decision's chip says.
const DECISION_CHIP: &str = "chip";
/// How loud a decision's chip is.
const DECISION_TONE: &str = "tone";
/// The type of the event that tells a structured client what one model
/// request of the running turn spent.
pub(crate) const TURN_USAGE: &str = "turnUsage";
/// Marks an update in `_meta.caudra` that only a structured client is sent.
pub(crate) const STRUCTURED_ONLY: &str = "structuredOnly";
/// Marks an update in `_meta.caudra` that no structured client is sent: the
/// creation of a call a structured client was already told is being written.
pub(crate) const PLAIN_ONLY: &str = "plainOnly";
/// Marks, beside [`PLAIN_ONLY`], what a running call printed so far, which a
/// structured client reads as a `shellOutput` tail instead, except where it
/// reads the call on a standard ACP child session.
pub(crate) const RUNNING_OUTPUT: &str = "runningOutput";
const UPDATE_POINTER: &str = "/params/update";
const UPDATE_META: &str = "_meta";
const NAMESPACE_POINTER: &str = "/params/update/_meta/caudra";
const PLAIN_ONLY_POINTER: &str = "/params/update/_meta/caudra/plainOnly";
pub(crate) const REQUIRED: &str =
    "Initialize with caudra/structuredOutput: 1 to read structured output";
/// The shortest wait for a retry worth telling beyond the chat.
const RETRY_TOLD_FROM_MS: u64 = 5_000;
const INVALID_PAGE: &str =
    "offset must be a UTF-8 byte boundary and limit must be between 4 and 65536";
const OUTPUT_UNAVAILABLE: &str =
    "This output snapshot is unavailable. Reload the call and use its current handle.";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OutputRequest {
    pub(crate) session_id: SessionId,
    pub(crate) tool_call_id: String,
    pub(crate) handle: String,
    #[serde(default)]
    pub(crate) offset: usize,
    pub(crate) limit: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OutputPage<'a> {
    handle: &'a str,
    bytes: usize,
    offset: usize,
    next_offset: Option<usize>,
    text: &'a str,
}

pub(crate) fn page<'a>(
    text: &'a str,
    request: &'a OutputRequest,
) -> Result<OutputPage<'a>, AcpError> {
    if !(4..=PAGE_BYTES).contains(&request.limit) || !text.is_char_boundary(request.offset) {
        return Err(invalid_params(INVALID_PAGE));
    }
    if handle(text) != request.handle {
        return Err(invalid_params(OUTPUT_UNAVAILABLE));
    }
    let end =
        text.floor_char_boundary(request.offset.saturating_add(request.limit).min(text.len()));
    Ok(OutputPage {
        handle: &request.handle,
        bytes: text.len(),
        offset: request.offset,
        next_offset: (end < text.len()).then_some(end),
        text: &text[request.offset..end],
    })
}

fn handle(text: &str) -> String {
    let mut hash = DefaultHasher::new();
    text.hash(&mut hash);
    format!("{:016x}", hash.finish())
}

/// A payload as a client is sent it, and the whole text when that payload only stands in for it.
pub(crate) type Bounded = Result<(Value, Option<Arc<str>>), serde_json::Error>;

pub(crate) fn bounded(value: &impl Serialize) -> Bounded {
    let text = serde_json::to_string(value)?;
    if text.len() <= INLINE_BYTES {
        return Ok((serde_json::from_str(&text)?, None));
    }
    Ok((
        json!({ "deferred": true, "bytes": text.len(), "handle": handle(&text) }),
        Some(text.into()),
    ))
}

/// [`bounded`] for a tool's output. A deferred output still lists the renders and refusals it
/// holds, so a client shows them without reading the output's pages.
pub(crate) fn bounded_output(output: &ToolOutput) -> Bounded {
    let (mut value, text) = bounded(output)?;
    if text.is_some() {
        let mut held = Held::default();
        held.add(output, &mut Vec::new());
        for (field, found) in [(RENDERS, held.renders), (REFUSALS, held.refusals)] {
            if !found.is_empty() {
                value[field] = Value::Array(found);
            }
        }
    }
    Ok((value, text))
}

/// What an output holds, each with its `path` from that output: the index of a batch's entry or of
/// a `code` run's call, outermost first.
#[derive(Default)]
struct Held {
    renders: Vec<Value>,
    refusals: Vec<Value>,
}

impl Held {
    fn add(&mut self, output: &ToolOutput, path: &mut Vec<usize>) {
        if let Some(refusal) = output.refusal() {
            self.refused(&refusal, path);
        }
        let nested: Vec<(Option<&Refusal>, Option<&ToolOutput>)> = match output {
            ToolOutput::HtmlRender { .. } | ToolOutput::SvgRender { .. } => {
                self.renders
                    .push(json!({ HELD_PATH: path, OUTPUT: output }));
                return;
            }
            ToolOutput::Batch { entries, .. } => entries
                .iter()
                .map(|entry| (None, entry.output.as_ref()))
                .collect(),
            ToolOutput::Code(run) => run
                .calls
                .iter()
                .map(|call| {
                    let hosted = call.hosted.as_ref();
                    let output = hosted.and_then(|hosted| hosted.output.as_ref());
                    (call.refusal.as_deref(), output)
                })
                .collect(),
            _ => return,
        };
        for (index, (refusal, output)) in nested.into_iter().enumerate() {
            path.push(index);
            if let Some(refusal) = refusal {
                self.refused(refusal, path);
            }
            if let Some(output) = output {
                self.add(output, path);
            }
            path.pop();
        }
    }

    /// A call of a `code` run and the output of the tool behind it hold the same refusal, which is
    /// listed once.
    fn refused(&mut self, refusal: &Refusal, path: &[usize]) {
        let found = json!({ HELD_PATH: path, REFUSAL: refusal });
        if self.refusals.last() != Some(&found) {
            self.refusals.push(found);
        }
    }
}

#[derive(Default)]
pub(crate) struct OutputCache {
    entries: VecDeque<(String, String, Arc<str>)>,
    bytes: usize,
}

impl OutputCache {
    pub(crate) fn insert(&mut self, call: &str, text: Arc<str>) {
        if text.len() > CACHE_BYTES {
            return;
        }
        let key = handle(&text);
        if self
            .entries
            .iter()
            .any(|(id, version, _)| id == call && version == &key)
        {
            return;
        }
        while self.bytes + text.len() > CACHE_BYTES || self.entries.len() >= CACHE_ENTRIES {
            if let Some((_, _, old)) = self.entries.pop_front() {
                self.bytes -= old.len();
            }
        }
        self.bytes += text.len();
        self.entries.push_back((call.to_owned(), key, text));
    }

    pub(crate) fn get(&self, request: &OutputRequest) -> Option<Arc<str>> {
        self.entries
            .iter()
            .find(|(id, key, _)| id == &request.tool_call_id && key == &request.handle)
            .map(|(_, _, text)| Arc::clone(text))
    }
}

pub(crate) fn stored_output(
    storage: &StateDir,
    request: &OutputRequest,
) -> Result<Arc<str>, AcpError> {
    let id = request
        .session_id
        .0
        .parse::<SessionRef>()
        .map_err(|_| invalid_params(OUTPUT_UNAVAILABLE))?;
    let output: ToolOutput = SessionDatabase::open_read_only(storage)
        .and_then(|db| db.tool_output(id.id(), &request.tool_call_id))
        .map_err(|error| match error {
            SessionError::Storage(StorageError::NotFound(_)) => invalid_params(OUTPUT_UNAVAILABLE),
            error => internal(&error),
        })?
        .ok_or_else(|| invalid_params(OUTPUT_UNAVAILABLE))?;
    serde_json::to_string(&output)
        .map(Arc::from)
        .map_err(|error| internal(&error))
}

pub(crate) fn policy(cwd: &Path) -> CardPolicy {
    CardPolicy::from(&ui_config(cwd))
}

/// The `[ui]` settings of a session in `cwd`, as its config files say now.
pub(crate) fn ui_config(cwd: &Path) -> UiConfig {
    let loaded = (|| {
        let path = global_config_path(&resolve_config_dir()?);
        let mut settings = load_global_config(&path)?.settings;
        settings.merge(load_project_config(&project_config_path(cwd))?);
        Ok::<_, ConfigFileError>(settings)
    })();
    match loaded
        .map_err(|error| error.to_string())
        .and_then(|settings| {
            settings
                .into_config(false)
                .map_err(|error| error.to_string())
        }) {
        Ok(config) => config.ui,
        Err(error) => {
            warn!(%error, "ACP UI settings could not be loaded");
            UiConfig::default()
        }
    }
}

pub(crate) fn effect(registry: &ToolRegistry, name: &str, input: Option<&Value>) -> ToolEffect {
    registry.get(name).map_or(ToolEffect::Unknown, |entry| {
        input
            .and_then(|input| entry.try_parse(input))
            .map_or(entry.effect, |call| entry.effect_for(&*call))
    })
}

/// What a call that has not started waits on.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Stage {
    Drafting,
    AwaitingApproval,
}

/// The `_meta.caudra` field that says a call waits on `stage`, or on nothing.
pub(crate) fn stage(stage: Option<Stage>) -> Value {
    json!({ STAGE: stage })
}

/// The `_meta.caudra` fields of a call the dispatch of its response took
/// over, which also ends any draft a retried response wrote of it.
pub(crate) fn adopted(revised: bool) -> Value {
    let mut fields = json!({ PROVENANCE: Provenance::Adopted, STAGE: null });
    if revised {
        fields[REVISED] = json!(true);
    }
    fields
}

/// The `_meta.caudra` fields of a call no dispatch will take over.
pub(crate) fn abandoned(abandonment: Abandonment) -> Value {
    json!({ PROVENANCE: Provenance::Abandoned, ABANDONED: abandonment, STAGE: null })
}

/// The `_meta.caudra` fields that clear what an abandoned call said of
/// itself, for a retried response that writes a call under the same id.
pub(crate) fn rewritten() -> Value {
    json!({ PROVENANCE: null, ABANDONED: null, OUTCOME: null })
}

pub(crate) fn only_structured(mut update: SessionUpdate) -> SessionUpdate {
    extend(&mut update, json!({ STRUCTURED_ONLY: true }));
    update
}

pub(crate) fn only_plain(mut update: SessionUpdate) -> SessionUpdate {
    extend(&mut update, json!({ PLAIN_ONLY: true }));
    update
}

/// What a running call printed so far, `update`, sent only to plain clients.
pub(crate) fn running_output(mut update: SessionUpdate) -> SessionUpdate {
    extend(
        &mut update,
        json!({ PLAIN_ONLY: true, RUNNING_OUTPUT: true }),
    );
    update
}

/// `update` for every client, if it is a running call's output as
/// [`running_output`] marked it.
pub(crate) fn for_every_client(update: &SessionUpdate) -> Option<SessionUpdate> {
    let SessionUpdate::ToolCallUpdate(call) = update else {
        return None;
    };
    call.meta
        .as_ref()?
        .get(META_NAMESPACE)?
        .get(RUNNING_OUTPUT)?;
    let mut call = call.clone();
    if let Some(Value::Object(fields)) = call
        .meta
        .as_mut()
        .and_then(|meta| meta.get_mut(META_NAMESPACE))
    {
        fields.shift_remove(RUNNING_OUTPUT);
        fields.shift_remove(PLAIN_ONLY);
    }
    Some(SessionUpdate::ToolCallUpdate(call))
}

pub(crate) fn extend(update: &mut SessionUpdate, fields: Value) {
    if fields.as_object().is_none_or(Map::is_empty) {
        return;
    }
    let meta = match update {
        SessionUpdate::ToolCall(call) => &mut call.meta,
        SessionUpdate::ToolCallUpdate(call) => &mut call.meta,
        SessionUpdate::AgentMessageChunk(chunk)
        | SessionUpdate::AgentThoughtChunk(chunk)
        | SessionUpdate::UserMessageChunk(chunk) => &mut chunk.meta,
        _ => return,
    };
    let namespace = meta
        .get_or_insert_with(Meta::new)
        .entry(META_NAMESPACE.to_owned())
        .or_insert_with(|| json!({}));
    if let (Some(namespace), Value::Object(fields)) = (namespace.as_object_mut(), fields) {
        namespace.extend(fields);
    }
}

/// The commission `update` is tagged with, as [`extend`] tags it.
pub(crate) fn commission_of(update: &SessionUpdate) -> Option<&str> {
    let meta = match update {
        SessionUpdate::ToolCall(call) => call.meta.as_ref(),
        SessionUpdate::ToolCallUpdate(call) => call.meta.as_ref(),
        SessionUpdate::AgentMessageChunk(chunk)
        | SessionUpdate::AgentThoughtChunk(chunk)
        | SessionUpdate::UserMessageChunk(chunk) => chunk.meta.as_ref(),
        _ => None,
    }?;
    meta.get(META_NAMESPACE)?.get(META_COMMISSION)?.as_str()
}

pub(crate) fn replay(
    updates: &mut Vec<SessionUpdate>,
    outputs: &HashMap<String, Arc<ToolOutput>>,
    records: &HashMap<String, ToolCallRecord>,
    history: &History,
    registry: &ToolRegistry,
    policy: &CardPolicy,
) {
    let documents: HashMap<_, _> = history
        .as_slice()
        .iter()
        .flat_map(|message| message.tool_result_documents.iter())
        .collect();
    let mut calls: HashMap<_, _> = history
        .as_slice()
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|block| {
            let ContentBlock::ToolUse {
                id, name, input, ..
            } = block
            else {
                return None;
            };
            Some((
                id.clone(),
                (
                    name.clone(),
                    effect(registry, name, Some(input)),
                    name.clone(),
                ),
            ))
        })
        .collect();
    let mut at = 0;
    while at < updates.len() {
        let update = &mut updates[at];
        at += 1;
        let mut restated = None;
        let fields = match update {
            SessionUpdate::ToolCall(call) => {
                let name = call
                    .meta
                    .as_ref()
                    .and_then(|meta| meta.get(META_NAMESPACE))
                    .and_then(|meta| meta.get("toolName"))
                    .and_then(Value::as_str)
                    .unwrap_or(&call.title);
                let effect = effect(registry, name, call.raw_input.as_ref());
                let fields =
                    json!({ CARD: policy.hints(name, effect, &call.title, Tense::Plain, false) });
                calls.insert(
                    call.tool_call_id.to_string(),
                    (name.to_owned(), effect, call.title.clone()),
                );
                fields
            }
            SessionUpdate::ToolCallUpdate(call) => {
                let id = call.tool_call_id.to_string();
                let Some((name, effect, title)) = calls.get(&id) else {
                    continue;
                };
                let Some(stored) = outputs.get(&id) else {
                    continue;
                };
                let Ok((output, _)) = bounded_output(stored) else {
                    continue;
                };
                let record = records.get(&id);
                restated = record
                    .and_then(revised_status)
                    .filter(|status| call.fields.status != Some(*status));
                let tense = if restated.or(call.fields.status) == Some(ToolCallStatus::Failed) {
                    Tense::Plain
                } else {
                    Tense::Past
                };
                let mut fields = json!({ OUTPUT: Value::Null, ANNOTATION: Value::Null, CARD: policy.hints(name, *effect, title, tense, false) });
                fields[OUTPUT] = output;
                if let Some(snippets) = laid_out(None, Some(stored)) {
                    fields[LAID_OUT] = snippets;
                }
                if let Some(documents) = documents.get(&id) {
                    fields["documents"] = json!(documents);
                }
                if let (Some(record), Some(fields)) = (record, fields.as_object_mut()) {
                    fields.extend(translate::recorded(record));
                }
                fields
            }
            _ => continue,
        };
        extend(update, fields);
        if let Some(status) = restated {
            let mut ended = only_structured(update.clone());
            if let SessionUpdate::ToolCallUpdate(call) = &mut ended {
                call.fields.status = Some(status);
            }
            take_field(update, DECISIONS);
            take_field(update, NOTICES);
            extend(update, json!({ PLAIN_ONLY: true }));
            updates.insert(at, ended);
            at += 1;
        }
    }
}

/// How a call adopted with revised arguments ended, which its stored result
/// does not say: that result is the error that told the model of the
/// revision, while the call's row ran the arguments that came first. A
/// plain client keeps the status the stored result gives it.
fn revised_status(record: &ToolCallRecord) -> Option<ToolCallStatus> {
    if record.provenance != Some(Provenance::Adopted) || !record.revised {
        return None;
    }
    Some(if record.outcome?.is_error() {
        ToolCallStatus::Failed
    } else {
        ToolCallStatus::Completed
    })
}

pub(crate) fn structured_replay(updates: &mut Vec<SessionUpdate>) {
    updates.retain_mut(|update| {
        let Some(meta) = replayed_meta(update).and_then(Option::as_mut) else {
            return true;
        };
        let Some(fields) = meta.get_mut(META_NAMESPACE).and_then(Value::as_object_mut) else {
            return true;
        };
        fields.remove(STRUCTURED_ONLY);
        fields.remove(PLAIN_ONLY).and_then(|value| value.as_bool()) != Some(true)
    });
}

fn replayed_meta(update: &mut SessionUpdate) -> Option<&mut Option<Meta>> {
    match update {
        SessionUpdate::UserMessageChunk(chunk)
        | SessionUpdate::AgentMessageChunk(chunk)
        | SessionUpdate::AgentThoughtChunk(chunk) => Some(&mut chunk.meta),
        SessionUpdate::ToolCall(call) => Some(&mut call.meta),
        SessionUpdate::ToolCallUpdate(call) => Some(&mut call.meta),
        _ => None,
    }
}

/// Puts a replayed turn's `totals` on `update`, the last of the turn, until
/// the replay is framed and [`take_carried`] sends them after it. Answers
/// whether `update` can carry them.
pub(crate) fn carry_turn_totals(update: &mut SessionUpdate, totals: &Value) -> bool {
    carried(update)
        .map(|namespace| namespace.insert(TURN_TOTALS.into(), totals.clone()))
        .is_some()
}

/// Puts a replayed `decision` event on `update`, the update that hosts it,
/// after any it already carries, until the replay is framed and
/// [`take_carried`] sends it after the update. Answers whether `update` can
/// carry it.
pub(crate) fn carry_decision(update: &mut SessionUpdate, decision: Value) -> bool {
    let Some(namespace) = carried(update) else {
        return false;
    };
    match namespace
        .entry(DECISIONS)
        .or_insert_with(|| Value::Array(Vec::new()))
    {
        Value::Array(decisions) => {
            decisions.push(decision);
            true
        }
        _ => false,
    }
}

fn carried(update: &mut SessionUpdate) -> Option<&mut Map<String, Value>> {
    replayed_meta(update)?
        .get_or_insert_with(Meta::new)
        .entry(META_NAMESPACE.to_owned())
        .or_insert_with(|| json!({}))
        .as_object_mut()
}

/// Puts a replayed `notice` on `update`, the update it follows, after any it
/// already carries, until the replay is framed and [`take_carried`] sends it
/// after the update under its event id. Answers whether `update` can carry it.
pub(crate) fn carry_notice(update: &mut SessionUpdate, notice: &ReplayedNotice) -> bool {
    let Some(namespace) = carried(update) else {
        return false;
    };
    match namespace
        .entry(NOTICES)
        .or_insert_with(|| Value::Array(Vec::new()))
    {
        Value::Array(notices) => {
            notices.push(json!({ CARRIED_EVENT_ID: notice.event_id, CARRIED_EVENT: notice.event }));
            true
        }
        _ => false,
    }
}

/// An event a replayed update carried, to send after it.
#[derive(Debug, PartialEq)]
pub(crate) struct Carried {
    /// What a client tells it apart by, where it is told one.
    pub(crate) event_id: Option<String>,
    pub(crate) event: Value,
}

impl From<Value> for Carried {
    fn from(event: Value) -> Self {
        Self {
            event_id: None,
            event,
        }
    }
}

/// Takes the events put on `update` to send after it, its decisions, its
/// notices, then its turn's totals, which leaves the update as it was before
/// it carried them.
pub(crate) fn take_carried(update: &mut SessionUpdate) -> Vec<Carried> {
    let mut listed = |field| match take_field(update, field) {
        Some(Value::Array(events)) => events,
        _ => Vec::new(),
    };
    let decisions = listed(DECISIONS);
    let notices = listed(NOTICES).into_iter().map(|mut notice| Carried {
        event_id: notice[CARRIED_EVENT_ID].as_str().map(str::to_owned),
        event: notice[CARRIED_EVENT].take(),
    });
    decisions
        .into_iter()
        .map(Carried::from)
        .chain(notices)
        .chain(take_field(update, TURN_TOTALS).map(Carried::from))
        .collect()
}

fn take_field(update: &mut SessionUpdate, field: &str) -> Option<Value> {
    let meta = replayed_meta(update)?;
    let fields = meta.as_mut()?;
    let namespace = fields.get_mut(META_NAMESPACE)?.as_object_mut()?;
    let taken = namespace.shift_remove(field)?;
    if namespace.is_empty() {
        fields.shift_remove(META_NAMESPACE);
    }
    if fields.is_empty() {
        *meta = None;
    }
    Some(taken)
}

pub(crate) fn preview(event: &AgentEvent) -> Option<Value> {
    let AgentEvent::ToolInputDelta {
        preview,
        size,
        body,
        roster,
        todos,
        patch,
        delegations,
        complete,
        ..
    } = event
    else {
        return None;
    };
    if preview.is_none()
        && size.is_none()
        && body.is_none()
        && roster.is_none()
        && todos.is_none()
        && patch.is_none()
        && delegations.is_empty()
        && !complete
    {
        return None;
    }
    Some(
        json!({ "preview": preview, "size": size, "body": body, "roster": roster, "todos": todos, "patch": patch, "delegations": delegations, "complete": complete }),
    )
}

/// The end of what a shell printed, as an output box shows it: without
/// escape sequences, at most [`TAIL_LINES`] lines and [`PAGE_BYTES`], from
/// the start of a line wherever one starts within them.
pub(crate) fn shell_tail(text: &str) -> String {
    let (mut tail, _) = strip_escape_sequences(&text[bytes_start(text, TAIL_WINDOW_BYTES)..]);
    if let Some(cut_short) = incomplete_escape_start(&tail) {
        tail.truncate(cut_short);
    }
    let lines = lines_start(&tail, TAIL_LINES);
    let start = lines + bytes_start(&tail[lines..], PAGE_BYTES);
    tail.drain(..start);
    tail
}

/// How many lines `text`, all a shell printed that its tail is cut from,
/// holds, which tells a reader how many lines its tail leaves out.
pub(crate) fn shell_lines(text: &str) -> usize {
    text.lines().count()
}

/// Where the last `lines` lines of `text` start.
fn lines_start(text: &str, lines: usize) -> usize {
    let body = text.strip_suffix('\n').unwrap_or(text);
    body.rmatch_indices('\n')
        .nth(lines.saturating_sub(1))
        .map_or(0, |(at, _)| at + 1)
}

/// Where the last `bytes` of `text` start: at the first line that starts
/// within them, else at a character boundary.
fn bytes_start(text: &str, bytes: usize) -> usize {
    let Some(cut) = text.len().checked_sub(bytes).filter(|&cut| cut > 0) else {
        return 0;
    };
    let cut = text.ceil_char_boundary(cut);
    if text[..cut].ends_with('\n') {
        return cut;
    }
    match text[cut..].find('\n') {
        Some(at) if cut + at + 1 < text.len() => cut + at + 1,
        _ => cut,
    }
}

pub(crate) fn event(event: &AgentEvent) -> Option<Value> {
    match event {
        AgentEvent::ToolOutput { id, content } => Some(
            json!({ "type": "shellOutput", "toolCallId": id, "tail": shell_tail(content), "bytes": content.len(), "lines": shell_lines(content) }),
        ),
        AgentEvent::TurnComplete(turn) => Some(
            json!({ "type": TURN_USAGE, "usage": turn.usage, "costUsd": turn.cost, "model": turn.model, "provider": turn.provider }),
        ),
        AgentEvent::Decision(note) => decision(event, &note.feature, Some(note.chip())),
        AgentEvent::DecisionPending(pending) => decision(
            event,
            &pending.feature,
            Some((pending.waiting_chip(), Tone::Pending)),
        ),
        AgentEvent::DecisionSettled(settled) => decision(
            event,
            &settled.feature,
            settled.quiet_chip().map(|words| (words, Tone::Quiet)),
        ),
        AgentEvent::ToolPending { .. }
        | AgentEvent::ToolAnnotation { .. }
        | AgentEvent::ModelUsage { .. }
        | AgentEvent::Compacting
        | AgentEvent::CompactionDone { .. }
        | AgentEvent::QueueItemConsumed { .. }
        | AgentEvent::QueueBatchConsumed { .. }
        | AgentEvent::QueueItemRemoved { .. }
        | AgentEvent::QueueCompactStarted { .. }
        | AgentEvent::QueueCompactFinished { .. }
        | AgentEvent::QueueDrained
        | AgentEvent::QueueChanged { .. }
        | AgentEvent::TaskGuidanceQueued { .. }
        | AgentEvent::BatchProgress(_)
        | AgentEvent::CodeProgress(_)
        | AgentEvent::Autopilot(_)
        | AgentEvent::GoalEvaluating { .. }
        | AgentEvent::GoalEvaluation { .. }
        | AgentEvent::GoalFinished { .. }
        | AgentEvent::GoalDeferred { .. }
        | AgentEvent::GoalLoopCap { .. }
        | AgentEvent::GoalStalled { .. }
        | AgentEvent::GoalWaiting { .. }
        | AgentEvent::GoalTurnLimit { .. }
        | AgentEvent::GoalSkipped { .. }
        | AgentEvent::GoalEvaluationFailed { .. }
        | AgentEvent::GoalClearedAfterError { .. }
        | AgentEvent::SettingsChanged { .. }
        | AgentEvent::ModelRerouted(_)
        | AgentEvent::Retry { .. }
        | AgentEvent::Nudge { .. }
        | AgentEvent::Injected { .. }
        | AgentEvent::Unrecorded { .. }
        | AgentEvent::Learned(_)
        | AgentEvent::LearnerActivity(_)
        | AgentEvent::MemoryChanged
        | AgentEvent::PromptProgress { .. }
        | AgentEvent::RequestWait { .. }
        | AgentEvent::AuthRestored => serde_json::to_value(event).ok(),
        AgentEvent::ProviderStall(_)
        | AgentEvent::UserExchangeAdmitted { .. }
        | AgentEvent::ChildUserMessage { .. }
        | AgentEvent::UserDocumentsStored { .. }
        | AgentEvent::TaskAdmitted(_)
        | AgentEvent::MessageStarted { .. }
        | AgentEvent::TextDelta { .. }
        | AgentEvent::ThinkingDelta { .. }
        | AgentEvent::ThinkingProgress { .. }
        | AgentEvent::ThinkingBoundary
        | AgentEvent::ToolInputDelta { .. }
        | AgentEvent::ToolStart(_)
        | AgentEvent::ToolDone(_)
        | AgentEvent::Question(_)
        | AgentEvent::QuestionClosed { .. }
        | AgentEvent::QuestionResolved { .. }
        | AgentEvent::CacheWarmEpisode(_)
        | AgentEvent::CacheHitSamples(_)
        | AgentEvent::TokenCalibration(_)
        | AgentEvent::ToolResultsSubmitted { .. }
        | AgentEvent::Done { .. }
        | AgentEvent::SessionTitle { .. }
        | AgentEvent::ProviderAccountRouted { .. }
        | AgentEvent::ProviderAccountExhausted(_)
        | AgentEvent::Error { .. }
        | AgentEvent::PermissionRequest(_)
        | AgentEvent::PermissionRequestUpdated(_)
        | AgentEvent::PermissionRequestResolved { .. }
        | AgentEvent::StreamReset
        | AgentEvent::ToolAdopted { .. }
        | AgentEvent::ToolAbandoned { .. }
        | AgentEvent::AuthRequired { .. }
        | AgentEvent::SubagentProgress { .. }
        | AgentEvent::SubagentFinished { .. }
        | AgentEvent::SubagentHistory { .. }
        | AgentEvent::ToolSnapshot { .. }
        | AgentEvent::ToolHeaderSnapshot { .. }
        | AgentEvent::LiveToolBuf { .. }
        | AgentEvent::Aside(_)
        | AgentEvent::AsideStep(_)
        | AgentEvent::SessionState(_)
        | AgentEvent::CommissionSpan(_)
        | AgentEvent::Hook(_) => None,
    }
}

/// The `_caudra/event` notice `params` of what a request waits for, as it stands `later`: a wait
/// for the provider lasted that much longer, and one to try again has that much less to go.
pub(crate) fn request_wait_later(mut params: Value, later: Duration) -> Value {
    let later = u64::try_from(later.as_millis()).unwrap_or(u64::MAX);
    if let Some(elapsed) = params.pointer_mut("/event/wait/elapsed_ms") {
        *elapsed = json!(elapsed.as_u64().unwrap_or_default().saturating_add(later));
    }
    if let Some(delay) = params.pointer_mut("/event/delay_ms") {
        *delay = json!(delay.as_u64().unwrap_or_default().saturating_sub(later));
    }
    params
}

/// Why the request `event` tells of takes unusually long, if it does. A wait too short to read
/// about is no delay.
fn request_delay(event: &AgentEvent) -> Option<RequestDelay> {
    match event {
        AgentEvent::RequestWait { wait: Some(wait) } if wait.elapsed_ms >= wait.slow_after_ms => {
            Some(RequestDelay::Slow {
                provider: wait.provider.clone(),
            })
        }
        AgentEvent::Retry { delay_ms, .. } if *delay_ms >= RETRY_TOLD_FROM_MS => {
            Some(RequestDelay::Retrying)
        }
        _ => None,
    }
}

/// A decision event as the agent serializes it, with the config key its
/// title names and, when it draws one, its chip's words and tone.
fn decision(
    event: &AgentEvent,
    feature: &DecisionFeature,
    chip: Option<(&str, Tone)>,
) -> Option<Value> {
    let mut value = serde_json::to_value(event).ok()?;
    let fields = value.as_object_mut()?;
    fields.insert(DECISION_LABEL.into(), json!(feature.label()));
    if let Some((words, tone)) = chip {
        fields.insert(DECISION_CHIP.into(), json!(words));
        fields.insert(DECISION_TONE.into(), json!(tone.as_str()));
    }
    Some(value)
}

/// The `decision` event a stored row replays as, the one its note sent live,
/// unless this build cannot name the row's feature.
pub(crate) fn stored_decision(row: &StoredEngineDecision) -> Option<Value> {
    event(&AgentEvent::from(DecisionNote::from_stored(row)?))
}

/// Whether the event `event` sends belongs to its run, so a connection gets
/// it exactly once, from the stored replay or from the run: a request's
/// `turnUsage` adds to the turn's replayed `turnTotals`, and a decision shows
/// on the run's rows to a connection that attaches before storage holds the
/// run. Every other event shows progress a later one or the stored
/// transcript supersedes.
fn run_scoped(event: &AgentEvent) -> bool {
    matches!(
        event,
        AgentEvent::TurnComplete(_)
            | AgentEvent::Decision(_)
            | AgentEvent::DecisionPending(_)
            | AgentEvent::DecisionSettled(_)
    )
}

pub(crate) struct Stream {
    policy: CardPolicy,
    calls: HashMap<String, (ToolEffect, String)>,
    message: String,
    thinking: Option<(Instant, bool)>,
    injected_user: Option<String>,
    notices: LiveNotices,
    whole_images: bool,
}

impl Stream {
    pub(crate) fn new(cwd: &Path) -> Self {
        Self {
            policy: policy(cwd),
            calls: HashMap::new(),
            message: String::new(),
            thinking: None,
            injected_user: None,
            notices: LiveNotices::default(),
            whole_images: false,
        }
    }

    /// The stream of a chat nothing stores, whose client cannot read a deferred output back. Its
    /// images go out whole: any other output also reaches the client as the call's raw text.
    pub(crate) fn unstored(cwd: &Path) -> Self {
        Self {
            whole_images: true,
            ..Self::new(cwd)
        }
    }

    /// The stream of a main session whose conversation holds `items`, which its notices count on
    /// from.
    pub(crate) fn following(self, items: &[HistoryItem]) -> Self {
        Self {
            notices: LiveNotices::following(items),
            ..self
        }
    }

    pub(crate) fn observe(
        &mut self,
        event: &AgentEvent,
        registry: &ToolRegistry,
        outbound: &Outbound,
        session: &SessionId,
        run: Option<u64>,
    ) -> Value {
        self.notices(event, outbound, session, run, None);
        self.fields(event, registry, outbound)
    }

    pub(crate) fn observe_child(
        &mut self,
        event: &AgentEvent,
        registry: &ToolRegistry,
        outbound: &Outbound,
        session: &SessionId,
        subagent: &str,
    ) -> Value {
        let duplicate = match event {
            AgentEvent::Injected { text, .. } => self.injected_user.take().as_ref() == Some(text),
            AgentEvent::ChildUserMessage { text, .. } => {
                self.injected_user = Some(text.clone());
                false
            }
            AgentEvent::MessageStarted { .. } => {
                self.injected_user = None;
                false
            }
            _ => false,
        };
        if matches!(event, AgentEvent::StreamReset) && !self.message.is_empty() {
            outbound.subagent_notice(
                subagent,
                EVENT_METHOD,
                json!({
                    "sessionId": session, "runId": null,
                    "event": { "type": STREAM_RESET, "messageId": self.message }
                }),
            );
            self.thinking = None;
        }
        if !duplicate {
            self.notices(event, outbound, session, None, Some(subagent));
        }
        self.fields(event, registry, outbound)
    }

    pub(crate) fn event_notice(
        &self,
        event: &AgentEvent,
        outbound: &Outbound,
        session: &SessionId,
        run: Option<u64>,
    ) -> Option<Value> {
        let notice = self::event(event)?;
        let id = CallId::generate().to_string();
        let notice = self.payload(&id, bounded(&notice), outbound);
        Some(json!({ "sessionId": session, "runId": run, "eventId": id, "event": notice }))
    }

    fn notices(
        &mut self,
        event: &AgentEvent,
        outbound: &Outbound,
        session: &SessionId,
        run: Option<u64>,
        subagent: Option<&str>,
    ) {
        let send = |params, fenced: bool| match (subagent, run) {
            (Some(subagent), _) => outbound.subagent_notice(subagent, EVENT_METHOD, params),
            (None, Some(run)) if fenced => outbound.run_notice(session, run, EVENT_METHOD, params),
            (None, _) => outbound.notify_ext(EVENT_METHOD, params),
        };
        if let AgentEvent::ProviderStall(stall) = event {
            outbound.provider_stalled(subagent, stall.as_deref());
        }
        if let Some(notice) = self.thinking_notice(event) {
            send(
                json!({ "sessionId": session, "runId": run, "event": notice }),
                false,
            );
        }
        if let Some(params) = self.event_notice(event, outbound, session, run) {
            match (event, subagent, run) {
                (AgentEvent::ToolOutput { id, .. }, None, Some(run)) => {
                    outbound.call_tail(id, run, params);
                }
                (AgentEvent::RequestWait { wait: None }, None, _) => {
                    outbound.request_wait(params, false, None);
                }
                (AgentEvent::RequestWait { .. } | AgentEvent::Retry { .. }, None, _) => {
                    outbound.request_wait(params, true, request_delay(event));
                }
                _ => send(params, run_scoped(event)),
            }
        }
        if subagent.is_none()
            && let Some(notice) = self.notices.observe(event)
        {
            let id = CallId::generate().to_string();
            send(
                json!({ "sessionId": session, "runId": run, "eventId": id, "event": notice }),
                true,
            );
        }
    }

    pub(crate) fn fields(
        &mut self,
        event: &AgentEvent,
        registry: &ToolRegistry,
        outbound: &Outbound,
    ) -> Value {
        let mut fields = Map::new();
        match event {
            AgentEvent::ToolPending { id, name } => {
                // A retried response writes a call under the id of one it
                // already started, and the run of that one is no longer this
                // draft's.
                self.calls.remove(id);
                fields.insert(STAGE.into(), json!(Stage::Drafting));
                fields.insert(
                    CARD.into(),
                    json!(self.policy.hints(
                        name,
                        effect(registry, name, None),
                        name,
                        Tense::Plain,
                        true
                    )),
                );
            }
            AgentEvent::ToolStart(start) => {
                self.calls
                    .insert(start.id.clone(), (start.effect, start.summary.clone()));
                fields.insert(STAGE.into(), Value::Null);
                if start.early {
                    fields.insert(PROVENANCE.into(), json!(Provenance::Early));
                }
                if let Some(output) = &start.output {
                    fields.insert(
                        OUTPUT.into(),
                        self.payload(&start.id, bounded_output(output), outbound),
                    );
                }
                if let Some(snippets) = laid_out(start.input.as_ref(), start.output.as_ref()) {
                    fields.insert(LAID_OUT.into(), snippets);
                }
                fields.insert(ANNOTATION.into(), json!(start.annotation));
                fields.insert(
                    CARD.into(),
                    json!(self.policy.hints(
                        &start.tool,
                        start.effect,
                        &start.summary,
                        Tense::Present,
                        false
                    )),
                );
            }
            AgentEvent::ToolDone(done) => {
                if !done.documents.is_empty() {
                    fields.insert("documents".into(), json!(done.documents));
                }
                let (effect, header) = self
                    .calls
                    .remove(&done.id)
                    .unwrap_or_else(|| (effect(registry, &done.tool, None), done.tool.to_string()));
                let output = if self.whole_images && matches!(done.output, ToolOutput::Image { .. })
                {
                    serde_json::to_value(&done.output).map(|image| (image, None))
                } else {
                    bounded_output(&done.output)
                };
                fields.insert(OUTPUT.into(), self.payload(&done.id, output, outbound));
                if let Some(snippets) = laid_out(None, Some(&done.output)) {
                    fields.insert(LAID_OUT.into(), snippets);
                }
                fields.insert(ANNOTATION.into(), json!(done.annotation));
                fields.insert(STAGE.into(), Value::Null);
                fields.insert(
                    CARD.into(),
                    json!(self.policy.hints(
                        &done.tool,
                        effect,
                        &header,
                        if done.is_error {
                            Tense::Plain
                        } else {
                            Tense::Past
                        },
                        false
                    )),
                );
            }
            AgentEvent::ToolInputDelta {
                id,
                name,
                preview: title,
                complete,
                ..
            } => {
                if let Some(preview) = preview(event) {
                    fields.insert(
                        "preview".into(),
                        self.payload(id, bounded(&preview), outbound),
                    );
                }
                let (effect, tense, drafting) = match self.calls.get(id) {
                    Some((effect, _)) => (*effect, Tense::Present, false),
                    None => {
                        fields.insert(STAGE.into(), json!((!complete).then_some(Stage::Drafting)));
                        (effect(registry, name, None), Tense::Plain, !complete)
                    }
                };
                fields.insert(
                    CARD.into(),
                    json!(self.policy.hints(
                        name,
                        effect,
                        title.as_deref().unwrap_or(name),
                        tense,
                        drafting
                    )),
                );
            }
            AgentEvent::StreamReset | AgentEvent::Done { .. } => self.calls.clear(),
            _ => {}
        }
        fields.into()
    }

    fn payload(&self, id: &str, serialized: Bounded, outbound: &Outbound) -> Value {
        match serialized {
            Ok((value, text)) => {
                if let Some(text) = text {
                    outbound.keep_output(id, text);
                }
                value
            }
            Err(error) => {
                warn!(%error, tool_call = id, "ACP structured output could not be serialized");
                Value::Null
            }
        }
    }

    fn thinking_notice(&mut self, event: &AgentEvent) -> Option<Value> {
        match event {
            AgentEvent::MessageStarted { id, .. } => {
                self.message = id.to_string();
                self.thinking = None;
            }
            AgentEvent::ThinkingProgress {
                estimated_tokens: None,
            } => {
                self.thinking = Some((Instant::now(), false));
            }
            AgentEvent::ThinkingDelta { text } if !text.is_empty() => {
                self.thinking
                    .get_or_insert_with(|| (Instant::now(), true))
                    .1 = true;
            }
            AgentEvent::ThinkingBoundary
            | AgentEvent::TextDelta { .. }
            | AgentEvent::ToolPending { .. }
            | AgentEvent::TurnComplete(_)
            | AgentEvent::Done { .. } => {
                if let Some((start, true)) = self.thinking.take() {
                    return Some(
                        json!({ "type": THINKING_DURATION, "messageId": self.message, "durationMs": start.elapsed().as_millis() }),
                    );
                }
            }
            _ => {}
        }
        None
    }
}

pub(crate) enum Legacy {
    Unchanged,
    Dropped,
    Stripped(Arc<str>),
}

pub(crate) fn media_projection(line: &str) -> Option<Arc<str>> {
    if !line.contains("\"media\"") || !line.contains("\"image\"") {
        return None;
    }
    let mut value: Value = serde_json::from_str(line).ok()?;
    let content = value.pointer_mut("/params/update/content")?;
    if content.get("type")?.as_str()? != "image"
        || content.pointer("/_meta/caudra/media/sha256").is_none()
    {
        return None;
    }
    content["data"] = json!("");
    Some(value.to_string().into())
}

pub(crate) fn legacy(line: &str) -> Legacy {
    if !line.contains("\"caudra\"") && !line.contains(EVENT_METHOD) {
        return Legacy::Unchanged;
    }
    let Ok(mut value) = serde_json::from_str::<Value>(line) else {
        return Legacy::Unchanged;
    };
    if value.get("method").and_then(Value::as_str) == Some(EVENT_METHOD) {
        return Legacy::Dropped;
    }
    let Some(fields) = value
        .pointer_mut(NAMESPACE_POINTER)
        .and_then(Value::as_object_mut)
    else {
        return Legacy::Unchanged;
    };
    if fields.remove(STRUCTURED_ONLY).is_some() {
        return Legacy::Dropped;
    }
    let mut changed = fields.shift_remove(PLAIN_ONLY).is_some();
    changed |= fields.shift_remove(RUNNING_OUTPUT).is_some();
    for field in STRUCTURED_FIELDS {
        changed |= fields.shift_remove(field).is_some();
    }
    let mut stamped = false;
    for field in MESSAGE_FIELDS {
        stamped |= fields.shift_remove(field).is_some();
    }
    if stamped && fields.is_empty() {
        drop_emptied_meta(&mut value);
    }
    if changed || stamped {
        Legacy::Stripped(value.to_string().into())
    } else {
        Legacy::Unchanged
    }
}

/// Takes the `_meta` off a chunk that only its stamp gave one, which leaves
/// the line every client was sent before a chunk was stamped.
fn drop_emptied_meta(value: &mut Value) {
    let Some(update) = value
        .pointer_mut(UPDATE_POINTER)
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    let emptied = update
        .get_mut(UPDATE_META)
        .and_then(Value::as_object_mut)
        .is_some_and(|meta| {
            meta.shift_remove(META_NAMESPACE);
            meta.is_empty()
        });
    if emptied {
        update.shift_remove(UPDATE_META);
    }
}

/// Whether `line` is an update no structured client is sent.
pub(crate) fn plain_only(line: &str) -> bool {
    line.contains(PLAIN_ONLY)
        && serde_json::from_str::<Value>(line)
            .is_ok_and(|value| value.pointer(PLAIN_ONLY_POINTER).is_some())
}

pub(crate) fn routing_meta(meta: &Value) -> Value {
    let mut meta = meta.clone();
    if let Some(Value::Object(caudra)) = meta.get_mut(META_NAMESPACE) {
        for field in STRUCTURED_FIELDS {
            caudra.remove(field);
        }
    }
    meta
}
