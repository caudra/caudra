use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use agent_client_protocol_schema::v1::{
    Error as AcpError, Meta, SessionId, SessionUpdate, ToolCallStatus,
};
use caudra_agent::card::{CardPolicy, Tense};
use caudra_agent::tools::{ToolEffect, ToolRegistry};
use caudra_agent::{AgentEvent, History, ToolOutput};
use caudra_config::UiConfig;
use caudra_config::config_file::{
    ConfigFileError, global_config_path, load_global_config, load_project_config,
    project_config_path, resolve_config_dir,
};
use caudra_providers::ContentBlock;
use caudra_storage::id::{CaudraId, SessionRef};
use caudra_storage::sessions::{SessionDatabase, SessionError};
use caudra_storage::{StateDir, StorageError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tracing::warn;

use crate::errors::{internal, invalid_params};
use crate::outbound::Outbound;
use crate::translate::META_NAMESPACE;
use crate::turn::META_DURATION_MS;

#[cfg(test)]
pub(crate) mod tests;

pub(crate) const CAPABILITY: &str = "caudra/structuredOutput";
pub(crate) const OUTPUT_METHOD: &str = "_caudra/tool/output";
pub(crate) const EVENT_METHOD: &str = "_caudra/event";
pub(crate) const INLINE_BYTES: usize = 256 * 1024;
pub(crate) const PAGE_BYTES: usize = 64 * 1024;
const CACHE_BYTES: usize = 64 * 1024 * 1024;
const CACHE_ENTRIES: usize = 64;
const STRUCTURED_FIELDS: [&str; 8] = [
    "output",
    "card",
    "preview",
    "annotation",
    "documents",
    STAGE,
    OUTCOME,
    META_DURATION_MS,
];
/// What the first chunk of an assistant message says of the request that
/// produced it, the only `_meta.caudra` a chunk of its text carries.
const MESSAGE_FIELDS: [&str; 2] = [MODEL, THINKING];
/// What a call that has not started waits on, `null` once it waits no more.
pub(crate) const STAGE: &str = "stage";
/// How a call that did not end well ended.
pub(crate) const OUTCOME: &str = "outcome";
pub(crate) const MODEL: &str = "model";
pub(crate) const THINKING: &str = "thinking";
/// Marks an update in `_meta.caudra` that only a structured client is sent.
pub(crate) const STRUCTURED_ONLY: &str = "structuredOnly";
/// Marks an update in `_meta.caudra` that no structured client is sent: the
/// creation of a call a structured client was already told is being written.
pub(crate) const PLAIN_ONLY: &str = "plainOnly";
const UPDATE_POINTER: &str = "/params/update";
const UPDATE_META: &str = "_meta";
const NAMESPACE_POINTER: &str = "/params/update/_meta/caudra";
const PLAIN_ONLY_POINTER: &str = "/params/update/_meta/caudra/plainOnly";
pub(crate) const REQUIRED: &str =
    "Initialize with caudra/structuredOutput: 1 to read structured output";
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

pub(crate) fn bounded(
    value: &impl Serialize,
) -> Result<(Value, Option<Arc<str>>), serde_json::Error> {
    let text = serde_json::to_string(value)?;
    if text.len() <= INLINE_BYTES {
        return Ok((serde_json::from_str(&text)?, None));
    }
    Ok((
        json!({ "deferred": true, "bytes": text.len(), "handle": handle(&text) }),
        Some(text.into()),
    ))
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
        Ok(config) => CardPolicy::from(&config.ui),
        Err(error) => {
            warn!(%error, "ACP card settings could not be loaded");
            CardPolicy::from(&UiConfig::default())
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

pub(crate) fn only_structured(mut update: SessionUpdate) -> SessionUpdate {
    extend(&mut update, json!({ STRUCTURED_ONLY: true }));
    update
}

pub(crate) fn only_plain(mut update: SessionUpdate) -> SessionUpdate {
    extend(&mut update, json!({ PLAIN_ONLY: true }));
    update
}

pub(crate) fn extend(update: &mut SessionUpdate, fields: Value) {
    let meta = match update {
        SessionUpdate::ToolCall(call) => &mut call.meta,
        SessionUpdate::ToolCallUpdate(call) => &mut call.meta,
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

pub(crate) fn replay(
    updates: &mut [SessionUpdate],
    outputs: &HashMap<String, Arc<ToolOutput>>,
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
    for update in updates {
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
                    json!({ "card": policy.hints(name, effect, &call.title, Tense::Plain, false) });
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
                let Some(output) = outputs.get(&id) else {
                    continue;
                };
                let Ok((output, _)) = bounded(output) else {
                    continue;
                };
                let tense = if call.fields.status == Some(ToolCallStatus::Failed) {
                    Tense::Plain
                } else {
                    Tense::Past
                };
                let mut fields = json!({ "output": output, "card": policy.hints(name, *effect, title, tense, false) });
                if let Some(documents) = documents.get(&id) {
                    fields["documents"] = json!(documents);
                }
                fields
            }
            _ => continue,
        };
        extend(update, fields);
    }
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

pub(crate) fn event(event: &AgentEvent) -> Option<Value> {
    match event {
        AgentEvent::ToolOutput { id, content } => {
            let start = content.ceil_char_boundary(content.len().saturating_sub(PAGE_BYTES));
            Some(
                json!({ "type": "shellOutput", "toolCallId": id, "tail": &content[start..], "bytes": content.len() }),
            )
        }
        AgentEvent::TurnComplete(turn) => Some(
            json!({ "type": "turnUsage", "usage": turn.usage, "costUsd": turn.cost, "model": turn.model, "provider": turn.provider }),
        ),
        AgentEvent::ToolPending { .. }
        | AgentEvent::ToolAnnotation { .. }
        | AgentEvent::Decision(_)
        | AgentEvent::DecisionPending(_)
        | AgentEvent::DecisionSettled(_)
        | AgentEvent::ModelUsage { .. }
        | AgentEvent::Compacting
        | AgentEvent::CompactionDone { .. }
        | AgentEvent::QueueItemConsumed { .. }
        | AgentEvent::QueueBatchConsumed { .. }
        | AgentEvent::QueueItemRemoved { .. }
        | AgentEvent::QueueCompactStarted { .. }
        | AgentEvent::QueueCompactFinished { .. }
        | AgentEvent::QueueDrained
        | AgentEvent::TaskGuidanceQueued { .. }
        | AgentEvent::BatchProgress(_)
        | AgentEvent::CodeProgress(_)
        | AgentEvent::Workflow(_)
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
        | AgentEvent::AuthRestored => serde_json::to_value(event).ok(),
        AgentEvent::UserExchangeAdmitted { .. }
        | AgentEvent::UserDocumentsStored { .. }
        | AgentEvent::TaskAdmitted(_)
        | AgentEvent::MessageStarted { .. }
        | AgentEvent::TextDelta { .. }
        | AgentEvent::ThinkingDelta { .. }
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
        | AgentEvent::AccountRouted { .. }
        | AgentEvent::AccountExhausted(_)
        | AgentEvent::Error { .. }
        | AgentEvent::PermissionRequest(_)
        | AgentEvent::PermissionRequestUpdated(_)
        | AgentEvent::PermissionRequestResolved { .. }
        | AgentEvent::StreamReset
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
        | AgentEvent::Automation(_) => None,
    }
}

pub(crate) struct Stream {
    policy: CardPolicy,
    calls: HashMap<String, (ToolEffect, String)>,
    message: String,
    thinking: Option<Instant>,
}

impl Stream {
    pub(crate) fn new(cwd: &Path) -> Self {
        Self {
            policy: policy(cwd),
            calls: HashMap::new(),
            message: String::new(),
            thinking: None,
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
        if let Some(notice) = self.thinking_notice(event) {
            outbound.notify_ext(
                EVENT_METHOD,
                json!({ "sessionId": session, "runId": run, "event": notice }),
            );
        }
        if let Some(notice) = self::event(event) {
            let id = CaudraId::generate().to_string();
            let notice = self.payload(&id, &notice, outbound);
            outbound.notify_ext(
                EVENT_METHOD,
                json!({ "sessionId": session, "runId": run, "eventId": id, "event": notice }),
            );
        }
        let mut fields = Map::new();
        match event {
            AgentEvent::ToolPending { name, .. } => {
                fields.insert(STAGE.into(), json!(Stage::Drafting));
                fields.insert(
                    "card".into(),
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
                if let Some(output) = &start.output {
                    fields.insert("output".into(), self.payload(&start.id, output, outbound));
                }
                fields.insert("annotation".into(), json!(start.annotation));
                fields.insert(
                    "card".into(),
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
                fields.insert(
                    "output".into(),
                    self.payload(&done.id, &done.output, outbound),
                );
                fields.insert("annotation".into(), json!(done.annotation));
                fields.insert(STAGE.into(), Value::Null);
                fields.insert(
                    "card".into(),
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
                    fields.insert("preview".into(), self.payload(id, &preview, outbound));
                }
                let (effect, tense, drafting) = match self.calls.get(id) {
                    Some((effect, _)) => (*effect, Tense::Present, false),
                    None => {
                        fields.insert(STAGE.into(), json!((!complete).then_some(Stage::Drafting)));
                        (effect(registry, name, None), Tense::Plain, !complete)
                    }
                };
                fields.insert(
                    "card".into(),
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

    fn payload(&self, id: &str, value: &impl Serialize, outbound: &Outbound) -> Value {
        match bounded(value) {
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
            AgentEvent::ThinkingDelta { .. } => {
                self.thinking.get_or_insert_with(Instant::now);
            }
            AgentEvent::ThinkingBoundary
            | AgentEvent::TextDelta { .. }
            | AgentEvent::ToolPending { .. }
            | AgentEvent::TurnComplete(_)
            | AgentEvent::Done { .. } => {
                if let Some(start) = self.thinking.take() {
                    return Some(
                        json!({ "type": "thinkingDuration", "messageId": self.message, "durationMs": start.elapsed().as_millis() }),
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
