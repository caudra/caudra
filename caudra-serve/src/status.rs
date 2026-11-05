//! `GET /api/status`: what every live session does, as server-sent events. A
//! stream opens with a snapshot of every session open anywhere, the ones the
//! server hosts and the ones a terminal of this user holds, then tells only
//! what changed. The server's own sessions are told by its host as they
//! change; terminals, leases, and whether the store saved each session are
//! asked once a second, and only while a stream is open. A stream also tells
//! each time a node links, unlinks, or is revoked.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::convert::Infallible;
use std::future;
use std::ops::Not;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::Extension;
use axum::extract::State;
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use caudra_agent::peers::{ReleaseFailure, ReleaseWhen, bound_label};
use caudra_link::control::ProcessKind;
use caudra_storage::id::CaudraId;
use caudra_storage::sessions::{SessionDatabase, SessionError, session_holders};
use caudra_storage::{StateDir, StorageError};
use caudra_terminal_host::status::{PaneState, PaneSubagent};
use futures_util::stream::{self, FuturesUnordered, StreamExt};
use http::StatusCode;
use http::header::CONNECTION;
#[cfg(test)]
use serde::Deserialize;
use serde::Serialize;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::{JoinError, JoinSet};
use tokio::time::{self, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::acp_socket::AcpConnector;
use crate::auth::{Principal, unauthorized};
use crate::lifetime::{Hold, Lifetime};
use crate::link::{InstanceView, LinkHub};
use crate::node::SELF_NODE;
use crate::routes::AppState;
use crate::sessions::{SessionVisibility, split_holders};

pub(crate) const STATUS_PATH: &str = "/api/status";
/// The most subagents a session lists; the rest it only counts.
pub const MAX_LISTED_SUBAGENTS: usize = 8;
const POLL_EVERY: Duration = Duration::from_secs(1);
/// Well inside the idle timeout of a proxy or browser, so a stream that
/// went quiet is still open, one that died fails its next write, and one
/// whose client stopped reading falls behind and is dropped.
const KEEP_ALIVE_EVERY: Duration = Duration::from_secs(15);
/// The events a stream may fall behind by before it is dropped. A client
/// that reconnects starts again from a snapshot.
const STREAM_BUFFER: usize = 64;
/// How long a stream lasts before the server ends it and its page opens
/// another from a fresh snapshot, so none holds its slot longer, however
/// much the sockets and buffers between them take from a client that
/// stopped reading.
const MAX_STREAM_AGE: Duration = Duration::from_secs(10 * 60);
/// A few browser tabs each.
const MAX_STREAMS: usize = 8;
const SNAPSHOT_EVENT: &str = "snapshot";
const STATUS_EVENT: &str = "status";
pub(crate) const NODE_EVENT: &str = "node";
pub(crate) const NODES_EVENT: &str = "nodes";
/// The last event of a stream that reached its age, which its page answers
/// by opening another at once, still showing what it heard until the new
/// snapshot replaces it.
const RENEW_EVENT: &str = "renew";
const RENEW_DATA: &str = "{}";
const CLOSE: &str = "close";
pub(crate) const TOO_MANY_STREAMS: &str =
    "too many session status streams are open; close another Caudra tab and reload";
pub(crate) const STOPPING: &str = "the server is stopping";

/// What a session does.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub struct Activity {
    pub state: PaneState,
    /// The subagents still running, oldest first, at most
    /// [`MAX_LISTED_SUBAGENTS`].
    pub subagents: Vec<PaneSubagent>,
    /// The subagents still running that are not listed.
    pub more: usize,
}

impl Activity {
    /// `state`, with the first [`MAX_LISTED_SUBAGENTS`] of `subagents`
    /// listed under names cut to what a peer may list, and the rest counted.
    pub fn new(state: PaneState, mut subagents: Vec<PaneSubagent>) -> Self {
        let more = subagents.len().saturating_sub(MAX_LISTED_SUBAGENTS);
        subagents.truncate(MAX_LISTED_SUBAGENTS);
        for subagent in &mut subagents {
            bound_label(&mut subagent.name);
        }
        Self {
            state,
            subagents,
            more,
        }
    }
}

/// A session a terminal of this user lists, with what it does where the
/// terminal says.
#[derive(Clone, Debug)]
pub struct ListedSession {
    pub id: CaudraId,
    pub activity: Option<Activity>,
}

/// The sessions the terminals of this user list, and how one is asked to
/// let go of a session the server takes over.
pub trait TerminalSessions: Send + Sync {
    /// Blocks. Empty where terminals list nothing, as on Windows.
    fn listed(&self) -> Vec<ListedSession>;

    /// Asks the terminal process `holder`, which holds `session`, to let go
    /// of it as `when` says, waiting up to `within`. Answers the write
    /// version of the terminal's last save of it. Blocks. Where no terminal
    /// takes such a request, none lists the session for one.
    fn release(
        &self,
        session: CaudraId,
        holder: u32,
        when: ReleaseWhen,
        within: Duration,
    ) -> Result<Option<i64>, ReleaseFailure> {
        let _ = (session, holder, when, within);
        Err(ReleaseFailure::NotListed)
    }
}

/// Where the status stream learns what each session does: the server's host
/// tells it, and it asks the terminals.
#[derive(Clone)]
pub struct StatusFeed(Arc<Feed>);

struct Feed {
    hosted: Mutex<HashMap<CaudraId, Hosted>>,
    changed: Notify,
    terminals: Arc<dyn TerminalSessions>,
}

struct Hosted {
    activity: Activity,
    told_at: Instant,
}

impl StatusFeed {
    pub fn new(terminals: Arc<dyn TerminalSessions>) -> Self {
        Self(Arc::new(Feed {
            hosted: Mutex::default(),
            changed: Notify::new(),
            terminals,
        }))
    }

    /// What `session`, which the server hosts, does now. It only hands the
    /// change on, so a host may call it under its own locks.
    pub fn hosted(&self, session: CaudraId, activity: Activity) {
        self.hosted_sessions().insert(
            session,
            Hosted {
                activity,
                told_at: Instant::now(),
            },
        );
        self.0.changed.notify_one();
    }

    /// `session`, which the server hosted, has closed, so nothing it told is
    /// kept, whether a stream is open or not.
    pub fn ended(&self, session: CaudraId) {
        if self.hosted_sessions().remove(&session).is_some() {
            self.0.changed.notify_one();
        }
    }

    /// What `session`, which the server hosts, last told it does.
    pub(crate) fn activity(&self, session: CaudraId) -> Option<Activity> {
        self.hosted_sessions()
            .get(&session)
            .map(|hosted| hosted.activity.clone())
    }

    pub(crate) fn terminals(&self) -> Arc<dyn TerminalSessions> {
        Arc::clone(&self.0.terminals)
    }

    fn hosted_sessions(&self) -> MutexGuard<'_, HashMap<CaudraId, Hosted>> {
        self.0.hosted.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Who holds a session open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
#[serde(rename_all = "snake_case")]
pub(crate) enum Holder {
    Server,
    Terminal,
}

/// The process of a linked node that holds a session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct HeldBy {
    pub node: String,
    pub instance: String,
    pub kind: ProcessKind,
    pub pid: u32,
}

/// One session, as a stream tells it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct SessionStatus {
    pub session: CaudraId,
    /// The node that holds the session, [`SELF_NODE`] for the server's own.
    pub node: String,
    /// `None` where the holder does not say, as a terminal on Windows, and
    /// once the session is open nowhere.
    pub state: Option<PaneState>,
    pub subagents: Vec<PaneSubagent>,
    pub more: usize,
    /// `None` once the session is open nowhere.
    pub holder: Option<Holder>,
    /// The server closed the session, which has not stopped yet.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub stopping: bool,
    /// Which process of a linked node holds the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_by: Option<HeldBy>,
    /// The link of the process that holds it ended. The session may still
    /// run there; it is not stopped.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub offline: bool,
    /// The server's own store saved the session, so its lists hold it. A
    /// session is told open before its holder first saves it. Never set for
    /// a remote node's session, which its node saves in its own store.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub saved: bool,
}

/// Whether a node has a process linked now, whether the server revoked it,
/// and each linked instance's policy, as a stream tells it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct NodePresence {
    pub node: String,
    pub online: bool,
    pub revoked: bool,
    pub instances: Vec<InstanceView>,
}

/// What the streams were told: every session open anywhere, and each node
/// that linked, unlinked, was revoked, or shared a policy since the server
/// started.
#[derive(Default)]
struct Told {
    sessions: BTreeMap<CaudraId, SessionStatus>,
    nodes: BTreeMap<String, NodePresence>,
}

impl SessionStatus {
    fn new(session: CaudraId, holder: Holder, activity: Option<Activity>) -> Self {
        let (state, subagents, more) = activity.map_or((None, Vec::new(), 0), |activity| {
            (Some(activity.state), activity.subagents, activity.more)
        });
        Self {
            session,
            node: SELF_NODE.to_owned(),
            state,
            subagents,
            more,
            holder: Some(holder),
            stopping: false,
            held_by: None,
            offline: false,
            saved: false,
        }
    }

    /// A session of a linked node, which a terminal holds when a TUI does
    /// and the server otherwise.
    pub(crate) fn held(
        session: CaudraId,
        held_by: HeldBy,
        state: Option<PaneState>,
        offline: bool,
    ) -> Self {
        let holder = match held_by.kind {
            ProcessKind::Tui => Holder::Terminal,
            ProcessKind::Headless | ProcessKind::Server => Holder::Server,
        };
        Self {
            session,
            node: held_by.node.clone(),
            state,
            subagents: Vec::new(),
            more: 0,
            holder: Some(holder),
            stopping: false,
            held_by: Some(held_by),
            offline,
            saved: false,
        }
    }

    /// The session once it is open nowhere on its node.
    fn closed(&self) -> Self {
        Self {
            session: self.session,
            node: self.node.clone(),
            state: None,
            subagents: Vec::new(),
            more: 0,
            holder: None,
            stopping: false,
            held_by: None,
            offline: false,
            saved: false,
        }
    }
}

/// The streams open and the task that tells them.
pub(crate) struct StatusHub {
    joins: mpsc::UnboundedSender<Joined>,
    streams: Arc<Semaphore>,
}

/// A stream the hub tells, until its client falls behind or goes, it
/// reaches its age, or `closed` fires as its device is signed out. It holds
/// the stream's slot and its connection open, so dropping it frees both
/// though the client stopped reading.
struct Joined {
    events: mpsc::Sender<Event>,
    snapshotted: bool,
    ends_at: time::Instant,
    closed: CancellationToken,
    _slot: OwnedSemaphorePermit,
    _held: Hold,
}

impl Joined {
    fn new(
        events: mpsc::Sender<Event>,
        slot: OwnedSemaphorePermit,
        held: Hold,
        closed: CancellationToken,
    ) -> Self {
        Self {
            events,
            snapshotted: false,
            ends_at: time::Instant::now() + MAX_STREAM_AGE,
            closed,
            _slot: slot,
            _held: held,
        }
    }

    fn signed_in(&self) -> bool {
        let signed_in = !self.closed.is_cancelled();
        if !signed_in {
            tracing::debug!("dropped a session status stream whose device was signed out");
        }
        signed_in
    }

    fn send(&self, name: &'static str, data: &str) -> bool {
        self.events
            .try_send(Event::default().event(name).data(data))
            .is_ok()
    }

    /// Queues a comment behind what the stream was told, so a client that
    /// stopped reading falls behind though nothing changes.
    fn keep_alive(&self) -> bool {
        !self.snapshotted || self.events.try_send(Event::default().comment("")).is_ok()
    }
}

struct Sources {
    feed: StatusFeed,
    host: Arc<dyn AcpConnector>,
    state_dir: StateDir,
    links: Option<Arc<LinkHub>>,
}

/// The sessions open anywhere as last asked.
#[derive(Default)]
struct Seen {
    visible: SessionVisibility,
    own: HashSet<CaudraId>,
    stopping: HashSet<CaudraId>,
    elsewhere: Vec<CaudraId>,
    listed: Vec<ListedSession>,
    /// The sessions open anywhere that the server's own store saved.
    saved: HashSet<CaudraId>,
}

impl StatusHub {
    /// Starts the hub on the current runtime. It asks nothing until a stream
    /// opens, and stops with `stop`. The sessions of the nodes linked to
    /// `links` are told as they announce them.
    pub(crate) fn start(
        feed: StatusFeed,
        host: Arc<dyn AcpConnector>,
        state_dir: StateDir,
        links: Option<Arc<LinkHub>>,
        stop: CancellationToken,
    ) -> Self {
        let (joins, joined) = mpsc::unbounded_channel();
        let sources = Sources {
            feed,
            host,
            state_dir,
            links,
        };
        tokio::spawn(sources.run(joined, stop));
        Self {
            joins,
            streams: Arc::new(Semaphore::new(MAX_STREAMS)),
        }
    }
}

impl Sources {
    /// Serves joins, changes the host tells, and `stop` while it asks, with
    /// at most one poll in flight. Polls start [`POLL_EVERY`] after the one
    /// before started, or as it answers when it took longer. A stream that
    /// joins is snapshotted once the poll in flight, or the one it starts,
    /// has answered.
    async fn run(self, mut joined: mpsc::UnboundedReceiver<Joined>, stop: CancellationToken) {
        let mut streams: Vec<Joined> = Vec::new();
        let mut waiting: Vec<Joined> = Vec::new();
        let mut polls = JoinSet::new();
        let mut seen = Seen::default();
        let mut sent = Told::default();
        let mut next_poll = time::Instant::now();
        let mut keep_alive =
            time::interval_at(time::Instant::now() + KEEP_ALIVE_EVERY, KEEP_ALIVE_EVERY);
        keep_alive.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let open = !streams.is_empty();
            let ends = streams
                .iter()
                .chain(&waiting)
                .map(|stream| stream.ends_at)
                .min();
            tokio::select! {
                joining = joined.recv() => match joining {
                    Some(joining) => waiting.push(joining),
                    None => break,
                },
                _ = keep_alive.tick(), if open => streams.retain(|stream| {
                    let kept = stream.keep_alive();
                    if !kept {
                        tracing::debug!("dropped a quiet session status stream that fell behind or closed");
                    }
                    kept
                }),
                () = time::sleep_until(ends.unwrap_or(next_poll)), if ends.is_some() => {
                    let now = time::Instant::now();
                    streams.retain(|stream| {
                        let young = stream.ends_at > now;
                        if !young {
                            stream.send(RENEW_EVENT, RENEW_DATA);
                        }
                        young
                    });
                    waiting.retain(|stream| stream.ends_at > now);
                    tracing::debug!("ended the session status streams that reached their age");
                }
                () = time::sleep_until(next_poll), if open && polls.is_empty() => {}
                () = self.feed.0.changed.notified(), if open => {}
                () = linked_changes(self.links.as_deref()), if open => {}
                Some(asked) = polls.join_next() => {
                    if let Some(asked) = self.settle(asked) {
                        seen = asked;
                    }
                    streams.append(&mut waiting);
                }
                () = any_closed(streams.iter().chain(&waiting)) => {}
                () = stop.cancelled() => break,
            }
            streams.retain(Joined::signed_in);
            waiting.retain(Joined::signed_in);
            let now = time::Instant::now();
            let due = !streams.is_empty() && now >= next_poll;
            if polls.is_empty() && (due || !waiting.is_empty()) {
                self.ask(&mut polls, seen.saved.clone());
                next_poll = now + POLL_EVERY;
            }
            let current = Told {
                sessions: seen.statuses(
                    &self.feed,
                    self.links
                        .as_ref()
                        .map(|links| links.statuses())
                        .unwrap_or_default(),
                ),
                nodes: self
                    .links
                    .as_deref()
                    .map(LinkHub::presences)
                    .unwrap_or_default(),
            };
            tell(&mut streams, &sent, &current);
            sent = current;
        }
    }

    /// Asks the host, the leases, the terminals and the store, off the hub.
    /// The sessions in `saved` were saved when asked before. A remote node's
    /// sessions are never read: they are saved in its own store.
    fn ask(&self, polls: &mut JoinSet<(Instant, Seen)>, saved: HashSet<CaudraId>) {
        let host = Arc::clone(&self.host);
        let state_dir = self.state_dir.clone();
        let terminals = Arc::clone(&self.feed.0.terminals);
        let sharing = self
            .links
            .as_ref()
            .map(|links| links.sharing_state())
            .unwrap_or_default();
        let asked_at = Instant::now();
        polls.spawn_blocking(move || {
            let visible = host
                .session_visibility()
                .snapshot(&state_dir)
                .unwrap_or_else(|error| {
                    tracing::error!(%error, "could not read session visibility");
                    SessionVisibility::Only(HashSet::new())
                });
            let (own, elsewhere) =
                split_holders(|| session_holders(&state_dir), host.as_ref(), &visible);
            let stopping = if own.is_empty() {
                HashSet::new()
            } else {
                host.stopping(&own.iter().copied().collect::<Vec<_>>())
                    .into_iter()
                    .collect()
            };
            let mut seen = Seen {
                own,
                stopping,
                elsewhere: elsewhere.into_iter().map(|held| held.id).collect(),
                listed: terminals
                    .listed()
                    .into_iter()
                    .filter(|session| visible.contains(session.id))
                    .collect(),
                visible,
                saved: HashSet::new(),
            };
            let open = seen
                .own
                .iter()
                .chain(&seen.elsewhere)
                .chain(seen.listed.iter().map(|session| &session.id))
                .chain(&sharing)
                .copied();
            seen.saved = saved_open(&state_dir, open, &saved);
            (asked_at, seen)
        });
    }

    /// What a poll found, once it forgot what the host told of sessions it
    /// no longer runs.
    fn settle(&self, asked: Result<(Instant, Seen), JoinError>) -> Option<Seen> {
        match asked {
            Ok((asked_at, seen)) => {
                self.feed.hosted_sessions().retain(|session, hosted| {
                    seen.own.contains(session) || hosted.told_at >= asked_at
                });
                Some(seen)
            }
            Err(error) => {
                tracing::error!(%error, "could not ask which sessions are open");
                None
            }
        }
    }
}

/// The sessions among `open` that the server's own store saved. Those in
/// `known` were saved when asked before and stay saved while open, so the
/// store is read only for the rest. Blocks.
fn saved_open(
    state_dir: &StateDir,
    open: impl Iterator<Item = CaudraId>,
    known: &HashSet<CaudraId>,
) -> HashSet<CaudraId> {
    let mut saved = HashSet::new();
    let mut unknown = HashSet::new();
    for session in open {
        if known.contains(&session) {
            saved.insert(session);
        } else {
            unknown.insert(session);
        }
    }
    if unknown.is_empty() {
        return saved;
    }
    match SessionDatabase::open_read_only_nonblocking(state_dir)
        .and_then(|database| database.saved_among(unknown))
    {
        Ok(found) => saved.extend(found),
        Err(SessionError::Storage(StorageError::NotFound(_))) => {}
        Err(error) => tracing::debug!(%error, "could not read which open sessions were saved"),
    }
    saved
}

/// Wakes as the sessions a node announced change; never without links.
async fn linked_changes(links: Option<&LinkHub>) {
    match links {
        Some(links) => links.changed().await,
        None => future::pending().await,
    }
}

/// Waits until the device of one of `streams` is signed out, so the hub
/// frees its slot and connection though hyper, stuck writing to a client
/// that stopped reading, never polls the stream's body again.
async fn any_closed<'a>(streams: impl Iterator<Item = &'a Joined>) {
    let mut closing: FuturesUnordered<_> =
        streams.map(|stream| stream.closed.cancelled()).collect();
    if closing.next().await.is_none() {
        future::pending().await
    }
}

impl Seen {
    /// A connected linked owner wins over a local holder; a local holder wins
    /// over an offline announcement.
    fn statuses(
        &self,
        feed: &StatusFeed,
        linked: Vec<SessionStatus>,
    ) -> BTreeMap<CaudraId, SessionStatus> {
        let hosted = feed.hosted_sessions();
        let mut statuses: BTreeMap<CaudraId, SessionStatus> = self
            .own
            .iter()
            .map(|&session| {
                let activity = hosted.get(&session).map_or_else(
                    || Activity::new(PaneState::Idle, Vec::new()),
                    |hosted| hosted.activity.clone(),
                );
                let status = SessionStatus {
                    stopping: self.stopping.contains(&session),
                    ..SessionStatus::new(session, Holder::Server, Some(activity))
                };
                (session, status)
            })
            .collect();
        drop(hosted);
        for listed in &self.listed {
            statuses.entry(listed.id).or_insert_with(|| {
                SessionStatus::new(listed.id, Holder::Terminal, listed.activity.clone())
            });
        }
        for &session in &self.elsewhere {
            statuses
                .entry(session)
                .or_insert_with(|| SessionStatus::new(session, Holder::Terminal, None));
        }
        for status in linked {
            if status.offline {
                statuses.entry(status.session).or_insert(status);
            } else {
                statuses.insert(status.session, status);
            }
        }
        statuses.retain(|session, _| self.visible.contains(*session));
        for status in statuses.values_mut() {
            status.saved = self.saved.contains(&status.session);
        }
        statuses
    }
}

/// The events that tell what changed from `sent` to `current`, a session
/// that closed included.
fn changes(sent: &Told, current: &Told) -> Vec<(&'static str, String)> {
    let changed = current
        .sessions
        .values()
        .filter(|status| sent.sessions.get(&status.session) != Some(*status))
        .map(json);
    let closed = sent
        .sessions
        .values()
        .filter(|status| !current.sessions.contains_key(&status.session))
        .map(|status| json(&status.closed()));
    let sessions = changed.chain(closed).map(|change| (STATUS_EVENT, change));
    let nodes = current
        .nodes
        .values()
        .filter(|presence| sent.nodes.get(&presence.node) != Some(*presence))
        .map(|presence| (NODE_EVENT, json(presence)));
    sessions.chain(nodes).collect()
}

/// The events a stream opens with: every session in `current`, then every
/// node presence in it, when it has any. Each is one event, so a stream
/// opens within its buffer however many nodes there are.
fn opening(current: &Told) -> Vec<(&'static str, String)> {
    let snapshot = (
        SNAPSHOT_EVENT,
        json(&current.sessions.values().collect::<Vec<_>>()),
    );
    let nodes = (!current.nodes.is_empty()).then(|| {
        (
            NODES_EVENT,
            json(&current.nodes.values().collect::<Vec<_>>()),
        )
    });
    [snapshot].into_iter().chain(nodes).collect()
}

/// Tells a stream that just opened everything in `current`, and every other
/// stream what changed since `sent`. A stream that falls behind, or whose
/// client went, is dropped, so polling stops once the last page goes even
/// when nothing changes.
fn tell(streams: &mut Vec<Joined>, sent: &Told, current: &Told) {
    let changes = changes(sent, current);
    let mut opened = None;
    streams.retain_mut(|stream| {
        let events = if stream.events.is_closed() {
            None
        } else if stream.snapshotted {
            Some(&changes)
        } else {
            stream.snapshotted = true;
            Some(&*opened.get_or_insert_with(|| opening(current)))
        };
        let told =
            events.is_some_and(|events| events.iter().all(|(name, data)| stream.send(name, data)));
        if !told {
            tracing::debug!("dropped a session status stream that fell behind or closed");
        }
        told
    });
}

fn json(value: &impl Serialize) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// One open stream's events, until `closed`.
struct Streamed {
    events: mpsc::Receiver<Event>,
    closed: CancellationToken,
}

/// `GET /api/status`: a snapshot of every session open anywhere, then each
/// change, until the client goes or falls behind, the stream reaches
/// [`MAX_STREAM_AGE`], the server stops, or the device that opened it is
/// signed out or expires.
pub(crate) async fn stream(
    State(state): State<Arc<AppState>>,
    Extension(lifetime): Extension<Lifetime>,
    Extension(holder): Extension<Principal>,
) -> Response {
    let Some(closed) = state.auth.closer(&holder) else {
        return unauthorized();
    };
    let Ok(slot) = Arc::clone(&state.status.streams).try_acquire_owned() else {
        return (StatusCode::SERVICE_UNAVAILABLE, TOO_MANY_STREAMS).into_response();
    };
    let (events, received) = mpsc::channel(STREAM_BUFFER);
    let joined = Joined::new(events, slot, lifetime.hold_open(), closed.clone());
    if state.status.joins.send(joined).is_err() {
        return (StatusCode::SERVICE_UNAVAILABLE, STOPPING).into_response();
    }
    let streamed = Streamed {
        events: received,
        closed,
    };
    let events = stream::unfold(streamed, |mut streamed| async move {
        let event = tokio::select! {
            biased;
            () = streamed.closed.cancelled() => return None,
            event = streamed.events.recv() => event?,
        };
        Some((Ok::<_, Infallible>(event), streamed))
    });
    ([(CONNECTION, CLOSE)], Sse::new(events)).into_response()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc as std_mpsc;
    use std::thread;

    use axum::body::to_bytes;
    use caudra_agent::peers::MAX_LABEL_BYTES;
    use caudra_storage::sessions::{OpenSession, Session, SessionLease};
    use caudra_terminal_host::status::BlockKind;
    use http::Method;
    use reqwest::Response as Reply;
    use serde_json::Value;
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpSocket, TcpStream};
    use tokio::runtime::Builder;

    use super::*;
    use crate::sessions::tests::{LeaseHolder, Message};
    use crate::test_server::{Echo, TestServer, no_status};
    use crate::{DRAIN_BUDGET, Limits, RUNTIME_STOP_BUDGET, SERVE_LIMITS, ServeError};

    /// Far past the 1 s poll, so a change that never comes fails the test,
    /// and inside the 3 s a holder that exits has to drop out within.
    const EVENT_BUDGET: Duration = Duration::from_secs(3);
    const SHORT_LIFETIME: Duration = Duration::from_millis(300);
    const SUBAGENT_ID: &str = "task-1";
    const SUBAGENT_NAME: &str = "explore";
    const EVENT_FIELD: &str = "event: ";
    const DATA_FIELD: &str = "data: ";
    const NEVER_SENT: &str = "the stream sent no event in time";
    const NEVER_POLLED: &str = "the hub never asked the terminals again";
    const STOP_HUNG: &str = "the server's stop outlasted its budget";
    const NEVER_FREED: &str = "the stalled stream kept its slot";
    const NEVER_ENDED: &str = "the stream outlived its age";
    const NEVER_CLOSED: &str = "the stalled stream's connection outlived its sign-out";
    /// Far past the age of any stream a test runs.
    const NEVER_AGES: Duration = Duration::from_secs(24 * 60 * 60);
    const CLOSE_CYCLES: usize = 1_000;
    /// A snapshot of the sessions and one list of the nodes.
    const OPENING_EVENTS: usize = 2;
    /// Enough sessions, each with its subagents listed under long names,
    /// that a snapshot outgrows what a socket and hyper buffer between
    /// them.
    const STALLED_SESSIONS: usize = 2_000;
    const TINY_RECEIVE_BUFFER: u32 = 1024;
    const READ_CHUNK: usize = 64 * 1024;
    const LINKED_NODE: &str = "local-node";
    const LINKED_INSTANCE: &str = "tui-instance";
    const LINKED_PID: u32 = 42;
    const MODEL: &str = "test/model";
    const CWD: &str = "/work/project";

    #[test_case(false; "local_holder_arrives_first")]
    #[test_case(true; "linked_owner_arrives_first")]
    fn a_linked_tui_owns_a_shared_state_session_until_it_unlinks(linked_first: bool) {
        let id = CaudraId::generate();
        let feed = StatusFeed::new(Arc::new(Terminals::default()));
        let owner = SessionStatus::held(
            id,
            HeldBy {
                node: LINKED_NODE.into(),
                instance: LINKED_INSTANCE.into(),
                kind: ProcessKind::Tui,
                pid: LINKED_PID,
            },
            Some(PaneState::Working),
            false,
        );
        let local = Seen {
            listed: vec![listed(id, working())],
            elsewhere: vec![id],
            ..Seen::default()
        };
        if linked_first {
            assert_eq!(
                Seen::default().statuses(&feed, vec![owner.clone()])[&id],
                owner
            );
        } else {
            assert!(local.statuses(&feed, Vec::new())[&id].held_by.is_none());
        }
        assert_eq!(local.statuses(&feed, vec![owner.clone()])[&id], owner);
        let offline = SessionStatus {
            offline: true,
            ..owner
        };
        let fallback = local.statuses(&feed, vec![offline]);
        assert_eq!(fallback[&id].node, SELF_NODE);
        assert_eq!(fallback[&id].holder, Some(Holder::Terminal));
        assert!(fallback[&id].held_by.is_none());
        assert_eq!(local.statuses(&feed, Vec::new()), fallback);
    }

    #[derive(Default)]
    struct Terminals(Mutex<Vec<ListedSession>>);

    impl Terminals {
        fn list(&self, listed: Vec<ListedSession>) {
            *self.0.lock().unwrap() = listed;
        }
    }

    impl TerminalSessions for Terminals {
        fn listed(&self) -> Vec<ListedSession> {
            self.0.lock().unwrap().clone()
        }
    }

    fn working() -> Activity {
        Activity::new(PaneState::Working, Vec::new())
    }

    fn blocked() -> Activity {
        Activity::new(PaneState::Blocked(Some(BlockKind::Permission)), Vec::new())
    }

    /// A stream already snapshotted, holding a slot and a connection of its
    /// own.
    fn joined(events: mpsc::Sender<Event>) -> Joined {
        Joined {
            snapshotted: true,
            ends_at: time::Instant::now() + NEVER_AGES,
            ..Joined::new(
                events,
                Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap(),
                Lifetime::starting_now(SHORT_LIFETIME).hold_open(),
                CancellationToken::new(),
            )
        }
    }

    /// `event` as a stream writes it.
    async fn rendered(event: Event) -> String {
        let events = stream::iter([Ok::<_, Infallible>(event)]);
        let body = Sse::new(events).into_response().into_body();
        String::from_utf8(to_bytes(body, usize::MAX).await.unwrap().to_vec()).unwrap()
    }

    fn listed(id: CaudraId, activity: Activity) -> ListedSession {
        ListedSession {
            id,
            activity: Some(activity),
        }
    }

    /// Terminals whose every ask but the first waits until `released`
    /// ends, as when a host never answers, and says when one started.
    struct Hanging {
        asked: AtomicUsize,
        entered: std_mpsc::Sender<()>,
        released: Mutex<std_mpsc::Receiver<()>>,
    }

    impl TerminalSessions for Hanging {
        fn listed(&self) -> Vec<ListedSession> {
            if self.asked.fetch_add(1, Ordering::SeqCst) > 0 {
                let _ = self.entered.send(());
                let _ = self.released.lock().unwrap().recv();
            }
            Vec::new()
        }
    }

    /// A server hosting `own`, whose terminals list what the test says.
    fn serve(own: Vec<CaudraId>, limits: Limits) -> (TestServer, StatusFeed, Arc<Terminals>) {
        let terminals = Arc::new(Terminals::default());
        let (server, feed) = serve_with(
            own,
            limits,
            Arc::clone(&terminals) as Arc<dyn TerminalSessions>,
        );
        (server, feed, terminals)
    }

    fn serve_with(
        own: Vec<CaudraId>,
        limits: Limits,
        terminals: Arc<dyn TerminalSessions>,
    ) -> (TestServer, StatusFeed) {
        let feed = StatusFeed::new(terminals);
        let open = own
            .into_iter()
            .map(|id| OpenSession { id, cwd: None })
            .collect();
        let (host, _detaches) = Echo::hosting(open);
        let server = TestServer::start_with_status(limits, host, feed.clone());
        (server, feed)
    }

    /// A stream whose client reads until its snapshot begins, then never
    /// again, with as little room to receive as the system allows. It waits
    /// for the snapshot however long the hub takes to build one as large as
    /// [`serve_large`]'s, which no budget bounds on a loaded machine.
    async fn stalled(server: &TestServer, token: &str) -> TcpStream {
        let socket = TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(TINY_RECEIVE_BUFFER).unwrap();
        let mut stream = socket.connect(server.server.url().addr()).await.unwrap();
        let request = format!(
            "GET {STATUS_PATH} HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer {token}\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut read = Vec::new();
        let snapshot = format!("{EVENT_FIELD}{SNAPSHOT_EVENT}");
        while !String::from_utf8_lossy(&read).contains(&snapshot) {
            let mut chunk = [0; TINY_RECEIVE_BUFFER as usize];
            let length = stream.read(&mut chunk).await.unwrap();
            assert!(length > 0, "{NEVER_SENT}");
            read.extend_from_slice(&chunk[..length]);
        }
        stream
    }

    /// Reads what `stream` still has until the server closes it.
    async fn read_to_end(stream: &mut TcpStream) {
        let mut chunk = vec![0; READ_CHUNK];
        while stream.read(&mut chunk).await.is_ok_and(|length| length > 0) {}
    }

    /// An open status stream, read an event at a time.
    struct Events {
        reply: Reply,
        read: String,
    }

    impl Events {
        fn open(server: &TestServer) -> Self {
            let token = server.device_token();
            let request = server.request(Method::GET, STATUS_PATH).bearer_auth(token);
            let reply = server.block_on(async { request.send().await.unwrap() });
            assert_eq!(reply.status(), StatusCode::OK);
            Self {
                reply,
                read: String::new(),
            }
        }

        /// The next event's name and data, keep-alive comments skipped.
        fn next(&mut self, server: &TestServer) -> Option<(String, Value)> {
            server.block_on(async {
                loop {
                    if let Some(end) = self.read.find("\n\n") {
                        let block: String = self.read.drain(..end + 2).collect();
                        let mut name = None;
                        let mut data = None;
                        for line in block.lines() {
                            if let Some(value) = line.strip_prefix(EVENT_FIELD) {
                                name = Some(value.to_owned());
                            } else if let Some(value) = line.strip_prefix(DATA_FIELD) {
                                data = Some(serde_json::from_str(value).unwrap());
                            }
                        }
                        if let (Some(name), Some(data)) = (name, data) {
                            return Some((name, data));
                        }
                        continue;
                    }
                    let chunk = time::timeout(EVENT_BUDGET, self.reply.chunk()).await;
                    match chunk {
                        Ok(Ok(Some(bytes))) => self.read.push_str(&String::from_utf8_lossy(&bytes)),
                        _ => return None,
                    }
                }
            })
        }

        fn snapshot(&mut self, server: &TestServer) -> Vec<SessionStatus> {
            let (name, data) = self.next(server).expect(NEVER_SENT);
            assert_eq!(name, SNAPSHOT_EVENT);
            serde_json::from_value(data).unwrap()
        }

        fn change(&mut self, server: &TestServer) -> SessionStatus {
            let (name, data) = self.next(server).expect(NEVER_SENT);
            assert_eq!(name, STATUS_EVENT);
            serde_json::from_value(data).unwrap()
        }
    }

    #[test]
    fn a_stream_opens_with_every_session_open_anywhere() {
        let own = CaudraId::generate();
        let theirs = CaudraId::generate();
        let (server, feed, terminals) = serve(vec![own], SERVE_LIMITS);
        feed.hosted(own, blocked());
        terminals.list(vec![listed(theirs, working())]);

        let snapshot = Events::open(&server).snapshot(&server);

        let mut expected = vec![
            SessionStatus::new(own, Holder::Server, Some(blocked())),
            SessionStatus::new(theirs, Holder::Terminal, Some(working())),
        ];
        expected.sort_by_key(|status| status.session);
        assert_eq!(snapshot, expected);
    }

    #[test]
    fn restricted_status_excludes_hidden_open_and_terminal_sessions() {
        let visible = CaudraId::generate();
        let hidden = CaudraId::generate();
        let terminal = CaudraId::generate();
        let (host, _detaches) = Echo::hosting(
            [visible, hidden]
                .map(|id| OpenSession { id, cwd: None })
                .to_vec(),
        );
        host.show_only([visible]);
        let terminals = Arc::new(Terminals::default());
        terminals.list(vec![listed(terminal, working())]);
        let feed = StatusFeed::new(terminals);
        feed.hosted(visible, blocked());
        feed.hosted(hidden, working());
        let server = TestServer::start_with_status(SERVE_LIMITS, host.clone(), feed);

        assert_eq!(
            Events::open(&server).snapshot(&server),
            [SessionStatus::new(visible, Holder::Server, Some(blocked()))]
        );
        host.show_only([]);
        assert!(Events::open(&server).snapshot(&server).is_empty());
    }

    #[test]
    fn privacy_removes_live_status_as_an_ordinary_close_and_public_restores_it() {
        let id = CaudraId::generate();
        let (server, feed, terminals) = serve(vec![id], SERVE_LIMITS);
        let lease = SessionLease::acquire(&server.state_dir, id).unwrap();
        feed.hosted(id, working());
        terminals.list(vec![listed(id, blocked())]);
        let mut events = Events::open(&server);
        let [public]: [SessionStatus; 1] = events.snapshot(&server).try_into().unwrap();
        lease.set_private(true).unwrap();
        assert_eq!(events.change(&server), public.closed());
        assert!(Events::open(&server).snapshot(&server).is_empty());
        lease.set_private(false).unwrap();
        let restored = events.change(&server);
        assert_eq!(restored.session, public.session);
        assert_eq!(restored.holder, public.holder);
    }

    #[test]
    fn only_changes_are_sent() {
        let own = CaudraId::generate();
        let theirs = CaudraId::generate();
        let (server, feed, terminals) = serve(vec![own], SERVE_LIMITS);
        terminals.list(vec![listed(theirs, working())]);
        let mut events = Events::open(&server);
        events.snapshot(&server);

        feed.hosted(own, working());
        let first = events.change(&server);
        terminals.list(vec![listed(theirs, blocked())]);
        let second = events.change(&server);

        assert_eq!(
            first,
            SessionStatus::new(own, Holder::Server, Some(working()))
        );
        assert_eq!(
            second,
            SessionStatus::new(theirs, Holder::Terminal, Some(blocked()))
        );
    }

    #[test]
    fn a_session_is_told_again_once_its_holder_first_saves_it() {
        let session = Session::<Message, Value, Value>::new(MODEL, CWD);
        let (server, _feed, terminals) = serve(Vec::new(), SERVE_LIMITS);
        terminals.list(vec![listed(session.id, working())]);
        let mut events = Events::open(&server);
        let [unsaved]: [SessionStatus; 1] = events.snapshot(&server).try_into().unwrap();
        assert!(!unsaved.saved);

        SessionDatabase::open_state(&server.state_dir)
            .unwrap()
            .save(&session, None)
            .unwrap();

        assert_eq!(
            events.change(&server),
            SessionStatus {
                saved: true,
                ..unsaved
            }
        );
    }

    #[test]
    fn subagents_past_the_listed_ones_are_counted() {
        let own = CaudraId::generate();
        let (server, feed, _terminals) = serve(vec![own], SERVE_LIMITS);
        let running = (0..=MAX_LISTED_SUBAGENTS)
            .map(|index| PaneSubagent {
                id: format!("{SUBAGENT_ID}-{index}"),
                name: SUBAGENT_NAME.to_owned(),
                started_at_ms: 0,
            })
            .collect();
        feed.hosted(own, Activity::new(PaneState::Working, running));

        let [status] = Events::open(&server).snapshot(&server).try_into().unwrap();

        assert_eq!(status.subagents.len(), MAX_LISTED_SUBAGENTS);
        assert_eq!(status.more, 1);
    }

    #[test]
    fn a_session_the_server_still_stops_says_so() {
        let own = CaudraId::generate();
        let (host, _detaches) =
            Echo::hosting_stopping(vec![OpenSession { id: own, cwd: None }], vec![own]);
        let server = TestServer::start_with_status(SERVE_LIMITS, host, no_status());

        let [status] = Events::open(&server).snapshot(&server).try_into().unwrap();

        assert!(status.stopping);
        assert_eq!(status.holder, Some(Holder::Server));
    }

    #[test]
    fn a_holder_that_exits_is_no_longer_in_a_terminal() {
        let (server, _feed, _terminals) = serve(Vec::new(), SERVE_LIMITS);
        let theirs = CaudraId::generate();
        let holder = LeaseHolder::spawn(&server.state_dir, theirs);
        let mut events = Events::open(&server);
        assert_eq!(
            events.snapshot(&server),
            [SessionStatus::new(theirs, Holder::Terminal, None)]
        );

        drop(holder);

        assert_eq!(
            events.change(&server),
            SessionStatus::new(theirs, Holder::Terminal, None).closed()
        );
    }

    #[test]
    fn what_the_host_told_of_a_session_it_no_longer_runs_is_forgotten() {
        let (server, feed, _terminals) = serve(Vec::new(), SERVE_LIMITS);
        feed.hosted(CaudraId::generate(), working());

        assert!(Events::open(&server).snapshot(&server).is_empty());
        assert!(feed.hosted_sessions().is_empty());
    }

    #[test]
    fn what_the_host_told_of_a_session_that_ended_is_forgotten_without_a_stream() {
        let (_server, feed, _terminals) = serve(Vec::new(), SERVE_LIMITS);

        for _ in 0..CLOSE_CYCLES {
            let session = CaudraId::generate();
            feed.hosted(session, working());
            feed.ended(session);
        }

        assert!(feed.hosted_sessions().is_empty());
    }

    #[test]
    fn subagent_names_are_cut_to_what_a_peer_may_list() {
        let long = PaneSubagent {
            id: SUBAGENT_ID.to_owned(),
            name: SUBAGENT_NAME.repeat(MAX_LABEL_BYTES),
            started_at_ms: 0,
        };

        let activity = Activity::new(PaneState::Working, vec![long]);

        assert_eq!(activity.subagents[0].name.len(), MAX_LABEL_BYTES);
    }

    #[test]
    fn hosted_changes_reach_a_stream_while_a_poll_hangs() {
        let own = CaudraId::generate();
        let (entered, started) = std_mpsc::channel();
        let (release, released) = std_mpsc::channel();
        let terminals = Arc::new(Hanging {
            asked: AtomicUsize::new(0),
            entered,
            released: Mutex::new(released),
        });
        let (server, feed) = serve_with(vec![own], SERVE_LIMITS, terminals);
        let _release = release;
        let mut events = Events::open(&server);
        events.snapshot(&server);
        started.recv_timeout(EVENT_BUDGET).expect(NEVER_POLLED);

        feed.hosted(own, working());

        assert_eq!(
            events.change(&server),
            SessionStatus::new(own, Holder::Server, Some(working()))
        );
    }

    /// A poll that never answers costs the server's stop no more than its
    /// runtime's budget, and fails the stop, since it is still running.
    #[test]
    fn a_stop_ends_within_its_budget_while_a_poll_never_answers() {
        let (entered, started) = std_mpsc::channel();
        let (_never_released, released) = std_mpsc::channel();
        let terminals = Arc::new(Hanging {
            asked: AtomicUsize::new(0),
            entered,
            released: Mutex::new(released),
        });
        let (server, _feed) = serve_with(Vec::new(), SERVE_LIMITS, terminals);
        let mut events = Events::open(&server);
        events.snapshot(&server);
        started.recv_timeout(EVENT_BUDGET).expect(NEVER_POLLED);
        let (stopped, stopping) = std_mpsc::channel();
        let serving = server.server;
        thread::spawn(move || {
            let _ = stopped.send(serving.stop());
        });

        let stopped = stopping
            .recv_timeout(DRAIN_BUDGET + RUNTIME_STOP_BUDGET + EVENT_BUDGET)
            .expect(STOP_HUNG);

        assert!(
            matches!(stopped, Err(ServeError::WorkStillRunning { budget }) if budget == RUNTIME_STOP_BUDGET),
            "{stopped:?}"
        );
    }

    /// A client that stopped reading while nothing changes falls behind on
    /// keepalives alone, and gives its slot up once they fill its buffer.
    #[test]
    fn a_stream_whose_client_stopped_reading_on_a_quiet_feed_frees_its_slot() {
        let runtime = Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        let state = TempDir::new().unwrap();
        let (host, _detaches) = Echo::hosting(Vec::new());
        let sources = Sources {
            feed: no_status(),
            host,
            state_dir: StateDir::from_path(state.path().to_owned()),
            links: None,
        };
        let slots = Arc::new(Semaphore::new(1));
        let (events, _unread) = mpsc::channel(STREAM_BUFFER);
        let stalled = Joined {
            snapshotted: false,
            _slot: Arc::clone(&slots).try_acquire_owned().unwrap(),
            ..joined(events)
        };
        let buffered = u32::try_from(STREAM_BUFFER).unwrap();

        let freed_after = runtime.block_on(async {
            let (joins, joining) = mpsc::unbounded_channel();
            let stop = CancellationToken::new();
            let hub = tokio::spawn(sources.run(joining, stop.clone()));
            joins.send(stalled).unwrap();
            let started = time::Instant::now();
            let freed = time::timeout(KEEP_ALIVE_EVERY * (buffered + 1), slots.acquire()).await;
            let freed_after = freed.map(|_| started.elapsed());
            stop.cancel();
            hub.await.unwrap();
            freed_after
        });

        let freed_after = freed_after.expect(NEVER_FREED);
        assert!(
            freed_after >= KEEP_ALIVE_EVERY * (buffered - 1),
            "{freed_after:?}"
        );
    }

    /// A stream whose device is signed out frees its slot as the sign-out
    /// fires, not at the next poll, though nothing changes.
    #[test]
    fn a_signed_out_stream_frees_its_slot_before_the_next_poll() {
        let runtime = Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        let state = TempDir::new().unwrap();
        let (host, _detaches) = Echo::hosting(Vec::new());
        let sources = Sources {
            feed: no_status(),
            host,
            state_dir: StateDir::from_path(state.path().to_owned()),
            links: None,
        };
        let slots = Arc::new(Semaphore::new(1));
        let closed = CancellationToken::new();
        let (events, mut received) = mpsc::channel(STREAM_BUFFER);
        let signed_in = Joined {
            snapshotted: false,
            closed: closed.clone(),
            _slot: Arc::clone(&slots).try_acquire_owned().unwrap(),
            ..joined(events)
        };

        let freed_after = runtime.block_on(async {
            let (joins, joining) = mpsc::unbounded_channel();
            let stop = CancellationToken::new();
            let hub = tokio::spawn(sources.run(joining, stop.clone()));
            joins.send(signed_in).unwrap();
            let _snapshot = received.recv().await.expect(NEVER_SENT);
            let signed_out = time::Instant::now();
            closed.cancel();
            let freed = time::timeout(KEEP_ALIVE_EVERY, slots.acquire()).await;
            let freed_after = freed.map(|_| signed_out.elapsed());
            stop.cancel();
            hub.await.unwrap();
            freed_after
        });

        assert!(freed_after.expect(NEVER_FREED) < POLL_EVERY);
    }

    /// A stream ends at its age, telling its page to renew it, and frees its
    /// slot, though its client keeps up, and the one its page opens next
    /// starts from a snapshot.
    #[test]
    fn a_stream_ends_at_its_age_and_the_next_starts_from_a_snapshot() {
        let runtime = Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        let state = TempDir::new().unwrap();
        let (host, _detaches) = Echo::hosting(Vec::new());
        let sources = Sources {
            feed: no_status(),
            host,
            state_dir: StateDir::from_path(state.path().to_owned()),
            links: None,
        };
        let slots = Arc::new(Semaphore::new(1));
        let join = |events| {
            let slot = Arc::clone(&slots).try_acquire_owned().unwrap();
            Joined::new(
                events,
                slot,
                Lifetime::starting_now(SHORT_LIFETIME).hold_open(),
                CancellationToken::new(),
            )
        };

        let (first, last, ended_after, next) = runtime.block_on(async {
            let (joins, joining) = mpsc::unbounded_channel();
            let stop = CancellationToken::new();
            let hub = tokio::spawn(sources.run(joining, stop.clone()));
            let (events, mut received) = mpsc::channel(STREAM_BUFFER);
            let opened = time::Instant::now();
            joins.send(join(events)).unwrap();
            let first = rendered(received.recv().await.expect(NEVER_SENT)).await;
            let read_to_its_end = async {
                let mut last = None;
                while let Some(event) = received.recv().await {
                    last = Some(event);
                }
                last
            };
            let last = time::timeout(MAX_STREAM_AGE + KEEP_ALIVE_EVERY, read_to_its_end)
                .await
                .expect(NEVER_ENDED)
                .expect(NEVER_SENT);
            let ended_after = opened.elapsed();
            let last = rendered(last).await;
            let (events, mut received) = mpsc::channel(STREAM_BUFFER);
            joins.send(join(events)).unwrap();
            let next = rendered(received.recv().await.expect(NEVER_SENT)).await;
            stop.cancel();
            hub.await.unwrap();
            (first, last, ended_after, next)
        });

        let snapshot = format!("{EVENT_FIELD}{SNAPSHOT_EVENT}");
        assert!(first.starts_with(&snapshot), "{first}");
        assert!(
            last.starts_with(&format!("{EVENT_FIELD}{RENEW_EVENT}")),
            "{last}"
        );
        assert!(
            (MAX_STREAM_AGE..MAX_STREAM_AGE + KEEP_ALIVE_EVERY).contains(&ended_after),
            "{ended_after:?}"
        );
        assert!(next.starts_with(&snapshot), "{next}");
    }

    /// A server hosting [`STALLED_SESSIONS`] sessions, each with its
    /// subagents listed under long names, so a snapshot outgrows what a
    /// socket and hyper buffer between them.
    fn serve_large() -> (TestServer, StatusFeed, Vec<CaudraId>) {
        let own: Vec<CaudraId> = (0..STALLED_SESSIONS)
            .map(|_| CaudraId::generate())
            .collect();
        let (server, feed, _terminals) = serve(own.clone(), SERVE_LIMITS);
        let named = |index: usize| PaneSubagent {
            id: format!("{SUBAGENT_ID}-{index}"),
            name: SUBAGENT_NAME.repeat(MAX_LABEL_BYTES / SUBAGENT_NAME.len()),
            started_at_ms: 0,
        };
        let running: Vec<PaneSubagent> = (0..MAX_LISTED_SUBAGENTS).map(named).collect();
        for &session in &own {
            feed.hosted(session, Activity::new(PaneState::Working, running.clone()));
        }
        (server, feed, own)
    }

    /// Every slot taken by a stream of `token` whose client stopped reading
    /// once its snapshot began.
    fn stall_every_slot(server: &TestServer, token: &str) -> Vec<TcpStream> {
        server.block_on(async {
            let mut stalled_streams = Vec::new();
            for _ in 0..MAX_STREAMS {
                stalled_streams.push(stalled(server, token).await);
            }
            stalled_streams
        })
    }

    fn open_status(server: &TestServer, token: &str) -> StatusCode {
        let request = server.request(Method::GET, STATUS_PATH).bearer_auth(token);
        server.block_on(async { request.send().await.unwrap().status() })
    }

    /// What a stream `token` opens gets, as soon as it is 200 or once
    /// [`EVENT_BUDGET`] has passed.
    fn opened_within_budget(server: &TestServer, token: &str) -> StatusCode {
        let deadline = Instant::now() + EVENT_BUDGET;
        loop {
            let status = open_status(server, token);
            if status == StatusCode::OK || Instant::now() > deadline {
                break status;
            }
        }
    }

    /// Clients that stopped reading, with more queued than their sockets
    /// take, fall behind and give their slots up to new streams.
    #[test]
    fn a_stream_whose_client_stopped_reading_frees_its_slot() {
        let (server, feed, own) = serve_large();
        let token = server.device_token();
        let _stalled = stall_every_slot(&server, &token);

        for &session in own.iter().take(STREAM_BUFFER + 1) {
            feed.hosted(session, blocked());
        }

        assert_eq!(opened_within_budget(&server, &token), StatusCode::OK);
    }

    /// Signing a device out frees the slots its stalled streams hold though
    /// nothing changes and hyper never polls their bodies again, and their
    /// responses end once their clients read again.
    #[test]
    fn signing_a_device_out_frees_the_slots_of_its_stalled_streams() {
        let (server, _feed, _own) = serve_large();
        let token = server.device_token();
        let other = server.device_token();
        let device = server.device_id(&token);
        let stalled_streams = stall_every_slot(&server, &token);
        let opened = time::Instant::now();
        assert_eq!(
            open_status(&server, &other),
            StatusCode::SERVICE_UNAVAILABLE
        );

        server.sign_out(&device);

        assert_eq!(
            opened_within_budget(&server, &other),
            StatusCode::OK,
            "{NEVER_FREED}"
        );
        let ended_by = opened + SERVE_LIMITS.lifetime + DRAIN_BUDGET + EVENT_BUDGET;
        server.block_on(async {
            for mut stalled_stream in stalled_streams {
                time::timeout_at(ended_by, read_to_end(&mut stalled_stream))
                    .await
                    .expect(NEVER_CLOSED);
            }
        });
    }

    #[test]
    fn a_stream_opened_again_starts_from_what_is_open_now() {
        let own = CaudraId::generate();
        let (server, feed, _terminals) = serve(vec![own], SERVE_LIMITS);
        let mut first = Events::open(&server);
        first.snapshot(&server);
        drop(first);

        feed.hosted(own, blocked());

        assert_eq!(
            Events::open(&server).snapshot(&server),
            [SessionStatus::new(own, Holder::Server, Some(blocked()))]
        );
    }

    #[test]
    fn a_stream_that_falls_behind_is_dropped() {
        let own = CaudraId::generate();
        let (events, mut received) = mpsc::channel(1);
        let mut streams = vec![joined(events)];
        let sent = Told::default();
        let current = Told {
            sessions: BTreeMap::from([(
                own,
                SessionStatus::new(own, Holder::Server, Some(working())),
            )]),
            ..Told::default()
        };

        tell(&mut streams, &sent, &current);
        tell(&mut streams, &current, &sent);

        assert!(streams.is_empty());
        assert!(received.try_recv().is_ok());
        assert!(received.is_closed());
    }

    #[test]
    fn a_stream_opens_in_two_events_however_many_nodes_changed() {
        let (events, received) = mpsc::channel(OPENING_EVENTS);
        let mut streams = vec![Joined {
            snapshotted: false,
            ..joined(events)
        }];
        let current = Told {
            nodes: (0..STREAM_BUFFER)
                .map(|index| {
                    let node = index.to_string();
                    let presence = NodePresence {
                        node: node.clone(),
                        online: true,
                        revoked: false,
                        instances: Vec::new(),
                    };
                    (node, presence)
                })
                .collect(),
            ..Told::default()
        };

        tell(&mut streams, &Told::default(), &current);

        assert_eq!(streams.len(), 1);
        assert_eq!(received.len(), OPENING_EVENTS);
    }

    #[test]
    fn a_stream_whose_client_went_is_dropped_though_nothing_changed() {
        let (events, received) = mpsc::channel(STREAM_BUFFER);
        let mut streams = vec![joined(events)];
        drop(received);

        tell(&mut streams, &Told::default(), &Told::default());

        assert!(streams.is_empty());
    }

    #[test]
    fn streams_past_the_cap_are_refused() {
        let (server, _feed, _terminals) = serve(Vec::new(), SERVE_LIMITS);
        let _open: Vec<Events> = (0..MAX_STREAMS).map(|_| Events::open(&server)).collect();
        let token = server.device_token();

        let reply = server.send(Method::GET, STATUS_PATH, |request| {
            request.bearer_auth(token)
        });

        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(reply.body, TOO_MANY_STREAMS);
    }

    #[test]
    fn a_stream_needs_a_credential() {
        let (server, _feed, _terminals) = serve(Vec::new(), SERVE_LIMITS);

        let reply = server.send(Method::GET, STATUS_PATH, |request| request);

        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn a_stream_outlives_the_connection_lifetime() {
        let own = CaudraId::generate();
        let (server, feed, _terminals) = serve(
            vec![own],
            Limits {
                lifetime: SHORT_LIFETIME,
                ..SERVE_LIMITS
            },
        );
        let mut events = Events::open(&server);
        events.snapshot(&server);
        thread::sleep(SHORT_LIFETIME + DRAIN_BUDGET);

        feed.hosted(own, working());

        assert_eq!(
            events.change(&server),
            SessionStatus::new(own, Holder::Server, Some(working()))
        );
    }
}
