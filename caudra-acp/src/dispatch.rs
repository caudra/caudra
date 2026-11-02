use std::collections::HashMap;
use std::mem;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use crate::structured::{self, OutputRequest};
use agent_client_protocol_schema::v1::{
    AgentResponse, CancelRequestNotification, CloseSessionRequest, CurrentModeUpdate,
    DeleteSessionRequest, Error as AcpError, ExtResponse, ForkSessionRequest, InitializeRequest,
    ListSessionsRequest, LoadSessionRequest, NewSessionRequest, PromptRequest, RequestId,
    ResumeSessionRequest, SessionConfigOptionValue, SessionId, SessionUpdate,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, SetSessionModeRequest,
    SetSessionModeResponse,
};
use caudra_agent::session::control::{QueueRequest, SessionCommand, SessionModel};
use caudra_agent::types::Answerer;
use caudra_agent::{AgentMode, History};
use caudra_config::ModelPolicy;
use caudra_providers::ThinkingConfig;
use caudra_providers::model::Model;
use caudra_storage::id::{CaudraId, SessionRef};
use caudra_storage::sessions::{StoredMode, mark_opened};
use flume::{Sender, WeakSender};
use serde::{Deserialize, Serialize};
use serde_json::value::to_raw_value;
use serde_json::{Value, json};
use tracing::{debug, warn};

use crate::adopting::SessionOwnership;
use crate::asks::{ClientProfile, cancel_unsent, settle};
use crate::auth::{AUTHENTICATE, auth_method};
use crate::catalog::{MODELS_FAVORITE, MODELS_LIST};
use crate::child_work::{
    SUBAGENT_CANCEL, StopOutcome, TASK_KILL, shell_stop, split_child_session, unknown_task,
};
use crate::errors::{
    INITIALIZE_FIRST, SHUTTING_DOWN, being_removed, busy_starting, control_error, control_paused,
    internal, invalid_params, invalid_request, not_served, params, parse_params, replay_changed,
    request_cancelled, session_ended, still_replaying, still_stopping, unknown_session,
};
use crate::follow::Join;
#[cfg(test)]
use crate::lifecycle::StartStep;
use crate::lifecycle::{
    CloseContext, Closing, FailedRuntime, Incarnation, Reopen, StartContext, StartRequest,
    asks_to_leave_notice, load_response, resume_for, spawn_close, spawn_start,
};
use crate::listing::{RELATIVE_CWD, list_sessions};
use crate::methods;
use crate::outbound::{
    Answer, CANCEL_REQUEST_METHOD, Caller, ConnectionId, Outbound, ReplayRead, ReservedReplay,
};
use crate::owner::{LiveReplay, Owner};
use crate::policy::ConnectionPolicy;
use crate::prompt_queue::{
    META_QUEUE, QUEUE_ADMISSION, QUEUE_DELIVERY, QUEUE_EDIT, QUEUE_LIST, QUEUE_MOVE, QUEUE_REMOVE,
    adopted_listing,
};
use crate::restore::{read_stored, replay, replay_stored, size_stored};
use crate::server::{Incoming, Queued, Server, SessionSlot};
use crate::session::SessionState;
use crate::translate::META_NAMESPACE;
use crate::{btw, changes, controls, locked, mcp_resources, rename, rewind, tasks};

const INITIALIZE: &str = "initialize";
const SESSION_NEW: &str = "session/new";
const SESSION_LOAD: &str = "session/load";
const SESSION_RESUME: &str = "session/resume";
const SESSION_FORK: &str = "session/fork";
const SESSION_LIST: &str = "session/list";
const SESSION_CLOSE: &str = "session/close";
const SESSION_DELETE: &str = "session/delete";
const SESSION_PROMPT: &str = "session/prompt";
const SESSION_SET_MODE: &str = "session/set_mode";
const SESSION_SET_CONFIG_OPTION: &str = "session/set_config_option";
pub(crate) const SESSION_CANCEL: &str = "session/cancel";
pub(crate) const SESSION_CANCEL_FENCED: &str = "_caudra/session/cancel";
pub(crate) const SESSION_READ: &str = "_caudra/session/read";
/// Stops showing the caller a session it read with `follow`.
pub(crate) const SESSION_UNFOLLOW: &str = "_caudra/session/unfollow";
/// In the answer to a read that asked to follow: why it shows only what
/// storage holds, read once, as a read that does not follow does.
pub(crate) const NOT_FOLLOWED_FIELD: &str = "notFollowed";
const SESSION_METHOD_PREFIX: &str = "session/";
const VALUE_ID_EXPECTED: &str = "config option expects a value id";
const BOOLEAN_EXPECTED: &str = "config option expects a boolean value";
const UNKNOWN_CONFIG_OPTION: &str = "this session offers no config option";
const UNKNOWN_EFFORT: &str = "the session's model offers no effort level";
const UNKNOWN_PERMISSION_MODE: &str = "unknown permission mode";
pub(crate) const MODEL_NOT_ALLOWED: &str = "model is not allowed by policy";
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

/// A stored session to replay without opening it; `cwd` resolves the
/// paths of one that recorded no absolute directory.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadTarget {
    session_id: SessionId,
    cwd: PathBuf,
    /// Shows what the process holding the session does next, live.
    #[serde(default)]
    follow: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskTarget {
    session_id: SessionId,
    task_id: String,
}

/// Where a request naming a stored session goes.
enum Target<'a> {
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
    result: Result<ReplaySnapshot, AcpError>,
}

enum ReplaySnapshot {
    Stored {
        updates: Vec<SessionUpdate>,
        through: Option<u64>,
    },
    Live {
        updates: Vec<SessionUpdate>,
        captured: LiveReplay,
    },
}

enum SelectedSetting {
    Model(Box<SessionModel>),
    Mode(AgentMode),
    Thinking(ThinkingConfig),
    Fast(bool),
    Permissions,
}

pub(crate) struct SettingsSelected {
    session: SessionId,
    outbound: Outbound,
    caller: Caller,
    mode_response: bool,
    result: Result<SelectedSetting, AcpError>,
    applied: Sender<()>,
}

type SettingFuture = Pin<Box<dyn Future<Output = Result<SelectedSetting, AcpError>> + Send>>;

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
            } else {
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

    fn read_only_request(&self, method: &str, raw: &Value) -> bool {
        match method {
            INITIALIZE
            | SESSION_LIST
            | SESSION_READ
            | SESSION_UNFOLLOW
            | structured::OUTPUT_METHOD
            | MODELS_LIST
            | QUEUE_LIST
            | tasks::TASK_LIST
            | tasks::TASK_TRANSCRIPT
            | changes::SESSION_CHANGES
            | changes::SESSION_CHANGES_DIFF
            | mcp_resources::MCP_RESOURCES
            | mcp_resources::MCP_RESOURCE_READ => true,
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
                && state.outbound.refuse_answer(&state.id(), id, from)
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
                    SESSION_READ,
                    SESSION_UNFOLLOW,
                    rewind::SESSION_FORK_BEFORE,
                    rewind::SESSION_REWIND,
                    rewind::SESSION_RETRY,
                    rename::SESSION_RENAME,
                    SESSION_CANCEL_FENCED,
                    controls::WORKFLOW_CONTROL,
                    controls::AUTOMATION_CONTROL,
                    controls::GOAL_CONTROL,
                    controls::AUTOPILOT_CONTROL,
                    controls::SESSION_REVERT,
                    controls::SESSION_UNREVERT,
                    controls::LIVE_SWITCH,
                    controls::RETRY_NOW,
                ]
                .contains(&method))
        {
            return self.respond(caller, Err(invalid_request(INITIALIZE_FIRST)));
        }
        match method {
            structured::OUTPUT_METHOD => self.tool_output(caller, &raw),
            SESSION_NEW => self.new_session(caller, &raw),
            SESSION_LOAD => self.reopen_session(caller, raw, Reopen::Load),
            SESSION_RESUME => self.reopen_session(caller, raw, Reopen::Resume),
            SESSION_FORK => self.fork_session(caller, raw, None),
            rewind::SESSION_FORK_BEFORE => self.fork_before(caller, raw),
            rewind::SESSION_REWIND => self.rewind(caller, &raw),
            rewind::SESSION_RETRY => self.retry(caller, &raw),
            rename::SESSION_RENAME => self.rename(caller, &raw),
            SESSION_LIST => self.list_stored_sessions(caller, &raw),
            SESSION_CANCEL | SESSION_CANCEL_FENCED => self.cancel_session(caller.connection, raw),
            SESSION_READ => self.read_session(caller, &raw),
            SESSION_UNFOLLOW => {
                let result = parse_params::<SessionScoped>(&raw).and_then(|target| {
                    let session = target
                        .session_id
                        .0
                        .parse::<SessionRef>()
                        .map_err(|_| unknown_session(&target.session_id))?;
                    self.following.leave(caller.connection, Some(session.id()));
                    ext_response(&json!({}))
                });
                self.respond(caller, result);
            }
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
            controls::WORKFLOW_CONTROL
            | controls::AUTOMATION_CONTROL
            | controls::GOAL_CONTROL
            | controls::AUTOPILOT_CONTROL
            | controls::SESSION_REVERT
            | controls::SESSION_UNREVERT
            | controls::LIVE_SWITCH
            | controls::RETRY_NOW => self.control_request(method, caller, &raw),
            tasks::TASK_GUIDE => self.guide_task(caller, &raw),
            tasks::TASK_LIST => self.list_tasks(caller, &raw),
            tasks::TASK_TRANSCRIPT => self.task_transcript(caller, &raw),
            btw::BTW_ASK => self.ask_btw(caller, &raw),
            btw::BTW_CANCEL => self.cancel_btw(caller, &raw),
            changes::SESSION_CHANGES => self.session_changes(caller, &raw),
            changes::SESSION_CHANGES_DIFF => self.session_changes_diff(caller, &raw),
            mcp_resources::MCP_RESOURCES => self.list_mcp_resources(caller, &raw),
            mcp_resources::MCP_RESOURCE_READ => self.read_mcp_resource(caller, &raw),
            AUTHENTICATE => self.authenticate(caller, &raw),
            MODELS_LIST => self.list_models(caller),
            MODELS_FAVORITE => self.mark_favorite(caller, &raw),
            QUEUE_LIST | QUEUE_EDIT | QUEUE_REMOVE | QUEUE_MOVE | QUEUE_ADMISSION
            | QUEUE_DELIVERY => self.queue_request(method, caller, &raw),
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
        let response = methods::initialize_response(
            auth_method(client.terminal_auth),
            catalog,
            client.structured,
        );
        if let Some(connection) = self.connections.get_mut(&connection) {
            connection.outbound.structured(client.structured);
            connection.outbound.renders(&client.ask_caps());
            connection.client = Some(client);
        }
        Ok(AgentResponse::InitializeResponse(response))
    }

    fn client(&self, connection: ConnectionId) -> Option<&ClientProfile> {
        self.connections.get(&connection)?.client.as_ref()
    }

    fn tool_output(&self, caller: Caller, raw: &Value) {
        if !self
            .client(caller.connection)
            .is_some_and(|client| client.structured)
        {
            return self.respond(caller, Err(invalid_request(structured::REQUIRED)));
        }
        let request = match parse_params::<OutputRequest>(raw) {
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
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

    /// Opening a session this process already runs attaches the caller to it
    /// rather than starting a second agent on it: loading replays it first,
    /// resuming just reports it. A caller with more of its earlier replays
    /// left to read than its budget is asked to try again later instead; a
    /// load of a stored session is asked so by counting against that budget
    /// from here, without reading storage on this loop.
    fn reopen_session(&mut self, caller: Caller, raw: Value, how: Reopen) {
        let parsed = match how {
            Reopen::Load => parse_params::<LoadSessionRequest>(&raw).map(|request| {
                (
                    request.session_id,
                    request.cwd,
                    request.additional_directories,
                    request.mcp_servers,
                    false,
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
                )
            }),
        };
        let checked = parsed.and_then(|(sid, cwd, directories, mcp_servers, leaves_notice)| {
            check_additional_directories(&sid.0, &cwd, &directories)?;
            Ok((sid, cwd, mcp_servers, leaves_notice))
        });
        let (sid, cwd, mcp_servers, leaves_notice) = match checked {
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
                let connection = &connection.outbound;
                let result = match how {
                    _ if connection.behind_on_replays() => Err(still_replaying()),
                    Reopen::Load => {
                        return self.replay_active(caller, sid, cwd);
                    }
                    Reopen::Resume => {
                        let unsent = state.outbound.join(connection);
                        cancel_unsent(state, &unsent);
                        Ok(resume_for(leaves_notice)(state, &self.model_specs))
                    }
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

    fn replay_active(&mut self, caller: Caller, session: SessionId, cwd: PathBuf) {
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
        let (reading, live) = match &state.owner {
            Owner::Spawned { .. } => {
                let mut reading = state.outbound.begin_replay();
                reading.pause(&connection.outbound);
                (reading, None)
            }
            Owner::Adopted {
                events, resources, ..
            } => {
                let (reading, subscription) =
                    state
                        .outbound
                        .begin_live_replay(&connection.outbound, &session, events);
                (
                    reading,
                    Some((
                        subscription,
                        events.clone(),
                        resources.live.clone(),
                        state.cwd.clone(),
                    )),
                )
            }
        };
        let storage = state.owner.storage().clone();
        let session_ref = state.owner.session().clone();
        let tools = Arc::clone(&state.runtime.registry);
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
        let listing = matches!(state.owner, Owner::Adopted { .. }).then(|| {
            state
                .owner
                .command(|reply| SessionCommand::Queue(QueueRequest::List { reply }))
        });
        state.owner.dispatch(async move {
            let queue = match listing {
                Some(listing) => listing
                    .await
                    .map(adopted_listing)
                    .map(Some)
                    .map_err(control_error),
                None => Ok(None),
            };
            smol::unblock(move || {
                let (queue, result) = match queue {
                    Err(error) => (None, Err(error)),
                    Ok(queue) => (
                        queue,
                        if let Some((subscription, hub, resources, cwd)) = live {
                            #[cfg(test)]
                            if let Some(reached) = &steps {
                                reached(session_ref.id(), StartStep::ReadingHistory);
                            }
                            LiveReplay::read(subscription, &hub, &resources.load().history)
                                .map_err(|_| replay_changed())
                                .and_then(|captured| {
                                    let history =
                                        History::restored(captured.history.messages.to_vec())
                                            .map_err(|error| internal(&error))?;
                                    let updates =
                                        replay(&tools, &history, &cwd, &storage, &HashMap::new());
                                    Ok(ReplaySnapshot::Live { updates, captured })
                                })
                        } else {
                            reading
                                .read(|| {
                                    #[cfg(test)]
                                    if let Some(reached) = &steps {
                                        reached(session_ref.id(), StartStep::ReadingHistory);
                                    }
                                    replay_stored(&tools, &storage, session_ref.id(), &cwd)
                                })
                                .map(|(updates, through)| ReplaySnapshot::Stored {
                                    updates,
                                    through,
                                })
                        },
                    ),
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
                        result,
                    })));
                }
            })
            .await;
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
            result,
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
        let queued = mem::take(&mut replaying.queued);
        drop(reserved);
        let result = match self.sessions.get_mut(&session) {
            Some(SessionSlot::Active(state))
                if reading.belongs_to(&state.outbound) && !self.stopping =>
            {
                result.and_then(|snapshot| {
                    let unsent = match snapshot {
                        ReplaySnapshot::Stored { updates, through } => state
                            .outbound
                            .attach_snapshot(&connection, &session, updates, through)?,
                        ReplaySnapshot::Live { updates, captured } => {
                            if !captured.current(state.owner.events()) {
                                return Err(replay_changed());
                            }
                            state.outbound.attach_live_snapshot(
                                &connection,
                                &session,
                                updates,
                                captured.events.snapshot.sequence,
                                captured.replayed_groups,
                            )?
                        }
                    };
                    cancel_unsent(state, &unsent);
                    let mut response = load_response(state, &self.model_specs);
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
        let reopened = result.is_ok();
        connection.respond(caller.request, result);
        if reopened && let Some(SessionSlot::Active(state)) = self.sessions.get_mut(&session) {
            state.reannounce_commands(&connection);
            if matches!(state.owner, Owner::Adopted { .. }) {
                drop(reading);
                drop(replaying);
                self.after_replay(caller.connection, queued);
                return;
            }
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

    /// A fork of a session this process runs carries its live permission
    /// mode; a stored one carries the mode it saved. One `before` a prompt
    /// keeps only what came before it.
    pub(crate) fn fork_session(&mut self, caller: Caller, raw: Value, before: Option<CaudraId>) {
        let request: ForkSessionRequest = match parse_params(&raw) {
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
        if let Err(error) = self.require_served(&request.session_id) {
            return self.respond(caller, Err(error));
        }
        if matches!(self.sessions.get(&request.session_id), Some(SessionSlot::Active(state)) if matches!(state.owner, Owner::Adopted { .. }))
        {
            return self.fork_adopted(caller, request, before);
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
        let (source, permission_mode) = match target(
            &mut self.sessions,
            &self.failed,
            &request.session_id,
            queued,
        ) {
            Ok(Target::Queued) => return,
            Ok(Target::Active(state)) => (
                state.owner.session().clone(),
                Some(state.owner.permissions().mode()),
            ),
            Ok(Target::Stored(source)) => (source, None),
            Err(error) => return self.respond(caller, Err(error)),
        };
        let start = StartRequest::Fork {
            source,
            request,
            permission_mode,
            before,
        };
        self.start(caller, fork, start);
    }

    /// Replays a stored session to the caller, counted against its replay
    /// budget like a load, but takes no lease and starts no agent, so a
    /// session another process holds still shows, read-only.
    fn read_session(&mut self, caller: Caller, raw: &Value) {
        let target = match parse_params::<ReadTarget>(raw) {
            Ok(target) if !target.cwd.is_absolute() => {
                return self.respond(caller, Err(invalid_params(RELATIVE_CWD)));
            }
            Ok(target) => target,
            Err(error) => return self.respond(caller, Err(error)),
        };
        if let Err(error) = self.require_served(&target.session_id) {
            return self.respond(caller, Err(error));
        }
        let Ok(session) = target.session_id.0.parse::<SessionRef>() else {
            return self.respond(caller, Err(unknown_session(&target.session_id)));
        };
        let Some(connection) = self.reach(caller.connection).cloned() else {
            return;
        };
        let Some(reserved) = connection.reserve_load() else {
            return connection.respond(caller.request, Err(still_replaying()));
        };
        if target.follow && self.following.follows() {
            let join = Box::new(Join {
                caller,
                outbound: connection,
                reserved,
                cwd: target.cwd,
            });
            let tools = Arc::clone(&self.params.stored_tools);
            if let Err((join, reason)) = self.following.join(session.clone(), join, &tools) {
                let Join {
                    caller,
                    outbound,
                    reserved,
                    cwd,
                } = *join;
                let answer = json!({ NOT_FOLLOWED_FIELD: reason });
                self.read_once(caller, outbound, reserved, session, cwd, answer);
            }
            return;
        }
        self.read_once(caller, connection, reserved, session, target.cwd, json!({}));
    }

    /// Replays what storage holds of `session` to the caller once, then
    /// gives `answer`.
    fn read_once(
        &self,
        caller: Caller,
        connection: Outbound,
        reserved: ReservedReplay,
        session: SessionRef,
        cwd: PathBuf,
        answer: Value,
    ) {
        let storage = self.storage.clone();
        let tools = Arc::clone(&self.params.stored_tools);
        #[cfg(test)]
        let steps = self.params.start_steps.clone();
        smol::spawn(async move {
            let read = smol::unblock(move || {
                #[cfg(test)]
                let reached = |step| {
                    if let Some(reached) = &steps {
                        reached(session.id(), step);
                    }
                };
                #[cfg(test)]
                if reserved.refusable() {
                    reached(StartStep::SizingStored);
                }
                let sized = size_stored(&storage, &session, reserved)?;
                #[cfg(test)]
                reached(StartStep::ReadingHistory);
                read_stored(&tools, &storage, &session, sized, &cwd)
            })
            .await;
            let result = read.and_then(|replay| {
                replay.send();
                ext_response(&answer)
            });
            connection.respond(caller.request, result);
        })
        .detach();
    }

    /// Lists stored sessions off the loop: opening storage may wait on a
    /// lock another process holds, and previews decompress history.
    fn list_stored_sessions(&self, caller: Caller, raw: &Value) {
        let request = match parse_params::<ListSessionsRequest>(raw) {
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
        if matches!(self.ownership, SessionOwnership::Adopted(_)) {
            return self.respond(
                caller,
                self.list_adopted(&request)
                    .map(AgentResponse::ListSessionsResponse),
            );
        }
        let Some(connection) = self.reach(caller.connection).cloned() else {
            return;
        };
        let storage = self.storage.clone();
        smol::spawn(async move {
            let listed = smol::unblock(move || list_sessions(&storage, &request)).await;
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
        let Some(connection) = self.reach(caller.connection).cloned() else {
            return;
        };
        let Some(events) = self.events.upgrade() else {
            return connection.respond(caller.request, Err(internal(SHUTTING_DOWN)));
        };
        let queued = Queued {
            from: caller.connection,
            message: raw,
        };
        let session = match target(&mut self.sessions, &self.failed, &sid, queued) {
            Ok(Target::Queued) => return,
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
        if matches!(self.ownership, SessionOwnership::Adopted(_))
            && !matches!(request, StartRequest::New(_))
        {
            return self.respond(caller, Err(not_served()));
        }
        let starting = self
            .sessions
            .values()
            .filter(|slot| matches!(slot, SessionSlot::Starting { .. }))
            .count();
        if starting >= MAX_STARTS_IN_FLIGHT {
            return self.respond(caller, Err(busy_starting()));
        }
        if let Some(claimed) = self.claims.holding(request.cwd()) {
            return self.respond(caller, Err(being_removed(claimed.root())));
        }
        let Some(ctx) = self.start_context(caller.connection) else {
            return self.respond(caller, Err(internal(SHUTTING_DOWN)));
        };
        self.sessions.insert(
            SessionId::from(session.to_string()),
            SessionSlot::Starting {
                cwd: request.cwd().to_path_buf(),
                queued: Vec::new(),
                opener: caller.connection,
                closes_unclaimed: false,
            },
        );
        match (&self.ownership, request) {
            (SessionOwnership::Adopted(handoff), StartRequest::New(request)) => {
                self.create_adopted(ctx, caller, session, request, handoff.clone());
            }
            (_, request) => spawn_start(ctx, caller, session, request),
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
            model_specs: self.model_specs.clone(),
            default_model: self.default_model.clone(),
            events: self.events.upgrade()?,
            claimed: self.claims.roots(),
            policy: connection.policy.clone(),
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
        if matches!(state.owner, Owner::Adopted { .. }) && method != SESSION_PROMPT {
            let context = ConfigContext {
                policy: &self.params.model_policy,
                model_specs: &self.model_specs,
                connection: self
                    .connections
                    .get(&caller.connection)
                    .and_then(|connection| connection.policy.as_deref()),
            };
            let selecting = match adopted_setting(state, &context, method, &raw) {
                Ok(selecting) => selecting,
                Err(error) => return self.respond(caller, Err(error)),
            };
            let outbound = state.outbound.clone();
            let events = self.events.clone();
            let mode_response = method == SESSION_SET_MODE;
            state.owner.dispatch(async move {
                let result = selecting.await;
                let (applied, response) = flume::bounded(1);
                if let Some(events) = events.upgrade() {
                    let _ = events.send(Incoming::SettingsSelected(Box::new(SettingsSelected {
                        session: sid,
                        outbound,
                        caller,
                        mode_response,
                        result,
                        applied,
                    })));
                    let _ = response.recv_async().await;
                } else {
                    outbound.reply(caller, Err(session_ended()));
                }
            });
            return;
        }
        let result = match method {
            SESSION_PROMPT => {
                let prompted = parse_params::<PromptRequest>(&raw)
                    .and_then(|request| state.prompt(caller.clone(), &request));
                match prompted {
                    Ok(()) => return,
                    Err(error) => Err(error),
                }
            }
            SESSION_SET_MODE => set_mode(state, &self.model_specs, &raw),
            _ => {
                let settings = ConfigContext {
                    policy: &self.params.model_policy,
                    model_specs: &self.model_specs,
                    connection: self
                        .connections
                        .get(&caller.connection)
                        .and_then(|connection| connection.policy.as_deref()),
                };
                let model_tx = state.owner.spawned().map(|handle| handle.model_tx.clone());
                match model_tx {
                    Some(model_tx) => set_config(state, &settings, &raw, model_tx),
                    None => Err(session_ended()),
                }
            }
        };
        self.respond(caller, result);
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
                        SelectedSetting::Model(selected) => {
                            state.model = selected.model;
                            state.thinking = selected.thinking;
                            state.fast = selected.fast;
                        }
                        SelectedSetting::Mode(mode) => {
                            state.plan = mode.plan_target();
                            state.current_mode = mode;
                            state.outbound.session_update(
                                &state.id(),
                                SessionUpdate::CurrentModeUpdate(CurrentModeUpdate::new(
                                    state.mode_id(),
                                )),
                            );
                        }
                        SelectedSetting::Thinking(thinking) => state.thinking = thinking,
                        SelectedSetting::Fast(fast) => state.fast = fast,
                        SelectedSetting::Permissions => {}
                    }
                    let options = state.announce_options(&self.model_specs);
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
        outbound.reply(caller, result);
        drop(applied);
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
        smol::spawn(async move {
            let card = background.status_async(&target.task_id).await.ok();
            let outcome = match shell_stop(card, &target.task_id) {
                Ok(Some(ended)) => Ok(ended),
                Ok(None) => background
                    .cancel(&target.task_id)
                    .await
                    .map(|_| StopOutcome::Stopped)
                    .map_err(|error| internal(&error)),
                Err(error) => Err(error),
            };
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
            .map(|state| state.cancel_subagent(subagent))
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
        for slot in self.sessions.values() {
            let SessionSlot::Active(state) = slot else {
                continue;
            };
            if !crate::asks::accepts_response(&state.pending, id, raw) {
                return;
            }
            let answer = match &state.owner {
                Owner::Spawned { .. } => state.outbound.answer(&state.pending, id, from),
                Owner::Adopted { .. } => state.outbound.answer_all_cards(&state.pending, id, from),
            };
            match answer {
                Answer::First { kind, replaced } => {
                    let by = match &state.owner {
                        Owner::Spawned { .. } => Answerer::User,
                        Owner::Adopted { turns, .. } => Answerer::Controller {
                            label: locked(turns).controller(from).label,
                        },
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
fn target<'a>(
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

fn session_scope(raw: &Value) -> Result<SessionId, AcpError> {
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

fn set_mode(
    state: &mut SessionState,
    model_specs: &[String],
    raw: &Value,
) -> Result<AgentResponse, AcpError> {
    let request: SetSessionModeRequest = parse_params(raw)?;
    state.set_mode(&request.mode_id.0)?;
    state.announce_options(model_specs);
    Ok(AgentResponse::SetSessionModeResponse(
        SetSessionModeResponse::new(),
    ))
}

/// What applying a config option needs from the server.
struct ConfigContext<'a> {
    policy: &'a ModelPolicy,
    model_specs: &'a [String],
    /// What the asking connection may do, when it is a hub's.
    connection: Option<&'a ConnectionPolicy>,
}

/// Applies one option, announces what changed, and answers with every option,
/// which is what a client re-renders its pickers from.
fn set_config(
    state: &mut SessionState,
    settings: &ConfigContext<'_>,
    raw: &Value,
    model_tx: Sender<Model>,
) -> Result<AgentResponse, AcpError> {
    let request: SetSessionConfigOptionRequest = parse_params(raw)?;
    let value = &request.value;
    match request.config_id.0.as_ref() {
        methods::MODEL_CONFIG_ID => {
            let spec = value_id(value)?;
            if !settings.policy.allows(spec) {
                return Err(invalid_params(MODEL_NOT_ALLOWED));
            }
            let model = Model::from_spec(spec).map_err(|e| invalid_params(&e))?;
            model_tx.send(model.clone()).map_err(|_| session_ended())?;
            state.follow_model(model);
        }
        methods::EFFORT_CONFIG_ID if state.model.supports_thinking() => {
            let level = value_id(value)?;
            state.thinking = methods::effort_choice(&state.model, level)
                .ok_or_else(|| invalid_params(&format!("{UNKNOWN_EFFORT}: {level}")))?;
        }
        methods::MODE_CONFIG_ID => state.set_mode(value_id(value)?)?,
        methods::PERMISSIONS_CONFIG_ID => {
            let id = value_id(value)?;
            let mode = methods::permission_mode(id)
                .ok_or_else(|| invalid_params(&format!("{UNKNOWN_PERMISSION_MODE}: {id}")))?;
            if let Some(policy) = settings.connection {
                policy.admit_mode(&mode)?;
            }
            state.owner.permissions().set_session_mode(Some(mode));
        }
        methods::FAST_CONFIG_ID if state.offers_fast() => {
            state.fast = value
                .as_bool()
                .ok_or_else(|| invalid_params(BOOLEAN_EXPECTED))?;
        }
        unknown => {
            return Err(invalid_params(&format!(
                "{UNKNOWN_CONFIG_OPTION}: {unknown}"
            )));
        }
    }
    let options = state.announce_options(settings.model_specs);
    Ok(AgentResponse::SetSessionConfigOptionResponse(
        SetSessionConfigOptionResponse::new(options),
    ))
}

fn adopted_setting(
    state: &SessionState,
    settings: &ConfigContext<'_>,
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
            if !settings.policy.allows(&spec) {
                return Err(invalid_params(MODEL_NOT_ALLOWED));
            }
            Model::from_spec(&spec).map_err(|error| invalid_params(&error))?;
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
            let selecting = state
                .owner
                .command(move |reply| SessionCommand::SetMode { mode, reply });
            Box::pin(async move {
                selecting
                    .await
                    .map(SelectedSetting::Mode)
                    .map_err(control_error)
            })
        }
        methods::EFFORT_CONFIG_ID => {
            let thinking = value_id(&value)?.to_owned();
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
        methods::FAST_CONFIG_ID => {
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
            if let Some(policy) = settings.connection {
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
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use agent_client_protocol_schema::v1::{
        AgentRequest, ErrorCode, RequestPermissionRequest, ToolCallId, ToolCallUpdate,
        ToolCallUpdateFields,
    };
    use caudra_agent::headless::{PendingInputs, RemoteEnvironment};
    use caudra_agent::mcp::call::Elicitor;
    use caudra_agent::mentions::Mention;
    use caudra_agent::permissions::PermissionAnswer;
    use caudra_agent::permissions::PermissionManager;
    use caudra_agent::restart::{HeldNotice, InterruptedNotice};
    use caudra_agent::session::control::{
        ControlError, QueueEntrySnapshot, QueueLane, QueueListing, SessionRequest,
    };
    use caudra_agent::session::{EnvelopeSender, SessionEvents};
    use caudra_agent::tools::native;
    use caudra_agent::tools::native::plan::PlanTarget;
    use caudra_agent::tools::{PermissionScopes, ToolRegistry, VIEW_IMAGE_TOOL_NAME};
    use caudra_agent::types::AgentEvent;
    use caudra_agent::{
        AgentInput, CancelToken, DoneReason, ElicitAction, Envelope, EventSender, ExtractedCommand,
        InterruptSource, QueueItemId, SteeringQueueReceiver, StoredSession, ToolOutput,
        steering_queue,
    };
    use caudra_config::FeatureFlags;
    use caudra_providers::{ContentBlock, Message, Role, TokenUsage};
    use caudra_providers::{HistoryItem, ThinkingConfig, ThinkingSupport};
    use caudra_storage::id::CaudraId;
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
    use crate::mcp_servers::REMOTE_SESSION_SERVERS;
    use crate::outbound::{
        AskKind, Frame, LOAD_ADMITTED_BYTES, REQUEST_REFUSED, REQUEST_RESOLVED_METHOD, Rendering,
    };
    use crate::policy::{ABOVE_CAP, RemotePolicy};
    use crate::server::Hosting;
    use crate::session::{EventPump, LINK_OUTSIDE_TREE};
    use crate::test_support::{
        ANSWERED_ID, AVAILABLE_COMMANDS_UPDATE, CANCELLED, CAUDRA_REQUEST_ID, CountingGuard,
        FAST_SPEC, FRAME_TIMEOUT, GUARD_REFUSED, HeldStarts, LEVELS, LOGIN_MISSING, MCP_FIELD,
        MCP_MESSAGE, MCP_TOOL_CALL, OFFLINE_SPEC, PLAN_FILE, PROMPT_ID, RefusingGuard,
        SECOND_CAUDRA_REQUEST_ID, SECOND_PROMPT_ID, TestServer, UNKNOWN_ID, USER_MESSAGE_CHUNK,
        allow_once, caller, control_request, effort_model, history_items, mcp_form, no_server,
        owed, owed_request, permission_manager, project_dir, selected_permission, settled,
        state_dir,
    };
    use crate::translate::META_NAMESPACE;
    use crate::turn::{DELIVERY_STEER, META_DELIVERY, META_PROMPT_ID, META_STEERED_INTO};
    use crate::{AcpRuntime, AcpRuntimeGuard, locked};

    const MCP_SERVER: &str = "deploys";
    const INTERRUPTED_TASK: &str = "task-7";
    const MCP_ANSWER: &str = "main";
    const ELICITATION_METHOD: &str = "elicitation/create";
    const ANSWER_CHANNEL_CLEAR: &str =
        "an MCP answer must never reach the session's answer channel";
    const PROMPT_TEXT: &str = "rename foo to bar";
    const STEER_TEXT: &str = "rename baz too";
    const STEER_PROMPT_ID: &str = "steer-prompt";
    const TURN_RUN: u64 = 1;
    const MAX_TOKENS: &str = "max_tokens";
    const END_MARKER: &str = "end of events";
    const ANSWERED_ONCE: &str = "a prompt is answered exactly once";
    const MCP_COMMAND: &str = "deploys-mcp";
    const REMOTE_PLATFORM: &str = "linux";
    const WAL_SUFFIX: &str = "-wal";
    const SHM_SUFFIX: &str = "-shm";
    const STRUCTURED_CALL: &str = "structured-call";
    const STRUCTURED_TEXT: &str = "λ\n";
    const LINKED_FILE: &str = "notes.md";
    const LINKED_DIRECTORY: &str = "project";
    const PERMISSION_COMMAND: &str = "cargo test";
    const PERMISSION_PROGRESS: &str = "adopted permission progress";

    fn live_policy(test: &mut TestServer, paused: bool) -> Arc<Mutex<RemotePolicy>> {
        let policy = Arc::new(Mutex::new(RemotePolicy {
            connection: ConnectionPolicy {
                allow_new_sessions: true,
                roots: vec![test.session().cwd.clone()],
                tui_cwd: None,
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
    #[test_case(QUEUE_ADMISSION; "queue_admission")]
    #[test_case(QUEUE_DELIVERY; "queue_delivery")]
    #[test_case(controls::WORKFLOW_CONTROL; "workflow")]
    #[test_case(controls::AUTOMATION_CONTROL; "automation")]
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
    fn a_paused_connection_can_read_its_adopted_session(method: &str) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let _policy = live_policy(&mut test, true);
        let params = if method == SESSION_LIST {
            json!({})
        } else {
            json!({ "sessionId": test.sid, "cwd": test.session().cwd, "mcpServers": [] })
        };
        test.server
            .handle_message(request(PROMPT_ID, method, params));
        if method == QUEUE_LIST {
            let SessionRequest::Command(SessionCommand::Queue(QueueRequest::List { reply })) =
                control_request(&requests)
            else {
                panic!("{QUEUE_LIST}");
            };
            reply.send(Ok(QueueListing {
                revision: TURN_RUN,
                delivery: Default::default(),
                entries: Vec::new(),
            }));
        }
        let response = test.awaited_message();
        assert!(response["error"].is_null(), "{response}");
    }

    #[test_case(true; "native_wins_after_resend")]
    #[test_case(false; "resumed_browser_wins_and_duplicate_is_ignored")]
    fn a_paused_permission_answer_is_refused_without_settling_the_native_card(native_wins: bool) {
        smol::block_on(async {
            let mut test = Box::new(TestServer::with_session());
            let _requests = test.adopt_session_control();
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
            let dismissed = settled(PERMISSION_PROGRESS, test.frames.recv_async())
                .await
                .unwrap()
                .message();
            assert_eq!(
                dismissed["method"],
                if native_wins {
                    CANCEL_REQUEST_METHOD
                } else {
                    REQUEST_RESOLVED_METHOD
                }
            );
            assert_eq!(dismissed["params"]["requestId"], id);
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

    fn read(id: i64, sid: &SessionId) -> Value {
        request(
            id,
            SESSION_READ,
            json!({"sessionId": sid, "cwd": project_dir()}),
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

    /// Replaces the stub agent's input channel with one the test can read.
    fn agent_inputs(test: &mut TestServer) -> Receiver<AgentInput> {
        let (input_tx, inputs) = flume::unbounded();
        test.session_mut().headless_mut().input_tx = input_tx;
        inputs
    }

    fn pending_permission(
        manager: Arc<PermissionManager>,
        request_id: &str,
        scope: &str,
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
                    &CancelToken::none(),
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
            tool_call_id: request_id.into(),
        }
    }

    #[test_case(true; "native_wins")]
    #[test_case(false; "acp_wins")]
    fn adopted_permissions_resolve_every_card_with_the_brokers_winner(native_wins: bool) {
        smol::block_on(async {
            let mut test = Box::new(TestServer::with_session());
            let _requests = test.adopt_session_control();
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
            let by = if native_wins {
                assert!(manager.answer(CAUDRA_REQUEST_ID, PermissionAnswer::Deny));
                Answerer::User
            } else {
                test.server.server.handle_response(other, &allow_once(id));
                Answerer::Controller {
                    label: format!("ACP {other}"),
                }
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
            for frames in [&test.frames, &other_frames] {
                let dismissed = settled(PERMISSION_PROGRESS, frames.recv_async())
                    .await
                    .unwrap()
                    .message();
                assert_eq!(dismissed["method"], REQUEST_RESOLVED_METHOD);
                assert_eq!(dismissed["params"]["requestId"], id);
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

    #[test_case(Some(TURN_RUN), true; "matching_pump_run")]
    #[test_case(Some(TURN_RUN + 1), false; "stale_pump_run")]
    #[test_case(None, true; "legacy_without_run_id")]
    fn spawned_cancel_fences_only_explicit_run_ids(run: Option<u64>, cancels: bool) {
        let mut test = TestServer::with_session();
        let (cancelled, cancellations) = flume::unbounded();
        test.session_mut().headless_mut().cancel_tx = cancelled;
        {
            let mut pending = locked(&test.session().pending);
            pending.announced_run = Some(TURN_RUN);
            pending.prompt = Some(owed(PROMPT_ID));
        }
        test.server.handle_message(request(
            SECOND_PROMPT_ID,
            SESSION_CANCEL_FENCED,
            json!({"sessionId": test.sid, "_meta": {"caudra": {"runId": run}}}),
        ));
        let response = test.next_message();
        let expected = if cancels {
            json!({"status": "cancelled", "runId": TURN_RUN})
        } else {
            json!({"status": "stale", "currentRunId": TURN_RUN})
        };
        assert_eq!(response["result"]["_meta"]["caudra"]["cancel"], expected);
        assert_eq!(cancellations.try_recv().is_ok(), cancels);
        assert_eq!(
            locked(&test.session().pending)
                .prompt
                .as_ref()
                .unwrap()
                .cancelled,
            cancels
        );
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
        Envelope {
            event,
            task: None,
            subagent: None,
            run_id: TURN_RUN,
            workflow: None,
        }
    }

    fn done(reason: DoneReason) -> AgentEvent {
        AgentEvent::Done {
            usage: TokenUsage::default(),
            num_turns: 1,
            reason,
        }
    }

    /// The session's agent events come from the returned sender, and its
    /// pump answers prompts the way a live session does.
    fn pumped(test: &mut TestServer) -> EnvelopeSender {
        let (event_tx, _, events) = SessionEvents::channel(Default::default());
        let mut pump = test.session_mut().event_pump(no_server(), None);
        pump.events = events;
        pump.spawn();
        event_tx
    }

    /// Replaces the stub agent's stop channel with one the test can read.
    fn agent_stops(test: &mut TestServer) -> Receiver<()> {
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
        let events = pumped(&mut test);
        test.server.handle_message(prompt(PROMPT_ID, &sid));
        inputs.try_recv().expect("the agent took the prompt");

        test.server.handle_message(cancelling);

        assert_eq!(stops.try_recv(), Ok(()), "the agent is stopped");
        events.send(turn_event(done(DoneReason::EndTurn))).unwrap();
        let answered = test.frames.recv().unwrap().message();
        assert_eq!(answered["id"], PROMPT_ID);
        assert_eq!(answered["result"]["stopReason"], CANCELLED);
        assert_eq!(owed_request(&test.session().pending), None);
        events
            .send(turn_event(AgentEvent::TextDelta {
                text: END_MARKER.into(),
            }))
            .unwrap();
        let next = test.frames.recv().unwrap().message();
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
    /// behind the client's back, and answered at once.
    #[test]
    fn a_cancel_before_the_agent_took_the_prompt_withdraws_and_answers_it() {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);
        test.session_mut().headless_mut().pending_inputs = PendingInputs::new(inputs.clone());
        let sid = test.sid.clone();

        test.server.handle_message(prompt(PROMPT_ID, &sid));
        test.server.handle_message(cancel(&sid));

        let answered = test.next_message();
        assert_eq!(answered["id"], PROMPT_ID);
        assert_eq!(answered["result"]["stopReason"], CANCELLED);
        assert!(answered["result"]["_meta"][META_NAMESPACE][META_PROMPT_ID].is_string());
        assert!(inputs.is_empty(), "the prompt never reaches the agent");
        assert_eq!(owed_request(&test.session().pending), None);
        assert!(test.frames.is_empty(), "{ANSWERED_ONCE}");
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

    /// Replaces the stub agent's steering queue with one the test drains as
    /// the agent's next boundary would.
    fn agent_steering(test: &mut TestServer) -> SteeringQueueReceiver {
        let (steering, boundary) = steering_queue();
        test.session_mut().headless_mut().steering = steering;
        boundary
    }

    fn taken_steer(boundary: &SteeringQueueReceiver) -> (QueueItemId, String) {
        match boundary.poll() {
            Some(ExtractedCommand::Interrupt(input, _, id)) => (id, input.message),
            _ => panic!("one steer waits at the boundary"),
        }
    }

    fn answers(test: &TestServer, count: usize) -> Vec<Value> {
        (0..count)
            .map(|_| test.frames.recv().unwrap().message())
            .collect()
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
        let boundary = agent_steering(&mut test);
        let sid = test.sid.clone();
        let events = pumped(&mut test);
        test.server.handle_message(prompt(PROMPT_ID, &sid));

        test.server.handle_message(steer(SECOND_PROMPT_ID, &sid));

        assert!(test.frames.is_empty(), "a steer is answered with its turn");
        assert_eq!(inputs.len(), 1, "a steer starts no turn of its own");
        let (item, message) = taken_steer(&boundary);
        assert_eq!(message, STEER_TEXT);
        events
            .send(turn_event(AgentEvent::QueueItemConsumed {
                id: item,
                message_id: None,
                text: message,
                images: Vec::new(),
            }))
            .unwrap();
        events
            .send(turn_event(done(DoneReason::MaxTokens)))
            .unwrap();

        let [echoed, prompted, steered] = answers(&test, 3).try_into().unwrap();
        assert_steer_echo(&echoed);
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

    /// A steer the turn ended before taking starts the next turn, which owes
    /// it the answer.
    #[test]
    fn a_steer_the_turn_never_took_starts_the_next_turn() {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);
        let boundary = agent_steering(&mut test);
        let sid = test.sid.clone();
        let events = pumped(&mut test);
        test.server.handle_message(prompt(PROMPT_ID, &sid));
        test.server.handle_message(steer(SECOND_PROMPT_ID, &sid));
        assert_eq!(inputs.try_recv().unwrap().message, PROMPT_TEXT);

        events.send(turn_event(done(DoneReason::EndTurn))).unwrap();

        let [prompted] = answers(&test, 1).try_into().unwrap();
        assert_eq!(prompted["id"], PROMPT_ID);
        assert_eq!(inputs.recv().unwrap().message, STEER_TEXT);
        assert!(boundary.poll().is_none(), "the steer left the queue");
        assert_eq!(
            owed_request(&test.session().pending),
            Some(RequestId::Number(SECOND_PROMPT_ID))
        );
        events.send(turn_event(done(DoneReason::EndTurn))).unwrap();
        let [echoed, steered] = answers(&test, 2).try_into().unwrap();
        assert_steer_echo(&echoed);
        assert_eq!(steered["id"], SECOND_PROMPT_ID);
        assert_eq!(
            steered["result"]["_meta"][META_NAMESPACE][META_PROMPT_ID],
            STEER_PROMPT_ID
        );
    }

    #[test]
    fn a_steer_with_no_turn_running_is_a_prompt() {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);
        let sid = test.sid.clone();

        test.server.handle_message(steer(PROMPT_ID, &sid));

        assert_eq!(inputs.try_recv().unwrap().message, STEER_TEXT);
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

        assert_eq!(inputs.try_recv().unwrap().message, PROMPT_TEXT);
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
        assert_eq!(inputs.len(), 1);
        assert_eq!(
            owed_request(&test.session().pending),
            Some(RequestId::Number(PROMPT_ID))
        );
    }

    #[test]
    fn a_prompt_the_agent_cannot_take_is_not_left_owed() {
        let mut test = TestServer::with_session();
        test.server.handle_message(prompt(PROMPT_ID, &test.sid));
        assert_eq!(error_of(&test.next_message()).1, SESSION_ENDED);
        assert_eq!(owed_request(&test.session().pending), None);
    }

    #[test_case(request(PROMPT_ID, SESSION_NEW, json!({"cwd": project_dir(), "mcpServers": []})) ; "new")]
    #[test_case(load(PROMPT_ID, &SessionId::from(UNKNOWN_SESSION)) ; "load")]
    #[test_case(prompt(PROMPT_ID, &SessionId::from(UNKNOWN_SESSION)) ; "prompt")]
    #[test_case(read(PROMPT_ID, &SessionId::from(UNKNOWN_SESSION)) ; "read")]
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
    fn an_adopted_load_uses_live_history_while_another_controller_keeps_receiving() {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let mirror = match &test.session().owner {
            Owner::Adopted { resources, .. } => Arc::clone(&resources.live.load().history),
            _ => unreachable!(),
        };
        let mut history = History::default().with_mirror(mirror);
        let events = test.session().owner.events().clone();
        test.session_mut().cwd = PathBuf::from(project_dir());
        let held = HeldStarts::hold(Arc::get_mut(&mut test.server.params).unwrap(), |_, step| {
            step == StartStep::ReadingHistory
        });
        test.session_mut().start_pump(no_server(), None);
        let sid = test.sid.clone();
        let (loader, frames) = test.connect();
        test.server
            .server
            .handle_message(loader, load(PROMPT_ID, &sid));
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::List { reply })) =
            control_request(&requests)
        else {
            panic!("expected the owner's queue in the live load");
        };
        let queued = QueueItemId::new();
        reply.send(Ok(QueueListing {
            revision: TURN_RUN,
            delivery: Default::default(),
            entries: vec![QueueEntrySnapshot {
                id: queued,
                message_id: None,
                lane: QueueLane::Interrupt,
                controller: None,
                summary: PROMPT_TEXT.into(),
                editing: false,
            }],
        }));
        let reading = held.next();
        let group = CaudraId::generate();
        history.push_in(Message::user(PROMPT_TEXT.to_owned()), group);
        events
            .publish(Envelope {
                event: AgentEvent::UserExchangeAdmitted { group_id: group },
                run_id: TURN_RUN,
                subagent: None,
                workflow: None,
                task: None,
            })
            .unwrap();
        let native_echo = test.awaited_message();
        assert_eq!(
            native_echo["params"]["update"]["content"]["text"],
            PROMPT_TEXT
        );
        assert!(frames.is_empty());
        drop(reading);
        test.settle_next();
        let loaded: Vec<_> = frames.drain().map(|frame| frame.message()).collect();
        let echoes: Vec<_> = loaded
            .iter()
            .filter(|frame| frame["params"]["update"]["sessionUpdate"] == USER_MESSAGE_CHUNK)
            .collect();
        assert_eq!(echoes.len(), 1);
        assert_eq!(
            echoes[0]["params"]["update"]["messageId"],
            group.to_string()
        );
        assert!(
            loaded
                .iter()
                .any(|frame| frame["id"] == PROMPT_ID && frame.get("result").is_some())
        );
        assert_eq!(test.server.sessions.len(), 1);
        let response = loaded
            .iter()
            .find(|frame| frame["id"] == PROMPT_ID)
            .unwrap();
        assert_eq!(
            response["result"]["_meta"][META_NAMESPACE][META_QUEUE],
            json!({
                "revision": TURN_RUN,
                "delivery": "separate",
                "items": [{"id": queued, "messageId": null, "lane": "interrupt", "controller": null, "summary": PROMPT_TEXT, "editing": false}],
            })
        );

        let later = CaudraId::generate();
        history.push_in(Message::user(PROMPT_TEXT.to_owned()), later);
        events
            .publish(Envelope {
                event: AgentEvent::UserExchangeAdmitted { group_id: later },
                run_id: TURN_RUN,
                subagent: None,
                workflow: None,
                task: None,
            })
            .unwrap();
        let native_echo = test.awaited_message();
        let live_echo = frames.recv_timeout(FRAME_TIMEOUT).unwrap().message();
        assert_eq!(
            native_echo["params"]["update"]["messageId"],
            later.to_string()
        );
        assert_eq!(
            live_echo["params"]["update"]["messageId"],
            later.to_string()
        );
        assert!(frames.is_empty());
    }

    #[test]
    fn an_adopted_load_cannot_succeed_without_the_owner_queue_view() {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        test.server.handle_message(load(PROMPT_ID, &test.sid));
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::List { reply })) =
            control_request(&requests)
        else {
            panic!("expected the owner's queue in the live load");
        };
        reply.send(Err(ControlError::Closed));
        test.settle_next();
        let refused = test.next_message();
        assert_eq!(refused["id"], PROMPT_ID);
        assert_eq!(refused["error"]["message"], SESSION_ENDED);
        assert_eq!(
            test.next_message()["method"],
            crate::outbound::BOUNDARY_METHOD
        );
        assert!(!test.session().outbound.attached(ConnectionId::TEST));
        assert!(requests.is_empty());
    }

    #[test]
    fn an_adopted_load_refuses_a_generation_changed_during_capture() {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let events = test.session().owner.events().clone();
        let held = HeldStarts::hold(Arc::get_mut(&mut test.server.params).unwrap(), |_, step| {
            step == StartStep::ReadingHistory
        });
        let sid = test.sid.clone();
        test.server.handle_message(load(PROMPT_ID, &sid));
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::List { reply })) =
            control_request(&requests)
        else {
            panic!("expected the owner's queue in the live load");
        };
        reply.send(Ok(QueueListing {
            revision: TURN_RUN,
            delivery: Default::default(),
            entries: Vec::new(),
        }));
        let reading = held.next();
        events.reset(None, TURN_RUN + 1, 0);
        drop(reading);
        test.settle_next();
        let refused = test.next_message();
        assert_eq!(refused["id"], PROMPT_ID);
        assert_eq!(
            refused["error"],
            serde_json::to_value(replay_changed()).unwrap()
        );
        assert_eq!(
            test.next_message()["method"],
            crate::outbound::BOUNDARY_METHOD
        );
        assert!(!test.session().outbound.attached(ConnectionId::TEST));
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
        let (input, inputs) = flume::unbounded();
        test.session_mut().headless_mut().input_tx = input;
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
        assert!(
            inputs.is_empty(),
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
            saved
                .record(TURN_RUN, || {
                    let mut stored: StoredSession = SessionDatabase::open_read_only(&state_dir())
                        .unwrap()
                        .load(id)
                        .unwrap();
                    stored.replace_messages(history_items(&[
                        Message::user(PROMPT_TEXT.into()),
                        Message::user(STEER_TEXT.into()),
                    ]));
                    stored.save(&state_dir()).unwrap();
                    Ok::<_, AcpError>(())
                })
                .unwrap();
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

    /// Reading a stored session replays it and answers without taking its
    /// lease or starting it, so one another process holds still shows.
    #[test]
    fn reading_a_session_another_process_holds_replays_it_as_stored() {
        let mut test = TestServer::initialized();
        let id = CaudraId::generate();
        store_history(id);
        let _held_elsewhere = SessionLease::acquire(&state_dir(), id).unwrap();
        let sid = stored_sid(id);

        test.server.handle_message(read(PROMPT_ID, &sid));

        let replayed = test.frames.recv().unwrap().message();
        assert_eq!(replayed["params"]["sessionId"], sid.0.as_ref());
        assert_eq!(replayed["params"]["update"]["content"]["text"], PROMPT_TEXT);
        let answer = test.frames.recv().unwrap().message();
        assert_eq!(
            (answer["id"].as_i64(), &answer["result"]),
            (Some(PROMPT_ID), &json!({}))
        );
        assert!(test.server.sessions.is_empty(), "a read starts no session");
    }

    #[test_case(UNKNOWN_SESSION.to_owned() ; "not_a_session_id")]
    #[test_case(stored_sid(CaudraId::generate()).0.to_string() ; "never_stored")]
    fn reading_a_session_nobody_stored_is_resource_not_found(sid: String) {
        let test = TestServer::initialized();
        let mut server = test.server;
        server.handle_message(read(PROMPT_ID, &SessionId::from(sid)));

        let answer = test.frames.recv().unwrap().message();
        assert_eq!(error_of(&answer).0, i32::from(ErrorCode::ResourceNotFound));
    }

    const CLOSE_ID: i64 = 21;
    const OUTSIDE: &str = "/outside";
    const RELATIVE: &str = "relative/dir";

    fn close(id: i64, method: &str, sid: &SessionId) -> Value {
        request(id, method, json!({"sessionId": sid}))
    }

    fn store_history(sid: CaudraId) {
        store_prompt(sid, PROMPT_TEXT);
    }

    fn store_prompt(sid: CaudraId, text: &str) {
        store_messages(sid, &[Message::user(text.into())]);
    }

    fn store_messages(sid: CaudraId, messages: &[Message]) {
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

    const VIEW_CALL: &str = "toolu_view";
    const TOOL_CALL_UPDATE: &str = "tool_call";

    /// A read shows a stored call by the kind a running session registers
    /// its tool as, though it starts no runtime to register it.
    #[test]
    fn reading_a_session_shows_its_calls_by_their_registered_kind() {
        let mut test = TestServer::initialized();
        let tools = ToolRegistry::default();
        native::register(&tools, FeatureFlags::all()).unwrap();
        let params = Arc::get_mut(&mut test.server.params).expect("the server's own params");
        params.stored_tools = Arc::new(tools);
        let id = CaudraId::generate();
        let call = ContentBlock::tool_use(VIEW_CALL, VIEW_IMAGE_TOOL_NAME, json!({}));
        let viewed = Message {
            role: Role::Assistant,
            content: vec![call],
            ..Default::default()
        };
        store_messages(id, &[Message::user(PROMPT_TEXT.into()), viewed]);

        test.server.handle_message(read(PROMPT_ID, &stored_sid(id)));

        let carried = through_answer(&test.frames, PROMPT_ID);
        let call = carried
            .iter()
            .find(|message| message["params"]["update"]["sessionUpdate"] == TOOL_CALL_UPDATE)
            .expect("the stored call is replayed");
        assert_eq!(call["params"]["update"]["toolCallId"], VIEW_CALL);
        assert_eq!(call["params"]["update"]["kind"], "read");
    }

    /// A read writes nothing: it shows a session while another process holds
    /// the store's write lock, and marks the session opened by nobody.
    #[test]
    fn reading_a_session_writes_nothing_to_the_store() {
        let mut test = TestServer::initialized();
        let id = CaudraId::generate();
        store_history(id);
        let mut writer = Connection::open(state_dir().path().join(SESSIONS_DB_FILE)).unwrap();
        let writing = writer
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();

        test.server.handle_message(read(PROMPT_ID, &stored_sid(id)));
        let carried = through_answer(&test.frames, PROMPT_ID);
        drop(writing);

        assert_eq!(carried.last().unwrap()["result"], json!({}), "{carried:?}");
        let facts = SessionDatabase::open(&state_dir())
            .unwrap()
            .session_facts(None)
            .unwrap();
        let [read] = facts.as_slice() else {
            panic!("{facts:?}");
        };
        assert_eq!(read.last_opened_at, None);
    }

    /// A store a read cannot open yet, as while its sidecars are half there,
    /// is an internal error, not a session that does not exist.
    #[test]
    fn a_read_of_a_store_it_cannot_open_is_internal() {
        let mut test = TestServer::initialized();
        let id = CaudraId::generate();
        store_history(id);
        let database = state_dir().path().join(SESSIONS_DB_FILE);
        let sidecar = |suffix: &str| {
            let mut path = database.clone().into_os_string();
            path.push(suffix);
            PathBuf::from(path)
        };
        File::create(sidecar(WAL_SUFFIX)).unwrap();
        let _ = fs::remove_file(sidecar(SHM_SUFFIX));

        test.server.handle_message(read(PROMPT_ID, &stored_sid(id)));

        let answer = through_answer(&test.frames, PROMPT_ID);
        assert_eq!(
            error_of(answer.last().unwrap()).0,
            i32::from(ErrorCode::InternalError)
        );
    }

    /// A read places a session that recorded no absolute directory in
    /// `cwd`, so a relative one is refused before anything is read.
    #[test]
    fn a_read_in_a_relative_directory_is_invalid_params() {
        let mut test = TestServer::initialized();
        let params = Arc::get_mut(&mut test.server.params).expect("the server's own params");
        let counted = HeldStarts::count(params);
        let id = CaudraId::generate();
        store_history(id);

        test.server.handle_message(request(
            PROMPT_ID,
            SESSION_READ,
            json!({"sessionId": stored_sid(id), "cwd": RELATIVE}),
        ));

        let refused = test.next_message();
        assert_eq!(
            refused["error"]["code"],
            i32::from(ErrorCode::InvalidParams)
        );
        assert_eq!(refused["error"]["data"], RELATIVE_CWD);
        assert_eq!([counted.sized(), counted.reads()], [0, 0]);
    }

    /// A read admitted beside one whose stored conversation then fills its
    /// connection's budget is refused once it reads its own stored size,
    /// without reading its conversation.
    #[test]
    fn a_read_its_connection_has_no_room_for_once_sized_is_refused_unread() {
        let mut test = TestServer::initialized();
        let [filling, small] = [CaudraId::generate(), CaudraId::generate()];
        let params = Arc::get_mut(&mut test.server.params).expect("the server's own params");
        let held = HeldStarts::hold(params, move |id, step| {
            step == StartStep::SizingStored || (id == filling && step == StartStep::ReadingHistory)
        });
        store_prompt(filling, &"x".repeat(LOAD_ADMITTED_BYTES));
        store_prompt(small, PROMPT_TEXT);
        let (stalled, frames) = test.connect_within(LOAD_ADMITTED_BYTES);

        Server::handle_message(
            &mut test.server,
            stalled,
            read(ADMITTED_ID, &stored_sid(filling)),
        );
        let sizing_filling = held.next();
        Server::handle_message(
            &mut test.server,
            stalled,
            read(REFUSED_ID, &stored_sid(small)),
        );
        let sizing_small = held.next();
        drop(sizing_filling);
        let reading_filling = held.next();
        drop(sizing_small);
        let refused = through_answer(&frames, REFUSED_ID);
        assert_eq!(refused.len(), 1, "the refused read sends nothing");
        assert_eq!(refused[0]["error"]["code"], TRY_AGAIN_ERROR_CODE);
        assert_eq!(held.reads(), 1, "the refused read read nothing");
        drop(reading_filling);

        let filled = through_answer(&frames, ADMITTED_ID);
        assert_eq!(filled.last().unwrap()["result"], json!({}));
    }

    /// A read sized while its connection had room is refused once what it
    /// read finds that room taken meanwhile, and sends nothing of it.
    #[test]
    fn a_read_its_connection_has_no_room_for_once_read_is_refused() {
        let mut test = TestServer::initialized();
        let [small, filling] = [CaudraId::generate(), CaudraId::generate()];
        let params = Arc::get_mut(&mut test.server.params).expect("the server's own params");
        let held = HeldStarts::hold(params, move |id, step| {
            id == small && step == StartStep::ReadingHistory
        });
        store_prompt(small, PROMPT_TEXT);
        store_prompt(filling, &"x".repeat(LOAD_ADMITTED_BYTES));
        let (stalled, frames) = test.connect_within(LOAD_ADMITTED_BYTES);

        Server::handle_message(
            &mut test.server,
            stalled,
            read(REFUSED_ID, &stored_sid(small)),
        );
        let reading_small = held.next();
        Server::handle_message(
            &mut test.server,
            stalled,
            read(ADMITTED_ID, &stored_sid(filling)),
        );
        let filled = through_answer(&frames, ADMITTED_ID);
        drop(reading_small);
        let refused = through_answer(&frames, REFUSED_ID);

        assert_eq!(filled.last().unwrap()["result"], json!({}));
        assert_eq!(refused.len(), 1, "the refused read sends nothing of it");
        assert_eq!(refused[0]["error"]["code"], TRY_AGAIN_ERROR_CODE);
    }

    #[test]
    fn closing_answers_the_owed_prompt_then_forgets_the_session() {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();
        locked(&test.session().pending).prompt = Some(owed(PROMPT_ID));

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
        let (input_tx, _inputs) = flume::unbounded();
        test.session_mut().headless_mut().input_tx = input_tx;
        if beside {
            let (other, _) = test.connect();
            let connection = test.server.reach(other).unwrap().clone();
            test.session().outbound.join(&connection);
        }

        test.server.handle_message(prompt(PROMPT_ID, &test.sid));

        let pending = locked(&test.session().pending);
        assert_eq!(
            !pending.prompt.as_ref().unwrap().echo.updates.is_empty(),
            beside
        );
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
    #[test_case(SESSION_READ ; "read")]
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

    fn stored_sid(id: CaudraId) -> SessionId {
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
        let [past, next] = [CaudraId::generate(), CaudraId::generate()];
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
        let [past, next] = [CaudraId::generate(), CaudraId::generate()];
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
        let stored = CaudraId::generate();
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
        let stored = CaudraId::generate();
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
        params.runtime_resolver = Arc::new(|_, _| Err(NO_RUNTIME.into()));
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
        params.runtime_resolver = Arc::new(move |_, _| {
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
        test.server.model_specs = vec![OFFLINE_SPEC.to_owned()];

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
            let (input_tx, inputs) = flume::unbounded();
            let Some(SessionSlot::Active(state)) = test.server.sessions.get_mut(&other) else {
                panic!("the other session is active");
            };
            state.headless_mut().input_tx = input_tx;
            inputs
        };
        test.server.handle_message(prompt(SECOND_PROMPT_ID, &other));
        assert_eq!(inputs.len(), 1, "the other session still takes prompts");
    }

    /// A server whose new session failed past resolving a remote runtime that
    /// `guard` guards, since its client asked for MCP servers there.
    fn failed_past_its_runtime(
        guard: impl Fn() -> Box<dyn AcpRuntimeGuard> + Send + Sync + 'static,
    ) -> TestServer {
        let mut test = TestServer::initialized();
        let params = Arc::get_mut(&mut test.server.params).expect("the server's own params");
        params.runtime_resolver = Arc::new(move |_, _| {
            Ok(AcpRuntime {
                guard: Some(guard()),
                remote_environment: Some(RemoteEnvironment {
                    cwd: project_dir().into(),
                    platform: REMOTE_PLATFORM.into(),
                }),
                ..Default::default()
            })
        });
        let server = json!({"name": MCP_SERVER, "command": MCP_COMMAND, "args": [], "env": []});
        test.server.handle_message(request(
            PROMPT_ID,
            SESSION_NEW,
            json!({"cwd": project_dir(), "mcpServers": [server]}),
        ));
        test.settle_next();
        test
    }

    #[test]
    fn a_start_that_fails_past_its_runtime_shuts_it_down_once() {
        let stops = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&stops);
        let test = failed_past_its_runtime(move || Box::new(CountingGuard(Arc::clone(&counted))));

        assert_eq!(test.next_message()["error"]["data"], REMOTE_SESSION_SERVERS);
        assert!(test.server.sessions.is_empty(), "the session is let go");
        assert_eq!(stops.load(Ordering::SeqCst), 1);
        assert!(test.server.failed.is_empty());
    }

    #[test]
    fn a_failed_start_keeps_a_runtime_that_would_not_stop() {
        let test = failed_past_its_runtime(|| Box::new(RefusingGuard));

        assert_eq!(test.next_message()["error"]["data"], REMOTE_SESSION_SERVERS);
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
    const EFFORT_HIGH: &str = "high";
    const YOLO: &str = "yolo";

    fn set_option(sid: &SessionId, config_id: &str, value: Value) -> Value {
        let mut params = json!({"sessionId": sid, "configId": config_id});
        if let (Some(params), Value::Object(value)) = (params.as_object_mut(), value) {
            params.extend(value);
        }
        request(PROMPT_ID, SESSION_SET_CONFIG_OPTION, params)
    }

    /// A session on a model with known levels, whose agent takes model
    /// switches, and whose Plan mode needs no plan allocated.
    fn reasoning_session() -> (TestServer, Receiver<Model>) {
        let mut test = TestServer::with_session();
        let (model_tx, models) = flume::unbounded();
        let session = test.session_mut();
        session.headless_mut().model_tx = model_tx;
        session.model = effort_model(&LEVELS, true);
        session.plan = Some(PlanTarget::Local(PathBuf::from(PLAN_FILE)));
        (test, models)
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

    #[test]
    fn an_unchanged_option_is_answered_but_not_announced_again() {
        let (mut test, _models) = reasoning_session();
        let sid = test.sid.clone();
        let choose_yolo =
            || set_option(&sid, methods::PERMISSIONS_CONFIG_ID, json!({"value": YOLO}));

        test.server.handle_message(choose_yolo());
        assert_eq!(
            session_update_kind(&test.next_message()),
            CONFIG_OPTION_UPDATE
        );
        test.next_message();
        test.server.handle_message(choose_yolo());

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

        assert_eq!(models.try_recv().unwrap().spec(), OFFLINE_SPEC);
        assert_eq!(test.session().model.spec(), OFFLINE_SPEC);
    }

    #[test]
    fn the_next_prompt_runs_on_the_chosen_effort_and_fast_mode() {
        let mut test = TestServer::with_session();
        let inputs = agent_inputs(&mut test);
        let model = Model::from_spec(FAST_SPEC).unwrap();
        let level = ThinkingConfig::choices(&model)
            .pop()
            .expect("a fast model reasons");
        let session = test.session_mut();
        session.model = model;
        session.boolean_options = true;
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
            assert_eq!(
                session_update_kind(&test.next_message()),
                CONFIG_OPTION_UPDATE
            );
            assert!(test.next_message()["error"].is_null());
        }
        test.server.handle_message(prompt(SECOND_PROMPT_ID, &sid));

        let input = inputs.try_recv().unwrap();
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
            tui_cwd: None,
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

        let taken = inputs.try_recv().ok().map(|input| input.mentions);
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
