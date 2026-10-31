//! Follows the sessions terminals hold for the connections that read them.
//! Each followed session has one follower, which every connection reading
//! it shares: it shows what the terminal streams as the updates a live
//! session sends, then what storage holds in their place, past what each
//! connection was sent. Nothing here reaches a terminal.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use agent_client_protocol_schema::v1::{
    Error as AcpError, Meta, SessionId, SessionInfoUpdate, SessionUpdate, StopReason,
    ToolCallStatus,
};
use caudra_agent::follow::{
    Epoch, FollowEvent, FollowHub, InFlight, LEASE_RECHECK, StreamEvent, Subscription, Told,
};
use caudra_agent::peers::RELEASE_SUPPORTED;
use caudra_agent::tools::ToolRegistry;
use caudra_providers::ContentBlock as MsgBlock;
use caudra_storage::id::{CaudraId, SessionRef};
use caudra_storage::media::MediaStore;
use caudra_storage::sessions::{SessionDatabase, session_holder};
use caudra_storage::{StateDir, paths};
use flume::{Receiver, Sender, WeakSender};
use serde_json::{Value, json};
use smol::future;
use tracing::debug;

use crate::dispatch::ext_response;
use crate::errors::still_replaying;
use crate::locked;
use crate::outbound::{
    Caller, ConnectionId, Outbound, ReservedReplay, TURN_ENDED_METHOD, TURN_STARTED_METHOD,
};
use crate::restore::{StoredView, read_view, size_stored};
use crate::server::Incoming;
use crate::translate::{
    META_NAMESPACE, MessageCursor, message_spans, replay_history, replay_history_from, tool_output,
    tool_status, user_text,
};

pub(crate) const MAX_FOLLOWS_PER_CONNECTION: usize = 16;
/// Under `_meta.caudra` of the first stored update past a connection's
/// baseline: the messages whose streamed text it and the updates after it
/// replace, which the browser clears first.
pub(crate) const META_RETIRE: &str = "retire";
/// Under `_meta.caudra` of the first update of a full replay: what the
/// browser shows of the session goes first.
pub(crate) const META_RESET: &str = "reset";
/// Under `_meta.caudra` beside a retire or a reset: the one mark it is, which
/// the browser acts on once however many updates carry it.
pub(crate) const META_MARK_ID: &str = "markId";
/// The validated holder's pid, or null after its lease is released.
pub(crate) const META_HOLDER: &str = "holder";
/// What only the first of the chunks one update splits into carries.
pub(crate) const ONCE_FIELDS: [&str; 4] = [META_RETIRE, META_RESET, META_MARK_ID, META_HOLDER];
pub(crate) const TOO_MANY_FOLLOWS: &str = "this connection follows too many sessions; close one";
const NOT_FOLLOWING: &str = "this host follows no terminal";
/// Far more calls than one turn runs before storage holds their results; a
/// terminal that names more shows them without their tool or status.
const MAX_LIVE_CALLS: usize = 256;
/// How often storage and the leases of followed sessions are looked at.
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const REPLAY_RETRY_MAX: Duration = Duration::from_secs(10);
const WATCH_THREAD: &str = "caudra-acp-follow";
const SESSION_ID_FIELD: &str = "sessionId";
const PROMPT_ID_FIELD: &str = "promptId";
const STOP_REASON_FIELD: &str = "stopReason";
const ERROR_FIELD: &str = "error";
const MESSAGE_FIELD: &str = "message";

/// A connection's read of a held session, which the follower answers once
/// it sent the replay.
pub(crate) struct Join {
    pub(crate) caller: Caller,
    pub(crate) outbound: Outbound,
    pub(crate) reserved: ReservedReplay,
    pub(crate) cwd: PathBuf,
}

enum Command {
    /// A join, with the ticket that names it.
    Join(Box<Join>, u64),
    Leave(ConnectionId),
}

/// A join whose read failed, which leaves its connection's place free.
struct FailedJoin {
    session: CaudraId,
    connection: ConnectionId,
    ticket: u64,
}

/// The followers by session, and the connections each one serves, each
/// with the ticket of its latest join. A follower ends once its last
/// connection left, or its only join failed.
pub(crate) struct Following {
    hub: Option<Arc<FollowHub>>,
    watch: StorageWatch,
    followers: HashMap<CaudraId, Sender<Command>>,
    members: HashMap<CaudraId, HashMap<ConnectionId, u64>>,
    next_ticket: u64,
    failed: Sender<FailedJoin>,
    failures: Receiver<FailedJoin>,
    events: WeakSender<Incoming>,
}

impl Following {
    pub(crate) fn new(
        hub: Option<Arc<FollowHub>>,
        storage: StateDir,
        events: WeakSender<Incoming>,
    ) -> Self {
        let (failed, failures) = flume::unbounded();
        Self {
            hub,
            watch: StorageWatch::new(storage),
            followers: HashMap::new(),
            members: HashMap::new(),
            next_ticket: 0,
            failed,
            failures,
            events,
        }
    }

    /// Whether this host follows what terminals stream.
    pub(crate) fn follows(&self) -> bool {
        self.hub.is_some()
    }

    /// Has the follower of `session` replay it to the connection `join`
    /// names, then show it every change. When the connection or the server
    /// follows as many sessions as it may, hands `join` back with why.
    pub(crate) fn join(
        &mut self,
        session: SessionRef,
        join: Box<Join>,
        tools: &Arc<ToolRegistry>,
    ) -> Result<(), (Box<Join>, String)> {
        self.forget_failed();
        let id = session.id();
        let connection = join.caller.connection;
        let follows = self
            .members
            .values()
            .filter(|members| members.contains_key(&connection))
            .count();
        let member = self
            .members
            .get(&id)
            .is_some_and(|members| members.contains_key(&connection));
        if !member && follows >= MAX_FOLLOWS_PER_CONNECTION {
            return Err((join, TOO_MANY_FOLLOWS.to_owned()));
        }
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        let command = Command::Join(join, ticket);
        let command = match self.followers.get(&id) {
            Some(follower) => match follower.send(command) {
                Ok(()) => {
                    self.members
                        .entry(id)
                        .or_default()
                        .insert(connection, ticket);
                    return Ok(());
                }
                Err(flume::SendError(command)) => command,
            },
            None => command,
        };
        let Command::Join(join, _) = command else {
            unreachable!("only a join is sent here");
        };
        let Some(hub) = &self.hub else {
            return Err((join, NOT_FOLLOWING.to_owned()));
        };
        let subscription = match hub.follow(id) {
            Ok(subscription) => subscription,
            Err(refused) => return Err((join, refused.to_string())),
        };
        let (commands, received) = flume::unbounded();
        let _ = commands.send(Command::Join(join, ticket));
        let follower = Follower {
            session,
            sid: SessionId::from(id.to_string()),
            storage: self.watch.storage().clone(),
            tools: Arc::clone(tools),
            home: paths::home(),
            cwd: None,
            subscription,
            watching: self.watch.watch(id),
            commands: received,
            failed: self.failed.clone(),
            events: self.events.clone(),
            members: BTreeMap::new(),
            stored: Stored::default(),
            epoch: Epoch::default(),
            stored_epoch: Epoch::default(),
            storage_fenced: false,
            incarnation: None,
            replay_retry: None,
            in_flight: InFlight::default(),
            live: Live::default(),
            turn_open: false,
            ownership: Ownership::Held(None),
            lease_checked: None,
            #[cfg(test)]
            reads: ReadGates::default(),
        };
        smol::spawn(follower.run()).detach();
        self.followers.insert(id, commands);
        self.members
            .entry(id)
            .or_default()
            .insert(connection, ticket);
        Ok(())
    }

    /// Stops following `session` for `connection`, or every session it
    /// follows when `session` is `None`.
    pub(crate) fn leave(&mut self, connection: ConnectionId, session: Option<CaudraId>) {
        self.forget_failed();
        let left: Vec<CaudraId> = self
            .members
            .iter_mut()
            .filter(|(id, _)| session.is_none_or(|session| session == **id))
            .filter_map(|(&id, members)| members.remove(&connection).map(|_| id))
            .collect();
        for id in left {
            if let Some(follower) = self.followers.get(&id) {
                let _ = follower.send(Command::Leave(connection));
            }
            self.end_if_unread(id);
        }
    }

    /// Frees the place of each connection whose latest join of a session
    /// failed to read it.
    pub(crate) fn forget_failed(&mut self) {
        for failed in self.failures.try_iter().collect::<Vec<_>>() {
            if let Some(members) = self.members.get_mut(&failed.session)
                && members.get(&failed.connection) == Some(&failed.ticket)
            {
                members.remove(&failed.connection);
                self.end_if_unread(failed.session);
            }
        }
    }

    /// Lets the follower of `session` end once no connection reads it.
    fn end_if_unread(&mut self, session: CaudraId) {
        if let Entry::Occupied(members) = self.members.entry(session)
            && members.get().is_empty()
        {
            members.remove();
            self.followers.remove(&session);
        }
    }
}

/// What storage held when last read: the messages each with how many items
/// it has, and the calls whose results it holds.
#[derive(Default)]
struct Stored {
    spans: Option<Vec<(CaudraId, usize)>>,
    messages: HashSet<CaudraId>,
    results: HashSet<String>,
}

impl Stored {
    fn of(view: &StoredView) -> Self {
        let spans = message_spans(&view.history);
        let messages = spans
            .iter()
            .flatten()
            .map(|&(id, _)| id)
            .chain(view.original_messages.iter().copied())
            .collect();
        let results = view
            .history
            .as_slice()
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|block| match block {
                MsgBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.clone()),
                _ => None,
            })
            .collect();
        Self {
            spans,
            messages,
            results,
        }
    }

    /// Whether storage already holds what `event` streams, which then shows
    /// as stored.
    fn holds(&self, event: &StreamEvent) -> bool {
        match event {
            StreamEvent::Prompt { message, .. }
            | StreamEvent::MessageStarted { message }
            | StreamEvent::Text { message, .. }
            | StreamEvent::Thinking { message, .. } => self.messages.contains(message),
            StreamEvent::ToolStarted { id, .. }
            | StreamEvent::ToolOutput { id, .. }
            | StreamEvent::ToolEnded { id, .. } => self.results.contains(id),
            StreamEvent::TurnEnded { .. } | StreamEvent::Saved { .. } | StreamEvent::Gap => false,
        }
    }
}

/// Where the streamed turn stands: the message its deltas belong to, and
/// each call's tool and status, until storage holds its result.
#[derive(Default)]
struct Live {
    message: Option<(CaudraId, MessageCursor)>,
    names: HashMap<String, String>,
    calls: HashMap<String, ToolCallStatus>,
}

impl Live {
    /// The update `event` shows as, as a live session sends it, and the
    /// mark it carries: a prompt, whole, retires any copy of it shown before,
    /// so it shows once however often it is told.
    fn update(&mut self, event: &StreamEvent) -> Option<(SessionUpdate, Option<Meta>)> {
        let update = match event {
            StreamEvent::Prompt { message, text } => {
                let message = message.to_string();
                let mark = json!({ META_RETIRE: [&message], META_MARK_ID: CaudraId::generate().to_string() });
                return Some((
                    user_text(text, &message),
                    Some(Meta::from_iter([(META_NAMESPACE.to_owned(), mark)])),
                ));
            }
            StreamEvent::MessageStarted { message } => {
                self.message = Some((*message, MessageCursor::new(message.to_string())));
                None
            }
            StreamEvent::Text { message, text } => Some(self.cursor(*message).text(text)),
            StreamEvent::Thinking { message, text } => Some(self.cursor(*message).thought(text)),
            StreamEvent::ToolStarted { id, name } => {
                if let Some((_, cursor)) = &mut self.message {
                    cursor.interrupt();
                }
                insert_bounded(&mut self.names, id, name.clone());
                Some(self.status(id, ToolCallStatus::InProgress))
            }
            StreamEvent::ToolOutput { id, output } => Some(tool_output(
                id,
                self.names.get(id).map(String::as_str),
                output,
            )),
            StreamEvent::ToolEnded { id, failed } => Some(self.status(
                id,
                if *failed {
                    ToolCallStatus::Failed
                } else {
                    ToolCallStatus::Completed
                },
            )),
            StreamEvent::TurnEnded { .. } | StreamEvent::Saved { .. } | StreamEvent::Gap => None,
        };
        update.map(|update| (update, None))
    }

    fn cursor(&mut self, message: CaudraId) -> &mut MessageCursor {
        if self.message.as_ref().is_none_or(|(id, _)| *id != message) {
            self.message = Some((message, MessageCursor::new(message.to_string())));
        }
        &mut self.message.as_mut().expect("set just above").1
    }

    fn status(&mut self, id: &str, status: ToolCallStatus) -> SessionUpdate {
        insert_bounded(&mut self.calls, id, status);
        tool_status(id, self.names.get(id).map(String::as_str), status)
    }

    /// A stored call announced as pending shows as far on as the terminal
    /// said it is.
    fn amend(&self, mut updates: Vec<SessionUpdate>) -> Vec<SessionUpdate> {
        for update in &mut updates {
            if let SessionUpdate::ToolCall(call) = update
                && let Some(status) = self.calls.get(&call.tool_call_id.0.to_string())
            {
                call.status = *status;
            }
        }
        updates
    }
}

/// Keeps `value` for the call `id` unless as many calls as are kept are.
fn insert_bounded<V>(calls: &mut HashMap<String, V>, id: &str, value: V) {
    if calls.len() < MAX_LIVE_CALLS || calls.contains_key(id) {
        calls.insert(id.to_owned(), value);
    }
}

enum Wake {
    Command(Option<Command>),
    Event(Option<Told>),
    Tick,
}

#[derive(PartialEq)]
enum Ownership {
    Held(Option<u32>),
    Released,
}

struct Follower {
    session: SessionRef,
    sid: SessionId,
    storage: StateDir,
    tools: Arc<ToolRegistry>,
    home: Option<PathBuf>,
    /// Where the paths of a session that recorded no absolute directory
    /// resolve, as the first connection to read it said.
    cwd: Option<PathBuf>,
    subscription: Subscription,
    watching: Watching,
    commands: Receiver<Command>,
    failed: Sender<FailedJoin>,
    events: WeakSender<Incoming>,
    /// Each connection reading the session, every one of which was sent
    /// what [`Self::stored`] holds.
    members: BTreeMap<ConnectionId, Outbound>,
    stored: Stored,
    /// The newest epoch of the session's history seen, on the wire or in
    /// storage: what shows something of an older one is stale.
    epoch: Epoch,
    /// The epoch storage was last read in.
    stored_epoch: Epoch,
    /// After an uncounted rewrite, a replacement load must establish the stream.
    storage_fenced: bool,
    incarnation: Option<(u32, u64)>,
    /// The next storage retry and its delay, doubled after each failed read.
    replay_retry: Option<(Instant, Duration)>,
    in_flight: InFlight,
    live: Live,
    turn_open: bool,
    ownership: Ownership,
    lease_checked: Option<Instant>,
    #[cfg(test)]
    reads: ReadGates,
}

#[cfg(test)]
#[derive(Default)]
struct ReadGates {
    lease: Option<(Sender<()>, Receiver<()>)>,
    storage: Option<(Sender<()>, Receiver<()>)>,
    final_lease: Option<(Sender<()>, Receiver<()>)>,
}

#[cfg(test)]
async fn read_gate(gate: &mut Option<(Sender<()>, Receiver<()>)>) {
    if let Some((entered, resume)) = gate.take() {
        entered.send(()).unwrap();
        resume.recv_async().await.unwrap();
    }
}

impl Follower {
    async fn run(mut self) {
        loop {
            let wake = {
                let command = async { Wake::Command(self.commands.recv_async().await.ok()) };
                let event =
                    async { Wake::Event(self.subscription.events().recv_async().await.ok()) };
                let tick = async {
                    let _ = self.watching.wake.recv_async().await;
                    Wake::Tick
                };
                future::or(command, future::or(event, tick)).await
            };
            if self.subscription.take_revoked() {
                self.revoked().await;
            }
            match wake {
                Wake::Command(None) | Wake::Event(None) => return,
                Wake::Command(Some(Command::Join(join, ticket))) => self.join(*join, ticket).await,
                Wake::Command(Some(Command::Leave(connection))) => {
                    self.members.remove(&connection);
                }
                Wake::Event(Some(told)) => self.event(told).await,
                Wake::Tick => self.tick().await,
            }
            if self.subscription.take_gap() {
                self.catch_up().await;
            }
        }
    }

    async fn event(&mut self, told: Told) {
        if self.subscription.is_current(&told)
            && self.incarnation != self.subscription.incarnation()
        {
            self.catch_up().await;
        }
        match self.subscription.current(told) {
            Some(FollowEvent::Held) => {
                if self.ownership == Ownership::Released
                    && let Some((pid, _)) = self.subscription.incarnation()
                {
                    self.set_ownership(Ownership::Held(Some(pid)));
                }
            }
            Some(FollowEvent::Released) => {
                self.catch_up().await;
            }
            Some(FollowEvent::Stream(epoch, event)) => self.stream(epoch, event).await,
            Some(FollowEvent::Revoked) | None => {}
        }
    }

    async fn join(&mut self, join: Join, ticket: u64) {
        let Join {
            caller,
            outbound,
            reserved,
            cwd,
        } = join;
        let cwd = self.cwd.get_or_insert(cwd).clone();
        let storage = self.storage.clone();
        let session = self.session.clone();
        let running = self.ownership != Ownership::Released;
        let incarnation = self.subscription.incarnation();
        let read = smol::unblock(move || {
            let sized = size_stored(&storage, &session, reserved)?;
            let view = read_view(&storage, session.id(), &cwd, running)?;
            let reserved = sized.recount(view.bytes).ok_or_else(still_replaying)?;
            Ok::<_, AcpError>((view, reserved))
        })
        .await;
        let (view, mut reserved) = match read {
            Ok(read) => read,
            Err(error) => {
                // Joins come here in order, so a place this connection holds
                // is an earlier join's, which this one replaced.
                self.members.remove(&caller.connection);
                let _ = self.failed.send(FailedJoin {
                    session: self.session.id(),
                    connection: caller.connection,
                    ticket,
                });
                if let Some(events) = self.events.upgrade() {
                    let _ = events.send(Incoming::FollowFailed);
                }
                return outbound.respond(caller.request, Err(error));
            }
        };
        self.show(&view, incarnation);
        let mut updates = self.live.amend(replay_history(
            &self.tools,
            &view.history,
            &view.cwd,
            self.home.as_deref(),
            Some(&MediaStore::new(&self.storage)),
        ));
        crate::structured::replay(
            &mut updates,
            &view.outputs,
            &view.history,
            &self.tools,
            &crate::structured::policy(&view.cwd),
        );
        reserved.hold(&self.sid, updates);
        reserved.send();
        self.tell_ownership(&outbound);
        self.tell_running(&outbound);
        outbound.respond(caller.request, ext_response(&json!({})));
        self.members.insert(caller.connection, outbound);
    }

    /// Shows `event`, observed in `epoch`, unless it shows something of an
    /// epoch older than the newest seen, which a rewrite left stale.
    async fn stream(&mut self, epoch: Epoch, event: StreamEvent) {
        if self.incarnation != self.subscription.incarnation() {
            return;
        }
        if self.storage_fenced && epoch != self.stored_epoch && event.shows() {
            return;
        }
        if epoch < self.epoch && event.shows() {
            return;
        }
        if !self.storage_fenced {
            self.saw(epoch);
        }
        match &event {
            StreamEvent::Saved { .. } | StreamEvent::Gap => {
                self.catch_up().await;
                return;
            }
            StreamEvent::TurnEnded { cancelled, error } => {
                self.end_turn(*cancelled, error.as_deref());
                self.catch_up().await;
                return;
            }
            _ if self.stored.holds(&event) => return,
            _ => {}
        }
        if !self.turn_open {
            self.turn_open = true;
            self.notify(TURN_STARTED_METHOD, &self.turn_notice());
        }
        self.in_flight.apply(&event);
        if let Some((update, meta)) = self.live.update(&event) {
            for outbound in self.members.values() {
                outbound.run_update(&self.sid, None, update.clone(), meta.clone(), None);
            }
        }
    }

    /// Catches up with storage when it moved, and says the session is no
    /// longer held once no process holds its lease.
    async fn tick(&mut self) {
        let changed = self.watching.take_changed();
        if changed {
            self.replay_retry = None;
        }
        if changed
            || self
                .replay_retry
                .is_some_and(|(at, _)| at <= Instant::now())
        {
            self.catch_up().await;
        }
        if self
            .lease_checked
            .is_some_and(|at| at.elapsed() < LEASE_RECHECK)
        {
            return;
        }
        self.lease_checked = Some(Instant::now());
        self.recheck_ownership().await;
    }

    async fn recheck_ownership(&mut self) {
        if let Some((pid, _)) = self.subscription.incarnation() {
            self.set_ownership(Ownership::Held(Some(pid)));
            return;
        }
        let revision = self.subscription.ownership_revision();
        let storage = self.storage.clone();
        let id = self.session.id();
        let holder = smol::unblock(move || session_holder(&storage, id, LEASE_RECHECK)).await;
        #[cfg(test)]
        read_gate(&mut self.reads.lease).await;
        if revision != self.subscription.ownership_revision() {
            return;
        }
        match holder {
            Err(_) => {}
            Ok(Some(holder)) => self.set_ownership(Ownership::Held(holder.pid)),
            Ok(None) if self.ownership != Ownership::Released => self.release().await,
            Ok(None) => {}
        }
    }

    /// Drops all the terminal that lost the session streamed, and shows every
    /// connection the session as storage holds it, whole. Should this read
    /// fail, every connection is told to clear the session now, and the
    /// next read that does not fail shows it whole; meanwhile, what storage
    /// was last read to hold still keeps a terminal's copy of it back.
    async fn revoked(&mut self) {
        self.lease_checked = None;
        self.recheck_ownership().await;
        self.end_turn(false, None);
        self.subscription.take_gap();
        self.stored.spans = None;
        if !self.catch_up().await {
            let meta = Meta::from_iter([(
                META_NAMESPACE.to_owned(),
                json!({
                    META_RESET: true, META_MARK_ID: CaudraId::generate().to_string()
                }),
            )]);
            for outbound in self.members.values() {
                outbound.run_update(
                    &self.sid,
                    None,
                    SessionUpdate::SessionInfoUpdate(SessionInfoUpdate::new()),
                    Some(meta.clone()),
                    None,
                );
            }
        }
    }

    async fn release(&mut self) {
        let revision = self.subscription.ownership_revision();
        self.catch_up_running(false).await;
        if revision != self.subscription.ownership_revision()
            || self.subscription.incarnation().is_some()
        {
            return;
        }
        let storage = self.storage.clone();
        let id = self.session.id();
        let holder = smol::unblock(move || session_holder(&storage, id, LEASE_RECHECK)).await;
        #[cfg(test)]
        read_gate(&mut self.reads.final_lease).await;
        if revision != self.subscription.ownership_revision()
            || self.subscription.incarnation().is_some()
        {
            return;
        }
        let Ok(holder) = holder else { return };
        if let Some(holder) = holder {
            self.set_ownership(Ownership::Held(holder.pid));
            return;
        }
        self.end_turn(false, None);
        self.set_ownership(Ownership::Released);
    }

    fn set_ownership(&mut self, ownership: Ownership) {
        if self.ownership == ownership {
            return;
        }
        self.ownership = ownership;
        self.subscription.ownership_changed();
        for outbound in self.members.values() {
            self.tell_ownership(outbound);
        }
    }

    fn tell_ownership(&self, outbound: &Outbound) {
        let holder = match self.ownership {
            Ownership::Held(pid) => {
                json!({ "pid": pid, "takeOver": RELEASE_SUPPORTED && pid.is_some() })
            }
            Ownership::Released => Value::Null,
        };
        let meta = Meta::from_iter([(
            META_NAMESPACE.to_owned(),
            json!({
                META_HOLDER: holder,
                META_MARK_ID: CaudraId::generate().to_string(),
            }),
        )]);
        outbound.run_update(
            &self.sid,
            None,
            SessionUpdate::SessionInfoUpdate(SessionInfoUpdate::new()),
            Some(meta),
            None,
        );
    }

    fn end_turn(&mut self, cancelled: bool, error: Option<&str>) {
        self.in_flight = InFlight::default();
        self.live = Live::default();
        if !std::mem::take(&mut self.turn_open) {
            return;
        }
        let mut notice = self.turn_notice();
        match error {
            Some(message) => notice[ERROR_FIELD] = json!({ MESSAGE_FIELD: message }),
            None => {
                let stop = if cancelled {
                    StopReason::Cancelled
                } else {
                    StopReason::EndTurn
                };
                notice[STOP_REASON_FIELD] = json!(stop);
            }
        }
        self.notify(TURN_ENDED_METHOD, &notice);
    }

    /// Reads storage and shows what it holds, and says whether it read.
    async fn catch_up(&mut self) -> bool {
        self.catch_up_running(self.ownership != Ownership::Released)
            .await
    }

    async fn catch_up_running(&mut self, running: bool) -> bool {
        let storage = self.storage.clone();
        let id = self.session.id();
        let cwd = self.cwd.clone().unwrap_or_default();
        let incarnation = self.subscription.incarnation();
        #[cfg(test)]
        read_gate(&mut self.reads.storage).await;
        match smol::unblock(move || read_view(&storage, id, &cwd, running)).await {
            Ok(view) => {
                self.show(&view, incarnation);
                true
            }
            Err(error) => {
                debug!(session = %id, ?error, "a followed session was not read");
                let delay = self.replay_retry.map_or(POLL_INTERVAL, |(_, delay)| {
                    (delay * 2).min(REPLAY_RETRY_MAX)
                });
                self.replay_retry = Some((Instant::now() + delay, delay));
                false
            }
        }
    }

    /// Takes `epoch` as seen: one newer than any before is a rewrite of the
    /// history, which gave the prompts in flight new ids.
    fn saw(&mut self, epoch: Epoch) {
        if epoch > self.epoch {
            self.epoch = epoch;
            self.in_flight.rewritten();
        }
    }

    /// Takes `view` as what storage holds, and shows each connection what it
    /// was not sent of it. Every connection was sent what storage held
    /// before, since one that joins is first brought up with the rest.
    ///
    /// Storage read in an older epoch than it was read in before was saved
    /// by a build that does not keep the count, which starts it again: the
    /// session is shown whole as storage holds it, and its epoch is taken
    /// as the newest, so what the terminal streams in it shows. An event
    /// from an earlier load is rejected by the hub. A storage increase alone
    /// cannot certify a replacement load: delayed frames of the old load may
    /// still carry that generation.
    fn show(&mut self, view: &StoredView, incarnation: Option<(u32, u64)>) {
        self.replay_retry = None;
        let mut sent = std::mem::replace(&mut self.stored, Stored::of(view)).spans;
        if view.epoch < self.stored_epoch {
            sent = None;
            self.epoch = view.epoch;
            self.storage_fenced = true;
            self.in_flight = InFlight::default();
            self.live = Live::default();
        }
        if let Some(incarnation) = incarnation
            && self.subscription.incarnation() == Some(incarnation)
            && self.incarnation != Some(incarnation)
        {
            self.incarnation = Some(incarnation);
            self.set_ownership(Ownership::Held(Some(incarnation.0)));
            self.epoch = view.epoch;
            self.storage_fenced = false;
            self.in_flight = InFlight::default();
            self.live = Live::default();
        }
        self.stored_epoch = view.epoch;
        if let Some(sent) = &sent
            && !self
                .stored
                .spans
                .as_deref()
                .is_some_and(|now| extends(sent, now))
        {
            self.in_flight.rewritten();
        }
        self.saw(view.epoch);
        let stored = &self.stored;
        self.in_flight.stored(
            |message| stored.messages.contains(&message),
            |call| stored.results.contains(call),
        );
        self.live.calls.retain(|id, _| !stored.results.contains(id));
        self.live.names.retain(|id, _| !stored.results.contains(id));
        if !self.members.is_empty() {
            self.bring_up(sent.as_deref(), view);
        }
    }

    /// Sends every connection the stored messages past `sent`, the first
    /// update naming them retired so each shows once; when storage no longer
    /// starts with `sent`, after a compaction or a revert, the whole session
    /// goes again, the first update saying so. A client handles a
    /// notification of another method out of order with the updates, so
    /// these ride on an update, even when there is no content to replay.
    fn bring_up(&self, sent: Option<&[(CaudraId, usize)]>, view: &StoredView) {
        let now = &self.stored.spans;
        let from = match (sent, now) {
            (Some(sent), Some(now)) if extends(sent, now) => Some(
                sent.iter()
                    .zip(now)
                    .position(|(sent, stored)| sent != stored)
                    .unwrap_or(sent.len()),
            ),
            _ => None,
        };
        let (mark, updates) = match (from, now) {
            (Some(from), Some(now)) => {
                if from == now.len() {
                    return;
                }
                let retired: Vec<String> =
                    now[from..].iter().map(|(id, _)| id.to_string()).collect();
                let updates = replay_history_from(
                    &self.tools,
                    &view.history,
                    &view.cwd,
                    self.home.as_deref(),
                    Some(&MediaStore::new(&self.storage)),
                    from,
                );
                (
                    json!({ META_RETIRE: retired, META_MARK_ID: CaudraId::generate().to_string() }),
                    updates,
                )
            }
            _ => {
                let updates = replay_history(
                    &self.tools,
                    &view.history,
                    &view.cwd,
                    self.home.as_deref(),
                    Some(&MediaStore::new(&self.storage)),
                );
                (
                    json!({ META_RESET: true, META_MARK_ID: CaudraId::generate().to_string() }),
                    updates,
                )
            }
        };
        let mut updates = self.live.amend(updates);
        crate::structured::replay(
            &mut updates,
            &view.outputs,
            &view.history,
            &self.tools,
            &crate::structured::policy(&view.cwd),
        );
        let meta = Meta::from_iter([(META_NAMESPACE.to_owned(), mark)]);
        for outbound in self.members.values() {
            let mut updates = updates.iter().cloned();
            match updates.next() {
                Some(first) => {
                    outbound.run_update(&self.sid, None, first, Some(meta.clone()), None)
                }
                None if from.is_none() => {
                    outbound.run_update(
                        &self.sid,
                        None,
                        SessionUpdate::SessionInfoUpdate(SessionInfoUpdate::new()),
                        Some(meta.clone()),
                        None,
                    );
                }
                None => {}
            }
            for update in updates {
                outbound.session_update(&self.sid, update);
            }
            if from.is_none() {
                self.tell_running(outbound);
            }
        }
    }

    /// Tells `outbound`, which was just sent what storage holds, the turn
    /// running and what it streamed that storage does not hold yet.
    fn tell_running(&self, outbound: &Outbound) {
        if !self.turn_open {
            return;
        }
        outbound.notify_ext(TURN_STARTED_METHOD, self.turn_notice());
        let mut live = Live::default();
        for event in self.in_flight.replay() {
            if let Some((update, meta)) = live.update(&event) {
                outbound.run_update(&self.sid, None, update, meta, None);
            }
        }
    }

    fn turn_notice(&self) -> Value {
        json!({ SESSION_ID_FIELD: self.sid, PROMPT_ID_FIELD: null })
    }

    fn notify(&self, method: &str, params: &Value) {
        for outbound in self.members.values() {
            outbound.notify_ext(method, params.clone());
        }
    }
}

/// Whether storage now holds every message `sent` named, each with at least
/// the items it had, so what was sent stands and only the rest is new.
fn extends(sent: &[(CaudraId, usize)], stored: &[(CaudraId, usize)]) -> bool {
    sent.len() <= stored.len()
        && sent
            .iter()
            .zip(stored)
            .all(|((sent, had), (stored, has))| sent == stored && had <= has)
}

/// Polls storage for every followed session over one read-only connection:
/// its `data_version` each tick, and each session's write version once that
/// moved. Each tick wakes every follower, which looks at its lease too. The
/// thread runs only while a session is watched.
struct StorageWatch(Arc<WatchState>);

struct WatchState {
    storage: StateDir,
    watched: Mutex<Watched>,
}

#[derive(Default)]
struct Watched {
    next: u64,
    running: bool,
    entries: HashMap<u64, WatchEntry>,
}

struct WatchEntry {
    session: CaudraId,
    version: Option<i64>,
    wake: Sender<()>,
    changed: Arc<AtomicBool>,
}

struct Watching {
    state: Arc<WatchState>,
    key: u64,
    wake: Receiver<()>,
    changed: Arc<AtomicBool>,
}

impl Watching {
    fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        locked(&self.state.watched).entries.remove(&self.key);
    }
}

impl StorageWatch {
    fn new(storage: StateDir) -> Self {
        Self(Arc::new(WatchState {
            storage,
            watched: Mutex::default(),
        }))
    }

    fn storage(&self) -> &StateDir {
        &self.0.storage
    }

    fn watch(&self, session: CaudraId) -> Watching {
        let (wake, woken) = flume::bounded(1);
        let changed = Arc::new(AtomicBool::new(false));
        let mut watched = locked(&self.0.watched);
        let key = watched.next;
        watched.next += 1;
        watched.entries.insert(
            key,
            WatchEntry {
                session,
                version: None,
                wake,
                changed: Arc::clone(&changed),
            },
        );
        if !watched.running {
            let state = Arc::clone(&self.0);
            match thread::Builder::new()
                .name(WATCH_THREAD.to_owned())
                .spawn(move || poll(&state))
            {
                Ok(_) => watched.running = true,
                Err(error) => debug!(%error, "no thread watches followed sessions"),
            }
        }
        Watching {
            state: Arc::clone(&self.0),
            key,
            wake: woken,
            changed,
        }
    }
}

fn poll(state: &WatchState) {
    let mut database: Option<SessionDatabase> = None;
    let mut seen = None;
    loop {
        thread::sleep(POLL_INTERVAL);
        let sessions: Vec<(u64, CaudraId)> = {
            let mut watched = locked(&state.watched);
            if watched.entries.is_empty() {
                watched.running = false;
                return;
            }
            watched
                .entries
                .iter()
                .map(|(&key, entry)| (key, entry.session))
                .collect()
        };
        if database.is_none() {
            database = SessionDatabase::open_read_only_nonblocking(&state.storage)
                .inspect_err(|error| debug!(%error, "followed sessions' storage not open yet"))
                .ok();
        }
        let version = database
            .as_ref()
            .and_then(|database| database.data_version().ok());
        let moved = version != seen;
        seen = version;
        let versions: HashMap<u64, Option<i64>> = match &database {
            Some(database) if moved => sessions
                .iter()
                .map(|&(key, session)| (key, database.write_version(session).ok().flatten()))
                .collect(),
            _ => HashMap::new(),
        };
        if version.is_none() {
            database = None;
        }
        let mut watched = locked(&state.watched);
        for (key, entry) in &mut watched.entries {
            if let Some(&version) = versions.get(key)
                && version != entry.version
            {
                entry.version = version;
                entry.changed.store(true, Ordering::Release);
            }
            let _ = entry.wake.try_send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::fmt::Display;
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::process::{Child, Command as ProcessCommand, Stdio};
    use std::sync::Arc;

    use caudra_agent::follow::{IMAGE_PLACEHOLDER, TerminalLink};
    use caudra_agent::{History, ToolOutput};
    use caudra_providers::{
        HistoryItem, ImageMediaType, ImageSource, Message, Role, TokenUsage, expand_message_in,
    };
    use caudra_storage::sessions::{
        PendingConversationRevert, Session, SessionLease, SessionRecreation,
    };
    use flume::Receiver as Frames;
    use test_case::test_case;

    use super::*;
    use crate::dispatch::{NOT_FOLLOWED_FIELD, SESSION_READ, SESSION_UNFOLLOW};
    use crate::outbound::Frame;
    use crate::test_support::{
        FRAME_TIMEOUT, PROMPT_ID, SECOND_PROMPT_ID, SELECTED_SPEC, TestServer, project_dir,
        settled, state_dir,
    };

    const PROMPT_TEXT: &str = "rename foo to bar";
    const STREAMED: &str = "hel";
    const STORED: &str = "hello";
    const REWRITTEN: &str = "compacted";
    const LATER: &str = "written while nobody streamed";
    const LATEST: &str = "written later still";
    const AGAIN: &str = "streamed again";
    const STREAMED_LATE: &str = "streamed after it was stored";
    const FIRST_REPLY: &str = "first reply";
    const SECOND_REPLY: &str = "second reply";
    /// Far more than [`SLOW_TAB_BUDGET`], streamed past a tab that never
    /// reads.
    const FLOODED_DELTAS: usize = 256;
    const FLOODED_DELTA_BYTES: usize = 4096;
    const SLOW_TAB_BUDGET: usize = 64 * 1024;
    const AGENT_CHUNK: &str = "agent_message_chunk";
    const USER_CHUNK: &str = "user_message_chunk";
    const TOOL_CALL: &str = "tool_call";
    const TOOL_CALL_UPDATE: &str = "tool_call_update";
    const USER_KEY: &str = "user";
    const AGENT_KEY: &str = "agent";
    const TOOL_KEY: &str = "tool";
    const MESSAGE_ID: &str = "messageId";
    const TOOL_CALL_ID: &str = "toolCallId";
    const NEXT_PROMPT: &str = "now add a test";
    const CALL_RESULT: &str = "1 passed";
    const UNFOLLOW_ID: i64 = 31;
    /// Past every other request id these tests send.
    const UNSTORED_READ_ID: i64 = 1000;
    const CALL_ID: &str = "call-still-running";
    const CALL_TOOL: &str = "shell";
    const IMAGE_BLOCK: &str = "image";
    const IMAGE_DATA: &str = "b64data";
    /// A browser's line, far shorter than the stored reply.
    const BROWSER_LINE: usize = 64 * 1024;
    const LONG_REPLY_BYTES: usize = 300 * 1024;
    /// Far more deltas than a follower's queue holds.
    const PAST_THE_QUEUE: usize = 4096;
    const FLOODED: &str = "x";
    const STEERED: &str = "use the new name";
    const REVERT_STORAGE_ENV: &str = "CAUDRA_TEST_FOLLOW_REVERT_STORAGE";
    const REVERT_SESSION_ENV: &str = "CAUDRA_TEST_FOLLOW_REVERT_SESSION";
    const REVERT_HEAD_ENV: &str = "CAUDRA_TEST_FOLLOW_REVERT_HEAD";
    const REVERT_CHILD: &str = "follow::tests::revert_in_fresh_process";
    const REWRITE_GENERATION_FIELD: &str = "rewrite_generation";
    const LEASE_CHILD: &str = "follow::tests::lease_only_child";
    const LEASE_STORAGE_ENV: &str = "CAUDRA_TEST_FOLLOW_LEASE_STORAGE";
    const LEASE_SESSION_ENV: &str = "CAUDRA_TEST_FOLLOW_LEASE_SESSION";
    const LEASE_READY: &str = "lease ready";

    #[test]
    fn lease_only_child() {
        let Some(path) = env::var_os(LEASE_STORAGE_ENV) else {
            return;
        };
        let storage = StateDir::from_path(PathBuf::from(path));
        let id = env::var(LEASE_SESSION_ENV).unwrap().parse().unwrap();
        let _lease = SessionLease::acquire(&storage, id).unwrap();
        println!("{LEASE_READY}");
        io::stdout().flush().unwrap();
        let _ = io::stdin().read_exact(&mut [0]);
    }

    struct LeaseOnly(Child);

    impl LeaseOnly {
        fn acquire(id: CaudraId) -> Self {
            let mut child = ProcessCommand::new(env::current_exe().unwrap())
                .args(["--exact", LEASE_CHILD, "--nocapture"])
                .env(LEASE_STORAGE_ENV, state_dir().path())
                .env(LEASE_SESSION_ENV, id.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut output = BufReader::new(child.stdout.as_mut().unwrap());
            loop {
                let mut line = String::new();
                assert_ne!(output.read_line(&mut line).unwrap(), 0);
                if line.trim() == LEASE_READY {
                    break;
                }
            }
            Self(child)
        }
    }

    impl Drop for LeaseOnly {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            let _ = self.0.wait();
        }
    }

    /// A session's stored conversation, which grows as a terminal saves it.
    struct Stored {
        session: Session<HistoryItem, TokenUsage, ToolOutput>,
    }

    impl Stored {
        fn new(id: CaudraId) -> Self {
            let mut session = Session::new(SELECTED_SPEC, project_dir());
            session.id = id;
            let mut stored = Self { session };
            stored.add(&Message::user(PROMPT_TEXT.into()), CaudraId::generate());
            stored
        }

        fn add(&mut self, message: &Message, group: CaudraId) {
            let mut items = self.session.messages().to_vec();
            let parent = items.last().map(|item: &HistoryItem| item.id);
            items.extend(expand_message_in(message, parent, group));
            self.replace(items);
        }

        fn reply(&mut self, text: &str) -> CaudraId {
            let group = CaudraId::generate();
            self.add(&reply(text), group);
            group
        }

        fn replace(&mut self, items: Vec<HistoryItem>) {
            self.session.replace_messages(items);
            self.session.save(&state_dir()).unwrap();
        }

        /// Stores the conversation again after it was deleted.
        fn restore(&self, recreation: &SessionRecreation) {
            SessionDatabase::open(&state_dir())
                .unwrap()
                .recreate(&self.session, recreation)
                .unwrap();
        }
    }

    fn reply(text: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![MsgBlock::Text { text: text.into() }],
            ..Default::default()
        }
    }

    /// A server whose terminal holds a stored session, which it follows.
    struct Followed {
        test: TestServer,
        hub: Arc<FollowHub>,
        link: TerminalLink,
        id: CaudraId,
        stored: Stored,
    }

    impl Followed {
        fn new() -> Self {
            let mut test = TestServer::initialized();
            let hub = FollowHub::new();
            test.server.following = Following::new(
                Some(Arc::clone(&hub)),
                state_dir(),
                test.server.events.clone(),
            );
            let id = CaudraId::generate();
            let stored = Stored::new(id);
            let link = hub.attach(std::process::id()).unwrap();
            link.hold(&[id], &[]);
            link.begin(id, 0);
            Self {
                test,
                hub,
                link,
                id,
                stored,
            }
        }

        fn sid(&self) -> SessionId {
            SessionId::from(SessionRef::from(self.id).to_string())
        }

        fn follower(&self) -> Follower {
            let watch = StorageWatch::new(state_dir());
            let (_, commands) = flume::unbounded();
            let (failed, _) = flume::unbounded();
            let (_, wake) = flume::bounded(1);
            Follower {
                session: self.id.into(),
                sid: self.sid(),
                storage: state_dir(),
                tools: Arc::default(),
                home: None,
                cwd: Some(project_dir().into()),
                subscription: self.hub.follow(self.id).unwrap(),
                watching: Watching {
                    state: watch.0.clone(),
                    key: 0,
                    wake,
                    changed: Arc::new(AtomicBool::new(false)),
                },
                commands,
                failed,
                events: self.test.server.events.clone(),
                members: BTreeMap::from([(ConnectionId::TEST, self.test.server.outbound.clone())]),
                stored: super::Stored::default(),
                epoch: Epoch::default(),
                stored_epoch: Epoch::default(),
                storage_fenced: false,
                incarnation: None,
                replay_retry: None,
                in_flight: InFlight::default(),
                live: Live::default(),
                turn_open: false,
                ownership: Ownership::Held(None),
                lease_checked: None,
                reads: ReadGates::default(),
            }
        }

        fn read(&self, id: i64) -> Value {
            json!({"jsonrpc": "2.0", "id": id, "method": SESSION_READ,
                "params": {"sessionId": self.sid(), "cwd": project_dir(), "follow": true}})
        }

        /// Follows the session on the test connection, and returns what the
        /// replay carried up to the answer.
        fn follow(&mut self) -> Vec<Value> {
            let read = self.read(PROMPT_ID);
            self.test.server.handle_message(read);
            until(&self.test.frames, |message| message["id"] == PROMPT_ID)
        }

        fn stream(&self, message: CaudraId, text: &str) {
            self.link.publish(
                self.id,
                0,
                Epoch::default(),
                StreamEvent::MessageStarted { message },
            );
            self.link.publish(
                self.id,
                0,
                Epoch::default(),
                StreamEvent::Text {
                    message,
                    text: text.to_owned(),
                },
            );
        }
    }

    /// What `frames` carried up to and with the first message `last` is.
    fn until(frames: &Frames<Frame>, last: impl Fn(&Value) -> bool) -> Vec<Value> {
        let mut carried = Vec::new();
        while carried.last().is_none_or(|message| !last(message)) {
            let frame = frames
                .recv_timeout(FRAME_TIMEOUT)
                .unwrap_or_else(|_| panic!("nothing came within FRAME_TIMEOUT after {carried:#?}"));
            carried.push(frame.message());
        }
        carried
    }

    fn text_of(message: &Value) -> &Value {
        &message["params"]["update"]["content"]["text"]
    }

    fn shows(text: &'static str) -> impl Fn(&Value) -> bool {
        move |message| text_of(message) == text
    }

    fn tool_call_id(message: &Value) -> &Value {
        &message["params"]["update"]["toolCallId"]
    }

    /// What an update's mark says, without the id each mark has.
    fn mark(message: &Value) -> Value {
        let mut mark = message["params"]["_meta"][META_NAMESPACE].clone();
        if let Some(fields) = mark.as_object_mut() {
            assert!(fields.remove(META_MARK_ID).is_some_and(|id| id.is_string()));
        }
        mark
    }

    fn method(message: &Value) -> &Value {
        &message["method"]
    }

    /// What the terminal streams shows as it comes, and what storage then
    /// holds of it comes once, retiring the streamed text it replaces, as
    /// soon as the terminal saved it or dropped events storage fills in,
    /// ahead of what it streams next; a delta of a message storage holds
    /// shows no more.
    #[test_case(StreamEvent::Saved { items: 2 } ; "saved")]
    #[test_case(StreamEvent::Gap ; "gap")]
    fn a_followed_session_streams_its_turn_then_shows_what_storage_holds_in_its_place(
        caught_up: StreamEvent,
    ) {
        let mut followed = Followed::new();
        let replay = followed.follow();
        assert_eq!(replay.last().unwrap()["result"], json!({}), "{replay:#?}");
        assert!(replay.iter().any(shows(PROMPT_TEXT)), "{replay:#?}");

        let message = CaudraId::generate();
        followed.stream(message, STREAMED);
        let streamed = until(&followed.test.frames, shows(STREAMED));
        assert_eq!(method(&streamed[0]), TURN_STARTED_METHOD, "{streamed:#?}");
        let chunk = streamed.last().unwrap();
        assert_eq!(chunk["params"]["update"]["sessionUpdate"], AGENT_CHUNK);
        assert_eq!(chunk["params"]["update"]["messageId"], message.to_string());

        followed.stored.add(&reply(STORED), message);
        followed
            .link
            .publish(followed.id, 0, Epoch::default(), caught_up);
        followed.stream(CaudraId::generate(), AGAIN);
        let stored = until(&followed.test.frames, shows(AGAIN));
        assert_eq!(stored.len(), 2, "{stored:#?}");
        assert_eq!(text_of(&stored[0]), STORED, "{stored:#?}");
        assert_eq!(
            mark(&stored[0]),
            json!({ META_RETIRE: [message.to_string()] })
        );

        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Text {
                message,
                text: STREAMED_LATE.to_owned(),
            },
        );
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::TurnEnded {
                cancelled: false,
                error: None,
            },
        );
        let ended = until(&followed.test.frames, |message| {
            method(message) == TURN_ENDED_METHOD
        });
        assert_eq!(ended.len(), 1, "{ended:#?}");
        assert_eq!(
            ended[0]["params"][STOP_REASON_FIELD],
            json!(StopReason::EndTurn)
        );
    }

    /// A call the terminal stored before it ran still runs there: storage
    /// shows it as far on as the terminal streamed, never with the result a
    /// restore makes up for a call that has none, and reading storage again
    /// shows nothing new.
    #[test]
    fn a_stored_call_still_running_shows_running_until_its_result_is_stored() {
        let mut followed = Followed::new();
        followed.follow();
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::ToolStarted {
                id: CALL_ID.to_owned(),
                name: CALL_TOOL.to_owned(),
            },
        );
        until(&followed.test.frames, |message| {
            tool_call_id(message) == CALL_ID
        });

        let call = Message {
            role: Role::Assistant,
            content: vec![MsgBlock::tool_use(CALL_ID, CALL_TOOL, json!({}))],
            ..Default::default()
        };
        followed.stored.add(&call, CaudraId::generate());
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Saved { items: 2 },
        );
        followed.stream(CaudraId::generate(), AGAIN);
        let stored = until(&followed.test.frames, shows(AGAIN));
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Saved { items: 2 },
        );
        followed.stream(CaudraId::generate(), STREAMED_LATE);
        let again = until(&followed.test.frames, shows(STREAMED_LATE));

        let calls: Vec<_> = stored
            .iter()
            .filter(|message| tool_call_id(message) == CALL_ID)
            .map(|message| &message["params"]["update"]["status"])
            .collect();
        assert_eq!(calls, [&json!(ToolCallStatus::InProgress)], "{stored:#?}");
        assert_eq!(again.len(), 1, "{again:#?}");
    }

    /// What a page shows of the updates it is sent, as the browser's chat
    /// does: each message, call, and prompt where it first came, emptied in
    /// its place when a mark retires it, and whether a mark reset it all.
    #[derive(Default)]
    struct Page {
        order: Vec<String>,
        texts: HashMap<String, String>,
        reset: bool,
        calls: HashSet<String>,
    }

    impl Page {
        fn show(&mut self, messages: &[Value]) {
            for message in messages {
                let mark = &message["params"]["_meta"][META_NAMESPACE];
                if mark[META_RESET] == json!(true) {
                    self.reset = true;
                    self.order.clear();
                    self.texts.clear();
                    self.calls.clear();
                }
                for retired in mark[META_RETIRE].as_array().into_iter().flatten() {
                    for (key, text) in &mut self.texts {
                        if key.split_once(':').map(|(_, id)| id) == retired.as_str() {
                            text.clear();
                        }
                    }
                }
                let update = &message["params"]["update"];
                if matches!(
                    update["sessionUpdate"].as_str(),
                    Some(TOOL_CALL | TOOL_CALL_UPDATE)
                ) && update["status"] == json!(ToolCallStatus::InProgress)
                {
                    self.calls
                        .insert(update[TOOL_CALL_ID].as_str().unwrap().to_owned());
                }
                let id = |field: &str| update[field].as_str().unwrap_or_default().to_owned();
                let key = match update["sessionUpdate"].as_str() {
                    Some(USER_CHUNK) => key(USER_KEY, id(MESSAGE_ID)),
                    Some(AGENT_CHUNK) => key(AGENT_KEY, id(MESSAGE_ID)),
                    Some(TOOL_CALL | TOOL_CALL_UPDATE) => key(TOOL_KEY, id(TOOL_CALL_ID)),
                    _ => continue,
                };
                if !self.texts.contains_key(&key) {
                    self.order.push(key.clone());
                }
                let content = &update["content"];
                let text = self.texts.entry(key).or_default();
                text.push_str(if content["type"] == IMAGE_BLOCK {
                    IMAGE_PLACEHOLDER
                } else {
                    content["text"].as_str().unwrap_or_default()
                });
            }
        }

        /// What shows from `first` on, each with its text.
        fn from(&self, first: &str) -> Vec<(String, String)> {
            let start = self.order.iter().position(|key| key == first).unwrap();
            self.order[start..]
                .iter()
                .map(|key| (key.clone(), self.texts[key].clone()))
                .collect()
        }
    }

    fn key(kind: &str, id: impl Display) -> String {
        format!("{kind}:{id}")
    }

    /// R3-V1: while storage lags, a turn's prompt shows above the call and
    /// the reply it led to, and once storage holds them each is shown again
    /// in its place, once, with no reset.
    #[test]
    fn a_turn_shows_its_prompt_above_what_it_did_while_storage_lags() {
        let mut followed = Followed::new();
        let mut page = Page::default();
        page.show(&followed.follow());
        let (prompt, call, answer) = (
            CaudraId::generate(),
            CaudraId::generate(),
            CaudraId::generate(),
        );

        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Prompt {
                message: prompt,
                text: NEXT_PROMPT.to_owned(),
            },
        );
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::MessageStarted { message: call },
        );
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::ToolStarted {
                id: CALL_ID.to_owned(),
                name: CALL_TOOL.to_owned(),
            },
        );
        followed.stream(answer, FIRST_REPLY);
        page.show(&until(&followed.test.frames, shows(FIRST_REPLY)));
        followed
            .stored
            .add(&Message::user(NEXT_PROMPT.into()), prompt);
        followed.stored.add(
            &Message {
                role: Role::Assistant,
                content: vec![MsgBlock::tool_use(CALL_ID, CALL_TOOL, json!({}))],
                ..Default::default()
            },
            call,
        );
        followed.stored.add(
            &Message {
                role: Role::User,
                content: vec![MsgBlock::ToolResult {
                    tool_use_id: CALL_ID.into(),
                    content: CALL_RESULT.into(),
                    is_error: false,
                    output_ref: None,
                }],
                ..Default::default()
            },
            CaudraId::generate(),
        );
        followed.stored.add(&reply(FIRST_REPLY), answer);
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Saved { items: 5 },
        );
        let after = CaudraId::generate();
        followed.stream(after, AGAIN);
        page.show(&until(&followed.test.frames, shows(AGAIN)));

        let prompt_key = key(USER_KEY, prompt);
        assert_eq!(
            page.from(&prompt_key),
            [
                (prompt_key.clone(), NEXT_PROMPT.to_owned()),
                (key(TOOL_KEY, CALL_ID), String::new()),
                (key(AGENT_KEY, answer), FIRST_REPLY.to_owned()),
                (key(AGENT_KEY, after), AGAIN.to_owned()),
            ]
        );
        assert!(!page.reset);
    }

    impl Followed {
        fn prompt(&self, message: CaudraId, text: &str) {
            self.link.publish(
                self.id,
                0,
                Epoch::default(),
                StreamEvent::Prompt {
                    message,
                    text: text.to_owned(),
                },
            );
        }

        fn call(&self) {
            self.link.publish(
                self.id,
                0,
                Epoch::default(),
                StreamEvent::ToolStarted {
                    id: CALL_ID.to_owned(),
                    name: CALL_TOOL.to_owned(),
                },
            );
        }

        fn tool_use(&mut self, message: CaudraId) {
            self.stored.add(
                &Message {
                    role: Role::Assistant,
                    content: vec![MsgBlock::tool_use(CALL_ID, CALL_TOOL, json!({}))],
                    ..Default::default()
                },
                message,
            );
        }

        /// Has a tab open the session on a connection of its own, and
        /// returns what that tab's page shows of the replay and its frames.
        fn late_tab(&mut self) -> (Page, Frames<Frame>) {
            let (joining, frames) = self.test.connect();
            let read = self.read(SECOND_PROMPT_ID);
            self.test.server.server.handle_message(joining, read);
            let mut page = Page::default();
            page.show(&until(&frames, |message| message["id"] == SECOND_PROMPT_ID));
            (page, frames)
        }
    }

    /// R4-X1: a tab that opens a turn whose two prompts storage does not
    /// hold yet shows both above the call, in order, and storage holding
    /// them then shows each in its place, with no reset.
    #[test]
    fn a_late_tab_shows_every_unsaved_prompt_above_the_turn() {
        let mut followed = Followed::new();
        followed.follow();
        let (first, queued, call) = (
            CaudraId::generate(),
            CaudraId::generate(),
            CaudraId::generate(),
        );
        followed.prompt(first, PROMPT_TEXT);
        followed.prompt(queued, NEXT_PROMPT);
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::MessageStarted { message: call },
        );
        followed.call();
        until(&followed.test.frames, |message| {
            tool_call_id(message) == CALL_ID
        });

        let (mut page, frames) = followed.late_tab();
        followed
            .stored
            .add(&Message::user(PROMPT_TEXT.into()), first);
        followed
            .stored
            .add(&Message::user(NEXT_PROMPT.into()), queued);
        followed.stored.add(
            &Message {
                role: Role::Assistant,
                content: vec![MsgBlock::tool_use(CALL_ID, CALL_TOOL, json!({}))],
                ..Default::default()
            },
            call,
        );
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Saved { items: 4 },
        );
        followed.stream(CaudraId::generate(), AGAIN);
        page.show(&until(&frames, shows(AGAIN)));

        let first_key = key(USER_KEY, first);
        let shown = page.from(&first_key);
        assert_eq!(
            shown[..3],
            [
                (first_key.clone(), PROMPT_TEXT.to_owned()),
                (key(USER_KEY, queued), NEXT_PROMPT.to_owned()),
                (key(TOOL_KEY, CALL_ID), String::new()),
            ],
            "{shown:#?}"
        );
        assert!(!page.reset);
    }

    /// R5-Y2: a prompt steered in after a call shows below it in a tab that
    /// opens the turn late, as in the tab that saw it come, and stays there
    /// in both once storage holds it all.
    #[test]
    fn a_prompt_steered_in_after_a_call_shows_below_it_in_every_tab() {
        let mut followed = Followed::new();
        let mut page = Page::default();
        page.show(&followed.follow());
        let (first, call, steered, answer) = (
            CaudraId::generate(),
            CaudraId::generate(),
            CaudraId::generate(),
            CaudraId::generate(),
        );
        followed.prompt(first, NEXT_PROMPT);
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::MessageStarted { message: call },
        );
        followed.call();
        followed.prompt(steered, STEERED);
        followed.stream(answer, FIRST_REPLY);
        page.show(&until(&followed.test.frames, shows(FIRST_REPLY)));

        let (mut late, frames) = followed.late_tab();
        followed
            .stored
            .add(&Message::user(NEXT_PROMPT.into()), first);
        followed.tool_use(call);
        followed.stored.add(
            &Message {
                role: Role::User,
                content: vec![MsgBlock::ToolResult {
                    tool_use_id: CALL_ID.into(),
                    content: CALL_RESULT.into(),
                    is_error: false,
                    output_ref: None,
                }],
                ..Default::default()
            },
            CaudraId::generate(),
        );
        followed.stored.add(&Message::user(STEERED.into()), steered);
        followed.stored.add(&reply(FIRST_REPLY), answer);
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Saved { items: 6 },
        );
        followed.stream(CaudraId::generate(), AGAIN);
        page.show(&until(&followed.test.frames, shows(AGAIN)));
        late.show(&until(&frames, shows(AGAIN)));

        let first_key = key(USER_KEY, first);
        let in_order = [
            (first_key.clone(), NEXT_PROMPT.to_owned()),
            (key(TOOL_KEY, CALL_ID), String::new()),
            (key(USER_KEY, steered), STEERED.to_owned()),
            (key(AGENT_KEY, answer), FIRST_REPLY.to_owned()),
        ];
        for page in [&page, &late] {
            let shown = page.from(&first_key);
            assert_eq!(shown[..4], in_order, "{shown:#?}");
            assert!(!page.reset);
        }
    }

    /// R5-Y3: a compaction gives a prompt storage did not hold yet a new
    /// id, and once storage holds its copy every tab shows it once: the
    /// tab that saw it streamed and one that opens the session after.
    #[test]
    fn a_prompt_a_compaction_copied_shows_once_in_every_tab() {
        let mut followed = Followed::new();
        let mut page = Page::default();
        page.show(&followed.follow());
        let prompt = CaudraId::generate();
        followed.prompt(prompt, NEXT_PROMPT);
        followed.call();
        page.show(&until(&followed.test.frames, |message| {
            tool_call_id(message) == CALL_ID
        }));

        let anchor =
            expand_message_in(&Message::user(REWRITTEN.into()), None, CaudraId::generate());
        let parent = anchor.last().map(|item| item.id);
        let copy = expand_message_in(
            &Message::user(NEXT_PROMPT.into()),
            parent,
            CaudraId::generate(),
        );
        followed.stored.replace([anchor, copy].concat());
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Saved { items: 2 },
        );
        followed.stream(CaudraId::generate(), AGAIN);
        page.show(&until(&followed.test.frames, shows(AGAIN)));
        let (late, _frames) = followed.late_tab();

        for page in [&page, &late] {
            let prompts = page
                .texts
                .values()
                .filter(|text| *text == NEXT_PROMPT)
                .count();
            assert_eq!(prompts, 1, "{:#?}", page.order);
        }
    }

    /// R4-X1: a prompt of an image alone shows above the call it led to as
    /// its stored copy then shows in the same place.
    #[test]
    fn an_image_prompt_shows_above_its_call_as_its_stored_copy_does() {
        let mut followed = Followed::new();
        let mut page = Page::default();
        page.show(&followed.follow());
        let (prompt, call) = (CaudraId::generate(), CaudraId::generate());
        followed.prompt(prompt, IMAGE_PLACEHOLDER);
        followed.call();
        page.show(&until(&followed.test.frames, |message| {
            tool_call_id(message) == CALL_ID
        }));
        let prompt_key = key(USER_KEY, prompt);
        let streamed = page.from(&prompt_key);

        let image = ImageSource::new(ImageMediaType::Png, Arc::from(IMAGE_DATA));
        followed.stored.add(
            &Message::user_with_images(String::new(), vec![image]),
            prompt,
        );
        followed.stored.add(
            &Message {
                role: Role::Assistant,
                content: vec![MsgBlock::tool_use(CALL_ID, CALL_TOOL, json!({}))],
                ..Default::default()
            },
            call,
        );
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Saved { items: 3 },
        );
        followed.stream(CaudraId::generate(), AGAIN);
        page.show(&until(&followed.test.frames, shows(AGAIN)));

        let placed = [
            (prompt_key.clone(), IMAGE_PLACEHOLDER.to_owned()),
            (key(TOOL_KEY, CALL_ID), String::new()),
        ];
        assert_eq!(streamed, placed);
        assert_eq!(page.from(&prompt_key)[..2], placed);
    }

    /// R4-X1: a prompt told again while storage lags, as when the terminal
    /// reconnects, shows once, where it first showed.
    #[test]
    fn a_prompt_told_again_shows_once() {
        let mut followed = Followed::new();
        let mut page = Page::default();
        page.show(&followed.follow());
        let (prompt, message) = (CaudraId::generate(), CaudraId::generate());

        followed.prompt(prompt, NEXT_PROMPT);
        followed.call();
        followed.prompt(prompt, NEXT_PROMPT);
        followed.stream(message, FIRST_REPLY);
        page.show(&until(&followed.test.frames, shows(FIRST_REPLY)));

        let prompt_key = key(USER_KEY, prompt);
        assert_eq!(
            page.from(&prompt_key),
            [
                (prompt_key.clone(), NEXT_PROMPT.to_owned()),
                (key(TOOL_KEY, CALL_ID), String::new()),
                (key(AGENT_KEY, message), FIRST_REPLY.to_owned()),
            ]
        );
    }

    /// Storage that no longer starts as what was sent, after a compaction or
    /// a revert, is sent whole again, its first update saying so.
    #[test]
    fn a_stored_conversation_rewritten_under_a_follower_is_sent_again_whole() {
        let mut followed = Followed::new();
        followed.follow();

        let rewritten =
            expand_message_in(&Message::user(REWRITTEN.into()), None, CaudraId::generate());
        followed.stored.replace(rewritten);
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Saved { items: 1 },
        );

        let again = until(&followed.test.frames, shows(REWRITTEN));
        assert_eq!(again.len(), 1, "{again:#?}");
        assert_eq!(mark(&again[0]), json!({ META_RESET: true }));
    }

    /// A connection that reads the session while its turn runs is told the
    /// turn and what it streamed, past what storage holds.
    #[test]
    fn a_connection_joining_mid_turn_is_told_the_turn_and_what_it_streamed() {
        let mut followed = Followed::new();
        followed.follow();
        let message = CaudraId::generate();
        followed.stream(message, STREAMED);
        until(&followed.test.frames, shows(STREAMED));

        let (joining, frames) = followed.test.connect();
        let read = followed.read(SECOND_PROMPT_ID);
        followed.test.server.server.handle_message(joining, read);
        let joined = until(&frames, |message| message["id"] == SECOND_PROMPT_ID);

        let started = joined
            .iter()
            .position(|message| method(message) == TURN_STARTED_METHOD)
            .expect("the running turn is told");
        let streamed = joined
            .iter()
            .position(shows(STREAMED))
            .expect("what the turn streamed is told");
        assert!(started < streamed, "{joined:#?}");
    }

    /// Every tab reading the session shares its one follower, and each is
    /// sent every stored message once: the one there first, brought up with
    /// what storage holds as another joins, and the one that joined.
    #[test]
    fn tabs_share_one_follower_and_each_gets_every_stored_message_once() {
        let mut followed = Followed::new();
        followed.follow();
        let first = followed.stored.reply(FIRST_REPLY);

        let (joining, frames) = followed.test.connect();
        let read = followed.read(SECOND_PROMPT_ID);
        followed.test.server.server.handle_message(joining, read);
        let joined = until(&frames, |message| message["id"] == SECOND_PROMPT_ID);
        assert_eq!(
            joined
                .iter()
                .filter(|&message| shows(FIRST_REPLY)(message))
                .count(),
            1
        );
        let sent = until(&followed.test.frames, shows(FIRST_REPLY));
        assert_eq!(sent.len(), 1, "{sent:#?}");
        assert_eq!(mark(&sent[0]), json!({ META_RETIRE: [first.to_string()] }));
        assert_eq!(followed.test.server.following.followers.len(), 1);

        let second = followed.stored.reply(SECOND_REPLY);
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Saved { items: 3 },
        );
        for frames in [&followed.test.frames, &frames] {
            let sent = until(frames, shows(SECOND_REPLY));
            assert_eq!(sent.len(), 1, "{sent:#?}");
            assert_eq!(mark(&sent[0]), json!({ META_RETIRE: [second.to_string()] }));
        }
    }

    /// A tab that stops reading falls behind alone: the follower never waits
    /// on it, so another tab is streamed everything.
    #[test]
    fn a_tab_that_stops_reading_never_holds_up_another() {
        let mut followed = Followed::new();
        let (slow, _unread) = followed.test.connect_within(SLOW_TAB_BUDGET);
        let read = followed.read(SECOND_PROMPT_ID);
        followed.test.server.server.handle_message(slow, read);
        followed.follow();

        let message = CaudraId::generate();
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::MessageStarted { message },
        );
        for _ in 0..FLOODED_DELTAS {
            let text = "x".repeat(FLOODED_DELTA_BYTES);
            followed.link.publish(
                followed.id,
                0,
                Epoch::default(),
                StreamEvent::Text { message, text },
            );
        }
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Text {
                message,
                text: STREAMED.to_owned(),
            },
        );

        until(&followed.test.frames, shows(STREAMED));
    }

    /// A terminal that hangs up does not free a session whose lease a
    /// process still holds: storage is still followed, and only a free lease
    /// says the session is released.
    #[test]
    fn a_session_is_released_only_once_no_process_holds_its_lease() {
        let mut followed = Followed::new();
        let lease = SessionLease::acquire(&state_dir(), followed.id).unwrap();
        followed.follow();

        drop(followed.link);
        followed.stored.reply(LATER);
        let later = until(&followed.test.frames, shows(LATER));
        followed.stored.reply(LATEST);
        let latest = until(&followed.test.frames, shows(LATEST));
        followed.link = followed.hub.attach(std::process::id()).unwrap();
        followed.link.hold(&[followed.id], &[]);
        followed.link.begin(followed.id, 0);
        followed.stream(CaudraId::generate(), AGAIN);
        let again = until(&followed.test.frames, shows(AGAIN));
        let released = |message: &Value| mark(message) == json!({ META_HOLDER: null });
        assert!(
            !later.iter().chain(&latest).chain(&again).any(released),
            "{later:#?} {latest:#?} {again:#?}"
        );

        let sid = followed.sid();
        drop(followed.link);
        drop(lease);
        let ended = until(&followed.test.frames, released);
        assert_eq!(
            ended.last().unwrap()["params"][SESSION_ID_FIELD],
            sid.0.as_ref()
        );
        assert!(
            ended
                .iter()
                .any(|message| method(message) == TURN_ENDED_METHOD),
            "the turn that never ended ends with the release: {ended:#?}"
        );
    }

    /// R4-X2: once the terminal streaming a session is found not to hold
    /// its lease, the turn it streamed ends and every tab is shown the
    /// session as storage holds it, whole, and nothing it streams after.
    #[test]
    fn a_revoked_terminal_gives_way_to_what_storage_holds() {
        let mut followed = Followed::new();
        followed.follow();
        followed.stream(CaudraId::generate(), STREAMED);
        until(&followed.test.frames, shows(STREAMED));

        followed.link.revoke(&[followed.id]);
        let reset = until(&followed.test.frames, |message| {
            mark(message) == json!({ META_RESET: true })
        });
        followed.stream(CaudraId::generate(), STREAMED_LATE);
        followed.link.hold(&[followed.id], &[]);
        followed.link.begin(followed.id, 0);
        followed.stream(CaudraId::generate(), AGAIN);
        let after = until(&followed.test.frames, shows(AGAIN));

        assert!(
            reset
                .iter()
                .any(|message| method(message) == TURN_ENDED_METHOD),
            "{reset:#?}"
        );
        assert!(!after.iter().any(shows(STREAMED_LATE)), "{after:#?}");
    }

    /// R5-Y1: a terminal that loses the session while its follower's queue
    /// is full still ends the turn it streamed and gives way to what
    /// storage holds, and none of what it streamed before shows after.
    #[test]
    fn a_revocation_past_a_full_queue_still_resets_and_ends_the_turn() {
        let mut followed = Followed::new();
        followed.follow();
        let flooded = CaudraId::generate();
        followed.stream(flooded, STREAMED);
        until(&followed.test.frames, shows(STREAMED));

        for _ in 0..PAST_THE_QUEUE {
            followed.link.publish(
                followed.id,
                0,
                Epoch::default(),
                StreamEvent::Text {
                    message: flooded,
                    text: FLOODED.to_owned(),
                },
            );
        }
        followed.link.revoke(&[followed.id]);
        let reset = until(&followed.test.frames, |message| {
            mark(message) == json!({ META_RESET: true })
        });
        let other = followed.hub.attach(std::process::id()).unwrap();
        other.hold(&[followed.id], &[]);
        other.begin(followed.id, 0);
        let again = CaudraId::generate();
        other.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::MessageStarted { message: again },
        );
        other.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Text {
                message: again,
                text: AGAIN.to_owned(),
            },
        );
        let after = until(&followed.test.frames, shows(AGAIN));

        assert!(
            reset
                .iter()
                .any(|message| method(message) == TURN_ENDED_METHOD),
            "{:#?}",
            reset
                .iter()
                .filter(|message| !shows(FLOODED)(message))
                .collect::<Vec<_>>()
        );
        assert!(
            !after.iter().any(shows(FLOODED)),
            "{} flooded deltas shown after the reset",
            after
                .iter()
                .filter(|message| shows(FLOODED)(message))
                .count()
        );
    }

    /// R5-Y1: a terminal that takes the session from the one streaming it
    /// ends the turn that one streamed, every tab giving way to what storage
    /// holds, before it streams its own; the one before streams nothing
    /// more.
    #[test]
    fn a_terminal_taking_the_session_drops_what_the_one_before_streamed() {
        let mut followed = Followed::new();
        followed.follow();
        followed.stream(CaudraId::generate(), STREAMED);
        until(&followed.test.frames, shows(STREAMED));

        let taking = followed.hub.attach(std::process::id() + 1).unwrap();
        taking.hold(&[followed.id], &[]);
        taking.begin(followed.id, 0);
        let reset = until(&followed.test.frames, |message| {
            mark(message) == json!({ META_RESET: true })
        });
        followed.stream(CaudraId::generate(), STREAMED_LATE);
        let again = CaudraId::generate();
        taking.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::MessageStarted { message: again },
        );
        taking.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Text {
                message: again,
                text: AGAIN.to_owned(),
            },
        );
        let after = until(&followed.test.frames, shows(AGAIN));

        assert!(
            reset
                .iter()
                .any(|message| method(message) == TURN_ENDED_METHOD),
            "{reset:#?}"
        );
        assert!(!after.iter().any(shows(STREAMED_LATE)), "{after:#?}");
        assert_eq!(taking.followed(), [followed.id]);
        assert!(followed.link.followed().is_empty());
    }

    /// R5-Y5: a terminal that loses the session while storage cannot be
    /// read keeps back what storage was last read to hold: the terminal
    /// that takes it over telling a stored prompt again does not show it
    /// again.
    #[test]
    fn a_failed_read_after_a_revocation_keeps_back_what_storage_held() {
        let mut followed = Followed::new();
        followed.follow();
        let prompt = CaudraId::generate();
        followed
            .stored
            .add(&Message::user(NEXT_PROMPT.into()), prompt);
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Saved { items: 2 },
        );
        followed.stream(CaudraId::generate(), STREAMED);
        until(&followed.test.frames, shows(STREAMED));
        Session::<HistoryItem, TokenUsage, ToolOutput>::delete(followed.id, &state_dir()).unwrap();

        followed.link.revoke(&[followed.id]);
        let taking = followed.hub.attach(std::process::id()).unwrap();
        taking.hold(&[followed.id], &[]);
        taking.begin(followed.id, 0);
        taking.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Prompt {
                message: prompt,
                text: NEXT_PROMPT.to_owned(),
            },
        );
        let again = CaudraId::generate();
        taking.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::MessageStarted { message: again },
        );
        taking.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Text {
                message: again,
                text: AGAIN.to_owned(),
            },
        );
        let after = until(&followed.test.frames, shows(AGAIN));

        assert!(!after.iter().any(shows(NEXT_PROMPT)), "{after:#?}");
    }

    impl Followed {
        /// Stores the session as a compaction leaves it: an anchor that
        /// supersedes what it sums up, then a copy of `prompt` under a new
        /// id, and says the epoch that is.
        fn compact(&mut self, prompt: &str) -> Epoch {
            let mut anchor =
                expand_message_in(&Message::user(REWRITTEN.into()), None, CaudraId::generate());
            anchor[0].supersedes = self.stored.session.messages().last().map(|item| item.id);
            let parent = anchor.last().map(|item| item.id);
            let copy =
                expand_message_in(&Message::user(prompt.into()), parent, CaudraId::generate());
            self.stored.session.meta.rewrite_generation += 1;
            self.stored.replace([anchor, copy].concat());
            self.link.publish(
                self.id,
                0,
                Epoch::default(),
                StreamEvent::Saved { items: 2 },
            );
            Epoch(self.stored.session.meta.rewrite_generation)
        }

        /// Hangs up the terminal and has a new one hold the session.
        fn reconnect(&mut self) {
            self.link = self.hub.attach(std::process::id()).unwrap();
            self.link.hold(&[self.id], &[]);
            self.link.begin(self.id, 0);
        }
    }

    /// R6-Z1: once storage holds a rewrite, what the terminal observed
    /// before it is stale however late it comes: the prompt under the id
    /// the compaction replaced never shows, in the tab that follows or in
    /// one opened after, and its copy shows once.
    #[test]
    fn what_was_observed_before_a_stored_rewrite_never_shows() {
        let mut followed = Followed::new();
        let mut page = Page::default();
        page.show(&followed.follow());
        let (old, message) = (CaudraId::generate(), CaudraId::generate());

        let epoch = followed.compact(NEXT_PROMPT);
        followed.prompt(old, NEXT_PROMPT);
        followed.link.publish(
            followed.id,
            0,
            epoch,
            StreamEvent::MessageStarted { message },
        );
        followed.link.publish(
            followed.id,
            0,
            epoch,
            StreamEvent::Text {
                message,
                text: AGAIN.to_owned(),
            },
        );
        page.show(&until(&followed.test.frames, shows(AGAIN)));
        let (late, _frames) = followed.late_tab();

        for page in [&page, &late] {
            assert!(
                !page.texts.contains_key(&key(USER_KEY, old)),
                "{:#?}",
                page.order
            );
            let prompts = page
                .texts
                .values()
                .filter(|text| *text == NEXT_PROMPT)
                .count();
            assert_eq!(prompts, 1, "{:#?}", page.order);
        }
    }

    /// An id that sorts above every id minted from now on, as one minted
    /// on a clock running ahead of this one does.
    fn ahead_of_the_clock() -> CaudraId {
        let mut bytes = *CaudraId::generate().as_bytes();
        bytes[0] = u8::MAX;
        CaudraId::from_bytes(bytes)
    }

    #[test]
    fn revert_in_fresh_process() {
        let Some(path) = env::var_os(REVERT_STORAGE_ENV) else {
            return;
        };
        let storage = StateDir::from_path(PathBuf::from(path));
        let id = env::var(REVERT_SESSION_ENV).unwrap().parse().unwrap();
        let target = env::var(REVERT_HEAD_ENV).unwrap().parse().unwrap();
        assert!(target > CaudraId::generate());
        let mut session: Session<HistoryItem, TokenUsage, ToolOutput> =
            SessionDatabase::open_read_only(&storage)
                .unwrap()
                .load(id)
                .unwrap();
        session.set_conversation_state(
            Some(target),
            Some(PendingConversationRevert {
                original_head: session.messages().last().map(|item| item.id),
                target_head: Some(target),
                file_status: None,
            }),
        );
        session.save(&storage).unwrap();
    }

    /// R7-W3: a revert made after a compaction whose anchor's id sorts above
    /// any this process mints still fences what the terminal said before
    /// it: the rewrite is counted, not dated.
    #[test]
    fn a_revert_fences_what_came_before_it_whatever_order_its_ids_sort_in() {
        let mut followed = Followed::new();
        let mut anchor =
            expand_message_in(&Message::user(REWRITTEN.into()), None, CaudraId::generate());
        anchor[0].id = ahead_of_the_clock();
        anchor[0].supersedes = followed
            .stored
            .session
            .messages()
            .last()
            .map(|item| item.id);
        let target = anchor[0].id;
        followed.stored.session.meta.rewrite_generation += 1;
        followed.stored.replace(anchor);
        followed.stored.reply(FIRST_REPLY);
        followed.follow();
        let message = CaudraId::generate();
        let compacted = Epoch(followed.stored.session.meta.rewrite_generation);
        followed.link.publish(
            followed.id,
            0,
            compacted,
            StreamEvent::MessageStarted { message },
        );

        let child = ProcessCommand::new(env::current_exe().unwrap())
            .args(["--exact", REVERT_CHILD, "--nocapture"])
            .env(REVERT_STORAGE_ENV, state_dir().path())
            .env(REVERT_SESSION_ENV, followed.id.to_string())
            .env(REVERT_HEAD_ENV, target.to_string())
            .output()
            .unwrap();
        assert!(child.status.success(), "{child:?}");
        followed.stored.session = SessionDatabase::open_read_only(&state_dir())
            .unwrap()
            .load(followed.id)
            .unwrap();
        let reverted = Epoch(followed.stored.session.meta.rewrite_generation);
        followed
            .link
            .publish(followed.id, 0, reverted, StreamEvent::Saved { items: 1 });
        followed.link.publish(
            followed.id,
            0,
            compacted,
            StreamEvent::Text {
                message,
                text: STREAMED_LATE.to_owned(),
            },
        );
        let again = CaudraId::generate();
        followed.link.publish(
            followed.id,
            0,
            reverted,
            StreamEvent::MessageStarted { message: again },
        );
        followed.link.publish(
            followed.id,
            0,
            reverted,
            StreamEvent::Text {
                message: again,
                text: AGAIN.to_owned(),
            },
        );
        let after = until(&followed.test.frames, shows(AGAIN));

        assert!(reverted > compacted);
        assert!(!after.iter().any(shows(STREAMED_LATE)), "{after:#?}");
    }

    /// R7-W3: storage saved again by a build that drops the count reads as
    /// an older epoch than the follower holds; it shows the session whole
    /// as stored and takes that epoch, so what the terminal streams in it
    /// shows rather than every later event being dropped.
    #[test]
    fn a_save_that_drops_the_count_lets_following_resume() {
        const COUNTED: u64 = 2;
        let mut followed = Followed::new();
        followed.stored.session.meta.rewrite_generation = COUNTED;
        followed.stored.reply(FIRST_REPLY);
        followed.follow();

        let mut old_meta = serde_json::to_value(&followed.stored.session.meta).unwrap();
        old_meta
            .as_object_mut()
            .unwrap()
            .remove(REWRITE_GENERATION_FIELD)
            .unwrap();
        followed.stored.session.meta = serde_json::from_value(old_meta).unwrap();
        followed.stored.reply(SECOND_REPLY);
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Saved { items: 1 },
        );
        let reset = until(&followed.test.frames, |message| {
            mark(message) == json!({ META_RESET: true })
        });
        followed.link.publish(
            followed.id,
            0,
            Epoch(COUNTED),
            StreamEvent::Text {
                message: CaudraId::generate(),
                text: STREAMED_LATE.to_owned(),
            },
        );
        followed.link.publish(
            followed.id,
            0,
            Epoch(COUNTED),
            StreamEvent::Saved { items: 1 },
        );
        followed.stream(CaudraId::generate(), AGAIN);
        let streamed = until(&followed.test.frames, shows(AGAIN));

        assert!(reset.last().is_some_and(shows(PROMPT_TEXT)), "{reset:#?}");
        assert!(!streamed.iter().any(shows(STREAMED_LATE)), "{streamed:#?}");
        assert!(
            streamed
                .iter()
                .any(|message| method(message) == TURN_STARTED_METHOD),
            "{streamed:#?}"
        );
    }

    #[test]
    fn a_stored_compaction_copy_retires_the_finished_tool_message() {
        let mut followed = Followed::new();
        let mut page = Page::default();
        page.show(&followed.follow());
        let message = CaudraId::generate();
        followed.stream(message, STREAMED);
        followed.call();
        page.show(&until(&followed.test.frames, |message| {
            tool_call_id(message) == CALL_ID
        }));

        let mut originals = followed.stored.session.messages().to_vec();
        originals.extend(expand_message_in(
            &Message {
                role: Role::Assistant,
                content: vec![
                    MsgBlock::Text {
                        text: STREAMED.into(),
                    },
                    MsgBlock::tool_use(CALL_ID, CALL_TOOL, json!({})),
                ],
                ..Default::default()
            },
            originals.last().map(|item| item.id),
            message,
        ));
        originals.extend(expand_message_in(
            &Message {
                role: Role::User,
                content: vec![MsgBlock::ToolResult {
                    tool_use_id: CALL_ID.into(),
                    content: CALL_RESULT.into(),
                    is_error: false,
                    output_ref: None,
                }],
                ..Default::default()
            },
            originals.last().map(|item| item.id),
            CaudraId::generate(),
        ));
        let mut history = History::restored(originals.clone()).unwrap();
        let superseded = history.item_at_message_boundary(1);
        let tail = history.as_slice()[1..].to_vec();
        history.replace_superseding(
            [vec![Message::synthetic(REWRITTEN.into())], tail].concat(),
            superseded,
        );
        followed.stored.session.meta.rewrite_generation = history.rewrite_generation();
        followed.stored.session.meta.history_head =
            history.active_items().last().map(|item| item.id);
        originals.extend_from_slice(history.active_items());
        followed.stored.replace(originals);
        followed.link.publish(
            followed.id,
            0,
            Epoch(history.rewrite_generation()),
            StreamEvent::Saved { items: 1 },
        );
        page.show(&until(&followed.test.frames, |message| {
            message["params"]["update"]["status"] == json!(ToolCallStatus::Completed)
        }));
        let (late, _frames) = followed.late_tab();

        for page in [&page, &late] {
            assert!(
                !page.texts.contains_key(&key(AGENT_KEY, message)),
                "{:#?}",
                page.order
            );
            assert_eq!(
                page.texts.values().filter(|text| *text == STREAMED).count(),
                1,
                "{:#?}",
                page.texts
            );
        }
    }

    #[test]
    fn a_failed_revoke_read_is_retried_without_another_storage_change() {
        smol::block_on(async {
            let followed = Followed::new();
            let mut follower = followed.follower();
            assert!(follower.catch_up().await);
            let recreation = Session::<HistoryItem, TokenUsage, ToolOutput>::delete_for_recreation(
                followed.id,
                &state_dir(),
                None,
            )
            .unwrap();
            follower.revoked().await;
            followed.stored.restore(&recreation);
            follower.replay_retry.as_mut().unwrap().0 = Instant::now();
            follower.tick().await;
            assert!(follower.replay_retry.is_none());
            assert!(follower.stored.spans.is_some());
        });
    }

    #[test]
    fn storage_increase_does_not_certify_a_replacement_load() {
        smol::block_on(async {
            const COUNTED: u64 = 2;
            let mut followed = Followed::new();
            let mut follower = followed.follower();
            followed.stored.session.meta.rewrite_generation = COUNTED;
            followed.stored.reply(FIRST_REPLY);
            assert!(follower.catch_up().await);
            followed.stored.session.meta.rewrite_generation = 0;
            followed.stored.reply(SECOND_REPLY);
            assert!(follower.catch_up().await);
            assert!(follower.storage_fenced);
            followed.stored.session.meta.rewrite_generation = 1;
            followed.stored.reply(LATEST);
            assert!(follower.catch_up().await);
            assert!(follower.storage_fenced);
            let message = CaudraId::generate();
            follower
                .stream(Epoch(COUNTED), StreamEvent::MessageStarted { message })
                .await;
            assert!(follower.in_flight.replay().is_empty());
            const REPLACEMENT: u64 = 1;
            followed.link.begin(followed.id, REPLACEMENT);
            assert!(follower.subscription.take_revoked());
            follower.revoked().await;
            assert!(!follower.storage_fenced);
            for event in [
                StreamEvent::MessageStarted { message },
                StreamEvent::Saved { items: 1 },
                StreamEvent::Gap,
            ] {
                followed.link.publish(followed.id, 0, Epoch(COUNTED), event);
            }
            let replacement = CaudraId::generate();
            followed.link.publish(
                followed.id,
                REPLACEMENT,
                Epoch(1),
                StreamEvent::MessageStarted {
                    message: replacement,
                },
            );
            while let Ok(told) = follower.subscription.events().try_recv() {
                if let Some(FollowEvent::Stream(epoch, event)) = follower.subscription.current(told)
                {
                    follower.stream(epoch, event).await;
                }
            }
            assert_eq!(follower.epoch, Epoch(1));
            assert_eq!(
                follower.in_flight.replay(),
                vec![StreamEvent::MessageStarted {
                    message: replacement
                }]
            );
        });
    }

    #[test_case(false; "available_queue")]
    #[test_case(true; "full_queue")]
    fn a_lease_read_is_fenced_by_an_ownership_revision(full: bool) {
        smol::block_on(async {
            const REPLACEMENT: u64 = 1;
            let followed = Followed::new();
            let mut follower = followed.follower();
            follower.catch_up().await;
            until(&followed.test.frames, shows(PROMPT_TEXT));
            if full {
                for _ in 0..PAST_THE_QUEUE {
                    followed
                        .link
                        .publish(followed.id, 0, Epoch::default(), StreamEvent::Gap);
                }
            }
            followed.link.hold(&[], &[]);
            let (entered, waiting) = flume::bounded(1);
            let (resume, gate) = flume::bounded(1);
            follower.reads.final_lease = Some((entered, gate));
            future::zip(follower.release(), async {
                waiting.recv_async().await.unwrap();
                followed.link.hold(&[followed.id], &[]);
                followed.link.begin(followed.id, REPLACEMENT);
                followed.link.revoke(&[followed.id]);
                resume.send(()).unwrap();
            })
            .await;
            while let Ok(told) = follower.subscription.events().try_recv() {
                follower.event(told).await;
            }
            followed
                .test
                .server
                .outbound
                .respond(PROMPT_ID.into(), ext_response(&json!({})));
            let updates = until(&followed.test.frames, |message| message["id"] == PROMPT_ID);
            assert!(
                !updates
                    .iter()
                    .any(|message| mark(message) == json!({ META_HOLDER: null })),
                "{updates:#?}"
            );
            assert!(follower.ownership != Ownership::Released);
        });
    }

    #[test_case(true; "sampled_p_then_q")]
    #[test_case(false; "sampled_none_then_q")]
    fn lease_rechecks_converge_after_a_delayed_final_read(sampled_holder: bool) {
        smol::block_on(async {
            let followed = Followed::new();
            let mut follower = followed.follower();
            follower.catch_up().await;
            until(&followed.test.frames, shows(PROMPT_TEXT));
            followed.link.hold(&[], &[]);
            follower.turn_open = true;
            let mut old = sampled_holder.then(|| LeaseOnly::acquire(followed.id));
            let (entered, waiting) = flume::bounded(1);
            let (resume, gate) = flume::bounded(1);
            follower.reads.final_lease = Some((entered, gate));
            let (_, new) = future::zip(follower.release(), async {
                waiting.recv_async().await.unwrap();
                drop(old.take());
                let new = LeaseOnly::acquire(followed.id);
                resume.send(()).unwrap();
                new
            })
            .await;
            let connection = ConnectionId::next();
            let (outbound, frames) = Outbound::connection(connection, usize::MAX, usize::MAX);
            follower
                .join(
                    Join {
                        caller: Caller {
                            connection,
                            request: SECOND_PROMPT_ID.into(),
                        },
                        reserved: outbound.reserve_load().unwrap(),
                        outbound: outbound.clone(),
                        cwd: project_dir().into(),
                    },
                    0,
                )
                .await;
            for _ in 0..2 {
                follower.recheck_ownership().await;
                while let Ok(told) = follower.subscription.events().try_recv() {
                    follower.event(told).await;
                }
            }
            for (outbound, frames) in [
                (&followed.test.server.outbound, &followed.test.frames),
                (&outbound, &frames.queue),
            ] {
                outbound.respond(UNSTORED_READ_ID.into(), ext_response(&json!({})));
                let updates = until(frames, |message| message["id"] == UNSTORED_READ_ID);
                let owners: Vec<_> = updates
                    .iter()
                    .filter_map(|message| mark(message).get(META_HOLDER).cloned())
                    .collect();
                assert_eq!(
                    owners.last(),
                    Some(&json!({ "pid": new.0.id(), "takeOver": RELEASE_SUPPORTED })),
                    "{updates:#?}"
                );
                assert!(
                    updates
                        .iter()
                        .filter(|message| method(message) == TURN_ENDED_METHOD)
                        .count()
                        <= 1
                );
            }
        });
    }

    #[test_case(false; "ordered_transition")]
    #[test_case(true; "joining_tab")]
    fn ownership_snapshots_restore_take_over_after_an_unknown_holder(joining: bool) {
        smol::block_on(async {
            let followed = Followed::new();
            let mut follower = followed.follower();
            let pid = std::process::id();
            for holder in [Some(pid), None, Some(pid)] {
                follower.set_ownership(Ownership::Held(holder));
            }
            let connection = ConnectionId::next();
            let (outbound, frames) = Outbound::connection(connection, usize::MAX, usize::MAX);
            if joining {
                follower
                    .join(
                        Join {
                            caller: Caller {
                                connection,
                                request: SECOND_PROMPT_ID.into(),
                            },
                            reserved: outbound.reserve_load().unwrap(),
                            outbound: outbound.clone(),
                            cwd: project_dir().into(),
                        },
                        0,
                    )
                    .await;
            }
            let (outbound, frames) = if joining {
                (&outbound, &frames.queue)
            } else {
                (&followed.test.server.outbound, &followed.test.frames)
            };
            outbound.respond(UNSTORED_READ_ID.into(), ext_response(&json!({})));
            let updates = until(frames, |message| message["id"] == UNSTORED_READ_ID);
            let owners: Vec<_> = updates
                .iter()
                .filter_map(|message| mark(message).get(META_HOLDER).cloned())
                .collect();
            let known = json!({ "pid": pid, "takeOver": RELEASE_SUPPORTED });
            let expected = if joining {
                vec![known]
            } else {
                vec![
                    known.clone(),
                    json!({ "pid": null, "takeOver": false }),
                    known,
                ]
            };
            assert_eq!(owners, expected);
        });
    }

    #[test]
    fn a_processed_revocation_reconciles_ownership_before_the_next_tick() {
        smol::block_on(async {
            let followed = Followed::new();
            let mut follower = followed.follower();
            follower.catch_up().await;
            until(&followed.test.frames, shows(PROMPT_TEXT));
            follower.tick().await;
            assert!(follower.lease_checked.is_some());
            let lease = LeaseOnly::acquire(followed.id);
            followed.link.revoke(&[followed.id]);
            assert!(follower.subscription.take_revoked());
            follower.revoked().await;
            let connection = ConnectionId::next();
            let (outbound, frames) = Outbound::connection(connection, usize::MAX, usize::MAX);
            follower
                .join(
                    Join {
                        caller: Caller {
                            connection,
                            request: SECOND_PROMPT_ID.into(),
                        },
                        reserved: outbound.reserve_load().unwrap(),
                        outbound: outbound.clone(),
                        cwd: project_dir().into(),
                    },
                    0,
                )
                .await;
            while let Ok(told) = follower.subscription.events().try_recv() {
                follower.event(told).await;
            }
            for (outbound, frames) in [
                (&followed.test.server.outbound, &followed.test.frames),
                (&outbound, &frames.queue),
            ] {
                outbound.respond(UNSTORED_READ_ID.into(), ext_response(&json!({})));
                let updates = until(frames, |message| message["id"] == UNSTORED_READ_ID);
                let owners: Vec<_> = updates
                    .iter()
                    .filter_map(|message| mark(message).get(META_HOLDER).cloned())
                    .collect();
                assert_eq!(
                    owners.last(),
                    Some(&json!({ "pid": lease.0.id(), "takeOver": RELEASE_SUPPORTED })),
                    "{updates:#?}"
                );
            }
        });
    }

    #[test]
    fn lease_rechecks_replace_a_streaming_holder_for_both_tabs_without_a_begin() {
        smol::block_on(async {
            let followed = Followed::new();
            let mut follower = followed.follower();
            follower.catch_up().await;
            until(&followed.test.frames, shows(PROMPT_TEXT));
            follower
                .stream(
                    Epoch::default(),
                    StreamEvent::Text {
                        message: CaudraId::generate(),
                        text: STREAMED.to_owned(),
                    },
                )
                .await;
            until(&followed.test.frames, shows(STREAMED));
            followed.link.hold(&[], &[]);
            let lease = LeaseOnly::acquire(followed.id);
            let connection = ConnectionId::next();
            let (outbound, frames) = Outbound::connection(connection, usize::MAX, usize::MAX);
            follower
                .join(
                    Join {
                        caller: Caller {
                            connection,
                            request: SECOND_PROMPT_ID.into(),
                        },
                        reserved: outbound.reserve_load().unwrap(),
                        outbound: outbound.clone(),
                        cwd: project_dir().into(),
                    },
                    0,
                )
                .await;
            let before = follower.subscription.ownership_revision();
            follower.tick().await;
            assert!(follower.subscription.ownership_revision() > before);
            let reconciled = follower.subscription.ownership_revision();
            follower.recheck_ownership().await;
            assert_eq!(follower.subscription.ownership_revision(), reconciled);
            while let Ok(told) = follower.subscription.events().try_recv() {
                follower.event(told).await;
            }
            for (outbound, frames) in [
                (&followed.test.server.outbound, &followed.test.frames),
                (&outbound, &frames.queue),
            ] {
                outbound.respond(UNSTORED_READ_ID.into(), ext_response(&json!({})));
                let updates = until(frames, |message| message["id"] == UNSTORED_READ_ID);
                let owners: Vec<_> = updates
                    .iter()
                    .filter_map(|message| mark(message).get(META_HOLDER).cloned())
                    .collect();
                assert_eq!(
                    owners.last(),
                    Some(&json!({ "pid": lease.0.id(), "takeOver": RELEASE_SUPPORTED })),
                    "{updates:#?}"
                );
                assert_eq!(
                    owners
                        .iter()
                        .filter(|owner| **owner
                            == json!({ "pid": lease.0.id(), "takeOver": RELEASE_SUPPORTED }))
                        .count(),
                    1
                );
            }
        });
    }

    #[test]
    fn lease_rechecks_restore_a_released_session() {
        smol::block_on(async {
            let followed = Followed::new();
            let mut follower = followed.follower();
            follower.catch_up().await;
            until(&followed.test.frames, shows(PROMPT_TEXT));
            followed.link.hold(&[], &[]);
            follower.release().await;
            until(&followed.test.frames, |message| {
                mark(message) == json!({ META_HOLDER: null })
            });
            let lease = LeaseOnly::acquire(followed.id);
            follower.tick().await;
            while let Ok(told) = follower.subscription.events().try_recv() {
                follower.event(told).await;
            }
            followed
                .test
                .server
                .outbound
                .respond(PROMPT_ID.into(), ext_response(&json!({})));
            let updates = until(&followed.test.frames, |message| message["id"] == PROMPT_ID);
            assert!(updates.iter().any(|message| mark(message) == json!({ META_HOLDER: { "pid": lease.0.id(), "takeOver": RELEASE_SUPPORTED } })), "{updates:#?}");
            assert!(
                !updates
                    .iter()
                    .any(|message| method(message) == TURN_ENDED_METHOD)
            );
        });
    }

    #[test_case(false, false; "same_terminal_after_lease_read")]
    #[test_case(true, false; "another_terminal_after_lease_read")]
    #[test_case(false, true; "same_terminal_during_storage_read")]
    #[test_case(true, true; "another_terminal_during_storage_read")]
    fn a_release_read_cannot_overwrite_a_replacement_holder(
        another_terminal: bool,
        during_storage: bool,
    ) {
        smol::block_on(async {
            const REPLACEMENT: u64 = 1;
            const OTHER_PID: u32 = 4242;
            let followed = Followed::new();
            let mut follower = followed.follower();
            assert!(follower.catch_up().await);
            let mut updates = until(&followed.test.frames, shows(PROMPT_TEXT));
            follower.turn_open = true;
            followed.link.hold(&[], &[]);
            let pid = if another_terminal {
                OTHER_PID
            } else {
                std::process::id()
            };
            let replacement = followed.hub.attach(pid).unwrap();
            let (lease_entered, lease_wait) = flume::bounded(1);
            let (lease_resume, lease_gate) = flume::bounded(1);
            let (storage_entered, storage_wait) = flume::bounded(1);
            let (storage_resume, storage_gate) = flume::bounded(1);
            follower.reads = ReadGates {
                lease: Some((lease_entered, lease_gate)),
                storage: during_storage.then_some((storage_entered, storage_gate)),
                ..ReadGates::default()
            };
            future::zip(follower.tick(), async {
                lease_wait.recv_async().await.unwrap();
                if !during_storage {
                    replacement.hold(&[followed.id], &[]);
                    replacement.begin(followed.id, REPLACEMENT);
                }
                lease_resume.send(()).unwrap();
                if during_storage {
                    storage_wait.recv_async().await.unwrap();
                    replacement.hold(&[followed.id], &[]);
                    replacement.begin(followed.id, REPLACEMENT);
                    storage_resume.send(()).unwrap();
                }
            })
            .await;
            while let Ok(told) = follower.subscription.events().try_recv() {
                follower.event(told).await;
            }
            followed
                .test
                .server
                .outbound
                .respond(PROMPT_ID.into(), ext_response(&json!({})));
            updates.extend(until(&followed.test.frames, |message| {
                message["id"] == PROMPT_ID
            }));
            let owners: Vec<_> = updates
                .iter()
                .filter_map(|message| mark(message).get(META_HOLDER).cloned())
                .collect();
            assert_eq!(
                owners.last(),
                Some(&json!({ "pid": pid, "takeOver": RELEASE_SUPPORTED })),
                "{updates:#?}"
            );
            assert!(!owners.contains(&Value::Null), "{updates:#?}");
            assert!(
                follower.turn_open,
                "a stale release must not end the replacement turn"
            );
        });
    }

    #[test]
    fn a_release_rechecks_a_lease_reacquired_without_a_begin() {
        smol::block_on(async {
            let followed = Followed::new();
            let mut follower = followed.follower();
            assert!(follower.catch_up().await);
            let mut updates = until(&followed.test.frames, shows(PROMPT_TEXT));
            followed.link.hold(&[], &[]);
            follower.turn_open = true;
            let (entered, waiting) = flume::bounded(1);
            let (resume, gate) = flume::bounded(1);
            follower.reads.storage = Some((entered, gate));
            let (_, lease) = future::zip(follower.release(), async {
                waiting.recv_async().await.unwrap();
                let lease = SessionLease::acquire(&state_dir(), followed.id).unwrap();
                resume.send(()).unwrap();
                lease
            })
            .await;
            followed
                .test
                .server
                .outbound
                .respond(PROMPT_ID.into(), ext_response(&json!({})));
            updates.extend(until(&followed.test.frames, |message| {
                message["id"] == PROMPT_ID
            }));
            assert!(
                !updates
                    .iter()
                    .any(|message| mark(message) == json!({ META_HOLDER: null })),
                "{updates:#?}"
            );
            assert!(follower.turn_open);
            drop(lease);
        });
    }

    #[test]
    fn a_tab_joining_after_release_receives_the_current_ownership() {
        let mut followed = Followed::new();
        followed.follow();
        let (joining, frames) = followed.test.connect();
        let delayed_read = followed.read(SECOND_PROMPT_ID);
        followed.link.hold(&[], &[]);
        until(&followed.test.frames, |message| {
            mark(message) == json!({ META_HOLDER: null })
        });
        followed
            .test
            .server
            .server
            .handle_message(joining, delayed_read);
        let joined = until(&frames, |message| message["id"] == SECOND_PROMPT_ID);
        assert!(
            joined
                .iter()
                .any(|message| mark(message) == json!({ META_HOLDER: null })),
            "{joined:#?}"
        );
    }

    #[test]
    fn a_replacement_load_restores_the_holder_on_an_ordered_update() {
        smol::block_on(async {
            const REPLACEMENT: u64 = 1;
            let followed = Followed::new();
            let mut follower = followed.follower();
            assert!(follower.catch_up().await);
            until(&followed.test.frames, shows(PROMPT_TEXT));
            followed.link.hold(&[], &[]);
            follower.release().await;
            until(&followed.test.frames, |message| {
                mark(message) == json!({ META_HOLDER: null })
            });
            followed.link.hold(&[followed.id], &[]);
            followed.link.begin(followed.id, REPLACEMENT);
            assert!(follower.subscription.take_revoked());
            follower.revoked().await;
            let updates = until(&followed.test.frames, shows(PROMPT_TEXT));
            assert!(
                updates.iter().any(|message| mark(message)
                    == json!({ META_HOLDER: { "pid": std::process::id(), "takeOver": RELEASE_SUPPORTED } })),
                "{updates:#?}"
            );
            assert!(follower.ownership != Ownership::Released);
        });
    }

    #[test]
    fn an_event_dequeued_before_begin_cannot_establish_the_replacement_load() {
        smol::block_on(async {
            const REPLACEMENT: u64 = 1;
            const STALE: Epoch = Epoch(2);
            let followed = Followed::new();
            let mut follower = followed.follower();
            assert!(follower.catch_up().await);
            let message = CaudraId::generate();
            followed.link.publish(
                followed.id,
                0,
                STALE,
                StreamEvent::MessageStarted { message },
            );
            let told = follower.subscription.events().try_recv().unwrap();
            let Some(FollowEvent::Stream(epoch, event)) = follower.subscription.current(told)
            else {
                panic!("the old load's event was current before the replacement");
            };
            followed.link.begin(followed.id, REPLACEMENT);
            follower.stream(epoch, event).await;
            assert!(follower.in_flight.replay().is_empty());
            assert_eq!(follower.epoch, Epoch::default());
        });
    }

    #[test]
    fn replay_retries_back_off_until_storage_changes_or_recovers() {
        smol::block_on(async {
            const NOT_DUE: Duration = Duration::from_secs(60);
            const FAILURES: usize = 8;
            let followed = Followed::new();
            let mut follower = followed.follower();
            assert!(follower.catch_up().await);
            let recreation = Session::<HistoryItem, TokenUsage, ToolOutput>::delete_for_recreation(
                followed.id,
                &state_dir(),
                None,
            )
            .unwrap();
            follower.revoked().await;
            let mut expected = POLL_INTERVAL;
            for _ in 0..FAILURES {
                let retry = follower.replay_retry.as_mut().unwrap();
                assert_eq!(retry.1, expected);
                retry.0 = Instant::now() + NOT_DUE;
                let waiting = follower.replay_retry;
                follower.tick().await;
                assert_eq!(follower.replay_retry, waiting);
                follower.replay_retry.as_mut().unwrap().0 = Instant::now();
                follower.tick().await;
                expected = (expected * 2).min(REPLAY_RETRY_MAX);
            }
            assert_eq!(follower.replay_retry.unwrap().1, REPLAY_RETRY_MAX);
            follower.watching.changed.store(true, Ordering::Release);
            follower.tick().await;
            assert_eq!(follower.replay_retry.unwrap().1, POLL_INTERVAL);
            followed.stored.restore(&recreation);
            follower.watching.changed.store(true, Ordering::Release);
            follower.tick().await;
            assert!(follower.replay_retry.is_none());
        });
    }

    /// R6-Z3: a terminal that reconnects mid-turn tells again its prompt,
    /// the message streaming and the call still running; every tab, the
    /// one that saw it all and one opened after, then shows the same order
    /// with the call once.
    #[test]
    fn a_reconnect_mid_turn_shows_the_same_order_in_every_tab_without_duplicates() {
        let mut followed = Followed::new();
        let mut page = Page::default();
        page.show(&followed.follow());
        let (prompt, message) = (CaudraId::generate(), CaudraId::generate());
        followed.prompt(prompt, NEXT_PROMPT);
        followed.stream(message, STREAMED);
        followed.call();
        page.show(&until(&followed.test.frames, |message| {
            tool_call_id(message) == CALL_ID
        }));

        followed.reconnect();
        followed.prompt(prompt, NEXT_PROMPT);
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::MessageStarted { message },
        );
        followed.call();
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Text {
                message,
                text: AGAIN.to_owned(),
            },
        );
        let reconnected = until(&followed.test.frames, shows(AGAIN));
        assert!(!reconnected.iter().any(
            |message| method(message) == TURN_ENDED_METHOD || mark(message)[META_RESET] == true
        ));
        page.show(&reconnected);
        let (late, _frames) = followed.late_tab();

        assert!(page.texts.values().any(|text| text.starts_with(STREAMED)));
        let prompt_key = key(USER_KEY, prompt);
        assert_eq!(late.from(&prompt_key), page.from(&prompt_key));
        assert_eq!([page.calls.len(), late.calls.len()], [1, 1]);
    }

    /// R6-Z2: a terminal that loses the session while storage cannot be
    /// read leaves no tab showing what it streamed, and the next read that
    /// does not fail shows every tab the session as storage holds it.
    #[test]
    fn a_revocation_while_storage_cannot_be_read_still_clears_every_tab() {
        let mut followed = Followed::new();
        let mut page = Page::default();
        page.show(&followed.follow());
        followed.stream(CaudraId::generate(), STREAMED);
        followed.call();
        page.show(&until(&followed.test.frames, |message| {
            tool_call_id(message) == CALL_ID
        }));
        let recreation = Session::<HistoryItem, TokenUsage, ToolOutput>::delete_for_recreation(
            followed.id,
            &state_dir(),
            None,
        )
        .unwrap();

        followed.link.revoke(&[followed.id]);
        page.show(&until(&followed.test.frames, |message| {
            mark(message)[META_RESET] == true
        }));
        let cleared = page.order.clone();
        followed.stored.restore(&recreation);
        followed.reconnect();
        page.show(&until(&followed.test.frames, shows(PROMPT_TEXT)));

        assert!(cleared.is_empty(), "{cleared:#?}");
        assert_eq!(page.order.len(), 1, "{:#?}", page.order);
    }

    /// R6-Z4: a terminal that hangs up and another that holds the session
    /// before a poll looks at its lease still end the turn the first one
    /// streamed, every tab giving way to what storage holds.
    #[test]
    fn a_hand_off_within_one_poll_drops_what_the_one_before_streamed() {
        let mut followed = Followed::new();
        let _lease = SessionLease::acquire(&state_dir(), followed.id).unwrap();
        followed.follow();
        followed.stream(CaudraId::generate(), STREAMED);
        until(&followed.test.frames, shows(STREAMED));

        followed.link = followed.hub.attach(std::process::id() + 1).unwrap();
        followed.link.hold(&[followed.id], &[]);
        followed.link.begin(followed.id, 0);
        let reset = until(&followed.test.frames, |message| {
            mark(message) == json!({ META_RESET: true })
        });

        assert!(
            reset
                .iter()
                .any(|message| method(message) == TURN_ENDED_METHOD),
            "{reset:#?}"
        );
    }

    /// R2-W2: a stored reply longer than a browser's line goes in chunks of
    /// the one message, only the first of which carries the mark, so the
    /// browser retires what streamed once and shows every chunk.
    #[test]
    fn a_stored_reply_longer_than_a_line_is_marked_on_its_first_chunk_only() {
        let mut followed = Followed::new();
        let (browser, frames) = followed.test.connect_taking(BROWSER_LINE);
        let read = followed.read(SECOND_PROMPT_ID);
        followed.test.server.server.handle_message(browser, read);
        until(&frames, |message| message["id"] == SECOND_PROMPT_ID);
        let long = "x".repeat(LONG_REPLY_BYTES);

        followed.stored.reply(&long);
        followed.link.publish(
            followed.id,
            0,
            Epoch::default(),
            StreamEvent::Saved { items: 2 },
        );

        let mut shown = String::new();
        let mut marked = Vec::new();
        while shown.len() < long.len() {
            let chunk = frames.recv_timeout(FRAME_TIMEOUT).unwrap().message();
            if let Some(text) = text_of(&chunk).as_str() {
                marked.push(chunk["params"]["_meta"][META_NAMESPACE][META_RETIRE].is_array());
                shown.push_str(text);
            }
        }
        assert_eq!(shown, long);
        assert!(marked.len() > 1, "{marked:?}");
        assert!(marked[0] && !marked[1..].contains(&true), "{marked:?}");
    }

    /// A connection that stops following a session lets go of it, so its
    /// terminal stops streaming it.
    #[test]
    fn unfollowing_a_session_stops_its_follower() {
        let mut followed = Followed::new();
        followed.follow();
        assert_eq!(followed.link.followed(), [followed.id]);

        let unfollow = json!({"jsonrpc": "2.0", "id": UNFOLLOW_ID, "method": SESSION_UNFOLLOW,
            "params": {"sessionId": followed.sid()}});
        followed.test.server.handle_message(unfollow);
        let answered = until(&followed.test.frames, |message| {
            message["id"] == UNFOLLOW_ID
        });
        assert_eq!(answered.last().unwrap()["result"], json!({}));

        while !followed.link.followed().is_empty() {
            followed
                .link
                .changes()
                .recv_timeout(FRAME_TIMEOUT)
                .expect("the terminal hears its session is no longer followed");
        }
    }

    /// R2-W8: a terminal naming ever more calls keeps what is shown of them
    /// bounded.
    #[test]
    fn the_calls_a_turn_names_are_kept_bounded() {
        let mut live = Live::default();

        for call in 0..=MAX_LIVE_CALLS {
            let id = format!("{CALL_ID}-{call}");
            live.update(&StreamEvent::ToolStarted {
                id: id.clone(),
                name: CALL_TOOL.to_owned(),
            });
            live.update(&StreamEvent::ToolEnded { id, failed: false });
        }

        assert_eq!(live.names.len(), MAX_LIVE_CALLS);
        assert_eq!(live.calls.len(), MAX_LIVE_CALLS);
    }

    #[test]
    fn a_connection_follows_at_most_its_share_of_sessions() {
        let mut followed = Followed::new();
        let ids: Vec<CaudraId> = (0..=MAX_FOLLOWS_PER_CONNECTION)
            .map(|_| {
                let id = CaudraId::generate();
                Stored::new(id);
                id
            })
            .collect();
        followed.link.hold(&ids, &[]);

        for (index, &id) in ids.iter().enumerate() {
            followed.id = id;
            let read = followed.read(PROMPT_ID + index as i64);
            followed.test.server.handle_message(read);
            let answer = until(&followed.test.frames, |message| {
                message["id"] == PROMPT_ID + index as i64
            });
            let result = &answer.last().unwrap()["result"];
            if index < MAX_FOLLOWS_PER_CONNECTION {
                assert_eq!(result, &json!({}), "{answer:#?}");
            } else {
                assert_eq!(
                    result,
                    &json!({ NOT_FOLLOWED_FIELD: TOO_MANY_FOLLOWS }),
                    "{answer:#?}"
                );
                assert!(answer.iter().any(shows(PROMPT_TEXT)), "{answer:#?}");
            }
        }
    }

    /// R3-V3: a tab that read a session, then fails to read it again while
    /// another tab keeps its follower, is streamed nothing more and keeps no
    /// place.
    #[test]
    fn a_failed_read_again_stops_what_the_tab_was_streamed() {
        let mut followed = Followed::new();
        followed.follow();
        let (other, other_frames) = followed.test.connect();
        followed
            .test
            .server
            .server
            .handle_message(other, followed.read(SECOND_PROMPT_ID));
        until(&other_frames, |message| message["id"] == SECOND_PROMPT_ID);
        Session::<HistoryItem, TokenUsage, ToolOutput>::delete(followed.id, &state_dir()).unwrap();

        let reread = followed.read(UNSTORED_READ_ID);
        followed.test.server.handle_message(reread);
        let answer = until(&followed.test.frames, |message| {
            message["id"] == UNSTORED_READ_ID
        });
        followed.stream(CaudraId::generate(), AGAIN);
        until(&other_frames, shows(AGAIN));
        followed.test.server.following.forget_failed();

        assert!(answer.last().unwrap()["error"].is_object(), "{answer:#?}");
        let after: Vec<Value> = followed
            .test
            .frames
            .try_iter()
            .map(|frame| frame.message())
            .collect();
        assert!(after.is_empty(), "{after:#?}");
        let members = &followed.test.server.following.members[&followed.id];
        assert_eq!(members.keys().collect::<Vec<_>>(), [&other]);
    }

    #[test]
    fn a_single_failed_join_eagerly_removes_its_follower_and_watch() {
        let mut followed = Followed::new();
        followed.id = CaudraId::generate();
        followed
            .test
            .server
            .handle_message(followed.read(UNSTORED_READ_ID));
        let answer = until(&followed.test.frames, |message| {
            message["id"] == UNSTORED_READ_ID
        });
        assert!(answer.last().unwrap()["error"].is_object());
        followed.test.settle_next();
        assert!(followed.test.server.following.followers.is_empty());
        assert!(followed.test.server.following.members.is_empty());
        smol::block_on(settled("failed follower drops its watch", async {
            while !locked(&followed.test.server.following.watch.0.watched)
                .entries
                .is_empty()
            {
                future::yield_now().await;
            }
        }));
    }

    /// R2-W7: a read whose follow failed leaves the connection's place free,
    /// and its follower ends.
    #[test]
    fn a_failed_read_leaves_its_place_free() {
        let mut followed = Followed::new();
        let stored = followed.id;
        for index in 0..MAX_FOLLOWS_PER_CONNECTION {
            followed.id = CaudraId::generate();
            let request = UNSTORED_READ_ID + index as i64;
            followed.test.server.handle_message(followed.read(request));
            let answer = until(&followed.test.frames, |message| message["id"] == request);
            assert!(answer.last().unwrap()["error"].is_object(), "{answer:#?}");
        }

        followed.id = stored;
        let replay = followed.follow();

        assert_eq!(replay.last().unwrap()["result"], json!({}), "{replay:#?}");
        assert_eq!(followed.test.server.following.followers.len(), 1);
    }
}
