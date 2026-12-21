use std::collections::HashMap;
use std::future::Future;
use std::mem;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::structured::{self, OutputRequest};
use agent_client_protocol_schema::v1::{
    AgentResponse, CancelRequestNotification, CloseSessionRequest, CloseSessionResponse,
    DeleteSessionRequest, Error as AcpError, ExtResponse, ForkSessionRequest, InitializeRequest,
    ListSessionsRequest, LoadSessionRequest, NewSessionRequest, PromptRequest, RequestId,
    ResumeSessionRequest, SessionConfigOptionValue, SessionId, SetSessionConfigOptionRequest,
    SetSessionConfigOptionResponse, SetSessionModeRequest, SetSessionModeResponse,
};
use caudra_agent::background::BackgroundTasks;
use caudra_agent::session::anchor::HistoryAnchor;
use caudra_agent::session::control::{
    ModeModel, ModeSelected, QueueRequest, SessionCommand, SessionModel, UnsupportedControl,
};
use caudra_agent::types::Answerer;
use caudra_providers::ThinkingConfig;
use caudra_storage::commission_spans::CommissionSpan;
use caudra_storage::id::SessionRef;
use caudra_storage::sessions::{StoredMode, mark_opened};
use flume::{Sender, WeakSender};
use serde::{Deserialize, Serialize};
use serde_json::value::to_raw_value;
use serde_json::{Value, json};
use tracing::{debug, info, warn};

use crate::asks::{ClientProfile, cancel_unsent, permission_answer, settle};
use crate::auth::{AUTHENTICATE, auth_method};
use crate::catalog::{MODELS_FAVORITE, MODELS_LIST};
use crate::child_work::{
    BackgroundOutcome, ChildView, SUBAGENT_CANCEL, StopOutcome, TASK_BACKGROUND, TASK_KILL,
    agent_background, promotion_refused, shell_stop, split_child_session, unknown_task,
};
use crate::commands::cd_args;
use crate::editors::ConnectionEditors;
use crate::errors::{
    INITIALIZE_FIRST, PAUSED, PAUSED_KIND, POLICY_DENIED_KIND, SHUTTING_DOWN, being_removed,
    busy_starting, control_error, control_paused, internal, invalid_params, invalid_request,
    not_served, params, parse_params, request_cancelled, session_ended, still_replaying,
    still_stopping, unknown_session,
};
use crate::goal_state::GoalState;
#[cfg(test)]
use crate::lifecycle::StartStep;
use crate::lifecycle::{
    CloseContext, Closing, FailedRuntime, Incarnation, LiveFork, META_MODE, Reopen, StartContext,
    StartRequest, asks_to_leave_notice, default_mode, load_response, resume_for, spawn_close,
    spawn_start,
};
use crate::listing::{RELATIVE_CWD, list_sessions, with_prompts};
use crate::methods;
use crate::native::SAVE_PERMISSION_RULE;
use crate::outbound::{
    Answer, AskKind, CANCEL_REQUEST_METHOD, Caller, ConnectionId, Line, Observer, Outbound,
    ReplayRead, ReservedReplay, replay_lines,
};
use crate::ownership::SessionOwnership;
use crate::policy::ConnectionPolicy;
use crate::prompt_queue::{
    META_QUEUE, QUEUE_ADMISSION, QUEUE_DELIVERY, QUEUE_EDIT, QUEUE_GET, QUEUE_LIST, QUEUE_MOVE,
    QUEUE_PLACE, QUEUE_REMOVE, QUEUE_SEND, queue_listing,
};
use crate::restore::{TranslatedReplay, read_replay, stored_spans};
use crate::server::{Connection, ConnectionRole, Incoming, Queued, Server, SessionSlot};
use crate::session::{SessionState, acp_mode_id, in_force_meta};
use crate::tabs::{TAB_SESSION, withdraw_client};
use crate::transcript::{ReplayExtent, TranscriptSpan};
use crate::translate::META_NAMESPACE;
use crate::{
    agent_open, btw, changes, compose, controls, estimate, implement, locked, mcp_resources,
    observe, rename, rewind, shell_control, task_output, task_queue, tasks, transcript,
};

pub(crate) const INITIALIZE: &str = "initialize";
const SESSION_NEW: &str = "session/new";
pub(crate) const SESSION_LOAD: &str = "session/load";
const SESSION_RESUME: &str = "session/resume";
const SESSION_FORK: &str = "session/fork";
const SESSION_LIST: &str = "session/list";
pub(crate) const SESSION_CLOSE: &str = "session/close";
const SESSION_DELETE: &str = "session/delete";
pub(crate) const SESSION_PROMPT: &str = "session/prompt";
pub(crate) const SESSION_SET_MODE: &str = "session/set_mode";
const SESSION_SET_CONFIG_OPTION: &str = "session/set_config_option";
pub(crate) const SESSION_CANCEL: &str = "session/cancel";
pub(crate) const SESSION_CANCEL_FENCED: &str = "_caudra/session/cancel";
/// The mode a new session opens in when its client names none, asked before it starts one.
pub(crate) const SESSION_DEFAULTS: &str = "_caudra/session/defaults";
const SESSION_METHOD_PREFIX: &str = "session/";
const VALUE_ID_EXPECTED: &str = "config option expects a value id";
const BOOLEAN_EXPECTED: &str = "config option expects a boolean value";
const UNKNOWN_CONFIG_OPTION: &str = "this session offers no config option";
const UNKNOWN_PERMISSION_MODE: &str = "unknown permission mode";
pub(crate) const MODEL_NOT_ALLOWED: &str = "model is not allowed by policy";
const UNKNOWN_EFFORT: &str = "the session's model offers no effort level";
const RELATIVE_DIRECTORY: &str = "additionalDirectories entries must be absolute paths";
pub(crate) const MAX_STARTS_IN_FLIGHT: usize = 64;

/// The one field every session method shares, read before the rest so the
/// session can be found, or waited for, first.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionScoped {
    session_id: SessionId,
}

#[derive(Deserialize)]
struct SessionDefaultsRequest {
    cwd: PathBuf,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelRequest {
    session_id: SessionId,
    #[serde(rename = "_meta")]
    meta: Option<CancelMeta>,
}

#[derive(Deserialize)]
struct CancelMeta {
    caudra: Option<CancelFence>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelFence {
    run_id: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubagentTarget {
    session_id: SessionId,
    subagent_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskTarget {
    session_id: SessionId,
    task_id: String,
}

/// Where a request naming a stored session goes.
pub(crate) enum Target<'a> {
    /// Answered once the session settles.
    Queued,
    Active(&'a mut SessionState),
    Stored(SessionRef),
}

pub(crate) struct Replayed {
    id: Incarnation,
    caller: Caller,
    session: SessionId,
    connection: Outbound,
    reading: ReplayRead,
    reserved: ReservedReplay,
    queue: Option<Value>,
    /// What the connection watches when it only observes the session rather than loading it.
    observer: Option<Observer>,
    result: Result<ReplaySnapshot, AcpError>,
    cost: ReplayCost,
}

struct ReplaySnapshot {
    lines: Vec<Line>,
    through: Option<u64>,
    /// The commission markers an observer is told of, none for a load.
    spans: Vec<CommissionSpan>,
    /// Which units of the transcript a tail showed.
    transcript: Option<TranscriptSpan>,
}

/// Where a replay of a running session spent its time, and what it carried.
#[derive(Default)]
struct ReplayCost {
    /// From the load's admission until the session's queue was listed.
    queue_wait: Duration,
    /// Storage reads, the ones a save raced included.
    read: Duration,
    reads: usize,
    translate: Duration,
    stored_items: usize,
    replayed_messages: usize,
    tool_outputs: usize,
    lines: usize,
    bytes: usize,
    transcript: Option<TranscriptSpan>,
}

impl ReplayCost {
    fn translated(&mut self, translated: &TranslatedReplay) {
        self.stored_items = translated.stored_items;
        self.replayed_messages = translated.replayed_messages;
        self.tool_outputs = translated.tool_outputs;
        self.transcript.clone_from(&translated.transcript);
    }

    fn lines(&mut self, lines: &[Line]) {
        self.lines = lines.len();
        self.bytes = lines.iter().map(|line| line.len()).sum();
    }

    fn log(&self, session: &SessionId, tabs: bool, attach: Duration, error: Option<&AcpError>) {
        info!(
            %session,
            tabs,
            error = error.map(|error| error.message.as_str()),
            queue_wait_ms = self.queue_wait.as_millis(),
            read_ms = self.read.as_millis(),
            reads = self.reads,
            translate_ms = self.translate.as_millis(),
            attach_ms = attach.as_millis(),
            stored_items = self.stored_items,
            replayed_messages = self.replayed_messages,
            tool_outputs = self.tool_outputs,
            lines = self.lines,
            bytes = self.bytes,
            transcript_total = self.transcript.as_ref().map(|span| span.total),
            transcript_start = self.transcript.as_ref().map(|span| span.start),
            "session replay served"
        );
    }
}

/// Reads storage behind `reading`'s fence, counting the reads a save raced.
fn read_snapshot<T>(
    reading: &ReplayRead,
    cost: &mut ReplayCost,
    mut read: impl FnMut() -> Result<T, AcpError>,
) -> Result<(T, Option<u64>), AcpError> {
    let started = Instant::now();
    let read = reading.read(|| {
        cost.reads += 1;
        read()
    });
    cost.read = started.elapsed();
    read
}

pub(crate) enum SelectedSetting {
    Model(Box<SessionModel>),
    Mode(Box<ModeSelected>),
    Thinking(ThinkingConfig),
    Fast(bool),
    Permissions,
}

pub(crate) struct SettingsSelected {
    session: SessionId,
    outbound: Outbound,
    /// `None` when the server selected the setting itself, and only `applied` hears of it.
    caller: Option<Caller>,
    mode_response: bool,
    result: Result<SelectedSetting, AcpError>,
    applied: Sender<Result<(), AcpError>>,
}

type SettingFuture = Pin<Box<dyn Future<Output = Result<SelectedSetting, AcpError>> + Send>>;

/// Has the server apply `result`, the setting selected for `session`, and answer `caller`, when
/// there is one, as a `mode_response` or a config option's. Resolves once the server applied it,
/// to whether it did.
pub(crate) async fn apply_setting(
    events: WeakSender<Incoming>,
    session: SessionId,
    outbound: Outbound,
    caller: Option<Caller>,
    mode_response: bool,
    result: Result<SelectedSetting, AcpError>,
) -> Result<(), AcpError> {
    let Some(events) = events.upgrade() else {
        if let Some(caller) = caller {
            outbound.reply(caller, Err(session_ended()));
        }
        return Err(session_ended());
    };
    let (applied, response) = flume::bounded(1);
    let _ = events.send(Incoming::SettingsSelected(Box::new(SettingsSelected {
        session,
        outbound,
        caller,
        mode_response,
        result,
        applied,
    })));
    response
        .recv_async()
        .await
        .unwrap_or_else(|_| Err(session_ended()))
}

enum ReplayQueued {
    Request(Value),
    Cancelled(RequestId),
}

pub(crate) struct Replaying {
    id: Incarnation,
    caller: Caller,
    session: SessionId,
    outbound: Outbound,
    events: WeakSender<Incoming>,
    queued: Vec<ReplayQueued>,
}

impl Drop for Replaying {
    fn drop(&mut self) {
        self.outbound.resume_replay(self.caller.connection);
        if let Some(opener) = self.outbound.release_attachment()
            && let Some(events) = self.events.upgrade()
        {
            let _ = events.send(Incoming::ReplayReleased {
                session: self.session.clone(),
                outbound: self.outbound.clone(),
                opener,
            });
        }
    }
}

impl Server {
    pub(crate) fn handle_message(&mut self, from: ConnectionId, raw: Value) {
        if self.awaits_models(from, &raw) {
            self.model_specs.wait(Queued { from, message: raw });
            self.read_models();
            return;
        }
        let id = raw.get("id").map(request_id);
        let remote = self.connections.get_mut(&from).and_then(|connection| {
            let current = connection.policy_source.as_ref()?();
            connection.policy = Some(Arc::new(current.connection));
            Some((current.enabled, current.paused))
        });
        if remote.is_some_and(|(enabled, _)| !enabled) {
            self.disconnect(from);
            return;
        }
        let paused = remote.is_some_and(|(_, paused)| paused);
        if raw.get("result").is_some() || raw.get("error").is_some() {
            if paused {
                self.refuse_answer(from, &raw);
            } else if !self.refuse_observer_answer(from, &raw) {
                self.handle_response(from, &raw);
            }
            return;
        }
        if paused
            && let Some(method) = raw.get("method").and_then(Value::as_str)
            && !self.read_only_request(method, &raw)
        {
            if let Some(request) = id {
                self.respond(
                    Caller {
                        connection: from,
                        request,
                    },
                    Err(control_paused()),
                );
            }
            return;
        }
        if let Some(method) = raw.get("method").and_then(Value::as_str)
            && let Some(observed) = self.observed_by(from, method, &raw)
        {
            if let Some(request) = id {
                self.answer_observer(
                    Caller {
                        connection: from,
                        request,
                    },
                    method,
                    &observed,
                );
            }
            return;
        }
        if id.is_some()
            && let Some(queued) = self
                .connections
                .get_mut(&from)
                .and_then(|connection| connection.replaying.as_mut())
        {
            queued.queued.push(ReplayQueued::Request(raw));
            return;
        }
        let caller = id.map(|request| Caller {
            connection: from,
            request,
        });
        let Some(method) = raw.get("method").and_then(Value::as_str).map(str::to_owned) else {
            if let Some(caller) = caller {
                self.respond(caller, Err(AcpError::invalid_request()));
            }
            return;
        };
        match caller {
            Some(caller) => self.handle_request(&method, caller, raw),
            None => self.handle_notification(from, &method, raw),
        }
    }

    /// Whether `raw` waits for the models to be read: it answers with them,
    /// or an earlier message from `from` waits, which it must not overtake.
    fn awaits_models(&self, from: ConnectionId, raw: &Value) -> bool {
        !self.stopping
            && !self.model_specs.is_read()
            && (self.model_specs.waits_on(from)
                || matches!(
                    raw.get("method").and_then(Value::as_str),
                    Some(INITIALIZE | MODELS_LIST | MODELS_FAVORITE)
                ))
    }

    pub(crate) fn read_only_request(&self, method: &str, raw: &Value) -> bool {
        match method {
            INITIALIZE
            | SESSION_LIST
            | structured::OUTPUT_METHOD
            | MODELS_LIST
            | QUEUE_LIST
            | QUEUE_GET
            | tasks::TASK_LIST
            | tasks::TASK_TRANSCRIPT
            | transcript::SESSION_TRANSCRIPT
            | task_output::TASK_OUTPUT
            | task_queue::TASK_QUEUE_LIST
            | changes::SESSION_CHANGES
            | changes::SESSION_CHANGES_DIFF
            | changes::DIFF
            | mcp_resources::MCP_RESOURCES
            | mcp_resources::MCP_RESOURCE_READ
            | estimate::TOKENS_ESTIMATE => true,
            SESSION_LOAD | SESSION_RESUME => session_scope(raw).is_ok_and(|session| {
                matches!(self.sessions.get(&session), Some(SessionSlot::Active(_)))
            }),
            _ => false,
        }
    }

    fn refuse_answer(&self, from: ConnectionId, raw: &Value) {
        let Some(id) = raw.get("id").and_then(Value::as_i64) else {
            return;
        };
        for slot in self.sessions.values() {
            if let SessionSlot::Active(state) = slot
                && state
                    .outbound
                    .refuse_answer(&state.id(), id, from, PAUSED_KIND, PAUSED)
            {
                return;
            }
        }
    }

    fn handle_request(&mut self, method: &str, caller: Caller, raw: Value) {
        if self.stopping {
            return self.respond(caller, Err(internal(SHUTTING_DOWN)));
        }
        if method == INITIALIZE {
            let result = self.initialize(caller.connection, &raw);
            return self.respond(caller, result);
        }
        if self.client(caller.connection).is_none()
            && (method.starts_with(SESSION_METHOD_PREFIX)
                || [
                    rewind::SESSION_FORK_BEFORE,
                    rewind::SESSION_REWIND,
                    rewind::SESSION_RETRY,
                    rename::SESSION_RENAME,
                    SESSION_CANCEL_FENCED,
                    observe::SESSION_OBSERVE,
                    agent_open::AGENT_OPEN,
                    controls::HOOK_CONTROL,
                    controls::GOAL_CONTROL,
                    controls::AUTOPILOT_CONTROL,
                    controls::SESSION_REVERT,
                    controls::SESSION_UNREVERT,
                    controls::LIVE_SWITCH,
                    controls::RETRY_NOW,
                    implement::SESSION_IMPLEMENT_PLAN,
                ]
                .contains(&method))
        {
            return self.respond(caller, Err(invalid_request(INITIALIZE_FIRST)));
        }
        match method {
            structured::OUTPUT_METHOD => self.tool_output(caller, &raw),
            SESSION_NEW => self.new_session(caller, &raw),
            agent_open::AGENT_OPEN => self.open_agent(caller, raw),
            SESSION_LOAD => self.reopen_session(caller, raw, Reopen::Load),
            SESSION_RESUME => self.reopen_session(caller, raw, Reopen::Resume),
            observe::SESSION_OBSERVE => self.observe_session(caller, raw),
            SESSION_FORK => self.fork_session(caller, raw, None),
            rewind::SESSION_FORK_BEFORE => self.fork_before(caller, raw),
            rewind::SESSION_REWIND => self.rewind(caller, &raw),
            rewind::SESSION_RETRY => self.retry(caller, &raw),
            rename::SESSION_RENAME => self.rename(caller, &raw),
            implement::SESSION_IMPLEMENT_PLAN => self.implement_plan(caller, &raw),
            SESSION_LIST => self.list_stored_sessions(caller, &raw),
            SESSION_CANCEL | SESSION_CANCEL_FENCED => self.cancel_session(caller.connection, raw),
            SESSION_CLOSE => self.close_session(caller, raw, Closing::Close),
            SESSION_DELETE => self.close_session(caller, raw, Closing::Delete),
            SESSION_PROMPT | SESSION_SET_MODE | SESSION_SET_CONFIG_OPTION => {
                self.session_request(method, caller, raw)
            }
            SUBAGENT_CANCEL => {
                let result = parse_params::<SubagentTarget>(&raw).and_then(|target| {
                    let outcome = self
                        .attached(&target.session_id, caller.connection)?
                        .cancel_subagent(&target.subagent_id)?;
                    ext_response(&outcome)
                });
                self.respond(caller, result);
            }
            TASK_KILL => self.kill_task(caller, &raw),
            TASK_BACKGROUND => self.background_task(caller, &raw),
            task_output::TASK_OUTPUT => self.task_output(caller, &raw),
            shell_control::SHELL_STOP => self.shell_stop(caller, &raw),
            shell_control::SHELL_BACKGROUND => self.shell_background(caller, &raw),
            controls::HOOK_CONTROL
            | controls::GOAL_CONTROL
            | controls::AUTOPILOT_CONTROL
            | controls::SESSION_REVERT
            | controls::SESSION_UNREVERT
            | controls::LIVE_SWITCH
            | controls::RETRY_NOW => self.control_request(method, caller, &raw),
            tasks::TASK_GUIDE => self.guide_task(caller, &raw),
            task_queue::TASK_QUEUE_LIST
            | task_queue::TASK_QUEUE_EDIT
            | task_queue::TASK_QUEUE_REMOVE
            | task_queue::TASK_QUEUE_MOVE
            | task_queue::TASK_QUEUE_REPLACE
            | task_queue::TASK_QUEUE_DELIVERY => self.task_queue_request(method, caller, &raw),
            tasks::TASK_LIST => self.list_tasks(caller, &raw),
            tasks::TASK_TRANSCRIPT => self.task_transcript(caller, &raw),
            transcript::SESSION_TRANSCRIPT => self.session_transcript(caller, &raw),
            btw::BTW_ASK => self.ask_btw(caller, &raw),
            btw::BTW_CANCEL => self.cancel_btw(caller, &raw),
            compose::CHANGE_REQUEST_COMPOSE => self.compose_change_request(caller, &raw),
            changes::SESSION_CHANGES => self.session_changes(caller, &raw),
            changes::SESSION_CHANGES_DIFF => self.session_changes_diff(caller, &raw),
            changes::DIFF => self.edit_diff(caller, &raw),
            mcp_resources::MCP_RESOURCES => self.list_mcp_resources(caller, &raw),
            mcp_resources::MCP_RESOURCE_READ => self.read_mcp_resource(caller, &raw),
            estimate::TOKENS_ESTIMATE => self.estimate_tokens(caller, &raw),
            AUTHENTICATE => self.authenticate(caller, &raw),
            MODELS_LIST => self.list_models(caller),
            SESSION_DEFAULTS => self.session_defaults(caller, &raw),
            MODELS_FAVORITE => self.mark_favorite(caller, &raw),
            QUEUE_LIST | QUEUE_GET | QUEUE_EDIT | QUEUE_REMOVE | QUEUE_MOVE | QUEUE_PLACE
            | QUEUE_SEND | QUEUE_ADMISSION | QUEUE_DELIVERY => {
                self.queue_request(method, caller, &raw)
            }
            _ => self.respond(caller, Err(AcpError::method_not_found())),
        }
    }

    fn initialize(
        &mut self,
        connection: ConnectionId,
        raw: &Value,
    ) -> Result<AgentResponse, AcpError> {
        let request: InitializeRequest = parse_params(raw)?;
        let client = ClientProfile::from_initialize(&request);
        let catalog = serde_json::to_value(self.model_catalog()).map_err(|e| internal(&e))?;
        let mut response = methods::initialize_response(
            auth_method(client.terminal_auth),
            catalog,
            client.structured,
        );
        if client.child_view == ChildView::Sessions {
            methods::advertise_child_sessions(&mut response);
        }
        if let Some(connection) = self.connections.get_mut(&connection) {
            connection.outbound.structured(client.structured);
            connection.outbound.renders(&client.ask_caps());
            connection.editors = client.ask_caps().editor_saves.then(|| {
                ConnectionEditors::new(
                    connection.outbound.clone(),
                    connection.policy_source.clone(),
                )
            });
            connection.outbound.child_view(client.child_view);
            connection.client = Some(client);
        }
        Ok(AgentResponse::InitializeResponse(response))
    }

    pub(crate) fn client(&self, connection: ConnectionId) -> Option<&ClientProfile> {
        self.connections.get(&connection)?.client.as_ref()
    }

    /// Answers with the mode a session the client starts in `cwd` without naming one opens in.
    fn session_defaults(&self, caller: Caller, raw: &Value) {
        let Some(client) = self.client(caller.connection).cloned() else {
            return self.respond(caller, Err(invalid_request(INITIALIZE_FIRST)));
        };
        let request = match parse_params::<SessionDefaultsRequest>(raw) {
            Ok(request) if request.cwd.is_absolute() => request,
            Ok(_) => return self.respond(caller, Err(invalid_params(RELATIVE_CWD))),
            Err(error) => return self.respond(caller, Err(error)),
        };
        let Some(connection) = self.reach(caller.connection).cloned() else {
            return;
        };
        smol::spawn(async move {
            let mode = default_mode(&client, request.cwd).await;
            let answer = json!({ META_MODE: acp_mode_id(mode == StoredMode::Plan) });
            connection.respond(caller.request, ext_response(&answer));
        })
        .detach();
    }

    fn tool_output(&self, caller: Caller, raw: &Value) {
        if !self
            .client(caller.connection)
            .is_some_and(|client| client.structured)
        {
            return self.respond(caller, Err(invalid_request(structured::REQUIRED)));
        }
        let mut request = match parse_params::<OutputRequest>(raw) {
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
        if let Some((parent, _)) = split_child_session(&request.session_id) {
            request.session_id = parent;
        }
        let session = self
            .active(&request.session_id)
            .ok()
            .map(|state| state.outbound.clone());
        let Some(connection) = self.connections.get(&caller.connection) else {
            return;
        };
        let outbound = connection.outbound.clone();
        let storage = self.storage.clone();
        smol::spawn(async move {
            let result = smol::unblock(move || {
                let cached = session
                    .as_ref()
                    .and_then(|session| session.output(&request));
                let text = match cached {
                    Some(text) => text,
                    None => {
                        let text = structured::stored_output(&storage, &request)?;
                        if let Some(session) = &session {
                            session.keep_output(&request.tool_call_id, Arc::clone(&text));
                        }
                        text
                    }
                };
                ext_response(&structured::page(&text, &request)?)
            })
            .await;
            outbound.reply(caller, result);
        })
        .detach();
    }

    fn new_session(&mut self, caller: Caller, raw: &Value) {
        let session = SessionRef::generate();
        let checked = parse_params::<NewSessionRequest>(raw).and_then(|request| {
            check_additional_directories(
                session.as_str(),
                &request.cwd,
                &request.additional_directories,
            )?;
            Ok(request)
        });
        match checked {
            Ok(request) => self.start(caller, session, StartRequest::New(request)),
            Err(error) => self.respond(caller, Err(error)),
        }
    }

    /// Opens the conversation a persistent agent runs in for the hub's agent
    /// host, never prompting it. A running conversation of the same agent is
    /// bound again under the open's generation and answered as resumed; one
    /// still starting answers once it settles, so concurrent opens of one
    /// conversation answer the same session.
    fn open_agent(&mut self, caller: Caller, raw: Value) {
        let controller = self
            .connections
            .get(&caller.connection)
            .and_then(|connection| match &connection.role {
                ConnectionRole::AgentHost(controller) => Some(controller.as_str()),
                _ => None,
            });
        let parsed = self
            .opens_agents()
            .and_then(|()| agent_open::parse(&raw, controller));
        let (session, open) = match parsed {
            Ok(parsed) => parsed,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let sid = SessionId::from(session.to_string());
        let queued = Queued {
            from: caller.connection,
            message: raw,
        };
        let stored = match target(&mut self.sessions, &self.failed, &sid, queued) {
            Ok(Target::Queued) => return,
            Ok(Target::Active(_)) => None,
            Ok(Target::Stored(session)) => Some(session),
            Err(error) => return self.respond(caller, Err(error)),
        };
        let Some(session) = stored else {
            if self.agent_sessions.get(&sid) != Some(&open.agent) {
                return self.respond(caller, Err(invalid_request(agent_open::NOT_THIS_AGENT)));
            }
            let Some(connection) = self.reach(caller.connection).cloned() else {
                return;
            };
            let storage = self.storage.clone();
            smol::spawn(async move {
                let opened = smol::unblock(move || {
                    open.bind(&storage, &session)?;
                    ext_response(&open.opened(&session, true))
                })
                .await;
                connection.respond(caller.request, opened);
            })
            .detach();
            return;
        };
        let sessions = &self.sessions;
        self.agent_sessions
            .retain(|running, _| sessions.contains_key(running));
        self.agent_sessions.insert(sid, open.agent);
        self.start(caller, session, StartRequest::Agent(Box::new(open)));
    }

    /// Opening a session this process already runs attaches the caller to it
    /// rather than starting a second agent on it: loading replays it first,
    /// resuming just reports it. A caller with more of its earlier replays
    /// left to read than its budget is asked to try again later instead; a
    /// load of a stored session is asked so by counting against that budget
    /// from here, without reading storage on this loop.
    fn reopen_session(&mut self, caller: Caller, raw: Value, how: Reopen) {
        let structured = self
            .client(caller.connection)
            .is_some_and(|client| client.structured);
        let parsed = match how {
            Reopen::Load => parse_params::<LoadSessionRequest>(&raw).map(|request| {
                (
                    request.session_id,
                    request.cwd,
                    request.additional_directories,
                    request.mcp_servers,
                    false,
                    ReplayExtent::asked(request.meta.as_ref(), structured),
                )
            }),
            Reopen::Resume => parse_params::<ResumeSessionRequest>(&raw).map(|request| {
                let leaves_notice = asks_to_leave_notice(request.meta.as_ref());
                (
                    request.session_id,
                    request.cwd,
                    request.additional_directories,
                    request.mcp_servers,
                    leaves_notice,
                    ReplayExtent::Active,
                )
            }),
        };
        let checked = parsed.and_then(
            |(sid, cwd, directories, mcp_servers, leaves_notice, extent)| {
                check_additional_directories(&sid.0, &cwd, &directories)?;
                Ok((sid, cwd, mcp_servers, leaves_notice, extent))
            },
        );
        let (sid, cwd, mcp_servers, leaves_notice, extent) = match checked {
            Ok(checked) => checked,
            Err(error) => return self.respond(caller, Err(error)),
        };
        if let Err(error) = self.require_served(&sid) {
            return self.respond(caller, Err(error));
        }
        let queued = Queued {
            from: caller.connection,
            message: raw,
        };
        let result = match target(&mut self.sessions, &self.failed, &sid, queued) {
            Ok(Target::Queued) => return,
            Ok(Target::Active(state)) => {
                let Some(connection) = self.connections.get(&caller.connection) else {
                    return;
                };
                let plan_choice = connection.makes_plan_choice();
                let client = connection.profile();
                let connection = &connection.outbound;
                let result = match how {
                    _ if connection.behind_on_replays() => Err(still_replaying()),
                    Reopen::Load => {
                        return self.replay_active(caller, sid, cwd, None, extent);
                    }
                    Reopen::Resume => state.outbound.join_served(connection).map(|unsent| {
                        cancel_unsent(state, &unsent);
                        let mut response =
                            resume_for(leaves_notice)(state, self.model_specs.get(), &client);
                        if plan_choice {
                            hand_over_in_force(state, &mut response);
                        }
                        response
                    }),
                };
                let reopened = result.is_ok();
                connection.respond(caller.request, result);
                if reopened {
                    state.reannounce_commands(connection);
                }
                return;
            }
            Ok(Target::Stored(session)) => {
                let Some(connection) = self.connections.get(&caller.connection) else {
                    return;
                };
                let connection = &connection.outbound;
                let request = match how {
                    Reopen::Load => {
                        let Some(replay) = connection.reserve_load() else {
                            return self.respond(caller, Err(still_replaying()));
                        };
                        StartRequest::Load {
                            cwd,
                            mcp_servers,
                            replay,
                            extent,
                        }
                    }
                    Reopen::Resume if connection.behind_on_replays() => {
                        return self.respond(caller, Err(still_replaying()));
                    }
                    Reopen::Resume => StartRequest::Resume {
                        cwd,
                        mcp_servers,
                        leaves_notice,
                    },
                };
                return self.start(caller, session, request);
            }
            Err(error) => Err(error),
        };
        self.respond(caller, result);
    }

    /// Replays the running `session` to the caller, then attaches it: as an observer of what
    /// `observer` covers when there is one, which is shown the commission markers too.
    pub(crate) fn replay_active(
        &mut self,
        caller: Caller,
        session: SessionId,
        cwd: PathBuf,
        observer: Option<Observer>,
        extent: ReplayExtent,
    ) {
        let Some(SessionSlot::Active(state)) = self.sessions.get(&session) else {
            return;
        };
        let Some(connection) = self.connections.get_mut(&caller.connection) else {
            return;
        };
        let Some(reserved) = connection.outbound.reserve_load() else {
            return connection
                .outbound
                .respond(caller.request, Err(still_replaying()));
        };
        let started = Instant::now();
        let media = reserved.media();
        let mut reading = state.outbound.begin_replay();
        reading.pause(
            &connection.outbound,
            state.owner.events().snapshot().sequence,
        );
        let storage = state.owner.storage().clone();
        let session_ref = state.owner.session().clone();
        let tools = Arc::clone(&state.runtime.registry);
        let tab = state.published;
        let id = self.incarnation.take();
        state.outbound.claim_attachment();
        connection.replaying = Some(Replaying {
            id,
            caller: caller.clone(),
            session: session.clone(),
            outbound: state.outbound.clone(),
            events: self.events.clone(),
            queued: Vec::new(),
        });
        let connection = connection.outbound.clone();
        let events = self.events.clone();
        #[cfg(test)]
        let steps = self.params.start_steps.clone();
        let listing = state
            .owner
            .command(|reply| SessionCommand::Queue(QueueRequest::List { reply }));
        let replayed_session = session.clone();
        let scoped = observer.clone();
        state.owner.dispatch(async move {
            let listed = async {
                let queue = listing.await;
                (queue, started.elapsed())
            };
            let read = smol::unblock(move || {
                let mut cost = ReplayCost::default();
                let snapshot = read_snapshot(&reading, &mut cost, || {
                    #[cfg(test)]
                    if let Some(reached) = &steps {
                        reached(session_ref.id(), StartStep::ReadingHistory);
                    }
                    read_replay(&storage, session_ref.id(), tab, extent)
                })
                .and_then(|(stored, through)| {
                    let translating = Instant::now();
                    let translated = stored.replay(&tools, &storage, &cwd, media)?;
                    cost.translated(&translated);
                    let TranslatedReplay {
                        mut updates,
                        transcript,
                        ..
                    } = translated;
                    let spans = scoped.as_ref().map_or_else(Vec::new, |observer| {
                        let mut spans = stored_spans(&storage, session_ref.id());
                        observe::scope(observer, &mut updates, &mut spans);
                        spans
                    });
                    let lines = replay_lines(&replayed_session, updates);
                    cost.lines(&lines);
                    cost.translate = translating.elapsed();
                    Ok(ReplaySnapshot {
                        lines,
                        through,
                        spans,
                        transcript,
                    })
                });
                (reading, snapshot, cost)
            });
            let ((queue, queue_wait), (reading, snapshot, mut cost)) =
                smol::future::zip(listed, read).await;
            cost.queue_wait = queue_wait;
            let (queue, result) = match queue.map(queue_listing).map_err(control_error) {
                Err(error) => (None, Err(error)),
                Ok(queue) => (Some(queue), snapshot),
            };
            if let Some(events) = events.upgrade() {
                let _ = events.send(Incoming::Replayed(Box::new(Replayed {
                    id,
                    caller,
                    session,
                    connection,
                    reading,
                    reserved,
                    queue,
                    observer,
                    result,
                    cost,
                })));
            }
        });
    }

    pub(crate) fn settle_replay(&mut self, replayed: Replayed) {
        let Replayed {
            id,
            caller,
            session,
            connection,
            reading,
            reserved,
            queue,
            observer,
            result,
            cost,
        } = replayed;
        let Some(current) = self
            .connections
            .get_mut(&caller.connection)
            .filter(|current| {
                current.outbound.same_as(&connection)
                    && current
                        .replaying
                        .as_ref()
                        .is_some_and(|replaying| replaying.id == id)
            })
        else {
            return;
        };
        let Some(mut replaying) = current.replaying.take() else {
            return;
        };
        let plan_choice = current.makes_plan_choice();
        let client = current.profile();
        let queued = mem::take(&mut replaying.queued);
        drop(reserved);
        let attaching = Instant::now();
        let result = match self.sessions.get_mut(&session) {
            Some(SessionSlot::Active(state))
                if reading.belongs_to(&state.outbound) && !self.stopping =>
            {
                result.and_then(|snapshot| {
                    let ReplaySnapshot {
                        lines,
                        through,
                        spans,
                        transcript,
                    } = snapshot;
                    if let Some(observer) = observer.clone() {
                        let answer = observe::observed(&session, &observer, &spans, true);
                        reading.observe(&connection, lines, through, observer)?;
                        return ext_response(&answer);
                    }
                    let unsent = reading.attach(
                        &connection,
                        lines,
                        through,
                        transcript.as_ref().map(|_| &session),
                    )?;
                    cancel_unsent(state, &unsent);
                    let mut response = load_response(state, self.model_specs.get(), &client);
                    if plan_choice {
                        hand_over_in_force(state, &mut response);
                    }
                    if let Some(transcript) = &transcript {
                        transcript.tell(&mut response);
                    }
                    if let Some(queue) = queue
                        && let AgentResponse::LoadSessionResponse(loaded) = &mut response
                    {
                        let meta = loaded.meta.get_or_insert_with(Default::default);
                        meta.entry(META_NAMESPACE.to_owned())
                            .or_insert_with(|| json!({}))[META_QUEUE] = queue;
                    }
                    Ok(response)
                })
            }
            _ => Err(request_cancelled()),
        };
        cost.log(
            &session,
            self.serves_tabs(),
            attaching.elapsed(),
            result.as_ref().err(),
        );
        let reopened = result.is_ok() && observer.is_none();
        connection.respond(caller.request, result);
        if reopened && let Some(SessionSlot::Active(state)) = self.sessions.get_mut(&session) {
            if state
                .owner
                .control()
                .capabilities()
                .supports(&UnsupportedControl::GoalState)
            {
                let handle = state.owner.handle();
                GoalState::read(&handle.goal, handle.autopilot.as_ref())
                    .notify(&connection, &session);
            }
            state.reannounce_commands(&connection);
            let storage = state.owner.storage().clone();
            let session = state.owner.session().id();
            #[cfg(test)]
            let steps = self.params.start_steps.clone();
            smol::unblock(move || {
                if let Err(error) = mark_opened(session, &storage) {
                    warn!(%session, %error, "active session open was not recorded");
                }
                #[cfg(test)]
                if let Some(reached) = &steps {
                    reached(session, StartStep::RecordedOpen);
                }
            })
            .detach();
        }
        drop(reading);
        drop(replaying);
        self.after_replay(caller.connection, queued);
    }

    fn after_replay(&mut self, from: ConnectionId, queued: Vec<ReplayQueued>) {
        for queued in queued {
            if let Some(waiting) = self
                .connections
                .get_mut(&from)
                .and_then(|connection| connection.replaying.as_mut())
            {
                waiting.queued.push(queued);
            } else {
                match queued {
                    ReplayQueued::Request(raw) => self.handle_message(from, raw),
                    ReplayQueued::Cancelled(request) => self.respond(
                        Caller {
                            connection: from,
                            request,
                        },
                        Err(request_cancelled()),
                    ),
                }
            }
        }
    }

    /// A session this process runs forks through its runtime, as it holds
    /// its conversation, with its live permission mode; a stored one carries
    /// the mode it saved. One `at` an anchor keeps only as much as a revert there would.
    /// Either starts as a new session in the request's directory would.
    pub(crate) fn fork_session(&mut self, caller: Caller, raw: Value, at: Option<HistoryAnchor>) {
        let request: ForkSessionRequest = match parse_params(&raw) {
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
        if let Err(error) = self.require_served(&request.session_id) {
            return self.respond(caller, Err(error));
        }
        if !matches!(self.ownership, SessionOwnership::Spawned) {
            return self.fork_with_owner(caller, request, at);
        }
        let fork = SessionRef::generate();
        if let Err(error) = check_additional_directories(
            fork.as_str(),
            &request.cwd,
            &request.additional_directories,
        ) {
            return self.respond(caller, Err(error));
        }
        let queued = Queued {
            from: caller.connection,
            message: raw,
        };
        let start = match target(
            &mut self.sessions,
            &self.failed,
            &request.session_id,
            queued,
        ) {
            Ok(Target::Queued) => return,
            Ok(Target::Active(state)) => StartRequest::LiveFork(Box::new(LiveFork {
                source: state.id(),
                model: state.model.clone(),
                cwd: state.cwd.clone(),
                request,
                at,
            })),
            Ok(Target::Stored(source)) => StartRequest::Fork {
                source,
                request,
                at,
            },
            Err(error) => return self.respond(caller, Err(error)),
        };
        self.start(caller, fork, start);
    }

    /// Lists stored sessions, or a host serving tabs its served ones, previewed off the loop:
    /// opening storage may wait on a lock another process holds, and previews decompress
    /// history.
    fn list_stored_sessions(&self, caller: Caller, raw: &Value) {
        let request = match parse_params::<ListSessionsRequest>(raw) {
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let served = match self.ownership {
            SessionOwnership::Spawned => None,
            SessionOwnership::Holder(_) | SessionOwnership::Tabs(_) => {
                let client = self.client_profile(caller.connection);
                match self.list_served(&request, &client) {
                    Ok(served) => Some(served),
                    Err(error) => return self.respond(caller, Err(error)),
                }
            }
        };
        let Some(connection) = self.reach(caller.connection).cloned() else {
            return;
        };
        let storage = self.storage.clone();
        smol::spawn(async move {
            let listed = smol::unblock(move || match served {
                Some(served) => Ok(with_prompts(&storage, served)),
                None => list_sessions(&storage, &request),
            })
            .await;
            connection.respond(
                caller.request,
                listed.map(AgentResponse::ListSessionsResponse),
            );
        })
        .detach();
    }

    /// Closing cancels any turn and answers its prompt before the response;
    /// deleting closes first, then removes the stored session. A session the
    /// server runs is closed or deleted only by a connection attached to it.
    fn close_session(&mut self, caller: Caller, raw: Value, closing: Closing) {
        let held = matches!(self.ownership, SessionOwnership::Holder(_));
        if held && matches!(closing, Closing::Delete) {
            return self.respond(caller, Err(not_served()));
        }
        let sid = match closing {
            Closing::Close => parse_params::<CloseSessionRequest>(&raw).map(|r| r.session_id),
            Closing::Delete => parse_params::<DeleteSessionRequest>(&raw).map(|r| r.session_id),
        };
        let sid = match sid {
            Ok(sid) => sid,
            Err(error) => return self.respond(caller, Err(error)),
        };
        if let Err(error) = self.require_served(&sid) {
            return self.respond(caller, Err(error));
        }
        let Some(client) = self.connections.get(&caller.connection) else {
            return;
        };
        let connection = client.outbound.clone();
        let Some(events) = self.events.upgrade() else {
            return connection.respond(caller.request, Err(internal(SHUTTING_DOWN)));
        };
        let queued = Queued {
            from: caller.connection,
            message: raw,
        };
        let session = match target(&mut self.sessions, &self.failed, &sid, queued) {
            Ok(Target::Queued) => return,
            Ok(Target::Active(state))
                if state.outbound.attached(caller.connection)
                    && (held || state.stop_fence.is_some()) =>
            {
                let result = match closing {
                    Closing::Close => {
                        withdraw_client(state, caller.connection);
                        Ok(AgentResponse::CloseSessionResponse(
                            CloseSessionResponse::new(),
                        ))
                    }
                    Closing::Delete => Err(invalid_request(TAB_SESSION)),
                };
                return connection.respond(caller.request, result);
            }
            Ok(Target::Active(state)) if state.outbound.attached(caller.connection) => {
                state.owner.session().clone()
            }
            Ok(Target::Stored(session)) if matches!(closing, Closing::Delete) => session,
            Ok(Target::Active(_) | Target::Stored(_)) => {
                return connection.respond(caller.request, Err(unknown_session(&sid)));
            }
            Err(error) => return connection.respond(caller.request, Err(error)),
        };
        let key = SessionId::from(session.to_string());
        let state = match self.sessions.remove(&key) {
            Some(SessionSlot::Active(state)) => Some(*state),
            _ => None,
        };
        let incarnation = self.incarnation.take();
        let closing_slot = SessionSlot::Closing {
            cwd: state.as_ref().map(|state| state.cwd.clone()),
            queued: Vec::new(),
            incarnation,
        };
        self.sessions.insert(key, closing_slot);
        let ctx = CloseContext {
            prepare_delete: match &client.role {
                ConnectionRole::Interactive(prepare) if matches!(closing, Closing::Delete) => {
                    Some(prepare.clone())
                }
                _ => None,
            },
            connection,
            storage: self.storage.clone(),
            events,
            stop_within: self.stop_within,
            incarnation,
        };
        spawn_close(ctx, caller.request, session, state, closing);
    }

    /// Each start holds a thread until it settles, so past
    /// [`MAX_STARTS_IN_FLIGHT`] the caller is asked to try again instead.
    fn start(&mut self, caller: Caller, session: SessionRef, request: StartRequest) {
        if self.serves_tabs() && !matches!(request, StartRequest::New(_)) {
            return self.respond(caller, Err(not_served()));
        }
        let sid = SessionId::from(session.to_string());
        if let Err(error) = self.admit_start(&sid, &request) {
            return self.respond(caller, Err(error));
        }
        let Some(ctx) = self.start_context(caller.connection) else {
            return self.respond(caller, Err(internal(SHUTTING_DOWN)));
        };
        let request = match (&self.ownership, request) {
            (SessionOwnership::Tabs(channel), StartRequest::New(request)) => {
                return self.create_tab(ctx, caller, session, request, channel.clone());
            }
            (_, request) => request,
        };
        self.sessions.insert(
            sid,
            SessionSlot::Starting {
                cwd: request.cwd().to_path_buf(),
                queued: Vec::new(),
                opener: caller.connection,
                closes_unclaimed: false,
            },
        );
        spawn_start(ctx, caller, session, request);
    }

    /// Refuses a start in `cwd` past [`MAX_STARTS_IN_FLIGHT`] or inside a
    /// worktree being removed.
    pub(crate) fn admit_start(
        &mut self,
        sid: &SessionId,
        request: &StartRequest,
    ) -> Result<(), AcpError> {
        let starting = self
            .sessions
            .values()
            .filter(|slot| matches!(slot, SessionSlot::Starting { .. }))
            .count();
        if starting >= MAX_STARTS_IN_FLIGHT {
            return Err(busy_starting());
        }
        if let Some(claimed) = self.claims.holding(request.cwd()) {
            return Err(being_removed(claimed.root()));
        }
        match &mut self.ownership {
            SessionOwnership::Holder(holder) => holder.admit(sid, request),
            _ => Ok(()),
        }
    }

    /// The session takes the profile of the connection that opens it, and
    /// keeps it whoever attaches later.
    fn start_context(&self, connection: ConnectionId) -> Option<StartContext> {
        let connection = self.connections.get(&connection)?;
        Some(StartContext {
            params: Arc::clone(&self.params),
            client: connection.client.clone()?,
            connection: connection.outbound.clone(),
            storage: self.storage.clone(),
            model_specs: self.model_specs.get().to_vec(),
            default_model: self.default_model.clone(),
            events: self.events.upgrade()?,
            claimed: self.claims.roots(),
            policy: connection.policy.clone(),
            tab: None,
            agent: None,
        })
    }

    fn session_request(&mut self, method: &str, caller: Caller, raw: Value) {
        let sid = match session_scope(&raw) {
            Ok(sid) => sid,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let state = match self.sessions.get_mut(&sid) {
            Some(SessionSlot::Active(state)) if state.outbound.attached(caller.connection) => state,
            Some(SessionSlot::Starting { queued, .. } | SessionSlot::Closing { queued, .. }) => {
                return queued.push(Queued {
                    from: caller.connection,
                    message: raw,
                });
            }
            Some(SessionSlot::Stopping { .. }) => {
                return self.respond(caller, Err(still_stopping(&sid)));
            }
            _ => {
                let error = self.missing_session(&sid);
                return self.respond(caller, Err(error));
            }
        };
        if method != SESSION_PROMPT {
            let connection = self
                .connections
                .get(&caller.connection)
                .and_then(|connection| connection.policy.as_deref());
            let selecting = match session_setting(state, connection, method, &raw) {
                Ok(selecting) => selecting,
                Err(error) => return self.respond(caller, Err(error)),
            };
            let outbound = state.outbound.clone();
            let events = self.events.clone();
            let mode_response = method == SESSION_SET_MODE;
            state.owner.dispatch(async move {
                let result = selecting.await;
                let _ =
                    apply_setting(events, sid, outbound, Some(caller), mode_response, result).await;
            });
            return;
        }
        let connection = self.connections.get(&caller.connection);
        let asks_plan_choice = connection.is_some_and(Connection::makes_plan_choice);
        let follows_moves = connection
            .and_then(|connection| connection.client.as_ref())
            .is_some_and(|client| client.structured);
        let policy = connection.and_then(|connection| connection.policy.clone());
        let prompted = parse_params::<PromptRequest>(&raw).and_then(|request| {
            match cd_args(&request.prompt).filter(|_| follows_moves) {
                Some(args) => state.change_directory(caller.clone(), args, policy),
                None => state.prompt(caller.clone(), &request, asks_plan_choice),
            }
        });
        if let Err(error) = prompted {
            self.respond(caller, Err(error));
        }
    }

    pub(crate) fn settle_settings(&mut self, selected: SettingsSelected) {
        let SettingsSelected {
            session,
            outbound,
            caller,
            mode_response,
            result,
            applied,
        } = selected;
        let result = match self.sessions.get_mut(&session) {
            Some(SessionSlot::Active(state)) if state.outbound.same_as(&outbound) => {
                result.map(|setting| {
                    match setting {
                        SelectedSetting::Model(selected) => state.adopt_model(*selected),
                        SelectedSetting::Mode(selected) => {
                            state.adopt_mode(*selected);
                            let selected = state.mode_id();
                            // A tab's runtime may have told the clients of this pick already.
                            if !state.tab || state.told_mode != selected {
                                state.tell_mode(selected);
                            }
                        }
                        SelectedSetting::Thinking(thinking) => state.thinking = thinking,
                        SelectedSetting::Fast(fast) => state.fast = fast,
                        SelectedSetting::Permissions => {}
                    }
                    let options = state.announce_options(self.model_specs.get());
                    if mode_response {
                        AgentResponse::SetSessionModeResponse(SetSessionModeResponse::new())
                    } else {
                        AgentResponse::SetSessionConfigOptionResponse(
                            SetSessionConfigOptionResponse::new(options),
                        )
                    }
                })
            }
            _ => Err(request_cancelled()),
        };
        let _ = applied.send(result.as_ref().map(|_| ()).map_err(Clone::clone));
        if let Some(caller) = caller {
            outbound.reply(caller, result);
        }
    }

    fn active(&self, sid: &SessionId) -> Result<&SessionState, AcpError> {
        match self.sessions.get(sid) {
            Some(SessionSlot::Active(state)) => Ok(state),
            _ => Err(self.missing_session(sid)),
        }
    }

    /// The session `sid` names, to a connection attached to it; to any other
    /// it is as unknown as a session nobody runs.
    pub(crate) fn attached(
        &self,
        sid: &SessionId,
        connection: ConnectionId,
    ) -> Result<&SessionState, AcpError> {
        self.active(sid)
            .ok()
            .filter(|state| state.outbound.attached(connection))
            .ok_or_else(|| self.missing_session(sid))
    }

    /// Stops a running background shell; the answer waits until the task
    /// runtime recorded the stop. One that already ended is answered with
    /// the state it ended in.
    fn kill_task(&self, caller: Caller, raw: &Value) {
        self.task_operation(caller, raw, |background, task_id| async move {
            let card = background.status_async(&task_id).await.ok();
            match shell_stop(card, &task_id)? {
                Some(ended) => Ok(ended),
                None => background
                    .cancel(&task_id)
                    .await
                    .map(|_| StopOutcome::Stopped)
                    .map_err(|error| internal(&error)),
            }
        });
    }

    /// Moves a running agent task out of the turn that waits on it, as the TUI's task panel
    /// does.
    fn background_task(&self, caller: Caller, raw: &Value) {
        self.task_operation(caller, raw, |background, task_id| async move {
            let card = background.status_async(&task_id).await.ok();
            match agent_background(card, &task_id)? {
                Some(ended) => Ok(ended),
                None => background
                    .promote(&task_id)
                    .await
                    .map(BackgroundOutcome::of)
                    .map_err(|error| promotion_refused(&error)),
            }
        });
    }

    /// Answers the request for the task `raw` names with what `operation` makes of it on the
    /// background runtime of a session the caller is attached to.
    fn task_operation<T, F>(
        &self,
        caller: Caller,
        raw: &Value,
        operation: impl FnOnce(BackgroundTasks, String) -> F,
    ) where
        T: Serialize,
        F: Future<Output = Result<T, AcpError>> + Send + 'static,
    {
        let target = match parse_params::<TaskTarget>(raw) {
            Ok(target) => target,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let background = match self.attached(&target.session_id, caller.connection) {
            Ok(state) => state.owner.background(),
            Err(error) => return self.respond(caller, Err(error)),
        };
        let Some(background) = background else {
            return self.respond(caller, Err(unknown_task(&target.task_id)));
        };
        let Some(outbound) = self.reach(caller.connection).cloned() else {
            return;
        };
        let operating = operation(background, target.task_id);
        smol::spawn(async move {
            let outcome = operating.await;
            outbound.respond(
                caller.request,
                outcome.and_then(|outcome| ext_response(&outcome)),
            );
        })
        .detach();
    }

    fn missing_session(&self, sid: &SessionId) -> AcpError {
        match (self.failed.get(sid), self.sessions.get(sid)) {
            (Some(failure), _) => failure.refusal(),
            (None, Some(SessionSlot::Stopping { .. })) => still_stopping(sid),
            (None, _) => unknown_session(sid),
        }
    }

    fn handle_notification(&mut self, from: ConnectionId, method: &str, raw: Value) {
        match method {
            SESSION_CANCEL => self.cancel_session(from, raw),
            CANCEL_REQUEST_METHOD => self.cancel_request(from, &raw),
            _ => debug!(method, "unknown notification"),
        }
    }

    fn cancel_session(&mut self, from: ConnectionId, raw: Value) {
        let caller = raw.get("id").map(|id| Caller {
            connection: from,
            request: request_id(id),
        });
        let target = match parse_params::<CancelRequest>(&raw) {
            Ok(target) => target,
            Err(error) => {
                if let Some(caller) = caller {
                    self.respond(caller, Err(error));
                }
                return;
            }
        };
        let sid = target.session_id;
        let run_id = target
            .meta
            .and_then(|meta| meta.caudra)
            .and_then(|caudra| caudra.run_id);
        match self.sessions.get_mut(&sid) {
            Some(SessionSlot::Active(state)) if state.outbound.attached(from) => {
                state.cancel_from(from, run_id, caller)
            }
            Some(SessionSlot::Active(_)) => {
                if let Some(caller) = caller {
                    self.respond(caller, Err(unknown_session(&sid)));
                }
                debug!(session = %sid, connection = %from, "session/cancel from a detached connection");
            }
            Some(SessionSlot::Starting { queued, .. }) => {
                queued.push(Queued { from, message: raw })
            }
            Some(SessionSlot::Closing { .. } | SessionSlot::Stopping { .. }) => {
                if let Some(caller) = caller {
                    self.respond(caller, Err(session_ended()));
                }
                debug!(session = %sid, "session/cancel while closing")
            }
            None => match caller {
                Some(caller) => self.respond(caller, Err(unknown_session(&sid))),
                None => self.cancel_child_session(from, &sid),
            },
        }
    }

    /// A standard-tier client cancels a subagent by its child session id.
    fn cancel_child_session(&self, from: ConnectionId, child: &SessionId) {
        let Some((parent, subagent)) = split_child_session(child) else {
            return debug!(session = %child, "session/cancel for an unknown session");
        };
        match self
            .attached(&parent, from)
            .map(|state| state.cancel_subagent(&subagent))
        {
            Ok(Ok(StopOutcome::Stopped)) => {}
            Ok(Ok(StopOutcome::NotRunning { status })) => {
                debug!(session = %child, status, "session/cancel for a subagent that already ended");
            }
            Ok(Err(error)) => {
                debug!(session = %child, error = %error.message, "session/cancel names no subagent");
            }
            Err(_) => debug!(session = %child, "session/cancel for an unknown session"),
        }
    }

    /// A prompt a session owes is cancelled as `session/cancel` cancels its
    /// session. A request still queued behind a starting or closing session
    /// is dropped and answered cancelled; one already running finishes.
    fn cancel_request(&mut self, from: ConnectionId, raw: &Value) {
        let Ok(CancelRequestNotification {
            request_id: cancelled,
            ..
        }) = parse_params(raw)
        else {
            debug!("$/cancel_request without a request id");
            return;
        };
        let caller = Caller {
            connection: from,
            request: cancelled,
        };
        if let Some(connection) = self.connections.get_mut(&from)
            && connection
                .replaying
                .as_ref()
                .is_some_and(|replaying| replaying.caller == caller)
            && let Some(mut replaying) = connection.replaying.take()
        {
            let queued = mem::take(&mut replaying.queued);
            self.respond(caller, Err(request_cancelled()));
            drop(replaying);
            self.after_replay(from, queued);
            return;
        }
        if let Some(queued) = self.connections.get_mut(&from).and_then(|connection| connection.replaying.as_mut())
            && let Some(request) = queued.queued.iter_mut().find(|queued| matches!(queued, ReplayQueued::Request(raw) if raw.get("id").map(request_id).as_ref() == Some(&caller.request)))
        {
            *request = ReplayQueued::Cancelled(caller.request);
            return;
        }
        for slot in self.sessions.values_mut() {
            match slot {
                SessionSlot::Active(state) if state.withdraw_queued(&caller) => return,
                SessionSlot::Active(state) if state.composing.cancel(&caller) => return,
                SessionSlot::Active(state) if state.owes(&caller) => {
                    return state.cancel_from(from, None, None);
                }
                SessionSlot::Active(_) | SessionSlot::Stopping { .. } => {}
                SessionSlot::Starting { queued, .. } | SessionSlot::Closing { queued, .. } => {
                    let before = queued.len();
                    queued.retain(|queued| {
                        queued.from != from
                            || queued.message.get("id").map(request_id).as_ref()
                                != Some(&caller.request)
                    });
                    if queued.len() != before {
                        return self.respond(caller, Err(request_cancelled()));
                    }
                }
            }
        }
        debug!(
            request_id = ?caller.request,
            "$/cancel_request names no request that can still be cancelled"
        );
    }

    /// Outgoing ids are unique across sessions, so the one that asked is the
    /// one still waiting on this id. The first connection to answer settles
    /// it; a later answer from another changes nothing.
    pub(crate) fn handle_response(&self, from: ConnectionId, raw: &Value) {
        let Some(id) = raw.get("id").and_then(Value::as_i64) else {
            return;
        };
        if self
            .connections
            .get(&from)
            .and_then(|connection| connection.editors.as_ref())
            .is_some_and(|editors| editors.answered(id))
        {
            return;
        }
        for slot in self.sessions.values() {
            let SessionSlot::Active(state) = slot else {
                continue;
            };
            if !crate::asks::accepts_response(&state.pending, id, raw) {
                return;
            }
            let writes_rule = matches!(
                locked(&state.pending).asks.get(&id),
                Some(AskKind::Permission { exact_project_deny, in_computer, .. })
                    if permission_answer(raw, *exact_project_deny, *in_computer).writes_rule()
            );
            if writes_rule
                && let Some(policy) = self
                    .connections
                    .get(&from)
                    .and_then(|connection| connection.policy.as_ref())
                && let Err(message) = policy.admit_code(SAVE_PERMISSION_RULE)
            {
                state
                    .outbound
                    .refuse_answer(&state.id(), id, from, POLICY_DENIED_KIND, &message);
                return;
            }
            match state.outbound.answer(&state.pending, id, from) {
                Answer::First { kind, replaced } => {
                    let by = Answerer::Controller {
                        label: locked(&state.pending)
                            .turns
                            .controller(from, &state.outbound)
                            .label,
                    };
                    return settle(state, kind, raw, replaced, by);
                }
                Answer::Late => {
                    return debug!(id, connection = %from, "another connection answered first");
                }
                Answer::NotAsked => {}
            }
        }
        warn!(id, "response for an unknown request id");
    }
}

/// Finds the session `sid` names, queueing `queued` behind one that is still
/// starting or closing. One still stopping is refused at once.
pub(crate) fn target<'a>(
    sessions: &'a mut HashMap<SessionId, SessionSlot>,
    failed: &HashMap<SessionId, FailedRuntime>,
    sid: &SessionId,
    queued: Queued,
) -> Result<Target<'a>, AcpError> {
    let Ok(session) = sid.0.parse::<SessionRef>() else {
        return Err(AcpError::resource_not_found(Some(sid.0.to_string())));
    };
    let sid = SessionId::from(session.to_string());
    if let Some(failure) = failed.get(&sid) {
        return Err(failure.refusal());
    }
    match sessions.get_mut(&sid) {
        Some(
            SessionSlot::Starting {
                queued: waiting, ..
            }
            | SessionSlot::Closing {
                queued: waiting, ..
            },
        ) => {
            waiting.push(queued);
            Ok(Target::Queued)
        }
        Some(SessionSlot::Active(state)) => Ok(Target::Active(state)),
        Some(SessionSlot::Stopping { .. }) => Err(still_stopping(&sid)),
        None => Ok(Target::Stored(session)),
    }
}

pub(crate) fn ext_response(result: &impl Serialize) -> Result<AgentResponse, AcpError> {
    let raw = to_raw_value(result).map_err(|error| internal(&error))?;
    Ok(AgentResponse::ExtMethodResponse(ExtResponse::new(
        Arc::from(raw),
    )))
}

fn request_id(v: &Value) -> RequestId {
    RequestId::deserialize(v).unwrap_or(RequestId::Null)
}

pub(crate) fn session_scope(raw: &Value) -> Result<SessionId, AcpError> {
    SessionScoped::deserialize(params(raw))
        .map(|scoped| scoped.session_id)
        .map_err(|error| invalid_params(&error))
}

/// The extra roots a client asked for: absolute, each once, and never the cwd.
/// Caudra grants a session no roots beyond its cwd, so they are checked and
/// noted but change nothing.
fn check_additional_directories(
    session: &str,
    cwd: &Path,
    requested: &[PathBuf],
) -> Result<Vec<PathBuf>, AcpError> {
    let mut directories: Vec<PathBuf> = Vec::new();
    for directory in requested {
        if !directory.is_absolute() {
            return Err(invalid_params(RELATIVE_DIRECTORY));
        }
        if directory != cwd && !directories.contains(directory) {
            directories.push(directory.clone());
        }
    }
    if !directories.is_empty() {
        warn!(
            %session,
            ?directories,
            "additionalDirectories are not honoured; the session reaches only its cwd"
        );
    }
    Ok(directories)
}

/// Hands the option to the session's owner, which resolves it as it resolves
/// its own pickers; the reply carries what it selected.
fn session_setting(
    state: &SessionState,
    connection: Option<&ConnectionPolicy>,
    method: &str,
    raw: &Value,
) -> Result<SettingFuture, AcpError> {
    let (id, value) = if method == SESSION_SET_MODE {
        let request: SetSessionModeRequest = parse_params(raw)?;
        (
            methods::MODE_CONFIG_ID.to_owned(),
            SessionConfigOptionValue::ValueId {
                value: request.mode_id.0.to_string().into(),
            },
        )
    } else {
        let request: SetSessionConfigOptionRequest = parse_params(raw)?;
        (request.config_id.0.to_string(), request.value)
    };
    Ok(match id.as_str() {
        methods::MODEL_CONFIG_ID => {
            let spec = value_id(&value)?.to_owned();
            let selecting = state
                .owner
                .command(move |reply| SessionCommand::SetModel { spec, reply });
            Box::pin(async move {
                selecting
                    .await
                    .map(|selected| SelectedSetting::Model(Box::new(selected)))
                    .map_err(control_error)
            })
        }
        methods::MODE_CONFIG_ID => {
            let mode = match value_id(&value)? {
                methods::MODE_BUILD => StoredMode::Build,
                methods::MODE_PLAN => StoredMode::Plan,
                id => return Err(invalid_params(&format!("unknown mode: {id}"))),
            };
            let selecting = state.owner.command(move |reply| SessionCommand::SetMode {
                mode,
                plan: None,
                model: ModeModel::Remembered,
                reply,
            });
            Box::pin(async move {
                selecting
                    .await
                    .map(|selected| SelectedSetting::Mode(Box::new(selected)))
                    .map_err(control_error)
            })
        }
        methods::EFFORT_CONFIG_ID if state.model.supports_thinking() => {
            let thinking = value_id(&value)?.to_owned();
            if methods::effort_choice(&state.model, &thinking).is_none() {
                return Err(invalid_params(&format!("{UNKNOWN_EFFORT}: {thinking}")));
            }
            let selecting = state
                .owner
                .command(move |reply| SessionCommand::SetThinking { thinking, reply });
            Box::pin(async move {
                selecting
                    .await
                    .map(SelectedSetting::Thinking)
                    .map_err(control_error)
            })
        }
        methods::FAST_CONFIG_ID if state.offers_fast() => {
            let fast = value
                .as_bool()
                .ok_or_else(|| invalid_params(BOOLEAN_EXPECTED))?;
            let selecting = state
                .owner
                .command(move |reply| SessionCommand::SetFast { fast, reply });
            Box::pin(async move {
                selecting
                    .await
                    .map(|()| SelectedSetting::Fast(fast))
                    .map_err(control_error)
            })
        }
        methods::PERMISSIONS_CONFIG_ID => {
            let id = value_id(&value)?;
            let mode = methods::permission_mode(id)
                .ok_or_else(|| invalid_params(&format!("{UNKNOWN_PERMISSION_MODE}: {id}")))?;
            if let Some(policy) = connection {
                policy.admit_mode(&mode)?;
            }
            state.owner.permissions().set_session_mode(Some(mode));
            Box::pin(async { Ok(SelectedSetting::Permissions) })
        }
        unknown => {
            return Err(invalid_params(&format!(
                "{UNKNOWN_CONFIG_OPTION}: {unknown}"
            )));
        }
    })
}

/// Names, in the modes `response` hands a client that makes the Plan choice, the mode that
/// stays in force where it is not the current one.
pub(crate) fn hand_over_in_force(state: &SessionState, response: &mut AgentResponse) {
    let modes = match response {
        AgentResponse::LoadSessionResponse(loaded) => loaded.modes.as_mut(),
        AgentResponse::ResumeSessionResponse(resumed) => resumed.modes.as_mut(),
        _ => None,
    };
    if let Some(modes) = modes {
        modes.meta = in_force_meta(state.shown_in_force());
    }
}

fn value_id(value: &SessionConfigOptionValue) -> Result<&str, AcpError> {
    value
        .as_value_id()
        .map(|id| id.0.as_ref())
        .ok_or_else(|| invalid_params(VALUE_ID_EXPECTED))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs::{self, File};
    use std::iter;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use agent_client_protocol_schema::v1::{
        AgentRequest, ErrorCode, RequestPermissionRequest, ToolCallId, ToolCallUpdate,
        ToolCallUpdateFields,
    };
    use caudra_agent::mcp::call::Elicitor;
    use caudra_agent::mentions::Mention;
    use caudra_agent::permissions::PermissionAnswer;
    use caudra_agent::permissions::PermissionManager;
    use caudra_agent::restart::{HeldNotice, InterruptedNotice};
    use caudra_agent::session::SessionEvents;
    use caudra_agent::session::control::EMPTY_PROMPT_ERR;
    use caudra_agent::tools::PermissionScopes;
    use caudra_agent::types::AgentEvent;
    use caudra_agent::{
        CancelToken, DoneReason, ElicitAction, Envelope, EventSender, QueuePosition, StoredSession,
        ToolOutput,
    };
    use caudra_providers::{ContentBlock, Message, Role, TokenUsage};
    use caudra_providers::{HistoryItem, ThinkingConfig, ThinkingSupport};
    use caudra_storage::StateDir;
    use caudra_storage::id::SessionId as CaudraSessionId;
    use caudra_storage::prefs::SelectionPrefs;
    use caudra_storage::sessions::{
        OpenSession, PermissionMode, SESSIONS_DB_FILE, SESSIONS_DB_LOCK_FILE, Session,
        SessionDatabase, SessionLease,
    };
    use flume::Receiver;
    use rusqlite::{Connection, TransactionBehavior};
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;
    use url::Url;

    use super::*;
    use crate::asks::{
        McpElicitor, McpElicitors, NATIVE_PERMISSION_RESOLVED, PermissionAsker, ask_permission,
        resolve_presented_permission,
    };
    use crate::claims::ClaimedRoot;
    use crate::errors::{
        BEING_REMOVED, DATA_DETAILS, PAUSED, PAUSED_KIND, PROMPT_ACTIVE, REQUEST_CANCELLED,
        SESSION_ENDED, TRY_AGAIN_ERROR_CODE, UNKNOWN_SESSION,
    };
    use crate::lifecycle::{
        META_INTERRUPTED, META_LEAVE_INTERRUPTED, META_MODEL, MODEL_NOT_A_SPEC, NO_DIRECTORY,
        STOP_WITHIN, StartOutcome, StartStep, close_session,
    };
    use crate::outbound::{
        AskKind, BOUNDARY_METHOD, Frame, LOAD_ADMITTED_BYTES, REQUEST_REFUSED,
        REQUEST_RESOLVED_METHOD, Rendering, UNSHOWN_METHOD,
    };
    use crate::policy::{ABOVE_CAP, NEW_SESSIONS_OFF, OUTSIDE_ROOTS, RUNS_CODE, RemotePolicy};
    use crate::prompt_queue::QUEUE_CHANGED;
    use crate::server::Hosting;
    use crate::session::{EventPump, LINK_OUTSIDE_TREE, META_IN_FORCE};
    use crate::test_support::{
        ANSWERED_ID, AVAILABLE_COMMANDS_UPDATE, AgentQueue, CANCELLED, CAUDRA_REQUEST_ID,
        CountingGuard, FAST_SPEC, FRAME_TIMEOUT, GUARD_REFUSED, HeldStarts, LEVELS, LOGIN_MISSING,
        MCP_FIELD, MCP_MESSAGE, MCP_TOOL_CALL, OFFLINE_SPEC, PROMPT_ID, RefusingGuard,
        SECOND_CAUDRA_REQUEST_ID, SECOND_PROMPT_ID, TestServer, UNKNOWN_ID, USER_MESSAGE_CHUNK,
        allow_once, assert_turn_of, caller, effort_model, history_items, mcp_form, no_server, owe,
        owed_request, permission_manager, project_dir, selected_permission, settled, state_dir,
    };
    use crate::transcript::{META_TRANSCRIPT, TAIL_MAX_BYTES};
    use crate::translate::META_NAMESPACE;
    use crate::turn::{
        DELIVERY_INTERRUPT, DELIVERY_QUEUE, DELIVERY_STEER, META_DELIVERY, META_PROMPT_ID,
        META_STEERED_INTO,
    };
    use crate::{AcpRuntime, AcpRuntimeGuard, locked};
    use caudra_providers::model::Model;

    const MOVED_TO: &str = "/project/main";
    const OWN_QUEUED_ID: i64 = 91;
    const OWN_QUEUED: &str = "the canceller queued this";
    const OTHER_QUEUED: &str = "another client queued this";
    const OTHERS_WAIT: &str = "a cancel never takes back another client's queued prompts";
    const OWN_COMPACT_ID: i64 = 92;
    const OWN_COMPACT: &str = "/compact";
    const CANCEL_ID: i64 = 93;
    const AUTOMATIC_STOPS_ALONE: &str = "a run nobody prompted stops without the queue";
    const REPLACEMENT_RUNS: &str =
        "a cancel naming a run never takes back the replacement another client sent for it";
    const MCP_SERVER: &str = "deploys";
    const BLANK_TEXT: &str = "   ";
    const INTERRUPTED_TASK: &str = "task-7";
    const MCP_ANSWER: &str = "main";
    const ELICITATION_METHOD: &str = "elicitation/create";
    const ANSWER_CHANNEL_CLEAR: &str =
        "an MCP answer must never reach the session's answer channel";
    const PROMPT_TEXT: &str = "rename foo to bar";
    const STEER_TEXT: &str = "rename baz too";
    const STEER_PROMPT_ID: &str = "steer-prompt";
    const TURN_RUN: u64 = 1;
    const NEXT_RUN: u64 = 2;
    const FAR_RUN: u64 = 1000;
    const END_TURN: &str = "end_turn";
    const MAX_TOKENS: &str = "max_tokens";
    const END_MARKER: &str = "end of events";
    const RETIRED_TEXT: &str = "a run the boundary retired";
    const ANSWERED_ONCE: &str = "a prompt is answered exactly once";
    const STRUCTURED_CALL: &str = "structured-call";
    const STRUCTURED_TEXT: &str = "λ\n";
    const LINKED_FILE: &str = "notes.md";
    const LINKED_DIRECTORY: &str = "project";
    const PERMISSION_COMMAND: &str = "cargo test";
    const PERMISSION_PROGRESS: &str = "permission progress";
    const ALLOW_ONCE_OPTION: &str = "allow_once";
    const ALLOW_CONVERSATION_OPTION: &str = "allow_always";
    const REJECT_ONCE_OPTION: &str = "reject_once";
    const REJECT_PROJECT_OPTION: &str = "reject_always";

    #[test_case(Some(PermissionMode::Ask), REJECT_PROJECT_OPTION, false; "ask_refuses_project_rule")]
    #[test_case(Some(PermissionMode::Auto), REJECT_PROJECT_OPTION, true; "auto_accepts_project_rule")]
    #[test_case(Some(PermissionMode::Yolo), REJECT_PROJECT_OPTION, true; "yolo_accepts_project_rule")]
    #[test_case(Some(PermissionMode::Ask), ALLOW_ONCE_OPTION, true; "ask_accepts_once")]
    #[test_case(Some(PermissionMode::Ask), ALLOW_CONVERSATION_OPTION, true; "ask_accepts_conversation")]
    #[test_case(Some(PermissionMode::Ask), REJECT_ONCE_OPTION, true; "ask_accepts_deny")]
    #[test_case(None, REJECT_PROJECT_OPTION, true; "stdio_accepts_project_rule")]
    fn permission_answers_respect_the_link_rule_cap(
        cap: Option<PermissionMode>,
        option: &str,
        accepted: bool,
    ) {
        smol::block_on(async {
            let project = TempDir::new().unwrap();
            let storage = TempDir::new().unwrap();
            let state_dir = StateDir::from_path(storage.path().to_path_buf());
            let manager = Arc::new(PermissionManager::new_persistent_in(
                Default::default(),
                project.path().to_path_buf(),
                Arc::default(),
                state_dir.clone(),
            ));
            let mut test = TestServer::with_asks(Arc::clone(&manager), HashMap::new());
            if let Some(cap) = cap {
                locked(&live_policy(&mut test, false))
                    .connection
                    .max_permission_mode = cap;
            }
            let (call, events) =
                pending_permission(Arc::clone(&manager), CAUDRA_REQUEST_ID, PERMISSION_COMMAND);
            let event = settled(PERMISSION_PROGRESS, events.recv_async())
                .await
                .unwrap()
                .event;
            let AgentEvent::PermissionRequest(request) = event else {
                panic!("expected a permission request, got {event:?}");
            };
            let asker = PermissionAsker {
                outbound: &test.session().outbound,
                pending: &test.session().pending,
                permissions: &manager,
            };
            ask_permission(
                &asker,
                &test.sid,
                CAUDRA_REQUEST_ID.to_owned(),
                *request,
                None,
            );
            let opener = test.next_message();
            let id = opener["id"].as_i64().unwrap();
            test.server.handle_message(selected_permission(id, option));

            assert_eq!(manager.pending_count(), usize::from(!accepted));
            if !accepted {
                let refused = test.next_message();
                assert_eq!(refused["method"], REQUEST_REFUSED);
                assert_eq!(
                    refused["params"],
                    json!({
                        "sessionId": test.sid,
                        "requestId": id,
                        "kind": POLICY_DENIED_KIND,
                        "message": format!("{SAVE_PERMISSION_RULE} {RUNS_CODE}"),
                    })
                );
                assert_eq!(test.next_message(), opener);
                assert!(locked(&test.session().pending).asks.contains_key(&id));
                test.server.handle_message(allow_once(id));
            }
            assert_eq!(
                settled(PERMISSION_PROGRESS, call).await,
                !accepted || matches!(option, ALLOW_ONCE_OPTION | ALLOW_CONVERSATION_OPTION)
            );
            let reloaded = PermissionManager::new_persistent_in(
                Default::default(),
                project.path().to_path_buf(),
                Arc::default(),
                state_dir,
            );
            assert_eq!(
                reloaded.structured_rule_inventory().unwrap().len(),
                usize::from(accepted && option == REJECT_PROJECT_OPTION)
            );
        });
    }

    fn live_policy(test: &mut TestServer, paused: bool) -> Arc<Mutex<RemotePolicy>> {
        let policy = Arc::new(Mutex::new(RemotePolicy {
            connection: ConnectionPolicy {
                allow_new_sessions: true,
                roots: vec![test.session().cwd.clone()],
                max_permission_mode: PermissionMode::Auto,
            },
            paused,
            enabled: true,
        }));
        let source = Arc::clone(&policy);
        test.server
            .server
            .connections
            .get_mut(&ConnectionId::TEST)
            .unwrap()
            .policy_source = Some(Arc::new(move || locked(&source).clone()));
        policy
    }

    #[test_case(SESSION_PROMPT; "prompt")]
    #[test_case(SESSION_CANCEL; "cancel")]
    #[test_case(SESSION_CANCEL_FENCED; "fenced_cancel")]
    #[test_case(SESSION_NEW; "new_session")]
    #[test_case(SESSION_FORK; "fork")]
    #[test_case(SESSION_SET_MODE; "mode")]
    #[test_case(SESSION_SET_CONFIG_OPTION; "model_and_permissions")]
    #[test_case(QUEUE_EDIT; "queue_edit")]
    #[test_case(QUEUE_REMOVE; "queue_remove")]
    #[test_case(QUEUE_MOVE; "queue_move")]
    #[test_case(QUEUE_PLACE; "queue_place")]
    #[test_case(QUEUE_SEND; "queue_send")]
    #[test_case(QUEUE_ADMISSION; "queue_admission")]
    #[test_case(QUEUE_DELIVERY; "queue_delivery")]
    #[test_case(controls::HOOK_CONTROL; "hook")]
    #[test_case(controls::GOAL_CONTROL; "goal")]
    #[test_case(controls::AUTOPILOT_CONTROL; "autopilot")]
    #[test_case(controls::SESSION_REVERT; "revert")]
    #[test_case(controls::SESSION_UNREVERT; "unrevert")]
    #[test_case(controls::LIVE_SWITCH; "live_switch")]
    #[test_case(controls::RETRY_NOW; "retry_now")]
    fn paused_remote_mutations_are_refused_before_dispatch(method: &str) {
        let mut test = TestServer::with_session();
        let _policy = live_policy(&mut test, true);
        test.server
            .handle_message(request(PROMPT_ID, method, json!({ "sessionId": test.sid })));
        let refused = test.next_message();
        assert_eq!(refused["error"]["message"], PAUSED);
        assert_eq!(refused["error"]["data"]["kind"], PAUSED_KIND);
    }

    #[test]
    fn a_live_cap_change_reaches_an_existing_connection() {
        let (mut test, _models) = reasoning_session();
        let policy = live_policy(&mut test, false);
        let sid = test.sid.clone();
        locked(&policy).connection.max_permission_mode = PermissionMode::Ask;
        test.server.handle_message(set_option(
            &sid,
            methods::PERMISSIONS_CONFIG_ID,
            json!({"value": methods::permission_mode_id(&PermissionMode::Auto)}),
        ));
        let refused = test.next_message();
        assert!(error_of(&refused).1.contains(ABOVE_CAP));
    }

    #[test_case(SESSION_LIST; "list")]
    #[test_case(SESSION_RESUME; "resume_open_session")]
    #[test_case(QUEUE_LIST; "queue_read")]
    fn a_paused_connection_can_read_its_session(method: &str) {
        let mut test = TestServer::with_session();
        let _policy = live_policy(&mut test, true);
        let params = if method == SESSION_LIST {
            json!({})
        } else {
            json!({ "sessionId": test.sid, "cwd": test.session().cwd, "mcpServers": [] })
        };
        test.server
            .handle_message(request(PROMPT_ID, method, params));
        let response = test.awaited_message();
        assert!(response["error"].is_null(), "{response}");
    }

    /// A client's answer is credited to the controller its connection holds, in a session this
    /// host runs as in any other.
    #[test]
    fn an_answer_names_the_controller_that_gave_it() {
        smol::block_on(async {
            let mut test = Box::new(TestServer::with_session());
            let (publisher, _, events) = SessionEvents::channel(Default::default());
            EventPump {
                events,
                ..test.session_mut().event_pump(no_server(), None)
            }
            .spawn();
            let manager = Arc::clone(test.session().owner.permissions());
            let (call, events) =
                pending_permission(Arc::clone(&manager), CAUDRA_REQUEST_ID, PERMISSION_COMMAND);
            publisher
                .send(
                    settled(PERMISSION_PROGRESS, events.recv_async())
                        .await
                        .unwrap(),
                )
                .unwrap();
            let opener = settled(PERMISSION_PROGRESS, test.frames.recv_async())
                .await
                .unwrap()
                .message();

            test.server
                .handle_message(allow_once(opener["id"].as_i64().unwrap()));

            assert!(settled(PERMISSION_PROGRESS, call).await);
            let resolved = settled(PERMISSION_PROGRESS, events.recv_async())
                .await
                .unwrap();
            let by = Answerer::Controller {
                label: format!("ACP {}", ConnectionId::TEST),
            };
            assert!(
                matches!(&resolved.event, AgentEvent::PermissionRequestResolved { by: winner, .. } if winner.as_ref() == Some(&by)),
                "{:?}",
                resolved.event
            );
        });
    }

    #[test_case(true; "native_wins_after_resend")]
    #[test_case(false; "resumed_browser_wins_and_duplicate_is_ignored")]
    fn a_paused_permission_answer_is_refused_without_settling_the_native_card(native_wins: bool) {
        smol::block_on(async {
            let mut test = Box::new(TestServer::with_session());
            test.session_mut().tab = true;
            let policy = live_policy(&mut test, true);
            let (publisher, _, events) = SessionEvents::channel(Default::default());
            EventPump {
                events,
                ..test.session_mut().event_pump(no_server(), None)
            }
            .spawn();
            let manager = Arc::clone(test.session().owner.permissions());
            let (call, events) =
                pending_permission(Arc::clone(&manager), CAUDRA_REQUEST_ID, PERMISSION_COMMAND);
            publisher
                .send(
                    settled(PERMISSION_PROGRESS, events.recv_async())
                        .await
                        .unwrap(),
                )
                .unwrap();
            let opener = settled(PERMISSION_PROGRESS, test.frames.recv_async())
                .await
                .unwrap()
                .message();
            let id = opener["id"].as_i64().unwrap();

            test.server.handle_message(allow_once(id));

            let refused = test.next_message();
            assert_eq!(refused["method"], REQUEST_REFUSED);
            assert_eq!(
                refused["params"],
                json!({ "sessionId": test.sid, "requestId": id, "kind": PAUSED_KIND, "message": PAUSED })
            );
            assert_eq!(test.next_message(), opener);
            assert_eq!(manager.pending_count(), 1);
            assert!(locked(&test.session().pending).asks.contains_key(&id));
            let by = if native_wins {
                assert!(manager.answer(CAUDRA_REQUEST_ID, PermissionAnswer::Deny));
                Answerer::User
            } else {
                locked(&policy).paused = false;
                test.server.handle_message(allow_once(id));
                test.server.handle_message(allow_once(id));
                assert!(!manager.answer(CAUDRA_REQUEST_ID, PermissionAnswer::Deny));
                Answerer::Controller {
                    label: format!("ACP {}", ConnectionId::TEST),
                }
            };
            assert_eq!(settled(PERMISSION_PROGRESS, call).await, !native_wins);
            let resolved = settled(PERMISSION_PROGRESS, events.recv_async())
                .await
                .unwrap();
            assert!(
                matches!(&resolved.event, AgentEvent::PermissionRequestResolved { by: winner, .. } if winner.as_ref() == Some(&by))
            );
            publisher.send(resolved).unwrap();
            if native_wins {
                let dismissed = settled(PERMISSION_PROGRESS, test.frames.recv_async())
                    .await
                    .unwrap()
                    .message();
                assert_eq!(dismissed["method"], CANCEL_REQUEST_METHOD);
                assert_eq!(dismissed["params"]["requestId"], id);
            }
            let resolved = settled(PERMISSION_PROGRESS, test.frames.recv_async())
                .await
                .unwrap()
                .message();
            assert_eq!(resolved["method"], NATIVE_PERMISSION_RESOLVED);
            assert_eq!(resolved["params"]["by"], serde_json::to_value(by).unwrap());
            test.server.handle_message(allow_once(id));
            assert_eq!(manager.pending_count(), 0);
            assert!(test.frames.is_empty());
            drop(publisher);
        });
    }

    fn request(id: i64, method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    }

    fn prompt(id: i64, sid: &SessionId) -> Value {
        request(
            id,
            SESSION_PROMPT,
            json!({"sessionId": sid, "prompt": [{"type": "text", "text": PROMPT_TEXT}]}),
        )
    }

    fn load(id: i64, sid: &SessionId) -> Value {
        request(
            id,
            SESSION_LOAD,
            json!({"sessionId": sid, "cwd": project_dir(), "mcpServers": []}),
        )
    }

    fn cancel(sid: &SessionId) -> Value {
        json!({"jsonrpc": "2.0", "method": SESSION_CANCEL, "params": {"sessionId": sid}})
    }

    fn error_of(message: &Value) -> (i32, &str) {
        let error = &message["error"];
        (
            error["code"].as_i64().unwrap() as i32,
            error["message"].as_str().unwrap(),
        )
    }

    /// Gives the stub agent a queue the test takes from.
    fn agent_inputs(test: &mut TestServer) -> AgentQueue {
        AgentQueue::attach(test.session_mut().headless_mut())
    }

    fn pending_permission(
        manager: Arc<PermissionManager>,
        request_id: &str,
        scope: &str,
    ) -> (smol::Task<bool>, Receiver<Envelope>) {
        pending_permission_in(manager, request_id, scope, CancelToken::none())
    }

    /// [`pending_permission`], asked by the run `cancel` stops.
    fn pending_permission_in(
        manager: Arc<PermissionManager>,
        request_id: &str,
        scope: &str,
        cancel: CancelToken,
    ) -> (smol::Task<bool>, Receiver<Envelope>) {
        let (event_tx, event_rx) = flume::unbounded();
        let event_tx = EventSender::new(event_tx, 0);
        let request_id = request_id.to_owned();
        let scope = scope.to_owned();
        let task = smol::spawn(async move {
            let legacy_rx = caudra_agent::AnswerBroker::default();
            manager
                .enforce(
                    &caudra_config::ToolKey::native("bash"),
                    &PermissionScopes::single(scope.clone()),
                    &json!({"command": scope}),
                    &event_tx,
                    Some(&legacy_rx),
                    &request_id,
                    &cancel,
                    None,
                )
                .await
                .is_ok()
        });
        (task, event_rx)
    }

    async fn enforcement_without_answer(manager: &PermissionManager, scope: &str) -> bool {
        let (event_tx, _) = flume::unbounded();
        manager
            .enforce(
                &caudra_config::ToolKey::native("bash"),
                &PermissionScopes::single(scope.to_owned()),
                &json!({"command": scope}),
                &EventSender::new(event_tx, 0),
                None,
                "follow-up",
                &CancelToken::none(),
                None,
            )
            .await
            .is_ok()
    }

    fn permission_ask(request_id: &str) -> AskKind {
        AskKind::Permission {
            request_id: request_id.into(),
            exact_project_deny: true,
            in_computer: false,
            tool_call_id: request_id.into(),
        }
    }

    #[test_case(true; "native_wins")]
    #[test_case(false; "acp_wins")]
    fn tab_permissions_resolve_every_card_with_the_brokers_winner(native_wins: bool) {
        smol::block_on(async {
            let mut test = Box::new(TestServer::with_session());
            test.session_mut().tab = true;
            let (other, other_frames) = test.connect();
            assert!(
                test.session()
                    .outbound
                    .join(&test.server.connections[&other].outbound)
                    .is_empty()
            );
            let (publisher, _, events) = SessionEvents::channel(Default::default());
            EventPump {
                events,
                ..test.session_mut().event_pump(no_server(), None)
            }
            .spawn();
            let manager = Arc::clone(test.session().owner.permissions());
            let (call, events) =
                pending_permission(Arc::clone(&manager), CAUDRA_REQUEST_ID, PERMISSION_COMMAND);
            publisher
                .send(
                    settled(PERMISSION_PROGRESS, events.recv_async())
                        .await
                        .unwrap(),
                )
                .unwrap();
            let opener = settled(PERMISSION_PROGRESS, test.frames.recv_async())
                .await
                .unwrap()
                .message();
            assert_eq!(opener["method"], PERMISSION_METHOD);
            assert_eq!(
                settled(PERMISSION_PROGRESS, other_frames.recv_async())
                    .await
                    .unwrap()
                    .message(),
                opener
            );
            let id = opener["id"].as_i64().unwrap();
            let (by, first_response) = if native_wins {
                assert!(manager.answer(CAUDRA_REQUEST_ID, PermissionAnswer::Deny));
                (Answerer::User, ConnectionId::TEST)
            } else {
                test.server.server.handle_response(other, &allow_once(id));
                (
                    Answerer::Controller {
                        label: format!("ACP {other}"),
                    },
                    other,
                )
            };
            test.server.handle_response(&allow_once(id));
            assert!(!manager.answer(CAUDRA_REQUEST_ID, PermissionAnswer::Deny));
            assert_eq!(settled(PERMISSION_PROGRESS, call).await, !native_wins);
            let resolved = settled(PERMISSION_PROGRESS, events.recv_async())
                .await
                .unwrap();
            assert!(
                matches!(&resolved.event, AgentEvent::PermissionRequestResolved { by: winner, .. } if winner.as_ref() == Some(&by))
            );
            publisher.send(resolved).unwrap();
            for (connection, frames) in [(ConnectionId::TEST, &test.frames), (other, &other_frames)]
            {
                if connection != first_response {
                    let dismissed = settled(PERMISSION_PROGRESS, frames.recv_async())
                        .await
                        .unwrap()
                        .message();
                    assert_eq!(dismissed["method"], REQUEST_RESOLVED_METHOD);
                    assert_eq!(dismissed["params"]["requestId"], id);
                }
                let resolved = settled(PERMISSION_PROGRESS, frames.recv_async())
                    .await
                    .unwrap()
                    .message();
                assert_eq!(resolved["method"], NATIVE_PERMISSION_RESOLVED);
                assert_eq!(
                    resolved["params"],
                    json!({"sessionId": test.sid, "requestId": CAUDRA_REQUEST_ID, "by": by})
                );
            }
            drop(publisher);
        });
    }

    #[test]
    fn only_the_outstanding_request_id_is_answered() {
        smol::block_on(async {
            let manager = permission_manager();
            let (task, event_rx) =
                pending_permission(Arc::clone(&manager), CAUDRA_REQUEST_ID, "cargo test");
            let _ = event_rx.recv_async().await.unwrap();
            let test = TestServer::with_asks(
                Arc::clone(&manager),
                HashMap::from([(ANSWERED_ID, permission_ask(CAUDRA_REQUEST_ID))]),
            );

            test.server.handle_response(&allow_once(UNKNOWN_ID));
            assert_eq!(manager.pending_count(), 1, "an unknown id is dropped");

            test.server.handle_response(&allow_once(ANSWERED_ID));
            assert!(task.await);
            assert!(
                test.answers.try_recv().is_err(),
                "permission bypasses answer_tx"
            );

            test.server.handle_response(&allow_once(ANSWERED_ID));
            assert!(
                test.answers.try_recv().is_err(),
                "a replayed answer is dropped"
            );
        });
    }

    #[test]
    fn concurrent_permission_requests_are_correlated_out_of_order() {
        smol::block_on(async {
            let manager = permission_manager();
            let (first, first_events) =
                pending_permission(Arc::clone(&manager), CAUDRA_REQUEST_ID, "cargo test");
            let (second, second_events) = pending_permission(
                Arc::clone(&manager),
                SECOND_CAUDRA_REQUEST_ID,
                "cargo check",
            );
            let _ = first_events.recv_async().await.unwrap();
            let _ = second_events.recv_async().await.unwrap();
            let asks = HashMap::from([
                (ANSWERED_ID, permission_ask(CAUDRA_REQUEST_ID)),
                (UNKNOWN_ID, permission_ask(SECOND_CAUDRA_REQUEST_ID)),
            ]);
            let test = TestServer::with_asks(Arc::clone(&manager), asks);

            test.server.handle_response(&allow_once(UNKNOWN_ID));
            test.server
                .handle_response(&selected_permission(ANSWERED_ID, "reject_once"));

            assert!(!first.await);
            assert!(second.await);
            assert!(test.answers.try_recv().is_err());
        });
    }

    #[test]
    fn reusable_approval_cancels_a_covered_permission_request() {
        smol::block_on(async {
            let manager = permission_manager();
            let (first, first_events) =
                pending_permission(Arc::clone(&manager), CAUDRA_REQUEST_ID, "cargo test");
            let (second, second_events) =
                pending_permission(Arc::clone(&manager), SECOND_CAUDRA_REQUEST_ID, "cargo test");
            first_events.recv_async().await.unwrap();
            second_events.recv_async().await.unwrap();
            let asks = HashMap::from([
                (ANSWERED_ID, permission_ask(CAUDRA_REQUEST_ID)),
                (UNKNOWN_ID, permission_ask(SECOND_CAUDRA_REQUEST_ID)),
            ]);
            let test = TestServer::with_asks(Arc::clone(&manager), asks);

            test.server
                .handle_response(&selected_permission(ANSWERED_ID, "allow_always"));
            let resolution = second_events.recv_async().await.unwrap().event;
            let AgentEvent::PermissionRequestResolved { request_id, .. } = resolution else {
                panic!("expected permission resolution, got {resolution:?}");
            };
            resolve_presented_permission(
                &test.server.outbound,
                &test.session().pending,
                &request_id,
            );

            assert!(first.await);
            assert!(second.await);
            assert!(test.answers.try_recv().is_err());
            let cancelled = test.frames.recv_async().await.unwrap().message();
            assert_eq!(cancelled["method"], "$/cancel_request");
            assert_eq!(cancelled["params"]["requestId"], UNKNOWN_ID);
            test.server.handle_response(&allow_once(UNKNOWN_ID));
            assert!(test.answers.try_recv().is_err());
        });
    }

    /// A browser's line limit, which [`HELD_CALL_BYTES`] of routing passes.
    const HELD_LINE: usize = 4 * 1024;
    const HELD_CALL_BYTES: usize = 6 * 1024;
    const PERMISSION_METHOD: &str = "session/request_permission";

    /// The permission the broker asks of the session's client while no
    /// connection is attached, on the card `call` names.
    async fn ask_of_nobody(
        manager: &Arc<PermissionManager>,
        call: String,
    ) -> (smol::Task<bool>, TestServer) {
        let (task, event_rx) =
            pending_permission(Arc::clone(manager), CAUDRA_REQUEST_ID, "cargo test");
        let event = event_rx.recv_async().await.unwrap().event;
        let AgentEvent::PermissionRequest(request) = event else {
            panic!("expected a permission request, got {event:?}");
        };
        let test = TestServer::with_asks(Arc::clone(manager), HashMap::new());
        store_history(test.session().headless().session_id.id());
        let state = test.session();
        state.outbound.detach(|_| true);
        let asker = PermissionAsker {
            outbound: &state.outbound,
            pending: &state.pending,
            permissions: manager,
        };
        ask_permission(&asker, &test.sid, call, *request, None);
        (task, test)
    }

    fn reopen_from(test: &mut TestServer, connection: ConnectionId, method: &str) {
        let sid = test.sid.clone();
        Server::handle_message(
            &mut test.server,
            connection,
            request(
                PROMPT_ID,
                method,
                json!({"sessionId": sid, "cwd": project_dir(), "mcpServers": []}),
            ),
        );
        if method == SESSION_LOAD {
            test.settle_next();
        }
    }

    fn permission_asked(frames: &Receiver<Frame>) -> Option<i64> {
        frames
            .drain()
            .map(|frame| frame.message())
            .find(|message| message["method"] == PERMISSION_METHOD)
            .and_then(|message| message["id"].as_i64())
    }

    /// A permission asked while no connection is attached waits, and the
    /// next connection to attach is asked it and settles it as it answers.
    #[test_case(SESSION_LOAD ; "load")]
    #[test_case(SESSION_RESUME ; "resume")]
    fn a_permission_asked_of_nobody_is_answered_by_the_next_connection(method: &str) {
        smol::block_on(async {
            let manager = permission_manager();
            let (task, mut test) = ask_of_nobody(&manager, MCP_TOOL_CALL.to_owned()).await;
            let (page, page_frames) = test.connect();

            reopen_from(&mut test, page, method);
            let id = permission_asked(&page_frames).expect("the page is asked");
            Server::handle_response(&test.server, page, &allow_once(id));

            assert!(task.await);
        });
    }

    /// A permission held for the next connection, which attaches and cannot
    /// be sent it, nor could any other attached, is settled as cancelled.
    #[test_case(SESSION_LOAD ; "load")]
    #[test_case(SESSION_RESUME ; "resume")]
    fn a_held_permission_the_next_connection_cannot_be_sent_is_cancelled(method: &str) {
        smol::block_on(async {
            let manager = permission_manager();
            let (task, mut test) = ask_of_nobody(&manager, "c".repeat(HELD_CALL_BYTES)).await;
            let (page, page_frames) = test.connect_taking(HELD_LINE);

            reopen_from(&mut test, page, method);

            assert!(!settled("the held permission", task).await);
            assert_eq!(permission_asked(&page_frames), None);
            assert!(locked(&test.session().pending).asks.is_empty());
        });
    }

    /// A form held for the next connection, which attaches and cannot be
    /// sent the request, nor could any other attached, is answered as
    /// cancelled, never as accepted.
    #[test]
    fn a_held_form_the_next_connection_cannot_be_sent_is_cancelled() {
        let mut test = TestServer::with_session();
        let state = test.session();
        state.outbound.detach(|_| true);
        let answered = crate::test_support::pending_answer(&state.headless().answers);
        let held = AgentRequest::RequestPermissionRequest(RequestPermissionRequest::new(
            test.sid.clone(),
            ToolCallUpdate::new(
                ToolCallId::from("c".repeat(HELD_CALL_BYTES)),
                ToolCallUpdateFields::new(),
            ),
            Vec::new(),
        ));
        state
            .outbound
            .ask(
                &state.pending,
                AskKind::Elicitation {
                    request_id: answered.request_id().to_owned(),
                    reply: crate::elicitation::ReplyFormat::Mcp,
                },
                Rendering::Permission,
                held,
                None,
            )
            .unwrap();
        let (page, page_frames) = test.connect_taking(HELD_LINE);

        reopen_from(&mut test, page, SESSION_RESUME);

        assert_eq!(
            answered.try_recv().as_deref(),
            Ok(caudra_agent::types::QUESTION_DISMISSED_REPLY)
        );
        assert_eq!(permission_asked(&page_frames), None);
        assert!(locked(&test.session().pending).asks.is_empty());
    }

    #[test]
    fn acp_allow_always_reuses_only_the_exact_conversation_scope() {
        smol::block_on(async {
            let manager = permission_manager();
            let (task, event_rx) =
                pending_permission(Arc::clone(&manager), CAUDRA_REQUEST_ID, "cargo test");
            let _ = event_rx.recv_async().await.unwrap();
            let test = TestServer::with_asks(
                Arc::clone(&manager),
                HashMap::from([(ANSWERED_ID, permission_ask(CAUDRA_REQUEST_ID))]),
            );

            test.server
                .handle_response(&selected_permission(ANSWERED_ID, "allow_always"));

            assert!(task.await);
            assert!(enforcement_without_answer(&manager, "cargo test").await);
            assert!(!enforcement_without_answer(&manager, "cargo publish").await);
        });
    }

    #[test]
    fn cancel_drops_the_outstanding_permission_request() {
        let mut test = TestServer::with_ask(permission_ask(CAUDRA_REQUEST_ID));
        test.server.handle_message(cancel(&test.sid));

        test.server.handle_response(&allow_once(ANSWERED_ID));
        assert!(
            test.answers.try_recv().is_err(),
            "the cancelled turn owns that answer"
        );
    }

    /// The stop reaches the run before the deny would reach its call, so the
    /// call ends cancelled and never hands the model a deny to go on from.
    #[test]
    fn a_cancel_stops_the_run_before_denying_the_permission_it_waits_on() {
        smol::block_on(async {
            let manager = permission_manager();
            let mut test = TestServer::with_asks(
                Arc::clone(&manager),
                HashMap::from([(ANSWERED_ID, permission_ask(CAUDRA_REQUEST_ID))]),
            );
            let stops = agent_stops(&mut test);
            let cancels = Arc::clone(&test.session().headless().cancels);
            cancels.retire_below(TURN_RUN);
            let running = cancels.arm(TURN_RUN);
            let (asked, events) = pending_permission_in(
                manager,
                CAUDRA_REQUEST_ID,
                "cargo test",
                running.token().clone(),
            );
            events.recv_async().await.unwrap();

            test.server.handle_message(cancel(&test.sid));

            assert_eq!(stops.try_recv().map(drop), Ok(()), "the agent is stopped");
            assert!(!settled("the cancelled permission", asked).await);
            let answered = events.drain().find(|envelope| {
                matches!(
                    envelope.event,
                    AgentEvent::PermissionRequestResolved { by: Some(_), .. }
                )
            });
            assert!(answered.is_none(), "{answered:?}");
        });
    }

    /// The session's stop, sent to whatever runs when it lands, is left to a
    /// cancel naming no run; the agent fences one naming a run.
    #[test_case(Some(TURN_RUN), json!({"status": "cancelled", "runId": TURN_RUN}), true; "the_announced_run")]
    #[test_case(Some(TURN_RUN - 1), json!({"status": "stale", "currentRunId": TURN_RUN}), false; "an_ended_run")]
    #[test_case(Some(TURN_RUN + 1), json!({"status": "cancelled", "runId": TURN_RUN + 1}), false; "a_run_not_started_yet")]
    #[test_case(Some(FAR_RUN), json!({"status": "notIssued"}), false; "an_id_not_issued_yet")]
    #[test_case(None, json!({"status": "cancelled", "runId": TURN_RUN}), true; "no_run_id")]
    fn a_spawned_cancel_stops_only_the_run_it_names(
        named: Option<u64>,
        expected: Value,
        stops_turn: bool,
    ) {
        let mut test = TestServer::with_session();
        let (stop_tx, stops) = flume::unbounded();
        test.session_mut().headless_mut().cancel_tx = stop_tx;
        let cancels = Arc::clone(&test.session().headless().cancels);
        cancels.retire_below(TURN_RUN);
        let running = cancels.arm(TURN_RUN);
        {
            let mut pending = locked(&test.session().pending);
            pending.announced_run = Some(TURN_RUN);
        }
        owe(&test.session().pending, PROMPT_ID);
        test.server.handle_message(request(
            SECOND_PROMPT_ID,
            SESSION_CANCEL_FENCED,
            json!({"sessionId": test.sid, "_meta": {"caudra": {"runId": named}}}),
        ));

        let response = test.next_message();
        assert_eq!(response["result"]["_meta"]["caudra"]["cancel"], expected);
        assert_eq!(stops.try_recv().is_ok(), named.is_none());
        assert_eq!(
            running.token().is_cancelled(),
            stops_turn && named.is_some()
        );
        assert_eq!(
            locked(&test.session().pending).turns.cancelled(),
            stops_turn
        );
        drop(running);
        for later in [TURN_RUN + 1, FAR_RUN] {
            assert_eq!(
                cancels.arm(later).token().is_cancelled(),
                expected == json!({"status": "cancelled", "runId": later})
            );
        }
    }

    fn cancel_request(id: i64) -> Value {
        json!({"jsonrpc": "2.0", "method": CANCEL_REQUEST_METHOD, "params": {"requestId": id}})
    }

    fn steer(id: i64, sid: &SessionId) -> Value {
        request(
            id,
            SESSION_PROMPT,
            json!({
                "sessionId": sid,
                "prompt": [{"type": "text", "text": STEER_TEXT}],
                "_meta": {
                    META_PROMPT_ID: STEER_PROMPT_ID,
                    META_NAMESPACE: {META_DELIVERY: DELIVERY_STEER},
                },
            }),
        )
    }

    fn turn_event(event: AgentEvent) -> Envelope {
        run_event(TURN_RUN, event)
    }

    fn run_event(run_id: u64, event: AgentEvent) -> Envelope {
        Envelope {
            event,
            task: None,
            subagent: None,
            run_id,
        }
    }

    /// The `_caudra/queue/changed` the client is sent next, as the lanes it
    /// lists.
    fn queue_changed(test: &TestServer) -> Vec<String> {
        let changed = test.awaited_message();
        assert_eq!(changed["method"], QUEUE_CHANGED);
        changed["params"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["lane"].as_str().unwrap().to_owned())
            .collect()
    }

    fn done(reason: DoneReason) -> AgentEvent {
        AgentEvent::Done {
            usage: TokenUsage::default(),
            num_turns: 1,
            reason,
        }
    }

    /// Replaces the stub agent's stop channel with one the test can read.
    fn agent_stops(test: &mut TestServer) -> Receiver<QueuePosition> {
        let (cancel_tx, stops) = flume::unbounded();
        test.session_mut().headless_mut().cancel_tx = cancel_tx;
        stops
    }

    /// A client's `$/cancel_request` for its prompt is a `session/cancel`; a
    /// turn still settling when it lands ends `cancelled` all the same.
    #[test_case(cancel_request(PROMPT_ID) ; "cancel_request")]
    #[test_case(cancel(&SessionId::from(String::new())) ; "session_cancel")]
    fn a_cancelled_prompt_is_answered_cancelled_once(cancelling: Value) {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);
        let stops = agent_stops(&mut test);
        let sid = test.sid.clone();
        let cancelling = match cancelling["method"].as_str() {
            Some(SESSION_CANCEL) => cancel(&sid),
            _ => cancelling,
        };
        let events = test.pumped();
        test.server.handle_message(prompt(PROMPT_ID, &sid));
        inputs.started_turn(&test, &events, TURN_RUN);

        test.server.handle_message(cancelling);

        assert_eq!(stops.try_recv().map(drop), Ok(()), "the agent is stopped");
        events.send(turn_event(done(DoneReason::EndTurn))).unwrap();
        let answered = test.awaited_message();
        assert_eq!(answered["id"], PROMPT_ID);
        assert_eq!(answered["result"]["stopReason"], CANCELLED);
        assert_eq!(owed_request(&test.session().pending), None);
        events
            .send(turn_event(AgentEvent::TextDelta {
                text: END_MARKER.into(),
            }))
            .unwrap();
        let next = test.awaited_message();
        assert_eq!(
            next["params"]["update"]["content"]["text"], END_MARKER,
            "{ANSWERED_ONCE}"
        );
    }

    #[test]
    fn cancel_withdraws_every_outstanding_ask() {
        let mut test = TestServer::with_asks(
            permission_manager(),
            HashMap::from([
                (ANSWERED_ID, permission_ask(CAUDRA_REQUEST_ID)),
                (UNKNOWN_ID, crate::test_support::elicitation_ask()),
            ]),
        );

        test.server.handle_message(cancel(&test.sid));

        let mut withdrawn: Vec<i64> = test
            .frames
            .drain()
            .map(|frame| {
                assert_eq!(frame.message()["method"], CANCEL_REQUEST_METHOD);
                frame.message()["params"]["requestId"].as_i64().unwrap()
            })
            .collect();
        withdrawn.sort_unstable();
        assert_eq!(withdrawn, [ANSWERED_ID, UNKNOWN_ID]);
        assert!(locked(&test.session().pending).asks.is_empty());
        assert_eq!(
            test.answers.try_recv().as_deref(),
            Ok(caudra_agent::types::QUESTION_DISMISSED_REPLY)
        );
    }

    /// A prompt still queued for a busy agent is taken back, so it never runs
    /// behind the client's back, and its removal answers it.
    #[test]
    fn a_cancel_before_the_agent_took_the_prompt_withdraws_and_answers_it() {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);
        let sid = test.sid.clone();
        let events = test.pumped();
        inputs.announce_removals(events);

        test.server.handle_message(prompt(PROMPT_ID, &sid));
        test.server.handle_message(cancel(&sid));

        let answered = test.awaited_message();
        assert_eq!(answered["id"], PROMPT_ID);
        assert_eq!(answered["result"]["stopReason"], CANCELLED);
        assert!(answered["result"]["_meta"][META_NAMESPACE][META_PROMPT_ID].is_string());
        assert!(queue_changed(&test).is_empty());
        assert_eq!(inputs.prompts(), 0, "the prompt never reaches the agent");
        assert_eq!(owed_request(&test.session().pending), None);
        assert!(test.frames.is_empty(), "{ANSWERED_ONCE}");
    }

    /// The cancel the client sends: `session/cancel`, or the fenced cancel naming `named`.
    fn cancel_naming(sid: &SessionId, named: Option<u64>) -> Value {
        match named {
            Some(run_id) => request(
                CANCEL_ID,
                SESSION_CANCEL_FENCED,
                json!({"sessionId": sid, "_meta": {"caudra": {"runId": run_id}}}),
            ),
            None => cancel(sid),
        }
    }

    /// The next `count` prompt answers on `frames`, by request id, past the cancel's own reply.
    fn prompt_answers(frames: &Receiver<Frame>, count: usize) -> Vec<(i64, Value)> {
        let mut answered: Vec<_> = iter::repeat_with(|| next_answer(frames))
            .filter(|answer| answer["id"] != CANCEL_ID)
            .take(count)
            .map(|answer| {
                (
                    answer["id"].as_i64().unwrap(),
                    answer["result"]["stopReason"].clone(),
                )
            })
            .collect();
        answered.sort_by_key(|(id, _)| *id);
        answered
    }

    /// A client's cancel stops the run and takes back the prompts and the compaction it queued,
    /// and the prompts another client queued wait on for the next run. A cancel naming the run,
    /// as the web's Stop sends, does the same.
    #[test_case(None; "session_cancel")]
    #[test_case(Some(TURN_RUN); "naming_the_run")]
    fn a_cancel_withdraws_only_its_senders_prompts(named: Option<u64>) {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);
        let stops = agent_stops(&mut test);
        let sid = test.sid.clone();
        let events = test.pumped();
        inputs.announce_removals(events.clone());
        let (other, other_frames) = test.connect();
        let joined = test.server.reach(other).unwrap().clone();
        test.session().outbound.join(&joined);
        let cancels = Arc::clone(&test.session().headless().cancels);
        cancels.retire_below(TURN_RUN);
        let running = cancels.arm(TURN_RUN);
        test.server.handle_message(prompt(PROMPT_ID, &sid));
        inputs.started_turn(&test, &events, TURN_RUN);
        locked(&test.session().pending).announced_run = Some(TURN_RUN);
        Server::handle_message(
            &mut test.server,
            other,
            queued(SECOND_PROMPT_ID, &sid, OTHER_QUEUED),
        );
        test.server
            .handle_message(queued(OWN_QUEUED_ID, &sid, OWN_QUEUED));
        test.server
            .handle_message(queued(OWN_COMPACT_ID, &sid, OWN_COMPACT));
        assert_eq!((inputs.prompts(), inputs.compactions()), (2, 1));

        test.server.handle_message(cancel_naming(&sid, named));
        events.send(turn_event(done(DoneReason::EndTurn))).unwrap();

        assert_eq!(stops.try_recv().is_ok(), named.is_none());
        assert_eq!(running.token().is_cancelled(), named.is_some());
        assert_eq!(
            prompt_answers(&test.frames, 3),
            [
                (PROMPT_ID, json!(CANCELLED)),
                (OWN_QUEUED_ID, json!(CANCELLED)),
                (OWN_COMPACT_ID, json!(CANCELLED))
            ]
        );
        assert_eq!(inputs.compactions(), 0);
        assert_eq!(inputs.prompts(), 1, "{OTHERS_WAIT}");
        assert_eq!(
            inputs.next_prompt().map(|input| input.message),
            Some(OTHER_QUEUED.to_owned())
        );
        assert!(
            other_frames
                .drain()
                .all(|frame| frame.message()["id"] != SECOND_PROMPT_ID),
            "{OTHERS_WAIT}"
        );
    }

    /// A cancel naming a run the session started on its own stops that run alone: the prompts
    /// its sender queued wait on for the next run. It guards a regression: a cancel naming a run
    /// withdrew nothing before, so only a lost check that a prompt started the run fails it.
    #[test]
    fn a_cancel_naming_a_run_nobody_prompted_withdraws_nothing() {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);
        let sid = test.sid.clone();
        let events = test.pumped();
        inputs.announce_removals(events);
        let cancels = Arc::clone(&test.session().headless().cancels);
        cancels.retire_below(TURN_RUN);
        let running = cancels.arm_as(TURN_RUN, true);
        locked(&test.session().pending).announced_run = Some(TURN_RUN);
        test.server
            .handle_message(queued(OWN_QUEUED_ID, &sid, OWN_QUEUED));
        assert_eq!(inputs.prompts(), 1);

        test.server
            .handle_message(cancel_naming(&sid, Some(TURN_RUN)));

        assert_eq!(
            next_answer(&test.frames)["result"]["_meta"]["caudra"]["cancel"],
            json!({"status": "cancelled", "runId": TURN_RUN})
        );
        assert!(running.token().is_cancelled());
        assert_eq!(inputs.prompts(), 1, "{AUTOMATIC_STOPS_ALONE}");
        assert_eq!(
            owed_request(&test.session().pending),
            Some(RequestId::Number(OWN_QUEUED_ID))
        );
    }

    /// A cancel naming the run a prompt started takes back only its sender's prompts, while
    /// the replacement another client sent for that run waits to run next.
    #[test]
    fn a_cancel_naming_the_run_leaves_another_clients_replacement() {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);
        let sid = test.sid.clone();
        let events = test.pumped();
        inputs.announce_removals(events.clone());
        let (other, other_frames) = test.connect();
        let joined = test.server.reach(other).unwrap().clone();
        test.session().outbound.join(&joined);
        let cancels = Arc::clone(&test.session().headless().cancels);
        cancels.retire_below(TURN_RUN);
        let _running = cancels.arm(TURN_RUN);
        test.server.handle_message(prompt(PROMPT_ID, &sid));
        inputs.started_turn(&test, &events, TURN_RUN);
        locked(&test.session().pending).announced_run = Some(TURN_RUN);
        test.server
            .handle_message(queued(OWN_QUEUED_ID, &sid, OWN_QUEUED));
        Server::handle_message(
            &mut test.server,
            other,
            delivered(SECOND_PROMPT_ID, &sid, OTHER_QUEUED, DELIVERY_INTERRUPT),
        );

        test.server
            .handle_message(cancel_naming(&sid, Some(TURN_RUN)));
        events.send(turn_event(done(DoneReason::EndTurn))).unwrap();

        assert_eq!(
            prompt_answers(&test.frames, 2),
            [
                (PROMPT_ID, json!(CANCELLED)),
                (OWN_QUEUED_ID, json!(CANCELLED))
            ]
        );
        assert_eq!(inputs.prompts(), 0);
        assert_eq!(
            inputs.next_prompt().map(|input| input.message),
            Some(OTHER_QUEUED.to_owned()),
            "{REPLACEMENT_RUNS}"
        );
        assert!(
            other_frames
                .drain()
                .all(|frame| frame.message()["id"] != SECOND_PROMPT_ID),
            "{REPLACEMENT_RUNS}"
        );
    }

    /// A boundary the session opened, as a rewind or a `/cd` another controller ran does,
    /// reaches every attached client once, naming where the session works when it moved, and
    /// the session's slot follows the move.
    #[test_case(Some(MOVED_TO); "moved")]
    #[test_case(None; "stayed")]
    fn a_boundary_another_controller_opened_reaches_every_client(moved: Option<&str>) {
        let mut test = TestServer::with_session();
        let worked_in = test.session().cwd.clone();
        let (other, other_frames) = test.connect();
        let joined = test.server.reach(other).unwrap().clone();
        test.session().outbound.join(&joined);
        let events = test.session().owner.events().clone();
        *test.session_mut().owner.first_events_mut() = Some(events.subscribe_envelopes());
        let server = test.server.events.clone();
        test.session_mut().event_pump(server, None).spawn();

        events.reset_with(
            events.snapshot().session_id,
            NEXT_RUN,
            0,
            moved.map(PathBuf::from),
            || {},
        );

        let boundary = test.awaited_message();
        let other_boundary = other_frames.recv_timeout(FRAME_TIMEOUT).unwrap().message();
        if moved.is_some() {
            test.settle_next();
        }
        for notice in [&boundary, &other_boundary] {
            assert_eq!(notice["method"], BOUNDARY_METHOD);
            assert_eq!(notice["params"].get("cwd").and_then(Value::as_str), moved);
        }
        assert_eq!(test.session().cwd, moved.map_or(worked_in, PathBuf::from));
    }

    /// A boundary answers the prompt whose run it ended, after its notice, and a prompt still
    /// waiting in the queue carries over to the session's next run.
    #[test_case(false; "waiting_prompt_carries_over")]
    #[test_case(true; "running_prompt_ends")]
    fn a_boundary_ends_only_the_prompt_whose_run_it_ended(running: bool) {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);
        let sid = test.sid.clone();
        let (events, hub) = test.pumped_hub();
        test.server.handle_message(prompt(PROMPT_ID, &sid));
        if running {
            inputs.started_turn(&test, &events, TURN_RUN);
        }

        hub.reset(hub.snapshot().session_id, NEXT_RUN, 0);

        while test.awaited_message()["method"] != BOUNDARY_METHOD {}
        if running {
            let ended = test.awaited_message();
            assert_eq!(ended["id"], PROMPT_ID);
            assert_eq!(ended["error"]["message"], SESSION_ENDED);
        }
        assert_eq!(
            locked(&test.session().pending).turns.prompts.len(),
            usize::from(!running)
        );
    }

    /// A client past a boundary hears the session's live updates again once it loaded it again,
    /// whether the pump read the boundary before the load or only after it began.
    #[test_case(false; "boundary_read_first")]
    #[test_case(true; "boundary_read_late")]
    fn a_client_hears_the_session_again_once_it_reloads_past_a_boundary(late: bool) {
        let mut test = TestServer::with_session();
        let mut stored = StoredSession::new(crate::test_support::SELECTED_SPEC, project_dir());
        stored.id = test.session().headless().session_id.id();
        stored.save(&state_dir()).unwrap();
        let events = test.session().owner.events().clone();
        *test.session_mut().owner.first_events_mut() = Some(events.subscribe_envelopes());
        let server = test.server.events.clone();
        let pump = test.session_mut().event_pump(server, None);
        events.reset(events.snapshot().session_id, NEXT_RUN, 0);
        let reload = |test: &mut TestServer| {
            test.server
                .handle_message(load(SECOND_PROMPT_ID, &test.sid));
            test.settle_next();
            while test.awaited_message()["id"] != SECOND_PROMPT_ID {}
        };
        if late {
            reload(&mut test);
            pump.spawn();
        } else {
            pump.spawn();
            assert_eq!(test.awaited_message()["method"], BOUNDARY_METHOD);
            reload(&mut test);
        }

        events
            .publish(run_event(
                NEXT_RUN,
                AgentEvent::TextDelta {
                    text: END_MARKER.into(),
                },
            ))
            .unwrap();

        let heard: Vec<Value> = iter::from_fn(|| Some(test.awaited_message()))
            .take_while(|frame| frame["params"]["update"]["content"]["text"] != END_MARKER)
            .collect();
        assert!(
            heard.iter().all(|frame| frame["method"] != BOUNDARY_METHOD),
            "{heard:#?}"
        );
    }

    /// A pump that starts after the session opened a boundary tells the client of it and drops
    /// what a run before it still sends, as a pump that heard it in order does.
    #[test]
    fn a_pump_started_after_a_boundary_tells_of_it_and_drops_the_retired_runs() {
        let mut test = TestServer::with_session();
        let mut stored = StoredSession::new(crate::test_support::SELECTED_SPEC, project_dir());
        stored.id = test.session().headless().session_id.id();
        stored.save(&state_dir()).unwrap();
        let events = test.session().owner.events().clone();
        *test.session_mut().owner.first_events_mut() = Some(events.subscribe_envelopes());
        events.reset(events.snapshot().session_id, NEXT_RUN, 0);
        let server = test.server.events.clone();
        test.session_mut().event_pump(server, None).spawn();

        assert_eq!(test.awaited_message()["method"], BOUNDARY_METHOD);
        test.server
            .handle_message(load(SECOND_PROMPT_ID, &test.sid));
        test.settle_next();
        while test.awaited_message()["id"] != SECOND_PROMPT_ID {}
        for (run, text) in [(TURN_RUN, RETIRED_TEXT), (NEXT_RUN, END_MARKER)] {
            events
                .publish(run_event(run, AgentEvent::TextDelta { text: text.into() }))
                .unwrap();
        }

        let heard: Vec<Value> = iter::from_fn(|| Some(test.awaited_message()))
            .take_while(|frame| frame["params"]["update"]["content"]["text"] != END_MARKER)
            .collect();
        assert!(
            heard
                .iter()
                .all(|frame| frame["params"]["update"]["content"]["text"] != RETIRED_TEXT),
            "{heard:#?}"
        );
    }

    fn queued(id: i64, sid: &SessionId, text: &str) -> Value {
        delivered(id, sid, text, DELIVERY_QUEUE)
    }

    fn delivered(id: i64, sid: &SessionId, text: &str, delivery: &str) -> Value {
        request(
            id,
            SESSION_PROMPT,
            json!({
                "sessionId": sid,
                "prompt": [{"type": "text", "text": text}],
                "_meta": {META_NAMESPACE: {META_DELIVERY: delivery}},
            }),
        )
    }

    #[test]
    fn a_cancel_request_drops_a_request_queued_behind_a_starting_session() {
        let mut test = TestServer::initialized();
        let sid = SessionId::from(UNKNOWN_SESSION);
        test.server
            .sessions
            .insert(sid.clone(), SessionSlot::starting());
        test.server.handle_message(prompt(PROMPT_ID, &sid));

        test.server.handle_message(cancel_request(PROMPT_ID));

        let refused = test.next_message();
        assert_eq!(refused["id"], PROMPT_ID);
        assert_eq!(
            error_of(&refused),
            (i32::from(ErrorCode::RequestCancelled), REQUEST_CANCELLED)
        );
        assert!(matches!(
            test.server.sessions.get(&sid),
            Some(SessionSlot::Starting { queued, .. }) if queued.is_empty()
        ));
    }

    fn answers(test: &TestServer, count: usize) -> Vec<Value> {
        (0..count).map(|_| test.awaited_message()).collect()
    }

    /// The steer as its own client is shown it once a turn takes it up,
    /// named by its prompt id, since that client waited for it to run.
    fn assert_steer_echo(frame: &Value) {
        assert_eq!(
            frame["params"]["update"]["sessionUpdate"],
            USER_MESSAGE_CHUNK
        );
        assert_eq!(frame["params"]["update"]["content"]["text"], STEER_TEXT);
        assert_eq!(
            frame["params"]["_meta"][META_NAMESPACE][META_PROMPT_ID],
            STEER_PROMPT_ID
        );
    }

    /// A steer joins the running turn, and both prompts are answered once,
    /// with the turn's stop reason, when that turn ends.
    #[test]
    fn a_steer_joins_the_running_turn_and_ends_with_it() {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);
        let sid = test.sid.clone();
        let events = test.pumped();
        test.server.handle_message(prompt(PROMPT_ID, &sid));
        assert!(inputs.started_turn(&test, &events, TURN_RUN).is_empty());

        test.server.handle_message(steer(SECOND_PROMPT_ID, &sid));

        assert_eq!(queue_changed(&test), [DELIVERY_STEER]);
        assert_eq!(inputs.prompts(), 0, "a steer starts no turn of its own");
        let (item, input) = inputs
            .next_steer()
            .expect("one steer waits at the boundary");
        assert_eq!(input.message, STEER_TEXT);
        events
            .send(turn_event(AgentEvent::QueueItemConsumed {
                id: item,
                message_id: input.message_id,
                text: input.message,
                images: Vec::new(),
                replaced: false,
            }))
            .unwrap();
        events
            .send(turn_event(done(DoneReason::MaxTokens)))
            .unwrap();

        let [echoed, emptied, prompted, steered] = answers(&test, 4).try_into().unwrap();
        assert_steer_echo(&echoed);
        assert_eq!(emptied["method"], QUEUE_CHANGED);
        assert_eq!(emptied["params"]["items"], json!([]));
        assert_eq!(prompted["id"], PROMPT_ID);
        assert_eq!(steered["id"], SECOND_PROMPT_ID);
        for answer in [&prompted, &steered] {
            assert_eq!(answer["result"]["stopReason"], MAX_TOKENS);
        }
        let steered = &steered["result"]["_meta"][META_NAMESPACE];
        assert_eq!(steered[META_PROMPT_ID], STEER_PROMPT_ID);
        assert_eq!(
            steered[META_STEERED_INTO],
            prompted["result"]["_meta"][META_NAMESPACE][META_PROMPT_ID]
        );
        assert_eq!(owed_request(&test.session().pending), None);
        assert!(test.frames.is_empty(), "{ANSWERED_ONCE}");
    }

    /// A steer the turn ended before taking waits in the queue, as the TUI's
    /// does, and the next run takes it as a turn of its own, which owes it
    /// the answer.
    #[test]
    fn a_steer_the_turn_never_took_starts_the_next_turn() {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);
        let sid = test.sid.clone();
        let events = test.pumped();
        test.server.handle_message(prompt(PROMPT_ID, &sid));
        inputs.started_turn(&test, &events, TURN_RUN);
        test.server.handle_message(steer(SECOND_PROMPT_ID, &sid));
        assert_eq!(queue_changed(&test), [DELIVERY_STEER]);

        events.send(turn_event(done(DoneReason::EndTurn))).unwrap();

        let [prompted] = answers(&test, 1).try_into().unwrap();
        assert_eq!(prompted["id"], PROMPT_ID);
        assert_eq!(
            owed_request(&test.session().pending),
            Some(RequestId::Number(SECOND_PROMPT_ID))
        );
        let [started, echoed, emptied] = inputs
            .started_turn(&test, &events, NEXT_RUN)
            .try_into()
            .unwrap();
        assert_turn_of(&started, &echoed);
        assert_steer_echo(&echoed);
        assert_eq!(emptied["method"], QUEUE_CHANGED);
        assert!(inputs.next_steer().is_none(), "the steer left the queue");
        events
            .send(run_event(NEXT_RUN, done(DoneReason::EndTurn)))
            .unwrap();
        let steered = test.awaited_message();
        assert_eq!(steered["id"], SECOND_PROMPT_ID);
        let steered = &steered["result"]["_meta"][META_NAMESPACE];
        assert_eq!(steered[META_PROMPT_ID], STEER_PROMPT_ID);
        assert!(steered.get(META_STEERED_INTO).is_none());
    }

    /// A second controller's steer racing the end of the turn is answered
    /// once, whichever the session sees first: the turn never took it, so the
    /// next run takes it as its own turn, as the TUI's would.
    #[test]
    fn a_steer_racing_the_end_of_the_turn_is_answered_once_by_the_next_turn() {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);
        let sid = test.sid.clone();
        let events = test.pumped();
        let (other, other_frames) = test.connect();
        let joined = test.server.reach(other).unwrap().clone();
        test.session().outbound.join(&joined);
        test.server.handle_message(prompt(PROMPT_ID, &sid));
        inputs.started_turn(&test, &events, TURN_RUN);

        let ending = thread::spawn({
            let events = events.clone();
            move || events.send(turn_event(done(DoneReason::EndTurn))).unwrap()
        });
        Server::handle_message(&mut test.server, other, steer(SECOND_PROMPT_ID, &sid));
        ending.join().unwrap();

        let prompted = next_answer(&test.frames);
        assert_eq!(prompted["id"], PROMPT_ID);
        assert_eq!(prompted["result"]["stopReason"], END_TURN);
        assert_eq!(
            owed_request(&test.session().pending),
            Some(RequestId::Number(SECOND_PROMPT_ID))
        );
        inputs.start_turn(&events, NEXT_RUN);
        events
            .send(run_event(NEXT_RUN, done(DoneReason::EndTurn)))
            .unwrap();
        let steered = next_answer(&other_frames);
        assert_eq!(steered["id"], SECOND_PROMPT_ID);
        assert!(
            steered["result"]["_meta"][META_NAMESPACE]
                .get(META_STEERED_INTO)
                .is_none()
        );
        assert_eq!(owed_request(&test.session().pending), None);
        for frames in [&test.frames, &other_frames] {
            assert!(
                frames
                    .drain()
                    .all(|frame| frame.message().get("id").is_none()),
                "{ANSWERED_ONCE}"
            );
        }
    }

    /// The next answer `frames` holds, past the notifications before it.
    fn next_answer(frames: &Receiver<Frame>) -> Value {
        loop {
            let message = frames
                .recv_timeout(FRAME_TIMEOUT)
                .expect("an answer within FRAME_TIMEOUT")
                .message();
            if message.get("id").is_some() {
                return message;
            }
        }
    }

    #[test]
    fn a_steer_with_no_turn_running_is_a_prompt() {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);
        let sid = test.sid.clone();

        test.server.handle_message(steer(PROMPT_ID, &sid));

        assert_eq!(inputs.next_prompt().unwrap().message, STEER_TEXT);
        assert_eq!(
            owed_request(&test.session().pending),
            Some(RequestId::Number(PROMPT_ID))
        );
    }

    #[test]
    fn cancel_reaches_only_the_named_session() {
        let mut test = TestServer::with_ask(crate::test_support::elicitation_ask());
        let other = test.add_session();

        test.server.handle_message(cancel(&other));

        assert!(
            locked(&test.session().pending)
                .asks
                .contains_key(&ANSWERED_ID)
        );
    }

    #[test]
    fn elicitation_response_forwards_the_native_reply() {
        let test = TestServer::with_ask(crate::test_support::elicitation_ask());
        let raw = json!({
            "id": ANSWERED_ID,
            "result": { "action": "accept", "content": { "q1": "axum" } },
        });

        test.server.handle_response(&raw);
        let forwarded = test.answers.try_recv().unwrap();
        assert_eq!(
            caudra_agent::types::QuestionReply::decode(&forwarded).answers,
            Some(vec![vec!["axum".to_owned()]])
        );
    }

    fn mcp_elicitor(test: &TestServer) -> McpElicitor {
        McpElicitor::new(
            McpElicitors {
                outbound: test.session().outbound.clone(),
                pending: Arc::clone(&test.session().pending),
                form: true,
                url: false,
            },
            test.sid.to_string(),
            Some(MCP_TOOL_CALL.into()),
            Arc::clone(&test.session().headless().answers),
            EventSender::new(flume::unbounded().0, 0),
        )
    }

    #[test_case(false; "acp_client")]
    #[test_case(true; "another_controller")]
    fn an_mcp_elicitation_round_trips_through_the_client(external: bool) {
        let test = TestServer::with_session();
        let elicitor = mcp_elicitor(&test);

        let (response, ()) = smol::block_on(smol::future::zip(
            elicitor.elicit(MCP_SERVER, mcp_form()),
            async {
                let sent = test.frames.recv_async().await.unwrap().message();
                assert_eq!(sent["method"], ELICITATION_METHOD);
                assert_eq!(sent["params"]["message"], MCP_MESSAGE);
                assert_eq!(sent["params"]["toolCallId"], MCP_TOOL_CALL);
                assert_eq!(
                    sent["params"]["requestedSchema"]["properties"][MCP_FIELD]["type"],
                    "string"
                );
                let result = json!({"action": "accept", "content": {MCP_FIELD: MCP_ANSWER}});
                if external {
                    let pending = locked(&test.session().pending);
                    let AskKind::Elicitation { request_id, .. } =
                        &pending.asks[&sent["id"].as_i64().unwrap()]
                    else {
                        panic!("an elicitation is pending");
                    };
                    assert!(
                        test.session()
                            .headless()
                            .answers
                            .answer(request_id, json!([[MCP_ANSWER]]).to_string())
                    );
                } else {
                    test.server
                        .handle_response(&json!({"id": sent["id"], "result": result}));
                }
            },
        ));

        assert_eq!(response.action, ElicitAction::Accept);
        assert_eq!(
            response.content,
            json!({MCP_FIELD: MCP_ANSWER}).as_object().cloned()
        );
        assert_eq!(response.answers, [(MCP_FIELD.into(), MCP_ANSWER.into())]);
        assert!(test.answers.try_recv().is_err(), "{ANSWER_CHANNEL_CLEAR}");
        if external {
            let withdrawn = test.frames.try_recv().unwrap().message();
            assert_eq!(withdrawn["method"], CANCEL_REQUEST_METHOD);
            assert!(test.frames.is_empty());
        }
    }

    #[test]
    fn a_withdrawn_mcp_elicitation_forgets_its_ask() {
        let test = TestServer::with_session();
        let elicitor = mcp_elicitor(&test);

        smol::block_on(smol::future::or(
            async {
                elicitor.elicit(MCP_SERVER, mcp_form()).await;
            },
            async {
                test.frames.recv_async().await.unwrap();
            },
        ));

        assert!(locked(&test.session().pending).asks.is_empty());
    }

    #[test_case(prompt(PROMPT_ID, &SessionId::from(UNKNOWN_SESSION)) ; "prompt")]
    #[test_case(request(PROMPT_ID, SESSION_SET_MODE, json!({"sessionId": UNKNOWN_SESSION, "modeId": methods::MODE_PLAN})) ; "set_mode")]
    #[test_case(request(PROMPT_ID, SESSION_SET_CONFIG_OPTION, json!({"sessionId": UNKNOWN_SESSION, "configId": methods::MODEL_CONFIG_ID, "value": "x"})) ; "set_config_option")]
    fn a_request_for_an_unknown_session_is_resource_not_found(message: Value) {
        let mut test = TestServer::with_session();
        test.server.handle_message(message);
        let answer = test.next_message();
        let (code, text) = error_of(&answer);
        assert_eq!(code, i32::from(ErrorCode::ResourceNotFound));
        assert!(text.starts_with(UNKNOWN_SESSION));
    }

    #[test]
    fn a_prompt_is_registered_before_the_agent_sees_it() {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);

        test.server.handle_message(prompt(PROMPT_ID, &test.sid));

        assert_eq!(inputs.next_prompt().unwrap().message, PROMPT_TEXT);
        assert_eq!(
            owed_request(&test.session().pending),
            Some(RequestId::Number(PROMPT_ID))
        );
        assert!(test.frames.is_empty(), "the turn answers the prompt");
    }

    #[test]
    fn a_second_prompt_is_refused_while_the_first_is_owed() {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);
        let sid = test.sid.clone();

        test.server.handle_message(prompt(PROMPT_ID, &sid));
        test.server.handle_message(prompt(SECOND_PROMPT_ID, &sid));

        let refused = test.next_message();
        assert_eq!(refused["id"], SECOND_PROMPT_ID);
        assert_eq!(
            error_of(&refused),
            (i32::from(ErrorCode::InvalidRequest), PROMPT_ACTIVE)
        );
        assert_eq!(inputs.prompts(), 1);
        assert_eq!(
            owed_request(&test.session().pending),
            Some(RequestId::Number(PROMPT_ID))
        );
    }

    #[test]
    fn a_prompt_with_nothing_to_send_is_refused_and_not_left_owed() {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);

        test.server.handle_message(request(
            PROMPT_ID,
            SESSION_PROMPT,
            json!({"sessionId": test.sid, "prompt": [{"type": "text", "text": BLANK_TEXT}]}),
        ));

        assert_eq!(
            error_of(&test.awaited_message()),
            (i32::from(ErrorCode::InvalidRequest), EMPTY_PROMPT_ERR)
        );
        assert_eq!(inputs.prompts(), 0);
        assert_eq!(owed_request(&test.session().pending), None);
    }

    #[test]
    fn a_prompt_the_agent_cannot_take_is_not_left_owed() {
        let mut test = TestServer::with_session();
        test.server.handle_message(prompt(PROMPT_ID, &test.sid));
        assert_eq!(error_of(&test.awaited_message()).1, SESSION_ENDED);
        assert_eq!(owed_request(&test.session().pending), None);
    }

    #[test_case(request(PROMPT_ID, SESSION_NEW, json!({"cwd": project_dir(), "mcpServers": []})) ; "new")]
    #[test_case(load(PROMPT_ID, &SessionId::from(UNKNOWN_SESSION)) ; "load")]
    #[test_case(prompt(PROMPT_ID, &SessionId::from(UNKNOWN_SESSION)) ; "prompt")]
    fn session_methods_wait_for_initialize(message: Value) {
        let mut test = TestServer::initialized();
        *test.server.client() = None;
        test.server.handle_message(message);
        assert_eq!(
            error_of(&test.next_message()),
            (i32::from(ErrorCode::InvalidRequest), INITIALIZE_FIRST)
        );
        assert!(test.server.sessions.is_empty());
    }

    #[test_case(json!({"protocolVersion": "one"}) => Some(i64::from(i32::from(ErrorCode::InvalidParams))) ; "malformed")]
    #[test_case(json!({"protocolVersion": 1}) => None ; "well_formed")]
    fn initialize_checks_its_params(params: Value) -> Option<i64> {
        let mut test = TestServer::initialized();
        *test.server.client() = None;
        test.server
            .handle_message(request(PROMPT_ID, INITIALIZE, params));
        let answer = test.next_message();
        assert_eq!(answer["error"].is_null(), test.server.client().is_some());
        answer["error"]["code"].as_i64()
    }

    #[test]
    fn requests_for_a_starting_session_wait_and_then_see_how_it_ended() {
        let mut test = TestServer::initialized();
        let sid = SessionId::from(UNKNOWN_SESSION);
        test.server
            .sessions
            .insert(sid.clone(), SessionSlot::starting());

        test.server.handle_message(prompt(SECOND_PROMPT_ID, &sid));
        assert!(test.frames.is_empty(), "the prompt waits for the start");

        test.server.settle_start(StartOutcome {
            caller: caller(PROMPT_ID),
            session: sid,
            result: Err(AcpError::internal_error()),
            failure: None,
        });

        assert_eq!(test.next_message()["id"], PROMPT_ID);
        let queued = test.next_message();
        assert_eq!(queued["id"], SECOND_PROMPT_ID);
        assert_eq!(error_of(&queued).0, i32::from(ErrorCode::ResourceNotFound));
    }

    #[test_case(true; "negotiated")]
    #[test_case(false; "legacy")]
    fn structured_session_load_restores_saved_outputs(enabled: bool) {
        let mut test = TestServer::with_session();
        test.server.handle_message(request(PROMPT_ID, INITIALIZE, json!({
            "protocolVersion": 1, "clientCapabilities": {"_meta": {structured::CAPABILITY: u8::from(enabled)}}
        })));
        assert!(test.next_message()["error"].is_null());
        let mut stored = StoredSession::new(crate::test_support::SELECTED_SPEC, project_dir());
        stored.id = test.session().headless().session_id.id();
        let mut messages = Vec::new();
        let mut expected = HashMap::new();
        for output in structured::tests::outputs() {
            let id = structured::tests::variant(&output);
            messages.push(Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: id.into(),
                    name: "file_read".into(),
                    input: json!({"filePath": "src/main.rs"}),
                    thought_signature: None,
                }],
                ..Default::default()
            });
            messages.push(Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: id.into(),
                    content: PROMPT_TEXT.into(),
                    is_error: false,
                    output_ref: None,
                }],
                ..Default::default()
            });
            expected.insert(id, serde_json::to_value(&output).unwrap());
            stored.insert_tool_output(id.into(), output);
        }
        stored.replace_messages(history_items(&messages));
        stored.save(&state_dir()).unwrap();
        test.server
            .handle_message(load(SECOND_PROMPT_ID, &test.sid));
        test.settle_next();
        let mut restored = 0;
        loop {
            let frame = test.next_message();
            if frame["id"] == SECOND_PROMPT_ID {
                assert!(frame["error"].is_null(), "{frame}");
                break;
            }
            let update = &frame["params"]["update"];
            if update["status"] == "completed" {
                let id = update["toolCallId"].as_str().unwrap();
                assert_eq!(
                    update.pointer("/_meta/caudra/output"),
                    enabled.then(|| &expected[id])
                );
                assert_eq!(update.pointer("/_meta/caudra/card").is_some(), enabled);
                restored += 1;
            }
        }
        assert_eq!(restored, expected.len());
    }

    #[test_case(true; "live_cache")]
    #[test_case(false; "saved_output")]
    fn structured_output_request_pages_the_snapshot(cached: bool) {
        let mut test = TestServer::with_session();
        test.server.handle_message(request(
            PROMPT_ID,
            INITIALIZE,
            json!({
                "protocolVersion": 1, "clientCapabilities": {"_meta": {structured::CAPABILITY: 1}}
            }),
        ));
        assert!(test.next_message()["error"].is_null());
        let output = ToolOutput::Plain(STRUCTURED_TEXT.repeat(structured::INLINE_BYTES).into());
        let (stub, text) = structured::bounded(&output).unwrap();
        let text = text.unwrap();
        if cached {
            test.session()
                .outbound
                .keep_output(STRUCTURED_CALL, Arc::clone(&text));
        } else {
            let mut stored = StoredSession::new(crate::test_support::SELECTED_SPEC, project_dir());
            stored.id = test.session().headless().session_id.id();
            stored.insert_tool_output(STRUCTURED_CALL.into(), output);
            stored.save(&state_dir()).unwrap();
        }
        let mut params = json!({"sessionId": test.sid, "toolCallId": STRUCTURED_CALL,
            "handle": stub["handle"], "offset": 0, "limit": structured::PAGE_BYTES - 1});
        let mut restored = String::new();
        loop {
            test.server.handle_message(request(
                SECOND_PROMPT_ID,
                structured::OUTPUT_METHOD,
                params.clone(),
            ));
            let frame = test.frames.recv_timeout(FRAME_TIMEOUT).unwrap().message();
            assert!(frame["error"].is_null(), "{frame}");
            let page = &frame["result"];
            assert_eq!(page["handle"], stub["handle"]);
            assert_eq!(page["offset"], params["offset"]);
            let part = page["text"].as_str().unwrap();
            assert!(part.len() < structured::PAGE_BYTES);
            restored.push_str(part);
            if page["nextOffset"].is_null() {
                break;
            }
            params["offset"] = page["nextOffset"].clone();
        }
        assert_eq!(restored, text.as_ref());
        let kept = serde_json::from_value(params.clone()).unwrap();
        assert_eq!(
            test.session().outbound.output(&kept).as_deref(),
            Some(text.as_ref()),
            "pages after the first read the session's cache"
        );
        for (field, value) in [
            ("handle", json!("stale")),
            ("offset", json!(text.len() + 1)),
            ("limit", json!(structured::PAGE_BYTES + 1)),
        ] {
            let mut invalid = params.clone();
            invalid[field] = value;
            test.server.handle_message(request(
                SECOND_PROMPT_ID,
                structured::OUTPUT_METHOD,
                invalid,
            ));
            let frame = test.frames.recv_timeout(FRAME_TIMEOUT).unwrap().message();
            assert_eq!(error_of(&frame).0, i32::from(ErrorCode::InvalidParams));
        }
    }

    #[test_case((); "not_negotiated")]
    fn structured_output_request_requires_capability(_: ()) {
        let mut test = TestServer::initialized();
        test.server
            .handle_message(request(PROMPT_ID, structured::OUTPUT_METHOD, json!({})));
        assert_eq!(error_of(&test.next_message()).1, structured::REQUIRED);
    }

    #[test]
    fn loading_a_live_session_replays_it_without_a_second_agent() {
        let mut test = TestServer::with_session();
        let mut stored: Session<HistoryItem, TokenUsage, ToolOutput> =
            Session::new(crate::test_support::SELECTED_SPEC, project_dir());
        stored.id = test.session().headless().session_id.id();
        stored.replace_messages(history_items(&[Message::user(PROMPT_TEXT.into())]));
        stored.save(&state_dir()).unwrap();
        let sid = test.sid.clone();

        for id in [PROMPT_ID, SECOND_PROMPT_ID] {
            test.server.handle_message(load(id, &sid));
            test.settle_next();
            let replayed = test.next_message();
            assert_eq!(replayed["params"]["sessionId"], sid.0.as_ref());
            assert_eq!(replayed["params"]["update"]["content"]["text"], PROMPT_TEXT);
            let loaded = test.next_message();
            assert_eq!(loaded["id"], id);
            assert_eq!(
                loaded["result"]["modes"]["currentModeId"],
                methods::MODE_BUILD
            );
            let commands = test.next_message();
            assert_eq!(
                commands["params"]["update"]["sessionUpdate"],
                AVAILABLE_COMMANDS_UPDATE
            );
        }
        assert_eq!(test.server.sessions.len(), 1);
    }

    #[test]
    fn an_active_reload_does_not_hold_the_dispatcher_or_the_audience() {
        let mut test = TestServer::with_session();
        let mut stored = StoredSession::new(crate::test_support::SELECTED_SPEC, project_dir());
        stored.id = test.session().headless().session_id.id();
        stored.replace_messages(history_items(&[Message::user(PROMPT_TEXT.into())]));
        stored.save(&state_dir()).unwrap();
        let held = HeldStarts::hold(Arc::get_mut(&mut test.server.params).unwrap(), |_, step| {
            step == StartStep::ReadingHistory
        });
        let sid = test.sid.clone();
        let (dispatched, returned) = flume::bounded(1);
        thread::spawn(move || {
            test.server.handle_message(load(PROMPT_ID, &sid));
            let _ = dispatched.send(test);
        });
        let read = held.next();
        let mut test = returned
            .recv_timeout(FRAME_TIMEOUT)
            .expect("active replay leaves the dispatcher free");
        let outbound = test.session().outbound.clone();
        let (sent, sending) = flume::bounded(1);
        thread::spawn(move || {
            outbound.notify_ext(END_MARKER, json!({}));
            let _ = sent.send(());
        });
        if let Err(error) = sending.recv_timeout(FRAME_TIMEOUT) {
            drop(read);
            panic!("the audience stays unlocked while storage is read: {error}");
        }
        let other = test.add_session();
        let (cancelled, cancellation) = flume::bounded(1);
        test.session_mut().headless_mut().cancel_tx = cancelled;
        test.server.handle_message(cancel(&test.sid));
        cancellation.recv_timeout(FRAME_TIMEOUT).unwrap();
        let (connected, frames) = test.connect();
        test.server.server.handle_message(
            connected,
            request(
                SECOND_PROMPT_ID,
                SESSION_RESUME,
                json!({"sessionId": other, "cwd": project_dir(), "mcpServers": []}),
            ),
        );
        assert!(
            frames
                .try_iter()
                .any(|frame| frame.message()["id"] == SECOND_PROMPT_ID)
        );
        drop(read);
        test.settle_next();
    }

    #[test]
    fn an_active_reload_reads_while_an_unrelated_writer_holds_the_database() {
        let mut test = TestServer::with_session();
        let held = HeldStarts::hold(Arc::get_mut(&mut test.server.params).unwrap(), |_, step| {
            step == StartStep::RecordedOpen
        });
        let id = test.session().headless().session_id.id();
        store_history(id);
        let mut writer = Connection::open(state_dir().path().join(SESSIONS_DB_FILE)).unwrap();
        let writing = writer
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        test.server.handle_message(load(PROMPT_ID, &test.sid));
        test.settle_next();
        let carried = through_answer(&test.frames, PROMPT_ID);
        assert!(
            carried.last().unwrap().get("result").is_some(),
            "{carried:?}"
        );
        let (cancelled, cancellation) = flume::bounded(1);
        test.session_mut().headless_mut().cancel_tx = cancelled;
        test.server.handle_message(cancel(&test.sid));
        cancellation.recv_timeout(FRAME_TIMEOUT).unwrap();
        let other = test.add_session();
        let (connected, frames) = test.connect();
        test.server.server.handle_message(
            connected,
            request(
                SECOND_PROMPT_ID,
                SESSION_RESUME,
                json!({"sessionId":other,"cwd":project_dir()}),
            ),
        );
        assert!(
            frames
                .drain()
                .any(|frame| frame.message()["id"] == SECOND_PROMPT_ID)
        );
        drop(writing);
        let recorded = held.next();
        let facts = SessionDatabase::open(&state_dir())
            .unwrap()
            .session_facts(None)
            .unwrap();
        assert!(
            facts
                .iter()
                .find(|fact| fact.id == id)
                .unwrap()
                .last_opened_at
                .is_some()
        );
        drop(recorded);
    }

    #[test_case(false ; "one_reload")]
    #[test_case(true ; "two_reloads")]
    fn cancelling_a_prompt_queued_behind_replay_preserves_response_order(second_reload: bool) {
        let mut test = TestServer::with_session();
        store_history(test.session().headless().session_id.id());
        let inputs = agent_inputs(&mut test);
        let held = HeldStarts::hold(Arc::get_mut(&mut test.server.params).unwrap(), |_, step| {
            step == StartStep::ReadingHistory
        });
        test.server.handle_message(load(PROMPT_ID, &test.sid));
        let reading = held.next();
        if second_reload {
            test.server.handle_message(load(REFUSED_ID, &test.sid));
        }
        test.server
            .handle_message(prompt(SECOND_PROMPT_ID, &test.sid));
        let cancel = json!({"jsonrpc":"2.0","method":CANCEL_REQUEST_METHOD,"params":{"requestId":SECOND_PROMPT_ID}});
        test.server.handle_message(cancel.clone());
        test.server.handle_message(cancel);
        assert!(test.frames.is_empty());
        drop(reading);
        test.settle_next();
        if second_reload {
            drop(held.next());
            test.settle_next();
        }
        assert_eq!(
            inputs.prompts(),
            0,
            "a cancelled queued prompt must never run"
        );
        let mut expected = vec![(PROMPT_ID, Value::Null)];
        if second_reload {
            expected.push((REFUSED_ID, Value::Null));
        }
        expected.push((SECOND_PROMPT_ID, json!(ErrorCode::RequestCancelled)));
        assert_eq!(answered(&test.frames), expected);
    }

    #[test_case(true ; "successful_read")]
    #[test_case(false ; "failed_read")]
    fn an_attached_reload_holds_streamed_text_until_replay_settles(stored: bool) {
        let mut test = TestServer::with_session();
        if stored {
            store_history(test.session().headless().session_id.id());
        }
        test.session()
            .outbound
            .keep_runs(test.session().headless().saved_run.clone());
        let held = HeldStarts::hold(Arc::get_mut(&mut test.server.params).unwrap(), |_, step| {
            step == StartStep::ReadingHistory
        });
        test.server.handle_message(load(PROMPT_ID, &test.sid));
        let reading = held.next();
        test.session().outbound.run_update(
            &test.sid,
            Some(TURN_RUN),
            crate::translate::user_text(STEER_TEXT, STEER_PROMPT_ID),
            None,
            None,
        );
        assert!(
            test.frames.is_empty(),
            "live text must wait behind this member's replay boundary"
        );
        drop(reading);
        test.settle_next();
        let carried: Vec<_> = test.frames.drain().map(|frame| frame.message()).collect();
        assert_eq!(
            carried
                .iter()
                .filter(|frame| frame["params"]["update"]["content"]["text"] == STEER_TEXT)
                .count(),
            1,
            "{carried:?}"
        );
        test.session().outbound.run_update(
            &test.sid,
            Some(TURN_RUN),
            crate::translate::user_text(PROMPT_TEXT, STEER_PROMPT_ID),
            None,
            None,
        );
        assert_eq!(
            test.next_message()["params"]["update"]["content"]["text"],
            PROMPT_TEXT
        );
    }

    #[test]
    fn queued_reloads_each_hold_their_own_stream_boundary() {
        let mut test = TestServer::with_session();
        store_history(test.session().headless().session_id.id());
        test.session()
            .outbound
            .keep_runs(test.session().headless().saved_run.clone());
        let held = HeldStarts::hold(Arc::get_mut(&mut test.server.params).unwrap(), |_, step| {
            step == StartStep::ReadingHistory
        });
        test.server.handle_message(load(PROMPT_ID, &test.sid));
        let first = held.next();
        test.server
            .handle_message(load(SECOND_PROMPT_ID, &test.sid));
        test.session().outbound.run_update(
            &test.sid,
            Some(TURN_RUN),
            crate::translate::user_text(STEER_TEXT, STEER_PROMPT_ID),
            None,
            None,
        );
        assert!(test.frames.is_empty());
        drop(first);
        test.settle_next();
        let second = held.next();
        let first: Vec<_> = test.frames.drain().map(|frame| frame.message()).collect();
        assert_eq!(
            first
                .iter()
                .filter(|frame| frame["params"]["update"]["content"]["text"] == STEER_TEXT)
                .count(),
            1
        );
        test.session().outbound.run_update(
            &test.sid,
            Some(TURN_RUN),
            crate::translate::user_text(END_MARKER, STEER_PROMPT_ID),
            None,
            None,
        );
        assert!(test.frames.is_empty());
        drop(second);
        test.settle_next();
        let second: Vec<_> = test.frames.drain().map(|frame| frame.message()).collect();
        for text in [STEER_TEXT, END_MARKER] {
            assert_eq!(
                second
                    .iter()
                    .filter(|frame| frame["params"]["update"]["content"]["text"] == text)
                    .count(),
                1,
                "{second:?}"
            );
        }
    }

    #[test]
    fn a_structured_tail_load_limits_the_unsaved_part_of_an_active_turn() {
        let mut test = TestServer::with_session();
        store_history(test.session().headless().session_id.id());
        let saved = test.session().headless().saved_run.clone();
        test.session().outbound.keep_runs(saved.clone());
        let large = "x".repeat(TAIL_MAX_BYTES);
        for text in [large.as_str(), STEER_TEXT] {
            test.session().outbound.run_update(
                &test.sid,
                Some(TURN_RUN),
                crate::translate::user_text(text, STEER_PROMPT_ID),
                None,
                None,
            );
        }
        let (id, frames) = test.connect();
        let connection = test.server.connections.get_mut(&id).unwrap();
        connection.client.as_mut().unwrap().structured = true;
        connection.outbound.structured(true);
        let mut request = load(PROMPT_ID, &test.sid);
        request["params"]["_meta"] = json!({META_NAMESPACE: {META_TRANSCRIPT: {"tail": true}}});
        test.server.server.handle_message(id, request);
        test.settle_next();
        let replay = through_answer(&frames, PROMPT_ID);
        assert!(
            replay.last().unwrap()["result"]["_meta"][META_NAMESPACE][META_TRANSCRIPT].is_object()
        );
        assert!(replay.iter().any(|frame| frame["method"] == UNSHOWN_METHOD));
        let texts: Vec<_> = replay
            .iter()
            .filter_map(|frame| frame["params"]["update"]["content"]["text"].as_str())
            .collect();
        assert!(texts.contains(&STEER_TEXT));
        assert!(!texts.contains(&large.as_str()));
        saved.begin().stored(TURN_RUN);
        assert!(
            frames
                .drain()
                .any(|frame| frame.message()["method"] == BOUNDARY_METHOD)
        );
    }

    #[test]
    fn an_active_reload_reconciles_a_run_saved_during_its_read() {
        let mut test = TestServer::with_session();
        let id = test.session().headless().session_id.id();
        store_history(id);
        let saved = test.session().headless().saved_run.clone();
        test.session().outbound.keep_runs(saved.clone());
        let reads = AtomicUsize::new(0);
        let held = HeldStarts::hold(
            Arc::get_mut(&mut test.server.params).unwrap(),
            move |_, step| {
                step == StartStep::ReadingHistory && reads.fetch_add(1, Ordering::SeqCst) == 0
            },
        );
        let (connection, frames) = test.connect();
        test.server
            .server
            .handle_message(connection, load(PROMPT_ID, &test.sid));
        let reading = held.next();
        test.session().outbound.run_update(
            &test.sid,
            Some(TURN_RUN),
            crate::translate::user_text(STEER_TEXT, STEER_PROMPT_ID),
            None,
            None,
        );
        let (done, saved_rx) = flume::bounded(1);
        thread::spawn(move || {
            let storing = saved.begin();
            let mut stored: StoredSession = SessionDatabase::open_read_only(&state_dir())
                .unwrap()
                .load(id)
                .unwrap();
            stored.replace_messages(history_items(&[
                Message::user(PROMPT_TEXT.into()),
                Message::user(STEER_TEXT.into()),
            ]));
            stored.save(&state_dir()).unwrap();
            storing.stored(TURN_RUN);
            done.send(()).unwrap();
        });
        saved_rx.recv_timeout(FRAME_TIMEOUT).unwrap();
        drop(reading);
        test.settle_next();
        let carried = through_answer(&frames, PROMPT_ID);
        assert_eq!(
            carried
                .iter()
                .filter(|frame| frame["params"]["update"]["content"]["text"] == STEER_TEXT)
                .count(),
            1,
            "{carried:?}"
        );
        assert_eq!(held.reads(), 2);
    }

    #[test_case(true ; "connection_closed")]
    #[test_case(false ; "session_ended")]
    fn an_active_reload_drops_a_stale_completion(disconnect: bool) {
        let mut test = TestServer::with_session();
        test.server.hosting = Hosting::Shared { budget: usize::MAX };
        store_history(test.session().headless().session_id.id());
        let held = HeldStarts::hold(Arc::get_mut(&mut test.server.params).unwrap(), |_, step| {
            step == StartStep::ReadingHistory
        });
        let (connection, frames) = test.connect();
        test.server
            .server
            .handle_message(connection, load(PROMPT_ID, &test.sid));
        let reading = held.next();
        let outbound = test.session().outbound.clone();
        let ended = if disconnect {
            assert!(
                test.server
                    .handle_incoming(Incoming::Disconnected(connection))
                    .is_continue()
            );
            None
        } else {
            test.server.sessions.remove(&test.sid)
        };
        drop(reading);
        test.settle_next();
        assert!(!outbound.attached(connection));
        let carried: Vec<_> = frames.drain().map(|frame| frame.message()).collect();
        if disconnect {
            assert!(carried.is_empty());
        } else {
            assert_eq!(carried.len(), 1);
            assert_eq!(carried[0]["error"]["message"], REQUEST_CANCELLED);
        }
        drop(ended);
    }

    const CLOSE_ID: i64 = 21;
    const OUTSIDE: &str = "/outside";
    const RELATIVE: &str = "relative/dir";

    fn close(id: i64, method: &str, sid: &SessionId) -> Value {
        request(id, method, json!({"sessionId": sid}))
    }

    fn store_history(sid: CaudraSessionId) {
        store_prompt(sid, PROMPT_TEXT);
    }

    fn store_prompt(sid: CaudraSessionId, text: &str) {
        store_messages(sid, &[Message::user(text.into())]);
    }

    fn store_messages(sid: CaudraSessionId, messages: &[Message]) {
        let mut stored: Session<HistoryItem, TokenUsage, ToolOutput> =
            Session::new(crate::test_support::SELECTED_SPEC, project_dir());
        stored.id = sid;
        stored.replace_messages(history_items(messages));
        stored.save(&state_dir()).unwrap();
    }

    /// What `frames` carried up to and with the answer to `id`.
    fn through_answer(frames: &Receiver<Frame>, id: i64) -> Vec<Value> {
        let mut carried = Vec::new();
        while carried
            .last()
            .is_none_or(|message: &Value| message["id"] != id)
        {
            let frame = frames
                .recv_timeout(FRAME_TIMEOUT)
                .expect("answered within FRAME_TIMEOUT");
            carried.push(frame.message());
        }
        carried
    }

    #[test]
    fn closing_answers_the_owed_prompt_then_forgets_the_session() {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();
        owe(&test.session().pending, PROMPT_ID);

        test.server
            .handle_message(close(CLOSE_ID, SESSION_CLOSE, &sid));
        test.server.handle_message(prompt(SECOND_PROMPT_ID, &sid));
        test.settle_next();

        let cancelled = test.next_message();
        assert_eq!(cancelled["id"], PROMPT_ID);
        assert_eq!(cancelled["result"]["stopReason"], CANCELLED);
        let closed = test.next_message();
        assert_eq!(closed["id"], CLOSE_ID);
        assert!(closed["error"].is_null());
        let refused = test.next_message();
        assert_eq!(refused["id"], SECOND_PROMPT_ID);
        assert_eq!(error_of(&refused).0, i32::from(ErrorCode::ResourceNotFound));
        assert!(test.server.sessions.is_empty());
    }

    #[test_case(SESSION_CLOSE ; "close")]
    #[test_case(SESSION_DELETE ; "delete")]
    fn closing_an_unknown_session_is_resource_not_found(method: &str) {
        let mut test = TestServer::initialized();
        let sid = SessionId::from(SessionRef::generate().to_string());

        test.server.handle_message(close(CLOSE_ID, method, &sid));
        if method == SESSION_DELETE {
            test.settle_next();
        }

        let refused = test.next_message();
        assert_eq!(error_of(&refused).0, i32::from(ErrorCode::ResourceNotFound));
        assert!(test.server.sessions.is_empty());
    }

    #[test_case(true ; "live_session")]
    #[test_case(false ; "stored_session")]
    fn deleting_removes_the_stored_session(live: bool) {
        let mut test = TestServer::initialized();
        let sid = if live {
            test.add_session()
        } else {
            SessionId::from(SessionRef::generate().to_string())
        };
        let id = sid.0.parse::<SessionRef>().unwrap().id();
        store_history(id);

        test.server
            .handle_message(close(CLOSE_ID, SESSION_DELETE, &sid));
        test.settle_next();

        let deleted = test.next_message();
        assert_eq!(deleted["id"], CLOSE_ID);
        assert!(deleted["error"].is_null(), "{deleted}");
        assert!(test.server.sessions.is_empty());
        assert!(caudra_agent::open_stored_session(id, &state_dir()).is_err());
    }

    /// A session closing here holds its lease until its close settles, so
    /// it is listed until then: where it ran, or nowhere for a stored one
    /// being deleted, which never opened here.
    #[test_case(true ; "live_session")]
    #[test_case(false ; "stored_session")]
    fn a_closing_session_is_listed_until_its_close_settles(live: bool) {
        let mut test = TestServer::initialized();
        let sid = if live {
            test.add_session()
        } else {
            SessionId::from(SessionRef::generate().to_string())
        };
        if let Some(SessionSlot::Active(state)) = test.server.sessions.get_mut(&sid) {
            state.cwd = PathBuf::from(project_dir());
        }
        let id = sid.0.parse::<SessionRef>().unwrap().id();
        store_history(id);

        test.server
            .handle_message(close(CLOSE_ID, SESSION_DELETE, &sid));
        let closing = test.server.open_sessions();
        test.settle_next();

        let listed = OpenSession {
            id,
            cwd: live.then(|| PathBuf::from(project_dir())),
        };
        assert_eq!(closing, [listed]);
        assert!(test.server.open_sessions().is_empty());
    }

    /// A session the server runs is closed or deleted only by a connection
    /// attached to it; to any other it is as unknown as one nobody runs.
    #[test_case(SESSION_CLOSE ; "close")]
    #[test_case(SESSION_DELETE ; "delete")]
    fn a_connection_not_attached_closes_no_running_session(method: &str) {
        let mut test = TestServer::with_session();
        let (stranger, frames) = test.connect();

        Server::handle_message(
            &mut test.server,
            stranger,
            close(CLOSE_ID, method, &test.sid),
        );

        let errors: Vec<Value> = frames
            .drain()
            .map(|frame| frame.message()["error"].clone())
            .collect();
        assert_eq!(
            errors,
            [serde_json::to_value(unknown_session(&test.sid)).unwrap()]
        );
        assert!(matches!(
            test.server.sessions.get(&test.sid),
            Some(SessionSlot::Active(_))
        ));
    }

    /// The prompt is echoed only where another connection could see it.
    #[test_case(false ; "alone")]
    #[test_case(true ; "beside_another_connection")]
    fn a_prompt_no_other_connection_could_see_is_not_echoed(beside: bool) {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);
        let other = beside.then(|| {
            let (other, frames) = test.connect();
            let connection = test.server.reach(other).unwrap().clone();
            test.session().outbound.join(&connection);
            frames
        });
        let events = test.pumped();

        test.server.handle_message(prompt(PROMPT_ID, &test.sid));

        assert!(inputs.started_turn(&test, &events, TURN_RUN).is_empty());
        let echoed = other.map(|frames| {
            frames.drain().any(|frame| {
                let update = &frame.message()["params"]["update"];
                update["sessionUpdate"] == USER_MESSAGE_CHUNK
                    && update["content"]["text"] == PROMPT_TEXT
            })
        });
        assert_eq!(echoed, beside.then_some(true));
    }

    #[test]
    fn resuming_a_live_session_reports_it_without_replay() {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();
        store_history(test.session().headless().session_id.id());

        test.server.handle_message(request(
            PROMPT_ID,
            SESSION_RESUME,
            json!({"sessionId": sid, "cwd": project_dir()}),
        ));

        let resumed = test.next_message();
        assert_eq!(resumed["id"], PROMPT_ID);
        assert_eq!(
            resumed["result"]["modes"]["currentModeId"],
            methods::MODE_BUILD
        );
        let commands = test.next_message();
        assert_eq!(
            commands["params"]["update"]["sessionUpdate"],
            AVAILABLE_COMMANDS_UPDATE
        );
        assert!(test.frames.is_empty(), "resume replays nothing");
        assert_eq!(test.server.sessions.len(), 1);
    }

    fn interrupted_in(test: &TestServer, id: i64) -> Value {
        test.frames
            .drain()
            .map(|frame| frame.message())
            .find(|message| message["id"] == id)
            .expect("an answer")["result"]["_meta"][META_NAMESPACE][META_INTERRUPTED]
            .clone()
    }

    /// A resume that asks to leave what was cut off answers without it, so
    /// the next load is the one told; one that does not ask is told itself.
    #[test_case(true ; "leaves_it_for_the_next_load")]
    #[test_case(false ; "is_told_itself")]
    fn a_resume_can_leave_the_interrupted_notice_for_the_next_load(leaves: bool) {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();
        store_history(test.session().headless().session_id.id());
        let notice = InterruptedNotice {
            main: true,
            tasks: vec![INTERRUPTED_TASK.to_owned()],
            resumed: true,
        };
        test.session_mut().headless_mut().interrupted = HeldNotice::new(notice.clone());
        let told = serde_json::to_value(&notice).unwrap();

        test.server.handle_message(request(
            PROMPT_ID,
            SESSION_RESUME,
            json!({
                "sessionId": sid,
                "cwd": project_dir(),
                "_meta": { META_NAMESPACE: { META_LEAVE_INTERRUPTED: leaves } },
            }),
        ));
        let resumed = interrupted_in(&test, PROMPT_ID);
        test.server.handle_message(load(SECOND_PROMPT_ID, &sid));
        test.settle_next();
        let loaded = interrupted_in(&test, SECOND_PROMPT_ID);

        let (expected_resumed, expected_loaded) = match leaves {
            true => (Value::Null, told),
            false => (told, Value::Null),
        };
        assert_eq!(resumed, expected_resumed);
        assert_eq!(loaded, expected_loaded);
    }

    const STORED_PROMPT_BYTES: usize = 64 * 1024;
    /// Holds one replay of a [`STORED_PROMPT_BYTES`] prompt, not two.
    const REPLAY_BUDGET: usize = 3 * STORED_PROMPT_BYTES / 2;
    const RELOAD_IDS: [i64; 2] = [31, 32];
    const REFUSED_ID: i64 = 33;
    const MALFORMED_ID: i64 = 34;
    const ADMITTED_ID: i64 = 35;
    const NO_RUNTIME: &str = "this test resolves no runtime";

    /// A connection with more of its replays left to read than its budget
    /// is asked to try again rather than sent the conversation once more,
    /// so a client that stopped reading piles up no more than that. A
    /// request it could never retry is told what is wrong with it instead.
    #[test_case(SESSION_LOAD ; "load")]
    #[test_case(SESSION_RESUME ; "resume")]
    fn a_connection_behind_on_its_replays_is_asked_to_try_again(method: &str) {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();
        let stored = "x".repeat(STORED_PROMPT_BYTES);
        store_prompt(test.session().headless().session_id.id(), &stored);
        let (stalled, frames) = test.connect_within(REPLAY_BUDGET);

        for id in RELOAD_IDS {
            Server::handle_message(&mut test.server, stalled, load(id, &sid));
        }
        let again = request(
            REFUSED_ID,
            method,
            json!({"sessionId": sid, "cwd": project_dir(), "mcpServers": []}),
        );
        Server::handle_message(&mut test.server, stalled, again);
        let malformed = request(MALFORMED_ID, method, json!({"cwd": project_dir()}));
        Server::handle_message(&mut test.server, stalled, malformed);

        for _ in RELOAD_IDS {
            test.settle_next();
        }

        let sent: Vec<Value> = frames.drain().map(|frame| frame.message()).collect();
        let answers: Vec<(i64, Value)> = sent
            .iter()
            .filter_map(|message| Some((message["id"].as_i64()?, message["error"]["code"].clone())))
            .collect();
        let refused = json!(TRY_AGAIN_ERROR_CODE);
        let invalid = json!(i32::from(ErrorCode::InvalidParams));
        assert_eq!(
            answers,
            [
                (RELOAD_IDS[0], Value::Null),
                (RELOAD_IDS[1], Value::Null),
                (REFUSED_ID, refused),
                (MALFORMED_ID, invalid)
            ]
        );
        let replays = sent
            .iter()
            .filter(|message| message["params"]["update"]["content"]["text"] == stored)
            .count();
        assert_eq!(replays, RELOAD_IDS.len());
    }

    fn answered(frames: &Receiver<Frame>) -> Vec<(i64, Value)> {
        frames
            .drain()
            .map(|frame| frame.message())
            .filter_map(|message| Some((message["id"].as_i64()?, message["error"]["code"].clone())))
            .collect()
    }

    fn stored_sid(id: CaudraSessionId) -> SessionId {
        SessionId::from(SessionRef::from(id).to_string())
    }

    /// A load is counted as what its conversation holds as stored before it
    /// reads it: while one whose conversation passes its connection's budget
    /// waits to read it, the next is asked to try again at its admission,
    /// opening no storage, and once the first fails to start the connection
    /// counts nothing.
    #[test]
    fn a_load_counts_its_stored_conversation_before_reading_it_until_its_start_fails() {
        let mut test = TestServer::signed_out();
        let params = Arc::get_mut(&mut test.server.params).expect("the server's own params");
        let held = HeldStarts::hold(params, |_, step| step == StartStep::ReadingHistory);
        let [past, next] = [CaudraSessionId::generate(), CaudraSessionId::generate()];
        store_prompt(past, &"x".repeat(LOAD_ADMITTED_BYTES));
        store_prompt(next, PROMPT_TEXT);
        let (stalled, frames) = test.connect_within(LOAD_ADMITTED_BYTES);
        let counted = test.server.reach(stalled).unwrap().clone();

        Server::handle_message(
            &mut test.server,
            stalled,
            load(RELOAD_IDS[0], &stored_sid(past)),
        );
        let reading = held.next();
        Server::handle_message(
            &mut test.server,
            stalled,
            load(REFUSED_ID, &stored_sid(next)),
        );
        assert_eq!(
            answered(&frames),
            [(REFUSED_ID, json!(TRY_AGAIN_ERROR_CODE))]
        );
        assert_eq!(held.sized(), 1, "the refused load opened no storage");
        drop(reading);
        test.settle_next();

        assert_eq!(
            answered(&frames),
            [(RELOAD_IDS[0], json!(i32::from(ErrorCode::AuthRequired)))]
        );
        assert_eq!(held.reads(), 1, "the refused load read nothing");
        assert_eq!(counted.replays_counted(), 0);
    }

    /// A load admitted beside one whose stored conversation then fills its
    /// connection's budget is asked to try again once it reads its own
    /// stored size, without reading its conversation.
    #[test]
    fn a_load_its_connection_has_no_room_for_once_sized_is_refused_unread() {
        let mut test = TestServer::signed_out();
        let [past, next] = [CaudraSessionId::generate(), CaudraSessionId::generate()];
        let params = Arc::get_mut(&mut test.server.params).expect("the server's own params");
        let held = HeldStarts::hold(params, move |id, step| {
            step == StartStep::SizingStored || (id == past && step == StartStep::ReadingHistory)
        });
        store_prompt(past, &"x".repeat(LOAD_ADMITTED_BYTES));
        store_prompt(next, PROMPT_TEXT);
        let (stalled, frames) = test.connect_within(LOAD_ADMITTED_BYTES);
        let counted = test.server.reach(stalled).unwrap().clone();

        Server::handle_message(
            &mut test.server,
            stalled,
            load(RELOAD_IDS[0], &stored_sid(past)),
        );
        let sizing_past = held.next();
        Server::handle_message(
            &mut test.server,
            stalled,
            load(REFUSED_ID, &stored_sid(next)),
        );
        let sizing_next = held.next();
        drop(sizing_past);
        let reading_past = held.next();
        drop(sizing_next);
        test.settle_next();
        assert_eq!(
            answered(&frames),
            [(REFUSED_ID, json!(TRY_AGAIN_ERROR_CODE))]
        );
        assert_eq!(held.reads(), 1, "the refused load read nothing");
        drop(reading_past);
        test.settle_next();

        assert_eq!(
            answered(&frames),
            [(RELOAD_IDS[0], json!(i32::from(ErrorCode::AuthRequired)))]
        );
        assert_eq!(counted.replays_counted(), 0);
    }

    /// A connection whose budget cannot refuse a load, as stdio's, loads
    /// without reading what the conversation holds as stored.
    #[test]
    fn a_load_its_connection_cannot_refuse_reads_no_stored_size() {
        let mut test = TestServer::signed_out();
        let params = Arc::get_mut(&mut test.server.params).expect("the server's own params");
        let counted = HeldStarts::count(params);
        let stored = CaudraSessionId::generate();
        store_prompt(stored, PROMPT_TEXT);

        test.server
            .handle_message(load(RELOAD_IDS[0], &stored_sid(stored)));
        test.settle_next();

        assert_eq!([counted.sized(), counted.reads()], [0, 1]);
    }

    /// Storage held for itself, as a migration or a backup holds it, holds
    /// up no connection: a load is admitted without waiting on it, another
    /// connection is answered meanwhile, and the load goes on once storage
    /// is free.
    #[test]
    fn a_load_waiting_on_storage_held_for_itself_holds_up_no_connection() {
        let mut test = TestServer::signed_out();
        let params = Arc::get_mut(&mut test.server.params).expect("the server's own params");
        let counted = HeldStarts::count(params);
        let stored = CaudraSessionId::generate();
        store_prompt(stored, PROMPT_TEXT);
        let (loading, loading_frames) = test.connect_within(LOAD_ADMITTED_BYTES);
        let (other, other_frames) = test.connect();
        let initialize = request(
            PROMPT_ID,
            INITIALIZE,
            json!({"protocolVersion": 1, "clientCapabilities": {}}),
        );
        let storage = File::open(state_dir().path().join(SESSIONS_DB_LOCK_FILE)).unwrap();
        storage.lock().unwrap();
        let (handled_tx, handled) = flume::unbounded();

        let (handled_meanwhile, loading_answered, other_answered) = thread::scope(|scope| {
            scope.spawn(|| {
                let stored = load(RELOAD_IDS[0], &stored_sid(stored));
                Server::handle_message(&mut test.server, loading, stored);
                Server::handle_message(&mut test.server, other, initialize);
                let _ = handled_tx.send(());
            });
            let handled_meanwhile = handled.recv_timeout(FRAME_TIMEOUT).is_ok();
            let answers = (answered(&loading_frames), answered(&other_frames));
            storage.unlock().unwrap();
            (handled_meanwhile, answers.0, answers.1)
        });
        test.settle_next();

        assert!(handled_meanwhile, "the loop waits on no storage");
        assert!(loading_answered.is_empty(), "the load was admitted");
        assert_eq!(other_answered, [(PROMPT_ID, Value::Null)]);
        assert_eq!(
            answered(&loading_frames),
            [(RELOAD_IDS[0], json!(i32::from(ErrorCode::AuthRequired)))]
        );
        assert_eq!([counted.sized(), counted.reads()], [1, 1]);
    }

    #[test]
    fn a_list_waiting_on_storage_holds_up_no_connection() {
        let mut test = TestServer::initialized();
        let project = TempDir::new().unwrap();
        let cwd = project.path().to_str().unwrap();
        let mut stored = StoredSession::new(OFFLINE_SPEC, cwd);
        stored.save(&state_dir()).unwrap();
        let (listing, listing_frames) = test.connect();
        let (other, other_frames) = test.connect();
        let list = request(PROMPT_ID, SESSION_LIST, json!({"cwd": cwd}));
        let initialize = request(
            SECOND_PROMPT_ID,
            INITIALIZE,
            json!({"protocolVersion": 1, "clientCapabilities": {}}),
        );
        let storage = File::open(state_dir().path().join(SESSIONS_DB_LOCK_FILE)).unwrap();
        storage.lock().unwrap();
        let (handled_tx, handled) = flume::unbounded();

        let (handled_meanwhile, listing_answered, other_answered) = thread::scope(|scope| {
            scope.spawn(|| {
                Server::handle_message(&mut test.server, listing, list);
                Server::handle_message(&mut test.server, other, initialize);
                let _ = handled_tx.send(());
            });
            let handled_meanwhile = handled.recv_timeout(FRAME_TIMEOUT).is_ok();
            let answers = (answered(&listing_frames), answered(&other_frames));
            storage.unlock().unwrap();
            (handled_meanwhile, answers.0, answers.1)
        });
        let listed = listing_frames
            .recv_timeout(FRAME_TIMEOUT)
            .expect("the list is answered once storage frees up")
            .message();

        assert!(handled_meanwhile, "the loop waits on no storage");
        assert!(listing_answered.is_empty(), "the list waited on storage");
        assert_eq!(other_answered, [(SECOND_PROMPT_ID, Value::Null)]);
        assert_eq!(listed["id"], PROMPT_ID);
        let sessions: Vec<_> = listed["result"]["sessions"]
            .as_array()
            .expect("a page of sessions")
            .iter()
            .map(|session| &session["sessionId"])
            .collect();
        assert_eq!(sessions, [&json!(stored_sid(stored.id))]);
    }

    /// Past [`MAX_STARTS_IN_FLIGHT`] starts, a new session is asked to try
    /// again and given no thread, and once one of them settles the next new
    /// session starts.
    #[test]
    fn a_start_past_those_in_flight_is_asked_to_try_again_without_a_thread() {
        let mut test = TestServer::initialized();
        let params = Arc::get_mut(&mut test.server.params).expect("the server's own params");
        params.runtime_resolver = Arc::new(|_| Err(NO_RUNTIME.into()));
        let held = HeldStarts::hold(params, |_, step| step == StartStep::Opening);
        let threads = Arc::new(AtomicUsize::new(0));
        let counting = Arc::clone(&threads);
        params.start_threads = Some(Arc::new(move || {
            counting.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }));
        let new_session = |id| {
            request(
                id,
                SESSION_NEW,
                json!({"cwd": project_dir(), "mcpServers": []}),
            )
        };
        let mut starting: Vec<_> = (0..MAX_STARTS_IN_FLIGHT)
            .map(|_| {
                test.server.handle_message(new_session(PROMPT_ID));
                held.next()
            })
            .collect();
        let given = threads.load(Ordering::SeqCst);

        test.server.handle_message(new_session(REFUSED_ID));
        assert_eq!(
            answered(&test.frames),
            [(REFUSED_ID, json!(TRY_AGAIN_ERROR_CODE))]
        );
        let given_since = threads.load(Ordering::SeqCst) - given;
        assert_eq!(given_since, 0, "the refused start got no thread");

        drop(starting.pop());
        test.settle_next();
        test.server.handle_message(new_session(ADMITTED_ID));
        starting.push(held.next());
        drop(starting);
        for _ in 0..MAX_STARTS_IN_FLIGHT {
            test.settle_next();
        }
    }

    /// A start inside a claimed worktree is refused on the loop, so it is
    /// never listed as starting there, where the removal that claimed it
    /// would find it, and it takes no thread.
    #[test]
    fn a_start_inside_a_claimed_worktree_is_refused_before_it_is_listed() {
        let mut test = TestServer::initialized();
        let params = Arc::get_mut(&mut test.server.params).expect("the server's own params");
        let threads = Arc::new(AtomicUsize::new(0));
        let counting = Arc::clone(&threads);
        params.start_threads = Some(Arc::new(move || {
            counting.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }));
        let root = Path::new(project_dir());
        let events = test.server.events.clone();
        let _claim = test.server.claims.insert(ClaimedRoot::new(root), events);

        test.server.handle_message(request(
            PROMPT_ID,
            SESSION_NEW,
            json!({"cwd": root, "mcpServers": []}),
        ));

        let refused = test.next_message();
        let (code, message) = error_of(&refused);
        assert_eq!(code, i32::from(ErrorCode::InvalidRequest));
        assert!(message.ends_with(BEING_REMOVED), "{message}");
        assert!(test.server.sessions.is_empty());
        assert_eq!(threads.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn forking_a_missing_session_is_resource_not_found() {
        let mut test = TestServer::initialized();
        let source = SessionRef::generate();

        test.server.handle_message(request(
            PROMPT_ID,
            SESSION_FORK,
            json!({"sessionId": source.to_string(), "cwd": project_dir()}),
        ));
        test.settle_next();

        let refused = test.next_message();
        assert_eq!(error_of(&refused).0, i32::from(ErrorCode::ResourceNotFound));
        assert!(test.server.sessions.is_empty());
    }

    /// What `test` stores lands in the returned directory instead.
    fn storing_apart(test: &mut TestServer) -> TempDir {
        let storage = TempDir::new().unwrap();
        test.server.storage = StateDir::from_path(storage.path().to_path_buf());
        storage
    }

    fn stored_entries(storage: &TempDir) -> usize {
        fs::read_dir(storage.path()).unwrap().count()
    }

    /// A hub is refused a fork of a running session wherever it could not
    /// start a new one, before the runtime is asked to write it.
    #[test_case(false, true, NEW_SESSIONS_OFF ; "new_sessions_off")]
    #[test_case(true, false, OUTSIDE_ROOTS ; "outside_every_root")]
    fn a_hub_refused_a_live_fork_stores_nothing(
        allow_new_sessions: bool,
        inside_root: bool,
        reason: &str,
    ) {
        let mut test = TestServer::with_session();
        let storage = storing_apart(&mut test);
        let sid = test.sid.clone();
        let (root, elsewhere) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        test.server
            .connections
            .get_mut(&ConnectionId::TEST)
            .unwrap()
            .policy = Some(Arc::new(ConnectionPolicy {
            allow_new_sessions,
            roots: vec![root.path().canonicalize().unwrap()],
            max_permission_mode: PermissionMode::Auto,
        }));
        let cwd = if inside_root { &root } else { &elsewhere };

        test.server.handle_message(request(
            PROMPT_ID,
            SESSION_FORK,
            json!({"sessionId": sid, "cwd": cwd.path()}),
        ));
        assert!(test.frames.is_empty(), "the policy answers off the loop");
        test.settle_next();

        let refused = test.next_message();
        let message = error_of(&refused).1;
        assert!(message.ends_with(reason), "{message}");
        assert!(test.frames.is_empty(), "the runtime never answers a fork");
        assert_eq!(stored_entries(&storage), 0);
    }

    #[test]
    fn a_live_fork_without_credentials_stores_nothing() {
        let mut test = TestServer::signed_out();
        test.sid = test.add_session();
        let storage = storing_apart(&mut test);

        test.server.handle_message(request(
            PROMPT_ID,
            SESSION_FORK,
            json!({"sessionId": test.sid, "cwd": project_dir()}),
        ));
        test.settle_next();

        let refused = test.next_message();
        assert_eq!(
            error_of(&refused),
            (i32::from(ErrorCode::AuthRequired), LOGIN_MISSING)
        );
        assert!(test.frames.is_empty(), "the runtime never answers a fork");
        assert_eq!(stored_entries(&storage), 0);
        assert_eq!(test.server.sessions.len(), 1);
    }

    /// The client learns it must sign in from the request that opens the
    /// session, before any runtime or lease is taken for it.
    #[test_case(SESSION_NEW, false ; "new")]
    #[test_case(SESSION_LOAD, true ; "load")]
    #[test_case(SESSION_RESUME, true ; "resume")]
    #[test_case(SESSION_FORK, true ; "fork")]
    fn a_session_without_credentials_is_auth_required(method: &str, stored: bool) {
        let mut test = TestServer::signed_out();
        let mut params = json!({"cwd": project_dir(), "mcpServers": []});
        if stored {
            let mut session = StoredSession::new(OFFLINE_SPEC, project_dir());
            session.save(&state_dir()).unwrap();
            params["sessionId"] = json!(SessionRef::from(session.id).to_string());
        }

        test.server
            .handle_message(request(PROMPT_ID, method, params));
        test.settle_next();

        let refused = test.next_message();
        assert_eq!(
            error_of(&refused),
            (i32::from(ErrorCode::AuthRequired), LOGIN_MISSING)
        );
        assert_eq!(refused["error"]["data"][DATA_DETAILS], LOGIN_MISSING);
        assert!(test.server.sessions.is_empty());
    }

    #[test]
    fn a_new_session_naming_its_model_by_anything_but_a_spec_is_invalid_params() {
        let mut test = TestServer::initialized();
        let params = json!({
            "cwd": project_dir(),
            "mcpServers": [],
            "_meta": {META_NAMESPACE: {META_MODEL: 1}},
        });

        test.server
            .handle_message(request(PROMPT_ID, SESSION_NEW, params));
        test.settle_next();

        let refused = test.next_message();
        assert_eq!(error_of(&refused).0, i32::from(ErrorCode::InvalidParams));
        assert_eq!(refused["error"]["data"], MODEL_NOT_A_SPEC);
        assert!(test.server.sessions.is_empty());
    }

    const GONE_DIRECTORY: &str = "gone";

    /// A local start in a directory that is gone says so, naming it, once
    /// its runtime resolves local: before it forks, reads the fork or
    /// launches, stopping that runtime and letting its lease go. A load or
    /// resume reads the stored conversation first, for the workspace its
    /// runtime resolves from.
    #[test_case(SESSION_NEW, false, 0 ; "new")]
    #[test_case(SESSION_LOAD, true, 1 ; "load")]
    #[test_case(SESSION_RESUME, true, 1 ; "resume")]
    #[test_case(SESSION_FORK, true, 0 ; "fork")]
    fn a_local_start_in_a_directory_that_is_gone_names_it(
        method: &str,
        stored: bool,
        reads: usize,
    ) {
        let mut test = TestServer::initialized();
        let params = Arc::get_mut(&mut test.server.params).expect("the server's own params");
        let stops = Arc::new(AtomicUsize::new(0));
        let counting = Arc::clone(&stops);
        params.runtime_resolver = Arc::new(move |_| {
            Ok(AcpRuntime {
                guard: Some(Box::new(CountingGuard(Arc::clone(&counting)))),
                ..Default::default()
            })
        });
        let counted = HeldStarts::count(params);
        let counting_steps = params.start_steps.clone().expect("counted steps");
        let (opened_tx, opened) = flume::unbounded();
        params.start_steps = Some(Arc::new(move |id, step| {
            if step == StartStep::Opening {
                let _ = opened_tx.send(id);
            }
            counting_steps(id, step);
        }));
        let gone = Path::new(project_dir()).join(GONE_DIRECTORY);
        let mut params = json!({"cwd": gone, "mcpServers": []});
        let mut session = StoredSession::new(OFFLINE_SPEC, project_dir());
        if stored {
            session.save(&state_dir()).unwrap();
            params["sessionId"] = json!(SessionRef::from(session.id).to_string());
        }

        test.server
            .handle_message(request(PROMPT_ID, method, params));
        test.settle_next();

        let refused = test.next_message();
        assert_eq!(
            refused["error"]["code"],
            i32::from(ErrorCode::InvalidParams)
        );
        assert_eq!(
            refused["error"]["data"],
            format!("the directory {} {NO_DIRECTORY}", gone.display())
        );
        assert_eq!([counted.reads(), counted.launches()], [reads, 0]);
        assert_eq!(stops.load(Ordering::SeqCst), 1, "its runtime is stopped");
        assert!(test.frames.is_empty(), "nothing is replayed");
        assert!(test.server.sessions.is_empty());
        let started = opened.try_recv().expect("the start opened its session");
        assert!(SessionLease::acquire(&state_dir(), started).is_ok());
        let written = StoredSession::list(gone.to_str().unwrap(), &state_dir()).unwrap();
        assert!(written.is_empty(), "no fork is written");
    }

    #[test]
    fn the_model_catalog_is_listed_without_a_session() {
        let mut test = TestServer::initialized();
        test.server.model_specs.set(vec![OFFLINE_SPEC.to_owned()]);

        test.server
            .handle_message(request(PROMPT_ID, MODELS_LIST, json!({})));

        let listed = test.awaited_message();
        assert_eq!(listed["id"], PROMPT_ID);
        let catalog = &listed["result"];
        assert_eq!(catalog["defaultModel"], test.server.default_model.spec());
        assert_eq!(catalog["models"][1]["id"], OFFLINE_SPEC);
    }

    #[test_case(json!({"auth": {"terminal": true}}), true ; "terminal_auth_client")]
    #[test_case(json!({}), false ; "client_without_terminal_auth")]
    fn initialize_offers_the_login_the_client_can_run(capabilities: Value, terminal: bool) {
        let mut test = TestServer::initialized();

        test.server.handle_message(request(
            PROMPT_ID,
            INITIALIZE,
            json!({"protocolVersion": 1, "clientCapabilities": capabilities}),
        ));

        let result = &test.next_message()["result"];
        assert_eq!(result["authMethods"][0]["type"].is_string(), terminal);
        assert_eq!(
            result["_meta"][META_NAMESPACE]["defaultModel"],
            test.server.default_model.spec()
        );
    }

    #[test_case(SESSION_NEW, json!({"cwd": project_dir(), "mcpServers": [], "additionalDirectories": [RELATIVE]}) ; "new")]
    #[test_case(SESSION_RESUME, json!({"sessionId": SessionRef::generate().to_string(), "cwd": project_dir(), "additionalDirectories": [RELATIVE]}) ; "resume")]
    #[test_case(SESSION_FORK, json!({"sessionId": SessionRef::generate().to_string(), "cwd": project_dir(), "additionalDirectories": [RELATIVE]}) ; "fork")]
    fn a_relative_additional_directory_is_invalid_params(method: &str, params: Value) {
        let mut test = TestServer::initialized();

        test.server
            .handle_message(request(PROMPT_ID, method, params));

        let refused = test.next_message();
        assert_eq!(error_of(&refused).0, i32::from(ErrorCode::InvalidParams));
        assert_eq!(refused["error"]["data"], RELATIVE_DIRECTORY);
        assert!(test.server.sessions.is_empty());
    }

    #[test]
    fn additional_directories_are_deduplicated_without_the_cwd() {
        let requested = [OUTSIDE, project_dir(), OUTSIDE].map(PathBuf::from);

        let directories =
            check_additional_directories(UNKNOWN_SESSION, Path::new(project_dir()), &requested)
                .unwrap();

        assert_eq!(directories, [PathBuf::from(OUTSIDE)]);
    }

    #[test]
    fn a_runtime_that_will_not_stop_refuses_only_its_own_session() {
        let mut test = TestServer::with_session();
        let other = test.add_session();
        *test.session_mut().owner.guard_mut() = Some(Box::new(RefusingGuard));
        let Some(SessionSlot::Active(state)) = test.server.sessions.remove(&test.sid) else {
            panic!("the test session is active");
        };

        let failure = smol::block_on(close_session(*state, STOP_WITHIN)).stopped();
        test.server
            .retain_failed(failure.expect("the refusing runtime fails to stop"));

        test.server.handle_message(load(PROMPT_ID, &test.sid));
        let refused = test.next_message();
        assert!(
            refused["error"]["data"][DATA_DETAILS]
                .as_str()
                .unwrap()
                .contains(GUARD_REFUSED)
        );
        let inputs = {
            let Some(SessionSlot::Active(state)) = test.server.sessions.get_mut(&other) else {
                panic!("the other session is active");
            };
            AgentQueue::attach(state.headless_mut())
        };
        test.server.handle_message(prompt(SECOND_PROMPT_ID, &other));
        assert_eq!(inputs.prompts(), 1, "the other session still takes prompts");
    }

    /// A server whose new session failed past resolving a runtime that `guard`
    /// guards, since its directory is gone, and the refusal it answered with.
    fn failed_past_its_runtime(
        guard: impl Fn() -> Box<dyn AcpRuntimeGuard> + Send + Sync + 'static,
    ) -> (TestServer, String) {
        let mut test = TestServer::initialized();
        let params = Arc::get_mut(&mut test.server.params).expect("the server's own params");
        params.runtime_resolver = Arc::new(move |_| {
            Ok(AcpRuntime {
                guard: Some(guard()),
                ..Default::default()
            })
        });
        let gone = Path::new(project_dir()).join(GONE_DIRECTORY);
        test.server.handle_message(request(
            PROMPT_ID,
            SESSION_NEW,
            json!({"cwd": gone, "mcpServers": []}),
        ));
        test.settle_next();
        (
            test,
            format!("the directory {} {NO_DIRECTORY}", gone.display()),
        )
    }

    #[test]
    fn a_start_that_fails_past_its_runtime_shuts_it_down_once() {
        let stops = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&stops);
        let (test, refusal) =
            failed_past_its_runtime(move || Box::new(CountingGuard(Arc::clone(&counted))));

        assert_eq!(test.next_message()["error"]["data"], refusal);
        assert!(test.server.sessions.is_empty(), "the session is let go");
        assert_eq!(stops.load(Ordering::SeqCst), 1);
        assert!(test.server.failed.is_empty());
    }

    #[test]
    fn a_failed_start_keeps_a_runtime_that_would_not_stop() {
        let (test, refusal) = failed_past_its_runtime(|| Box::new(RefusingGuard));

        assert_eq!(test.next_message()["error"]["data"], refusal);
        let kept: Vec<&str> = test
            .server
            .failed
            .values()
            .map(|failure| failure.error.as_str())
            .collect();
        assert_eq!(kept, [GUARD_REFUSED]);
    }

    const CONFIG_OPTION_UPDATE: &str = "config_option_update";
    const CURRENT_MODE_UPDATE: &str = "current_mode_update";
    const MODE_TOLD_ONCE: &str = "a tab's clients hear each mode it switches to once";
    const IN_FORCE_TOLD: &str = "a client that makes the Plan choice hears the mode in force \
                                 until Plan is adopted";
    const PLAIN_MODE_UPDATE: &str = "a plain client hears the mode alone, as before";
    const EFFORT_HIGH: &str = "high";
    const YOLO: &str = "yolo";

    fn set_option(sid: &SessionId, config_id: &str, value: Value) -> Value {
        let mut params = json!({"sessionId": sid, "configId": config_id});
        if let (Some(params), Value::Object(value)) = (params.as_object_mut(), value) {
            params.extend(value);
        }
        request(PROMPT_ID, SESSION_SET_CONFIG_OPTION, params)
    }

    /// A session whose agent runs, and takes switches to, a model with known
    /// levels.
    fn reasoning_session() -> (TestServer, Receiver<Model>) {
        let mut test = TestServer::with_session();
        let models = session_on(&mut test, effort_model(&LEVELS, true));
        (test, models)
    }

    /// Moves the session's agent onto `model`, as a selection does, and
    /// returns what it is told of later switches.
    fn session_on(test: &mut TestServer, model: Model) -> Receiver<Model> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
            let dir = state_dir();
            fs::create_dir_all(dir.persistent_path()).unwrap();
            fs::set_permissions(
                dir.persistent_path(),
                fs::Permissions::from_mode(PRIVATE_DIRECTORY_MODE),
            )
            .unwrap();
        }
        let (model_tx, models) = flume::unbounded();
        let session = test.session_mut();
        session.headless_mut().model_tx = model_tx;
        smol::block_on(session.headless().set_model(model.clone())).unwrap();
        session.model = model;
        models.drain();
        models
    }

    fn current<'a>(options: &'a Value, id: &str) -> &'a Value {
        let option = options
            .as_array()
            .unwrap()
            .iter()
            .find(|option| option["id"] == id)
            .unwrap_or_else(|| panic!("no {id} option in {options}"));
        &option["currentValue"]
    }

    fn session_update_kind(message: &Value) -> &Value {
        &message["params"]["update"]["sessionUpdate"]
    }

    #[test_case(methods::MODEL_CONFIG_ID, json!({"value": OFFLINE_SPEC}), json!(OFFLINE_SPEC) ; "model")]
    #[test_case(methods::EFFORT_CONFIG_ID, json!({"value": EFFORT_HIGH}), json!(EFFORT_HIGH) ; "effort")]
    #[test_case(methods::MODE_CONFIG_ID, json!({"value": methods::MODE_PLAN}), json!(methods::MODE_PLAN) ; "mode")]
    #[test_case(methods::PERMISSIONS_CONFIG_ID, json!({"value": YOLO}), json!(YOLO) ; "permissions")]
    fn each_option_is_applied_announced_and_answered_in_full(
        config_id: &str,
        value: Value,
        expected: Value,
    ) {
        let (mut test, _models) = reasoning_session();
        let sid = test.sid.clone();

        test.server
            .handle_message(set_option(&sid, config_id, value));
        test.settle_next();

        if config_id == methods::MODE_CONFIG_ID {
            let mode = test.next_message();
            assert_eq!(session_update_kind(&mode), CURRENT_MODE_UPDATE);
            assert_eq!(
                mode["params"]["update"]["currentModeId"],
                methods::MODE_PLAN
            );
        }
        let update = test.next_message();
        assert_eq!(session_update_kind(&update), CONFIG_OPTION_UPDATE);
        let answer = test.next_message();
        let options = &answer["result"]["configOptions"];
        assert_eq!(&update["params"]["update"]["configOptions"], options);
        let full = serde_json::to_value(test.session().config_options(&[])).unwrap();
        assert_eq!(options, &full);
        assert_eq!(current(options, config_id), &expected);
    }

    #[test]
    fn set_mode_announces_the_mode_and_the_options() {
        let (mut test, _models) = reasoning_session();
        let sid = test.sid.clone();

        test.server.handle_message(request(
            PROMPT_ID,
            SESSION_SET_MODE,
            json!({"sessionId": sid, "modeId": methods::MODE_PLAN}),
        ));
        test.settle_next();

        assert_eq!(
            session_update_kind(&test.next_message()),
            CURRENT_MODE_UPDATE
        );
        let update = test.next_message();
        assert_eq!(session_update_kind(&update), CONFIG_OPTION_UPDATE);
        let options = &update["params"]["update"]["configOptions"];
        assert_eq!(
            current(options, methods::MODE_CONFIG_ID),
            methods::MODE_PLAN
        );
        assert!(test.next_message()["error"].is_null());
    }

    /// A client's own mode pick on a tab's session is told once, whether the tab's runtime
    /// reports the pick before the pick is answered or after.
    #[test_case(true ; "runtime_first")]
    #[test_case(false ; "answer_first")]
    fn a_clients_mode_pick_on_a_tab_is_told_once(runtime_first: bool) {
        let (mut test, _models) = reasoning_session();
        let sid = test.sid.clone();
        test.session_mut().tab = true;
        let selected = || Incoming::TabModeSelected {
            session: sid.clone(),
            mode: methods::MODE_PLAN,
        };

        test.server.handle_message(request(
            PROMPT_ID,
            SESSION_SET_MODE,
            json!({"sessionId": sid, "modeId": methods::MODE_PLAN}),
        ));
        if runtime_first {
            assert!(test.server.handle_incoming(selected()).is_continue());
        }
        test.settle_next();
        if !runtime_first {
            assert!(test.server.handle_incoming(selected()).is_continue());
        }

        let told: Vec<Value> = test
            .frames
            .drain()
            .map(|frame| frame.message())
            .filter(|message| session_update_kind(message) == CURRENT_MODE_UPDATE)
            .map(|message| message["params"]["update"]["currentModeId"].clone())
            .collect();
        assert_eq!(told, [methods::MODE_PLAN], "{MODE_TOLD_ONCE}");
    }

    /// Connects a client that makes the Plan choice, attached to no session.
    fn plan_choice_connection(test: &mut TestServer) -> (ConnectionId, Receiver<Frame>) {
        let (id, frames) = test.connect();
        let client = ClientProfile {
            plan_choice: true,
            ..ClientProfile::default()
        };
        test.server.reach(id).unwrap().renders(&client.ask_caps());
        test.server.connections.get_mut(&id).unwrap().client = Some(client);
        (id, frames)
    }

    fn mode_updates(frames: &Receiver<Frame>) -> Vec<Value> {
        frames
            .drain()
            .map(|frame| frame.message())
            .filter(|message| session_update_kind(message) == CURRENT_MODE_UPDATE)
            .map(|mut message| message["params"]["update"].take())
            .collect()
    }

    /// A Plan pick that waits for the session's work, whether the runtime reports the mode
    /// still in force before the pick is answered or after. A client that joins meanwhile is
    /// handed it in its modes and hears it cleared with the rest.
    #[test_case(true, &[Some(methods::MODE_BUILD), None] ; "runtime_first")]
    #[test_case(false, &[None, Some(methods::MODE_BUILD), None] ; "answer_first")]
    fn a_plan_choice_client_hears_the_mode_in_force_until_plan_is_adopted(
        runtime_first: bool,
        told: &[Option<&str>],
    ) {
        let (mut test, _models) = reasoning_session();
        let sid = test.sid.clone();
        let (chooser, chooser_frames) = plan_choice_connection(&mut test);
        let joined = test.server.reach(chooser).unwrap().clone();
        test.session().outbound.join(&joined);
        let reported = |in_force| Incoming::ModeInForce {
            session: sid.clone(),
            selected: methods::MODE_PLAN,
            in_force,
        };

        test.server.handle_message(request(
            PROMPT_ID,
            SESSION_SET_MODE,
            json!({"sessionId": sid, "modeId": methods::MODE_PLAN}),
        ));
        if runtime_first {
            assert!(
                test.server
                    .handle_incoming(reported(Some(methods::MODE_BUILD)))
                    .is_continue()
            );
        }
        test.settle_next();
        if !runtime_first {
            assert!(
                test.server
                    .handle_incoming(reported(Some(methods::MODE_BUILD)))
                    .is_continue()
            );
        }
        let (late, late_frames) = plan_choice_connection(&mut test);
        Server::handle_message(
            &mut test.server,
            late,
            request(
                SECOND_PROMPT_ID,
                SESSION_RESUME,
                json!({"sessionId": sid, "cwd": project_dir()}),
            ),
        );
        let resumed = late_frames.try_recv().unwrap().message();
        assert!(test.server.handle_incoming(reported(None)).is_continue());

        let in_force = |frames: &Receiver<Frame>| -> Vec<Value> {
            mode_updates(frames)
                .iter()
                .map(|update| update["_meta"][META_NAMESPACE][META_IN_FORCE].clone())
                .collect()
        };
        assert_eq!(
            mode_updates(&test.frames),
            [json!({"sessionUpdate": CURRENT_MODE_UPDATE, "currentModeId": methods::MODE_PLAN})],
            "{PLAIN_MODE_UPDATE}"
        );
        assert_eq!(
            in_force(&chooser_frames),
            told.iter().map(|mode| json!(mode)).collect::<Vec<_>>(),
            "{IN_FORCE_TOLD}"
        );
        assert_eq!(
            (
                &resumed["result"]["modes"]["_meta"][META_NAMESPACE][META_IN_FORCE],
                in_force(&late_frames),
            ),
            (&json!(methods::MODE_BUILD), vec![Value::Null]),
            "{IN_FORCE_TOLD}"
        );
    }

    #[test]
    fn a_mode_switch_reports_the_model_it_moved_to() {
        let (mut test, _models) = reasoning_session();
        let sid = test.sid.clone();
        SelectionPrefs::shared(&state_dir()).select_model(StoredMode::Plan, OFFLINE_SPEC);

        test.server.handle_message(set_option(
            &sid,
            methods::MODE_CONFIG_ID,
            json!({"value": methods::MODE_PLAN}),
        ));
        test.settle_next();

        assert_eq!(
            session_update_kind(&test.next_message()),
            CURRENT_MODE_UPDATE
        );
        let update = test.next_message();
        assert_eq!(session_update_kind(&update), CONFIG_OPTION_UPDATE);
        let options = &test.next_message()["result"]["configOptions"];
        assert_eq!(&update["params"]["update"]["configOptions"], options);
        assert_eq!(current(options, methods::MODEL_CONFIG_ID), OFFLINE_SPEC);
        assert!(
            test.frames.is_empty(),
            "one update carries the mode and its model"
        );
    }

    #[test]
    fn an_unchanged_option_is_answered_but_not_announced_again() {
        let (mut test, _models) = reasoning_session();
        let sid = test.sid.clone();
        let choose_yolo =
            || set_option(&sid, methods::PERMISSIONS_CONFIG_ID, json!({"value": YOLO}));

        test.server.handle_message(choose_yolo());
        test.settle_next();
        assert_eq!(
            session_update_kind(&test.next_message()),
            CONFIG_OPTION_UPDATE
        );
        test.next_message();
        test.server.handle_message(choose_yolo());
        test.settle_next();

        let answer = test.next_message();
        assert_eq!(
            current(
                &answer["result"]["configOptions"],
                methods::PERMISSIONS_CONFIG_ID
            ),
            YOLO
        );
        assert!(test.frames.is_empty(), "an unchanged list is not announced");
    }

    #[test]
    fn a_model_switch_reaches_the_agent() {
        let (mut test, models) = reasoning_session();
        let sid = test.sid.clone();

        test.server.handle_message(set_option(
            &sid,
            methods::MODEL_CONFIG_ID,
            json!({"value": OFFLINE_SPEC}),
        ));
        test.settle_next();

        assert_eq!(models.try_recv().unwrap().spec(), OFFLINE_SPEC);
        assert_eq!(test.session().model.spec(), OFFLINE_SPEC);
    }

    #[test]
    fn a_model_switch_restores_the_effort_chosen_for_it() {
        let (mut test, _models) = reasoning_session();
        let sid = test.sid.clone();
        let chosen = ThinkingConfig::choices(&Model::from_spec(OFFLINE_SPEC).unwrap())
            .into_iter()
            .find(|level| level.to_string() != EFFORT_HIGH)
            .expect("the model declares levels besides high");
        SelectionPrefs::shared(&state_dir()).remember_thinking(OFFLINE_SPEC, chosen.clone().into());
        test.server.handle_message(set_option(
            &sid,
            methods::EFFORT_CONFIG_ID,
            json!({"value": EFFORT_HIGH}),
        ));
        test.settle_next();
        test.next_message();
        test.next_message();

        test.server.handle_message(set_option(
            &sid,
            methods::MODEL_CONFIG_ID,
            json!({"value": OFFLINE_SPEC}),
        ));
        test.settle_next();

        assert_eq!(
            session_update_kind(&test.next_message()),
            CONFIG_OPTION_UPDATE
        );
        let answer = test.next_message();
        assert_eq!(
            current(
                &answer["result"]["configOptions"],
                methods::EFFORT_CONFIG_ID
            ),
            &json!(chosen.to_string())
        );
    }

    #[test]
    fn the_next_prompt_runs_on_the_chosen_effort_and_fast_mode() {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);
        let model = Model::from_spec(FAST_SPEC).unwrap();
        let level = ThinkingConfig::choices(&model)
            .pop()
            .expect("a fast model reasons");
        let _models = session_on(&mut test, model);
        test.session_mut().boolean_options = true;
        let sid = test.sid.clone();

        for (config_id, value) in [
            (
                methods::EFFORT_CONFIG_ID,
                json!({"value": level.to_string()}),
            ),
            (
                methods::FAST_CONFIG_ID,
                json!({"type": "boolean", "value": true}),
            ),
        ] {
            test.server
                .handle_message(set_option(&sid, config_id, value));
            test.settle_next();
            assert_eq!(
                session_update_kind(&test.next_message()),
                CONFIG_OPTION_UPDATE
            );
            assert!(test.next_message()["error"].is_null());
        }
        test.server.handle_message(prompt(SECOND_PROMPT_ID, &sid));

        let input = inputs.next_prompt().unwrap();
        assert_eq!(input.thinking, level);
        assert!(input.fast);
    }

    #[test_case("temperature", json!({"value": "hot"}), UNKNOWN_CONFIG_OPTION ; "unknown_option")]
    #[test_case(methods::EFFORT_CONFIG_ID, json!({"value": "turbo"}), UNKNOWN_EFFORT ; "undeclared_level")]
    #[test_case(methods::PERMISSIONS_CONFIG_ID, json!({"value": "root"}), UNKNOWN_PERMISSION_MODE ; "unknown_permission_mode")]
    #[test_case(methods::MODE_CONFIG_ID, json!({"type": "boolean", "value": true}), VALUE_ID_EXPECTED ; "boolean_for_a_select")]
    #[test_case(methods::FAST_CONFIG_ID, json!({"type": "boolean", "value": true}), UNKNOWN_CONFIG_OPTION ; "fast_where_it_is_not_offered")]
    fn an_invalid_option_is_refused_with_a_readable_reason(
        config_id: &str,
        value: Value,
        reason: &str,
    ) {
        let (mut test, _models) = reasoning_session();
        let sid = test.sid.clone();

        test.server
            .handle_message(set_option(&sid, config_id, value));

        let refused = test.next_message();
        assert_eq!(error_of(&refused).0, i32::from(ErrorCode::InvalidParams));
        assert!(
            refused["error"]["data"]
                .as_str()
                .unwrap()
                .starts_with(reason),
            "{refused}"
        );
        assert!(test.frames.is_empty(), "a refusal changes nothing");
    }

    #[test]
    fn a_hub_is_refused_a_permission_mode_above_its_cap_with_the_reason() {
        let (mut test, _models) = reasoning_session();
        let sid = test.sid.clone();
        let hub = test
            .server
            .server
            .connections
            .get_mut(&ConnectionId::TEST)
            .unwrap();
        hub.policy = Some(Arc::new(ConnectionPolicy {
            allow_new_sessions: true,
            roots: Vec::new(),
            max_permission_mode: PermissionMode::Auto,
        }));
        let before = test.session().headless().permissions.mode();

        test.server.handle_message(set_option(
            &sid,
            methods::PERMISSIONS_CONFIG_ID,
            json!({"value": YOLO}),
        ));

        let refused = test.next_message();
        let (code, message) = error_of(&refused);
        assert_eq!(code, i32::from(ErrorCode::InvalidParams));
        assert!(message.contains(ABOVE_CAP), "{refused}");
        assert_eq!(test.session().headless().permissions.mode(), before);
        assert!(test.frames.is_empty(), "a refusal changes nothing");
    }

    #[test]
    fn effort_is_refused_on_a_model_that_cannot_reason() {
        let (mut test, _models) = reasoning_session();
        test.session_mut().model.thinking_override = Some(ThinkingSupport::No);
        let sid = test.sid.clone();

        test.server.handle_message(set_option(
            &sid,
            methods::EFFORT_CONFIG_ID,
            json!({"value": EFFORT_HIGH}),
        ));

        let refused = test.next_message();
        assert!(
            refused["error"]["data"]
                .as_str()
                .unwrap()
                .starts_with(UNKNOWN_CONFIG_OPTION)
        );
    }

    /// A prompt linking a file in the session's directory hands the agent
    /// that file as a mention; one linking a file outside it is refused and
    /// starts no turn.
    #[test_case(true ; "inside")]
    #[test_case(false ; "outside")]
    fn a_prompt_reads_the_files_it_links_in_the_sessions_directory(inside: bool) {
        let temp = TempDir::new().unwrap();
        let outside = temp.path().canonicalize().unwrap();
        let root = outside.join(LINKED_DIRECTORY);
        fs::create_dir(&root).unwrap();
        let file = match inside {
            true => root.join(LINKED_FILE),
            false => outside.join(LINKED_FILE),
        };
        fs::write(&file, PROMPT_TEXT).unwrap();
        let mut test = TestServer::with_session();
        test.session_mut().cwd = root;
        let inputs = agent_inputs(&mut test);
        let sid = test.sid.clone();
        let uri = Url::from_file_path(&file).unwrap().to_string();

        test.server.handle_message(request(
            PROMPT_ID,
            SESSION_PROMPT,
            json!({"sessionId": sid, "prompt": [
                {"type": "text", "text": PROMPT_TEXT},
                {"type": "resource_link", "name": LINKED_FILE, "uri": uri},
            ]}),
        ));

        let taken = inputs.next_prompt().map(|input| input.mentions);
        if inside {
            assert_eq!(taken, Some(vec![Mention::new(LINKED_FILE, None)]));
        } else {
            assert_eq!(taken, None);
            let refused = test.next_message();
            assert_eq!(
                refused["error"]["data"],
                format!("{LINK_OUTSIDE_TREE}: {uri}")
            );
        }
    }
}
