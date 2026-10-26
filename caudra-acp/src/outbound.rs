mod child_states;
mod queue;
mod run_buffer;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use agent_client_protocol_schema::v1::{
    AgentNotification, AgentRequest, AgentResponse, CancelRequestNotification, Error as AcpError,
    JsonRpcMessage, Meta, Notification, Request, RequestId, Response, SessionId, SessionInfoUpdate,
    SessionNotification, SessionUpdate, StopReason,
};
use caudra_agent::headless::SavedRun;
use caudra_terminal_host::status::BlockKind;
#[cfg(test)]
use flume::Receiver;
use flume::Sender;
use serde::Serialize;
use serde_json::Value;
use tracing::warn;

pub(crate) use self::child_states::ChildFrame;
use self::child_states::ChildStates;
#[cfg(test)]
pub(crate) use self::child_states::KEPT_CHILDREN;
pub(crate) use self::queue::{Frame, Frames, Written};
use self::queue::{Queue, Reserved};
use self::run_buffer::RunBuffer;
use crate::activity::{Activity, ActivitySink, session_state};
use crate::locked;
use crate::turn::{CancelSignal, OwedPrompt};

const FIRST_OUTGOING_REQUEST_ID: i64 = 1000;
const SESSION_UPDATE_METHOD: &str = "session/update";
pub(crate) const CANCEL_REQUEST_METHOD: &str = "$/cancel_request";
/// Tells a connection that another one answered a request both were asked:
/// `requestId`.
pub(crate) const REQUEST_RESOLVED_METHOD: &str = "_caudra/request/resolved";
/// Tells a connection attached to a session that another one's prompt started
/// a turn: `sessionId`, `promptId`. One attaching mid-turn is told on attach.
pub(crate) const TURN_STARTED_METHOD: &str = "_caudra/turn/started";
/// Tells every connection told a turn started how it ended: `sessionId`,
/// `promptId`, and the `stopReason` or `error` its prompt was answered with.
pub(crate) const TURN_ENDED_METHOD: &str = "_caudra/turn/ended";
/// What a load counts against its connection's budget from when it is
/// admitted until what its conversation holds as stored, or once read, the
/// conversation itself, is counted instead.
pub(crate) const LOAD_ADMITTED_BYTES: usize = 8 * 1024 * 1024;

/// Ids come from here and are never reused, so a late answer for a closed
/// session cannot match a request of another session, nor of another
/// connection.
static NEXT_OUTGOING_REQUEST_ID: AtomicI64 = AtomicI64::new(FIRST_OUTGOING_REQUEST_ID);
static NEXT_CONNECTION_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConnectionId(u64);

impl ConnectionId {
    /// The one connection a unit test speaks for, which [`Self::next`] never
    /// numbers.
    #[cfg(test)]
    pub(crate) const TEST: Self = Self(0);

    pub(crate) fn next() -> Self {
        Self(NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed))
    }
}

impl fmt::Display for ConnectionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A request and the connection it came in on. Request ids are only unique
/// per connection, so the answer goes to that connection alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Caller {
    pub(crate) connection: ConnectionId,
    pub(crate) request: RequestId,
}

/// What one session and its client still owe each other. Permission requests
/// have independent broker waiters; elicitation uses the interactive answer
/// channel.
#[derive(Default)]
pub(crate) struct Pending {
    pub(crate) prompt: Option<OwedPrompt>,
    pub(crate) asks: HashMap<i64, AskKind>,
    pub(crate) cancel_signal: CancelSignal,
    /// The agent's events stopped, so no turn will answer another prompt.
    pub(crate) agent_gone: bool,
}

impl Pending {
    /// The `_meta` every update of the owed prompt's turn carries.
    pub(crate) fn update_meta(&self) -> Option<Meta> {
        self.prompt.as_ref().map(|owed| owed.identity.update_meta())
    }
}

pub(crate) enum AskKind {
    Permission {
        request_id: String,
        exact_project_deny: bool,
    },
    ResolvedPermission,
    Elicitation,
    /// An MCP server's elicitation, answered on its own channel so a late
    /// result for one the server withdrew reaches nobody.
    McpElicitation(Sender<Value>),
}

pub(crate) type PendingState = Arc<Mutex<Pending>>;

/// What a connection must render to be asked something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rendering {
    Permission,
    Form,
    Url,
    QuestionAsPermission,
}

/// The asks a connection said, on `initialize`, it renders. Every client
/// renders a permission request.
#[derive(Clone, Default)]
pub(crate) struct AskCaps {
    pub(crate) form: bool,
    pub(crate) url: bool,
    pub(crate) questions_as_permission: bool,
}

impl AskCaps {
    fn renders(&self, rendering: Rendering) -> bool {
        match rendering {
            Rendering::Permission => true,
            Rendering::Form => self.form,
            Rendering::Url => self.url,
            Rendering::QuestionAsPermission => self.questions_as_permission,
        }
    }
}

pub(crate) enum Ask {
    /// Sent to every connection attached when it was asked that renders it,
    /// and again to each such connection that attaches before it is answered.
    Open {
        rendering: Rendering,
        sent_to: BTreeSet<ConnectionId>,
        request: Line,
        /// The subagent that asks it, which every connection sent it knows.
        subagent: Option<String>,
    },
    /// One connection answered; any other's answer changes nothing.
    Answered,
}

/// What became of a client's answer to a request.
pub(crate) enum Answer {
    First(AskKind),
    Late,
    NotAsked,
}

/// One serialized JSON-RPC message, shared by every connection it goes to.
type Line = Arc<str>;

struct Member {
    queue: Queue,
    asks: AskCaps,
    /// The last run the stored conversation this connection was replayed
    /// held. No output of that run or an earlier one reaches it again.
    loaded_through: Option<u64>,
    /// The subagents still running this connection was never introduced
    /// to, which it is shown nothing of.
    strangers: HashSet<String>,
}

impl Member {
    fn new(queue: Queue, asks: AskCaps) -> Self {
        Self {
            queue,
            asks,
            loaded_through: None,
            strangers: HashSet::new(),
        }
    }

    fn missed(&self, run: u64) -> bool {
        self.loaded_through.is_none_or(|through| run > through)
    }

    fn knows(&self, subagent: &str) -> bool {
        !self.strangers.contains(subagent)
    }

    /// Introduces this connection to `subagent`, if it never was, by the
    /// announcement `children` keep of it, ahead of a question it asks.
    fn introduce(&mut self, subagent: Option<&str>, children: Option<&ChildStates>) {
        if let Some(subagent) = subagent
            && self.strangers.remove(subagent)
            && let Some(announced) = children.and_then(|children| children.unkept.get(subagent))
        {
            self.queue.push(announced, false);
        }
    }
}

/// The turn a prompt started, which every connection but the prompter's is
/// told of while it runs.
struct OpenTurn {
    prompter: ConnectionId,
    session: SessionId,
    prompt_id: String,
    started: Line,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TurnNotice<'a> {
    session_id: &'a SessionId,
    prompt_id: &'a str,
    #[serde(flatten)]
    outcome: Option<TurnOutcome<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum TurnOutcome<'a> {
    StopReason(StopReason),
    Error(&'a AcpError),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RequestResolved {
    request_id: i64,
}

#[derive(Default)]
struct Audience {
    members: BTreeMap<ConnectionId, Member>,
    asks: HashMap<i64, Ask>,
    /// The latest session run an update came from.
    run: Option<u64>,
    /// `None` where no connection attaches later.
    buffer: Option<RunBuffer>,
    turn: Option<OpenTurn>,
    /// What the connections were told of the session itself, such as its
    /// name, for those attaching later. `None` where none does.
    info: Option<(SessionId, SessionInfoUpdate)>,
    /// `None` where nobody is told what the session does.
    activity: Option<Activity>,
}

impl Rendering {
    fn block(self) -> BlockKind {
        match self {
            Self::Permission => BlockKind::Permission,
            Self::Form | Self::Url | Self::QuestionAsPermission => BlockKind::Question,
        }
    }
}

impl Audience {
    fn tell_activity(&mut self) {
        let Some(activity) = self.activity.as_mut() else {
            return;
        };
        let waiting = self.asks.values().filter_map(|ask| match ask {
            Ask::Open { rendering, .. } => Some(rendering.block()),
            Ask::Answered => None,
        });
        activity.tell(session_state(waiting, self.turn.is_some()));
    }

    fn show_turn(&self, id: ConnectionId, queue: &Queue) {
        if let Some(turn) = self.turn.as_ref().filter(|turn| turn.prompter != id) {
            queue.push(&turn.started, false);
        }
    }

    fn show_info(&self, queue: &Queue) {
        let shown = self.info.as_ref().and_then(|(sid, info)| {
            let update = SessionUpdate::SessionInfoUpdate(info.clone());
            frame(session_notification(sid, update, None))
        });
        queue.replay(shown.as_slice());
    }

    fn show_children(&self, queue: &Queue) {
        if let Some(buffer) = &self.buffer {
            let children = &buffer.children;
            queue.replay(
                &children
                    .standing()
                    .chain(children.ended())
                    .collect::<Vec<_>>(),
            );
        }
    }

    /// The subagents still running that a connection attaching now is not
    /// introduced to, unless one asks it something.
    fn unkept_children(&self) -> HashSet<String> {
        self.buffer
            .as_ref()
            .map(|buffer| buffer.children.unkept.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Shows `id`, which loaded the conversation again, the subagents as a
    /// connection attaching now is, but for those whose questions it holds.
    fn reload(&mut self, id: ConnectionId, loaded_through: Option<u64>) {
        let strangers = self.unkept_children();
        let children = self.buffer.as_ref().map(|buffer| &buffer.children);
        let Some(member) = self.members.get_mut(&id) else {
            return;
        };
        member.loaded_through = loaded_through;
        member.strangers = strangers;
        for ask in self.asks.values() {
            if let Ask::Open {
                sent_to, subagent, ..
            } = ask
                && sent_to.contains(&id)
            {
                member.introduce(subagent.as_deref(), children);
            }
        }
    }

    fn deliver(&self, line: &Line, flush: bool, wanted: impl Fn(ConnectionId, &Member) -> bool) {
        for (&id, member) in &self.members {
            if wanted(id, member) {
                member.queue.push(line, flush);
            }
        }
    }

    /// Keeps `line` of `run` for connections that attach before storage
    /// holds the run. A new run means the answers of earlier runs' questions
    /// are no longer told apart from strays.
    fn keep(&mut self, run: u64, line: &Line) {
        if self.run < Some(run) {
            self.run = Some(run);
            self.asks.retain(|_, ask| matches!(ask, Ask::Open { .. }));
        }
        if let Some(buffer) = self.buffer.as_mut() {
            buffer.keep(run, line);
        }
    }
}

/// A stored conversation each connection counts as a replay it is about to
/// be sent, from when its load was admitted. Dropped unsent, it counts no
/// more. A load is counted as what its conversation holds as stored before
/// it reads it, and a connection lets it read only while what it counts
/// besides is within its budget, so the conversations its loads read side
/// by side hold that budget and one conversation more. A load whose stored
/// size could not be read goes on counting [`LOAD_ADMITTED_BYTES`] until
/// it is read, so up to budget / [`LOAD_ADMITTED_BYTES`] + 1 such loads
/// read one whole conversation each side by side.
pub(crate) struct ReservedReplay(Vec<Reserved>);

impl ReservedReplay {
    /// Whether a connection it counts against could refuse it, which one
    /// whose budget is unbounded never does.
    pub(crate) fn refusable(&self) -> bool {
        self.0.iter().any(Reserved::bounded)
    }

    /// Counts the conversation as `bytes`, unless a connection is already
    /// behind on its other replays.
    pub(crate) fn recount(self, bytes: usize) -> Option<Self> {
        self.0
            .into_iter()
            .map(|reserved| reserved.recount(bytes))
            .collect::<Option<_>>()
            .map(Self)
    }

    /// Holds the conversation `updates` replay, counted as what is sent.
    pub(crate) fn hold(&mut self, sid: &SessionId, updates: Vec<SessionUpdate>) {
        let lines = replay_lines(sid, updates);
        for reserved in &mut self.0 {
            reserved.hold(lines.clone());
        }
    }

    pub(crate) fn send(self) {
        for reserved in self.0 {
            reserved.queue();
        }
    }
}

/// Every frame to one connection leaves through its one queue, so the order
/// frames are sent in is the order that client reads them in. A connection's
/// own outbound reaches only it; a session's reaches every connection
/// attached to the session.
#[derive(Clone)]
pub(crate) struct Outbound(Arc<Mutex<Audience>>);

impl Outbound {
    #[cfg(test)]
    pub(crate) fn channel() -> (Self, Receiver<Frame>) {
        let (outbound, frames) = Self::connection(ConnectionId::TEST, usize::MAX);
        outbound.renders(&AskCaps {
            form: true,
            url: true,
            questions_as_permission: true,
        });
        (outbound, frames.queue)
    }

    /// Records `id` as asked of every connection attached, as [`Self::ask`]
    /// does.
    #[cfg(test)]
    pub(crate) fn opened(&self, id: i64) {
        let mut audience = locked(&self.0);
        let sent_to = audience.members.keys().copied().collect();
        let request = Line::from(Value::Null.to_string());
        audience.asks.insert(
            id,
            Ask::Open {
                rendering: Rendering::Permission,
                sent_to,
                request,
                subagent: None,
            },
        );
    }

    /// A connection that queues at most `budget` bytes its client has not
    /// taken yet.
    pub(crate) fn connection(id: ConnectionId, budget: usize) -> (Self, Frames) {
        let (queue, frames) = Queue::new(budget);
        let audience = Audience {
            members: BTreeMap::from([(id, Member::new(queue, AskCaps::default()))]),
            ..Audience::default()
        };
        (Self(Arc::new(Mutex::new(audience))), frames)
    }

    /// A session's outbound, reaching this outbound's connections until
    /// others attach.
    pub(crate) fn session(&self) -> Self {
        let audience = Audience {
            members: self.members(),
            ..Audience::default()
        };
        Self(Arc::new(Mutex::new(audience)))
    }

    /// Keeps each run's updates until storage holds the run, for connections
    /// that attach meanwhile.
    pub(crate) fn keep_runs(&self, saved: SavedRun) {
        let audience = Arc::downgrade(&self.0);
        saved.on_saved(move || {
            if let Some(audience) = audience.upgrade()
                && let Some(buffer) = locked(&audience).buffer.as_mut()
            {
                buffer.release_stored();
            }
        });
        locked(&self.0).buffer = Some(RunBuffer::new(saved));
    }

    /// Whether an update could reach a connection other than `connection`:
    /// one attached now, or one attaching before storage holds its run.
    pub(crate) fn reaches_beyond(&self, connection: ConnectionId) -> bool {
        let audience = locked(&self.0);
        audience.buffer.is_some() || audience.members.keys().any(|&id| id != connection)
    }

    /// What this connection's client said, on `initialize`, it renders.
    pub(crate) fn renders(&self, asks: &AskCaps) {
        for member in locked(&self.0).members.values_mut() {
            member.asks.clone_from(asks);
        }
    }

    fn members(&self) -> BTreeMap<ConnectionId, Member> {
        locked(&self.0)
            .members
            .iter()
            .map(|(&id, member)| (id, Member::new(member.queue.clone(), member.asks.clone())))
            .collect()
    }

    /// Tells `sink` what session `sid` does from now on, each time it changes.
    pub(crate) fn report_activity(&self, sid: &SessionId, sink: ActivitySink) {
        let mut audience = locked(&self.0);
        audience.activity = Some(Activity::new(sid.clone(), sink));
        audience.tell_activity();
    }

    /// Tells the sink the session ended and lets it go, under the lock every
    /// report takes, so nothing still on its way reports after the end.
    pub(crate) fn end_activity(&self) {
        let mut audience = locked(&self.0);
        if let Some(activity) = audience.activity.take() {
            activity.end();
        }
    }

    pub(crate) fn subagent_started(&self, subagent: &str, name: &str) {
        let mut audience = locked(&self.0);
        if let Some(activity) = audience.activity.as_mut() {
            activity.subagent_started(subagent, name);
            audience.tell_activity();
        }
    }

    pub(crate) fn subagent_ended(&self, subagent: &str) {
        let mut audience = locked(&self.0);
        if let Some(activity) = audience.activity.as_mut() {
            activity.subagent_ended(subagent);
            audience.tell_activity();
        }
    }

    pub(crate) fn attached(&self, connection: ConnectionId) -> bool {
        locked(&self.0).members.contains_key(&connection)
    }

    /// Attaches `connection` without a replay, shown the session's name, the
    /// turn still running, and the session's subagents as they stand; one
    /// already attached stays as it is.
    pub(crate) fn join(&self, connection: &Outbound) {
        let mut audience = locked(&self.0);
        if let Some(buffer) = audience.buffer.as_mut() {
            buffer.release_stored();
        }
        for (id, member) in connection.members() {
            if !audience.members.contains_key(&id) {
                audience.show_info(&member.queue);
                audience.show_turn(id, &member.queue);
                audience.show_children(&member.queue);
                admit(&mut audience, id, member);
            }
        }
    }

    /// Attaches `connection`: the stored conversation `replay` reads and the
    /// session's name, then the turn still running, then the updates of the
    /// runs storage does not hold yet, then the session's subagents as they
    /// stand, then the questions still open, all ahead of any later update.
    /// Storage is read under the lock every update takes and, where runs are
    /// kept, under the one the agent stores a run under, so each run's output
    /// reaches the connection once: from storage, or as updates.
    /// One already attached is replayed again, but told of the turn and the
    /// questions only once, and introduced again to each subagent whose
    /// question it holds.
    pub(crate) fn attach(
        &self,
        connection: &Outbound,
        sid: &SessionId,
        replay: impl FnOnce() -> Result<Vec<SessionUpdate>, AcpError>,
    ) -> Result<(), AcpError> {
        let joining = connection.members();
        let mut audience = locked(&self.0);
        let (updates, loaded_through) = match audience.buffer.as_mut() {
            Some(buffer) => {
                let saved_run = buffer.saved.clone();
                let saved = saved_run.lock();
                let updates = replay()?;
                buffer.release(*saved);
                (updates, (*saved).max(buffer.overflowed))
            }
            None => (replay()?, None),
        };
        let stored = replay_lines(sid, updates);
        let kept = audience
            .buffer
            .as_ref()
            .map(|buffer| buffer.missed(loaded_through))
            .unwrap_or_default();
        for (id, mut member) in joining {
            member.queue.replay(&stored);
            audience.show_info(&member.queue);
            let attached = audience.members.contains_key(&id);
            if !attached {
                audience.show_turn(id, &member.queue);
            }
            member.queue.replay(&kept);
            member.loaded_through = loaded_through;
            if attached {
                audience.reload(id, loaded_through);
            } else {
                admit(&mut audience, id, member);
            }
        }
        Ok(())
    }

    /// Counts a load being admitted, before the conversation it replays is
    /// read, against every connection that is to be sent it, as
    /// [`Self::attach`] sends it, unless one is already behind on its
    /// replays. It counts [`LOAD_ADMITTED_BYTES`], without reading storage.
    pub(crate) fn reserve_load(&self) -> Option<ReservedReplay> {
        locked(&self.0)
            .members
            .values()
            .map(|member| member.queue.reserve(LOAD_ADMITTED_BYTES))
            .collect::<Option<_>>()
            .map(ReservedReplay)
    }

    /// What this connection's client left unread, once it was cut off for
    /// falling behind.
    pub(crate) fn fell_behind(&self) -> Option<usize> {
        locked(&self.0)
            .members
            .values()
            .find_map(|member| member.queue.fell_behind())
    }

    /// Whether this connection's client has more of the conversations it
    /// loaded left to read than its budget.
    pub(crate) fn behind_on_replays(&self) -> bool {
        locked(&self.0)
            .members
            .values()
            .any(|member| member.queue.behind_on_replays())
    }

    /// What this connection counts of the replays it is to be sent.
    #[cfg(test)]
    pub(crate) fn replays_counted(&self) -> usize {
        locked(&self.0)
            .members
            .values()
            .map(|member| member.queue.replays_counted())
            .sum()
    }

    /// Detaches every connection `gone` names.
    pub(crate) fn detach(&self, gone: impl Fn(ConnectionId) -> bool) {
        let mut audience = locked(&self.0);
        audience.members.retain(|&id, _| !gone(id));
        for ask in audience.asks.values_mut() {
            if let Ask::Open { sent_to, .. } = ask {
                sent_to.retain(|&id| !gone(id));
            }
        }
    }

    /// Stops each connection's writer once what is queued ahead is written.
    pub(crate) fn end(&self) {
        for member in locked(&self.0).members.values() {
            member.queue.end();
        }
    }

    pub(crate) fn send(&self, message: impl Serialize) {
        if let Some(line) = frame(message) {
            locked(&self.0).deliver(&line, false, |_, _| true);
        }
    }

    pub(crate) fn respond(&self, id: RequestId, result: Result<AgentResponse, AcpError>) {
        self.send(Response::new(id, result));
    }

    /// Answers in a write of its own, ahead of what is sent after it.
    pub(crate) fn respond_flushed(&self, id: RequestId, result: Result<AgentResponse, AcpError>) {
        if let Some(line) = frame(Response::new(id, result)) {
            locked(&self.0).deliver(&line, true, |_, _| true);
        }
    }

    /// Answers `caller` on its own connection, if it is still attached.
    pub(crate) fn reply(&self, caller: Caller, result: Result<AgentResponse, AcpError>) {
        let Caller {
            connection,
            request,
        } = caller;
        if let Some(line) = frame(Response::new(request, result)) {
            locked(&self.0).deliver(&line, false, |id, _| id == connection);
        }
    }

    pub(crate) fn session_update(&self, sid: &SessionId, update: SessionUpdate) {
        self.run_update(sid, None, update, None, None);
    }

    /// Sends `update` to every connection but `except`. Output of session
    /// run `run` skips the connections whose replay held that run, and is
    /// kept for those that attach before storage holds it.
    pub(crate) fn run_update(
        &self,
        sid: &SessionId,
        run: Option<u64>,
        update: SessionUpdate,
        meta: Option<Meta>,
        except: Option<ConnectionId>,
    ) {
        self.send_of_run(sid, run, update, meta, |id, member| {
            Some(id) != except && run.is_none_or(|run| member.missed(run))
        });
    }

    /// Sends `update`, which tells of the session itself rather than of a
    /// run's output, to every connection, since no replay holds it. Where
    /// connections attach later, each one attaching is told the latest one,
    /// with the time an earlier one told where it tells none, and without
    /// the `meta` of the prompt that caused it.
    pub(crate) fn session_info(
        &self,
        sid: &SessionId,
        update: SessionInfoUpdate,
        meta: Option<Meta>,
    ) {
        let sent = SessionUpdate::SessionInfoUpdate(update.clone());
        let Some(line) = frame(session_notification(sid, sent, meta)) else {
            return;
        };
        let mut audience = locked(&self.0);
        audience.deliver(&line, false, |_, _| true);
        if audience.buffer.is_some() {
            let mut info = update;
            if info.updated_at.is_undefined()
                && let Some((_, known)) = audience.info.take()
            {
                info.updated_at = known.updated_at;
            }
            audience.info = Some((sid.clone(), info));
        }
    }

    fn send_of_run(
        &self,
        sid: &SessionId,
        run: Option<u64>,
        update: SessionUpdate,
        meta: Option<Meta>,
        wanted: impl Fn(ConnectionId, &Member) -> bool,
    ) {
        let Some(line) = frame(session_notification(sid, update, meta)) else {
            return;
        };
        let mut audience = locked(&self.0);
        if let Some(run) = run {
            audience.keep(run, &line);
        }
        audience.deliver(&line, false, wanted);
    }

    /// Withdraws a request the client was asked, which it may still be showing.
    pub(crate) fn cancel_request(&self, id: i64) {
        let Some(line) = frame(Notification {
            method: Arc::from(CANCEL_REQUEST_METHOD),
            params: Some(CancelRequestNotification::new(RequestId::Number(id))),
        }) else {
            return;
        };
        let mut audience = locked(&self.0);
        let asked = match audience.asks.remove(&id) {
            Some(Ask::Open { sent_to, .. }) => Some(sent_to),
            _ => None,
        };
        audience.tell_activity();
        audience.deliver(&line, false, |connection, _| {
            asked
                .as_ref()
                .is_none_or(|sent_to| sent_to.contains(&connection))
        });
    }

    /// An extension notification, whose method starts with `_`.
    pub(crate) fn notify_ext(&self, method: &str, params: Value) {
        self.send(Notification {
            method: Arc::from(method),
            params: Some(params),
        });
    }

    /// Sends `update`, the `frame` of `subagent`, as
    /// [`Self::show_child`] does.
    pub(crate) fn child_update(
        &self,
        sid: &SessionId,
        subagent: &str,
        frame: ChildFrame,
        update: SessionUpdate,
        meta: Option<Meta>,
    ) {
        self.show_child(subagent, frame, session_notification(sid, update, meta));
    }

    /// Sends the extension notification `method`, the `frame` of
    /// `subagent`, as [`Self::show_child`] does.
    pub(crate) fn child_notice(
        &self,
        subagent: &str,
        frame: ChildFrame,
        method: &str,
        params: Value,
    ) {
        let notice = Notification {
            method: Arc::from(method),
            params: Some(params),
        };
        self.show_child(subagent, frame, notice);
    }

    /// Sends `message`, which shows `subagent` as it now stands, to every
    /// connection that knows it, an announcement to every connection, and
    /// keeps it for those that attach later, which storage would never show
    /// the subagent. A subagent's events name no session run, so it belongs
    /// to the latest one when it is announced.
    fn show_child(&self, subagent: &str, frame: ChildFrame, message: impl Serialize) {
        let Some(line) = self::frame(message) else {
            return;
        };
        let mut audience = locked(&self.0);
        let announced = matches!(frame, ChildFrame::Announced);
        audience.deliver(&line, false, |_, member| {
            announced || member.knows(subagent)
        });
        if !matches!(frame, ChildFrame::Progressed) {
            for member in audience.members.values_mut() {
                member.strangers.remove(subagent);
            }
        }
        let run = audience.run;
        if let Some(buffer) = audience.buffer.as_mut() {
            buffer.keep_child(subagent, frame, run, &line);
        }
    }

    /// Sends `update`, which shows what `subagent` does, to the connections
    /// that know the subagent. No session run holds it, so it is kept for
    /// no connection attaching later, whatever run the subagent's event
    /// came in.
    pub(crate) fn subagent_update(
        &self,
        subagent: &str,
        sid: &SessionId,
        update: SessionUpdate,
        meta: Option<Meta>,
    ) {
        self.send_of_run(sid, None, update, meta, |_, member| member.knows(subagent));
    }

    pub(crate) fn notify(&self, notification: AgentNotification) {
        self.send(Notification {
            method: Arc::from(notification.method()),
            params: Some(notification),
        });
    }

    /// Opens the turn `caller`'s prompt started, telling every other
    /// connection.
    pub(crate) fn turn_started(&self, sid: &SessionId, caller: &Caller, prompt_id: &str) {
        let Some(started) = frame(turn_notice(TURN_STARTED_METHOD, sid, prompt_id, None)) else {
            return;
        };
        let prompter = caller.connection;
        let mut audience = locked(&self.0);
        audience.deliver(&started, false, |id, _| id != prompter);
        audience.turn = Some(OpenTurn {
            prompter,
            session: sid.clone(),
            prompt_id: prompt_id.to_owned(),
            started,
        });
        audience.tell_activity();
    }

    /// Closes the open turn, telling every connection but the prompter's how
    /// its prompt was answered.
    pub(crate) fn turn_ended(&self, end: &Result<StopReason, AcpError>) {
        let mut audience = locked(&self.0);
        let Some(turn) = audience.turn.take() else {
            return;
        };
        audience.tell_activity();
        let outcome = match end {
            Ok(stop) => TurnOutcome::StopReason(*stop),
            Err(error) => TurnOutcome::Error(error),
        };
        let notice = turn_notice(
            TURN_ENDED_METHOD,
            &turn.session,
            &turn.prompt_id,
            Some(outcome),
        );
        if let Some(ended) = frame(notice) {
            audience.deliver(&ended, false, |id, _| id != turn.prompter);
        }
    }

    /// Asks every attached connection that renders `rendering`, and each
    /// that attaches before it is answered, each introduced first to the
    /// `subagent` asking it if it never was. The ask is registered and sent
    /// under both locks, pending first as a turn takes them, so no answer can
    /// race past it and no withdrawal can fall between the two. `None` when
    /// no connection attached renders it and still reads; a permission
    /// request waits for one instead, since every client renders those.
    pub(crate) fn ask(
        &self,
        pending: &PendingState,
        kind: AskKind,
        rendering: Rendering,
        request: AgentRequest,
        subagent: Option<&str>,
    ) -> Option<i64> {
        let id = next_request_id();
        let line = frame(Request {
            id: RequestId::Number(id),
            method: Arc::from(request.method()),
            params: Some(request),
        })?;
        let mut owed = locked(pending);
        let mut audience = locked(&self.0);
        let Audience {
            members,
            asks,
            buffer,
            ..
        } = &mut *audience;
        let children = buffer.as_ref().map(|buffer| &buffer.children);
        let sent_to: BTreeSet<ConnectionId> = members
            .iter_mut()
            .filter(|(_, member)| member.asks.renders(rendering))
            .filter_map(|(&id, member)| {
                member.introduce(subagent, children);
                member.queue.push(&line, false).then_some(id)
            })
            .collect();
        if sent_to.is_empty() && rendering != Rendering::Permission {
            return None;
        }
        asks.insert(
            id,
            Ask::Open {
                rendering,
                sent_to,
                request: line,
                subagent: subagent.map(str::to_owned),
            },
        );
        owed.asks.insert(id, kind);
        drop(owed);
        audience.tell_activity();
        Some(id)
    }

    /// Takes `by`'s answer to `id`, which only a connection asked and not cut
    /// off since can give. The first answer settles the request, and every
    /// other connection asked is told it is resolved.
    pub(crate) fn answer(&self, pending: &PendingState, id: i64, by: ConnectionId) -> Answer {
        let mut owed = locked(pending);
        let mut audience = locked(&self.0);
        let reads = audience
            .members
            .get(&by)
            .is_some_and(|member| !member.queue.cut_off());
        match audience.asks.get(&id) {
            Some(Ask::Answered) => return Answer::Late,
            Some(Ask::Open { sent_to, .. }) if reads && sent_to.contains(&by) => {}
            _ => return Answer::NotAsked,
        }
        let Some(kind) = owed.asks.remove(&id) else {
            return Answer::NotAsked;
        };
        drop(owed);
        if let Some(Ask::Open { sent_to, .. }) = audience.asks.insert(id, Ask::Answered)
            && let Some(notice) = frame(Notification {
                method: Arc::from(REQUEST_RESOLVED_METHOD),
                params: Some(RequestResolved { request_id: id }),
            })
        {
            audience.deliver(&notice, false, |connection, _| {
                connection != by && sent_to.contains(&connection)
            });
        }
        audience.tell_activity();
        Answer::First(kind)
    }

    /// Drops `id` once nothing waits on its answer, so a late one is refused
    /// and no connection that attaches later is asked it.
    pub(crate) fn forget(&self, pending: &PendingState, id: i64) {
        let mut owed = locked(pending);
        owed.asks.remove(&id);
        let mut audience = locked(&self.0);
        audience.asks.remove(&id);
        audience.tell_activity();
    }
}

/// Adds `member` and sends it every open request it renders, which it may
/// answer too, each subagent asking one introduced ahead of it.
fn admit(audience: &mut Audience, id: ConnectionId, mut member: Member) {
    member.strangers = audience.unkept_children();
    let children = audience.buffer.as_ref().map(|buffer| &buffer.children);
    for ask in audience.asks.values_mut() {
        if let Ask::Open {
            rendering,
            sent_to,
            request,
            subagent,
        } = ask
            && member.asks.renders(*rendering)
        {
            member.introduce(subagent.as_deref(), children);
            if member.queue.push(request, false) {
                sent_to.insert(id);
            }
        }
    }
    audience.members.insert(id, member);
}

fn frame(message: impl Serialize) -> Option<Line> {
    serde_json::to_string(&JsonRpcMessage::wrap(message))
        .map(Line::from)
        .inspect_err(|error| warn!(%error, "dropped an outbound message that does not serialize"))
        .ok()
}

fn turn_notice<'a>(
    method: &str,
    session_id: &'a SessionId,
    prompt_id: &'a str,
    outcome: Option<TurnOutcome<'a>>,
) -> Notification<TurnNotice<'a>> {
    Notification {
        method: Arc::from(method),
        params: Some(TurnNotice {
            session_id,
            prompt_id,
            outcome,
        }),
    }
}

fn session_notification(
    sid: &SessionId,
    update: SessionUpdate,
    meta: Option<Meta>,
) -> Notification<AgentNotification> {
    Notification {
        method: Arc::from(SESSION_UPDATE_METHOD),
        params: Some(AgentNotification::SessionNotification(
            SessionNotification::new(sid.clone(), update).meta(meta),
        )),
    }
}

fn replay_lines(sid: &SessionId, updates: Vec<SessionUpdate>) -> Vec<Line> {
    updates
        .into_iter()
        .filter_map(|update| frame(session_notification(sid, update, None)))
        .collect()
}

pub(crate) fn next_request_id() -> i64 {
    NEXT_OUTGOING_REQUEST_ID.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use agent_client_protocol_schema::v1::{
        ContentBlock, ContentChunk, RequestPermissionRequest, TextContent, ToolCallId,
        ToolCallUpdate, ToolCallUpdateFields,
    };
    use serde_json::json;
    use smol::future;
    use test_case::test_case;

    use super::child_states::{KEPT_CHILD_BYTES, KEPT_CHILDREN};
    use caudra_terminal_host::status::PaneState;

    use super::run_buffer::RUN_BUFFER_BYTES;
    use super::*;
    use crate::activity::{ActivityChange, SessionActivity};
    use crate::translate;

    const SESSION: &str = "session";
    const PROMPT_ID: &str = "prompt";
    const ENDED: &str = "ended-subagent";
    const WORKING: &str = "working-subagent";
    const CHILD_NOTICE: &str = "_child";
    const STEP: &str = "step";
    const PAD: &str = "pad";
    const ANNOUNCED: &str = "announced";
    const PROGRESSED: &str = "progressed";
    const FINISHED: &str = "finished";
    const SUBAGENT_FIELD: &str = "subagentId";
    const WORKING_SESSION: &str = "working-session";
    /// All [`WORKING`] does, as a connection that knows it is shown it.
    const WORKING_SHOWN: [&str; 4] = [ANNOUNCED, PROGRESSED, LIVE, FINISHED];
    /// Two subagents' frames in the order they are sent, the first ending.
    const CHILD_FRAMES: [(&str, ChildFrame); 5] = [
        (ENDED, ChildFrame::Announced),
        (WORKING, ChildFrame::Announced),
        (WORKING, ChildFrame::Progressed),
        (ENDED, ChildFrame::Ended),
        (WORKING, ChildFrame::Progressed),
    ];
    const CALL: &str = "call";
    const RUN: u64 = 7;
    const STORED: &str = "stored";
    const LIVE: &str = "live";
    const NEXT: &str = "next";
    const UPDATED_AT: &str = "2026-01-02T03:04:05Z";
    const STALLED_BUDGET: usize = 1024;
    /// A budget two loads are admitted under side by side.
    const LOADING_BUDGET: usize = LOAD_ADMITTED_BYTES;
    const PAST_THE_LOADING_BUDGET: usize = LOADING_BUDGET + 1;
    const SENT: usize = 100;
    const REPLAY_NEVER_CUTS: &str = "a replay alone does not cut a connection off";
    /// Chunks of a run that together just outgrow the run buffer.
    const OVERFLOWING_CHUNKS: usize = 2;
    const FORMS: AskCaps = AskCaps {
        form: true,
        url: false,
        questions_as_permission: false,
    };

    fn sid() -> SessionId {
        SessionId::from(SESSION.to_owned())
    }

    fn chunk(text: &str) -> SessionUpdate {
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(
            text,
        ))))
    }

    fn connection(asks: &AskCaps) -> (ConnectionId, Outbound, Receiver<Frame>) {
        let id = ConnectionId::next();
        let (outbound, frames) = Outbound::connection(id, usize::MAX);
        outbound.renders(asks);
        (id, outbound, frames.queue)
    }

    /// A session opened by a connection that renders only permissions, and
    /// what reaches that connection.
    fn opened() -> (ConnectionId, Outbound, Receiver<Frame>) {
        let (id, opener, frames) = connection(&AskCaps::default());
        (id, opener.session(), frames)
    }

    fn texts(frames: &Receiver<Frame>) -> Vec<String> {
        frames
            .drain()
            .map(|frame| {
                let message = frame.message();
                message["params"]["update"]["content"]["text"]
                    .as_str()
                    .expect("a text chunk")
                    .to_owned()
            })
            .collect()
    }

    fn asked(frames: &Receiver<Frame>) -> Vec<Value> {
        frames
            .drain()
            .map(|frame| frame.message())
            .filter(|message| message.get("method").is_some() && message.get("id").is_some())
            .map(|message| message["id"].clone())
            .collect()
    }

    fn request() -> AgentRequest {
        AgentRequest::RequestPermissionRequest(RequestPermissionRequest::new(
            sid(),
            ToolCallUpdate::new(
                ToolCallId::from(CALL.to_owned()),
                ToolCallUpdateFields::new(),
            ),
            Vec::new(),
        ))
    }

    /// The agent stored run `RUN` before its pump sent any of it, and a
    /// connection loaded in between: that connection reads the run from
    /// storage only, and the runs after it live.
    #[test]
    fn a_run_storage_held_at_load_is_not_streamed_again() {
        let (_, session, _) = opened();
        let saved = SavedRun::default();
        session.keep_runs(saved.clone());
        *saved.lock() = Some(RUN);
        let (_, late, frames) = connection(&AskCaps::default());

        session
            .attach(&late, &sid(), || Ok(vec![chunk(STORED)]))
            .unwrap();
        session.run_update(&sid(), Some(RUN), chunk(LIVE), None, None);
        session.run_update(&sid(), Some(RUN + 1), chunk(NEXT), None, None);

        assert_eq!(texts(&frames), [STORED, NEXT]);
    }

    /// A run that outgrows the buffer is left to storage: a connection that
    /// attaches before storage holds it reads none of it, kept or live, and
    /// every run after it.
    #[test]
    fn a_run_past_the_buffer_cap_is_left_to_storage() {
        let (_, session, _) = opened();
        session.keep_runs(SavedRun::default());
        let large = "x".repeat(RUN_BUFFER_BYTES / OVERFLOWING_CHUNKS);
        for _ in 0..OVERFLOWING_CHUNKS {
            session.run_update(&sid(), Some(RUN), chunk(&large), None, None);
        }
        let (_, late, frames) = connection(&AskCaps::default());

        session.attach(&late, &sid(), || Ok(Vec::new())).unwrap();
        session.run_update(&sid(), Some(RUN), chunk(LIVE), None, None);
        session.run_update(&sid(), Some(RUN + 1), chunk(NEXT), None, None);

        assert_eq!(texts(&frames), [NEXT]);
    }

    /// Once storage holds a run, the session keeps none of its updates,
    /// including any its pump sends after, though no connection attached.
    #[test]
    fn a_run_storage_holds_is_kept_no_more() {
        let (_, session, _) = opened();
        let saved = SavedRun::default();
        session.keep_runs(saved.clone());
        session.run_update(&sid(), Some(RUN), chunk(LIVE), None, None);

        saved.record(RUN, || Ok::<(), ()>(())).unwrap();
        session.run_update(&sid(), Some(RUN), chunk(LIVE), None, None);

        let audience = locked(&session.0);
        assert!(audience.buffer.as_ref().unwrap().entries.is_empty());
    }

    /// When storage holds the run [`CHILD_FRAMES`] are sent in.
    #[derive(Clone, Copy, PartialEq)]
    enum Stored {
        Never,
        AfterTheEnd,
        /// After the end, before storage tells the session it does.
        AfterTheEndUntold,
        /// Before the end, which the next run already started ahead of.
        BeforeTheEnd,
    }

    /// A connection attaching is shown each subagent still working, and each
    /// that ended while storage did not hold the run that announced it, each
    /// by the frames [`CHILD_FRAMES`] sent of it, its latest progress alone,
    /// the ends last.
    #[test_case(Stored::Never, true => vec![0, 1, 4, 3] ; "ended_in_the_live_run_on_load")]
    #[test_case(Stored::Never, false => vec![0, 1, 4, 3] ; "ended_in_the_live_run_on_resume")]
    #[test_case(Stored::AfterTheEnd, true => vec![1, 4] ; "ended_in_a_stored_run_on_load")]
    #[test_case(Stored::AfterTheEnd, false => vec![1, 4] ; "ended_in_a_stored_run_on_resume")]
    #[test_case(Stored::AfterTheEndUntold, true => vec![1, 4] ; "ended_in_a_run_just_stored_on_load")]
    #[test_case(Stored::AfterTheEndUntold, false => vec![1, 4] ; "ended_in_a_run_just_stored_on_resume")]
    #[test_case(Stored::BeforeTheEnd, true => vec![1, 4] ; "ended_once_its_run_was_stored_on_load")]
    #[test_case(Stored::BeforeTheEnd, false => vec![1, 4] ; "ended_once_its_run_was_stored_on_resume")]
    fn an_attaching_connection_is_shown_the_subagents_as_they_stand(
        stored: Stored,
        load: bool,
    ) -> Vec<u64> {
        let (_, session, _) = opened();
        let saved = SavedRun::default();
        session.keep_runs(saved.clone());
        session.run_update(&sid(), Some(RUN), chunk(LIVE), None, None);
        for (step, (subagent, frame)) in CHILD_FRAMES.into_iter().enumerate() {
            if stored == Stored::BeforeTheEnd && matches!(frame, ChildFrame::Ended) {
                saved.record(RUN, || Ok::<(), ()>(())).unwrap();
                session.run_update(&sid(), Some(RUN + 1), chunk(NEXT), None, None);
            }
            session.child_notice(subagent, frame, CHILD_NOTICE, json!({ STEP: step }));
        }
        match stored {
            Stored::AfterTheEnd => saved.record(RUN, || Ok::<(), ()>(())).unwrap(),
            Stored::AfterTheEndUntold => *saved.lock() = Some(RUN),
            Stored::Never | Stored::BeforeTheEnd => {}
        }
        let (_, late, frames) = connection(&AskCaps::default());

        if load {
            session.attach(&late, &sid(), || Ok(Vec::new())).unwrap();
        } else {
            session.join(&late);
        }

        frames
            .drain()
            .filter_map(|frame| frame.message()["params"][STEP].as_u64())
            .collect()
    }

    /// The step or the text of each frame `frames` holds.
    fn steps_and_texts(frames: &Receiver<Frame>) -> Vec<String> {
        frames
            .drain()
            .map(|frame| {
                let message = frame.message();
                let params = &message["params"];
                let shown = params[STEP].as_str();
                let text = params["update"]["content"]["text"].as_str();
                shown.or(text).expect("a step or a text").to_owned()
            })
            .collect()
    }

    /// The step of each frame `frames` holds that shows a subagent.
    fn steps(frames: &Receiver<Frame>) -> Vec<String> {
        frames
            .drain()
            .filter_map(|frame| frame.message()["params"][STEP].as_str().map(str::to_owned))
            .collect()
    }

    /// A connection loading mid-run is introduced to a subagent before what
    /// the run did, and told how it ended after.
    #[test]
    fn an_attaching_connection_is_shown_a_subagent_around_its_work() {
        let (_, session, _) = opened();
        session.keep_runs(SavedRun::default());
        session.run_update(&sid(), Some(RUN), chunk(CALL), None, None);
        let announced = json!({ STEP: ANNOUNCED });
        session.child_notice(ENDED, ChildFrame::Announced, CHILD_NOTICE, announced);
        session.run_update(&sid(), Some(RUN), chunk(LIVE), None, None);
        let ended = json!({ STEP: ENDED });
        session.child_notice(ENDED, ChildFrame::Ended, CHILD_NOTICE, ended);
        let (_, late, frames) = connection(&AskCaps::default());

        session.attach(&late, &sid(), || Ok(Vec::new())).unwrap();

        assert_eq!(steps_and_texts(&frames), [ANNOUNCED, CALL, LIVE, ENDED]);
    }

    /// What fills what a session keeps of its subagents.
    #[derive(Clone, Copy, PartialEq)]
    enum Filler {
        Ended,
        Working,
    }

    /// The bytes of the line `child_notice` sends with `params`.
    fn notice_bytes(params: &Value) -> usize {
        let notice = Notification {
            method: Arc::from(CHILD_NOTICE),
            params: Some(params.clone()),
        };
        frame(notice).map_or(0, |line| line.len())
    }

    /// Fills what `session` keeps of its subagents to the brim, in number
    /// or, when `bytes`, in bytes, with subagents `filler` says how far
    /// they got.
    fn fill(session: &Outbound, filler: Filler, bytes: bool) {
        let children = if bytes { 1 } else { KEPT_CHILDREN };
        let last = match filler {
            Filler::Ended => ChildFrame::Ended,
            Filler::Working => ChildFrame::Progressed,
        };
        for child in 0..children {
            let subagent = child.to_string();
            let announced = json!({ SUBAGENT_FIELD: subagent });
            let mut padded = json!({ SUBAGENT_FIELD: subagent, PAD: "" });
            if bytes {
                let room = KEPT_CHILD_BYTES - notice_bytes(&announced) - notice_bytes(&padded);
                padded[PAD] = json!("x".repeat(room));
            }
            session.child_notice(&subagent, ChildFrame::Announced, CHILD_NOTICE, announced);
            session.child_notice(&subagent, last, CHILD_NOTICE, padded);
        }
    }

    /// A subagent's progress that would pass the bytes a session keeps is
    /// sent to the connections attached, but a connection attaching later
    /// is shown the progress before it.
    #[test]
    fn a_progress_past_the_bytes_a_session_keeps_leaves_the_one_before_it() {
        let (_, session, early) = opened();
        session.keep_runs(SavedRun::default());
        show_working(&session, ChildFrame::Announced, ANNOUNCED);
        show_working(&session, ChildFrame::Progressed, PROGRESSED);
        let past =
            json!({ SUBAGENT_FIELD: WORKING, STEP: LIVE, PAD: "x".repeat(KEPT_CHILD_BYTES) });
        session.child_notice(WORKING, ChildFrame::Progressed, CHILD_NOTICE, past);
        let (_, late, frames) = connection(&AskCaps::default());

        session.join(&late);

        assert_eq!(naming_working(&early), [ANNOUNCED, PROGRESSED, LIVE]);
        assert_eq!(naming_working(&frames), [ANNOUNCED, PROGRESSED]);
    }

    /// A subagent's frame refused past the bytes a session keeps makes no
    /// room: a connection attaching later is still shown how a subagent
    /// that ended did.
    #[test_case(ChildFrame::Announced ; "announcement")]
    #[test_case(ChildFrame::Progressed ; "progress")]
    fn a_refused_frame_drops_no_subagent_that_ended(refused: ChildFrame) {
        let (_, session, _) = opened();
        session.keep_runs(SavedRun::default());
        session.run_update(&sid(), Some(RUN), chunk(CALL), None, None);
        for (frame, step) in [
            (ChildFrame::Announced, ANNOUNCED),
            (ChildFrame::Ended, FINISHED),
        ] {
            let params = json!({ SUBAGENT_FIELD: ENDED, STEP: step });
            session.child_notice(ENDED, frame, CHILD_NOTICE, params);
        }
        show_working(&session, ChildFrame::Announced, ANNOUNCED);
        let past =
            json!({ SUBAGENT_FIELD: WORKING, STEP: LIVE, PAD: "x".repeat(KEPT_CHILD_BYTES) });
        session.child_notice(WORKING, refused, CHILD_NOTICE, past);
        let (_, late, frames) = connection(&AskCaps::default());

        session.join(&late);

        let ended: Vec<String> = frames
            .drain()
            .filter_map(|frame| {
                let params = frame.message()["params"].take();
                (params[SUBAGENT_FIELD] == ENDED)
                    .then(|| params[STEP].as_str().map(str::to_owned))
                    .flatten()
            })
            .collect();
        assert_eq!(ended, [ANNOUNCED, FINISHED]);
    }

    fn show_working(session: &Outbound, frame: ChildFrame, step: &str) {
        let params = json!({ SUBAGENT_FIELD: WORKING, STEP: step });
        session.child_notice(WORKING, frame, CHILD_NOTICE, params);
    }

    fn working_session() -> SessionId {
        SessionId::from(WORKING_SESSION.to_owned())
    }

    /// The step or the text of each frame `frames` holds that names
    /// [`WORKING`].
    fn naming_working(frames: &Receiver<Frame>) -> Vec<String> {
        frames
            .drain()
            .filter_map(|frame| {
                let params = frame.message()["params"].take();
                if params[SUBAGENT_FIELD] == WORKING {
                    return params[STEP].as_str().map(str::to_owned);
                }
                (params["sessionId"] == WORKING_SESSION)
                    .then(|| {
                        params["update"]["content"]["text"]
                            .as_str()
                            .map(str::to_owned)
                    })
                    .flatten()
            })
            .collect()
    }

    /// Subagents past what a session keeps, in number or in bytes, make
    /// room by dropping the oldest that ended, never one still working: a
    /// connection attaching late is introduced to a working subagent, then
    /// shown what it does, then how it ended. A subagent announced while
    /// those still working fill it is not kept, so a connection attaching
    /// later is shown nothing of it; those attached when it was announced
    /// are shown all of it.
    #[test_case(Filler::Ended, false, true => WORKING_SHOWN ; "ended_past_the_count_on_load")]
    #[test_case(Filler::Ended, false, false => WORKING_SHOWN ; "ended_past_the_count_on_resume")]
    #[test_case(Filler::Ended, true, true => WORKING_SHOWN ; "ended_past_the_bytes_on_load")]
    #[test_case(Filler::Ended, true, false => WORKING_SHOWN ; "ended_past_the_bytes_on_resume")]
    #[test_case(Filler::Working, false, true => Vec::<String>::new() ; "working_past_the_count_on_load")]
    #[test_case(Filler::Working, false, false => Vec::<String>::new() ; "working_past_the_count_on_resume")]
    #[test_case(Filler::Working, true, true => Vec::<String>::new() ; "working_past_the_bytes_on_load")]
    #[test_case(Filler::Working, true, false => Vec::<String>::new() ; "working_past_the_bytes_on_resume")]
    fn a_late_connection_sees_all_of_a_working_subagent_or_none(
        filler: Filler,
        bytes: bool,
        load: bool,
    ) -> Vec<String> {
        let (_, session, early) = opened();
        session.keep_runs(SavedRun::default());
        session.run_update(&sid(), Some(RUN), chunk(CALL), None, None);
        if filler == Filler::Ended {
            show_working(&session, ChildFrame::Announced, ANNOUNCED);
        }
        fill(&session, filler, bytes);
        if filler == Filler::Working {
            show_working(&session, ChildFrame::Announced, ANNOUNCED);
        }
        show_working(&session, ChildFrame::Progressed, PROGRESSED);
        let (_, late, frames) = connection(&AskCaps::default());

        if load {
            session.attach(&late, &sid(), || Ok(Vec::new())).unwrap();
        } else {
            session.join(&late);
        }
        session.subagent_update(WORKING, &working_session(), chunk(LIVE), None);
        show_working(&session, ChildFrame::Ended, FINISHED);

        assert_eq!(naming_working(&early), WORKING_SHOWN);
        naming_working(&frames)
    }

    /// Past what a session keeps, the subagents that ended first make room
    /// first.
    #[test]
    fn the_subagents_that_ended_first_make_room_first() {
        let (_, session, _) = opened();
        session.keep_runs(SavedRun::default());
        session.run_update(&sid(), Some(RUN), chunk(CALL), None, None);
        fill(&session, Filler::Ended, false);
        show_working(&session, ChildFrame::Announced, ANNOUNCED);
        let (_, late, frames) = connection(&AskCaps::default());

        session.join(&late);

        let mut shown = HashSet::new();
        let introduced: Vec<String> = frames
            .drain()
            .filter_map(|frame| {
                frame.message()["params"][SUBAGENT_FIELD]
                    .as_str()
                    .map(str::to_owned)
            })
            .filter(|subagent| shown.insert(subagent.clone()))
            .collect();
        let kept: Vec<String> = (1..KEPT_CHILDREN)
            .map(|child| child.to_string())
            .chain([WORKING.to_owned()])
            .collect();
        assert_eq!(introduced, kept);
    }

    /// A connection that loads again once a subagent was announced past
    /// what the session keeps is shown nothing more of it, as one attaching
    /// then is, since the conversation it loads again does not show it.
    #[test]
    fn a_connection_loading_again_past_what_a_session_keeps_is_shown_no_more_of_it() {
        let (_, session, _) = opened();
        session.keep_runs(SavedRun::default());
        let (_, early, frames) = connection(&AskCaps::default());
        session.join(&early);
        fill(&session, Filler::Working, false);
        show_working(&session, ChildFrame::Announced, ANNOUNCED);
        let introduced = naming_working(&frames);

        session.attach(&early, &sid(), || Ok(Vec::new())).unwrap();
        session.subagent_update(WORKING, &working_session(), chunk(LIVE), None);
        show_working(&session, ChildFrame::Ended, FINISHED);

        assert_eq!(introduced, [ANNOUNCED]);
        assert_eq!(naming_working(&frames), Vec::<String>::new());
    }

    /// A subagent announced again starts afresh: a connection shown nothing
    /// of it is introduced to it, and once there is room again, so is one
    /// attaching later.
    #[test]
    fn a_subagent_announced_again_is_introduced_to_every_connection() {
        let (_, session, _) = opened();
        session.keep_runs(SavedRun::default());
        fill(&session, Filler::Working, false);
        show_working(&session, ChildFrame::Announced, ANNOUNCED);
        let (_, stranger, stranger_frames) = connection(&AskCaps::default());
        session.join(&stranger);
        for child in 0..KEPT_CHILDREN {
            let subagent = child.to_string();
            session.child_notice(&subagent, ChildFrame::Ended, CHILD_NOTICE, json!({}));
        }

        show_working(&session, ChildFrame::Announced, ANNOUNCED);
        let (_, late, late_frames) = connection(&AskCaps::default());
        session.join(&late);
        session.subagent_update(WORKING, &working_session(), chunk(LIVE), None);
        show_working(&session, ChildFrame::Ended, FINISHED);

        let shown = [ANNOUNCED, LIVE, FINISHED];
        assert_eq!(naming_working(&stranger_frames), shown);
        assert_eq!(naming_working(&late_frames), shown);
    }

    /// Subagents ending once storage holds the run that announced them are
    /// dropped as they end, so their ends never crowd out one of the next
    /// run still working.
    #[test]
    fn ends_of_a_stored_run_never_crowd_out_a_working_subagent() {
        let (_, session, _) = opened();
        let saved = SavedRun::default();
        session.keep_runs(saved.clone());
        session.run_update(&sid(), Some(RUN), chunk(CALL), None, None);
        let ending = [ENDED, LIVE];
        for subagent in ending {
            let params = json!({ STEP: subagent });
            session.child_notice(subagent, ChildFrame::Announced, CHILD_NOTICE, params);
        }
        saved.record(RUN, || Ok::<(), ()>(())).unwrap();
        session.run_update(&sid(), Some(RUN + 1), chunk(CALL), None, None);
        let working = json!({ STEP: WORKING });
        session.child_notice(WORKING, ChildFrame::Announced, CHILD_NOTICE, working);
        let pad = "x".repeat(KEPT_CHILD_BYTES / ending.len());
        for subagent in ending {
            let params = json!({ STEP: subagent, PAD: pad });
            session.child_notice(subagent, ChildFrame::Ended, CHILD_NOTICE, params);
        }
        let (_, late, frames) = connection(&AskCaps::default());

        session.join(&late);

        assert_eq!(steps(&frames), [WORKING]);
    }

    /// A connection attaching is told the session's latest name with the
    /// time an earlier update told, and nothing of the prompt that renamed
    /// it.
    #[test]
    fn an_attaching_connection_is_told_the_latest_name_and_its_known_time() {
        let (_, session, _) = opened();
        session.keep_runs(SavedRun::default());
        let stored = translate::session_info(STORED.into(), Some(UPDATED_AT.into()));
        session.session_info(&sid(), stored, None);
        let prompt_meta = Meta::from_iter([(STEP.to_owned(), json!(RUN))]);
        let renamed = translate::session_info(LIVE.into(), None);
        session.session_info(&sid(), renamed, Some(prompt_meta));
        let (_, late, frames) = connection(&AskCaps::default());

        session.join(&late);

        let told: Vec<Value> = frames
            .drain()
            .map(|frame| frame.message()["params"].clone())
            .collect();
        let update = json!({
            "sessionUpdate": "session_info_update",
            "title": LIVE,
            "updatedAt": UPDATED_AT,
        });
        assert_eq!(told, [json!({"sessionId": SESSION, "update": update})]);
    }

    fn watched(session: &Outbound) -> Arc<Mutex<Vec<SessionActivity>>> {
        let told = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&told);
        session.report_activity(
            &sid(),
            Arc::new(move |change| {
                if let ActivityChange::Doing(activity) = change {
                    locked(&sink).push(activity);
                }
            }),
        );
        told
    }

    fn states(told: &Mutex<Vec<SessionActivity>>) -> Vec<PaneState> {
        locked(told).iter().map(|activity| activity.state).collect()
    }

    fn prompted(connection: ConnectionId) -> Caller {
        Caller {
            connection,
            request: RequestId::Number(1),
        }
    }

    #[test]
    fn a_turn_and_its_permission_request_are_told_as_they_change() {
        let (opener, session, _frames) = opened();
        let told = watched(&session);
        let pending = PendingState::default();

        session.turn_started(&sid(), &prompted(opener), PROMPT_ID);
        session.session_update(&sid(), chunk(LIVE));
        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                request(),
                None,
            )
            .unwrap();
        assert!(matches!(
            session.answer(&pending, id, opener),
            Answer::First(_)
        ));
        session.turn_ended(&Ok(StopReason::EndTurn));

        assert_eq!(
            states(&told),
            [
                PaneState::Idle,
                PaneState::Working,
                PaneState::Blocked(Some(BlockKind::Permission)),
                PaneState::Working,
                PaneState::Idle,
            ]
        );
        assert!(
            locked(&told)
                .iter()
                .all(|activity| activity.session == SESSION)
        );
    }

    #[test]
    fn a_question_blocks_until_it_is_withdrawn() {
        let (_, opener, _frames) = connection(&FORMS);
        let session = opener.session();
        let told = watched(&session);
        let pending = PendingState::default();

        let id = session
            .ask(
                &pending,
                AskKind::Elicitation,
                Rendering::Form,
                request(),
                None,
            )
            .unwrap();
        session.forget(&pending, id);

        assert_eq!(
            states(&told),
            [
                PaneState::Idle,
                PaneState::Blocked(Some(BlockKind::Question)),
                PaneState::Idle,
            ]
        );
    }

    #[test]
    fn subagents_are_told_as_they_start_and_end() {
        let (_, session, _frames) = opened();
        let told = watched(&session);

        session.subagent_started(WORKING, WORKING_SESSION);
        session.subagent_started(WORKING, WORKING_SESSION);
        session.subagent_ended(ENDED);
        session.subagent_ended(WORKING);

        let subagents: Vec<Vec<String>> = locked(&told)
            .iter()
            .map(|activity| {
                activity
                    .subagents
                    .iter()
                    .map(|subagent| format!("{}:{}", subagent.id, subagent.name))
                    .collect()
            })
            .collect();
        assert_eq!(
            subagents,
            [
                Vec::new(),
                vec![format!("{WORKING}:{WORKING_SESSION}")],
                Vec::new()
            ]
        );
    }

    /// A connection cut off at its budget is asked nothing more: a question
    /// only it renders is not asked at all.
    #[test]
    fn a_question_only_a_cut_off_connection_renders_is_not_asked() {
        let (_, session, _) = opened();
        let (cut, _cut_frames) = Outbound::connection(ConnectionId::next(), STALLED_BUDGET);
        cut.renders(&FORMS);
        session.join(&cut);
        session.session_update(&sid(), chunk(&LIVE.repeat(STALLED_BUDGET)));

        let asked = session.ask(
            &PendingState::default(),
            AskKind::Elicitation,
            Rendering::Form,
            request(),
            None,
        );

        assert!(asked.is_none());
    }

    /// A connection cut off after it was asked can no longer answer, since
    /// it is sent nothing more, while one still reading can.
    #[test]
    fn an_answer_from_a_connection_cut_off_since_its_ask_is_refused() {
        let (opener, session, _) = opened();
        let cut_id = ConnectionId::next();
        let (cut, _cut_frames) = Outbound::connection(cut_id, STALLED_BUDGET);
        session.join(&cut);
        let pending = PendingState::default();
        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                request(),
                None,
            )
            .unwrap();

        session.session_update(&sid(), chunk(&LIVE.repeat(STALLED_BUDGET)));

        assert!(matches!(
            session.answer(&pending, id, cut_id),
            Answer::NotAsked
        ));
        assert!(matches!(
            session.answer(&pending, id, opener),
            Answer::First(AskKind::ResolvedPermission)
        ));
    }

    /// A connection that stops reading holds no more than its budget and is
    /// cut off, while the others attached keep getting everything.
    #[test]
    fn a_connection_past_its_budget_is_cut_off_while_the_others_stream() {
        let (_, session, read) = opened();
        let (stalled, stalled_frames) = Outbound::connection(ConnectionId::next(), STALLED_BUDGET);
        session.join(&stalled);

        for _ in 0..SENT {
            session.session_update(&sid(), chunk(LIVE));
        }

        assert_eq!(read.len(), SENT);
        assert!(stalled_frames.queued() <= STALLED_BUDGET);
        assert!(stalled_frames.queue.len() < SENT);
        assert!(future::block_on(future::poll_once(stalled_frames.cut())).is_some());
    }

    /// Replays a stored conversation larger than [`STALLED_BUDGET`].
    fn replay_past_the_budget(session: &Outbound, connection: &Outbound) {
        let stored = STORED.repeat(STALLED_BUDGET);
        session
            .attach(connection, &sid(), || Ok(vec![chunk(&stored)]))
            .unwrap();
    }

    /// A replay larger than the budget is queued whole, and a client that
    /// stalls on it is cut off once it is sent more than its budget on top.
    #[test]
    fn a_replay_past_the_budget_is_queued_and_a_stall_after_it_is_cut_off() {
        let (_, session, _) = opened();
        let (stalled, stalled_frames) = Outbound::connection(ConnectionId::next(), STALLED_BUDGET);

        replay_past_the_budget(&session, &stalled);
        let replayed = stalled_frames.queued();
        let cut_on_replay = future::block_on(future::poll_once(stalled_frames.cut())).is_some();
        for _ in 0..SENT {
            session.session_update(&sid(), chunk(LIVE));
        }

        assert!(replayed > STALLED_BUDGET);
        assert!(!cut_on_replay, "{REPLAY_NEVER_CUTS}");
        assert!(stalled_frames.queued() <= STALLED_BUDGET + replayed);
        assert!(future::block_on(future::poll_once(stalled_frames.cut())).is_some());
    }

    /// One connection loading two conversations past its budget at once is
    /// sent both whole, since it asked for both.
    #[test]
    fn two_replays_past_the_budget_on_one_connection_are_both_queued() {
        let (_, first, _) = opened();
        let (_, second, _) = opened();
        let (loader, frames) = Outbound::connection(ConnectionId::next(), STALLED_BUDGET);

        replay_past_the_budget(&first, &loader);
        replay_past_the_budget(&second, &loader);

        assert!(
            future::block_on(future::poll_once(frames.cut())).is_none(),
            "{REPLAY_NEVER_CUTS}"
        );
        assert_eq!(texts(&frames.queue), vec![STORED.repeat(STALLED_BUDGET); 2]);
    }

    /// A connection whose budget is unbounded, as stdio's, admits every load
    /// and counts every conversation, past all it can count.
    #[test]
    fn an_unbounded_connection_admits_loads_past_all_it_can_count() {
        let (unbounded, _frames) = Outbound::channel();

        let whole = unbounded.reserve_load().unwrap().recount(usize::MAX);
        let next = unbounded
            .reserve_load()
            .and_then(|next| next.recount(usize::MAX));

        assert!(whole.is_some() && next.is_some());
    }

    /// A load counts against its connection's budget from its admission:
    /// as a share of it until its conversation is read, then as that
    /// conversation, then as what it sends until the client reads it. The
    /// shares of loads admitted side by side refuse one more before it
    /// reads anything, one whose conversation would pass the budget is
    /// refused, and no load is admitted while the connection is behind; a
    /// load refused or given up counts no more.
    #[test]
    fn a_load_counts_from_its_admission_until_its_client_reads_it_or_it_is_given_up() {
        let (loader, frames) = Outbound::connection(ConnectionId::next(), LOADING_BUDGET);

        let first = loader.reserve_load().unwrap();
        let second = loader.reserve_load().unwrap();
        let admitted_side_by_side = frames.queued();
        let refused_past_their_shares = loader.reserve_load().is_none();
        let first = first.recount(PAST_THE_LOADING_BUDGET).unwrap();
        let second_refused = second.recount(PAST_THE_LOADING_BUDGET).is_none();
        let counted_once_read = frames.queued();
        let admitted_while_behind = loader.reserve_load().is_some();
        drop(first);
        let given_up = frames.queued();
        let mut sent = loader.reserve_load().unwrap();
        sent.hold(&sid(), vec![chunk(STORED)]);
        let held = frames.queued();
        sent.send();
        let unread = frames.queued();
        let read = frames
            .queue
            .drain()
            .map(|frame| match frame {
                Frame::Replay(line) => line.len(),
                Frame::Line { .. } | Frame::End => 0,
            })
            .sum();
        frames.wrote(&Written {
            replay: read,
            ..Written::default()
        });

        assert_eq!(admitted_side_by_side, 2 * LOAD_ADMITTED_BYTES);
        assert!(refused_past_their_shares);
        assert!(second_refused, "the second is past the first");
        assert_eq!(counted_once_read, PAST_THE_LOADING_BUDGET);
        assert!(!admitted_while_behind);
        assert_eq!(given_up, 0);
        assert_eq!([held, unread], [read, read]);
        assert_eq!(frames.queued(), 0);
    }

    /// A question its asker stopped waiting on is forgotten: no connection
    /// that attaches after is asked it, and an answer to it is refused.
    #[test]
    fn a_forgotten_ask_reaches_no_connection_attaching_after() {
        let (opener, session, _) = opened();
        let pending = PendingState::default();
        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                request(),
                None,
            )
            .unwrap();

        session.forget(&pending, id);
        let (_, late, frames) = connection(&AskCaps::default());
        session.join(&late);

        assert!(frames.is_empty());
        assert!(matches!(
            session.answer(&pending, id, opener),
            Answer::NotAsked
        ));
    }

    /// Only a connection asked may answer: another's guess at the id is
    /// refused and leaves the question open for the one asked.
    #[test]
    fn an_answer_from_a_connection_never_asked_is_refused() {
        let (opener, session, _) = opened();
        let (stranger, _, _) = connection(&FORMS);
        let pending = PendingState::default();
        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                request(),
                None,
            )
            .unwrap();

        assert!(matches!(
            session.answer(&pending, id, stranger),
            Answer::NotAsked
        ));
        assert!(matches!(
            session.answer(&pending, id, opener),
            Answer::First(AskKind::ResolvedPermission)
        ));
    }

    /// A question goes only to the connections that render it, on asking
    /// and on attaching; with none attached that does, it is not asked.
    #[test]
    fn a_question_reaches_only_the_connections_that_render_it() {
        let (_, session, opener_frames) = opened();
        let pending = PendingState::default();
        assert!(
            session
                .ask(
                    &pending,
                    AskKind::Elicitation,
                    Rendering::Form,
                    request(),
                    None
                )
                .is_none()
        );
        let (_, capable, capable_frames) = connection(&FORMS);
        session.join(&capable);

        let id = session
            .ask(
                &pending,
                AskKind::Elicitation,
                Rendering::Form,
                request(),
                None,
            )
            .unwrap();
        let (_, unable, unable_frames) = connection(&AskCaps::default());
        let (_, also_capable, also_capable_frames) = connection(&FORMS);
        session.join(&unable);
        session.join(&also_capable);

        assert!(asked(&opener_frames).is_empty());
        assert!(asked(&unable_frames).is_empty());
        assert_eq!(asked(&capable_frames), [Value::from(id)]);
        assert_eq!(asked(&also_capable_frames), [Value::from(id)]);
    }
}
