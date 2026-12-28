//! One agent turn inside a computer's guest, on the provider and tools the host hands in.
//!
//! The turn reaches nothing the host did not name: no model resolution, accounts, plugins,
//! memory, hooks, peers, background work or side requests, and only the MCP servers the user
//! picked. A conversation that no longer fits is
//! summarized by the same model, through the same provider. Every provider failure ends the turn
//! without a retry, except that a summary too long for the model is asked for again on less. Under
//! [`Access::ReadOnly`] only calls whose effect only reads run and a permission prompt is denied.
//! Under [`Access::Ask`] each prompt waits for the owner, and every change prompts. Picking a
//! server is the consent to its tools: they run without a prompt whatever the access.
//! The session row is created or matched to its enrollment before the model is asked. The history
//! is saved before every model request, which is refused when the save fails, and again before
//! [`run_turn`] returns.

pub mod limits;
pub mod servers;

use std::fs;
use std::iter;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use caudra_config::limits::Refusal;
use caudra_config::spaces::SpaceContext;
use caudra_config::{CacheWarmingMode, ModelPolicy, ProfileToolPolicy, ResumeInterrupted};
use caudra_providers::model::Model;
use caudra_providers::provider::{BoxFuture, Provider};
use caudra_providers::{
    CacheKey, HistoryProjectionError, Message, ModelInfo, ProviderEvent, ReasoningTransport,
    RequestOptions, StreamResponse, TokenUsage, active_history_items, resolve_history_head,
};
use caudra_storage::StateDir;
use caudra_storage::computer_history::{self, Binding, HistoryError, Retention};
use caudra_storage::id::{SessionId, SessionRef};
use caudra_storage::now_epoch;
use caudra_storage::sessions::{SessionCursor, SessionDatabase, SessionError, SessionLease};
use caudra_storage::spaces::GENERAL;
use flume::{Receiver, Sender, TrySendError};
use futures_lite::future;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tracing::warn;

use self::limits::{Check, GuestLevel, HubGuard};
use crate::agent::{
    Agent, AgentParams, AgentRunParams, History, HistorySnapshot, ProjectedCallIds, SessionCallIds,
    SharedHistory, build_system_prompt, environment_block,
};
use crate::cancel::{CancelMap, CancelToken};
use crate::mcp::{McpHandle, McpSession};
use crate::memory::collections::Collections;
use crate::permissions::{PermissionAnswer, PermissionManager, PermissionRequest};
use crate::prompt::ResolvedSlots;
use crate::prompt::profile::{BUILTIN_PROFILE_NAME, PromptProfileCatalog};
use crate::session::persist::SessionRecord;
use crate::tools::native::mcp_code;
use crate::tools::{
    DescriptionContext, FILE_APPLY_PATCH_TOOL_NAME, FILE_EDIT_TOOL_NAME, FILE_GLOB_TOOL_NAME,
    FILE_GREP_TOOL_NAME, FILE_INDEX_TOOL_NAME, FILE_READ_TOOL_NAME, FILE_WRITE_TOOL_NAME,
    FileReadTracker, PathLocks, SHELL_TOOL_NAME, SOURCE_CODE_CONTEXT_TOOL_NAME,
    SOURCE_CODE_REFS_TOOL_NAME, ToolAudience, ToolFilter, ToolRegistry,
};
use crate::types::ToolDoneEvent;
use crate::{
    AgentConfig, AgentError, AgentEvent, AgentInput, AgentMode, AnswerBroker, DoneReason, Envelope,
    EventSender, StoredSession, SubagentHistoryStore, ThinkingConfig, ToolOutputLines,
    load_stored_session_with_cursor, record_tool_call, template,
};

/// The tools that work on a computer's own files and processes. None reaches the web, another
/// computer, or the hub.
pub const COMPUTER_TOOL_NAMES: &[&str] = &[
    FILE_READ_TOOL_NAME,
    FILE_GLOB_TOOL_NAME,
    FILE_GREP_TOOL_NAME,
    FILE_WRITE_TOOL_NAME,
    FILE_EDIT_TOOL_NAME,
    FILE_APPLY_PATCH_TOOL_NAME,
    FILE_INDEX_TOOL_NAME,
    SHELL_TOOL_NAME,
    SOURCE_CODE_CONTEXT_TOOL_NAME,
    SOURCE_CODE_REFS_TOOL_NAME,
];
/// Turns past this many model requests end as [`TurnEnd::MaxTurns`], whatever the caller asks.
pub const MAX_TURNS: u32 = 64;
pub const MAX_PROMPT_BYTES: usize = 256 * 1024;
/// Streamed text past this many bytes is withheld from [`TurnEvent::Text`] and the turn sends
/// one [`TurnEvent::Truncated`]. The model's answer is still saved whole.
pub const MAX_STREAMED_TEXT_BYTES: usize = 256 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024;
pub const MAX_FAILURE_BYTES: usize = 1024;
/// How much of a call one [`Ask`] shows.
pub const MAX_ASK_BYTES: usize = 16 * 1024;
/// A shell line can read any file the guest's user can, so a turn that asks nobody has none.
const ASKS_FIRST: &[&str] = &[SHELL_TOOL_NAME];
const LEASE_WAIT: Duration = Duration::from_secs(5);
const RUN_ID: u64 = 1;
const PROVIDER_FAILED: &str = "The model request failed";
const TOO_LONG: &str = "The conversation is too long for the model";
const NOT_SAVED: &str = "The session could not be saved, so the model was not asked";

/// Whether the turn opens a new session or continues one this enrollment already holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    New,
    Resume,
}

/// What a turn's own tools may do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    #[default]
    ReadOnly,
    /// Anything the owner allows when asked.
    Ask,
}

/// A call that waits for the owner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ask {
    pub id: String,
    pub tool: String,
    pub scopes: Vec<String>,
    /// The call's input as JSON.
    pub input: String,
    /// Whether `scopes` or `input` leaves out part of the call.
    pub cut: bool,
}

impl Ask {
    fn new(request: PermissionRequest) -> Self {
        let mut ask = Self {
            id: request.id,
            tool: request.tool.to_string(),
            scopes: request.scopes,
            input: request.input.to_string(),
            cut: false,
        };
        ask.limit();
        ask
    }

    /// Cuts the call to [`MAX_ASK_BYTES`], and says so.
    pub fn limit(&mut self) {
        let mut left = MAX_ASK_BYTES;
        for text in iter::once(&mut self.input).chain(&mut self.scopes) {
            let kept = text.floor_char_boundary(left);
            self.cut |= kept < text.len();
            text.truncate(kept);
            left -= kept;
        }
        self.scopes.retain(|scope| !scope.is_empty());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Allow,
    /// Allows calls like this one until the turn ends.
    AllowTurn,
    Deny,
}

/// The owner's answer to the [`Ask`] called `id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub id: String,
    pub answer: Answer,
}

/// Running MCP servers and the names the user picked them by.
#[derive(Clone)]
pub struct PickedServers {
    pub names: Vec<String>,
    pub handle: McpHandle,
}

pub struct GuestTurn {
    pub model: Model,
    /// The only provider the turn sends requests to.
    pub provider: Arc<dyn Provider>,
    /// The tools the model may call, as far as `access` lets it.
    pub registry: Arc<ToolRegistry>,
    pub access: Access,
    /// The MCP servers the user picked, whose tools the model calls through `code`. Without them
    /// it has no `code`.
    pub mcp: Option<PickedServers>,
    /// The owner's answers under [`Access::Ask`].
    pub approvals: Receiver<Approval>,
    /// The limits of the computer's space. While there are any, each call waits until its
    /// [`Check`] is answered.
    pub limits: Vec<GuestLevel>,
    pub checks: Sender<Check>,
    /// An absolute, canonical directory the turn works in, which a resumed session must match.
    pub cwd: PathBuf,
    /// The guest's own state directory. An ephemeral one is refused.
    pub state_dir: StateDir,
    pub binding: Binding,
    /// Where the session's history is kept. [`Retention::Incognito`] is refused.
    pub retention: Retention,
    pub session: SessionId,
    pub start: Start,
    pub prompt: String,
    /// Clamped to `1..=`[`MAX_TURNS`].
    pub max_turns: u32,
    pub cancel: CancelToken,
    /// Receives what the turn streams. Events that find the channel full are dropped and
    /// counted in [`TurnOutcome::dropped_events`].
    pub events: Sender<TurnEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum TurnEvent {
    Text {
        text: String,
    },
    ToolStarted {
        id: String,
        name: String,
    },
    ToolFinished {
        id: String,
        name: String,
        failed: bool,
    },
    /// A call waits for an [`Approval`].
    Asked {
        ask: Ask,
    },
    /// A call that waited no longer does.
    Settled {
        id: String,
    },
    /// The conversation is being summarized so it fits the model. The summary is not streamed.
    Compacting,
    Truncated,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum TurnEnd {
    EndTurn,
    MaxTokens,
    MaxTurns,
    Cancelled,
    Refusal,
    /// What stopped the turn, at most [`MAX_FAILURE_BYTES`]. A provider's own error names only
    /// its kind and status, never the provider's text.
    Failed {
        message: String,
    },
}

#[derive(Debug)]
pub struct TurnOutcome {
    pub end: TurnEnd,
    /// The model's last answer, at most [`MAX_RESPONSE_BYTES`].
    pub text: Option<String>,
    pub usage: TokenUsage,
    pub dropped_events: u64,
}

#[derive(Debug, Error)]
pub enum TurnError {
    #[error("Incognito computer sessions are not supported")]
    Incognito,
    #[error("The working directory must be an absolute, canonical UTF-8 path")]
    Cwd,
    #[error("The prompt must be non-empty and at most {MAX_PROMPT_BYTES} bytes")]
    Prompt,
    #[error("The turn was cancelled before it started")]
    Cancelled,
    #[error("A session with this id already exists")]
    Exists,
    #[error("No session with this id matches this enrollment, directory and retention")]
    Mismatch,
    #[error(transparent)]
    History(#[from] HistoryError),
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Projection(#[from] HistoryProjectionError),
    #[error(transparent)]
    Space(#[from] Refusal),
}

/// The session as the guest stores it, saved from what the agent last committed.
struct Record {
    db: SessionDatabase,
    session: StoredSession,
    cursor: SessionCursor,
}

impl Record {
    fn save(&mut self, history: &HistorySnapshot) -> Result<(), TurnError> {
        if let Some(merge) = SessionRecord::new(&self.session).merge(history, None)? {
            merge.apply(&mut self.session, history);
        }
        self.session
            .set_conversation_state(history.messages.last().map(|item| item.id), None);
        self.session.updated_at = now_epoch();
        self.cursor = self.db.save(&self.session, Some(&self.cursor))?;
        Ok(())
    }
}

/// Runs one turn to its end. It reads and writes the guest's database on the calling thread, so
/// the caller gives it a thread of its own.
pub async fn run_turn(turn: GuestTurn) -> Result<TurnOutcome, TurnError> {
    let GuestTurn {
        model,
        provider,
        registry,
        access,
        mcp,
        approvals,
        limits,
        checks,
        cwd,
        state_dir,
        binding,
        retention,
        session: session_id,
        start,
        prompt,
        max_turns,
        cancel,
        events,
    } = turn;
    if retention == Retention::Incognito {
        return Err(TurnError::Incognito);
    }
    let cwd_text = trusted_cwd(&cwd)?;
    if prompt.trim().is_empty() || prompt.len() > MAX_PROMPT_BYTES {
        return Err(TurnError::Prompt);
    }
    if cancel.is_cancelled() {
        return Err(TurnError::Cancelled);
    }
    let _lease = SessionLease::acquire_within(&state_dir, session_id, LEASE_WAIT)?;
    let mut db = SessionDatabase::open(&state_dir)?;
    let limited = !limits.is_empty();
    let space = SpaceContext::enter(&state_dir, Some(session_id), GENERAL)?;
    let space = limits
        .into_iter()
        .try_fold(space, |space, level| level.hold(&space))?;
    let (mut session, cursor) = match start {
        Start::New => {
            if db.session_title(session_id)?.is_some() {
                return Err(TurnError::Exists);
            }
            let mut session = StoredSession::new(&model.spec(), &cwd_text);
            session.id = session_id;
            let cursor = db.create_computer_session(&session, &binding, retention)?;
            (session, cursor)
        }
        Start::Resume => {
            let stored = computer_history::retention(&db, &binding, session_id)?;
            let withdrawn = stored == Some(Retention::Hub) && retention == Retention::GuestOnly;
            if stored != Some(retention) && !withdrawn {
                return Err(TurnError::Mismatch);
            }
            let (session, cursor) = load_stored_session_with_cursor(session_id, &state_dir)?;
            if session.cwd != cwd_text || session.meta.pending_revert.is_some() {
                return Err(TurnError::Mismatch);
            }
            if withdrawn {
                computer_history::withdraw(&db, &binding, session_id)?;
            }
            (session, cursor)
        }
    };
    let head = resolve_history_head(session.messages(), session.meta.history_head, false);
    let call_ids = SessionCallIds::stored(&session, &state_dir, &ProjectedCallIds::default());
    let committed = SharedHistory::default();
    let mut history = History::restored(active_history_items(session.messages(), head)?)?
        .with_rewrite_generation(session.meta.rewrite_generation)
        .with_mirror(Arc::clone(&committed));
    session.set_model(model.spec());
    let record = Arc::new(Mutex::new(Record {
        db,
        session,
        cursor,
    }));
    let config = turn_config(max_turns);
    let provider: Arc<dyn Provider> = Arc::new(OnlyProvider {
        provider,
        committed,
        record: Arc::clone(&record),
    });
    let (picked, mcp) = match mcp {
        Some(PickedServers { names, handle }) => (names, Some(McpSession::new(handle, &space))),
        None => (Vec::new(), None),
    };
    let registry = match &mcp {
        Some(mcp) => {
            let _ = cancel.race(mcp.ready()).await;
            Arc::new(registry.with_tool(mcp_code()))
        }
        None => registry,
    };
    let filter = match access {
        Access::ReadOnly => ToolFilter::All.excluding(ASKS_FIRST).reads_only(),
        Access::Ask => ToolFilter::All,
    };
    let permissions = Arc::new(PermissionManager::asking_for_changes(cwd.clone(), &picked));
    permissions.enter(&space);
    if limited {
        permissions.set_tool_guard(Arc::new(HubGuard {
            checks,
            cancel: cancel.clone(),
        }));
    }
    let vars = template::env_vars_at(&cwd);
    let tools = registry.definitions(
        &vars,
        &DescriptionContext {
            filter: &filter,
            audience: ToolAudience::MAIN,
            permissions: None,
            space: Some(&space.shown()),
        },
        model.supports_tool_examples(),
    );
    let system = build_system_prompt("", &ResolvedSlots::default(), &filter, None, None);
    let environment = Some(environment_block(&vars, &model));
    let params = AgentParams {
        background: None,
        jobs: None,
        task_id: None,
        provider: Arc::clone(&provider),
        model: model.clone(),
        chat_provider: provider,
        chat_model: model.clone(),
        tool_ceiling: ToolFilter::ceiling_from_config(&config, &[]),
        config,
        tool_output_lines: ToolOutputLines::default(),
        tool_output_store: None,
        permissions: Arc::clone(&permissions),
        session_id: None,
        secrets: None,
        cache_key: Some(CacheKey::session(&SessionRef::from(session_id))),
        task_environment: vars,
        root_tool_use_id: None,
        mailbox: None,
        context_publisher: None,
        timeouts: Default::default(),
        file_tracker: FileReadTracker::fresh(),
        path_locks: PathLocks::fresh(),
        call_ids,
        changes: None,
        prompt_slots: Arc::default(),
        prompt_profiles: Arc::new(PromptProfileCatalog::default()),
        default_task_prompt_profile_name: Arc::from(BUILTIN_PROFILE_NAME),
        active_prompt_profile_name: None,
        subagent_cancels: Arc::new(CancelMap::new()),
        subagent_history: SubagentHistoryStore::default(),
        registry,
        audience: ToolAudience::MAIN,
        tool_filter: filter,
        profile_tool_policy: Arc::new(ProfileToolPolicy::default()),
        model_policy: Arc::new(ModelPolicy::default()),
        space,
    };
    let (agent_tx, agent_rx) = flume::unbounded();
    let mut agent = Agent::new(
        params,
        AgentRunParams {
            history: &mut history,
            system,
            environment,
            instructions: None,
            memory: None,
            configuration: None,
            mode_notice: None,
            event_tx: EventSender::new(agent_tx, RUN_ID),
            tools,
            tools_fixed: false,
            collections: Collections::default(),
        },
    )
    .with_mcp(mcp)
    .with_cancel(cancel)
    .with_auto_compact(true);
    let mode = match access {
        Access::ReadOnly => AgentMode::ReadOnly,
        Access::Ask => {
            agent = agent.with_answers(Arc::new(AnswerBroker::default()));
            AgentMode::Build
        }
    };
    let mut relay = Relay::new(&events, &permissions);
    let observed = async {
        while let Ok(envelope) = agent_rx.recv_async().await {
            relay.observe(&record, envelope);
        }
        future::pending().await
    };
    let answered = async {
        while let Ok(approval) = approvals.recv_async().await {
            permissions.answer(&approval.id, approval.answer.into());
        }
        future::pending().await
    };
    let result = future::or(
        agent.run(input(prompt, mode)),
        future::or(observed, answered),
    )
    .await;
    let text = agent
        .response_text()
        .map(|text| bounded(text, MAX_RESPONSE_BYTES).to_owned());
    let usage = agent.usage();
    drop(agent);
    for envelope in agent_rx.try_iter() {
        relay.observe(&record, envelope);
    }
    let mut record = held(&record);
    record.session.meta.turns += 1;
    record.save(history.snapshot())?;
    Ok(TurnOutcome {
        end: turn_end(result),
        text,
        usage,
        dropped_events: relay.dropped,
    })
}

fn held(record: &Mutex<Record>) -> MutexGuard<'_, Record> {
    record.lock().unwrap_or_else(PoisonError::into_inner)
}

fn trusted_cwd(cwd: &Path) -> Result<String, TurnError> {
    let canonical = fs::canonicalize(cwd).map_err(|_| TurnError::Cwd)?;
    match cwd.to_str() {
        Some(text) if cwd.is_absolute() && canonical == cwd && canonical.is_dir() => {
            Ok(text.to_owned())
        }
        _ => Err(TurnError::Cwd),
    }
}

/// Nothing that starts a request of its own, writes outside the session, or waits on a person.
fn turn_config(max_turns: u32) -> AgentConfig {
    AgentConfig {
        generate_titles: false,
        summarize_memory: false,
        memory_nudges: false,
        compaction_requirements: false,
        continual_learning: false,
        tool_json_repair: false,
        eager_tool_dispatch: false,
        shell_eta: false,
        deferred_questions: false,
        no_memory_recall: true,
        no_global_memory: true,
        cache_warming: CacheWarmingMode::Off,
        resume_interrupted: ResumeInterrupted::Off,
        max_turns: Some(max_turns.clamp(1, MAX_TURNS)),
        ..AgentConfig::default()
    }
}

impl From<Answer> for PermissionAnswer {
    fn from(answer: Answer) -> Self {
        match answer {
            Answer::Allow => Self::AllowOnce,
            Answer::AllowTurn => Self::AllowSession,
            Answer::Deny => Self::Deny,
        }
    }
}

fn input(message: String, mode: AgentMode) -> AgentInput {
    AgentInput {
        message,
        paste_ranges: Vec::new(),
        message_id: None,
        mode,
        plan: None,
        images: Vec::new(),
        documents: Vec::new(),
        mentions: Vec::new(),
        commits: Vec::new(),
        preamble: Vec::new(),
        thinking: ThinkingConfig::default(),
        fast: false,
        prompt: None,
        resume: false,
    }
}

fn turn_end(result: Result<DoneReason, AgentError>) -> TurnEnd {
    match result {
        Ok(DoneReason::EndTurn) => TurnEnd::EndTurn,
        Ok(DoneReason::MaxTokens) => TurnEnd::MaxTokens,
        Ok(DoneReason::MaxTurns) => TurnEnd::MaxTurns,
        Ok(DoneReason::Cancelled) | Err(AgentError::Cancelled) => TurnEnd::Cancelled,
        Ok(DoneReason::Refusal) => TurnEnd::Refusal,
        Err(error) => TurnEnd::Failed {
            message: bounded(&error.user_message(), MAX_FAILURE_BYTES).to_owned(),
        },
    }
}

fn bounded(text: &str, limit: usize) -> &str {
    &text[..text.floor_char_boundary(limit)]
}

/// What the turn streams, sent without waiting on a slow reader.
struct Relay<'a> {
    events: &'a Sender<TurnEvent>,
    permissions: &'a PermissionManager,
    text_left: usize,
    truncated: bool,
    compacting: bool,
    dropped: u64,
}

impl<'a> Relay<'a> {
    fn new(events: &'a Sender<TurnEvent>, permissions: &'a PermissionManager) -> Self {
        Self {
            events,
            permissions,
            text_left: MAX_STREAMED_TEXT_BYTES,
            truncated: false,
            compacting: false,
            dropped: 0,
        }
    }

    fn observe(&mut self, record: &Mutex<Record>, envelope: Envelope) {
        if envelope.subagent.is_some() {
            return;
        }
        if let AgentEvent::TextDelta { text } = envelope.event {
            return self.text(text);
        }
        let session = &mut held(record).session;
        record_tool_call(&envelope.event, || &mut *session);
        let event = match envelope.event {
            AgentEvent::ToolStart(start) => TurnEvent::ToolStarted {
                id: start.id,
                name: start.tool.to_string(),
            },
            AgentEvent::ToolDone(done) => {
                let ToolDoneEvent {
                    id,
                    tool,
                    output,
                    is_error,
                    ..
                } = *done;
                session.insert_tool_output(id.clone(), output);
                TurnEvent::ToolFinished {
                    id,
                    name: tool.to_string(),
                    failed: is_error,
                }
            }
            AgentEvent::PermissionRequest(request)
            | AgentEvent::PermissionRequestUpdated(request) => {
                let ask = Ask::new(*request);
                let id = ask.id.clone();
                if !self.send(TurnEvent::Asked { ask }) {
                    self.permissions.answer(&id, PermissionAnswer::Deny);
                }
                return;
            }
            AgentEvent::PermissionRequestResolved { request_id, .. } => {
                TurnEvent::Settled { id: request_id }
            }
            AgentEvent::Compacting => {
                self.compacting = true;
                TurnEvent::Compacting
            }
            AgentEvent::CompactionDone { .. } => {
                self.compacting = false;
                return;
            }
            _ => return,
        };
        self.send(event);
    }

    fn text(&mut self, text: String) {
        if self.truncated || self.compacting {
            return;
        }
        match self.text_left.checked_sub(text.len()) {
            Some(left) => {
                self.text_left = left;
                self.send(TurnEvent::Text { text });
            }
            None => {
                self.truncated = true;
                self.send(TurnEvent::Truncated);
            }
        }
    }

    fn send(&mut self, event: TurnEvent) -> bool {
        let sent = self.events.try_send(event);
        if let Err(TrySendError::Full(_)) = sent {
            self.dropped += 1;
        }
        sent.is_ok()
    }
}

/// The host's provider with every failure made final: no retry, account failover, reroute to
/// another provider, credential refresh or cache warming, and no model listing. It saves what the
/// agent committed before each request, so a guest that stops mid-turn keeps the prompt and every
/// tool result the model was sent.
struct OnlyProvider {
    provider: Arc<dyn Provider>,
    committed: SharedHistory,
    record: Arc<Mutex<Record>>,
}

impl Provider for OnlyProvider {
    fn stream_message<'a>(
        &'a self,
        model: &'a Model,
        messages: &'a [Message],
        system: &'a str,
        tools: &'a Value,
        event_tx: &'a Sender<ProviderEvent>,
        opts: RequestOptions,
        cache_key: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async move {
            held(&self.record)
                .save(&self.committed.load())
                .map_err(|error| {
                    warn!(%error, "could not save a computer session before asking its model");
                    AgentError::Config {
                        message: NOT_SAVED.to_owned(),
                    }
                })?;
            self.provider
                .stream_message(model, messages, system, tools, event_tx, opts, cache_key)
                .await
                .map_err(final_error)
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn adjust_model(&self, model: &mut Model) {
        self.provider.adjust_model(model);
    }

    fn reasoning_transport(&self, model: &Model) -> ReasoningTransport {
        self.provider.reasoning_transport(model)
    }

    fn prompt_cache_ttl(&self, model: &Model) -> Option<Duration> {
        self.provider.prompt_cache_ttl(model)
    }
}

fn final_error(error: AgentError) -> AgentError {
    match error {
        AgentError::Cancelled => AgentError::Cancelled,
        AgentError::Config { message } => AgentError::Config { message },
        error if error.is_context_overflow() => {
            AgentError::api(StatusCode::PAYLOAD_TOO_LARGE.as_u16(), TOO_LONG)
        }
        error => AgentError::Config {
            message: match error.status() {
                Some(status) => format!("{PROVIDER_FAILED} ({}, {status})", error.kind()),
                None => format!("{PROVIDER_FAILED} ({})", error.kind()),
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use caudra_providers::{ContentBlock, Role, StopReason};
    use caudra_storage::computer_history::{Content, snapshot};
    use caudra_storage::id::{ComputerId, NodeId};
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const MODEL: &str = "anthropic/claude-test";
    const PROMPT: &str = "what is in this directory";
    const FOLLOW_UP: &str = "and below it";
    const REMINDER: &str = "<system-reminder>";
    const FIRST: &str = "first answer";
    const SECOND: &str = "second answer";
    const SUMMARY: &str = "a summary of the conversation";
    const OVERLOADED: &str = "overloaded";
    const UNREGISTERED_TOOL: &str = "shell";
    const CALL_ID: &str = "call-1";
    const EVENT_CAPACITY: usize = 64;

    enum Reply {
        Text(&'static str),
        /// An answer whose request filled the model's window.
        Full(&'static str),
        TooLong,
        Call,
        Fail,
        Hang,
    }

    struct Script {
        replies: Mutex<VecDeque<Reply>>,
        seen: Mutex<Vec<Vec<Message>>>,
        saved: Mutex<Vec<Vec<Content>>>,
        stored: Box<dyn Fn() -> Vec<Content> + Send + Sync>,
        started: Sender<()>,
    }

    impl Provider for Script {
        fn stream_message<'a>(
            &'a self,
            model: &'a Model,
            messages: &'a [Message],
            _: &'a str,
            _: &'a Value,
            event_tx: &'a Sender<ProviderEvent>,
            _: RequestOptions,
            _: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            self.seen.lock().unwrap().push(messages.to_vec());
            self.saved.lock().unwrap().push((self.stored)());
            let reply = self.replies.lock().unwrap().pop_front().unwrap();
            let usage = TokenUsage {
                input: match reply {
                    Reply::Full(_) => u64::from(model.context_window),
                    _ => 0,
                },
                ..TokenUsage::default()
            };
            Box::pin(async move {
                let (content, stop) = match reply {
                    Reply::Text(text) | Reply::Full(text) => {
                        event_tx
                            .send(ProviderEvent::TextDelta { text: text.into() })
                            .unwrap();
                        (
                            vec![ContentBlock::Text { text: text.into() }],
                            StopReason::EndTurn,
                        )
                    }
                    Reply::Call => (
                        vec![ContentBlock::tool_use(
                            CALL_ID,
                            UNREGISTERED_TOOL,
                            json!({}),
                        )],
                        StopReason::ToolUse,
                    ),
                    Reply::TooLong => {
                        let status = StatusCode::PAYLOAD_TOO_LARGE.as_u16();
                        return Err(AgentError::api(status, OVERLOADED));
                    }
                    Reply::Fail => return Err(AgentError::api(503, OVERLOADED)),
                    Reply::Hang => {
                        self.started.send(()).unwrap();
                        return future::pending().await;
                    }
                };
                Ok(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content,
                        ..Default::default()
                    },
                    stop_reason: Some(stop),
                    usage,
                    ..Default::default()
                })
            })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { unreachable!() })
        }
    }

    struct Fixture {
        _state: TempDir,
        _work: TempDir,
        state_dir: StateDir,
        cwd: PathBuf,
        binding: Binding,
        session: SessionId,
    }

    impl Fixture {
        fn new() -> Self {
            let state = TempDir::new().unwrap();
            let work = TempDir::new().unwrap();
            Self {
                state_dir: StateDir::from_path(state.path().into()),
                cwd: fs::canonicalize(work.path()).unwrap(),
                binding: binding(),
                session: SessionId::generate(),
                _state: state,
                _work: work,
            }
        }

        fn turn(
            &self,
            start: Start,
            prompt: &str,
            replies: Vec<Reply>,
        ) -> (
            GuestTurn,
            Arc<Script>,
            flume::Receiver<TurnEvent>,
            flume::Receiver<()>,
        ) {
            let (started, starts) = flume::unbounded();
            let script = Arc::new(Script {
                replies: Mutex::new(replies.into()),
                seen: Mutex::default(),
                saved: Mutex::default(),
                stored: Box::new({
                    let (state, binding, session) =
                        (self.state_dir.clone(), self.binding.clone(), self.session);
                    move || stored(&state, &binding, session)
                }),
                started,
            });
            let (events, received) = flume::bounded(EVENT_CAPACITY);
            let turn = GuestTurn {
                model: Model::from_spec(MODEL).unwrap(),
                provider: Arc::clone(&script) as Arc<dyn Provider>,
                registry: Arc::new(ToolRegistry::new()),
                access: Access::ReadOnly,
                mcp: None,
                approvals: flume::bounded(0).1,
                limits: Vec::new(),
                checks: flume::bounded(0).0,
                cwd: self.cwd.clone(),
                state_dir: self.state_dir.clone(),
                binding: self.binding.clone(),
                retention: Retention::Hub,
                session: self.session,
                start,
                prompt: prompt.into(),
                max_turns: MAX_TURNS,
                cancel: CancelToken::none(),
                events,
            };
            (turn, script, received, starts)
        }

        fn items(&self) -> Vec<Content> {
            stored(&self.state_dir, &self.binding, self.session)
        }

        fn first_answer(&self) {
            let (turn, ..) = self.turn(Start::New, PROMPT, vec![Reply::Text(FIRST)]);
            smol::block_on(run_turn(turn)).unwrap();
        }
    }

    fn stored(state: &StateDir, binding: &Binding, session: SessionId) -> Vec<Content> {
        let db = SessionDatabase::open_state(state).unwrap();
        snapshot(&db, binding, session)
            .unwrap()
            .map_or_else(Vec::new, |snapshot| {
                snapshot
                    .items
                    .into_iter()
                    .map(|item| item.content)
                    .collect()
            })
    }

    fn binding() -> Binding {
        Binding {
            hub: NodeId::generate(),
            host: NodeId::generate(),
            computer: ComputerId::generate(),
            enrollment: 1,
        }
    }

    fn user(text: &str) -> Content {
        Content::User { text: text.into() }
    }

    fn assistant(text: &str) -> Content {
        Content::Assistant {
            text: text.into(),
            summary: false,
        }
    }

    #[test]
    fn new_then_resume_keeps_history() {
        let fixture = Fixture::new();
        let (turn, _, events, _) = fixture.turn(Start::New, PROMPT, vec![Reply::Text(FIRST)]);
        let outcome = smol::block_on(run_turn(turn)).unwrap();
        assert_eq!(outcome.end, TurnEnd::EndTurn);
        assert_eq!(outcome.text.as_deref(), Some(FIRST));
        assert_eq!(outcome.dropped_events, 0);
        assert_eq!(
            events.try_iter().collect::<Vec<_>>(),
            [TurnEvent::Text { text: FIRST.into() }]
        );

        let (turn, script, ..) = fixture.turn(Start::Resume, FOLLOW_UP, vec![Reply::Text(SECOND)]);
        let outcome = smol::block_on(run_turn(turn)).unwrap();
        assert_eq!(outcome.text.as_deref(), Some(SECOND));
        let seen = script.seen.lock().unwrap();
        assert!(
            seen[0]
                .iter()
                .any(|message| message.first_text_content() == Some(FIRST))
        );
        let mut saved = script.saved.lock().unwrap()[0].clone();
        assert!(
            !saved
                .iter()
                .any(|item| matches!(item, Content::User { text } if text.contains(REMINDER)))
        );
        saved.retain(|item| !matches!(item, Content::User { text } if text.trim().is_empty()));
        assert!(saved == [user(PROMPT), assistant(FIRST), user(FOLLOW_UP)]);
        let db = SessionDatabase::open(&fixture.state_dir).unwrap();
        assert_eq!(
            db.session_title(fixture.session).unwrap().as_deref(),
            Some(PROMPT)
        );
        let copy = snapshot(&db, &fixture.binding, fixture.session).unwrap();
        assert_eq!(copy.unwrap().turns, 2);
        let items = fixture.items();
        for expected in [
            user(PROMPT),
            assistant(FIRST),
            user(FOLLOW_UP),
            assistant(SECOND),
        ] {
            assert!(items.contains(&expected));
        }
    }

    #[test_case(|turn| turn.binding = binding(); "other_enrollment")]
    #[test_case(|turn| turn.session = SessionId::generate(); "unknown_session")]
    #[test_case(|turn| turn.cwd = fs::canonicalize(turn.state_dir.path()).unwrap(); "other_directory")]
    fn resume_refuses_a_session_it_does_not_match(change: fn(&mut GuestTurn)) {
        let fixture = Fixture::new();
        fixture.first_answer();
        let (mut turn, script, ..) =
            fixture.turn(Start::Resume, FOLLOW_UP, vec![Reply::Text(SECOND)]);
        change(&mut turn);
        assert!(matches!(
            smol::block_on(run_turn(turn)),
            Err(TurnError::Mismatch)
        ));
        assert!(script.seen.lock().unwrap().is_empty());
    }

    #[test]
    fn a_session_stays_inside_the_computer_once_the_hub_dropped_its_archive() {
        let fixture = Fixture::new();
        fixture.first_answer();
        let retention = || {
            let db = SessionDatabase::open(&fixture.state_dir).unwrap();
            computer_history::retention(&db, &fixture.binding, fixture.session).unwrap()
        };
        assert_eq!(retention(), Some(Retention::Hub));
        let resume = |kept| {
            let (mut turn, ..) = fixture.turn(Start::Resume, FOLLOW_UP, vec![Reply::Text(SECOND)]);
            turn.retention = kept;
            smol::block_on(run_turn(turn))
        };
        assert_eq!(resume(Retention::GuestOnly).unwrap().end, TurnEnd::EndTurn);
        assert_eq!(retention(), Some(Retention::GuestOnly));
        assert!(matches!(resume(Retention::Hub), Err(TurnError::Mismatch)));
    }

    #[test]
    fn new_refuses_an_existing_session() {
        let fixture = Fixture::new();
        fixture.first_answer();
        let (turn, ..) = fixture.turn(Start::New, PROMPT, vec![Reply::Text(SECOND)]);
        assert!(matches!(
            smol::block_on(run_turn(turn)),
            Err(TurnError::Exists)
        ));
    }

    #[test]
    fn incognito_is_refused_before_anything_is_stored() {
        let fixture = Fixture::new();
        let (mut turn, script, ..) = fixture.turn(Start::New, PROMPT, vec![Reply::Text(FIRST)]);
        turn.retention = Retention::Incognito;
        assert!(matches!(
            smol::block_on(run_turn(turn)),
            Err(TurnError::Incognito)
        ));
        assert!(script.seen.lock().unwrap().is_empty());
        let db = SessionDatabase::open(&fixture.state_dir).unwrap();
        assert!(db.session_title(fixture.session).unwrap().is_none());
    }

    #[test]
    fn provider_failure_ends_the_turn_without_a_retry() {
        let fixture = Fixture::new();
        let (turn, script, ..) =
            fixture.turn(Start::New, PROMPT, vec![Reply::Fail, Reply::Text(FIRST)]);
        let outcome = smol::block_on(run_turn(turn)).unwrap();
        let TurnEnd::Failed { message } = outcome.end else {
            panic!("expected a failure, got {:?}", outcome.end);
        };
        assert!(message.contains(PROVIDER_FAILED));
        assert!(!message.contains(OVERLOADED));
        assert_eq!(script.seen.lock().unwrap().len(), 1);
        assert!(fixture.items().contains(&user(PROMPT)));
    }

    #[test_case(vec![Reply::Text(SUMMARY)]; "at_once")]
    #[test_case(vec![Reply::TooLong, Reply::Text(SUMMARY)]; "after_a_refused_request")]
    fn a_conversation_that_fills_the_model_is_summarized(summary: Vec<Reply>) {
        let fixture = Fixture::new();
        let requests = summary.len() + 2;
        let mut replies = vec![Reply::Full(FIRST)];
        replies.extend(summary);
        replies.push(Reply::Text(SECOND));
        let (turn, script, events, _) = fixture.turn(Start::New, PROMPT, replies);
        let outcome = smol::block_on(run_turn(turn)).unwrap();
        assert_eq!(outcome.end, TurnEnd::EndTurn);
        assert_eq!(outcome.text.as_deref(), Some(SECOND));
        assert_eq!(
            events.try_iter().collect::<Vec<_>>(),
            [
                TurnEvent::Text { text: FIRST.into() },
                TurnEvent::Compacting,
                TurnEvent::Text {
                    text: SECOND.into()
                },
            ]
        );
        let seen = script.seen.lock().unwrap();
        assert_eq!(seen.len(), requests);
        let continued = seen.last().unwrap();
        let holds = |text| {
            continued
                .iter()
                .any(|message| message.first_text_content() == Some(text))
        };
        assert!(holds(SUMMARY));
        assert!(!holds(FIRST));
        let items = fixture.items();
        for expected in [
            user(PROMPT),
            assistant(FIRST),
            Content::Assistant {
                text: SUMMARY.into(),
                summary: true,
            },
            assistant(SECOND),
        ] {
            assert!(items.contains(&expected));
        }
    }

    #[test]
    fn a_tool_outside_the_registry_is_refused() {
        let fixture = Fixture::new();
        let (turn, script, events, _) =
            fixture.turn(Start::New, PROMPT, vec![Reply::Call, Reply::Text(FIRST)]);
        let outcome = smol::block_on(run_turn(turn)).unwrap();
        assert_eq!(outcome.end, TurnEnd::EndTurn);
        assert_eq!(script.seen.lock().unwrap().len(), 2);
        assert!(
            script.saved.lock().unwrap()[1]
                .iter()
                .any(|item| matches!(item, Content::ToolResult { .. }))
        );
        assert!(fixture.items().iter().any(|item| matches!(
            item,
            Content::ToolResult { call_id, is_error: true, .. } if call_id == CALL_ID
        )));
        assert!(
            !events
                .try_iter()
                .any(|event| matches!(event, TurnEvent::ToolFinished { failed: false, .. }))
        );
    }

    #[test]
    fn cancel_ends_the_turn_and_saves_it() {
        let fixture = Fixture::new();
        let (mut turn, _, _, starts) = fixture.turn(Start::New, PROMPT, vec![Reply::Hang]);
        let (trigger, cancel) = CancelToken::new();
        turn.cancel = cancel;
        let (outcome, ()) = smol::block_on(future::zip(run_turn(turn), async {
            starts.recv_async().await.unwrap();
            trigger.cancel();
        }));
        assert_eq!(outcome.unwrap().end, TurnEnd::Cancelled);
        assert!(fixture.items().contains(&user(PROMPT)));
    }
}
