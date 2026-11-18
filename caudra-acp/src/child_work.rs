//! Subagents and background tasks, shown to the client in the richest shape
//! it said it reads: ACP's own subagent sessions, Caudra's `_caudra/*`
//! notifications, or else the child's tool calls on the parent's transcript.

use std::collections::{HashMap, HashSet, VecDeque};
use std::mem;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_client_protocol_schema::v1::{
    ClientCapabilities, Error as AcpError, ErrorCode, ErrorStopReason, IdleStateUpdate,
    IdleStopReason, Meta, RunningStateUpdate, SessionCancelCapabilities, SessionId, SessionUpdate,
    StateUpdate, SubagentSessionCapabilities, SubagentUpdate, ToolCallId, ToolCallUpdate,
    ToolCallUpdateFields,
};
use caudra_agent::background::{self, BackgroundTasks, TaskSnapshot};
use caudra_agent::card::Tense;
use caudra_agent::permissions::PermissionManager;
use caudra_agent::tools::{QUESTION_TOOL_NAME, ToolRegistry};
use caudra_agent::types::{Abandonment, AgentEvent};
use caudra_agent::{SubagentActivity, SubagentEnd, SubagentInfo, TaskCard, ToolOutput};
use caudra_storage::background::JobKind;
use caudra_storage::id::{MessageId, Task, canonical_slug};
use caudra_storage::now_epoch;
use serde::Serialize;
use serde_json::{Map, Value, json};
use smol::{Timer, future};

use crate::asks::{
    NATIVE_PERMISSION_RESOLVED, NATIVE_QUESTION_RESOLVED, PermissionAsker,
    ask_permission_with_card, present_native_question_with_card,
    present_permission_update_with_card, resolve_presented_permission, resolve_presented_question,
    shown_call,
};
use crate::errors::{internal, invalid_request, invalid_target};
use crate::locked;
use crate::outbound::{ChildFrame, Outbound, PendingState};
use crate::session::{Calls, unstaged};
use crate::structured::{self, EVENT_METHOD};
use crate::tasks::TranscriptSaves;
use crate::translate::{self, META_NAMESPACE, MessageCursor, OpenCalls};

/// The client `_meta` key that asks for the `_caudra/*` notifications.
pub(crate) const CLIENT_CHILD_WORK: &str = "caudra/childWork";
/// The agent `_meta.caudra` key that says they are on offer.
pub(crate) const META_CHILD_WORK: &str = "childWork";
pub(crate) const CLIENT_CHILD_SESSIONS: &str = "caudra/childSessions";
pub(crate) const META_CHILD_SESSIONS: &str = "childSessions";
const STRUCTURED_REVISION: u64 = 1;
pub(crate) const SUBAGENT_SPAWNED: &str = "_caudra/subagent/spawned";
pub(crate) const SUBAGENT_PROGRESS: &str = "_caudra/subagent/progress";
pub(crate) const SUBAGENT_FINISHED: &str = "_caudra/subagent/finished";
pub(crate) const TASK_BACKGROUNDED: &str = "_caudra/task/backgrounded";
pub(crate) const TASK_COMPLETED: &str = "_caudra/task/completed";
pub(crate) const SUBAGENT_CANCEL: &str = "_caudra/subagent/cancel";
pub(crate) const TASK_KILL: &str = "_caudra/task/kill";
pub(crate) const TASK_BACKGROUND: &str = "_caudra/task/background";
pub(crate) const NOT_AN_AGENT: &str = "only an agent task moves to the background";
pub(crate) const UNKNOWN_SUBAGENT: &str = "the session ran no such subagent";
pub(crate) const UNKNOWN_TASK: &str = "the session ran no such background task";
/// How many ended subagents a session remembers, so a late cancel for one
/// still answers `not_running`.
const MAX_ENDED_SUBAGENTS: usize = 256;
/// The largest `_caudra/*` frame, envelope included.
pub(crate) const MAX_FRAME_BYTES: usize = 32 * 1024;
/// The longest descriptive text field; output fields fill the frame instead.
pub(crate) const MAX_TEXT_FIELD_BYTES: usize = 1024;
/// A subagent's progress reaches the client at most this often.
pub(crate) const PROGRESS_INTERVAL: Duration = Duration::from_secs(2);
/// Where a projected call names the subagent that made it.
pub(crate) const META_SUBAGENT_ID: &str = "subagentId";
const CHILD_CALL_SEPARATOR: char = ':';
const CHILD_SESSION_SEPARATOR: char = '/';
const TITLE_SEPARATOR: &str = ": ";
const JSONRPC_VERSION: &str = "2.0";
const OUTPUT_FIELD: &str = "output";
const CANCELLING_STATE: &str = "cancelling";
const TASK_RUNNING_STATES: [&str; 3] = ["queued", "running", CANCELLING_STATE];
const RESULT_OUTPUT: &str = "output";
const RESULT_SHELL: &str = "shell";
const STATUS_COMPLETED: &str = "completed";
const STATUS_FAILED: &str = "failed";
const STATUS_CANCELLED: &str = "cancelled";
const QUESTION_ANSWERED: &str = "answered";
const QUESTION_CLOSED: &str = "closed";
const PERCENT: u64 = 100;

/// How a client sees child work, picked once from its `initialize`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ChildTier {
    /// ACP subagent sessions: the client advertised `subagents`.
    Standard,
    /// `_caudra/*` notifications beside the projected calls.
    Vendor,
    Sessions,
    /// The child's tool calls on the parent's transcript, and nothing else.
    #[default]
    Projected,
}

impl ChildTier {
    pub(crate) fn vendor(self) -> bool {
        matches!(self, Self::Vendor | Self::Sessions)
    }

    pub(crate) fn of(capabilities: &ClientCapabilities) -> Self {
        let vendor = capabilities
            .meta
            .as_ref()
            .and_then(|meta| meta.get(CLIENT_CHILD_WORK))
            .and_then(Value::as_bool)
            == Some(true);
        if capabilities.subagents.is_some() {
            Self::Standard
        } else if vendor {
            if capabilities.meta.as_ref().is_some_and(|meta| {
                meta.get(CLIENT_CHILD_SESSIONS).and_then(Value::as_bool) == Some(true)
                    && meta.get(structured::CAPABILITY).and_then(Value::as_u64)
                        == Some(STRUCTURED_REVISION)
            }) {
                Self::Sessions
            } else {
                Self::Vendor
            }
        } else {
            Self::Projected
        }
    }
}

/// What `_caudra/subagent/cancel` and `_caudra/task/kill` answer for a
/// target the session knows.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum StopOutcome {
    Stopped,
    NotRunning { status: String },
}

#[derive(Default)]
struct Ledger {
    running: HashSet<String>,
    /// The most recently ended last, with the status they ended in.
    ended: VecDeque<(String, &'static str)>,
}

/// The subagents a session is running and the ones it saw end, by task id,
/// which the dispatcher checks before it cancels one.
#[derive(Clone, Default)]
pub(crate) struct Children(Arc<Mutex<Ledger>>);

impl Children {
    pub(crate) fn running(&self, subagent_id: &str) -> bool {
        locked(&self.0).running.contains(subagent_id)
    }

    pub(crate) fn ended(&self, subagent_id: &str) -> Option<&'static str> {
        locked(&self.0)
            .ended
            .iter()
            .rev()
            .find(|(ended, _)| ended == subagent_id)
            .map(|(_, status)| *status)
    }

    fn insert(&self, subagent_id: &str) {
        let mut ledger = locked(&self.0);
        ledger.ended.retain(|(ended, _)| ended != subagent_id);
        ledger.running.insert(subagent_id.to_owned());
    }

    fn finish(&self, subagent_id: &str, status: &'static str) {
        let mut ledger = locked(&self.0);
        ledger.running.remove(subagent_id);
        ledger.ended.push_back((subagent_id.to_owned(), status));
        if ledger.ended.len() > MAX_ENDED_SUBAGENTS {
            ledger.ended.pop_front();
        }
    }
}

/// The `_caudra/subagent/finished` notices of subagents the task registry
/// still lists running, by subagent id. The registry records how a task
/// ended only once its save commits, after the subagent's own end, so each
/// notice waits for that: a `_caudra/task/list` read after it then agrees.
/// The transcript save a task ends with commits with that end, so each
/// notice follows it.
#[derive(Clone)]
pub(crate) struct TaskEnds {
    tasks: BackgroundTasks,
    held: Arc<Mutex<HashMap<String, Value>>>,
    saves: Arc<Mutex<TranscriptSaves>>,
}

impl TaskEnds {
    pub(crate) fn new(tasks: BackgroundTasks, parent: SessionId) -> Self {
        Self {
            tasks,
            held: Arc::default(),
            saves: Arc::new(Mutex::new(TranscriptSaves::new(parent))),
        }
    }

    pub(crate) fn child_sessions(self, enabled: bool) -> Self {
        if enabled {
            locked(&self.saves).child_sessions();
        }
        self
    }

    /// Sends `params`, the end of `subagent`, unless the registry still
    /// lists it running. Checked under the lock [`Self::release`] takes, so
    /// a flip in between is never missed.
    fn finish(&self, outbound: &Outbound, subagent: &str, params: Value) {
        let mut held = locked(&self.held);
        if running(&self.tasks.snapshot(), subagent) {
            held.insert(subagent.to_owned(), params);
        } else {
            self.send_end(outbound, subagent, params);
        }
    }

    /// Sends every held end the registry no longer lists running.
    pub(crate) fn release(&self, outbound: &Outbound, snapshot: &TaskSnapshot) {
        locked(&self.held).retain(|subagent, params| {
            let waiting = running(snapshot, subagent);
            if !waiting {
                self.send_end(outbound, subagent, mem::take(params));
            }
            waiting
        });
    }

    /// [`Self::release`] against the registry as it stands, for the pump to
    /// call before it shows anything of the parent's: a foreground task's
    /// result reaches the parent only once the registry recorded its end.
    pub(crate) fn release_settled(&self, outbound: &Outbound) {
        if !locked(&self.held).is_empty() {
            self.release(outbound, &self.tasks.snapshot());
        }
    }

    /// When `task_id` started, as its card records it.
    fn started_at(&self, task_id: &str) -> Option<u64> {
        self.tasks
            .snapshot()
            .card(task_id)
            .map(|card| card.created_at)
    }

    /// Sends the held end of `subagent` at once, before anything newer of it.
    fn release_now(&self, outbound: &Outbound, subagent: &str) {
        if let Some(params) = locked(&self.held).remove(subagent) {
            self.send_end(outbound, subagent, params);
        }
    }

    /// Sends every held end, for a session whose agent stopped.
    pub(crate) fn release_all(&self, outbound: &Outbound) {
        for (subagent, params) in locked(&self.held).drain() {
            self.send_end(outbound, &subagent, params);
        }
    }

    /// Sends the end of `subagent` behind every save the registry recorded
    /// so far, so its last save reaches the client first.
    fn send_end(&self, outbound: &Outbound, subagent: &str, params: Value) {
        tell_saves(&self.tasks, &self.saves, outbound);
        outbound.child_notice(subagent, ChildFrame::Ended, SUBAGENT_FINISHED, params);
    }
}

fn running(snapshot: &TaskSnapshot, task_id: &str) -> bool {
    snapshot.card(task_id).is_some_and(active)
}

/// Sends each transcript save `saves` has yet to tell, and returns when the
/// first one it holds back is due. The lock keeps two callers' notices of
/// one invocation in order.
fn tell_saves(
    background: &BackgroundTasks,
    saves: &Mutex<TranscriptSaves>,
    outbound: &Outbound,
) -> Option<Instant> {
    let mut saves = locked(saves);
    let (saved, snapshots) = background.transcript_state();
    let (notices, due) = saves.observe_snapshots(&saved, snapshots, Instant::now());
    for notice in notices {
        outbound.notify_ext(EVENT_METHOD, notice);
    }
    due
}

/// Whether the shell `card` shows still runs, so a kill stops it, or what
/// the kill answers at once: `not_running` with how it ended, or invalid
/// params for a task that is no shell this session ran.
pub(crate) fn shell_stop(
    card: Option<TaskCard>,
    task_id: &str,
) -> Result<Option<StopOutcome>, AcpError> {
    match card {
        Some(card) if card.kind == JobKind::Shell && card.active() => Ok(None),
        Some(card) if card.kind == JobKind::Shell => {
            Ok(Some(StopOutcome::NotRunning { status: card.state }))
        }
        _ => Err(unknown_task(task_id)),
    }
}

/// What `_caudra/task/background` answers for a task the session knows.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum BackgroundOutcome {
    Backgrounded,
    /// The task is stopping, and stays with the turn until it has.
    Cancelling,
    NotRunning {
        status: String,
    },
}

impl BackgroundOutcome {
    /// The answer once the task is as `card` shows it.
    pub(crate) fn of(card: TaskCard) -> Self {
        if card.state == CANCELLING_STATE {
            Self::Cancelling
        } else if card.background && card.active() {
            Self::Backgrounded
        } else {
            Self::NotRunning { status: card.state }
        }
    }
}

/// What moving task `task_id`, as `card` shows it, to the background answers before anything is
/// asked of it: `None` for a running agent task, which goes ahead.
pub(crate) fn agent_background(
    card: Option<TaskCard>,
    task_id: &str,
) -> Result<Option<BackgroundOutcome>, AcpError> {
    match card {
        Some(card) if card.kind != JobKind::Agent => Err(invalid_request(NOT_AN_AGENT)),
        Some(card) if card.state == CANCELLING_STATE => Ok(Some(BackgroundOutcome::Cancelling)),
        Some(card) if card.active() => Ok(None),
        Some(card) => Ok(Some(BackgroundOutcome::NotRunning { status: card.state })),
        None => Err(unknown_task(task_id)),
    }
}

/// What a refused move to the background answers: the runtime's reason as an
/// invalid request when the session's background work is closed, moving to
/// another workspace, or on a newer run of the task, and an internal error
/// otherwise.
pub(crate) fn promotion_refused(error: &str) -> AcpError {
    match error {
        background::CLOSED | background::TRANSITION | background::STALE_INVOCATION => {
            invalid_request(error)
        }
        _ => internal(error),
    }
}

pub(crate) fn unknown_task(task_id: &str) -> AcpError {
    invalid_target(&format!("{UNKNOWN_TASK}: {task_id}"))
}

/// The session a standard-tier client knows a subagent by.
pub(crate) fn child_session_id(parent: &SessionId, subagent_id: &str) -> SessionId {
    SessionId::from(format!("{parent}{CHILD_SESSION_SEPARATOR}{subagent_id}"))
}

/// The parent session and subagent a child session id names, a bare legacy
/// subagent id spelled as it is now.
pub(crate) fn split_child_session(child: &SessionId) -> Option<(SessionId, String)> {
    child
        .0
        .split_once(CHILD_SESSION_SEPARATOR)
        .map(|(parent, subagent)| {
            (
                SessionId::from(parent.to_owned()),
                canonical_slug::<Task>(subagent),
            )
        })
}

/// What the pump lends child work for one event.
pub(crate) struct ChildContext<'a> {
    pub(crate) outbound: &'a Outbound,
    pub(crate) pending: &'a PendingState,
    /// What settles a permission request no connection could be sent.
    pub(crate) permissions: &'a PermissionManager,
    pub(crate) registry: &'a ToolRegistry,
    pub(crate) cwd: &'a Path,
    pub(crate) home: Option<&'a Path>,
    /// The parent's calls in flight, where a child's ask lands when none of
    /// its own calls was shown.
    pub(crate) announced: &'a OpenCalls,
}

impl ChildContext<'_> {
    fn parent_update(&self, sid: &SessionId, info: &SubagentInfo, update: SessionUpdate) {
        let meta = locked(self.pending).turns.meta();
        self.outbound
            .subagent_update(&info.task_id, sid, update, meta);
    }

    /// Shows the parent `sid` the subagent `info` as `frame` of it.
    fn show_child(
        &self,
        sid: &SessionId,
        info: &SubagentInfo,
        frame: ChildFrame,
        update: SubagentUpdate,
    ) {
        let meta = locked(self.pending).turns.meta();
        let update = SessionUpdate::SubagentUpdate(update);
        self.outbound
            .child_update(sid, &info.task_id, frame, update, meta);
    }

    /// Notifies `method` about the subagent `info` as `frame` of it.
    fn notice(&self, info: &SubagentInfo, frame: ChildFrame, method: &str, params: Value) {
        self.outbound
            .child_notice(&info.task_id, frame, method, fit_frame(method, params));
    }
}

struct SessionCalls {
    calls: Calls,
    cards: structured::Stream,
    questions: HashMap<String, SessionId>,
    permissions: HashMap<String, (SessionId, ToolCallUpdate)>,
}

impl SessionCalls {
    fn ask_card(
        ctx: &ChildContext,
        info: &SubagentInfo,
        call: &str,
        name: &str,
        title: &str,
    ) -> ToolCallUpdate {
        let fields = ToolCallUpdateFields::new()
            .title(title)
            .kind(translate::tool_kind(ctx.registry, name));
        let card = structured::policy(ctx.cwd).hints(
            name,
            structured::effect(ctx.registry, name, None),
            title,
            Tense::Present,
            false,
        );
        ToolCallUpdate::new(ToolCallId::from(call.to_owned()), fields).meta(Meta::from_iter([
            (META_NAMESPACE.into(), json!({ structured::CARD: card, structured::STAGE: structured::Stage::AwaitingApproval, META_SUBAGENT_ID: info.task_id }))
        ]))
    }

    fn updates(
        &mut self,
        ctx: &ChildContext,
        event: &AgentEvent,
        fields: &Value,
    ) -> Option<Vec<SessionUpdate>> {
        Some(match event {
            AgentEvent::ToolPending { id, name } => self
                .calls
                .pending(ctx.registry, id, name)
                .into_iter()
                .collect(),
            AgentEvent::ToolInputDelta {
                id, name, preview, ..
            } => self
                .calls
                .preview(ctx.registry, id, name, preview.clone(), fields),
            AgentEvent::ToolStart(start) => {
                self.calls.started(ctx.registry, start, ctx.cwd, ctx.home)
            }
            AgentEvent::ToolOutput { id, content } => {
                let name = self.calls.announced.get(id).map(|name| &**name);
                vec![translate::tool_output(id, name, content)]
            }
            AgentEvent::ToolDone(done) => {
                self.calls.finished(done);
                vec![translate::tool_done(done, ctx.cwd, ctx.home)]
            }
            AgentEvent::ToolAdopted { id, revised } => {
                self.calls.adopted(id, *revised).into_iter().collect()
            }
            AgentEvent::ToolAbandoned {
                id,
                reason,
                finished,
            } => self
                .calls
                .abandoned(
                    id,
                    Abandonment {
                        reason: *reason,
                        finished: *finished,
                    },
                )
                .into_iter()
                .collect(),
            AgentEvent::StreamReset | AgentEvent::Retry { .. } => {
                translate::cancel_open_calls(&mut self.calls.drafts)
                    .into_iter()
                    .map(unstaged)
                    .collect()
            }
            _ => return None,
        })
    }
}

struct Tracked {
    session: Option<SessionCalls>,
    label: String,
    started: Instant,
    turns: u32,
    tool_calls: u32,
    tokens: u64,
    context_pct: Option<u64>,
    activity: Option<String>,
    open: OpenCalls,
    reply: Option<MessageCursor>,
    last_progress: Option<(Instant, Value)>,
    /// The tracked child whose call delegated this one, for a nested child, until that child ends.
    delegator: Option<String>,
    /// The parent session's call this child descends from: the one that delegated it, or a
    /// nested child's delegator's.
    root_call: String,
}

impl Tracked {
    fn new(
        info: &SubagentInfo,
        now: Instant,
        delegator: Option<String>,
        root_call: String,
    ) -> Self {
        Self {
            session: None,
            label: capped(&info.name),
            started: now,
            turns: 0,
            tool_calls: 0,
            tokens: 0,
            context_pct: None,
            activity: None,
            open: OpenCalls::new(),
            reply: None,
            last_progress: None,
            delegator,
            root_call,
        }
    }

    fn open_call(&mut self, id: &str, name: &str) -> bool {
        interrupt_reply(&mut self.reply);
        self.open.insert(id.to_owned(), Arc::from(name)).is_none()
    }

    fn streamed(&mut self) -> &mut MessageCursor {
        self.reply
            .get_or_insert_with(|| MessageCursor::new(MessageId::generate().to_string()))
    }
}

fn interrupt_reply(reply: &mut Option<MessageCursor>) {
    if let Some(reply) = reply {
        reply.interrupt();
    }
}

/// One session's child work, fed every stamped event by the pump.
pub(crate) struct ChildWork {
    route: Route,
    children: Children,
    tracked: HashMap<String, Tracked>,
    /// Where a vendor-tier client's subagent ends wait for the registry.
    ends: Option<TaskEnds>,
}

impl ChildWork {
    pub(crate) fn sessions(&self) -> bool {
        self.route.tier == ChildTier::Sessions
    }

    pub(crate) fn new(
        tier: ChildTier,
        parent: SessionId,
        children: Children,
        ends: Option<TaskEnds>,
    ) -> Self {
        Self {
            route: Route { tier, parent },
            children,
            tracked: HashMap::new(),
            ends,
        }
    }

    pub(crate) fn task_ends(&self) -> Option<TaskEnds> {
        self.ends.clone()
    }

    pub(crate) fn replace_background(&mut self, background: Option<BackgroundTasks>) {
        self.ends = background
            .filter(|_| self.route.tier.vendor())
            .map(|tasks| {
                TaskEnds::new(tasks, self.route.parent.clone())
                    .child_sessions(self.route.tier == ChildTier::Sessions)
            });
    }

    /// The first event of a subagent announces it, so nothing of it reaches
    /// the client before the client knows it exists.
    pub(crate) fn observe(
        &mut self,
        ctx: &ChildContext,
        info: &SubagentInfo,
        event: AgentEvent,
        now: Instant,
    ) {
        let Self {
            route,
            children,
            tracked,
            ends,
        } = self;
        if !tracked.contains_key(&info.task_id) {
            if let Some(ends) = ends {
                ends.release_now(ctx.outbound, &info.task_id);
            }
            children.insert(&info.task_id);
            if route.tier == ChildTier::Sessions {
                ctx.outbound.sessions_child_started(&info.task_id);
            }
            ctx.outbound.subagent_started(&info.task_id, &info.name);
            let delegator = (!ctx.announced.contains_key(&info.parent_tool_use_id))
                .then(|| {
                    tracked
                        .iter()
                        .find(|(_, child)| child.open.contains_key(&info.parent_tool_use_id))
                        .map(|(task_id, _)| task_id.clone())
                })
                .flatten();
            let started_at = (route.tier == ChildTier::Sessions).then(|| {
                ends.as_ref()
                    .and_then(|ends| ends.started_at(&info.task_id))
                    .unwrap_or_else(now_epoch)
            });
            route.announce(ctx, info, delegator.as_deref(), started_at);
            let root_call = delegator
                .as_ref()
                .and_then(|delegator| tracked.get(delegator))
                .map_or_else(
                    || info.parent_tool_use_id.clone(),
                    |delegator| delegator.root_call.clone(),
                );
            let mut child = Tracked::new(info, now, delegator, root_call);
            if route.tier == ChildTier::Sessions {
                child.session = Some(SessionCalls {
                    calls: Calls::default(),
                    cards: structured::Stream::new(ctx.cwd),
                    questions: HashMap::new(),
                    permissions: HashMap::new(),
                });
            }
            tracked.insert(info.task_id.clone(), child);
        }
        if let AgentEvent::SubagentFinished { end } = &event {
            children.finish(&info.task_id, end_status(end));
            ctx.outbound.subagent_ended(&info.task_id);
            if let Some(child) = tracked.remove(&info.task_id) {
                route.finish(ctx, info, child, end, now, ends.as_ref());
            }
            for orphan in tracked
                .values_mut()
                .filter(|child| child.delegator.as_deref() == Some(info.task_id.as_str()))
            {
                orphan.delegator = None;
            }
            if route.tier == ChildTier::Sessions {
                ctx.outbound.sessions_child_ended(&info.task_id);
            }
            return;
        }
        let Some(child) = tracked.get_mut(&info.task_id) else {
            return;
        };
        let standard = matches!(route.tier, ChildTier::Standard | ChildTier::Sessions);
        if let Some(session) = &mut child.session {
            let fields = session.cards.observe_child(
                &event,
                ctx.registry,
                ctx.outbound,
                &route.child(info),
                &info.task_id,
            );
            let waiting = match &event {
                AgentEvent::PermissionRequest(request) => session.calls.asked(&request.id),
                AgentEvent::PermissionRequestResolved { request_id, .. } => {
                    session.calls.answered(request_id)
                }
                _ => None,
            };
            if let Some(update) = waiting {
                route.send_call(ctx, info, &child.label, update);
            }
            if let Some(updates) = session.updates(ctx, &event, &fields) {
                if matches!(
                    event,
                    AgentEvent::ToolStart(_)
                        | AgentEvent::ToolInputDelta {
                            preview: Some(_),
                            ..
                        }
                ) {
                    interrupt_reply(&mut child.reply);
                }
                child.open.clone_from(&session.calls.announced);
                child.open.extend(session.calls.drafts.clone());
                for mut update in updates {
                    structured::extend(&mut update, fields.clone());
                    if matches!(update, SessionUpdate::ToolCall(_))
                        && let Some(reply) = &child.reply
                    {
                        structured::extend(
                            &mut update,
                            json!({ translate::MESSAGE_ID: reply.id() }),
                        );
                    }
                    route.send_call(ctx, info, &child.label, update);
                }
                return;
            }
        }
        match event {
            AgentEvent::ChildUserMessage { id, text } if route.tier == ChildTier::Sessions => {
                route.child_update(ctx, info, translate::user_text(&text, &id.to_string()));
            }
            AgentEvent::SubagentProgress { progress } => {
                child.tool_calls = child.tool_calls.max(progress.tools);
                child.activity = Some(describe(&progress.activity));
                route.progress(ctx, info, child, now);
            }
            AgentEvent::TurnComplete(turn) => {
                child.turns += 1;
                child.tokens += turn.usage.total_input() + turn.usage.output;
                child.context_pct = (turn.context_window > 0).then(|| {
                    u64::from(turn.context_used()) * PERCENT / u64::from(turn.context_window)
                });
                route.progress(ctx, info, child, now);
            }
            AgentEvent::MessageStarted {
                id,
                model,
                thinking,
            } if standard => {
                if route.tier == ChildTier::Sessions {
                    ctx.outbound.sessions_message_started(&info.task_id);
                }
                child.reply = Some(MessageCursor::stamped(
                    id.to_string(),
                    &model,
                    thinking.as_deref(),
                ));
            }
            AgentEvent::TextDelta { text } if standard => {
                route.child_update(ctx, info, child.streamed().text(&text));
            }
            AgentEvent::ThinkingDelta { text } if standard => {
                route.child_update(ctx, info, child.streamed().thought(&text));
            }
            AgentEvent::ThinkingBoundary if standard => interrupt_reply(&mut child.reply),
            AgentEvent::ToolInputDelta {
                id,
                name,
                preview: Some(preview),
                ..
            } => {
                let first = child.open_call(&id, &name);
                let update = translate::tool_preview(ctx.registry, &id, &name, preview, first);
                route.send_call(ctx, info, &child.label, update);
            }
            AgentEvent::ToolStart(start) => {
                let first = child.open_call(&start.id, &start.tool);
                let update = translate::tool_start(ctx.registry, &start, ctx.cwd, ctx.home, first);
                route.send_call(ctx, info, &child.label, update);
            }
            AgentEvent::ToolOutput { id, content } => {
                if let Some(name) = child.open.get(&id) {
                    let update = translate::tool_output(&id, Some(name), &content);
                    route.send_call(ctx, info, &child.label, update);
                }
            }
            AgentEvent::ToolDone(done) => {
                if child.open.remove(&done.id).is_some() {
                    let update = translate::tool_done(&done, ctx.cwd, ctx.home);
                    route.send_call(ctx, info, &child.label, update);
                }
            }
            AgentEvent::PermissionRequest(request) => {
                let (sid, call) = route.ask_target(ctx, info, child, &request.id);
                let card = child.session.as_mut().map(|session| {
                    let card = SessionCalls::ask_card(
                        ctx,
                        info,
                        &call,
                        &request.tool.to_string(),
                        &request.presentation.action,
                    );
                    session
                        .permissions
                        .insert(request.id.clone(), (sid.clone(), card.clone()));
                    card
                });
                let asker = Some(info.task_id.as_str());
                let by = PermissionAsker {
                    outbound: ctx.outbound,
                    pending: ctx.pending,
                    permissions: ctx.permissions,
                };
                ask_permission_with_card(&by, &sid, call, *request, asker, card.as_ref());
            }
            AgentEvent::PermissionRequestUpdated(request) => {
                let remembered = child
                    .session
                    .as_ref()
                    .and_then(|session| session.permissions.get(&request.id));
                let sid = remembered
                    .map(|(sid, _)| sid.clone())
                    .unwrap_or_else(|| route.ask_target(ctx, info, child, &request.id).0);
                let asker = Some(info.task_id.as_str());
                present_permission_update_with_card(
                    ctx.outbound,
                    ctx.pending,
                    &sid,
                    &request,
                    asker,
                    remembered.map(|(_, card)| card),
                );
            }
            AgentEvent::PermissionRequestResolved { request_id, by, .. } => {
                resolve_presented_permission(ctx.outbound, ctx.pending, &request_id);
                if route.tier == ChildTier::Sessions {
                    let sid = child
                        .session
                        .as_mut()
                        .and_then(|session| session.permissions.remove(&request_id))
                        .map(|(sid, _)| sid)
                        .unwrap_or_else(|| route.child(info));
                    ctx.outbound.notify_ext(
                        NATIVE_PERMISSION_RESOLVED,
                        json!({ "sessionId": sid, "requestId": request_id, "by": by }),
                    );
                }
            }
            AgentEvent::Question(question) if route.tier == ChildTier::Sessions => {
                let (sid, call) = route.ask_target(
                    ctx,
                    info,
                    child,
                    question.call_id.as_deref().unwrap_or(&question.request_id),
                );
                if let Some(session) = &mut child.session {
                    session
                        .questions
                        .insert(question.request_id.clone(), sid.clone());
                }
                let name = child
                    .open
                    .get(&call)
                    .map_or(QUESTION_TOOL_NAME, |name| &**name);
                let title = question
                    .questions
                    .first()
                    .map(|question| {
                        if question.header.is_empty() {
                            question.question.as_str()
                        } else {
                            question.header.as_str()
                        }
                    })
                    .filter(|title| !title.is_empty())
                    .unwrap_or(name);
                let card = SessionCalls::ask_card(ctx, info, &call, name, &capped(title));
                present_native_question_with_card(
                    ctx.outbound,
                    ctx.pending,
                    &sid,
                    &question,
                    Some(&info.task_id),
                    Some(&card),
                );
            }
            AgentEvent::QuestionResolved { request_id, by }
                if route.tier == ChildTier::Sessions =>
            {
                resolve_presented_question(ctx.outbound, ctx.pending, &request_id);
                let sid = child
                    .session
                    .as_mut()
                    .and_then(|session| session.questions.remove(&request_id))
                    .unwrap_or_else(|| route.child(info));
                ctx.outbound.notify_ext(NATIVE_QUESTION_RESOLVED, json!({ "sessionId": sid, "requestId": request_id, "status": QUESTION_ANSWERED, "by": by }));
            }
            AgentEvent::QuestionClosed { request_id } if route.tier == ChildTier::Sessions => {
                resolve_presented_question(ctx.outbound, ctx.pending, &request_id);
                let sid = child
                    .session
                    .as_mut()
                    .and_then(|session| session.questions.remove(&request_id))
                    .unwrap_or_else(|| route.child(info));
                ctx.outbound.notify_ext(NATIVE_QUESTION_RESOLVED, json!({ "sessionId": sid, "requestId": request_id, "status": QUESTION_CLOSED, "by": null }));
            }
            _ => {}
        }
    }
}

/// Where a session's child work goes, which only its tier decides.
struct Route {
    tier: ChildTier,
    parent: SessionId,
}

impl Route {
    fn child(&self, info: &SubagentInfo) -> SessionId {
        child_session_id(&self.parent, &info.task_id)
    }

    /// The session the call that delegated `info` lives on: that of `delegator`, the child
    /// that made it, or the parent's.
    fn delegated_on(&self, delegator: Option<&str>) -> SessionId {
        delegator.map_or_else(
            || self.parent.clone(),
            |delegator| child_session_id(&self.parent, delegator),
        )
    }

    /// `started_at` is when a Sessions-tier child started, which no other tier states.
    fn announce(
        &self,
        ctx: &ChildContext,
        info: &SubagentInfo,
        delegator: Option<&str>,
        started_at: Option<u64>,
    ) {
        match self.tier {
            ChildTier::Standard => {
                let mut update = SubagentUpdate::new(self.child(info))
                    .title(capped(&info.name))
                    .capabilities(
                        SubagentSessionCapabilities::new().cancel(SessionCancelCapabilities::new()),
                    )
                    .state(StateUpdate::Running(RunningStateUpdate::new()));
                if let Some(prompt) = &info.prompt {
                    update = update.description(capped(prompt));
                }
                ctx.show_child(&self.parent, info, ChildFrame::Announced, update);
            }
            ChildTier::Vendor | ChildTier::Sessions => {
                let parent_prompt = locked(ctx.pending).turns.prompt_id();
                let mut params = json!({
                    "sessionId": self.parent,
                    "subagentId": info.task_id,
                    "parentPromptId": parent_prompt,
                    "description": capped(&info.name),
                    "model": info.model.as_deref().map(capped),
                });
                if self.tier == ChildTier::Sessions {
                    params["childSessionId"] = json!(self.child(info));
                    params["parentToolCallId"] = json!(info.parent_tool_use_id);
                    params["parentSessionId"] = json!(self.delegated_on(delegator));
                    params["startedAt"] = json!(started_at);
                    params["prompt"] = json!(info.prompt.as_deref().map(capped));
                    params["thinking"] = json!(info.thinking.as_deref().map(capped));
                }
                ctx.notice(info, ChildFrame::Announced, SUBAGENT_SPAWNED, params);
            }
            ChildTier::Projected => {}
        }
    }

    /// Sent only when something besides the clock moved, and no sooner than
    /// [`PROGRESS_INTERVAL`] after the last one, both read off `now`.
    fn progress(&self, ctx: &ChildContext, info: &SubagentInfo, child: &mut Tracked, now: Instant) {
        if !self.tier.vendor() {
            return;
        }
        let digest = json!({
            "turnCount": child.turns,
            "toolCallCount": child.tool_calls,
            "tokensUsed": child.tokens,
            "contextUsagePct": child.context_pct,
            "activity": child.activity,
        });
        if let Some((sent, last)) = &child.last_progress
            && (*last == digest || now.saturating_duration_since(*sent) < PROGRESS_INTERVAL)
        {
            return;
        }
        let mut params = Map::from_iter([
            ("sessionId".to_owned(), json!(self.parent)),
            ("subagentId".to_owned(), json!(info.task_id)),
            ("durationMs".to_owned(), json!(millis(now, child.started))),
        ]);
        if let Value::Object(fields) = &digest {
            params.extend(fields.clone());
        }
        child.last_progress = Some((now, digest));
        ctx.notice(
            info,
            ChildFrame::Progressed,
            SUBAGENT_PROGRESS,
            Value::Object(params),
        );
    }

    fn finish(
        &self,
        ctx: &ChildContext,
        info: &SubagentInfo,
        mut child: Tracked,
        end: &SubagentEnd,
        now: Instant,
        ends: Option<&TaskEnds>,
    ) {
        for mut update in translate::cancel_open_calls(&mut child.open) {
            if self.tier == ChildTier::Sessions {
                update = unstaged(update);
            }
            self.send_call(ctx, info, &child.label, update);
        }
        match self.tier {
            ChildTier::Standard => {
                let stop = match end {
                    SubagentEnd::Completed { .. } => IdleStopReason::EndTurn,
                    SubagentEnd::Cancelled { .. } => IdleStopReason::Cancelled,
                    SubagentEnd::Failed { error, .. } => {
                        IdleStopReason::Error(ErrorStopReason::new().error(AcpError::new(
                            ErrorCode::InternalError.into(),
                            capped(error),
                        )))
                    }
                };
                let update = SubagentUpdate::new(self.child(info))
                    .state(StateUpdate::Idle(IdleStateUpdate::new().stop_reason(stop)));
                ctx.show_child(&self.parent, info, ChildFrame::Ended, update);
            }
            ChildTier::Vendor | ChildTier::Sessions => {
                let (error, output) = match end {
                    SubagentEnd::Completed { output } => (None, Some(output)),
                    SubagentEnd::Failed { error, partial } => {
                        (Some(capped(error)), partial.as_ref())
                    }
                    SubagentEnd::Cancelled { partial } => (None, partial.as_ref()),
                };
                let params = json!({
                    "sessionId": self.parent,
                    "subagentId": info.task_id,
                    "status": end_status(end),
                    "error": error,
                    "durationMs": millis(now, child.started),
                    "toolCalls": child.tool_calls,
                    "turns": child.turns,
                    "tokensUsed": child.tokens,
                    OUTPUT_FIELD: output,
                });
                match ends {
                    Some(ends) => ends.finish(
                        ctx.outbound,
                        &info.task_id,
                        fit_frame(SUBAGENT_FINISHED, params),
                    ),
                    None => ctx.notice(info, ChildFrame::Ended, SUBAGENT_FINISHED, params),
                }
            }
            ChildTier::Projected => {}
        }
    }

    fn child_update(&self, ctx: &ChildContext, info: &SubagentInfo, update: SessionUpdate) {
        ctx.outbound
            .subagent_update(&info.task_id, &self.child(info), update, None);
    }

    /// Standard and Sessions clients read the call on the child's session;
    /// other clients read it on the parent's, named for the subagent.
    fn send_call(
        &self,
        ctx: &ChildContext,
        info: &SubagentInfo,
        label: &str,
        update: SessionUpdate,
    ) {
        match self.tier {
            ChildTier::Standard => self.child_update(ctx, info, update),
            ChildTier::Sessions => {
                let mut update = update;
                structured::extend(&mut update, json!({ META_SUBAGENT_ID: info.task_id }));
                self.child_update(ctx, info, update);
            }
            ChildTier::Vendor | ChildTier::Projected => {
                ctx.parent_update(&self.parent, info, project(update, &info.task_id, label));
            }
        }
    }

    /// The session and card a child's question is asked on: its own call
    /// when the client saw it, else the call that delegated it, on the session that shows that
    /// call. A nested child whose delegator ended asks on the parent session, at the call it
    /// descends from.
    fn ask_target(
        &self,
        ctx: &ChildContext,
        info: &SubagentInfo,
        child: &Tracked,
        request_id: &str,
    ) -> (SessionId, String) {
        let open = &child.open;
        let call = shown_call(open, request_id);
        match self.tier {
            ChildTier::Standard => (self.child(info), call.to_owned()),
            ChildTier::Sessions if open.contains_key(call) => (self.child(info), call.to_owned()),
            ChildTier::Sessions if child.delegator.is_some() => (
                self.delegated_on(child.delegator.as_deref()),
                info.parent_tool_use_id.clone(),
            ),
            ChildTier::Vendor | ChildTier::Projected if open.contains_key(call) => {
                (self.parent.clone(), projected_id(&info.task_id, call))
            }
            ChildTier::Sessions => (
                self.parent.clone(),
                shown_call(ctx.announced, &child.root_call).to_owned(),
            ),
            ChildTier::Vendor | ChildTier::Projected => (
                self.parent.clone(),
                shown_call(ctx.announced, &info.parent_tool_use_id).to_owned(),
            ),
        }
    }
}

/// The id a child's call carries on the parent's transcript.
pub(crate) fn projected_id(subagent_id: &str, call_id: &str) -> String {
    format!("{subagent_id}{CHILD_CALL_SEPARATOR}{call_id}")
}

/// A child's call as the parent shows it: under its own id space, titled
/// with the subagent's label, and naming the subagent in `_meta`.
fn project(update: SessionUpdate, subagent_id: &str, label: &str) -> SessionUpdate {
    let titled = |title: &str| format!("{label}{TITLE_SEPARATOR}{title}");
    match update {
        SessionUpdate::ToolCall(mut call) => {
            call.tool_call_id = projected_call(subagent_id, &call.tool_call_id);
            call.title = titled(&call.title);
            call.meta = Some(naming(call.meta, subagent_id));
            SessionUpdate::ToolCall(call)
        }
        SessionUpdate::ToolCallUpdate(mut update) => {
            update.tool_call_id = projected_call(subagent_id, &update.tool_call_id);
            update.fields.title = update.fields.title.as_deref().map(titled);
            update.meta = Some(naming(update.meta, subagent_id));
            SessionUpdate::ToolCallUpdate(update)
        }
        other => other,
    }
}

fn projected_call(subagent_id: &str, id: &ToolCallId) -> ToolCallId {
    ToolCallId::from(projected_id(subagent_id, &id.0))
}

fn naming(meta: Option<Meta>, subagent_id: &str) -> Meta {
    let mut meta = meta.unwrap_or_default();
    let caudra = meta
        .entry(META_NAMESPACE.to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if let Value::Object(caudra) = caudra {
        caudra.insert(META_SUBAGENT_ID.to_owned(), json!(subagent_id));
    }
    meta
}

/// The `status` a subagent ended in, as `_caudra/subagent/finished` names it.
fn end_status(end: &SubagentEnd) -> &'static str {
    match end {
        SubagentEnd::Completed { .. } => STATUS_COMPLETED,
        SubagentEnd::Failed { .. } => STATUS_FAILED,
        SubagentEnd::Cancelled { .. } => STATUS_CANCELLED,
    }
}

fn describe(activity: &SubagentActivity) -> String {
    match activity.detail() {
        Some(detail) => capped(&format!("{}{TITLE_SEPARATOR}{detail}", activity.label())),
        None => capped(activity.label()),
    }
}

fn millis(now: Instant, started: Instant) -> u64 {
    u64::try_from(now.saturating_duration_since(started).as_millis()).unwrap_or(u64::MAX)
}

/// `text` cut to [`MAX_TEXT_FIELD_BYTES`] on a character boundary.
pub(crate) fn capped(text: &str) -> String {
    text[..text.floor_char_boundary(MAX_TEXT_FIELD_BYTES)].to_owned()
}

/// `params` without its unknown fields, its output cut until the whole frame
/// fits [`MAX_FRAME_BYTES`].
fn fit_frame(method: &str, mut params: Value) -> Value {
    if let Value::Object(fields) = &mut params {
        fields.retain(|_, value| !value.is_null());
    }
    loop {
        let size = frame_size(method, &params);
        let Some(output) = params.get_mut(OUTPUT_FIELD).and_then(|value| match value {
            Value::String(output) => Some(output),
            _ => None,
        }) else {
            return params;
        };
        if size <= MAX_FRAME_BYTES || output.is_empty() {
            return params;
        }
        let keep = output.len().saturating_sub(size - MAX_FRAME_BYTES);
        let keep = output.floor_char_boundary(keep);
        output.truncate(keep);
    }
}

fn frame_size(method: &str, params: &Value) -> usize {
    let frame = json!({ "jsonrpc": JSONRPC_VERSION, "method": method, "params": params });
    serde_json::to_vec(&frame).map_or(usize::MAX, |bytes| bytes.len())
}

/// Turns what a session's background shells do into `_caudra/task/*`
/// notifications. Shells admitted before it started are left unreported.
pub(crate) struct TaskWatch {
    parent: SessionId,
    running: HashMap<String, bool>,
}

impl TaskWatch {
    pub(crate) fn new(parent: SessionId, cards: &[TaskCard]) -> Self {
        let running = cards
            .iter()
            .filter(|card| card.kind == JobKind::Shell)
            .map(|card| (card.invocation_id.clone(), active(card)))
            .collect();
        Self { parent, running }
    }

    /// The notifications `cards` call for. `settled` looks up a finished
    /// shell's full card, the one carrying its result.
    pub(crate) fn observe(
        &mut self,
        cards: &[TaskCard],
        settled: impl Fn(&TaskCard) -> Option<TaskCard>,
    ) -> Vec<(&'static str, Value)> {
        let mut notifications = Vec::new();
        for card in cards.iter().filter(|card| card.kind == JobKind::Shell) {
            let now = active(card);
            let before = self.running.insert(card.invocation_id.clone(), now);
            if before.is_none() {
                notifications.push((TASK_BACKGROUNDED, self.backgrounded(card)));
            }
            if before != Some(false) && !now {
                let full = settled(card).unwrap_or_else(|| card.clone());
                notifications.push((TASK_COMPLETED, self.completed(&full)));
            }
        }
        notifications
    }

    fn backgrounded(&self, card: &TaskCard) -> Value {
        let shell = card.shell.as_deref();
        fit_frame(
            TASK_BACKGROUNDED,
            json!({
                "sessionId": self.parent,
                "toolCallId": card.call_id,
                "taskId": card.task_id,
                "command": capped(shell.map_or(card.label.as_str(), |shell| shell.command.as_str())),
                "cwd": shell.map(|shell| capped(&shell.workdir)),
            }),
        )
    }

    fn completed(&self, card: &TaskCard) -> Value {
        let result = card.result.as_ref();
        let output = result
            .and_then(|result| result.get(RESULT_OUTPUT))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let shell = result
            .and_then(|result| result.get(RESULT_SHELL))
            .and_then(|shell| serde_json::from_value::<ToolOutput>(shell.clone()).ok());
        let (exit_code, signal) = match shell {
            Some(ToolOutput::Shell(shell)) => (shell.exit_code, shell.signal),
            _ => (None, None),
        };
        let total = card
            .output_ref
            .as_ref()
            .map_or(output.len(), |reference| reference.byte_count);
        let mut params = fit_frame(
            TASK_COMPLETED,
            json!({
                "sessionId": self.parent,
                "taskId": card.task_id,
                "state": card.state,
                "exitCode": exit_code,
                "signal": signal,
                OUTPUT_FIELD: output,
                "truncated": true,
                "outputTotalBytes": total,
            }),
        );
        let shown = params[OUTPUT_FIELD].as_str().map_or(0, str::len);
        params["truncated"] = json!(shown < total || card.result_truncated);
        params
    }
}

/// Tells `outbound` the shell commands the session runs, background jobs
/// included, each time that may have changed, until the pump that spawned
/// it drops it.
pub(crate) async fn watch_shells(background: BackgroundTasks, outbound: Outbound) {
    let shells = background.shells();
    loop {
        let changed = future::or(shells.listen(), background.listen());
        outbound.shells_running(shells.snapshot().running(background.snapshot().cards()));
        changed.await;
    }
}

fn active(card: &TaskCard) -> bool {
    TASK_RUNNING_STATES.contains(&card.state.as_str())
}

/// Reports what `background` does until the pump that spawned it drops it:
/// each running task's transcript saves to every structured connection,
/// and with `ends`, the shells and the held subagent ends to a client that
/// reads `_caudra/*`.
pub(crate) async fn watch_tasks(
    background: BackgroundTasks,
    outbound: Outbound,
    parent: SessionId,
    ends: Option<TaskEnds>,
) {
    let saves = ends.as_ref().map_or_else(
        || Arc::new(Mutex::new(TranscriptSaves::new(parent.clone()))),
        |ends| Arc::clone(&ends.saves),
    );
    let mut vendor = ends.map(|ends| (TaskWatch::new(parent, &background.list()), ends));
    loop {
        let changed = background.listen();
        if let Some((shells, ends)) = &mut vendor {
            let snapshot = background.snapshot();
            let settled = |card: &TaskCard| {
                background.resident_invocation_status(&card.task_id, &card.invocation_id)
            };
            for (method, params) in shells.observe(snapshot.cards(), settled) {
                outbound.notify_ext(method, params);
            }
            ends.release(&outbound, &snapshot);
        }
        match tell_saves(&background, &saves, &outbound) {
            Some(due) => {
                future::or(changed, async {
                    Timer::at(due).await;
                })
                .await;
            }
            None => changed.await,
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_agent::CancelToken;
    use caudra_agent::StoredSession;
    use caudra_agent::headless::SavedRun;
    use caudra_agent::tools::ToolEffect;
    use caudra_agent::types::{
        AskedQuestion, QuestionEvent, ShellOutput, ToolStartEvent, TurnCompleteEvent,
    };
    use caudra_providers::{Billing, Message, TokenUsage};
    use caudra_storage::StateDir;
    use caudra_storage::background::{JobOwner, JobPayload, ShellJobMetadata, TaskRecord};
    use caudra_storage::usage_ledger::LedgerPurpose;
    use flume::Receiver;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::asks::REQUEST_PERMISSION_METHOD;
    use crate::dispatch::SESSION_CANCEL;
    use crate::errors::unknown_session;
    use crate::outbound::{AskKind, ConnectionId, Frame, KEPT_CHILDREN};
    use crate::server::Server;
    use crate::test_support::{
        CAUDRA_REQUEST_ID, PROMPT_ID, TestServer, owe, permission_manager, permission_request,
        thought_timeline,
    };
    use crate::translate::tests::{FIRST_PART, SECOND_PART};

    const PARENT: &str = "parent-session";
    const SUBAGENT: &str = "tsk_explore-1";
    const DELEGATING_CALL: &str = "toolu_task";
    const LABEL: &str = "Find the bug";
    const PROMPT: &str = "Look through src for the panic";
    const MODEL: &str = "openai/gpt-5";
    const CALL: &str = "toolu_read";
    const TOOL: &str = "file_read";
    const SUMMARY: &str = "src/lib.rs";
    const OUTPUT: &str = "The panic is in parse()";
    const FAILURE: &str = "provider refused";
    const SESSION_UPDATE: &str = "session/update";
    const OUTPUT_TOKENS: u64 = 40;
    const CONTEXT_SIZE: u32 = 50_000;
    const CONTEXT_WINDOW: u32 = 200_000;
    const TASK: &str = "shell-cargo";
    const INVOCATION: &str = "invocation-1";
    const COMMAND: &str = "cargo test";
    const WORKDIR: &str = "/project";
    const SHELL_MODE: &str = "build";
    const TIMEOUT_MS: u64 = 600_000;
    const EXIT_CODE: i32 = 101;
    const RUNNING: &str = "running";
    const SUCCEEDED: &str = "succeeded";
    const FAILED_STATE: &str = "failed";
    const INVALID_PARAMS: i64 = -32602;
    /// What names each subagent that fills what a session keeps.
    const FILLER: &str = "filler-";
    const UNSENT_ASK: i64 = 1;
    const NEXT_CALL: &str = "next-child-call";
    const NESTED: &str = "explore-2";
    const INJECTED: &str = "injected";
    const PROMPT_PROGRESS: &str = "prompt_progress";
    const PREFILL_DONE: u32 = 1_024;
    const PREFILL_TOTAL: u32 = 4_096;
    const QUESTION_TITLE: &str = "Which implementation should run?";
    const QUESTION_UNICODE: &str = "é";
    const VENDOR_FAILURE_BEFORE_SESSIONS: &str = r#"[{"jsonrpc":"2.0","method":"_caudra/subagent/spawned","params":{"sessionId":"parent-session","subagentId":"tsk_explore-1","description":"Find the bug","model":"openai/gpt-5"}},{"jsonrpc":"2.0","method":"_caudra/subagent/finished","params":{"sessionId":"parent-session","subagentId":"tsk_explore-1","status":"failed","error":"provider refused","durationMs":0,"toolCalls":0,"turns":0,"tokensUsed":0}}]"#;

    #[test_case(true, false; "question_header")]
    #[test_case(false, false; "question_text")]
    #[test_case(true, true; "bounded_question_header")]
    fn sessions_question_cards_use_bounded_descriptive_titles(header: bool, long: bool) {
        let mut h = Harness::new(ChildTier::Sessions);
        h.outbound.structured(true);
        h.feed(read_start(), Duration::ZERO);
        let text = if long {
            QUESTION_UNICODE.repeat(MAX_TEXT_FIELD_BYTES)
        } else {
            QUESTION_TITLE.into()
        };
        h.feed(
            AgentEvent::Question(Box::new(QuestionEvent {
                request_id: CALL.into(),
                call_id: Some(CALL.into()),
                questions: vec![AskedQuestion {
                    header: if header { text.clone() } else { String::new() },
                    question: text.clone(),
                    ..AskedQuestion::default()
                }],
                ..QuestionEvent::default()
            })),
            Duration::ZERO,
        );
        let frames = h.sent();
        let asked = frames
            .iter()
            .find(|frame| frame["method"] == crate::asks::NATIVE_QUESTION)
            .unwrap();
        assert_eq!(asked["params"]["toolCall"]["title"], capped(&text));
        assert_eq!(asked["params"]["toolCall"]["toolCallId"], CALL);
        assert!(asked["params"]["toolCall"]["_meta"][META_NAMESPACE]["card"].is_object());
    }

    #[test_case(ChildTier::Vendor; "pre_sessions_vendor_failure_bytes")]
    fn vendor_lifecycle_matches_the_pre_sessions_wire(tier: ChildTier) {
        let mut h = Harness::new(tier);
        h.feed(
            finished(SubagentEnd::Failed {
                error: FAILURE.into(),
                partial: None,
            }),
            Duration::ZERO,
        );
        assert_eq!(
            serde_json::to_vec(&h.sent()).unwrap(),
            VENDOR_FAILURE_BEFORE_SESSIONS.as_bytes()
        );
    }

    #[test_case(false, false; "observation_is_live")]
    #[test_case(true, false; "guidance_is_not_duplicated")]
    #[test_case(true, true; "guidance_with_interleaved_tool_event")]
    fn sessions_keep_observations_without_repeating_guidance(guidance: bool, interleaved: bool) {
        let mut h = Harness::new(ChildTier::Sessions);
        h.outbound.structured(true);
        if guidance {
            h.feed(
                AgentEvent::ChildUserMessage {
                    id: MessageId::generate(),
                    text: PROMPT.into(),
                },
                Duration::ZERO,
            );
        }
        if interleaved {
            h.feed(read_start(), Duration::ZERO);
        }
        h.feed(
            AgentEvent::Injected {
                text: PROMPT.into(),
                task_event: None,
                peer_event: None,
                automation_event: None,
                autopilot_event: None,
            },
            Duration::ZERO,
        );
        let frames = h.sent();
        let notices: Vec<_> = frames
            .iter()
            .filter(|frame| frame["params"]["event"]["type"] == INJECTED)
            .collect();
        assert_eq!(notices.len(), usize::from(!guidance));
        if !guidance {
            assert_eq!(notices[0]["params"]["sessionId"], child_sid());
            assert_eq!(notices[0]["params"]["event"]["text"], PROMPT);
        }
    }

    #[test_case(PROMPT; "reset_names_the_discarded_message")]
    fn sessions_reset_the_old_message_before_the_replacement(text: &str) {
        let mut h = Harness::new(ChildTier::Sessions);
        h.outbound.structured(true);
        let old = MessageId::generate();
        let new = MessageId::generate();
        for event in [
            AgentEvent::MessageStarted {
                id: old,
                model: MODEL.into(),
                thinking: None,
            },
            AgentEvent::TextDelta { text: text.into() },
            AgentEvent::StreamReset,
            AgentEvent::MessageStarted {
                id: new,
                model: MODEL.into(),
                thinking: None,
            },
            AgentEvent::TextDelta {
                text: OUTPUT.into(),
            },
        ] {
            h.feed(event, Duration::ZERO);
        }
        let frames = h.sent();
        let conversation: Vec<_> = frames
            .iter()
            .filter(|frame| frame["params"]["sessionId"] == child_sid())
            .collect();
        assert_eq!(conversation.len(), 3);
        assert_eq!(
            conversation[0]["params"]["update"]["messageId"],
            old.to_string()
        );
        assert_eq!(
            conversation[1]["params"],
            json!({ "sessionId": child_sid(), "runId": null, "event": { "type": structured::STREAM_RESET, "messageId": old.to_string() } })
        );
        assert_eq!(
            conversation[2]["params"]["update"]["messageId"],
            new.to_string()
        );
    }

    /// A child's reasoning parts are thoughts of their own on its session,
    /// as the parent's are.
    #[test_case(false, &[0, 0] ; "one_part_stays_one_thought")]
    #[test_case(true, &[0, 1] ; "a_boundary_starts_the_next_thought")]
    fn a_childs_thinking_boundary_starts_the_next_thought(boundary: bool, runs: &[usize]) {
        let mut h = Harness::new(ChildTier::Sessions);
        let id = MessageId::generate();
        let thinking = || AgentEvent::ThinkingDelta {
            text: OUTPUT.into(),
        };
        let mut events = vec![
            AgentEvent::MessageStarted {
                id,
                model: MODEL.into(),
                thinking: None,
            },
            thinking(),
        ];
        if boundary {
            events.push(AgentEvent::ThinkingBoundary);
        }
        events.push(thinking());
        for event in events {
            h.feed(event, Duration::ZERO);
        }
        let ids: Vec<Value> = h
            .sent()
            .iter()
            .filter(|frame| frame["params"]["sessionId"] == child_sid())
            .map(|frame| frame["params"]["update"]["messageId"].clone())
            .collect();
        let expected: Vec<Value> = runs
            .iter()
            .map(|run| json!(format!("{id}{}{run}", translate::THOUGHT_ID_INFIX)))
            .collect();
        assert_eq!(ids, expected);
    }

    /// A structured client hears how long each of a child's thoughts took
    /// right after its last chunk, before the next thought begins.
    #[test]
    fn each_of_a_childs_thought_durations_follows_its_own_chunks() {
        let mut h = Harness::new(ChildTier::Sessions);
        h.outbound.structured(true);
        let id = MessageId::generate();
        let events = [
            AgentEvent::MessageStarted {
                id,
                model: MODEL.into(),
                thinking: None,
            },
            AgentEvent::ThinkingDelta {
                text: FIRST_PART.into(),
            },
            AgentEvent::ThinkingBoundary,
            AgentEvent::ThinkingDelta {
                text: SECOND_PART.into(),
            },
            AgentEvent::TextDelta {
                text: OUTPUT.into(),
            },
        ];
        for event in events {
            h.feed(event, Duration::ZERO);
        }

        let thought = |run: usize| json!(format!("{id}{}{run}", translate::THOUGHT_ID_INFIX));
        let took = json!(structured::THINKING_DURATION);
        assert_eq!(
            thought_timeline(&h.sent()),
            [thought(0), took.clone(), thought(1), took]
        );
    }

    #[test_case(ChildTier::Sessions => 2 ; "sessions_show_it_on_the_child_session")]
    #[test_case(ChildTier::Standard => 0 ; "standard")]
    #[test_case(ChildTier::Vendor => 0 ; "vendor")]
    #[test_case(ChildTier::Projected => 0 ; "projected")]
    fn a_childs_prefill_progress_never_reaches_the_parent_session(tier: ChildTier) -> usize {
        let mut h = Harness::new(tier);
        h.outbound.structured(true);
        for (processed, total) in [(PREFILL_DONE, PREFILL_TOTAL), (0, 0)] {
            h.feed(
                AgentEvent::PromptProgress {
                    processed,
                    total,
                    cache: 0,
                },
                Duration::ZERO,
            );
        }
        let progress: Vec<_> = h
            .sent()
            .into_iter()
            .filter(|frame| frame["params"]["event"]["type"] == PROMPT_PROGRESS)
            .collect();
        assert!(
            progress
                .iter()
                .all(|frame| frame["params"]["sessionId"] == child_sid())
        );
        progress.len()
    }

    #[test_case(false; "child_card_stays_on_child_after_call_disappears")]
    #[test_case(true; "fallback_stays_on_parent_after_call_appears")]
    fn sessions_permissions_remember_their_target_and_replay_a_complete_card(fallback: bool) {
        let mut h = Harness::new(ChildTier::Sessions);
        h.outbound.structured(true);
        let mut request = permission_request();
        request.id = CALL.into();
        if !fallback {
            h.feed(read_start(), Duration::ZERO);
        }
        h.feed(
            AgentEvent::PermissionRequest(Box::new(request)),
            Duration::ZERO,
        );
        let sid = if fallback {
            PARENT.to_owned()
        } else {
            child_sid()
        };
        let (late, received) = Outbound::connection(ConnectionId::next(), usize::MAX, usize::MAX);
        late.structured(true);
        h.outbound.join(&late);
        let frames: Vec<_> = received
            .queue
            .drain()
            .map(|frame| frame.message())
            .collect();
        let asked = frames
            .iter()
            .find(|frame| frame["method"] == REQUEST_PERMISSION_METHOD)
            .unwrap();
        let card = &asked["params"]["toolCall"];
        assert_eq!(asked["params"]["sessionId"], sid);
        assert!(card["title"].is_string());
        assert!(card["kind"].is_string());
        assert!(card["_meta"][META_NAMESPACE]["card"].is_object());
        assert_eq!(card["_meta"][META_NAMESPACE][META_SUBAGENT_ID], SUBAGENT);
        if fallback {
            h.feed(read_start(), Duration::ZERO);
        } else {
            h.work.tracked.get_mut(SUBAGENT).unwrap().open.clear();
        }
        h.sent();
        h.feed(
            AgentEvent::PermissionRequestResolved {
                request_id: CALL.into(),
                source_request_id: CALL.into(),
                by: None,
            },
            Duration::ZERO,
        );
        let resolved = h
            .sent()
            .into_iter()
            .find(|frame| frame["method"] == NATIVE_PERMISSION_RESOLVED)
            .unwrap();
        assert_eq!(resolved["params"]["sessionId"], sid);
    }

    #[test_case(DELEGATING_CALL; "direct_child")]
    #[test_case(CALL; "nested_child_links_to_its_own_delegating_call")]
    fn sessions_announce_bounded_prompts_in_the_root_session_namespace(parent_call: &str) {
        let mut h = Harness::new(ChildTier::Sessions);
        let mut child = info();
        child.parent_tool_use_id = parent_call.into();
        child.prompt = Some(PROMPT.repeat(MAX_TEXT_FIELD_BYTES));
        child.thinking = Some(MODEL.repeat(MAX_TEXT_FIELD_BYTES));
        h.feed_as(&child, progress(0), Duration::ZERO);
        let frames = h.sent();
        let spawned = &frames[0];
        assert_eq!(
            spawned["params"]["childSessionId"],
            child_session_id(&SessionId::from(PARENT), SUBAGENT).to_string()
        );
        assert_eq!(spawned["params"]["parentToolCallId"], parent_call);
        assert!(spawned["params"]["prompt"].as_str().unwrap().len() <= MAX_TEXT_FIELD_BYTES);
        assert!(serde_json::to_vec(spawned).unwrap().len() <= MAX_FRAME_BYTES);
    }

    /// A nested child is announced on the session that shows the call delegating it, and an ask
    /// with no call of its own shown lands there, at that call, which a client can find. A
    /// first-level child's stays on the parent session, as does that of a nested child that
    /// outlived its delegator, at the parent's call it descends from.
    #[test_case(true, false => (child_sid(), CALL.to_owned()) ; "nested")]
    #[test_case(false, false => (PARENT.to_owned(), DELEGATING_CALL.to_owned()) ; "first_level")]
    #[test_case(true, true => (PARENT.to_owned(), DELEGATING_CALL.to_owned()) ; "nested_after_its_delegator_ended")]
    fn sessions_ask_a_child_where_its_delegating_call_is_shown(
        nested: bool,
        delegator_ended: bool,
    ) -> (String, String) {
        let mut h = Harness::new(ChildTier::Sessions);
        h.outbound.structured(true);
        h.feed(read_start(), Duration::ZERO);
        let mut child = info();
        child.task_id = NESTED.into();
        if nested {
            child.parent_tool_use_id = CALL.into();
        }
        let before = now_epoch();
        h.feed_as(&child, progress(0), Duration::ZERO);
        let spawned = h
            .sent()
            .into_iter()
            .find(|frame| {
                frame["method"] == SUBAGENT_SPAWNED && frame["params"]["subagentId"] == NESTED
            })
            .unwrap();
        assert!(spawned["params"]["startedAt"].as_u64().unwrap() >= before);
        if delegator_ended {
            h.feed(finished(completed()), Duration::ZERO);
        }
        let mut request = permission_request();
        request.id = NEXT_CALL.into();
        h.feed_as(
            &child,
            AgentEvent::PermissionRequest(Box::new(request)),
            Duration::ZERO,
        );

        let asked = h
            .sent()
            .into_iter()
            .find(|frame| frame["method"] == REQUEST_PERMISSION_METHOD)
            .unwrap();
        if !delegator_ended {
            assert_eq!(
                spawned["params"]["parentSessionId"],
                asked["params"]["sessionId"]
            );
            assert_eq!(
                spawned["params"]["parentToolCallId"],
                asked["params"]["toolCall"]["toolCallId"]
            );
        }
        (
            asked["params"]["sessionId"].as_str().unwrap().to_owned(),
            asked["params"]["toolCall"]["toolCallId"]
                .as_str()
                .unwrap()
                .to_owned(),
        )
    }

    const STARTED_AT: u64 = 1_700_000_000;

    /// A child announced after it started, as to a connection that opened its session later or
    /// after a restart, says when it started rather than when it was announced.
    #[test]
    fn sessions_announce_when_the_task_started() {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().into());
        let mut stored = StoredSession::new(MODEL, WORKDIR);
        stored.save(&storage).unwrap();
        let background = smol::block_on(BackgroundTasks::spawn(storage, stored.id)).unwrap();
        background.insert_record_for_test(TaskRecord {
            payload: JobPayload::Agent,
            owner: JobOwner::Main,
            created_at: STARTED_AT,
            updated_at: STARTED_AT,
            sequence: 0,
            task_id: SUBAGENT.into(),
            invocation_id: INVOCATION.into(),
            root_call_id: DELEGATING_CALL.into(),
            generation: background.generation(),
            state: RUNNING.into(),
            background: true,
            receipt_accepted: true,
            mode: SHELL_MODE.into(),
            request: json!({ "call_id": DELEGATING_CALL }),
            outcome: None,
            output_ref: None,
            spec: Value::Null,
            events: Vec::new(),
        });
        let mut h = Harness::new(ChildTier::Sessions);
        h.work.replace_background(Some(background.clone()));

        h.feed(progress(0), Duration::ZERO);

        let frames = h.sent();
        let spawned = frames
            .iter()
            .find(|frame| frame["method"] == SUBAGENT_SPAWNED)
            .unwrap();
        assert_eq!(spawned["params"]["startedAt"], STARTED_AT);
        smol::block_on(background.shutdown()).unwrap();
    }

    #[test_case(false; "late_attach")]
    #[test_case(true; "reload")]
    fn sessions_late_readers_start_at_a_message_boundary_without_orphan_updates(reload: bool) {
        let mut h = Harness::new(ChildTier::Sessions);
        h.outbound.structured(true);
        h.feed(read_start(), Duration::ZERO);
        let (late, received) = Outbound::connection(ConnectionId::next(), usize::MAX, usize::MAX);
        late.structured(true);
        h.outbound.join(&late);
        if reload {
            attach(&h, &late, true);
        }
        received.queue.drain();
        h.feed(
            AgentEvent::TextDelta {
                text: PROMPT.into(),
            },
            Duration::ZERO,
        );
        assert!(received.queue.is_empty());
        h.feed(
            AgentEvent::MessageStarted {
                id: MessageId::generate(),
                model: MODEL.into(),
                thinking: None,
            },
            Duration::ZERO,
        );
        h.feed(
            AgentEvent::ToolOutput {
                id: CALL.into(),
                content: OUTPUT.into(),
            },
            Duration::ZERO,
        );
        h.feed(
            AgentEvent::TextDelta {
                text: OUTPUT.into(),
            },
            Duration::ZERO,
        );
        h.feed(
            AgentEvent::ToolPending {
                id: NEXT_CALL.into(),
                name: TOOL.into(),
            },
            Duration::ZERO,
        );
        let frames: Vec<_> = received
            .queue
            .drain()
            .map(|frame| frame.message())
            .collect();
        assert!(
            frames
                .iter()
                .any(|frame| frame["params"]["update"]["content"]["text"] == OUTPUT)
        );
        assert!(
            frames
                .iter()
                .any(|frame| frame["params"]["update"]["toolCallId"] == NEXT_CALL)
        );
        assert!(frames.iter().any(|frame| frame["params"]["event"]["type"]
            == structured::TOOL_PENDING
            && frame["params"]["event"]["id"] == NEXT_CALL));
        assert!(
            !frames
                .iter()
                .any(|frame| frame["params"]["update"]["toolCallId"] == CALL)
        );
    }

    #[test_case(false, false, false, false, ChildTier::Projected; "no_capabilities")]
    #[test_case(false, false, true, true, ChildTier::Projected; "sessions_without_child_work")]
    #[test_case(false, true, false, true, ChildTier::Vendor; "plain_client_unchanged")]
    #[test_case(false, true, true, false, ChildTier::Vendor; "vendor_unchanged")]
    #[test_case(false, true, true, true, ChildTier::Sessions; "sessions")]
    #[test_case(true, true, true, true, ChildTier::Standard; "standard_wins")]
    fn child_sessions_need_all_capabilities(
        standard: bool,
        vendor: bool,
        structured: bool,
        sessions: bool,
        expected: ChildTier,
    ) {
        let mut capabilities =
            json!({ "_meta": { CLIENT_CHILD_WORK: vendor, CLIENT_CHILD_SESSIONS: sessions } });
        if structured {
            capabilities["_meta"][crate::structured::CAPABILITY] = json!(STRUCTURED_REVISION);
        }
        if standard {
            capabilities["subagents"] = json!({});
        }
        let capabilities = serde_json::from_value(capabilities).unwrap();
        assert_eq!(ChildTier::of(&capabilities), expected);
    }

    #[test_case(false; "start_and_cancel")]
    #[test_case(true; "draft_reset_and_same_id_restart")]
    fn sessions_calls_use_the_parent_structured_renderer(reset: bool) {
        let mut h = Harness::new(ChildTier::Sessions);
        h.outbound.structured(true);
        h.feed(
            AgentEvent::ToolPending {
                id: CALL.into(),
                name: TOOL.into(),
            },
            Duration::ZERO,
        );
        if reset {
            h.feed(AgentEvent::StreamReset, Duration::ZERO);
            h.feed(
                AgentEvent::ToolPending {
                    id: CALL.into(),
                    name: TOOL.into(),
                },
                Duration::ZERO,
            );
        }
        h.feed(read_start(), Duration::ZERO);
        h.feed(
            AgentEvent::SubagentFinished {
                end: SubagentEnd::Cancelled { partial: None },
            },
            Duration::ZERO,
        );
        let frames = h.sent();
        let announced = &frames[0]["params"];
        assert_eq!(
            announced["childSessionId"],
            child_session_id(&SessionId::from(PARENT), SUBAGENT).to_string()
        );
        assert_eq!(announced["parentToolCallId"], DELEGATING_CALL);
        assert_eq!(announced["prompt"], PROMPT);
        let updates: Vec<_> = frames
            .iter()
            .filter(|frame| frame["method"] == SESSION_UPDATE)
            .collect();
        assert!(
            updates
                .iter()
                .all(|frame| frame["params"]["sessionId"] != PARENT)
        );
        assert!(
            updates
                .iter()
                .all(|frame| frame["params"]["update"]["toolCallId"] == CALL)
        );
        assert!(
            updates
                .iter()
                .all(
                    |frame| frame["params"]["update"]["_meta"][META_NAMESPACE][META_SUBAGENT_ID]
                        == SUBAGENT
                )
        );
        assert_eq!(
            updates[0]["params"]["update"]["_meta"][META_NAMESPACE]["stage"],
            json!(structured::Stage::Drafting)
        );
        assert!(updates[0]["params"]["update"]["_meta"][META_NAMESPACE]["card"].is_object());
        let states: Vec<_> = updates
            .iter()
            .map(|frame| frame["params"]["update"]["status"].clone())
            .collect();
        let failed = states
            .iter()
            .filter(|status| **status == STATUS_FAILED)
            .count();
        assert_eq!(failed, if reset { 2 } else { 1 });
        if reset {
            assert_eq!(updates[1]["params"]["update"]["status"], STATUS_FAILED);
            assert_eq!(
                updates[1]["params"]["update"]["_meta"][META_NAMESPACE]["stage"],
                Value::Null
            );
            assert_eq!(updates[2]["params"]["update"]["sessionUpdate"], "tool_call");
        }
        assert!(h.work.tracked.is_empty());
    }

    struct Harness {
        work: ChildWork,
        outbound: Outbound,
        frames: Receiver<Frame>,
        pending: PendingState,
        permissions: Arc<PermissionManager>,
        registry: ToolRegistry,
        started: Instant,
    }

    impl Harness {
        fn new(tier: ChildTier) -> Self {
            let (outbound, frames) = Outbound::channel();
            Self {
                work: ChildWork::new(tier, SessionId::from(PARENT), Children::default(), None),
                outbound,
                frames,
                pending: PendingState::default(),
                permissions: permission_manager(),
                registry: ToolRegistry::default(),
                started: Instant::now(),
            }
        }

        fn feed(&mut self, event: AgentEvent, after: Duration) {
            self.feed_as(&info(), event, after);
        }

        fn feed_as(&mut self, info: &SubagentInfo, event: AgentEvent, after: Duration) {
            let ctx = ChildContext {
                outbound: &self.outbound,
                pending: &self.pending,
                permissions: &self.permissions,
                registry: &self.registry,
                cwd: Path::new(WORKDIR),
                home: None,
                announced: &OpenCalls::new(),
            };
            self.work.observe(&ctx, info, event, self.started + after);
        }

        fn sent(&self) -> Vec<Value> {
            self.frames.drain().map(|frame| frame.message()).collect()
        }
    }

    fn info() -> SubagentInfo {
        SubagentInfo {
            parent_tool_use_id: DELEGATING_CALL.into(),
            task_id: SUBAGENT.into(),
            name: LABEL.into(),
            prompt: Some(PROMPT.into()),
            model: Some(MODEL.into()),
            thinking: None,
            fast: false,
            steer_tx: None,
            control: None,
        }
    }

    fn read_start() -> AgentEvent {
        AgentEvent::ToolStart(Box::new(ToolStartEvent {
            id: CALL.into(),
            tool: Arc::from(TOOL),
            effect: ToolEffect::Unknown,
            summary: SUMMARY.into(),
            render_header: None,
            annotation: None,
            input: None,
            raw_input: None,
            output: None,
            early: false,
        }))
    }

    fn progress(tools: u32) -> AgentEvent {
        AgentEvent::SubagentProgress {
            progress: caudra_agent::SubagentProgress {
                activity: SubagentActivity::tool(Arc::from(TOOL), SUMMARY),
                tools,
                elapsed: Duration::ZERO,
            },
        }
    }

    fn turn() -> AgentEvent {
        AgentEvent::TurnComplete(Box::new(TurnCompleteEvent {
            interrupted: false,
            message: Message::default(),
            usage: TokenUsage {
                output: OUTPUT_TOKENS,
                ..TokenUsage::default()
            },
            model: String::new(),
            provider: String::new(),
            purpose: LedgerPurpose::Chat,
            cost: None,
            billing: Billing::Api,
            account: None,
            context_size: Some(CONTEXT_SIZE),
            context_window: CONTEXT_WINDOW,
        }))
    }

    fn finished(end: SubagentEnd) -> AgentEvent {
        AgentEvent::SubagentFinished { end }
    }

    fn completed() -> SubagentEnd {
        SubagentEnd::Completed {
            output: OUTPUT.into(),
        }
    }

    fn child_sid() -> String {
        child_session_id(&SessionId::from(PARENT), SUBAGENT)
            .0
            .to_string()
    }

    fn methods(frames: &[Value]) -> Vec<&str> {
        frames
            .iter()
            .map(|frame| frame["method"].as_str().unwrap())
            .collect()
    }

    #[test_case(json!({}) => ChildTier::Projected ; "nothing_advertised_projects")]
    #[test_case(json!({"_meta": {CLIENT_CHILD_WORK: true}}) => ChildTier::Vendor ; "vendor_meta_flag")]
    #[test_case(json!({"_meta": {CLIENT_CHILD_WORK: false}}) => ChildTier::Projected ; "vendor_flag_off")]
    #[test_case(json!({"_meta": {CLIENT_CHILD_WORK: "yes"}}) => ChildTier::Projected ; "vendor_flag_not_boolean")]
    #[test_case(json!({"subagents": {}}) => ChildTier::Standard ; "subagents_capability")]
    #[test_case(json!({"subagents": {}, "_meta": {CLIENT_CHILD_WORK: true}}) => ChildTier::Standard ; "standard_wins_over_vendor")]
    fn the_tier_follows_the_client_capabilities(capabilities: Value) -> ChildTier {
        ChildTier::of(&serde_json::from_value(capabilities).unwrap())
    }

    #[test]
    fn standard_announces_the_child_before_its_traffic() {
        let mut harness = Harness::new(ChildTier::Standard);
        harness.feed(read_start(), Duration::ZERO);
        let frames = harness.sent();

        assert_eq!(methods(&frames), [SESSION_UPDATE, SESSION_UPDATE]);
        assert_eq!(frames[0]["params"]["sessionId"], PARENT);
        assert_eq!(
            frames[0]["params"]["update"],
            json!({
                "sessionUpdate": "subagent_update",
                "sessionId": child_sid(),
                "title": LABEL,
                "description": PROMPT,
                "capabilities": {"cancel": {}},
                "state": {"state": "running"},
            })
        );
        assert_eq!(frames[1]["params"]["sessionId"], child_sid());
        assert_eq!(frames[1]["params"]["update"]["sessionUpdate"], "tool_call");
        assert_eq!(frames[1]["params"]["update"]["toolCallId"], CALL);
    }

    #[test_case(completed() => json!({"state": "idle", "stopReason": "end_turn"}) ; "completed_ends_the_turn")]
    #[test_case(SubagentEnd::Cancelled { partial: None } => json!({"state": "idle", "stopReason": "cancelled"}) ; "cancelled")]
    #[test_case(
        SubagentEnd::Failed { error: FAILURE.into(), partial: None }
        => json!({"state": "idle", "stopReason": "error", "error": {"code": -32603, "message": FAILURE}})
        ; "failed_carries_the_error"
    )]
    fn standard_reports_the_end_as_an_idle_state(end: SubagentEnd) -> Value {
        let mut harness = Harness::new(ChildTier::Standard);
        harness.feed(read_start(), Duration::ZERO);
        harness.sent();
        harness.feed(finished(end), Duration::ZERO);
        let frames = harness.sent();

        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["params"]["sessionId"], child_sid());
        assert_eq!(frames[0]["params"]["update"]["status"], STATUS_FAILED);
        assert_eq!(frames[1]["params"]["sessionId"], PARENT);
        assert_eq!(frames[1]["params"]["update"]["sessionId"], child_sid());
        frames[1]["params"]["update"]["state"].clone()
    }

    #[test]
    fn standard_streams_the_child_reply_on_its_own_session_only() {
        let mut harness = Harness::new(ChildTier::Standard);
        harness.feed(read_start(), Duration::ZERO);
        harness.feed(
            AgentEvent::TextDelta {
                text: OUTPUT.into(),
            },
            Duration::ZERO,
        );
        let frames = harness.sent();

        let on_parent: Vec<_> = frames
            .iter()
            .filter(|frame| frame["params"]["sessionId"] == PARENT)
            .map(|frame| frame["params"]["update"]["sessionUpdate"].clone())
            .collect();
        assert_eq!(on_parent, [json!("subagent_update")]);
        assert_eq!(frames[2]["params"]["update"]["content"]["text"], OUTPUT);
    }

    /// A subagent announced while the session keeps as many still working
    /// as it can is shown to no connection attaching after, on each tier
    /// that announces subagents.
    #[test_case(ChildTier::Standard ; "standard")]
    #[test_case(ChildTier::Vendor ; "vendor")]
    fn a_subagent_past_what_a_session_keeps_reaches_no_connection_attaching_after(tier: ChildTier) {
        let (mut harness, _) = past_what_a_session_keeps(tier);
        let (late, late_frames) =
            Outbound::connection(ConnectionId::next(), usize::MAX, usize::MAX);
        harness.outbound.join(&late);

        let output = AgentEvent::ToolOutput {
            id: CALL.into(),
            content: OUTPUT.into(),
        };
        harness.feed(output, Duration::ZERO);
        harness.feed(finished(completed()), Duration::ZERO);

        let naming = |frames: &[Value]| {
            frames
                .iter()
                .filter(|frame| frame.to_string().contains(SUBAGENT))
                .count()
        };
        let late: Vec<_> = late_frames
            .queue
            .drain()
            .map(|frame| frame.message())
            .collect();
        assert!(
            naming(&harness.sent()) > 0,
            "those it was introduced to see it"
        );
        assert_eq!(naming(&late), 0);
    }

    /// A session that keeps as many subagents still working as it can, and
    /// the frame that announced [`SUBAGENT`] after them, which it does not
    /// keep.
    fn past_what_a_session_keeps(tier: ChildTier) -> (Harness, Value) {
        let mut harness = Harness::new(tier);
        harness.outbound = harness.outbound.session();
        harness.outbound.keep_runs(SavedRun::default());
        for filler in 0..KEPT_CHILDREN {
            let working = SubagentInfo {
                task_id: format!("{FILLER}{filler}"),
                ..info()
            };
            harness.feed_as(&working, read_start(), Duration::ZERO);
        }
        harness.sent();
        harness.feed(read_start(), Duration::ZERO);
        let announced = harness.sent().swap_remove(0);
        (harness, announced)
    }

    fn attach(harness: &Harness, connection: &Outbound, load: bool) {
        if load {
            harness
                .outbound
                .attach(connection, &SessionId::from(PARENT), || Ok(Vec::new()))
                .unwrap();
        } else {
            harness.outbound.join(connection);
        }
    }

    fn ask() -> AgentEvent {
        AgentEvent::PermissionRequest(Box::new(permission_request()))
    }

    fn ask_changed() -> AgentEvent {
        AgentEvent::PermissionRequestUpdated(Box::new(permission_request()))
    }

    /// What reaches `frames`, but for the frames that show the subagents
    /// that fill what the session keeps.
    fn not_of_fillers(frames: &Receiver<Frame>) -> Vec<Value> {
        frames
            .drain()
            .map(|frame| frame.message())
            .filter(|frame| !frame.to_string().contains(FILLER))
            .collect()
    }

    /// A subagent a connection was shown nothing of, past what the session
    /// keeps, is introduced to it by the frame that announced it to the
    /// rest before its question reaches it, asked before the connection
    /// attached or after.
    #[test_case(ChildTier::Standard, true, true ; "standard_asked_before_a_load")]
    #[test_case(ChildTier::Standard, true, false ; "standard_asked_before_a_resume")]
    #[test_case(ChildTier::Standard, false, true ; "standard_asked_after_a_load")]
    #[test_case(ChildTier::Vendor, true, true ; "vendor_asked_before_a_load")]
    #[test_case(ChildTier::Vendor, false, false ; "vendor_asked_after_a_resume")]
    fn a_hidden_subagent_is_introduced_ahead_of_its_question(
        tier: ChildTier,
        asked_first: bool,
        load: bool,
    ) {
        let (mut harness, announced) = past_what_a_session_keeps(tier);
        let (late, late_frames) =
            Outbound::connection(ConnectionId::next(), usize::MAX, usize::MAX);

        if asked_first {
            harness.feed(ask(), Duration::ZERO);
            attach(&harness, &late, load);
        } else {
            attach(&harness, &late, load);
            harness.feed(ask(), Duration::ZERO);
        }

        let asked = harness.sent().pop().expect("the others are asked");
        assert_eq!(not_of_fillers(&late_frames.queue), [announced, asked]);
    }

    /// A connection that loads again while a hidden subagent's question to
    /// it is open is introduced to that subagent again, so it is shown how
    /// the question changes.
    #[test_case(ChildTier::Standard ; "standard")]
    #[test_case(ChildTier::Vendor ; "vendor")]
    fn a_connection_loading_again_is_introduced_again_to_a_subagent_asking_it(tier: ChildTier) {
        let (mut harness, announced) = past_what_a_session_keeps(tier);
        let (late, late_frames) =
            Outbound::connection(ConnectionId::next(), usize::MAX, usize::MAX);
        attach(&harness, &late, false);
        harness.feed(ask(), Duration::ZERO);
        late_frames.queue.drain();

        attach(&harness, &late, true);
        harness.feed(ask_changed(), Duration::ZERO);

        let changed = harness
            .sent()
            .pop()
            .expect("the others are shown the change");
        assert_eq!(not_of_fillers(&late_frames.queue), [announced, changed]);
    }

    /// How a subagent's question changes is shown only to the connections
    /// introduced to that subagent, never to one the question did not
    /// reach.
    #[test_case(ChildTier::Standard ; "standard")]
    #[test_case(ChildTier::Vendor ; "vendor")]
    fn a_subagents_question_changing_reaches_only_connections_it_was_introduced_to(
        tier: ChildTier,
    ) {
        let (mut harness, _) = past_what_a_session_keeps(tier);
        let (late, late_frames) =
            Outbound::connection(ConnectionId::next(), usize::MAX, usize::MAX);
        attach(&harness, &late, false);
        let unsent = AskKind::Permission {
            request_id: CAUDRA_REQUEST_ID.into(),
            exact_project_deny: false,
            tool_call_id: CAUDRA_REQUEST_ID.into(),
        };
        locked(&harness.pending).asks.insert(UNSENT_ASK, unsent);

        harness.feed(ask_changed(), Duration::ZERO);

        assert_eq!(methods(&harness.sent()), [SESSION_UPDATE]);
        assert_eq!(not_of_fillers(&late_frames.queue), Vec::<Value>::new());
    }

    #[test_case(ChildTier::Projected ; "projected")]
    #[test_case(ChildTier::Vendor ; "vendor")]
    fn child_calls_are_projected_onto_the_parent_once(tier: ChildTier) {
        let mut harness = Harness::new(tier);
        harness.feed(read_start(), Duration::ZERO);
        harness.feed(
            AgentEvent::TextDelta {
                text: OUTPUT.into(),
            },
            Duration::ZERO,
        );
        let frames = harness.sent();

        let calls: Vec<_> = frames
            .iter()
            .filter(|frame| frame["method"] == SESSION_UPDATE)
            .collect();
        assert_eq!(calls.len(), 1);
        let call = &calls[0]["params"];
        assert_eq!(call["sessionId"], PARENT);
        assert_eq!(call["update"]["toolCallId"], projected_id(SUBAGENT, CALL));
        assert_eq!(
            call["update"]["title"],
            format!("{LABEL}{TITLE_SEPARATOR}{SUMMARY}")
        );
        assert_eq!(
            call["update"]["_meta"][META_NAMESPACE][META_SUBAGENT_ID],
            SUBAGENT
        );
        let notified = frames.len() - calls.len();
        assert_eq!(notified, usize::from(tier == ChildTier::Vendor));
    }

    #[test]
    fn vendor_notifications_carry_the_documented_fields() {
        let mut harness = Harness::new(ChildTier::Vendor);
        owe(&harness.pending, PROMPT_ID);
        let prompt_id = locked(&harness.pending).turns.prompt_id().unwrap();
        harness.feed(progress(1), Duration::ZERO);
        harness.feed(turn(), PROGRESS_INTERVAL);
        harness.feed(finished(completed()), PROGRESS_INTERVAL * 2);
        let frames = harness.sent();

        assert_eq!(
            methods(&frames),
            [
                SUBAGENT_SPAWNED,
                SUBAGENT_PROGRESS,
                SUBAGENT_PROGRESS,
                SUBAGENT_FINISHED
            ]
        );
        let interval = u64::try_from(PROGRESS_INTERVAL.as_millis()).unwrap();
        let activity = format!("{TOOL}{TITLE_SEPARATOR}{SUMMARY}");
        let tokens = OUTPUT_TOKENS;
        let pct = u64::from(CONTEXT_SIZE) * PERCENT / u64::from(CONTEXT_WINDOW);
        assert_eq!(
            frames[0]["params"],
            json!({
                "sessionId": PARENT,
                "subagentId": SUBAGENT,
                "parentPromptId": prompt_id,
                "description": LABEL,
                "model": MODEL,
            })
        );
        assert_eq!(
            frames[1]["params"],
            json!({
                "sessionId": PARENT,
                "subagentId": SUBAGENT,
                "durationMs": 0,
                "turnCount": 0,
                "toolCallCount": 1,
                "tokensUsed": 0,
                "activity": activity,
            })
        );
        assert_eq!(
            frames[2]["params"],
            json!({
                "sessionId": PARENT,
                "subagentId": SUBAGENT,
                "durationMs": interval,
                "turnCount": 1,
                "toolCallCount": 1,
                "tokensUsed": tokens,
                "contextUsagePct": pct,
                "activity": activity,
            })
        );
        assert_eq!(
            frames[3]["params"],
            json!({
                "sessionId": PARENT,
                "subagentId": SUBAGENT,
                "status": STATUS_COMPLETED,
                "durationMs": interval * 2,
                "toolCalls": 1,
                "turns": 1,
                "tokensUsed": tokens,
                "output": OUTPUT,
            })
        );
    }

    #[test]
    fn vendor_failure_reports_status_and_error() {
        let mut harness = Harness::new(ChildTier::Vendor);
        harness.feed(
            finished(SubagentEnd::Failed {
                error: FAILURE.into(),
                partial: None,
            }),
            Duration::ZERO,
        );
        let frames = harness.sent();

        assert_eq!(methods(&frames), [SUBAGENT_SPAWNED, SUBAGENT_FINISHED]);
        assert_eq!(frames[1]["params"]["status"], STATUS_FAILED);
        assert_eq!(frames[1]["params"]["error"], FAILURE);
        assert!(frames[1]["params"].get(OUTPUT_FIELD).is_none());
    }

    #[test]
    fn progress_waits_out_the_interval_and_skips_what_did_not_change() {
        let mut harness = Harness::new(ChildTier::Vendor);
        let half = PROGRESS_INTERVAL / 2;
        for (tools, after) in [
            (1, Duration::ZERO),
            (2, half),
            (3, PROGRESS_INTERVAL),
            (3, PROGRESS_INTERVAL * 3),
        ] {
            harness.feed(progress(tools), after);
        }
        let counts: Vec<_> = harness
            .sent()
            .iter()
            .filter(|frame| frame["method"] == SUBAGENT_PROGRESS)
            .map(|frame| frame["params"]["toolCallCount"].clone())
            .collect();

        assert_eq!(counts, [json!(1), json!(3)]);
    }

    #[test]
    fn frames_and_text_fields_stay_within_their_caps() {
        let mut harness = Harness::new(ChildTier::Vendor);
        let huge = "é".repeat(MAX_FRAME_BYTES);
        let long_label = SubagentInfo {
            name: huge.clone(),
            ..info()
        };
        let end = finished(SubagentEnd::Completed { output: huge });
        harness.feed_as(&long_label, end, Duration::ZERO);
        let frames = harness.sent();

        assert_eq!(methods(&frames), [SUBAGENT_SPAWNED, SUBAGENT_FINISHED]);
        let description = frames[0]["params"]["description"].as_str().unwrap();
        assert!(description.len() <= MAX_TEXT_FIELD_BYTES);
        let size = serde_json::to_vec(&frames[1]).unwrap().len();
        assert!(size <= MAX_FRAME_BYTES, "{size} bytes");
        assert!(
            !frames[1]["params"][OUTPUT_FIELD]
                .as_str()
                .unwrap()
                .is_empty()
        );
    }

    fn shell_card(state: &str, result: Option<Value>) -> TaskCard {
        TaskCard {
            kind: JobKind::Shell,
            owner: JobOwner::Main,
            shell: Some(Box::new(ShellJobMetadata {
                call_id: CALL.into(),
                root_call_id: CALL.into(),
                command: COMMAND.into(),
                workdir: WORKDIR.into(),
                timeout_ms: TIMEOUT_MS,
                mode: SHELL_MODE.into(),
                eta: None,
            })),
            task_id: TASK.into(),
            invocation_id: INVOCATION.into(),
            call_id: CALL.into(),
            root_call_id: CALL.into(),
            label: COMMAND.into(),
            state: state.into(),
            background: true,
            mode: SHELL_MODE.into(),
            generation: 0,
            created_at: 0,
            updated_at: 0,
            result,
            output_ref: None,
            result_preview: None,
            result_truncated: false,
            reports: Vec::new(),
            reports_truncated: false,
            duration_ms: None,
        }
    }

    fn shell_result(output: &str) -> Value {
        let shell = ShellOutput {
            model_text: output.into(),
            relative_workdir: WORKDIR.into(),
            timeout_ms: TIMEOUT_MS,
            duration_ms: 0,
            exit_code: Some(EXIT_CODE),
            signal: None,
            timed_out: false,
            output_limit_exceeded: false,
            final_sequence: 0,
            stdout_utf8_bytes: 0,
            stderr_utf8_bytes: 0,
            stdout: output.into(),
            stderr: String::new(),
            stdout_capture_truncated: false,
            stderr_capture_truncated: false,
            stdout_preview_truncated: false,
            stderr_preview_truncated: false,
            stdout_redraws_collapsed: 0,
            stderr_redraws_collapsed: 0,
            filter: None,
        };
        json!({ RESULT_OUTPUT: output, RESULT_SHELL: ToolOutput::Shell(shell) })
    }

    #[test]
    fn a_background_shell_is_reported_when_admitted_and_when_it_ends() {
        let mut watch = TaskWatch::new(SessionId::from(PARENT), &[]);
        let admitted = watch.observe(&[shell_card(RUNNING, None)], |_| None);
        let settled = shell_card(FAILED_STATE, Some(shell_result(OUTPUT)));
        let ended = watch.observe(&[shell_card(FAILED_STATE, None)], |_| Some(settled.clone()));
        let repeated = watch.observe(&[shell_card(FAILED_STATE, None)], |_| None);

        assert_eq!(
            admitted,
            [(
                TASK_BACKGROUNDED,
                json!({
                    "sessionId": PARENT,
                    "toolCallId": CALL,
                    "taskId": TASK,
                    "command": COMMAND,
                    "cwd": WORKDIR,
                })
            )]
        );
        assert_eq!(
            ended,
            [(
                TASK_COMPLETED,
                json!({
                    "sessionId": PARENT,
                    "taskId": TASK,
                    "state": FAILED_STATE,
                    "exitCode": EXIT_CODE,
                    "output": OUTPUT,
                    "truncated": false,
                    "outputTotalBytes": OUTPUT.len(),
                })
            )]
        );
        assert!(repeated.is_empty());
    }

    #[test]
    fn a_shell_that_ended_between_looks_is_reported_whole() {
        let mut watch = TaskWatch::new(SessionId::from(PARENT), &[]);
        let methods: Vec<_> = watch
            .observe(&[shell_card(SUCCEEDED, None)], |_| None)
            .into_iter()
            .map(|(method, _)| method)
            .collect();

        assert_eq!(methods, [TASK_BACKGROUNDED, TASK_COMPLETED]);
    }

    #[test]
    fn shells_running_before_the_watch_are_not_reported() {
        let mut watch = TaskWatch::new(SessionId::from(PARENT), &[shell_card(RUNNING, None)]);

        assert!(
            watch
                .observe(&[shell_card(RUNNING, None)], |_| None)
                .is_empty()
        );
    }

    #[test]
    fn a_long_task_output_is_cut_to_the_frame_and_marked_truncated() {
        let mut watch = TaskWatch::new(SessionId::from(PARENT), &[shell_card(RUNNING, None)]);
        let output = "x".repeat(MAX_FRAME_BYTES * 2);
        let settled = shell_card(SUCCEEDED, Some(shell_result(&output)));
        let ended = watch.observe(&[shell_card(SUCCEEDED, None)], |_| Some(settled.clone()));
        let (method, params) = &ended[0];
        let frame = json!({"jsonrpc": JSONRPC_VERSION, "method": method, "params": params});

        assert!(serde_json::to_vec(&frame).unwrap().len() <= MAX_FRAME_BYTES);
        assert_eq!(params["truncated"], true);
        assert_eq!(params["outputTotalBytes"], output.len());
    }

    fn request(method: &str, params: Value) -> Value {
        json!({"jsonrpc": JSONRPC_VERSION, "id": PROMPT_ID, "method": method, "params": params})
    }

    #[test_case(SUBAGENT_CANCEL, json!({"subagentId": SUBAGENT}), UNKNOWN_SUBAGENT ; "unknown_subagent")]
    #[test_case(TASK_KILL, json!({"taskId": TASK}), UNKNOWN_TASK ; "unknown_task")]
    #[test_case(TASK_BACKGROUND, json!({"taskId": TASK}), UNKNOWN_TASK ; "unknown_task_to_background")]
    fn an_unknown_target_is_invalid_params(method: &str, mut params: Value, expected: &str) {
        let mut test = TestServer::with_session();
        params["sessionId"] = json!(test.sid);
        test.server.handle_message(request(method, params));
        let answer = test.next_message();

        assert_eq!(answer["error"]["code"], INVALID_PARAMS);
        assert!(
            answer["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with(expected)
        );
    }

    #[test]
    fn cancelling_a_running_subagent_reaches_its_cancel_trigger() {
        let mut test = TestServer::with_session();
        let (trigger, token) = CancelToken::new();
        test.session()
            .headless()
            .subagent_cancels
            .insert(SUBAGENT.to_owned(), trigger);
        test.session().children.insert(SUBAGENT);
        let params = json!({"sessionId": test.sid, "subagentId": SUBAGENT});
        test.server.handle_message(request(SUBAGENT_CANCEL, params));

        assert_eq!(test.next_message()["result"], json!({"outcome": "stopped"}));
        assert!(token.is_cancelled());
    }

    #[test_case(STATUS_COMPLETED ; "completed")]
    #[test_case(STATUS_FAILED ; "failed")]
    #[test_case(STATUS_CANCELLED ; "cancelled")]
    fn cancelling_an_ended_subagent_answers_how_it_ended(status: &'static str) {
        let mut test = TestServer::with_session();
        test.session().children.insert(SUBAGENT);
        test.session().children.finish(SUBAGENT, status);
        let params = json!({"sessionId": test.sid, "subagentId": SUBAGENT});
        test.server.handle_message(request(SUBAGENT_CANCEL, params));

        assert_eq!(
            test.next_message()["result"],
            json!({"outcome": "not_running", "status": status})
        );
    }

    /// Only a connection attached to a session stops its subagents and
    /// tasks; to any other the session is as unknown as one nobody runs.
    #[test_case(|sid| request(SUBAGENT_CANCEL, json!({"sessionId": sid, "subagentId": SUBAGENT})), 1 ; "subagent_cancel")]
    #[test_case(|sid| request(TASK_KILL, json!({"sessionId": sid, "taskId": TASK})), 1 ; "task_kill")]
    #[test_case(|sid| request(TASK_BACKGROUND, json!({"sessionId": sid, "taskId": TASK})), 1 ; "task_background")]
    #[test_case(|sid| json!({"jsonrpc": JSONRPC_VERSION, "method": SESSION_CANCEL, "params": {"sessionId": child_session_id(sid, SUBAGENT)}}), 0 ; "child_session_cancel")]
    fn a_connection_not_attached_stops_no_child_work(
        stop: fn(&SessionId) -> Value,
        refusals: usize,
    ) {
        let mut test = TestServer::with_session();
        let (trigger, token) = CancelToken::new();
        test.session()
            .headless()
            .subagent_cancels
            .insert(SUBAGENT.to_owned(), trigger);
        test.session().children.insert(SUBAGENT);
        let (stranger, frames) = test.connect();

        Server::handle_message(&mut test.server, stranger, stop(&test.sid));

        assert!(!token.is_cancelled());
        assert!(test.frames.is_empty());
        let errors: Vec<Value> = frames
            .drain()
            .map(|frame| frame.message()["error"].clone())
            .collect();
        let unknown = serde_json::to_value(unknown_session(&test.sid)).unwrap();
        assert_eq!(errors, vec![unknown; refusals]);
    }

    #[test_case(SUBAGENT_CANCEL ; "subagent_cancel")]
    #[test_case(TASK_KILL ; "task_kill")]
    #[test_case(TASK_BACKGROUND ; "task_background")]
    fn a_missing_target_is_invalid_params(method: &str) {
        let mut test = TestServer::with_session();
        let params = json!({"sessionId": test.sid});
        test.server.handle_message(request(method, params));

        assert_eq!(test.next_message()["error"]["code"], INVALID_PARAMS);
    }

    #[test]
    fn a_session_forgets_its_oldest_ended_subagents_past_the_cap() {
        let children = Children::default();
        let ids: Vec<String> = (0..=MAX_ENDED_SUBAGENTS)
            .map(|index| format!("{SUBAGENT}-{index}"))
            .collect();
        for id in &ids {
            children.insert(id);
            children.finish(id, STATUS_COMPLETED);
        }

        assert_eq!(children.ended(&ids[0]), None);
        assert_eq!(children.ended(&ids[1]), Some(STATUS_COMPLETED));
        assert_eq!(
            children.ended(&ids[MAX_ENDED_SUBAGENTS]),
            Some(STATUS_COMPLETED)
        );
    }

    #[test_case(Some(shell_card(RUNNING, None)), Some(None) ; "running_shell_is_stopped")]
    #[test_case(Some(shell_card(FAILED_STATE, None)), Some(Some(StopOutcome::NotRunning { status: FAILED_STATE.into() })) ; "ended_shell_is_not_running")]
    #[test_case(Some(TaskCard { kind: JobKind::Agent, ..shell_card(RUNNING, None) }), None ; "agent_task_is_unknown")]
    #[test_case(None, None ; "unseen_task_is_unknown")]
    fn a_kill_follows_the_shell_card(
        card: Option<TaskCard>,
        expected: Option<Option<StopOutcome>>,
    ) {
        match (shell_stop(card, TASK), expected) {
            (Ok(stop), Some(expected)) => assert_eq!(stop, expected),
            (Err(error), None) => {
                assert_eq!(error.code, AcpError::invalid_params().code);
                assert!(error.message.starts_with(UNKNOWN_TASK));
            }
            (stop, expected) => panic!("{stop:?} is not {expected:?}"),
        }
    }

    fn agent_card(state: &str, background: bool) -> TaskCard {
        TaskCard {
            kind: JobKind::Agent,
            background,
            ..shell_card(state, None)
        }
    }

    /// A running agent task goes ahead and answers as the runtime then shows it; an ended one
    /// answers how it ended; a shell is refused, and a task the session never ran is unknown.
    #[test_case(Some(agent_card(RUNNING, false)), Ok(None) ; "running_agent_goes_ahead")]
    #[test_case(Some(agent_card(RUNNING, true)), Ok(None) ; "agent_started_in_the_background_goes_ahead")]
    #[test_case(Some(agent_card(SUCCEEDED, false)), Ok(Some(BackgroundOutcome::NotRunning { status: SUCCEEDED.into() })) ; "ended_agent_is_not_running")]
    #[test_case(Some(shell_card(RUNNING, None)), Err(NOT_AN_AGENT) ; "shell_is_refused")]
    #[test_case(None, Err(UNKNOWN_TASK) ; "unseen_task_is_unknown")]
    #[test_case(Some(agent_card(CANCELLING_STATE, false)), Ok(Some(BackgroundOutcome::Cancelling)) ; "cancelling_agent_says_so")]
    fn a_background_follows_the_agent_card(
        card: Option<TaskCard>,
        expected: Result<Option<BackgroundOutcome>, &str>,
    ) {
        match (agent_background(card, TASK), expected) {
            (Ok(outcome), Ok(expected)) => assert_eq!(outcome, expected),
            (Err(error), Err(expected)) => assert!(error.message.starts_with(expected)),
            (outcome, expected) => panic!("{outcome:?} is not {expected:?}"),
        }
    }

    #[test_case(agent_card(RUNNING, true), BackgroundOutcome::Backgrounded ; "moved")]
    #[test_case(agent_card(RUNNING, false), BackgroundOutcome::NotRunning { status: RUNNING.into() } ; "left_in_its_turn")]
    #[test_case(agent_card(FAILED_STATE, true), BackgroundOutcome::NotRunning { status: FAILED_STATE.into() } ; "ended_meanwhile")]
    #[test_case(agent_card(CANCELLING_STATE, false), BackgroundOutcome::Cancelling ; "cancelled_meanwhile")]
    fn a_background_answers_as_the_runtime_shows_the_task(
        card: TaskCard,
        expected: BackgroundOutcome,
    ) {
        assert_eq!(BackgroundOutcome::of(card), expected);
    }

    #[test_case(background::CLOSED, ErrorCode::InvalidRequest ; "closed_admission")]
    #[test_case(background::TRANSITION, ErrorCode::InvalidRequest ; "workspace_transition")]
    #[test_case(background::STALE_INVOCATION, ErrorCode::InvalidRequest ; "newer_run")]
    #[test_case("disk full", ErrorCode::InternalError ; "anything_else")]
    fn a_refused_promotion_answers_its_reason(error: &str, code: ErrorCode) {
        let answer = promotion_refused(error);

        assert_eq!(answer.code, code);
        assert_eq!(answer.message, error);
    }

    #[test]
    fn a_child_session_cancel_for_an_ended_subagent_is_a_no_op() {
        let mut test = TestServer::with_session();
        test.session().children.insert(SUBAGENT);
        test.session().children.finish(SUBAGENT, STATUS_COMPLETED);
        let child = child_session_id(&test.sid, SUBAGENT);
        test.server.handle_message(json!({
            "jsonrpc": JSONRPC_VERSION,
            "method": "session/cancel",
            "params": {"sessionId": child},
        }));

        assert!(test.frames.try_recv().is_err());
    }

    #[test]
    fn a_child_session_cancel_reaches_its_subagent() {
        let mut test = TestServer::with_session();
        let (trigger, token) = CancelToken::new();
        test.session()
            .headless()
            .subagent_cancels
            .insert(SUBAGENT.to_owned(), trigger);
        test.session().children.insert(SUBAGENT);
        let child = child_session_id(&test.sid, SUBAGENT);
        test.server.handle_message(json!({
            "jsonrpc": JSONRPC_VERSION,
            "method": "session/cancel",
            "params": {"sessionId": child},
        }));

        assert!(token.is_cancelled());
    }
}
