//! Subagents and background tasks, built once as child sessions and shown to
//! each connection in the shape it said it reads: child sessions with
//! Caudra's `_caudra/*` notifications, ACP's own subagent sessions, or else
//! the child's tool calls on the parent's transcript.

use std::collections::{HashMap, HashSet, VecDeque};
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
use caudra_agent::types::{AgentEvent, QuestionEvent};
use caudra_agent::{SubagentActivity, SubagentEnd, SubagentInfo, TaskCard, ToolOutput};
use caudra_storage::background::JobKind;
use caudra_storage::id::{MessageId, Task, canonical_slug};
use caudra_storage::now_epoch;
use serde::Serialize;
use serde_json::{Map, Value, json};
use smol::{Timer, future};

use crate::asks::{
    NATIVE_PERMISSION_RESOLVED, NATIVE_QUESTION_RESOLVED, PermissionAsker, ProjectedTarget,
    ask_permission_with_card, present_native_question_with_card,
    present_permission_update_with_card, resolve_presented_permission, resolve_presented_question,
    shown_call,
};
use crate::errors::{internal, invalid_request, invalid_target};
use crate::locked;
use crate::outbound::{ChildFrame, Outbound, PendingState, Projection};
use crate::session::{Calls, unstaged};
use crate::structured::{self, EVENT_METHOD};
use crate::tasks::{TranscriptSaves, plain_save};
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

/// How a connection reads child work, picked from its own `initialize`.
/// Child work is built one way, and each connection attached to a session
/// is sent it as its own view shows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ChildView {
    /// Each child on a session of its own, with `_caudra/*` notices.
    Sessions,
    /// ACP subagent sessions: the client advertised `subagents`.
    Standard,
    /// The child's tool calls on the parent's transcript, and nothing else.
    #[default]
    Projected,
}

impl ChildView {
    pub(crate) const ALL: [Self; 3] = [Self::Sessions, Self::Standard, Self::Projected];

    pub(crate) fn of(capabilities: &ClientCapabilities) -> Self {
        if capabilities.subagents.is_some() {
            return Self::Standard;
        }
        let sessions = capabilities.meta.as_ref().is_some_and(|meta| {
            let flag = |name| meta.get(name).and_then(Value::as_bool) == Some(true);
            flag(CLIENT_CHILD_WORK)
                && flag(CLIENT_CHILD_SESSIONS)
                && meta.get(structured::CAPABILITY).and_then(Value::as_u64)
                    == Some(STRUCTURED_REVISION)
        });
        if sessions {
            Self::Sessions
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

/// How a subagent ended, as each view of child work shows it: the
/// `_caudra/subagent/finished` params, and the ACP idle update on the
/// parent.
struct SubagentEnded {
    params: Value,
    idle: SubagentUpdate,
    meta: Option<Meta>,
}

/// The ends of subagents the task registry
/// still lists running, by subagent id. The registry records how a task
/// ended only once its save commits, after the subagent's own end, so each
/// notice waits for that: a `_caudra/task/list` read after it then agrees.
/// The transcript save a task ends with commits with that end, so each
/// notice follows it.
#[derive(Clone)]
pub(crate) struct TaskEnds {
    tasks: BackgroundTasks,
    parent: SessionId,
    held: Arc<Mutex<HashMap<String, SubagentEnded>>>,
    saves: Arc<Mutex<TranscriptSaves>>,
}

impl TaskEnds {
    pub(crate) fn new(tasks: BackgroundTasks, parent: SessionId) -> Self {
        Self {
            tasks,
            saves: Arc::new(Mutex::new(TranscriptSaves::new(parent.clone()))),
            parent,
            held: Arc::default(),
        }
    }

    /// Sends `ended`, the end of `subagent`, unless the registry still
    /// lists it running. Checked under the lock [`Self::release`] takes, so
    /// a flip in between is never missed.
    fn finish(&self, outbound: &Outbound, subagent: &str, ended: SubagentEnded) {
        let mut held = locked(&self.held);
        if running(&self.tasks.snapshot(), subagent) {
            held.insert(subagent.to_owned(), ended);
        } else {
            self.send_end(outbound, subagent, ended);
        }
    }

    /// Sends every held end the registry no longer lists running.
    pub(crate) fn release(&self, outbound: &Outbound, snapshot: &TaskSnapshot) {
        let mut held = locked(&self.held);
        let ended: Vec<String> = held
            .keys()
            .filter(|subagent| !running(snapshot, subagent))
            .cloned()
            .collect();
        for subagent in ended {
            if let Some(end) = held.remove(&subagent) {
                self.send_end(outbound, &subagent, end);
            }
        }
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
        if let Some(ended) = locked(&self.held).remove(subagent) {
            self.send_end(outbound, subagent, ended);
        }
    }

    /// Sends every held end, for a session whose agent stopped.
    pub(crate) fn release_all(&self, outbound: &Outbound) {
        for (subagent, ended) in locked(&self.held).drain() {
            self.send_end(outbound, &subagent, ended);
        }
    }

    /// Sends the end of `subagent` behind every save the registry recorded
    /// so far, so its last save reaches the client first.
    fn send_end(&self, outbound: &Outbound, subagent: &str, ended: SubagentEnded) {
        tell_saves(&self.tasks, &self.saves, outbound);
        send_ended(outbound, &self.parent, subagent, ended);
    }
}

fn send_ended(outbound: &Outbound, parent: &SessionId, subagent: &str, ended: SubagentEnded) {
    let idle = SessionUpdate::SubagentUpdate(ended.idle);
    outbound.show_subagent(
        subagent,
        ChildFrame::Ended,
        Some((
            SUBAGENT_FINISHED,
            fit_frame(SUBAGENT_FINISHED, ended.params),
        )),
        Some((parent, idle, ended.meta)),
    );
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
        outbound.notify_views(
            EVENT_METHOD,
            plain_save(&notice),
            &[ChildView::Standard, ChildView::Projected],
        );
        outbound.notify_views(EVENT_METHOD, notice, &[ChildView::Sessions]);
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

/// The session a client reading child sessions knows a subagent by.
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
    /// Whether the session is a tab's, which asks every question as
    /// `_caudra/question`.
    pub(crate) tab: bool,
    /// Whether the client that opened the session answers the agent's own
    /// questions as `_caudra/question`.
    pub(crate) native_questions: bool,
}

impl ChildContext<'_> {
    fn meta(&self) -> Option<Meta> {
        locked(self.pending).turns.meta()
    }

    /// Whether a connection that reads the child's calls on the parent's
    /// transcript is asked `question` there as `_caudra/question`, as it
    /// would be asked the parent's.
    fn asks_natively(&self, question: &QuestionEvent) -> bool {
        self.tab || (self.native_questions && question.source.is_none())
    }
}

/// Where a child's permission request was asked, so a change to it and its
/// end are shown there too.
struct AskedPermission {
    sid: SessionId,
    card: ToolCallUpdate,
    projected: ProjectedTarget,
}

/// Where a child's question was asked: the session the child-session form
/// names, and whether a connection reading the child's calls on the
/// parent's transcript was asked it there too.
struct PresentedQuestion {
    sid: SessionId,
    projected: bool,
}

struct SessionCalls {
    calls: Calls,
    cards: structured::Stream,
    questions: HashMap<String, PresentedQuestion>,
    permissions: HashMap<String, AskedPermission>,
}

impl SessionCalls {
    fn new(cwd: &Path) -> Self {
        Self {
            calls: Calls::default(),
            cards: structured::Stream::new(cwd),
            questions: HashMap::new(),
            permissions: HashMap::new(),
        }
    }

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
}

struct Tracked {
    session: SessionCalls,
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
        cwd: &Path,
    ) -> Self {
        Self {
            session: SessionCalls::new(cwd),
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

/// One session's child work, fed every stamped event by the pump. Each
/// child is built as a session of its own, and each connection attached is
/// sent it as its own [`ChildView`] reads it.
pub(crate) struct ChildWork {
    route: Route,
    children: Children,
    tracked: HashMap<String, Tracked>,
    /// Where subagent ends wait for the registry.
    ends: Option<TaskEnds>,
}

impl ChildWork {
    pub(crate) fn new(parent: SessionId, children: Children, ends: Option<TaskEnds>) -> Self {
        Self {
            route: Route { parent },
            children,
            tracked: HashMap::new(),
            ends,
        }
    }

    pub(crate) fn task_ends(&self) -> Option<TaskEnds> {
        self.ends.clone()
    }

    pub(crate) fn replace_background(&mut self, background: Option<BackgroundTasks>) {
        self.ends = background.map(|tasks| TaskEnds::new(tasks, self.route.parent.clone()));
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
            ctx.outbound.sessions_child_started(&info.task_id);
            ctx.outbound.subagent_started(&info.task_id, &info.name);
            let delegator = (!ctx.announced.contains_key(&info.parent_tool_use_id))
                .then(|| {
                    tracked
                        .iter()
                        .find(|(_, child)| child.open.contains_key(&info.parent_tool_use_id))
                        .map(|(task_id, _)| task_id.clone())
                })
                .flatten();
            let started_at = ends
                .as_ref()
                .and_then(|ends| ends.started_at(&info.task_id))
                .unwrap_or_else(now_epoch);
            route.announce(ctx, info, delegator.as_deref(), started_at);
            let root_call = delegator
                .as_ref()
                .and_then(|delegator| tracked.get(delegator))
                .map_or_else(
                    || info.parent_tool_use_id.clone(),
                    |delegator| delegator.root_call.clone(),
                );
            let child = Tracked::new(info, now, delegator, root_call, ctx.cwd);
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
            ctx.outbound.sessions_child_ended(&info.task_id);
            return;
        }
        let Some(child) = tracked.get_mut(&info.task_id) else {
            return;
        };
        let session = &mut child.session;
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
        if let Some(updates) =
            session
                .calls
                .project(ctx.registry, ctx.cwd, ctx.home, &event, &fields)
        {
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
                    structured::extend(&mut update, json!({ translate::MESSAGE_ID: reply.id() }));
                }
                route.send_call(ctx, info, &child.label, update);
            }
            return;
        }
        match event {
            AgentEvent::ChildUserMessage { id, text } => {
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
            } => {
                ctx.outbound.sessions_message_started(&info.task_id);
                child.reply = Some(MessageCursor::stamped(
                    id.to_string(),
                    &model,
                    thinking.as_deref(),
                ));
            }
            AgentEvent::TextDelta { text } => {
                route.child_update(ctx, info, child.streamed().text(&text));
            }
            AgentEvent::ThinkingDelta { text } => {
                route.child_update(ctx, info, child.streamed().thought(&text));
            }
            AgentEvent::ThinkingProgress { estimated_tokens } => {
                route.child_update(
                    ctx,
                    info,
                    child.streamed().thinking_progress(estimated_tokens),
                );
            }
            AgentEvent::ThinkingBoundary => {
                if let Some(done) = child
                    .reply
                    .as_mut()
                    .and_then(MessageCursor::thinking_boundary)
                {
                    route.child_update(ctx, info, done);
                }
            }
            AgentEvent::PermissionRequest(request) => {
                let target = route.ask_target(ctx, info, child, &request.id);
                let card = SessionCalls::ask_card(
                    ctx,
                    info,
                    &target.call,
                    &request.tool.to_string(),
                    &request.presentation.action,
                );
                child.session.permissions.insert(
                    request.id.clone(),
                    AskedPermission {
                        sid: target.sid.clone(),
                        card: card.clone(),
                        projected: target.projected.clone(),
                    },
                );
                let by = PermissionAsker {
                    outbound: ctx.outbound,
                    pending: ctx.pending,
                    permissions: ctx.permissions,
                };
                ask_permission_with_card(
                    &by,
                    &target.sid,
                    target.call,
                    *request,
                    Some(&info.task_id),
                    Some(&card),
                    Some(&target.projected),
                );
            }
            AgentEvent::PermissionRequestUpdated(request) => {
                let (sid, card, projected) = match child.session.permissions.get(&request.id) {
                    Some(asked) => (
                        asked.sid.clone(),
                        Some(asked.card.clone()),
                        asked.projected.clone(),
                    ),
                    None => {
                        let target = route.ask_target(ctx, info, child, &request.id);
                        (target.sid, None, target.projected)
                    }
                };
                present_permission_update_with_card(
                    ctx.outbound,
                    ctx.pending,
                    &sid,
                    &request,
                    Some(&info.task_id),
                    card.as_ref(),
                    Some(&projected),
                );
            }
            AgentEvent::PermissionRequestResolved { request_id, by, .. } => {
                resolve_presented_permission(ctx.outbound, ctx.pending, &request_id);
                let sid = child
                    .session
                    .permissions
                    .remove(&request_id)
                    .map_or_else(|| route.child(info), |asked| asked.sid);
                let resolved = |sid: &SessionId| json!({ "sessionId": sid, "requestId": request_id, "by": by });
                ctx.outbound.notify_views(
                    NATIVE_PERMISSION_RESOLVED,
                    resolved(&sid),
                    &[ChildView::Sessions],
                );
                if ctx.tab {
                    ctx.outbound.notify_views(
                        NATIVE_PERMISSION_RESOLVED,
                        resolved(&route.parent),
                        &[ChildView::Projected],
                    );
                }
            }
            AgentEvent::Question(question) => {
                let target = route.ask_target(
                    ctx,
                    info,
                    child,
                    question.call_id.as_deref().unwrap_or(&question.request_id),
                );
                let projected = ctx.asks_natively(&question);
                child.session.questions.insert(
                    question.request_id.clone(),
                    PresentedQuestion {
                        sid: target.sid.clone(),
                        projected,
                    },
                );
                let name = child
                    .open
                    .get(&target.call)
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
                let card = SessionCalls::ask_card(ctx, info, &target.call, name, &capped(title));
                present_native_question_with_card(
                    ctx.outbound,
                    ctx.pending,
                    &target.sid,
                    &question,
                    Some(&info.task_id),
                    Some(&card),
                    Some(projected.then_some(&route.parent)),
                );
            }
            AgentEvent::QuestionResolved { request_id, by } => {
                route.question_settled(ctx, info, child, &request_id, QUESTION_ANSWERED, json!(by));
            }
            AgentEvent::QuestionClosed { request_id } => {
                route.question_settled(ctx, info, child, &request_id, QUESTION_CLOSED, Value::Null);
            }
            _ => {}
        }
    }
}

/// Where a child asks something: the session and call each view shows it
/// on.
struct AskTarget {
    sid: SessionId,
    call: String,
    projected: ProjectedTarget,
}

/// Where a session's child work goes.
struct Route {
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

    /// Announces `info`, which started at `started_at`, as each view reads
    /// it: `_caudra/subagent/spawned` and an ACP running subagent update.
    fn announce(
        &self,
        ctx: &ChildContext,
        info: &SubagentInfo,
        delegator: Option<&str>,
        started_at: u64,
    ) {
        let parent_prompt = locked(ctx.pending).turns.prompt_id();
        let params = json!({
            "sessionId": self.parent,
            "subagentId": info.task_id,
            "parentPromptId": parent_prompt,
            "description": capped(&info.name),
            "model": info.model.as_deref().map(capped),
            "childSessionId": self.child(info),
            "parentToolCallId": info.parent_tool_use_id,
            "parentSessionId": self.delegated_on(delegator),
            "startedAt": started_at,
            "prompt": info.prompt.as_deref().map(capped),
            "thinking": info.thinking.as_deref().map(capped),
        });
        let mut running = SubagentUpdate::new(self.child(info))
            .title(capped(&info.name))
            .capabilities(
                SubagentSessionCapabilities::new().cancel(SessionCancelCapabilities::new()),
            )
            .state(StateUpdate::Running(RunningStateUpdate::new()));
        if let Some(prompt) = &info.prompt {
            running = running.description(capped(prompt));
        }
        ctx.outbound.show_subagent(
            &info.task_id,
            ChildFrame::Announced,
            Some((SUBAGENT_SPAWNED, fit_frame(SUBAGENT_SPAWNED, params))),
            Some((
                &self.parent,
                SessionUpdate::SubagentUpdate(running),
                ctx.meta(),
            )),
        );
    }

    /// Sent only when something besides the clock moved, and no sooner than
    /// [`PROGRESS_INTERVAL`] after the last one, both read off `now`.
    fn progress(&self, ctx: &ChildContext, info: &SubagentInfo, child: &mut Tracked, now: Instant) {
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
        ctx.outbound.child_notice(
            &info.task_id,
            ChildFrame::Progressed,
            SUBAGENT_PROGRESS,
            fit_frame(SUBAGENT_PROGRESS, Value::Object(params)),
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
        let drafts = &child.session.calls.drafts;
        for mut update in translate::cancel_open_calls(&mut child.open) {
            let draft = matches!(&update, SessionUpdate::ToolCallUpdate(call) if drafts.contains_key(&*call.tool_call_id.0));
            update = if draft {
                unstaged(update)
            } else {
                structured::extend(&mut update, structured::stage(None));
                update
            };
            self.send_call(ctx, info, &child.label, update);
        }
        let (stop, error, output) = match end {
            SubagentEnd::Completed { output } => (IdleStopReason::EndTurn, None, Some(output)),
            SubagentEnd::Cancelled { partial } => {
                (IdleStopReason::Cancelled, None, partial.as_ref())
            }
            SubagentEnd::Failed { error, partial } => (
                IdleStopReason::Error(ErrorStopReason::new().error(AcpError::new(
                    ErrorCode::InternalError.into(),
                    capped(error),
                ))),
                Some(capped(error)),
                partial.as_ref(),
            ),
        };
        let ended = SubagentEnded {
            params: json!({
                "sessionId": self.parent,
                "subagentId": info.task_id,
                "status": end_status(end),
                "error": error,
                "durationMs": millis(now, child.started),
                "toolCalls": child.tool_calls,
                "turns": child.turns,
                "tokensUsed": child.tokens,
                OUTPUT_FIELD: output,
            }),
            idle: SubagentUpdate::new(self.child(info))
                .state(StateUpdate::Idle(IdleStateUpdate::new().stop_reason(stop))),
            meta: ctx.meta(),
        };
        match ends {
            Some(ends) => ends.finish(ctx.outbound, &info.task_id, ended),
            None => send_ended(ctx.outbound, &self.parent, &info.task_id, ended),
        }
    }

    fn child_update(&self, ctx: &ChildContext, info: &SubagentInfo, update: SessionUpdate) {
        ctx.outbound
            .subagent_update(&info.task_id, &self.child(info), update, None);
    }

    /// A child's call, on the child's session, which a connection that
    /// reads child calls on the parent's transcript reads there, named for
    /// the subagent.
    fn send_call(
        &self,
        ctx: &ChildContext,
        info: &SubagentInfo,
        label: &str,
        mut update: SessionUpdate,
    ) {
        structured::extend(&mut update, json!({ META_SUBAGENT_ID: info.task_id }));
        let projection = Projection {
            parent: &self.parent,
            label,
            meta: ctx.meta(),
        };
        ctx.outbound
            .subagent_update(&info.task_id, &self.child(info), update, Some(projection));
    }

    /// The session and card a child's question is asked on: its own call
    /// when it was shown, else the call that delegated it, on the session that shows that
    /// call. A nested child whose delegator ended asks on the parent session, at the call it
    /// descends from. A connection that reads child calls on the parent's transcript is asked
    /// on the parent, at the child's call as it was shown there, or else at the call that
    /// delegated the child.
    fn ask_target(
        &self,
        ctx: &ChildContext,
        info: &SubagentInfo,
        child: &Tracked,
        request_id: &str,
    ) -> AskTarget {
        let call = shown_call(&child.open, request_id);
        let shown = child.open.contains_key(call);
        let (sid, asked_on) = match &child.delegator {
            _ if shown => (self.child(info), call.to_owned()),
            Some(delegator) => (
                self.delegated_on(Some(delegator)),
                info.parent_tool_use_id.clone(),
            ),
            None => (
                self.parent.clone(),
                shown_call(ctx.announced, &child.root_call).to_owned(),
            ),
        };
        let calls = [
            shown.then(|| projected_id(&info.task_id, call)),
            child
                .delegator
                .as_ref()
                .map(|delegator| projected_id(delegator, &info.parent_tool_use_id)),
            Some(shown_call(ctx.announced, &child.root_call).to_owned()),
        ];
        AskTarget {
            sid,
            call: asked_on,
            projected: ProjectedTarget {
                sid: self.parent.clone(),
                calls: calls.into_iter().flatten().collect(),
            },
        }
    }

    /// Takes back the child's question `request_id`, which ended as
    /// `status`, from every connection asked it, and tells each where it
    /// was asked.
    fn question_settled(
        &self,
        ctx: &ChildContext,
        info: &SubagentInfo,
        child: &mut Tracked,
        request_id: &str,
        status: &str,
        by: Value,
    ) {
        let asked = match child.session.questions.remove(request_id) {
            Some(asked) => asked,
            None if ctx.tab => PresentedQuestion {
                sid: self.child(info),
                projected: true,
            },
            None => return,
        };
        resolve_presented_question(ctx.outbound, ctx.pending, request_id);
        let settled = |sid: &SessionId| json!({ "sessionId": sid, "requestId": request_id, "status": status, "by": by });
        ctx.outbound.notify_views(
            NATIVE_QUESTION_RESOLVED,
            settled(&asked.sid),
            &[ChildView::Sessions, ChildView::Standard],
        );
        if asked.projected {
            ctx.outbound.notify_views(
                NATIVE_QUESTION_RESOLVED,
                settled(&self.parent),
                &[ChildView::Projected],
            );
        }
    }
}

/// The id a child's call carries on the parent's transcript.
pub(crate) fn projected_id(subagent_id: &str, call_id: &str) -> String {
    format!("{subagent_id}{CHILD_CALL_SEPARATOR}{call_id}")
}

/// A child's call as the parent shows it: under its own id space, titled
/// with the subagent's label, and naming the subagent in `_meta`.
pub(crate) fn project(update: SessionUpdate, subagent_id: &str, label: &str) -> SessionUpdate {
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
        let tasks = background.snapshot();
        let modes = tasks
            .cards()
            .iter()
            .filter(|card| card.kind == JobKind::Agent)
            .map(|card| (card.task_id.clone(), card.background))
            .collect();
        let work = background.work();
        outbound.shells_running(
            shells.snapshot().running(tasks.cards()),
            modes,
            work.running || work.active || background.has_pending(),
        );
        changed.await;
    }
}

fn active(card: &TaskCard) -> bool {
    TASK_RUNNING_STATES.contains(&card.state.as_str())
}

/// Reports what `background` does until the pump that spawned it drops it:
/// each running task's transcript saves, and with `ends`, the shells and the
/// held subagent ends, to the connections that read child sessions.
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
    let mut watched = ends.map(|ends| (TaskWatch::new(parent, &background.list()), ends));
    loop {
        let changed = background.listen();
        if let Some((shells, ends)) = &mut watched {
            let snapshot = background.snapshot();
            let settled = |card: &TaskCard| {
                background.resident_invocation_status(&card.task_id, &card.invocation_id)
            };
            for (method, params) in shells.observe(snapshot.cards(), settled) {
                outbound.notify_views(method, params, &[ChildView::Sessions]);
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
pub(crate) mod tests {
    use std::slice;

    use caudra_agent::BatchProgressEvent;
    use caudra_agent::CancelToken;
    use caudra_agent::StoredSession;
    use caudra_agent::code::output::CodeProgressEvent;
    use caudra_agent::decisions::{DecisionFeature, DecisionNote, NoteAnchor, NoteOutcome};
    use caudra_agent::headless::SavedRun;
    use caudra_agent::restart::{StopCause, nudge};
    use caudra_agent::tools::ToolEffect;
    use caudra_agent::types::{
        AskedQuestion, QuestionEvent, ShellOutput, ToolAccounting, ToolDoneEvent, ToolStartEvent,
        TurnCompleteEvent,
    };
    use caudra_config::decisions::FeatureMode;
    use caudra_providers::{Billing, Message, TokenUsage};
    use caudra_storage::StateDir;
    use caudra_storage::background::{JobOwner, JobPayload, ShellJobMetadata, TaskRecord};
    use caudra_storage::usage_ledger::LedgerPurpose;
    use flume::Receiver;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::asks::{REQUEST_PERMISSION_METHOD, permission_scope_summary};
    use crate::dispatch::SESSION_CANCEL;
    use crate::errors::unknown_session;
    use crate::outbound::{
        Answer, AskKind, CANCEL_REQUEST_METHOD, ConnectionId, Frame, Frames, KEPT_CHILDREN,
        LIVE_CHILD_BYTES, REQUEST_RESOLVED_METHOD,
    };
    use crate::server::Server;
    use crate::structured::PAGE_BYTES;
    use crate::test_support::{
        CAUDRA_REQUEST_ID, PROMPT_ID, TestServer, USER_MESSAGE_CHUNK, owe, permission_manager,
        permission_request, thought_timeline,
    };
    use crate::translate::tests::{FIRST_PART, SECOND_PART};

    const PARENT: &str = "parent-session";
    const SUBAGENT: &str = "tsk_explore-1";
    const DELEGATING_CALL: &str = "toolu_task";
    const LABEL: &str = "Find the bug";
    const PROMPT: &str = "Look through src for the panic";
    const MODEL: &str = "openai/gpt-5";
    pub(crate) const CALL: &str = "toolu_read";
    const TOOL: &str = "file_read";
    const SUMMARY: &str = "src/lib.rs";
    const OUTPUT: &str = "The panic is in parse()";
    const FAILURE: &str = "provider refused";
    const SESSION_UPDATE: &str = "session/update";
    const OUTPUT_TOKENS: u64 = 40;
    const CONTEXT_SIZE: u32 = 50_000;
    const CONTEXT_WINDOW: u32 = 200_000;
    pub(crate) const TASK: &str = "shell-cargo";
    pub(crate) const INVOCATION: &str = "invocation-1";
    const COMMAND: &str = "cargo test";
    const WORKDIR: &str = "/project";
    const SHELL_MODE: &str = "build";
    const TIMEOUT_MS: u64 = 600_000;
    const EXIT_CODE: i32 = 101;
    pub(crate) const RUNNING: &str = "running";
    pub(crate) const SUCCEEDED: &str = "succeeded";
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
    const SUBAGENT_METHODS: &str = "_caudra/subagent/";
    const CAUDRA_METHODS: &str = "_caudra/";
    const BATCH_PROGRESS: &str = "batch_progress";
    const SHELL_OUTPUT: &str = "shellOutput";
    const DECISION: &str = "decision";
    const TEXT_CHUNK: &str = "agent_message_chunk";
    const THOUGHT_CHUNK: &str = "agent_thought_chunk";
    const TOOL_CALL: &str = "tool_call";
    const TOOL_CALL_UPDATE: &str = "tool_call_update";
    const SUBAGENT_UPDATE: &str = "subagent_update";
    const EARLY_TAIL: &str = "Compiling caudra";
    const LATER_TAIL: &str = "Compiling caudra\nRunning tests";
    const LATEST_TAIL: &str = "Compiling caudra\nRunning tests\ntest result: ok";
    const FIRST_CHILD: usize = 0;
    const SECOND_CHILD: usize = 1;
    const BATCH_RUNNING: &str = "Running";
    const BATCH_SUCCEEDED: &str = "Success";
    const CODE_PROGRESS: &str = "code_progress";
    const CODE_RUNNING: &str = "running";
    const CODE_SUCCEEDED: &str = "success";
    const CONTENT: &str = "content";
    const CHATTY_TAILS: usize = LIVE_CHILD_BYTES / PAGE_BYTES + 1;
    const PARENT_RUN: u64 = 1;
    const NEXT_RUN: u64 = PARENT_RUN + 1;
    const ASKED_ONCE: &str = "the child's ask reaches every view once";
    const ONE_REQUEST_ID: &str = "every form of an ask shares one request id";
    const RESUME_AS_PROMPT: &str =
        "a restarted task's resume reminder reaches its session as an observation, never a prompt";

    /// The view of child work the connection that answers an ask reads.
    #[derive(Debug, PartialEq)]
    enum Answering {
        Sessions,
        Projected,
        LateProjected,
        Standard,
    }

    #[test_case(true, false; "question_header")]
    #[test_case(false, false; "question_text")]
    #[test_case(true, true; "bounded_question_header")]
    fn sessions_question_cards_use_bounded_descriptive_titles(header: bool, long: bool) {
        let mut h = Harness::new(ChildView::Sessions);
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

    #[test_case(false, false; "observation_is_live")]
    #[test_case(true, false; "guidance_is_not_duplicated")]
    #[test_case(true, true; "guidance_with_interleaved_tool_event")]
    fn sessions_keep_observations_without_repeating_guidance(guidance: bool, interleaved: bool) {
        let mut h = Harness::new(ChildView::Sessions);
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
                message_id: None,
                task_event: None,
                peer_event: None,
                hook_event: None,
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

    /// A restarted task opens with no prompt and reads its resume reminder as
    /// an observation, the events `a_restarted_task_reads_its_reminder_as_an_observation`
    /// in caudra-agent checks a restart tells: its session announces no prompt and
    /// shows the reminder as an injected notice naming its message, never as a prompt.
    #[test_case(StopCause::Crash, true ; "after_a_crash")]
    #[test_case(StopCause::Shutdown, true ; "after_a_shutdown")]
    #[test_case(StopCause::Crash, false ; "from_a_build_naming_no_message")]
    fn sessions_show_a_restarted_tasks_reminder_as_an_observation(cause: StopCause, stamped: bool) {
        let mut h = Harness::new(ChildView::Sessions);
        h.outbound.structured(true);
        let restarted = SubagentInfo {
            prompt: None,
            ..info()
        };
        let reminder = nudge(cause, true, &[], None).unwrap();
        let message = stamped.then(MessageId::generate);
        h.feed_as(
            &restarted,
            AgentEvent::Injected {
                text: reminder.clone(),
                message_id: message,
                task_event: None,
                peer_event: None,
                hook_event: None,
                autopilot_event: None,
            },
            Duration::ZERO,
        );
        let frames = h.sent();

        let announced = frames
            .iter()
            .find(|frame| frame["method"] == SUBAGENT_SPAWNED)
            .unwrap();
        let prompts = frames
            .iter()
            .filter(|frame| frame["params"]["update"]["sessionUpdate"] == USER_MESSAGE_CHUNK)
            .count();
        let notices: Vec<_> = frames
            .iter()
            .filter(|frame| frame["params"]["event"]["type"] == INJECTED)
            .map(|frame| {
                (
                    &frame["params"]["sessionId"],
                    &frame["params"]["event"]["text"],
                    &frame["params"]["event"]["message_id"],
                )
            })
            .collect();
        assert_eq!(
            announced["params"]["prompt"],
            Value::Null,
            "{RESUME_AS_PROMPT}"
        );
        assert_eq!(prompts, 0, "{RESUME_AS_PROMPT}");
        assert_eq!(
            notices,
            [(&json!(child_sid()), &json!(reminder), &json!(message))],
            "{RESUME_AS_PROMPT}"
        );
    }

    /// A child's request adds to its turn on the child's own session, as a
    /// request of the parent's does on the parent's.
    #[test]
    fn sessions_tell_a_childs_request_usage_on_its_own_session() {
        let mut h = Harness::new(ChildView::Sessions);
        h.outbound.structured(true);

        h.feed(turn(), Duration::ZERO);

        let frames = h.sent();
        let usage: Vec<_> = frames
            .iter()
            .filter(|frame| frame["params"]["event"]["type"] == structured::TURN_USAGE)
            .collect();
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0]["params"]["sessionId"], child_sid());
        assert_eq!(
            usage[0]["params"]["event"]["usage"]["output_tokens"],
            OUTPUT_TOKENS
        );
    }

    #[test_case(PROMPT; "reset_names_the_discarded_message")]
    fn sessions_reset_the_old_message_before_the_replacement(text: &str) {
        let mut h = Harness::new(ChildView::Sessions);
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
        let mut h = Harness::new(ChildView::Sessions);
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
        let mut h = Harness::new(ChildView::Sessions);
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

    #[test_case(ChildView::Sessions => 2 ; "sessions_show_it_on_the_child_session")]
    #[test_case(ChildView::Standard => 0 ; "standard")]
    #[test_case(ChildView::Projected => 0 ; "projected")]
    fn a_childs_prefill_progress_never_reaches_the_parent_session(view: ChildView) -> usize {
        let mut h = Harness::new(view);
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
        let mut h = Harness::new(ChildView::Sessions);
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
        let (late, received) = viewer(ChildView::Sessions);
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
        let mut h = Harness::new(ChildView::Sessions);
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
        let mut h = Harness::new(ChildView::Sessions);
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
        let mut h = Harness::new(ChildView::Sessions);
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

    /// Where a child is when a connection reading child sessions joins.
    #[derive(Clone, Copy, Debug)]
    enum Midway {
        Text,
        Shell,
        Batch,
        /// A call of the message before prints after the joiner joins.
        OrphanBeforeItsOutput,
        /// A call of the message before printed before the joiner joins.
        OrphanAfterItsOutput,
        /// A shell's tails add up past what a child keeps.
        ChattyShell,
        /// A batch's snippet settles a call it makes, which then reads as
        /// running again.
        NestedCode,
        /// The child's question changes.
        Amended,
        /// The next message starts.
        Rollover,
        PastTheCap,
    }

    /// How a connection reading child sessions comes to be shown a child
    /// mid-message.
    #[derive(Clone, Copy, Debug)]
    enum Joining {
        Join,
        /// It was attached all along and loads the session again.
        Load,
        /// It loads again while the child streams on, which its replay
        /// read holds back.
        LoadWhileStreaming,
        /// It joins once storage holds the parent's run, whose end leaves
        /// the child running.
        JoinAfterTheParentRun,
    }

    fn message_started() -> AgentEvent {
        AgentEvent::MessageStarted {
            id: MessageId::generate(),
            model: MODEL.into(),
            thinking: None,
        }
    }

    fn text(text: &str) -> AgentEvent {
        AgentEvent::TextDelta { text: text.into() }
    }

    fn tail(call: &str, content: &str) -> AgentEvent {
        AgentEvent::ToolOutput {
            id: call.into(),
            content: content.into(),
        }
    }

    fn batch_step(index: usize, status: &str) -> AgentEvent {
        AgentEvent::BatchProgress(Box::new(BatchProgressEvent {
            id: CALL.into(),
            index,
            entry: serde_json::from_value(
                json!({"tool": TOOL, "summary": SUMMARY, "effect": "read_only", "status": status}),
            )
            .unwrap(),
        }))
    }

    fn code_step(index: usize, status: &str) -> AgentEvent {
        AgentEvent::CodeProgress(Box::new(CodeProgressEvent {
            id: nested(FIRST_CHILD),
            index,
            call: serde_json::from_value(
                json!({"server": TOOL, "tool": TOOL, "title": COMMAND, "input": {}, "status": status}),
            )
            .unwrap(),
        }))
    }

    fn nested(index: usize) -> String {
        format!("{CALL}:{index}")
    }

    /// The `n`th of [`CHATTY_TAILS`] tails, each about as long as a shell
    /// output frame holds.
    fn chatty(n: usize) -> String {
        format!("{n}{}", FILLER.repeat(PAGE_BYTES / FILLER.len() - 1))
    }

    /// What the child does before a connection joins, after, and what the
    /// connection is shown of the child's session from joining on.
    fn midway(at: Midway) -> (Vec<AgentEvent>, Vec<AgentEvent>, Vec<String>) {
        let chunk = |text: &str| format!("{TEXT_CHUNK} {text}");
        let called = format!("{TOOL_CALL} {CALL}");
        let tailed = |call: &str, tail: &str| format!("{SHELL_OUTPUT} {call} {tail}");
        let stepped = |index: usize, status: &str| format!("{BATCH_PROGRESS} {index} {status}");
        let ran = |index: usize, status: &str| format!("{CODE_PROGRESS} {index} {status}");
        let orphaned = |printed_first: bool| {
            let mut before = vec![message_started(), read_start(), message_started()];
            let mut after = vec![text(SECOND_PART)];
            let printed = tail(CALL, LATEST_TAIL);
            if printed_first {
                before.push(printed);
            } else {
                after.insert(0, printed);
            }
            before.push(text(FIRST_PART));
            (before, after, vec![chunk(FIRST_PART), chunk(SECOND_PART)])
        };
        match at {
            Midway::Text => (
                vec![message_started(), text(FIRST_PART)],
                vec![text(SECOND_PART)],
                vec![chunk(FIRST_PART), chunk(SECOND_PART)],
            ),
            Midway::Shell => (
                vec![
                    message_started(),
                    text(FIRST_PART),
                    read_start(),
                    tail(CALL, EARLY_TAIL),
                    tail(CALL, LATER_TAIL),
                ],
                vec![tail(CALL, LATEST_TAIL)],
                vec![
                    chunk(FIRST_PART),
                    called,
                    tailed(CALL, LATER_TAIL),
                    tailed(CALL, LATEST_TAIL),
                ],
            ),
            Midway::Batch => (
                vec![
                    message_started(),
                    read_start(),
                    batch_step(FIRST_CHILD, BATCH_RUNNING),
                    batch_step(SECOND_CHILD, BATCH_RUNNING),
                    batch_step(FIRST_CHILD, BATCH_SUCCEEDED),
                ],
                vec![tail(&nested(SECOND_CHILD), LATEST_TAIL)],
                vec![
                    called,
                    stepped(SECOND_CHILD, BATCH_RUNNING),
                    stepped(FIRST_CHILD, BATCH_SUCCEEDED),
                    tailed(&nested(SECOND_CHILD), LATEST_TAIL),
                ],
            ),
            Midway::OrphanBeforeItsOutput => orphaned(false),
            Midway::OrphanAfterItsOutput => orphaned(true),
            Midway::ChattyShell => {
                let latest = chatty(CHATTY_TAILS - 1);
                let mut before = vec![message_started(), read_start()];
                before.extend((0..CHATTY_TAILS).map(|n| tail(CALL, &chatty(n))));
                (
                    before,
                    vec![text(SECOND_PART)],
                    vec![called, tailed(CALL, &latest), chunk(SECOND_PART)],
                )
            }
            Midway::NestedCode => (
                vec![
                    message_started(),
                    read_start(),
                    batch_step(FIRST_CHILD, BATCH_RUNNING),
                    code_step(FIRST_CHILD, CODE_SUCCEEDED),
                    code_step(FIRST_CHILD, CODE_RUNNING),
                ],
                vec![text(SECOND_PART)],
                vec![
                    called,
                    stepped(FIRST_CHILD, BATCH_RUNNING),
                    ran(FIRST_CHILD, CODE_SUCCEEDED),
                    chunk(SECOND_PART),
                ],
            ),
            Midway::Amended => (
                vec![message_started(), read_start(), ask(), ask_changed()],
                vec![text(SECOND_PART)],
                vec![
                    called,
                    format!(
                        "{TOOL_CALL_UPDATE} {DELEGATING_CALL} {}",
                        permission_scope_summary(&permission_request().scopes)
                    ),
                    chunk(SECOND_PART),
                ],
            ),
            Midway::Rollover => (
                vec![
                    message_started(),
                    text(FIRST_PART),
                    message_started(),
                    text(SECOND_PART),
                ],
                vec![text(FIRST_PART)],
                vec![chunk(SECOND_PART), chunk(FIRST_PART)],
            ),
            Midway::PastTheCap => (
                vec![
                    message_started(),
                    text(&FIRST_PART.repeat(LIVE_CHILD_BYTES.div_ceil(FIRST_PART.len()))),
                ],
                vec![text(SECOND_PART), message_started(), text(FIRST_PART)],
                vec![chunk(FIRST_PART)],
            ),
        }
    }

    /// What `frames` show of the child's own session and of the call that
    /// delegated to it, one line each.
    fn child_story(frames: &[Value]) -> Vec<String> {
        let child = child_sid();
        frames
            .iter()
            .filter(|frame| {
                frame["params"]["sessionId"] == child.as_str()
                    || frame["params"]["update"]["toolCallId"] == DELEGATING_CALL
            })
            .filter_map(|frame| {
                let update = &frame["params"]["update"];
                let event = &frame["params"]["event"];
                match (update["sessionUpdate"].as_str(), event["type"].as_str()) {
                    (Some(TEXT_CHUNK), _) => Some(format!(
                        "{TEXT_CHUNK} {}",
                        update["content"]["text"].as_str()?
                    )),
                    (Some(TOOL_CALL), _) => {
                        Some(format!("{TOOL_CALL} {}", update["toolCallId"].as_str()?))
                    }
                    (Some(TOOL_CALL_UPDATE), _) => Some(format!(
                        "{TOOL_CALL_UPDATE} {} {}",
                        update["toolCallId"].as_str()?,
                        update[CONTENT][0][CONTENT]["text"]
                            .as_str()
                            .unwrap_or(&update.to_string())
                    )),
                    (_, Some(CODE_PROGRESS)) => Some(format!(
                        "{CODE_PROGRESS} {} {}",
                        event["index"],
                        event["call"]["status"].as_str()?
                    )),
                    (_, Some(SHELL_OUTPUT)) => Some(format!(
                        "{SHELL_OUTPUT} {} {}",
                        event["toolCallId"].as_str()?,
                        event["tail"].as_str()?
                    )),
                    (_, Some(BATCH_PROGRESS)) => Some(format!(
                        "{BATCH_PROGRESS} {} {}",
                        event["index"],
                        event["entry"]["status"].as_str()?
                    )),
                    _ => None,
                }
            })
            .collect()
    }

    /// A connection joining a child mid-message is sent the message from
    /// its start, the latest shell tail and batch step of each call, and
    /// then the rest live, each frame once. Past what a child keeps, it
    /// waits for the next message.
    #[test_case(Midway::Text, Joining::Join ; "join_mid_text")]
    #[test_case(Midway::Text, Joining::Load ; "load_mid_text")]
    #[test_case(Midway::Text, Joining::LoadWhileStreaming ; "load_while_text_streams")]
    #[test_case(Midway::Shell, Joining::Join ; "join_mid_shell")]
    #[test_case(Midway::Shell, Joining::LoadWhileStreaming ; "load_while_shell_streams")]
    #[test_case(Midway::Batch, Joining::Join ; "join_mid_batch")]
    #[test_case(Midway::OrphanBeforeItsOutput, Joining::Join ; "join_before_an_orphan_prints")]
    #[test_case(Midway::OrphanAfterItsOutput, Joining::Join ; "join_after_an_orphan_printed")]
    #[test_case(Midway::OrphanAfterItsOutput, Joining::LoadWhileStreaming ; "load_while_an_orphan_prints")]
    #[test_case(Midway::ChattyShell, Joining::Join ; "join_after_tails_past_the_cap")]
    #[test_case(Midway::NestedCode, Joining::Join ; "join_after_a_nested_call_settled")]
    #[test_case(Midway::NestedCode, Joining::LoadWhileStreaming ; "load_while_a_nested_call_settles")]
    #[test_case(Midway::Amended, Joining::Join ; "join_after_the_question_changed")]
    #[test_case(Midway::Amended, Joining::LoadWhileStreaming ; "load_while_the_question_changes")]
    #[test_case(Midway::Rollover, Joining::Join ; "join_after_the_next_message")]
    #[test_case(Midway::Rollover, Joining::LoadWhileStreaming ; "load_while_the_next_message_starts")]
    #[test_case(Midway::Text, Joining::JoinAfterTheParentRun ; "join_after_the_parent_run")]
    #[test_case(Midway::PastTheCap, Joining::Join ; "join_past_the_cap")]
    #[test_case(Midway::PastTheCap, Joining::Load ; "load_past_the_cap")]
    fn sessions_joiners_see_the_childs_message_from_its_start(at: Midway, joining: Joining) {
        let mut harness = Harness::new(ChildView::Sessions);
        harness.outbound.structured(true);
        harness.outbound = harness.outbound.session();
        let saved = SavedRun::default();
        harness.outbound.keep_runs(saved.clone());
        harness.outbound.run_started(PARENT_RUN);
        let (late, received) = viewer(ChildView::Sessions);
        late.structured(true);
        if matches!(joining, Joining::Load | Joining::LoadWhileStreaming) {
            harness.outbound.join(&late);
        }
        let (before, after, shown) = midway(at);
        let reading = matches!(joining, Joining::LoadWhileStreaming).then(|| {
            let mut read = harness.outbound.begin_replay();
            read.pause(&late, 0);
            read
        });
        for event in before {
            harness.feed(event, Duration::ZERO);
        }
        if matches!(joining, Joining::JoinAfterTheParentRun) {
            saved.begin().stored(PARENT_RUN);
            harness.outbound.runs_ended_before(NEXT_RUN);
        }
        match reading {
            Some(read) => {
                received.queue.drain().for_each(drop);
                read.attach(&late, Vec::new(), None, None).unwrap();
            }
            None => {
                received.queue.drain().for_each(drop);
                attach(&harness, &late, matches!(joining, Joining::Load));
            }
        }
        for event in after {
            harness.feed(event, Duration::ZERO);
        }

        assert_eq!(child_story(&drained(&received)), shown, "{at:?}");
    }

    #[test_case(false, false, false, false, ChildView::Projected; "no_capabilities")]
    #[test_case(false, false, true, true, ChildView::Projected; "sessions_without_child_work")]
    #[test_case(false, true, false, true, ChildView::Projected; "child_work_without_structured_output")]
    #[test_case(false, true, true, false, ChildView::Projected; "child_work_without_child_sessions")]
    #[test_case(false, true, true, true, ChildView::Sessions; "sessions")]
    #[test_case(true, true, true, true, ChildView::Standard; "standard_wins")]
    fn child_sessions_need_all_capabilities(
        standard: bool,
        child_work: bool,
        structured: bool,
        sessions: bool,
        expected: ChildView,
    ) {
        let mut capabilities =
            json!({ "_meta": { CLIENT_CHILD_WORK: child_work, CLIENT_CHILD_SESSIONS: sessions } });
        if structured {
            capabilities["_meta"][crate::structured::CAPABILITY] = json!(STRUCTURED_REVISION);
        }
        if standard {
            capabilities["subagents"] = json!({});
        }
        let capabilities = serde_json::from_value(capabilities).unwrap();
        assert_eq!(ChildView::of(&capabilities), expected);
    }

    #[test_case(false; "start_and_cancel")]
    #[test_case(true; "draft_reset_and_same_id_restart")]
    fn sessions_calls_use_the_parent_structured_renderer(reset: bool) {
        let mut h = Harness::new(ChildView::Sessions);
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
        fn new(view: ChildView) -> Self {
            let (outbound, frames) = Outbound::channel();
            outbound.child_view(view);
            Self {
                work: ChildWork::new(SessionId::from(PARENT), Children::default(), None),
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
                tab: false,
                native_questions: true,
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
            provider_account: None,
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

    /// A connection whose client reads child work as `view` does.
    fn viewer(view: ChildView) -> (Outbound, Frames) {
        let (_, connection, frames) = identified_viewer(view);
        (connection, frames)
    }

    /// [`viewer`], with the id its answers come from.
    fn identified_viewer(view: ChildView) -> (ConnectionId, Outbound, Frames) {
        let id = ConnectionId::next();
        let (connection, frames) = Outbound::connection(id, usize::MAX, usize::MAX);
        connection.child_view(view);
        (id, connection, frames)
    }

    /// The `_caudra/subagent/*` frames among `frames`.
    fn subagent_frames(frames: Vec<Value>) -> Vec<Value> {
        frames
            .into_iter()
            .filter(|frame| {
                frame["method"]
                    .as_str()
                    .is_some_and(|method| method.starts_with(SUBAGENT_METHODS))
            })
            .collect()
    }

    fn methods(frames: &[Value]) -> Vec<&str> {
        frames
            .iter()
            .map(|frame| frame["method"].as_str().unwrap())
            .collect()
    }

    #[test_case(json!({}) => ChildView::Projected ; "nothing_advertised_projects")]
    #[test_case(json!({"_meta": {CLIENT_CHILD_WORK: true}}) => ChildView::Projected ; "child_work_alone_projects")]
    #[test_case(json!({"_meta": {CLIENT_CHILD_WORK: false}}) => ChildView::Projected ; "child_work_flag_off")]
    #[test_case(json!({"_meta": {CLIENT_CHILD_WORK: "yes"}}) => ChildView::Projected ; "child_work_flag_not_boolean")]
    #[test_case(json!({"subagents": {}}) => ChildView::Standard ; "subagents_capability")]
    #[test_case(json!({"subagents": {}, "_meta": {CLIENT_CHILD_WORK: true}}) => ChildView::Standard ; "standard_wins_over_child_work")]
    fn the_view_follows_the_client_capabilities(capabilities: Value) -> ChildView {
        ChildView::of(&serde_json::from_value(capabilities).unwrap())
    }

    #[test]
    fn standard_announces_the_child_before_its_traffic() {
        let mut harness = Harness::new(ChildView::Standard);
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
        let mut harness = Harness::new(ChildView::Standard);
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
        let mut harness = Harness::new(ChildView::Standard);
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
    /// as it can is shown to no connection attaching after, on each view
    /// that announces subagents.
    #[test_case(ChildView::Standard ; "standard")]
    #[test_case(ChildView::Sessions ; "sessions")]
    fn a_subagent_past_what_a_session_keeps_reaches_no_connection_attaching_after(view: ChildView) {
        let (mut harness, _) = past_what_a_session_keeps(view);
        let (late, late_frames) = viewer(view);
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
    fn past_what_a_session_keeps(view: ChildView) -> (Harness, Value) {
        let mut harness = Harness::new(view);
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
    #[test_case(ChildView::Standard, true, true ; "standard_asked_before_a_load")]
    #[test_case(ChildView::Standard, true, false ; "standard_asked_before_a_resume")]
    #[test_case(ChildView::Standard, false, true ; "standard_asked_after_a_load")]
    #[test_case(ChildView::Sessions, true, true ; "sessions_asked_before_a_load")]
    #[test_case(ChildView::Sessions, false, false ; "sessions_asked_after_a_resume")]
    fn a_hidden_subagent_is_introduced_ahead_of_its_question(
        view: ChildView,
        asked_first: bool,
        load: bool,
    ) {
        let (mut harness, announced) = past_what_a_session_keeps(view);
        let (late, late_frames) = viewer(view);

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
    #[test_case(ChildView::Standard ; "standard")]
    #[test_case(ChildView::Sessions ; "sessions")]
    fn a_connection_loading_again_is_introduced_again_to_a_subagent_asking_it(view: ChildView) {
        let (mut harness, announced) = past_what_a_session_keeps(view);
        let (late, late_frames) = viewer(view);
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
    #[test_case(ChildView::Standard ; "standard")]
    #[test_case(ChildView::Sessions ; "sessions")]
    fn a_subagents_question_changing_reaches_only_connections_it_was_introduced_to(
        view: ChildView,
    ) {
        let (mut harness, _) = past_what_a_session_keeps(view);
        let (late, late_frames) = viewer(view);
        attach(&harness, &late, false);
        let unsent = AskKind::Permission {
            request_id: CAUDRA_REQUEST_ID.into(),
            exact_project_deny: false,
            in_computer: false,
            tool_call_id: CAUDRA_REQUEST_ID.into(),
        };
        locked(&harness.pending).asks.insert(UNSENT_ASK, unsent);

        harness.feed(ask_changed(), Duration::ZERO);

        assert_eq!(methods(&harness.sent()), [SESSION_UPDATE]);
        assert_eq!(not_of_fillers(&late_frames.queue), Vec::<Value>::new());
    }

    #[test]
    fn child_calls_are_projected_onto_the_parent_once() {
        let mut harness = Harness::new(ChildView::Projected);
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
        assert_eq!(frames.len(), calls.len());
    }

    fn batch_done() -> AgentEvent {
        AgentEvent::ToolDone(Box::new(ToolDoneEvent {
            id: CALL.into(),
            tool: Arc::from(TOOL),
            output: ToolOutput::Batch {
                entries: Vec::new(),
                text: OUTPUT.into(),
            },
            is_error: false,
            annotation: None,
            written_path: None,
            written_paths: Vec::new(),
            output_ref: None,
            output_limits: None,
            model_suffix: None,
            model_output: None,
            model_output_from_ref: false,
            documents: Vec::new(),
            accounting: ToolAccounting::default(),
        }))
    }

    /// The events of one child's turn: a reply with a thought, a call that asks, streams
    /// shell output, draws a decision and a batch step, then ends with a batch output.
    fn a_childs_turn() -> Vec<AgentEvent> {
        let mut asked = permission_request();
        asked.id = CALL.into();
        vec![
            AgentEvent::MessageStarted {
                id: MessageId::generate(),
                model: MODEL.into(),
                thinking: None,
            },
            AgentEvent::ThinkingDelta {
                text: OUTPUT.into(),
            },
            AgentEvent::TextDelta {
                text: OUTPUT.into(),
            },
            read_start(),
            AgentEvent::PermissionRequest(Box::new(asked)),
            AgentEvent::ToolOutput {
                id: CALL.into(),
                content: OUTPUT.into(),
            },
            AgentEvent::from(DecisionNote::new(
                DecisionFeature::ShellEffect,
                FeatureMode::Enforce,
                NoteOutcome::Acted,
                SUMMARY,
                Vec::new(),
                NoteAnchor::Tool(CALL.into()),
            )),
            AgentEvent::BatchProgress(Box::new(BatchProgressEvent {
                id: CALL.into(),
                index: 0,
                entry: serde_json::from_value(
                    json!({"tool": TOOL, "summary": SUMMARY, "effect": "read_only", "status": "Running"}),
                )
                .unwrap(),
            })),
            batch_done(),
        ]
    }

    fn drained(frames: &Frames) -> Vec<Value> {
        frames.queue.drain().map(|frame| frame.message()).collect()
    }

    fn on_session<'a>(frames: &'a [Value], sid: &str, update: &str) -> Vec<&'a Value> {
        frames
            .iter()
            .filter(|frame| {
                frame["method"] == SESSION_UPDATE
                    && frame["params"]["sessionId"] == sid
                    && frame["params"]["update"]["sessionUpdate"] == update
            })
            .collect()
    }

    fn asked_on(frames: &[Value]) -> (Value, Value) {
        let asked: Vec<&Value> = frames
            .iter()
            .filter(|frame| frame["method"] == REQUEST_PERMISSION_METHOD)
            .collect();
        let [asked] = asked.as_slice() else {
            panic!("{ASKED_ONCE}: {asked:#?}");
        };
        (
            asked["params"]["sessionId"].clone(),
            asked["params"]["toolCall"]["toolCallId"].clone(),
        )
    }

    /// Each update of a call among `frames`, as the session and call it is on.
    fn updated_on(frames: &[Value]) -> Vec<(Value, Value)> {
        frames
            .iter()
            .filter(|frame| {
                frame["method"] == SESSION_UPDATE
                    && frame["params"]["update"]["sessionUpdate"] == TOOL_CALL_UPDATE
            })
            .map(|frame| {
                (
                    frame["params"]["sessionId"].clone(),
                    frame["params"]["update"]["toolCallId"].clone(),
                )
            })
            .collect()
    }

    /// A child's ask, changed while open, reaches each view under one id on a call that view
    /// was shown, the change on that same call. The first answer from any view settles it:
    /// every other copy is withdrawn, as resolved or, for ACP's subagent sessions, cancelled,
    /// and no later answer counts.
    #[test_case(Answering::Sessions ; "answered_on_the_child_session")]
    #[test_case(Answering::Projected ; "answered_on_the_childs_call")]
    #[test_case(Answering::LateProjected ; "answered_on_the_delegating_call")]
    #[test_case(Answering::Standard ; "answered_on_the_standard_child_session")]
    fn a_changed_child_ask_is_answered_once_from_any_view(answering: Answering) {
        let mut harness = Harness::new(ChildView::Sessions);
        let (early_id, early, early_frames) = identified_viewer(ChildView::Projected);
        let (standard_id, standard, standard_frames) = identified_viewer(ChildView::Standard);
        harness.outbound.join(&early);
        harness.outbound.join(&standard);
        harness.feed(read_start(), Duration::ZERO);
        let (late_id, late, late_frames) = identified_viewer(ChildView::Projected);
        harness.outbound.join(&late);
        harness.sent();
        early_frames.queue.drain().for_each(drop);
        standard_frames.queue.drain().for_each(drop);

        let mut asked = permission_request();
        asked.id = CALL.into();
        harness.feed(
            AgentEvent::PermissionRequest(Box::new(asked.clone())),
            Duration::ZERO,
        );
        harness.feed(
            AgentEvent::PermissionRequestUpdated(Box::new(asked)),
            Duration::ZERO,
        );

        let child = json!(child_sid());
        let viewers = [
            (
                Answering::Sessions,
                ConnectionId::TEST,
                &harness.frames,
                (child.clone(), json!(CALL)),
            ),
            (
                Answering::Projected,
                early_id,
                &early_frames.queue,
                (json!(PARENT), json!(projected_id(SUBAGENT, CALL))),
            ),
            (
                Answering::Standard,
                standard_id,
                &standard_frames.queue,
                (child, json!(CALL)),
            ),
            (
                Answering::LateProjected,
                late_id,
                &late_frames.queue,
                (json!(PARENT), json!(DELEGATING_CALL)),
            ),
        ];
        let mut ids = HashSet::new();
        for (_, _, received, shown) in &viewers {
            let received: Vec<Value> = received.drain().map(|frame| frame.message()).collect();
            assert_eq!(&asked_on(&received), shown, "{received:#?}");
            assert_eq!(
                updated_on(&received),
                slice::from_ref(shown),
                "{received:#?}"
            );
            ids.extend(
                received
                    .iter()
                    .filter(|frame| frame["method"] == REQUEST_PERMISSION_METHOD)
                    .map(|frame| frame["id"].clone()),
            );
        }
        let [id] = ids.iter().collect::<Vec<_>>()[..] else {
            panic!("{ONE_REQUEST_ID}: {ids:?}");
        };
        let id = id.as_i64().unwrap();
        let (_, by, _, _) = viewers
            .iter()
            .find(|(view, ..)| *view == answering)
            .unwrap();

        assert!(matches!(
            harness.outbound.answer(&harness.pending, id, *by),
            Answer::First { .. }
        ));
        for (_, connection, _, _) in &viewers {
            assert!(matches!(
                harness.outbound.answer(&harness.pending, id, *connection),
                Answer::Late
            ));
        }

        for (view, _, received, _) in &viewers {
            let dismissed: Vec<Value> = received
                .drain()
                .map(|frame| frame.message()["method"].clone())
                .collect();
            let expected: &[&str] = match view {
                _ if *view == answering => &[],
                Answering::Standard => &[CANCEL_REQUEST_METHOD],
                _ => &[REQUEST_RESOLVED_METHOD],
            };
            assert_eq!(dismissed, expected, "{view:?}");
        }
    }

    fn caudra_methods(frames: &[Value]) -> Vec<&Value> {
        frames
            .iter()
            .filter(|frame| {
                frame["method"]
                    .as_str()
                    .is_some_and(|method| method.starts_with(CAUDRA_METHODS))
            })
            .collect()
    }

    /// What a child's call prints so far reaches a connection reading child sessions as its
    /// tail alone, and every other view as the call's content, whatever the client reads.
    #[test_case(ChildView::Sessions, true => false ; "sessions")]
    #[test_case(ChildView::Standard, true => true ; "standard_structured")]
    #[test_case(ChildView::Standard, false => true ; "standard_plain")]
    #[test_case(ChildView::Projected, true => true ; "projected_structured")]
    #[test_case(ChildView::Projected, false => true ; "projected_plain")]
    fn a_childs_running_output_is_content_only_outside_child_sessions(
        view: ChildView,
        structured: bool,
    ) -> bool {
        let mut harness = Harness::new(view);
        harness.outbound.structured(structured);
        harness.feed(read_start(), Duration::ZERO);
        harness.feed(
            AgentEvent::ToolOutput {
                id: CALL.into(),
                content: OUTPUT.into(),
            },
            Duration::ZERO,
        );

        harness.sent().iter().any(|frame| {
            frame["method"] == SESSION_UPDATE
                && frame["params"]["update"]["content"]
                    .to_string()
                    .contains(OUTPUT)
        })
    }

    /// One session's child work reaches each connection attached to it in the view its own
    /// `initialize` chose: child sessions with every structured detail, ACP's subagent
    /// sessions without `_caudra/*`, or the child's calls on the parent.
    #[test]
    fn each_connection_reads_child_work_in_its_own_view() {
        let mut harness = Harness::new(ChildView::Sessions);
        harness.outbound.structured(true);
        let (projected, projected_frames) = viewer(ChildView::Projected);
        let (standard, standard_frames) = viewer(ChildView::Standard);
        for member in [&projected, &standard] {
            member.structured(true);
            harness.outbound.join(member);
        }
        for event in a_childs_turn() {
            harness.feed(event, Duration::ZERO);
        }

        let sessions = harness.sent();
        let child = child_sid();
        let events: HashSet<&str> = sessions
            .iter()
            .filter(|frame| {
                frame["method"] == EVENT_METHOD && frame["params"]["sessionId"] == child.as_str()
            })
            .filter_map(|frame| frame["params"]["event"]["type"].as_str())
            .collect();
        assert!(
            [BATCH_PROGRESS, SHELL_OUTPUT, DECISION]
                .iter()
                .all(|kind| events.contains(kind)),
            "{events:?}"
        );
        assert!(!on_session(&sessions, &child, TEXT_CHUNK).is_empty());
        assert!(!on_session(&sessions, &child, THOUGHT_CHUNK).is_empty());
        assert!(
            on_session(&sessions, &child, TOOL_CALL_UPDATE)
                .iter()
                .any(
                    |frame| frame["params"]["update"]["_meta"][META_NAMESPACE][OUTPUT_FIELD]
                        .is_object()
                )
        );
        assert_eq!(asked_on(&sessions), (json!(child), json!(CALL)));

        let projected = drained(&projected_frames);
        let shown = json!(projected_id(SUBAGENT, CALL));
        assert_eq!(caudra_methods(&projected), Vec::<&Value>::new());
        let updates: Vec<_> = projected
            .iter()
            .filter(|frame| frame["method"] == SESSION_UPDATE)
            .collect();
        assert!(!updates.is_empty());
        assert!(updates.iter().all(|frame| {
            let update = &frame["params"]["update"];
            frame["params"]["sessionId"] == PARENT
                && update["toolCallId"] == shown
                && update["_meta"][META_NAMESPACE][OUTPUT_FIELD].is_null()
        }));
        assert_eq!(asked_on(&projected), (json!(PARENT), shown));

        let standard = drained(&standard_frames);
        assert_eq!(caudra_methods(&standard), Vec::<&Value>::new());
        let subagent = on_session(&standard, PARENT, SUBAGENT_UPDATE);
        assert_eq!(
            subagent
                .iter()
                .map(|frame| &frame["params"]["update"]["state"]["state"])
                .collect::<Vec<_>>(),
            [&json!(RUNNING)]
        );
        assert!(!on_session(&standard, &child, TEXT_CHUNK).is_empty());
        assert!(!on_session(&standard, &child, TOOL_CALL).is_empty());
        assert_eq!(asked_on(&standard), (json!(child), json!(CALL)));
    }

    #[test]
    fn sessions_notifications_carry_the_documented_fields() {
        let mut harness = Harness::new(ChildView::Sessions);
        owe(&harness.pending, PROMPT_ID);
        let prompt_id = locked(&harness.pending).turns.prompt_id().unwrap();
        harness.feed(progress(1), Duration::ZERO);
        harness.feed(turn(), PROGRESS_INTERVAL);
        harness.feed(finished(completed()), PROGRESS_INTERVAL * 2);
        let mut frames = subagent_frames(harness.sent());
        let started_at = frames[0]["params"]
            .as_object_mut()
            .and_then(|params| params.remove("startedAt"));
        assert!(started_at.as_ref().is_some_and(Value::is_u64));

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
                "childSessionId": child_sid(),
                "parentToolCallId": DELEGATING_CALL,
                "parentSessionId": PARENT,
                "prompt": PROMPT,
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
    fn sessions_failure_reports_status_and_error() {
        let mut harness = Harness::new(ChildView::Sessions);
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
        let mut harness = Harness::new(ChildView::Sessions);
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
        let mut harness = Harness::new(ChildView::Sessions);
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

    pub(crate) fn shell_card(state: &str, result: Option<Value>) -> TaskCard {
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

    pub(crate) fn shell_result(output: &str) -> Value {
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
