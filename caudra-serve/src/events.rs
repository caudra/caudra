//! `GET /api/events`: the page's event stream, as server-sent events. It tells
//! what every live session does: a stream opens with the server's info, a
//! snapshot of every session open anywhere, the ones the server hosts and
//! the ones a terminal of this user holds, and the projects, terminals,
//! session list clock and browsers of the server's own node and of each
//! linked one, then tells only what changed.
//! The server's own sessions are told by its host as they change, and those
//! of the processes linked to it as they announce them; leases, whether the
//! store saved each session, and whether the session list or a board changed
//! are asked once a second, and only while a stream is open.
//! The projects, terminals and browsers are listed again as they say they
//! changed, and only while a stream is open; a linked node's are fetched
//! again by the link hub as the node says they changed. A stream also tells
//! each time a node links, unlinks, or is revoked.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::future;
use std::mem;
use std::ops::Not;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::Extension;
use axum::extract::State;
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use caudra_agent::peers::{bound_label, listed_shells};
use caudra_link::Management;
use caudra_link::control::ProcessKind;
use caudra_link::todos::TodoSummary;
use caudra_storage::id::{SessionId, SpaceId};
#[cfg(test)]
use caudra_storage::present;
use caudra_storage::sessions::{SessionDatabase, SessionError, session_holders};
use caudra_storage::spaces::{HubTree, SpaceTree, told_space};
use caudra_storage::{StateDir, StorageError};
use caudra_terminal_host::status::{
    BlockKind, PaneMode, PaneShell, PaneState, PaneSubagent, RequestDelay, SessionStall, StallCause,
};
use futures_util::stream::{self, FuturesUnordered, StreamExt};
use http::StatusCode;
use http::header::CONNECTION;
#[cfg(test)]
use serde::Deserialize;
use serde::Serialize;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::task::{JoinError, JoinSet};
use tokio::time::{self, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::acp_socket::AcpConnector;
use crate::apps::{AppFrames, AppStand};
use crate::auth::{Principal, unauthorized};
use crate::browser::BrowserState;
use crate::device_routes::OpenRoute;
use crate::lifetime::{Hold, Lifetime};
use crate::link::{InstanceView, LinkHub, SpacesView};
use crate::node::{ChangeCounts, SELF_NODE, SessionsClock};
use crate::projects::{Project, Projects};
use crate::route::Route;
use crate::routes::{AppState, ServerInfo};
use crate::sessions::{SessionVisibility, split_holders};

pub(crate) const EVENTS_PATH: &str = "/api/events";
/// The most subagents a session lists; the rest it only counts.
pub const MAX_LISTED_SUBAGENTS: usize = 8;
const POLL_EVERY: Duration = Duration::from_secs(1);
/// Well inside the idle timeout of a proxy or browser, so a stream that
/// went quiet is still open, one that died fails its next write, and one
/// whose client stopped reading falls behind and is dropped.
const KEEP_ALIVE_EVERY: Duration = Duration::from_secs(15);
/// The events a stream may fall behind by, past those it opened with,
/// before it is dropped. A client that reconnects starts again from a
/// snapshot.
const STREAM_BUFFER: usize = 64;
/// How long a stream lasts before the server ends it and its page opens
/// another from a fresh snapshot, so none holds its slot longer, however
/// much the sockets and buffers between them take from a client that
/// stopped reading.
const MAX_STREAM_AGE: Duration = Duration::from_secs(10 * 60);
/// Every browser tab holds one, so many tabs across a few devices.
const MAX_STREAMS: usize = 32;
/// The state changes kept for the push notifier between its wake-ups, so a
/// server with push off keeps no more than these.
const MAX_PENDING_TRANSITIONS: usize = 256;
const INFO_EVENT: &str = "info";
const SNAPSHOT_EVENT: &str = "snapshot";
const STATUS_EVENT: &str = "status";
pub(crate) const PROJECTS_EVENT: &str = "projects";
pub(crate) const TERMINALS_EVENT: &str = "terminals";
pub(crate) const SESSIONS_EVENT: &str = "sessions";
pub(crate) const BROWSER_EVENT: &str = "browser";
/// A node's computers changed: its computers clock moved.
pub(crate) const COMPUTERS_EVENT: &str = "computers";
pub(crate) const NODE_EVENT: &str = "node";
pub(crate) const NODES_EVENT: &str = "nodes";
/// The signed-in devices changed: their clock moved.
pub(crate) const DEVICES_EVENT: &str = "devices";
/// A repository's board changed: its clock moved.
pub(crate) const BOARD_EVENT: &str = "board";
/// Where each installed app stands, which a stream opens with.
pub(crate) const APPS_SNAPSHOT_EVENT: &str = "apps";
/// An app was published, rolled back or removed, or its state changed: its revision or state
/// clock moved. A removed app names no revision.
pub(crate) const APPS_EVENT: &str = "apps_changed";
/// The hub's inbox may have changed: its version moved. Told only where the hub routes mail.
pub(crate) const INBOX_EVENT: &str = "inbox";
/// The spaces or what they hold changed: their revision moved. Told only while spaces are used,
/// and once more as the last one goes.
const SPACES_EVENT: &str = "spaces";
/// The last event of a stream that reached its age, which its page answers
/// by opening another at once, still showing what it heard until the new
/// snapshot replaces it.
const RENEW_EVENT: &str = "renew";
const RENEW_DATA: &str = "{}";
const CLOSE: &str = "close";
pub(crate) const TOO_MANY_STREAMS: &str =
    "too many Caudra tabs are open on this server. Close one and reload";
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
    /// The shell commands still running, in a turn or in the background.
    pub shells: usize,
    /// The newest of them, oldest first, at most
    /// [`MAX_LISTED_SHELLS`](caudra_agent::peers::MAX_LISTED_SHELLS).
    pub running_shells: Vec<PaneShell>,
    /// The list the main agent last committed. `None` where it never wrote
    /// one, and where the holder does not say, as a terminal too old to
    /// tell it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todos: Option<TodoSummary>,
    #[serde(default)]
    pub mode: PaneMode,
    /// Why the main agent's request takes unusually long, if it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<RequestDelay>,
    /// The provider that gives the session no answers, and who waits for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall: Option<SessionStall>,
}

/// The first [`MAX_LISTED_SUBAGENTS`] of `subagents` under names cut to
/// what a peer may list, and how many more run.
fn listed(mut subagents: Vec<PaneSubagent>) -> (Vec<PaneSubagent>, usize) {
    let more = subagents.len().saturating_sub(MAX_LISTED_SUBAGENTS);
    subagents.truncate(MAX_LISTED_SUBAGENTS);
    for subagent in &mut subagents {
        bound_label(&mut subagent.name);
    }
    (subagents, more)
}

/// `stall` under a subagent's name cut to what a peer may list.
pub fn listed_stall(mut stall: SessionStall) -> SessionStall {
    if let Some(subagent) = &mut stall.subagent {
        bound_label(&mut subagent.name);
    }
    stall
}

impl Activity {
    /// The subagents and shells still running, in the turn or after it.
    pub(crate) fn background(&self) -> usize {
        self.subagents.len() + self.more + self.shells
    }

    /// `state`, with the first [`MAX_LISTED_SUBAGENTS`] of `subagents`
    /// listed under names cut to what a peer may list, the newest of
    /// `shells`, and the rest counted.
    pub fn new(state: PaneState, subagents: Vec<PaneSubagent>, shells: Vec<PaneShell>) -> Self {
        let (subagents, more) = listed(subagents);
        Self {
            state,
            subagents,
            more,
            shells: shells.len(),
            running_shells: listed_shells(shells),
            todos: None,
            mode: PaneMode::Build,
            request: None,
            stall: None,
        }
    }
}

/// Where the event stream learns what each session the server hosts does:
/// its host tells it. What the processes linked to the server hold, they
/// announce over their links.
#[derive(Clone, Default)]
pub struct StatusFeed(Arc<Feed>);

#[derive(Default)]
struct Feed {
    hosted: Mutex<HashMap<SessionId, Hosted>>,
    transitions: Mutex<VecDeque<Transition>>,
    changed: Changes,
    /// Marked each time a hosted session changes or ends, for every receiver at once.
    sessions: watch::Sender<()>,
}

/// Wakes the event streams, the push notifier and the live notifier each on
/// its own, so none takes another's wake-up.
#[derive(Default)]
pub(crate) struct Changes {
    streams: Notify,
    alerts: Notify,
    live: Notify,
}

impl Changes {
    pub(crate) fn notify_one(&self) {
        self.streams.notify_one();
        self.alerts.notify_one();
        self.live.notify_one();
    }

    pub(crate) async fn live(&self) {
        self.live.notified().await;
    }

    pub(crate) async fn streams(&self) {
        self.streams.notified().await;
    }

    pub(crate) async fn alerts(&self) {
        self.alerts.notified().await;
    }
}

/// What stalls a session as it moved, and whether its user was alerted of
/// that already, so an ask answered meanwhile repeats no alert.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StallTold {
    pub cause: Option<StallCause>,
    pub told: bool,
}

impl StallTold {
    /// The session's `stall` now, where it told `before` in the state it was
    /// in then.
    pub(crate) fn after(stall: Option<&SessionStall>, before: Option<(PaneState, Self)>) -> Self {
        Self {
            cause: stall.map(|stall| stall.cause),
            told: stall.is_some()
                && before.is_some_and(|(state, before)| {
                    before.told || state == PaneState::Blocked(Some(BlockKind::Provider))
                }),
        }
    }
}

struct Hosted {
    activity: Activity,
    stall: StallTold,
    told_at: Instant,
}

/// A hosted session moved from one state to another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Transition {
    pub session: SessionId,
    pub before: PaneState,
    pub now: PaneState,
    /// The subagents and shells running as it moved.
    pub background: usize,
    pub stall: StallTold,
}

impl StatusFeed {
    /// What `session`, which the server hosts, does now. It only hands the
    /// change on, so a host may call it under its own locks.
    pub fn hosted(&self, session: SessionId, activity: Activity) {
        let now = activity.state;
        let background = activity.background();
        let (before, stall) = {
            let mut sessions = self.hosted_sessions();
            let before = sessions
                .get(&session)
                .map(|hosted| (hosted.activity.state, hosted.stall));
            let stall = StallTold::after(activity.stall.as_ref(), before);
            sessions.insert(
                session,
                Hosted {
                    activity,
                    stall,
                    told_at: Instant::now(),
                },
            );
            (before.map(|(state, _)| state), stall)
        };
        self.transition(session, before, now, background, stall);
        self.0.changed.notify_one();
        self.0.sessions.send_replace(());
    }

    fn transition(
        &self,
        session: SessionId,
        before: Option<PaneState>,
        now: PaneState,
        background: usize,
        stall: StallTold,
    ) {
        if let Some(before) = before.filter(|&before| before != now) {
            let mut transitions = self.pending_transitions();
            if transitions.len() == MAX_PENDING_TRANSITIONS {
                transitions.pop_front();
            }
            transitions.push_back(Transition {
                session,
                before,
                now,
                background,
                stall,
            });
        }
    }

    /// `session`, which the server hosted, has closed, so nothing it told is
    /// kept, whether a stream is open or not.
    pub fn ended(&self, session: SessionId) {
        if self.hosted_sessions().remove(&session).is_some() {
            self.0.changed.notify_one();
            self.0.sessions.send_replace(());
        }
    }

    /// Marked changed each time a session the server hosts changes or ends.
    pub(crate) fn session_changes(&self) -> watch::Receiver<()> {
        self.0.sessions.subscribe()
    }

    #[cfg(test)]
    pub(crate) fn session_watchers(&self) -> usize {
        self.0.sessions.receiver_count()
    }

    /// What `session`, which the server hosts, last told it does.
    pub(crate) fn activity(&self, session: SessionId) -> Option<Activity> {
        self.hosted_sessions()
            .get(&session)
            .map(|hosted| hosted.activity.clone())
    }

    /// Wakes as a session the server hosts changes, for the push notifier.
    pub(crate) async fn alerted(&self) {
        self.0.changed.alerts().await;
    }

    /// Wakes as a session the server hosts changes, for the live notifier.
    pub(crate) async fn live_changed(&self) {
        self.0.changed.live().await;
    }

    /// Every state change of a hosted session since the last call, oldest
    /// first, so the push notifier misses none that a turn passed through
    /// between two of its wake-ups.
    pub(crate) fn take_transitions(&self) -> Vec<Transition> {
        self.pending_transitions().drain(..).collect()
    }

    fn pending_transitions(&self) -> MutexGuard<'_, VecDeque<Transition>> {
        self.0
            .transitions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn hosted_sessions(&self) -> MutexGuard<'_, HashMap<SessionId, Hosted>> {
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
    /// The holder's tenure of the session. It rises when another process
    /// behind the same instance takes the session over, as another TUI of a
    /// `caudra node` does.
    pub tenure: u64,
}

/// One session, as a stream tells it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct SessionStatus {
    pub session: SessionId,
    /// The node that holds the session, [`SELF_NODE`] for the server's own.
    pub node: String,
    /// `None` where the holder does not say, as a terminal on Windows, and
    /// once the session is open nowhere.
    pub state: Option<PaneState>,
    pub subagents: Vec<PaneSubagent>,
    pub more: usize,
    /// The shell executions still running. `None` where the holder does not
    /// say, as a node too old to tell them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shells: Option<usize>,
    /// The newest shell commands still running, oldest first, where the
    /// holder lists them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub running_shells: Vec<PaneShell>,
    /// The main agent's todo list. `None` where it never wrote one, and where
    /// the holder does not say, as a terminal or a node too old to tell it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todos: Option<TodoSummary>,
    /// Whether the main agent builds or plans. `None` where the holder does
    /// not say, as a terminal or a node too old to tell it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<PaneMode>,
    /// Why the main agent's request takes unusually long, where the holder
    /// says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<RequestDelay>,
    /// The provider that gives the session no answers, and who waits for it,
    /// where the holder says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall: Option<SessionStall>,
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
    /// The store of the session's node saved it, so the node's lists hold
    /// it. A session is told open before its holder first saves it. A
    /// remote node tells when its own store saved one, over a link that
    /// negotiated `native`.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub saved: bool,
    /// The space it works in, `null` while nobody decided it and where the
    /// server does not have the space its node told. Absent for General, and
    /// while nobody uses spaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, serde(deserialize_with = "present"))]
    pub space: Option<Option<SpaceId>>,
}

/// Whether a node has a process linked now, whether the server revoked it,
/// each linked instance's policy, whether it lets the server manage it, and
/// where it stands with the server's spaces, as a stream tells it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct NodePresence {
    pub node: String,
    pub online: bool,
    pub revoked: bool,
    /// The hub removed the node, which a new invitation pairs again.
    #[serde(skip_serializing_if = "Not::not")]
    pub removed: bool,
    pub instances: Vec<InstanceView>,
    /// `None` once the server holds nothing of the node, as after a revoke.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub management: Option<Management>,
    /// A process of the node last tried to link speaking another link wire
    /// version, so one of the two machines needs a Caudra update.
    #[serde(skip_serializing_if = "Not::not")]
    pub incompatible: bool,
    /// `None` while the spaces are not in use, and for a process of this
    /// machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spaces: Option<SpacesView>,
}

/// What the streams were told: every session open anywhere, each node
/// that linked, unlinked, was revoked, or shared a policy since the server
/// started, the lists of the server's own node and of each linked one, and
/// the clock of each board of the server's own node, the clock of the
/// signed-in devices, where each installed app stands, the version of the hub's inbox, and the
/// spaces.
#[derive(Default)]
struct Told {
    sessions: BTreeMap<SessionId, SessionStatus>,
    nodes: BTreeMap<String, NodePresence>,
    lists: Lists,
    linked: BTreeMap<String, Lists>,
    boards: Arc<BTreeMap<String, u64>>,
    devices: u64,
    apps: Arc<BTreeMap<String, AppStand>>,
    inbox: Option<u64>,
    spaces: Arc<HubTree>,
}

/// An `apps_changed` event, and one app of an `apps` event. A removed app has neither revision
/// nor clocks.
#[derive(Serialize)]
struct AppsTold<'a> {
    app: &'a str,
    revision: Option<&'a str>,
    state_clock: Option<u64>,
    activity_clock: Option<u64>,
    /// Moves as the app's health or the reasons behind it change.
    health_clock: Option<u64>,
}

impl<'a> From<&'a AppStand> for AppsTold<'a> {
    fn from(stand: &'a AppStand) -> Self {
        Self {
            app: &stand.clock.name,
            revision: Some(&stand.clock.revision),
            state_clock: Some(stand.clock.state_clock),
            activity_clock: Some(stand.clock.activity_clock),
            health_clock: Some(stand.health_clock),
        }
    }
}

/// A `devices` event: the signed-in devices may have changed.
#[derive(Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct DevicesTold {
    pub clock: u64,
}

/// An `inbox` event: the hub's inbox may have changed.
#[derive(Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct InboxTold {
    pub version: u64,
}

/// A `spaces` event: the spaces or what they hold changed.
#[derive(Serialize)]
struct SpacesTold {
    revision: u64,
}

/// What a node lists, each as its event tells it, `None` until first
/// listed.
#[derive(Clone, Default)]
pub(crate) struct Lists {
    pub projects: Option<Arc<str>>,
    pub terminals: Option<Arc<str>>,
    /// Moves as the session list may have changed.
    pub clock: Option<u64>,
    pub browsers: BTreeMap<String, BrowserState>,
    /// Moves as the node's computers may have changed.
    pub computers: Option<u64>,
}

/// A `projects` event: what `GET /projects` answers.
#[derive(Serialize)]
struct ProjectsTold<'a, T: ?Sized> {
    node: &'a str,
    tree: &'a T,
}

/// A `terminals` event: what `GET /terminals` answers.
#[derive(Serialize)]
struct TerminalsTold<'a, T: ?Sized> {
    node: &'a str,
    terminals: &'a T,
}

/// A `sessions` event.
#[derive(Serialize)]
struct SessionsTold<'a> {
    node: &'a str,
    clock: u64,
}

/// A `board` event.
#[derive(Serialize)]
struct BoardTold<'a> {
    node: &'a str,
    repository: &'a str,
    clock: u64,
}

/// A `computers` event: what `GET /computers` answers may have changed.
#[derive(Serialize)]
struct ComputersTold<'a> {
    node: &'a str,
    clock: u64,
}

/// A `browser` event: one project's browser.
#[derive(Serialize)]
struct BrowserTold<'a> {
    node: &'a str,
    #[serde(flatten)]
    browser: &'a BrowserState,
}

/// What the lists were last listed for: the changes the node told, the
/// session list clock, how often what the lists show of the sessions
/// open changed, and the revision of the spaces.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Versions {
    counts: ChangeCounts,
    clock: u64,
    opened: u64,
    spaces: u64,
}

/// What one listing found, `None` for each list it was not asked for. A
/// listing of the projects that failed is `Some(None)`.
struct Listed {
    projects: Option<Option<Arc<str>>>,
    terminals: Option<Arc<str>>,
    browsers: Option<BTreeMap<String, BrowserState>>,
}

impl SessionStatus {
    fn new(session: SessionId, holder: Holder, activity: Option<Activity>) -> Self {
        let (state, subagents, more, shells, running_shells, todos, mode, request, stall) =
            activity.map_or(
                (
                    None,
                    Vec::new(),
                    0,
                    None,
                    Vec::new(),
                    None,
                    None,
                    None,
                    None,
                ),
                |activity| {
                    (
                        Some(activity.state),
                        activity.subagents,
                        activity.more,
                        Some(activity.shells),
                        activity.running_shells,
                        activity.todos,
                        Some(activity.mode),
                        activity.request,
                        activity.stall,
                    )
                },
            );
        Self {
            session,
            node: SELF_NODE.to_owned(),
            state,
            subagents,
            more,
            shells,
            running_shells,
            todos,
            mode,
            request,
            stall,
            holder: Some(holder),
            stopping: false,
            held_by: None,
            offline: false,
            saved: false,
            space: None,
        }
    }

    /// A session of a linked node, which a terminal holds when a TUI does
    /// and the server otherwise.
    pub(crate) fn held(
        session: SessionId,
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
            shells: None,
            running_shells: Vec::new(),
            todos: None,
            mode: None,
            request: None,
            stall: None,
            holder: Some(holder),
            stopping: false,
            held_by: Some(held_by),
            offline,
            saved: false,
            space: None,
        }
    }

    /// The session as the server's own node tells it: held by a terminal of
    /// the server's state whose link serves the server nothing, so the page
    /// reaches the session, and offers to take it over, through the server.
    pub(crate) fn in_local_terminal(self) -> Self {
        Self {
            node: SELF_NODE.to_owned(),
            holder: Some(Holder::Terminal),
            held_by: None,
            ..self
        }
    }

    /// What a linked node told its session runs: `subagents`, as many
    /// `more` it does not list, `shells`, the newest of them it lists, its
    /// `todos`, held to the bounds a list told here keeps, and its `mode`.
    pub(crate) fn running(
        self,
        subagents: Vec<PaneSubagent>,
        more: usize,
        shells: usize,
        running_shells: Vec<PaneShell>,
        todos: Option<TodoSummary>,
        mode: Option<PaneMode>,
    ) -> Self {
        let (subagents, unlisted) = listed(subagents);
        Self {
            subagents,
            more: more.saturating_add(unlisted),
            shells: Some(shells),
            running_shells: listed_shells(running_shells),
            todos,
            mode,
            ..self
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
            shells: None,
            running_shells: Vec::new(),
            todos: None,
            mode: None,
            request: None,
            stall: None,
            holder: None,
            stopping: false,
            held_by: None,
            offline: false,
            saved: false,
            space: self.space,
        }
    }
}

/// The streams open and the task that tells them.
pub(crate) struct EventHub {
    joins: mpsc::UnboundedSender<Joined>,
    streams: Arc<Semaphore>,
}

/// A stream the hub tells, until its client falls behind or goes, it
/// reaches its age, or `closed` fires as its device is signed out. It holds
/// the stream's slot and its connection open, so dropping it frees both
/// though the client stopped reading.
struct Joined {
    events: mpsc::Sender<Event>,
    /// Takes the events the stream opens with, however many, until it is
    /// told them.
    opening: Option<oneshot::Sender<Vec<Event>>>,
    /// A poll answered since it joined.
    polled: bool,
    ends_at: time::Instant,
    closed: CancellationToken,
    _slot: OwnedSemaphorePermit,
    _held: Hold,
    /// The way its device holds it open, which the Devices panel lists.
    _route: Option<OpenRoute>,
}

impl Joined {
    fn new(
        events: mpsc::Sender<Event>,
        opening: oneshot::Sender<Vec<Event>>,
        slot: OwnedSemaphorePermit,
        held: Hold,
        route: Option<OpenRoute>,
        closed: CancellationToken,
    ) -> Self {
        Self {
            events,
            opening: Some(opening),
            polled: false,
            ends_at: time::Instant::now() + MAX_STREAM_AGE,
            closed,
            _slot: slot,
            _held: held,
            _route: route,
        }
    }

    fn signed_in(&self) -> bool {
        let signed_in = !self.closed.is_cancelled();
        if !signed_in {
            tracing::debug!("dropped an event stream whose device was signed out");
        }
        signed_in
    }

    fn send(&self, name: &'static str, data: &str) -> bool {
        self.events.try_send(event(name, data)).is_ok()
    }

    /// Queues a comment behind what the stream was told, so a client that
    /// stopped reading falls behind though nothing changes.
    fn keep_alive(&self) -> bool {
        self.opening.is_some() || self.events.try_send(Event::default().comment("")).is_ok()
    }
}

struct Sources {
    feed: StatusFeed,
    host: Arc<dyn AcpConnector>,
    state_dir: StateDir,
    links: Option<Arc<LinkHub>>,
    /// The server's info, every stream's first event and told again as the
    /// hub is renamed.
    info: watch::Receiver<ServerInfo>,
    /// The server's own node's projects, and through them its terminals and
    /// browsers.
    projects: Arc<Projects>,
    clock: Arc<Mutex<SessionsClock>>,
    devices: watch::Receiver<u64>,
    apps: Arc<AppFrames>,
    /// The version of the hub's inbox, where it routes mail.
    inbox: Option<watch::Receiver<u64>>,
}

/// The sessions open anywhere as last asked.
#[derive(Default)]
struct Seen {
    visible: SessionVisibility,
    own: HashSet<SessionId>,
    stopping: HashSet<SessionId>,
    elsewhere: Vec<SessionId>,
    /// The sessions open anywhere that the server's own store saved.
    saved: HashSet<SessionId>,
    /// The session list clock.
    clock: u64,
    boards: Arc<BTreeMap<String, u64>>,
    apps: Arc<BTreeMap<String, AppStand>>,
    spaces: Arc<HubTree>,
    /// The space each session open anywhere is saved in, where the server's
    /// own store saves it, `None` while nobody decided it. Empty while nobody
    /// uses spaces.
    saved_in: HashMap<SessionId, Option<SpaceId>>,
}

impl EventHub {
    /// Starts the hub on the current runtime. It asks nothing until a stream
    /// opens, and stops with `stop`. Every stream opens with `info`. The
    /// sessions and lists of the nodes linked to `links` are told as they
    /// announce them, the lists of `projects` as it says they changed, and
    /// the clock of the signed-in devices as `devices` moves it, and the
    /// version of the hub's `inbox` as it moves. Each poll
    /// reads where the installed `apps` stand, which other processes publish
    /// and call too, so a change is told within a poll wherever it was made.
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn start(
        feed: StatusFeed,
        host: Arc<dyn AcpConnector>,
        state_dir: StateDir,
        links: Option<Arc<LinkHub>>,
        info: watch::Receiver<ServerInfo>,
        projects: Arc<Projects>,
        devices: watch::Receiver<u64>,
        apps: Arc<AppFrames>,
        inbox: Option<watch::Receiver<u64>>,
        stop: CancellationToken,
    ) -> Self {
        let (joins, joined) = mpsc::unbounded_channel();
        let sources = Sources {
            feed,
            host,
            state_dir,
            links,
            info,
            projects,
            clock: Arc::default(),
            devices,
            apps,
            inbox,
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
    /// has answered and every list of the node holds what it was last told.
    /// The lists are listed again, at most one listing in flight, as the
    /// node says they changed, the session list clock moves, or a session
    /// opens or closes.
    async fn run(self, mut joined: mpsc::UnboundedReceiver<Joined>, stop: CancellationToken) {
        let mut streams: Vec<Joined> = Vec::new();
        let mut waiting: Vec<Joined> = Vec::new();
        let mut polls = JoinSet::new();
        let mut listings = JoinSet::new();
        let mut changes = self.projects.changes().subscribe();
        let mut seen = Seen::default();
        let mut devices = self.devices.clone();
        let mut inbox = self.inbox.clone();
        let mut server = self.info.clone();
        let mut info = json(&*server.borrow_and_update());
        let mut sent = Told::default();
        let mut lists = Lists::default();
        let mut listed_for: Option<Versions> = None;
        let mut opened = 0;
        let mut next_poll = time::Instant::now();
        let mut keep_alive =
            time::interval_at(time::Instant::now() + KEEP_ALIVE_EVERY, KEEP_ALIVE_EVERY);
        keep_alive.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let open = !streams.is_empty();
            self.projects.changes().watch(open);
            let asking = open || !waiting.is_empty();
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
                        tracing::debug!("dropped a quiet event stream that fell behind or closed");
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
                    tracing::debug!("ended the event streams that reached their age");
                }
                () = time::sleep_until(next_poll), if open && polls.is_empty() => {}
                () = self.feed.0.changed.streams(), if open => {}
                () = linked_changes(self.links.as_deref()), if open => {}
                Ok(()) = changes.changed(), if asking => {}
                Ok(()) = devices.changed(), if open => {}
                () = inbox_changes(inbox.as_mut()), if open => {}
                Ok(()) = server.changed(), if open => {
                    info = json(&*server.borrow_and_update());
                    streams.retain(|stream| stream.opening.is_some() || stream.send(INFO_EVENT, &info));
                }
                Some(asked) = polls.join_next() => {
                    if let Some(asked) = self.settle(asked) {
                        lists.clock = Some(asked.clock);
                        seen = asked;
                    }
                    for stream in &mut waiting {
                        stream.polled = true;
                    }
                }
                Some(listed) = listings.join_next() => lists.settle(listed),
                () = any_closed(streams.iter().chain(&waiting)) => {}
                () = stop.cancelled() => break,
            }
            streams.retain(Joined::signed_in);
            waiting.retain(Joined::signed_in);
            let now = time::Instant::now();
            let due = !streams.is_empty() && now >= next_poll;
            if polls.is_empty() && (due || waiting.iter().any(|stream| !stream.polled)) {
                self.ask(&mut polls, seen.saved.clone());
                next_poll = now + POLL_EVERY;
            }
            let sessions = seen.statuses(
                &self.feed,
                self.links
                    .as_ref()
                    .map(|links| links.statuses())
                    .unwrap_or_default(),
            );
            if listed_statuses(&sent.sessions).ne(listed_statuses(&sessions)) {
                opened += 1;
            }
            let counts = changes.borrow_and_update().clone();
            let current = Told {
                sessions,
                nodes: self
                    .links
                    .as_deref()
                    .map(LinkHub::presences)
                    .unwrap_or_default(),
                lists: Lists {
                    clock: lists.clock.map(|clock| clock + opened),
                    computers: cfg!(caudra_computers).then_some(counts.computers),
                    ..lists.clone()
                },
                linked: self
                    .links
                    .as_deref()
                    .map(LinkHub::lists)
                    .unwrap_or_default(),
                boards: Arc::clone(&seen.boards),
                devices: *devices.borrow_and_update(),
                apps: Arc::clone(&seen.apps),
                inbox: inbox.as_mut().map(|inbox| *inbox.borrow_and_update()),
                spaces: Arc::clone(&seen.spaces),
            };
            let asking = !streams.is_empty() || !waiting.is_empty();
            if let Some(clock) = lists.clock
                && asking
                && listings.is_empty()
            {
                let wanted = Versions {
                    counts,
                    clock,
                    opened,
                    spaces: seen.spaces.tree.revision(),
                };
                if listed_for.as_ref() != Some(&wanted) {
                    self.list(&mut listings, &wanted, listed_for.as_ref());
                    listed_for = Some(wanted);
                }
            }
            if listings.is_empty() && lists.complete() && waiting.iter().any(|stream| stream.polled)
            {
                let (polled, unpolled): (Vec<Joined>, Vec<Joined>) = mem::take(&mut waiting)
                    .into_iter()
                    .partition(|stream| stream.polled);
                waiting = unpolled;
                streams.extend(polled);
            }
            tell(&mut streams, &info, &sent, &current);
            sent = current;
        }
    }

    /// Lists, off the hub, what moved from `before` to `wanted`, and every
    /// list without a `before`. The projects embed the sessions, so they are
    /// listed again as the session list clock moves or a session opens,
    /// closes, changes holder or is saved too. They name their spaces, so they
    /// are listed again as those change.
    fn list(&self, listings: &mut JoinSet<Listed>, wanted: &Versions, before: Option<&Versions>) {
        let projects = before.is_none_or(|before| {
            before.counts.projects != wanted.counts.projects
                || before.clock != wanted.clock
                || before.opened != wanted.opened
                || before.spaces != wanted.spaces
        });
        let terminals =
            before.is_none_or(|before| before.counts.terminals != wanted.counts.terminals);
        let browsers = before.is_none_or(|before| before.counts.browsers != wanted.counts.browsers);
        if !(projects || terminals || browsers) {
            return;
        }
        let node = Arc::clone(&self.projects);
        listings.spawn_blocking(move || Listed {
            projects: projects.then(|| {
                node.listing()
                    .inspect_err(|error| tracing::warn!(%error, "could not list the projects"))
                    .ok()
                    .map(|tree| told_projects(SELF_NODE, &tree))
            }),
            terminals: terminals.then(|| told_terminals(SELF_NODE, &node.terminals().list())),
            browsers: browsers
                .then(|| {
                    node.browsers()
                        .states()
                        .inspect_err(|error| tracing::warn!(%error, "could not list the browsers"))
                        .ok()
                        .map(|states| {
                            states
                                .into_iter()
                                .map(|browser| (browser.project.clone(), browser))
                                .collect()
                        })
                })
                .flatten(),
        });
    }

    /// Asks the host, the leases and the store, off the hub,
    /// and moves the session list clock when the list changed. The sessions
    /// in `saved` were saved when asked before. A remote node's
    /// sessions are never read: they are saved in its own store.
    fn ask(&self, polls: &mut JoinSet<(Instant, Seen)>, saved: HashSet<SessionId>) {
        let host = Arc::clone(&self.host);
        let state_dir = self.state_dir.clone();
        let clock = Arc::clone(&self.clock);
        let sharing = self
            .links
            .as_ref()
            .map(|links| links.sharing_state())
            .unwrap_or_default();
        let asked_at = Instant::now();
        let apps = Arc::clone(&self.apps);
        polls.spawn_blocking(move || {
            let mut clock = clock.lock().unwrap_or_else(PoisonError::into_inner);
            let (ticked, spaces) = (clock.tick(&state_dir), clock.spaces(&state_dir));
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
                visible,
                saved: HashSet::new(),
                clock: ticked,
                boards: clock.boards(),
                apps: apps.clocks(),
                spaces,
                saved_in: HashMap::new(),
            };
            let open = seen
                .own
                .iter()
                .chain(&seen.elsewhere)
                .chain(&sharing)
                .copied();
            seen.saved = saved_open(&state_dir, open.clone(), &saved);
            seen.saved_in = clock.spaces_of(&state_dir, open);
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

impl Lists {
    fn complete(&self) -> bool {
        self.projects.is_some() && self.terminals.is_some() && self.clock.is_some()
    }

    /// Takes what a listing found. Projects that could not be listed keep
    /// what was last told of them, or tell none when nothing was.
    fn settle(&mut self, listed: Result<Listed, JoinError>) {
        let listed = match listed {
            Ok(listed) => listed,
            Err(error) => {
                tracing::error!(%error, "could not list the projects, terminals and browsers");
                return;
            }
        };
        if let Some(projects) = listed.projects {
            self.projects = projects
                .or_else(|| self.projects.take())
                .or_else(|| Some(told_projects::<[Project]>(SELF_NODE, &[])));
        }
        if let Some(terminals) = listed.terminals {
            self.terminals = Some(terminals);
        }
        if let Some(browsers) = listed.browsers {
            self.browsers = browsers;
        }
    }
}

/// The data of a `projects` event that lists `tree`, the projects of
/// `node`.
pub(crate) fn told_projects<T: Serialize + ?Sized>(node: &str, tree: &T) -> Arc<str> {
    json(&ProjectsTold { node, tree }).into()
}

/// The data of a `terminals` event that lists `terminals`, those of `node`.
pub(crate) fn told_terminals<T: Serialize + ?Sized>(node: &str, terminals: &T) -> Arc<str> {
    json(&TerminalsTold { node, terminals }).into()
}

/// The sessions of the server's own node that `told` holds open.
/// What the session lists show of each session open: where, who holds it,
/// and whether the server's own store saved it.
fn listed_statuses(
    sessions: &BTreeMap<SessionId, SessionStatus>,
) -> impl Iterator<Item = (&SessionId, &str, Option<&Holder>, bool)> {
    sessions.values().map(|status| {
        (
            &status.session,
            status.node.as_str(),
            status.holder.as_ref(),
            status.saved,
        )
    })
}

/// The sessions among `open` that the store of `state_dir` saved. Those in
/// `known` were saved when asked before and stay saved while open, so the
/// store is read only for the rest. Blocks.
pub(crate) fn saved_open(
    state_dir: &StateDir,
    open: impl Iterator<Item = SessionId>,
    known: &HashSet<SessionId>,
) -> HashSet<SessionId> {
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

/// Wakes as a node's sessions, links or lists change; never without links.
async fn linked_changes(links: Option<&LinkHub>) {
    match links {
        Some(links) => links.changed().await,
        None => future::pending().await,
    }
}

/// Wakes as the hub's inbox may have changed; never without one.
async fn inbox_changes(inbox: Option<&mut watch::Receiver<u64>>) {
    if let Some(inbox) = inbox
        && inbox.changed().await.is_ok()
    {
        return;
    }
    future::pending().await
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
    ) -> BTreeMap<SessionId, SessionStatus> {
        let hosted = feed.hosted_sessions();
        let mut statuses: BTreeMap<SessionId, SessionStatus> = self
            .own
            .iter()
            .map(|&session| {
                let activity = hosted.get(&session).map_or_else(
                    || Activity::new(PaneState::Idle, Vec::new(), Vec::new()),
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
            status.saved |= self.saved.contains(&status.session);
            status.space = self.space_of(status);
        }
        statuses
    }

    /// What to tell of the space of `status`: the one the server's own store
    /// saved its session in, else what its node told, as the server knows it.
    fn space_of(&self, status: &SessionStatus) -> Option<Option<SpaceId>> {
        if !self.spaces.tree.is_used() {
            return None;
        }
        let space = match self.saved_in.get(&status.session) {
            Some(saved_in) => *saved_in,
            None => status.space?.and_then(|space| self.spaces.resolve(space)),
        };
        told_space(space)
    }
}

/// The events that tell what changed from `sent` to `current`, a session
/// that closed and a browser that went included. The server's info is told
/// apart, as the hub is renamed, and a node no longer linked is told nothing
/// more.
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
    let unlisted = Lists::default();
    let own = list_changes(SELF_NODE, &current.lists, &sent.lists);
    let linked = current.linked.iter().flat_map(|(node, now)| {
        list_changes(node, now, sent.linked.get(node).unwrap_or(&unlisted))
    });
    let boards = current
        .boards
        .iter()
        .filter(|(repository, clock)| sent.boards.get(*repository) != Some(*clock))
        .map(|(repository, &clock)| {
            let told = BoardTold {
                node: SELF_NODE,
                repository,
                clock,
            };
            (BOARD_EVENT, json(&told))
        });
    let devices = (current.devices != sent.devices).then(|| told_devices(current.devices));
    let (sent_apps, current_apps) = (&sent.apps, &current.apps);
    let apps = current_apps
        .iter()
        .filter(|(name, stand)| sent_apps.get(*name) != Some(*stand))
        .map(|(_, stand)| AppsTold::from(stand));
    let removed = sent_apps
        .keys()
        .filter(|name| !current_apps.contains_key(*name))
        .map(|name| AppsTold {
            app: name,
            revision: None,
            state_clock: None,
            activity_clock: None,
            health_clock: None,
        });
    let apps = apps.chain(removed).map(|told| (APPS_EVENT, json(&told)));
    let inbox = current
        .inbox
        .filter(|version| sent.inbox != Some(*version))
        .map(told_inbox);
    let (sent_spaces, current_spaces) = (&sent.spaces.tree, &current.spaces.tree);
    let spaces = (current_spaces.revision() != sent_spaces.revision()
        && (current_spaces.is_used() || sent_spaces.is_used()))
    .then(|| told_spaces(current_spaces));
    sessions
        .chain(nodes)
        .chain(own)
        .chain(linked)
        .chain(boards)
        .chain(devices)
        .chain(apps)
        .chain(inbox)
        .chain(spaces)
        .collect()
}

/// The server's own node and its lists, then each linked node and its.
fn node_lists(told: &Told) -> impl Iterator<Item = (&str, &Lists)> {
    [(SELF_NODE, &told.lists)].into_iter().chain(
        told.linked
            .iter()
            .map(|(node, lists)| (node.as_str(), lists)),
    )
}

/// The events that tell what changed in `node`'s lists from `before` to
/// `now`, a browser that went included.
fn list_changes<'a>(
    node: &'a str,
    now: &'a Lists,
    before: &'a Lists,
) -> impl Iterator<Item = (&'static str, String)> + 'a {
    let lists = [
        (PROJECTS_EVENT, &now.projects, &before.projects),
        (TERMINALS_EVENT, &now.terminals, &before.terminals),
    ]
    .into_iter()
    .filter(|(_, now, before)| now != before)
    .filter_map(|(name, now, _)| now.as_deref().map(|data| (name, data.to_owned())));
    let clock = now
        .clock
        .filter(|clock| before.clock != Some(*clock))
        .map(move |clock| told_clock(node, clock));
    let computers = now
        .computers
        .filter(|clock| before.computers != Some(*clock))
        .map(move |clock| (COMPUTERS_EVENT, json(&ComputersTold { node, clock })));
    let browsers = now
        .browsers
        .values()
        .filter(|browser| before.browsers.get(&browser.project) != Some(*browser))
        .map(move |browser| told_browser(node, browser));
    let gone = before
        .browsers
        .values()
        .filter(|browser| !now.browsers.contains_key(&browser.project))
        .map(move |browser| {
            told_browser(
                node,
                &BrowserState {
                    running: false,
                    tabs: Vec::new(),
                    ..browser.clone()
                },
            )
        });
    lists
        .chain(clock)
        .chain(computers)
        .chain(browsers)
        .chain(gone)
}

/// The events a stream opens with: `info`, every session in `current`,
/// every node presence in it, when it has any, then the lists of the
/// server's own node and of each linked node: its projects, its terminals,
/// its session list clock, its computers clock, then each of its browsers, the clock of the
/// signed-in devices, where each app stands, the version of the hub's inbox, and last the
/// revision of the spaces while they are used.
/// However many there are, a stream opens with them all, ahead of its
/// buffer.
fn opening(info: &str, current: &Told) -> Vec<(&'static str, String)> {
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
    let unlisted = Lists::default();
    let lists = node_lists(current).flat_map(|(node, lists)| list_changes(node, lists, &unlisted));
    let spaces = &current.spaces.tree;
    [(INFO_EVENT, info.to_owned()), snapshot]
        .into_iter()
        .chain(nodes)
        .chain(lists)
        .chain([told_devices(current.devices)])
        .chain([told_apps(&current.apps)])
        .chain(current.inbox.map(told_inbox))
        .chain(spaces.is_used().then(|| told_spaces(spaces)))
        .collect()
}

fn told_apps(clocks: &BTreeMap<String, AppStand>) -> (&'static str, String) {
    let apps: Vec<AppsTold> = clocks.values().map(AppsTold::from).collect();
    (APPS_SNAPSHOT_EVENT, json(&apps))
}

fn told_devices(clock: u64) -> (&'static str, String) {
    (DEVICES_EVENT, json(&DevicesTold { clock }))
}

fn told_inbox(version: u64) -> (&'static str, String) {
    (INBOX_EVENT, json(&InboxTold { version }))
}

fn told_spaces(tree: &SpaceTree) -> (&'static str, String) {
    let revision = tree.revision();
    (SPACES_EVENT, json(&SpacesTold { revision }))
}

fn told_clock(node: &str, clock: u64) -> (&'static str, String) {
    (SESSIONS_EVENT, json(&SessionsTold { node, clock }))
}

fn told_browser(node: &str, browser: &BrowserState) -> (&'static str, String) {
    (BROWSER_EVENT, json(&BrowserTold { node, browser }))
}

/// Tells a stream that just opened `info` and everything in `current`, and
/// every other stream what changed since `sent`. A stream that falls
/// behind, or whose client went, is dropped, so polling stops once the last
/// page goes even when nothing changes.
fn tell(streams: &mut Vec<Joined>, info: &str, sent: &Told, current: &Told) {
    let changes = changes(sent, current);
    let mut opened = None;
    streams.retain_mut(|stream| {
        let told = if stream.events.is_closed() {
            false
        } else if let Some(snapshot) = stream.opening.take() {
            let opened = opened.get_or_insert_with(|| opening(info, current));
            snapshot
                .send(
                    opened
                        .iter()
                        .map(|(name, data)| event(name, data))
                        .collect(),
                )
                .is_ok()
        } else {
            changes.iter().all(|(name, data)| stream.send(name, data))
        };
        if !told {
            tracing::debug!("dropped an event stream that fell behind or closed");
        }
        told
    });
}

fn json(value: &impl Serialize) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn event(name: &'static str, data: &str) -> Event {
    Event::default().event(name).data(data)
}

/// `GET /api/events`: the server's info, a snapshot of every session open
/// anywhere and of the node's lists, then each change, until the client
/// goes or falls behind, the stream reaches [`MAX_STREAM_AGE`], the server
/// stops, or the device that opened it is signed out or expires.
pub(crate) async fn stream(
    State(state): State<Arc<AppState>>,
    Extension(lifetime): Extension<Lifetime>,
    Extension(holder): Extension<Principal>,
    route: Option<Extension<Route>>,
) -> Response {
    let Some(closed) = state.auth.closer(&holder) else {
        return unauthorized();
    };
    let Ok(slot) = Arc::clone(&state.events.streams).try_acquire_owned() else {
        return (StatusCode::SERVICE_UNAVAILABLE, TOO_MANY_STREAMS).into_response();
    };
    let (events, received) = mpsc::channel(STREAM_BUFFER);
    let (opening, opened) = oneshot::channel();
    let route =
        route.and_then(|Extension(route)| state.auth.devices().routes().open(&holder, route));
    let joined = Joined::new(
        events,
        opening,
        slot,
        lifetime.hold_open(),
        route,
        closed.clone(),
    );
    if state.events.joins.send(joined).is_err() {
        return (StatusCode::SERVICE_UNAVAILABLE, STOPPING).into_response();
    }
    let changes = stream::unfold(received, |mut received| async move {
        received.recv().await.map(|event| (event, received))
    });
    let events = stream::once(opened)
        .flat_map(|opened| stream::iter(opened.unwrap_or_default()))
        .chain(changes)
        .map(Ok::<_, Infallible>)
        .take_until(closed.cancelled_owned());
    ([(CONNECTION, CLOSE)], Sse::new(events)).into_response()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process;
    use std::sync::mpsc as std_mpsc;
    use std::thread;

    use axum::body::to_bytes;
    use caudra_agent::apps::home_host;
    use caudra_agent::cancel::CancelToken;
    use caudra_agent::peers::MAX_LABEL_BYTES;
    use caudra_agent::projects::bind;
    use caudra_apps::{AppClock, Bundle, Caller};
    use caudra_browser::wire::InstallProgress;
    use caudra_link::todos::{MAX_LIVE_TODOS, TodoState};
    use caudra_storage::StateClass;
    use caudra_storage::apps::Principal as RunPrincipal;
    use caudra_storage::project_registry::{DecidedBy, LOCAL_NODE, ProjectKind};
    use caudra_storage::sessions::{OpenSession, SESSIONS_DB_FILE, Session, SessionLease};
    use caudra_storage::spaces::{Access, GENERAL, ItemKind, THIS_NODE};
    use caudra_storage::state::{self, SCOPE_GLOBAL, StateKey};
    use caudra_terminal_host::status::BlockKind;
    use http::Method;
    use reqwest::Response as Reply;
    use rusqlite::Connection;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpSocket, TcpStream};
    use tokio::runtime::Builder;

    use super::*;
    #[cfg(caudra_computers)]
    use crate::computers::{
        COMPUTER_PATH, COMPUTERS_PATH, CREATING_STATE, NAME_PLACEHOLDER, STOP_PATH,
    };
    use crate::devices::DEVICES_PATH;
    use crate::hub_name::HUB_PATH;
    use crate::projects::{PROJECT_PATH, PROJECTS_PATH, path_id};
    use crate::sessions::tests::{LeaseHolder, Message};
    use crate::test_server::{
        Echo, Hang, TestServer, no_status, projects_of, self_path, web_fixture,
    };
    use crate::{DRAIN_BUDGET, Limits, RUNTIME_STOP_BUDGET, SERVE_LIMITS, ServeError};

    /// Far past the 1 s poll, so a change that never comes fails the test,
    /// and inside the 3 s a holder that exits has to drop out within.
    const EVENT_BUDGET: Duration = Duration::from_secs(3);
    const SHORT_LIFETIME: Duration = Duration::from_millis(300);
    const SUBAGENT_ID: &str = "task-1";
    const SUBAGENT_NAME: &str = "explore";
    const FOCUS_VECTORS: &str = include_str!("../web/client/src/chat/todos/focus-vectors.json");
    const SHELL_CALL: &str = "call-1";
    const OTHER_SHELL_CALL: &str = "call-2";
    const SHELL_STARTED_AT_MS: u64 = 1_700_000_000_000;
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
    const HUB_LABEL: &str = "Studio";
    const HUB_LABEL_FIELD: &str = "label";
    const HUB_NAME_FIELD: &str = "name";
    /// The server's info, a snapshot of the sessions, one list of the nodes,
    /// the own node's computers clock, the devices clock and where each app
    /// stands.
    const OPENING_EVENTS: usize = 6;
    /// A node's projects, terminals, session list clock and one browser.
    const NODE_LIST_EVENTS: usize = 4;
    const LINKED_NODES: usize = 30;
    const SERVER_INFO: &str = r#"{"version":"test"}"#;
    const PROJECTS_DATA: &str = r#"{"node":"self","tree":[]}"#;
    const TERMINALS_DATA: &str = r#"{"node":"self","terminals":[]}"#;
    const COMPUTERS_CLOCK: u64 = 3;
    const INBOX_VERSION: u64 = 4;
    #[cfg(caudra_computers)]
    const NODE_FIELD: &str = "node";
    #[cfg(caudra_computers)]
    const CLOCK_FIELD: &str = "clock";
    #[cfg(caudra_computers)]
    const COMPUTER_NAME: &str = "dev";
    #[cfg(caudra_computers)]
    const COMPUTER_IMAGE: &str = "docker.io/library/debian:stable";
    #[cfg(caudra_computers)]
    const COMPUTER_POLL: Duration = Duration::from_millis(20);
    const PROJECT_ID: &str = "project-1";
    const STANDUP: &str = "../caudra-apps/tests/examples/standup";
    const APP_NAME: &str = "standup";
    const APP_REVISION: &str = "1234";
    /// A call's run moves the activity clock once as it begins and once as it ends.
    const RUN_BEGUN_AND_ENDED: u64 = 2;
    const ADD_NOTE: &str = "add_note";
    const NOTE: &str = "told the stream";
    const OTHER_PROJECT_ID: &str = "project-2";
    const RENAMED: &str = "renamed";
    const UNRELATED_KEY: StateKey = StateKey {
        name: "events.test",
        class: StateClass::Persistent,
    };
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
    const BOARD_REPOSITORY: &str = "/work/project/.git";
    const REPOSITORY_DIR: &str = "repository";
    const LINKED_DIR: &str = "linked";
    const LINKED_BRANCH: &str = "feature/linked";
    const SPACE: &str = "Caudra";
    const OTHER_SPACE: &str = "Client";
    const SPACES_ACTOR: &str = "test";
    const HIDE_SPACES_OF_SESSIONS: &str =
        "ALTER TABLE sessions RENAME COLUMN space_id TO hidden_space_id";
    const MANAGING_HUB: &str = "hub-1";
    /// Where the web client's tests read what a stream tells of spaces, and
    /// the ids its other fixtures name them by.
    const WEB_FIXTURES: &str = "web/client/src/spaces/fixtures";
    const EVENTS_FIXTURE: &str = "events";
    const FIXTURE_SPACES: [&str; 2] = [
        "spc_01kd0000000000000000000001",
        "spc_01kd0000000000000000000002",
    ];
    const FIXTURE_SESSIONS: [&str; 3] = [
        "ses_01kd0000000000000000000004",
        "ses_01kd0000000000000000000005",
        "ses_01kd0000000000000000000006",
    ];
    const FIXTURE_PROJECT: &str = "prj_01kd0000000000000000000003";
    const FIXTURE_FOLDER: &str = "caudra";
    const FIXTURE_ROOT: &str = "/work/caudra";
    /// Keeps the user's own git config out of the repositories tests make,
    /// and names who commits in them.
    const GIT_ENV: [(&str, &str); 6] = [
        (
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        ),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_AUTHOR_NAME", "Caudra"),
        ("GIT_AUTHOR_EMAIL", "caudra@example.com"),
        ("GIT_COMMITTER_NAME", "Caudra"),
        ("GIT_COMMITTER_EMAIL", "caudra@example.com"),
    ];

    /// `session` as a linked TUI that works on it announces it.
    fn held_by_a_tui(session: SessionId) -> SessionStatus {
        SessionStatus::held(
            session,
            HeldBy {
                node: LINKED_NODE.into(),
                instance: LINKED_INSTANCE.into(),
                kind: ProcessKind::Tui,
                pid: LINKED_PID,
                tenure: 0,
            },
            Some(PaneState::Working),
            false,
        )
    }

    #[test_case(false; "local_holder_arrives_first")]
    #[test_case(true; "linked_owner_arrives_first")]
    fn a_linked_tui_owns_a_shared_state_session_until_it_unlinks(linked_first: bool) {
        let id = SessionId::generate();
        let feed = StatusFeed::default();
        let owner = held_by_a_tui(id);
        let local = Seen {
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

    fn working() -> Activity {
        Activity::new(PaneState::Working, Vec::new(), Vec::new())
    }

    fn blocked() -> Activity {
        Activity::new(
            PaneState::Blocked(Some(BlockKind::Permission)),
            Vec::new(),
            Vec::new(),
        )
    }

    /// A stream already snapshotted, holding a slot and a connection of its
    /// own.
    fn joined(events: mpsc::Sender<Event>) -> Joined {
        Joined {
            opening: None,
            ..joining(events).0
        }
    }

    /// A stream not snapshotted yet, holding a slot and a connection of its
    /// own, and where the events it opens with go.
    fn joining(events: mpsc::Sender<Event>) -> (Joined, oneshot::Receiver<Vec<Event>>) {
        let (opening, opened) = oneshot::channel();
        let joining = Joined {
            ends_at: time::Instant::now() + NEVER_AGES,
            ..Joined::new(
                events,
                opening,
                Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap(),
                Lifetime::starting_now(SHORT_LIFETIME).hold_open(),
                None,
                CancellationToken::new(),
            )
        };
        (joining, opened)
    }

    /// A hub's sources over `host` and the state in `state`, with no links.
    fn sources(host: Arc<Echo>, state: &TempDir) -> Sources {
        let state_dir = StateDir::from_path(state.path().to_owned());
        Sources {
            feed: no_status(),
            host,
            links: None,
            info: watch::Sender::new(ServerInfo::default()).subscribe(),
            projects: Arc::new(projects_of(&state_dir)),
            clock: Arc::default(),
            apps: Arc::new(AppFrames::new(state_dir.clone(), None)),
            state_dir,
            devices: watch::Sender::new(0).subscribe(),
            inbox: None,
        }
    }

    /// `event` as a stream writes it.
    async fn rendered(event: Event) -> String {
        let events = stream::iter([Ok::<_, Infallible>(event)]);
        let body = Sse::new(events).into_response().into_body();
        String::from_utf8(to_bytes(body, usize::MAX).await.unwrap().to_vec()).unwrap()
    }

    /// A server hosting `own`.
    fn serve(own: Vec<SessionId>, limits: Limits) -> (TestServer, StatusFeed) {
        serve_with(own, limits).0
    }

    /// [`serve`], and its host.
    fn serve_with(own: Vec<SessionId>, limits: Limits) -> ((TestServer, StatusFeed), Arc<Echo>) {
        let feed = StatusFeed::default();
        let open = own
            .into_iter()
            .map(|id| OpenSession { id, cwd: None })
            .collect();
        let (host, _detaches) = Echo::hosting(open);
        let server = TestServer::start_with_status(limits, host.clone(), feed.clone());
        ((server, feed), host)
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
            "GET {EVENTS_PATH} HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer {token}\r\n\r\n"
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

    /// An open event stream, read an event at a time.
    struct Events {
        reply: Reply,
        read: String,
    }

    impl Events {
        fn open(server: &TestServer) -> Self {
            let token = server.device_token();
            let request = server.request(Method::GET, EVENTS_PATH).bearer_auth(token);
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

        /// The sessions the stream opened with, once its info.
        fn snapshot(&mut self, server: &TestServer) -> Vec<SessionStatus> {
            let (name, _) = self.next(server).expect(NEVER_SENT);
            assert_eq!(name, INFO_EVENT);
            let (name, data) = self.next(server).expect(NEVER_SENT);
            assert_eq!(name, SNAPSHOT_EVENT);
            serde_json::from_value(data).unwrap()
        }

        /// The next event named `wanted`, those of other names skipped.
        fn next_named(&mut self, server: &TestServer, wanted: &str) -> Value {
            loop {
                let (name, data) = self.next(server).expect(NEVER_SENT);
                if name == wanted {
                    break data;
                }
            }
        }

        /// The next session status, the lists told meanwhile skipped.
        fn change(&mut self, server: &TestServer) -> SessionStatus {
            serde_json::from_value(self.next_named(server, STATUS_EVENT)).unwrap()
        }
    }

    #[test]
    fn a_stream_opens_with_every_session_open_anywhere() {
        let own = SessionId::generate();
        let theirs = SessionId::generate();
        let (server, feed) = serve(vec![own], SERVE_LIMITS);
        feed.hosted(own, blocked());
        let _holder = LeaseHolder::spawn(&server.state_dir, theirs);

        let snapshot = Events::open(&server).snapshot(&server);

        let mut expected = vec![
            SessionStatus::new(own, Holder::Server, Some(blocked())),
            SessionStatus::new(theirs, Holder::Terminal, None),
        ];
        expected.sort_by_key(|status| status.session);
        assert_eq!(snapshot, expected);
    }

    #[test]
    fn restricted_status_excludes_hidden_open_and_terminal_sessions() {
        let visible = SessionId::generate();
        let hidden = SessionId::generate();
        let terminal = SessionId::generate();
        let (host, _detaches) = Echo::hosting(
            [visible, hidden]
                .map(|id| OpenSession { id, cwd: None })
                .to_vec(),
        );
        host.show_only([visible]);
        let feed = StatusFeed::default();
        feed.hosted(visible, blocked());
        feed.hosted(hidden, working());
        let server = TestServer::start_with_status(SERVE_LIMITS, host.clone(), feed);
        let _holder = LeaseHolder::spawn(&server.state_dir, terminal);

        assert_eq!(
            Events::open(&server).snapshot(&server),
            [SessionStatus::new(visible, Holder::Server, Some(blocked()))]
        );
        host.show_only([]);
        assert!(Events::open(&server).snapshot(&server).is_empty());
    }

    #[test]
    fn privacy_removes_live_status_as_an_ordinary_close_and_public_restores_it() {
        let id = SessionId::generate();
        let (server, feed) = serve(vec![id], SERVE_LIMITS);
        let lease = SessionLease::acquire(&server.state_dir, id).unwrap();
        feed.hosted(id, working());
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
    fn a_session_going_private_moves_the_session_clock() {
        let id = SessionId::generate();
        let (server, feed) = serve(vec![id], SERVE_LIMITS);
        let lease = SessionLease::acquire(&server.state_dir, id).unwrap();
        feed.hosted(id, working());
        SessionDatabase::open_state(&server.state_dir).unwrap();
        let mut events = Events::open(&server);
        let public = events.next_named(&server, SESSIONS_EVENT);

        lease.set_private(true).unwrap();

        assert_ne!(events.next_named(&server, SESSIONS_EVENT), public);
    }

    #[test]
    fn only_changes_are_sent() {
        let own = SessionId::generate();
        let (server, feed) = serve(vec![own], SERVE_LIMITS);
        let mut events = Events::open(&server);
        events.snapshot(&server);

        feed.hosted(own, working());
        let first = events.change(&server);
        feed.hosted(own, blocked());
        let second = events.change(&server);

        assert_eq!(
            first,
            SessionStatus::new(own, Holder::Server, Some(working()))
        );
        assert_eq!(
            second,
            SessionStatus::new(own, Holder::Server, Some(blocked()))
        );
    }

    #[test]
    fn a_session_is_told_again_once_its_holder_first_saves_it() {
        let session = Session::<Message, Value, Value>::new(MODEL, CWD);
        let (server, _feed) = serve(Vec::new(), SERVE_LIMITS);
        let _holder = LeaseHolder::spawn(&server.state_dir, session.id);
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

    fn save_in(database: &mut SessionDatabase, id: SessionId, space: Option<SpaceId>) {
        let mut session = Session::<Message, Value, Value>::new(MODEL, CWD);
        session.id = id;
        session.set_space(space);
        database.save(&session, None).unwrap();
    }

    /// The spaces of a machine that a hub without any managed for a while,
    /// which moved their revision.
    fn unused_spaces(database: &SessionDatabase) -> HubTree {
        let spaces = database.spaces();
        spaces.install(MANAGING_HUB, &HubTree::default()).unwrap();
        spaces.release(None).unwrap();
        let unused = spaces.tree_for(THIS_NODE).unwrap();
        assert_ne!(unused.tree.revision(), 0);
        unused
    }

    #[test]
    fn spaces_are_told_only_once_they_are_used() {
        let state = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(state.path().to_owned());
        let database = SessionDatabase::open_state(&state_dir).unwrap();
        let mut clock = SessionsClock::default();
        let mut told = || Told {
            spaces: clock.spaces(&state_dir),
            ..Told::default()
        };
        let fresh = told();
        let revision = unused_spaces(&database).tree.revision();
        let unused = told();
        database.spaces().made(SPACE);
        let used = told();

        assert_eq!(unused.spaces.tree.revision(), revision);
        assert!(changes(&fresh, &unused).is_empty());
        assert_eq!(
            opening(SERVER_INFO, &unused),
            opening(SERVER_INFO, &Told::default())
        );
        let revision = database.spaces().revision().unwrap();
        let event = (SPACES_EVENT, json!({ "revision": revision }).to_string());
        assert_eq!(opening(SERVER_INFO, &used).last(), Some(&event));
        assert_eq!(changes(&unused, &used), [event]);
    }

    #[test]
    fn the_last_space_going_is_told() {
        let (server, _feed) = serve(Vec::new(), SERVE_LIMITS);
        let database = SessionDatabase::open_state(&server.state_dir).unwrap();
        let space = database.spaces().made(SPACE);
        let revision = || json!({ "revision": database.spaces().revision().unwrap() });
        let mut events = Events::open(&server);
        assert_eq!(events.next_named(&server, SPACES_EVENT), revision());

        database
            .spaces()
            .delete(space, GENERAL, SPACES_ACTOR)
            .unwrap();

        assert_eq!(events.next_named(&server, SPACES_EVENT), revision());
        assert!(!database.spaces().tree().unwrap().is_used());
    }

    #[test]
    fn a_status_names_the_space_of_its_session() {
        let ids = [(); 4].map(|()| SessionId::generate());
        let (server, _feed) = serve(ids.to_vec(), SERVE_LIMITS);
        let mut database = SessionDatabase::open_state(&server.state_dir).unwrap();
        let space = database.spaces().made(SPACE);
        let [in_general, in_a_space, undecided, _never_saved] = ids;
        save_in(&mut database, in_general, Some(GENERAL));
        save_in(&mut database, in_a_space, Some(space));
        save_in(&mut database, undecided, None);

        let told: HashMap<_, _> = Events::open(&server)
            .snapshot(&server)
            .into_iter()
            .map(|status| (status.session, status.space))
            .collect();

        assert_eq!(
            ids.map(|id| told[&id]),
            [None, Some(Some(space)), Some(None), Some(None)]
        );
    }

    #[test]
    fn a_moved_session_is_told_again() {
        let own = SessionId::generate();
        let (server, _feed) = serve(vec![own], SERVE_LIMITS);
        let mut database = SessionDatabase::open_state(&server.state_dir).unwrap();
        let space = database.spaces().made(SPACE);
        save_in(&mut database, own, Some(GENERAL));
        let mut events = Events::open(&server);
        let [opened]: [SessionStatus; 1] = events.snapshot(&server).try_into().unwrap();
        assert_eq!(opened.space, None);

        database
            .spaces()
            .move_sessions(&[own], space, SPACES_ACTOR)
            .unwrap();

        assert_eq!(
            events.change(&server),
            SessionStatus {
                space: Some(Some(space)),
                ..opened
            }
        );
    }

    #[test]
    fn a_linked_status_names_only_a_space_the_server_has() {
        let state = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(state.path().to_owned());
        let database = SessionDatabase::open_state(&state_dir).unwrap();
        let [heir, deleted] = [SPACE, OTHER_SPACE].map(|name| database.spaces().made(name));
        database
            .spaces()
            .delete(deleted, heir, SPACES_ACTOR)
            .unwrap();
        let seen = Seen {
            spaces: SessionsClock::default().spaces(&state_dir),
            ..Seen::default()
        };
        let told = |space| {
            let session = SessionId::generate();
            let announced = SessionStatus {
                space,
                ..held_by_a_tui(session)
            };
            seen.statuses(&StatusFeed::default(), vec![announced])[&session].space
        };

        assert_eq!(told(Some(Some(heir))), Some(Some(heir)));
        assert_eq!(told(Some(Some(deleted))), Some(Some(heir)));
        assert_eq!(told(Some(Some(SpaceId::generate()))), Some(None));
        assert_eq!(told(Some(None)), Some(None));
        assert_eq!(told(None), None);
    }

    #[test]
    fn a_session_stays_in_its_space_while_the_store_cannot_be_read() {
        let state = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(state.path().to_owned());
        let mut database = SessionDatabase::open_state(&state_dir).unwrap();
        let space = database.spaces().made(SPACE);
        let [known, opened_since] = [(); 2].map(|()| SessionId::generate());
        for id in [known, opened_since] {
            save_in(&mut database, id, Some(space));
        }
        let mut clock = SessionsClock::default();
        clock.spaces_of(&state_dir, [known].into_iter());

        Connection::open(state_dir.path().join(SESSIONS_DB_FILE))
            .unwrap()
            .execute_batch(HIDE_SPACES_OF_SESSIONS)
            .unwrap();

        for _ in 0..2 {
            assert_eq!(
                clock.spaces_of(&state_dir, [known, opened_since].into_iter()),
                HashMap::from([(known, Some(space)), (opened_since, None)])
            );
        }
    }

    #[test]
    fn projects_are_told_again_as_another_space_shares_one() {
        let (server, _feed) = serve(Vec::new(), SERVE_LIMITS);
        let mut database = SessionDatabase::open_state(&server.state_dir).unwrap();
        let sharing = database.spaces().made(SPACE);
        let directory = TempDir::new().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let session = Session::<Message, Value, Value>::new(MODEL, root.to_str().unwrap());
        database.save(&session, None).unwrap();
        let project = database
            .project_registry()
            .create(SPACE, ProjectKind::Folder, LOCAL_NODE, false)
            .unwrap()
            .id;
        bind(&server.state_dir, &root, project, DecidedBy::Operator).unwrap();
        let mut events = Events::open(&server);
        let mut told = || events.next_named(&server, PROJECTS_EVENT)["tree"][0]["spaces"].clone();
        assert_eq!(told(), json!([GENERAL]));

        let (item, access) = (project.to_string(), Some(Access::Use));
        database
            .spaces()
            .share(ItemKind::Project, &item, sharing, access, SPACES_ACTOR)
            .unwrap();

        assert_eq!(told(), json!([GENERAL, sharing]));
    }

    /// Someone who never used spaces reads a status byte for byte as it was
    /// before there were any.
    #[test]
    fn a_status_is_told_as_before_while_nobody_uses_spaces() {
        let state = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(state.path().to_owned());
        let database = SessionDatabase::open_state(&state_dir).unwrap();
        let [own, linked] = [(); 2].map(|()| SessionId::generate());
        let seen = Seen {
            own: HashSet::from([own]),
            spaces: Arc::new(unused_spaces(&database)),
            saved_in: HashMap::from([(own, None)]),
            ..Seen::default()
        };
        let announced = SessionStatus {
            space: Some(Some(SpaceId::generate())),
            ..held_by_a_tui(linked)
        };

        let told = seen.statuses(&StatusFeed::default(), vec![announced]);

        assert_eq!(
            json(&told[&own]),
            format!(
                r#"{{"session":"{own}","node":"self","state":"idle","subagents":[],"more":0,"shells":0,"mode":"build","holder":"server"}}"#
            )
        );
        assert_eq!(
            json(&told[&linked]),
            format!(
                r#"{{"session":"{linked}","node":"local-node","state":"working","subagents":[],"more":0,"holder":"terminal","held_by":{{"node":"local-node","instance":"tui-instance","kind":"tui","pid":42,"tenure":0}}}}"#
            )
        );
    }

    #[test]
    fn the_web_client_reads_what_a_stream_tells_of_spaces() {
        let ids = FIXTURE_SESSIONS.map(|id| id.parse::<SessionId>().unwrap());
        let (server, feed) = serve(ids.to_vec(), SERVE_LIMITS);
        let mut database = SessionDatabase::open_state(&server.state_dir).unwrap();
        let [home, sharing] = [SPACE, OTHER_SPACE].map(|name| database.spaces().made(name));
        for (id, space) in ids.into_iter().zip([Some(GENERAL), Some(home), None]) {
            save_in(&mut database, id, space);
            feed.hosted(id, working());
        }
        let directory = TempDir::new().unwrap();
        let root = directory
            .path()
            .canonicalize()
            .unwrap()
            .join(FIXTURE_FOLDER);
        fs::create_dir(&root).unwrap();
        let project = database
            .project_registry()
            .create(SPACE, ProjectKind::Folder, LOCAL_NODE, false)
            .unwrap()
            .id;
        bind(&server.state_dir, &root, project, DecidedBy::Operator).unwrap();
        let (spaces, item) = (database.spaces(), project.to_string());
        spaces
            .set_home(ItemKind::Project, &item, home, SPACES_ACTOR)
            .unwrap();
        let access = Some(Access::Use);
        spaces
            .share(ItemKind::Project, &item, sharing, access, SPACES_ACTOR)
            .unwrap();
        let added = server.send(Method::POST, &self_path(PROJECTS_PATH), |request| {
            request
                .bearer_auth(server.server.secret().expose())
                .json(&json!({"path": root}))
        });
        assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);

        let mut events = Events::open(&server);
        let mut told = BTreeMap::new();
        while !told.contains_key(SPACES_EVENT) {
            let (name, data) = events.next(&server).expect(NEVER_SENT);
            told.insert(name, data);
        }
        told.retain(|name, _| {
            [SNAPSHOT_EVENT, PROJECTS_EVENT, SPACES_EVENT].contains(&name.as_str())
        });

        let fixture_root = Path::new(FIXTURE_ROOT);
        let named = [
            (json!(home), json!(FIXTURE_SPACES[0])),
            (json!(sharing), json!(FIXTURE_SPACES[1])),
            (json!(project), json!(FIXTURE_PROJECT)),
            (json!(path_id(&root)), json!(path_id(fixture_root))),
            (json!(root), json!(fixture_root)),
        ];
        let text = named
            .iter()
            .fold(json!(told).to_string(), |text, (real, fixed)| {
                text.replace(&real.to_string(), &fixed.to_string())
            });
        web_fixture(
            WEB_FIXTURES,
            EVENTS_FIXTURE,
            &serde_json::from_str(&text).unwrap(),
        );
    }

    #[test]
    fn subagents_past_the_listed_ones_are_counted() {
        let own = SessionId::generate();
        let (server, feed) = serve(vec![own], SERVE_LIMITS);
        let running = (0..=MAX_LISTED_SUBAGENTS)
            .map(|index| PaneSubagent {
                id: format!("{SUBAGENT_ID}-{index}"),
                name: SUBAGENT_NAME.to_owned(),
                started_at_ms: 0,
                background: None,
            })
            .collect();
        feed.hosted(own, Activity::new(PaneState::Working, running, Vec::new()));

        let [status] = Events::open(&server).snapshot(&server).try_into().unwrap();

        assert_eq!(status.subagents.len(), MAX_LISTED_SUBAGENTS);
        assert_eq!(status.more, 1);
    }

    fn todo_summary(states: &[TodoState]) -> TodoSummary {
        TodoSummary::of(states, |state| (SUBAGENT_NAME, *state))
    }

    #[test]
    fn a_stream_tells_the_todo_list_a_hosted_session_committed() {
        let own = SessionId::generate();
        let (server, feed) = serve(vec![own], SERVE_LIMITS);
        let started = todo_summary(&[TodoState::InProgress, TodoState::Pending]);
        let moved_on = todo_summary(&[TodoState::Completed, TodoState::InProgress]);
        feed.hosted(
            own,
            Activity {
                todos: Some(started.clone()),
                ..working()
            },
        );
        let mut events = Events::open(&server);
        let [opened] = events.snapshot(&server).try_into().unwrap();

        feed.hosted(
            own,
            Activity {
                todos: Some(moved_on.clone()),
                ..working()
            },
        );

        assert_eq!(opened.todos, Some(started));
        assert_eq!(events.change(&server).todos, Some(moved_on));
    }

    #[test]
    fn a_stream_tells_when_a_hosted_session_starts_planning() {
        let own = SessionId::generate();
        let (server, feed) = serve(vec![own], SERVE_LIMITS);
        feed.hosted(own, working());
        let mut events = Events::open(&server);
        let [opened] = events.snapshot(&server).try_into().unwrap();

        feed.hosted(
            own,
            Activity {
                mode: PaneMode::Plan,
                ..working()
            },
        );

        assert_eq!(opened.mode, Some(PaneMode::Build));
        assert_eq!(events.change(&server).mode, Some(PaneMode::Plan));
    }

    #[test]
    fn a_session_whose_holder_tells_nothing_carries_no_mode() {
        let status = SessionStatus::new(SessionId::generate(), Holder::Terminal, None);

        assert!(serde_json::to_value(&status).unwrap().get("mode").is_none());
    }

    #[test]
    fn a_session_whose_holder_tells_no_list_carries_none() {
        let session = SessionId::generate();

        let status = SessionStatus::new(session, Holder::Terminal, Some(working()));

        assert!(
            serde_json::to_value(&status)
                .unwrap()
                .get("todos")
                .is_none()
        );
    }

    #[derive(Deserialize)]
    struct FocusVectors {
        window: usize,
        cases: Vec<FocusCase>,
    }

    #[derive(Deserialize)]
    struct FocusCase {
        name: String,
        statuses: Vec<TodoState>,
        focus: Option<usize>,
        first: usize,
    }

    /// The page's todo panel and a session's status agree on which item is
    /// in focus and where the items shown start.
    #[test]
    fn the_todo_focus_matches_the_pages() {
        let vectors: FocusVectors = serde_json::from_str(FOCUS_VECTORS).unwrap();
        assert_eq!(vectors.window, MAX_LIVE_TODOS);

        for case in vectors.cases {
            let summary = todo_summary(&case.statuses);

            assert_eq!(
                (summary.focus, summary.first),
                (case.focus, case.first),
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn a_session_the_server_still_stops_says_so() {
        let own = SessionId::generate();
        let (host, _detaches) =
            Echo::hosting_stopping(vec![OpenSession { id: own, cwd: None }], vec![own]);
        let server = TestServer::start_with_status(SERVE_LIMITS, host, no_status());

        let [status] = Events::open(&server).snapshot(&server).try_into().unwrap();

        assert!(status.stopping);
        assert_eq!(status.holder, Some(Holder::Server));
    }

    #[test]
    fn a_holder_that_exits_is_no_longer_in_a_terminal() {
        let (server, _feed) = serve(Vec::new(), SERVE_LIMITS);
        let theirs = SessionId::generate();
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
        let (server, feed) = serve(Vec::new(), SERVE_LIMITS);
        feed.hosted(SessionId::generate(), working());

        assert!(Events::open(&server).snapshot(&server).is_empty());
        assert!(feed.hosted_sessions().is_empty());
    }

    #[test]
    fn what_the_host_told_of_a_session_that_ended_is_forgotten_without_a_stream() {
        let (_server, feed) = serve(Vec::new(), SERVE_LIMITS);

        for _ in 0..CLOSE_CYCLES {
            let session = SessionId::generate();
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
            background: None,
        };

        let activity = Activity::new(PaneState::Working, vec![long], Vec::new());

        assert_eq!(activity.subagents[0].name.len(), MAX_LABEL_BYTES);
    }

    #[test]
    fn a_session_tells_its_running_shells_only_where_its_holder_says() {
        let session = SessionId::generate();
        let held_by = HeldBy {
            node: SELF_NODE.to_owned(),
            instance: String::new(),
            kind: ProcessKind::Server,
            pid: 0,
            tenure: 0,
        };
        let shells: Vec<PaneShell> = [SHELL_CALL, OTHER_SHELL_CALL]
            .into_iter()
            .map(|call_id| PaneShell {
                call_id: call_id.to_owned(),
                subagent: None,
                task: None,
                started_at_ms: SHELL_STARTED_AT_MS,
            })
            .collect();
        let running = Activity::new(PaneState::Working, Vec::new(), shells.clone());

        let hosted =
            serde_json::to_value(SessionStatus::new(session, Holder::Server, Some(running)))
                .unwrap();
        let held = serde_json::to_value(SessionStatus::held(
            session,
            held_by,
            Some(PaneState::Working),
            false,
        ))
        .unwrap();

        assert_eq!(
            (&hosted["shells"], &hosted["running_shells"]),
            (&json!(2), &serde_json::to_value(&shells).unwrap())
        );
        assert!(held.get("shells").is_none() && held.get("running_shells").is_none());
    }

    #[test]
    fn hosted_changes_reach_a_stream_while_a_poll_hangs() {
        let own = SessionId::generate();
        let (entered, started) = std_mpsc::channel();
        let (release, released) = std_mpsc::channel();
        let ((server, feed), host) = serve_with(vec![own], SERVE_LIMITS);
        host.hang(Hang {
            entered,
            released: Mutex::new(released),
        });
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
        let ((server, _feed), host) = serve_with(vec![SessionId::generate()], SERVE_LIMITS);
        host.hang(Hang {
            entered,
            released: Mutex::new(released),
        });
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
        let sources = sources(host, &state);
        let slots = Arc::new(Semaphore::new(1));
        let (events, _unread) = mpsc::channel(STREAM_BUFFER);
        let (stalled, _unopened) = joining(events);
        let stalled = Joined {
            _slot: Arc::clone(&slots).try_acquire_owned().unwrap(),
            ..stalled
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
            freed_after >= KEEP_ALIVE_EVERY * buffered,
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
        let sources = sources(host, &state);
        let slots = Arc::new(Semaphore::new(1));
        let closed = CancellationToken::new();
        let (events, _received) = mpsc::channel(STREAM_BUFFER);
        let (signed_in, opened) = joining(events);
        let signed_in = Joined {
            closed: closed.clone(),
            _slot: Arc::clone(&slots).try_acquire_owned().unwrap(),
            ..signed_in
        };

        let freed_after = runtime.block_on(async {
            let (joins, joining) = mpsc::unbounded_channel();
            let stop = CancellationToken::new();
            let hub = tokio::spawn(sources.run(joining, stop.clone()));
            joins.send(signed_in).unwrap();
            let _snapshot = opened.await.expect(NEVER_SENT);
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
        let sources = sources(host, &state);
        let slots = Arc::new(Semaphore::new(1));
        let join = |events| {
            let slot = Arc::clone(&slots).try_acquire_owned().unwrap();
            let (opening, opened) = oneshot::channel();
            let joining = Joined::new(
                events,
                opening,
                slot,
                Lifetime::starting_now(SHORT_LIFETIME).hold_open(),
                None,
                CancellationToken::new(),
            );
            (joining, opened)
        };

        let (first, last, ended_after, next) = runtime.block_on(async {
            let (joins, joining) = mpsc::unbounded_channel();
            let stop = CancellationToken::new();
            let hub = tokio::spawn(sources.run(joining, stop.clone()));
            let (events, mut received) = mpsc::channel(STREAM_BUFFER);
            let opened = time::Instant::now();
            let (joining, opening) = join(events);
            joins.send(joining).unwrap();
            let first = rendered(opening.await.expect(NEVER_SENT).remove(0)).await;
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
            let (events, _received) = mpsc::channel(STREAM_BUFFER);
            let (joining, opening) = join(events);
            joins.send(joining).unwrap();
            let next = rendered(opening.await.expect(NEVER_SENT).remove(0)).await;
            stop.cancel();
            hub.await.unwrap();
            (first, last, ended_after, next)
        });

        let opening = format!("{EVENT_FIELD}{INFO_EVENT}");
        assert!(first.starts_with(&opening), "{first}");
        assert!(
            last.starts_with(&format!("{EVENT_FIELD}{RENEW_EVENT}")),
            "{last}"
        );
        assert!(
            (MAX_STREAM_AGE..MAX_STREAM_AGE + KEEP_ALIVE_EVERY).contains(&ended_after),
            "{ended_after:?}"
        );
        assert!(next.starts_with(&opening), "{next}");
    }

    /// A server hosting [`STALLED_SESSIONS`] sessions, each with its
    /// subagents listed under long names, so a snapshot outgrows what a
    /// socket and hyper buffer between them.
    fn serve_large() -> (TestServer, StatusFeed, Vec<SessionId>) {
        let own: Vec<SessionId> = (0..STALLED_SESSIONS)
            .map(|_| SessionId::generate())
            .collect();
        let (server, feed) = serve(own.clone(), SERVE_LIMITS);
        let named = |index: usize| PaneSubagent {
            id: format!("{SUBAGENT_ID}-{index}"),
            name: SUBAGENT_NAME.repeat(MAX_LABEL_BYTES / SUBAGENT_NAME.len()),
            started_at_ms: 0,
            background: None,
        };
        let running: Vec<PaneSubagent> = (0..MAX_LISTED_SUBAGENTS).map(named).collect();
        for &session in &own {
            feed.hosted(
                session,
                Activity::new(PaneState::Working, running.clone(), Vec::new()),
            );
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

    /// What a stream `token` opens gets, on a connection of its own: a pooled
    /// one may reach its lifetime as the request leaves.
    fn open_status(server: &TestServer, token: &str) -> StatusCode {
        let request = server
            .request(Method::GET, EVENTS_PATH)
            .bearer_auth(token)
            .header(CONNECTION, CLOSE);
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
        let own = SessionId::generate();
        let (server, feed) = serve(vec![own], SERVE_LIMITS);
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
        let own = SessionId::generate();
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

        tell(&mut streams, SERVER_INFO, &sent, &current);
        tell(&mut streams, SERVER_INFO, &current, &sent);

        assert!(streams.is_empty());
        assert!(received.try_recv().is_ok());
        assert!(received.is_closed());
    }

    /// Every list of the server's own node and of [`LINKED_NODES`] linked
    /// ones, each with a browser, and the presence of each.
    fn linked_nodes() -> Told {
        let ids: Vec<String> = (0..LINKED_NODES).map(|index| index.to_string()).collect();
        Told {
            nodes: ids
                .iter()
                .map(|node| {
                    let presence = NodePresence {
                        node: node.clone(),
                        online: true,
                        revoked: false,
                        removed: false,
                        instances: Vec::new(),
                        management: None,
                        incompatible: false,
                        spaces: None,
                    };
                    (node.clone(), presence)
                })
                .collect(),
            linked: ids
                .into_iter()
                .map(|node| (node, linked_listing()))
                .collect(),
            ..listing(1, &[PROJECT_ID])
        }
    }

    #[test]
    fn a_stream_opens_with_every_list_however_many_nodes_are_linked() {
        let (events, received) = mpsc::channel(STREAM_BUFFER);
        let (stream, mut opened) = joining(events);
        let mut streams = vec![stream];

        tell(&mut streams, SERVER_INFO, &Told::default(), &linked_nodes());

        assert_eq!(streams.len(), 1);
        assert!(received.is_empty());
        let opened = opened.try_recv().expect(NEVER_SENT);
        assert_eq!(
            opened.len(),
            OPENING_EVENTS + (1 + LINKED_NODES) * NODE_LIST_EVENTS
        );
    }

    #[test]
    fn a_linked_nodes_lists_are_told_under_its_name_until_it_goes() {
        let linked = Told {
            linked: BTreeMap::from([(LINKED_NODE.to_owned(), linked_listing())]),
            ..Told::default()
        };

        let came = changes(&Told::default(), &linked);
        let went = changes(&linked, &Told::default());

        assert_eq!(
            names(&came),
            [
                PROJECTS_EVENT,
                TERMINALS_EVENT,
                SESSIONS_EVENT,
                BROWSER_EVENT
            ]
        );
        let clock: Value = serde_json::from_str(&came[2].1).unwrap();
        assert_eq!(clock, json!({"node": LINKED_NODE, "clock": 1}));
        let browser: Value = serde_json::from_str(&came[3].1).unwrap();
        assert_eq!(browser["node"], LINKED_NODE);
        assert!(went.is_empty());
    }

    fn running(project: &str) -> BrowserState {
        BrowserState {
            project: project.to_owned(),
            running: true,
            profile: None,
            tabs: Vec::new(),
            install: InstallProgress::Idle,
        }
    }

    /// What a linked node lists: [`listing`]'s, but no computers, which a
    /// link does not carry yet.
    fn linked_listing() -> Lists {
        Lists {
            computers: None,
            ..listing(1, &[PROJECT_ID]).lists
        }
    }

    /// What a node lists with the browsers of `projects` running, at
    /// `clock`.
    fn listing(clock: u64, projects: &[&str]) -> Told {
        Told {
            lists: Lists {
                projects: Some(PROJECTS_DATA.into()),
                terminals: Some(TERMINALS_DATA.into()),
                clock: Some(clock),
                browsers: projects
                    .iter()
                    .map(|&project| (project.to_owned(), running(project)))
                    .collect(),
                computers: Some(COMPUTERS_CLOCK),
            },
            ..Told::default()
        }
    }

    fn names(events: &[(&'static str, String)]) -> Vec<&'static str> {
        events.iter().map(|(name, _)| *name).collect()
    }

    #[test]
    fn a_stream_opens_with_its_info_then_the_sessions_then_each_list() {
        let opened = opening(SERVER_INFO, &listing(1, &[PROJECT_ID]));

        assert_eq!(
            names(&opened),
            [
                INFO_EVENT,
                SNAPSHOT_EVENT,
                PROJECTS_EVENT,
                TERMINALS_EVENT,
                SESSIONS_EVENT,
                COMPUTERS_EVENT,
                BROWSER_EVENT,
                DEVICES_EVENT,
                APPS_SNAPSHOT_EVENT
            ]
        );
        assert_eq!(opened[0].1, SERVER_INFO);
        assert_eq!(opened[2].1, PROJECTS_DATA);
        assert_eq!(opened[3].1, TERMINALS_DATA);
        let clock: Value = serde_json::from_str(&opened[4].1).unwrap();
        assert_eq!(clock, json!({"node": SELF_NODE, "clock": 1}));
        let computers: Value = serde_json::from_str(&opened[5].1).unwrap();
        assert_eq!(
            computers,
            json!({"node": SELF_NODE, "clock": COMPUTERS_CLOCK})
        );
        let browser: Value = serde_json::from_str(&opened[6].1).unwrap();
        assert_eq!(
            browser,
            json!({
                "node": SELF_NODE,
                "project": PROJECT_ID,
                "running": true,
                "profile": null,
                "tabs": [],
                "install": {"state": "idle"},
            })
        );
    }

    #[test]
    fn a_stream_opens_with_the_inbox_version_last_where_the_hub_routes_mail() {
        let opened = opening(
            SERVER_INFO,
            &Told {
                inbox: Some(INBOX_VERSION),
                ..listing(1, &[PROJECT_ID])
            },
        );

        let (name, data) = opened.last().unwrap();
        let told: InboxTold = serde_json::from_str(data).unwrap();
        assert_eq!((*name, told.version), (INBOX_EVENT, INBOX_VERSION));
    }

    #[test_case(listing(1, &[PROJECT_ID]), &[]; "nothing_changed")]
    #[test_case(listing(2, &[PROJECT_ID]), &[SESSIONS_EVENT]; "the_clock_moved")]
    #[test_case(
        Told { lists: Lists { terminals: Some(PROJECTS_DATA.into()), ..listing(1, &[PROJECT_ID]).lists }, ..Told::default() },
        &[TERMINALS_EVENT];
        "the_terminals_changed"
    )]
    #[test_case(
        Told { boards: Arc::new(BTreeMap::from([(BOARD_REPOSITORY.to_owned(), 1)])), ..listing(1, &[PROJECT_ID]) },
        &[BOARD_EVENT];
        "a_board_changed"
    )]
    #[test_case(
        Told { lists: Lists { computers: Some(COMPUTERS_CLOCK + 1), ..listing(1, &[PROJECT_ID]).lists }, ..Told::default() },
        &[COMPUTERS_EVENT];
        "the_computers_changed"
    )]
    #[test_case(Told { devices: 1, ..listing(1, &[PROJECT_ID]) }, &[DEVICES_EVENT]; "the_devices_changed")]
    #[test_case(Told { apps: app_clocks(1), ..listing(1, &[PROJECT_ID]) }, &[APPS_EVENT]; "an_app_changed")]
    #[test_case(Told { inbox: Some(INBOX_VERSION), ..listing(1, &[PROJECT_ID]) }, &[INBOX_EVENT]; "the_inbox_changed")]
    #[test_case(listing(1, &[PROJECT_ID, OTHER_PROJECT_ID]), &[BROWSER_EVENT]; "a_browser_came")]
    #[test_case(listing(1, &[]), &[BROWSER_EVENT]; "a_browser_went")]
    fn only_the_lists_that_changed_are_told(current: Told, told: &[&str]) {
        let changed = changes(&listing(1, &[PROJECT_ID]), &current);

        assert_eq!(names(&changed), told);
        assert!(!names(&changed).contains(&INFO_EVENT));
    }

    #[test]
    fn a_browser_that_went_is_told_once_as_stopped_with_no_tabs() {
        let changed = changes(&listing(1, &[PROJECT_ID]), &listing(1, &[]));

        let [(name, data)] = changed.as_slice() else {
            panic!("{changed:?}");
        };
        assert_eq!(*name, BROWSER_EVENT);
        let told: Value = serde_json::from_str(data).unwrap();
        assert_eq!(told["project"], PROJECT_ID);
        assert_eq!(told["running"], false);
        assert_eq!(told["tabs"], json!([]));
    }

    #[test]
    fn the_session_clock_moves_only_as_the_list_changes() {
        let state = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(state.path().to_owned());
        let mut clock = SessionsClock::default();
        assert_eq!(clock.tick(&state_dir), 0);
        let session = Session::<Message, Value, Value>::new(MODEL, CWD);
        let mut database = SessionDatabase::open_state(&state_dir).unwrap();

        database.save(&session, None).unwrap();
        assert_eq!(clock.tick(&state_dir), 1);
        state::set(&state_dir, SCOPE_GLOBAL, UNRELATED_KEY, &true).unwrap();
        assert_eq!(clock.tick(&state_dir), 1);
        let lease = SessionLease::acquire(&state_dir, session.id).unwrap();
        database.rename(&lease, RENAMED).unwrap();
        assert_eq!(clock.tick(&state_dir), 2);
    }

    #[test]
    fn the_board_clocks_are_read_again_as_the_store_changes() {
        let state = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(state.path().to_owned());
        let database = SessionDatabase::open_state(&state_dir).unwrap();
        let mut clock = SessionsClock::default();
        clock.tick(&state_dir);
        assert!(clock.boards().is_empty());

        database.board(Path::new(BOARD_REPOSITORY)).unwrap();
        clock.tick(&state_dir);

        assert_eq!(
            *clock.boards(),
            BTreeMap::from([(BOARD_REPOSITORY.to_owned(), 1)])
        );
    }

    #[test]
    fn a_board_changed_in_the_store_is_told_to_an_open_stream() {
        let (server, _feed) = serve(Vec::new(), SERVE_LIMITS);
        let mut events = Events::open(&server);
        events.next_named(&server, SESSIONS_EVENT);

        SessionDatabase::open_state(&server.state_dir)
            .unwrap()
            .board(Path::new(BOARD_REPOSITORY))
            .unwrap();

        assert_eq!(
            events.next_named(&server, BOARD_EVENT),
            json!({"node": SELF_NODE, "repository": BOARD_REPOSITORY, "clock": 1})
        );
    }

    fn app_clocks(state_clock: u64) -> Arc<BTreeMap<String, AppStand>> {
        app_stands(state_clock, 0)
    }

    fn app_stands(state_clock: u64, health_clock: u64) -> Arc<BTreeMap<String, AppStand>> {
        let clock = AppClock {
            name: APP_NAME.to_owned(),
            revision: APP_REVISION.to_owned(),
            state_clock,
            activity_clock: state_clock,
        };
        let stand = AppStand {
            clock,
            health_clock,
        };
        Arc::new(BTreeMap::from([(APP_NAME.to_owned(), stand)]))
    }

    #[test]
    fn an_app_whose_health_alone_changed_is_told() {
        let sent = Told {
            apps: app_stands(1, 0),
            ..Told::default()
        };
        let current = Told {
            apps: app_stands(1, 1),
            ..Told::default()
        };

        let told = changes(&sent, &current);

        assert_eq!(names(&told), [APPS_EVENT]);
        let changed: Value = serde_json::from_str(&told[0].1).unwrap();
        assert_eq!(changed["health_clock"], 1);
    }

    #[test]
    fn an_app_told_once_is_not_told_again() {
        let told = Told {
            apps: app_clocks(1),
            ..Told::default()
        };

        assert!(changes(&told, &told).is_empty());
    }

    #[test]
    fn a_removed_app_is_told_without_a_revision() {
        let sent = Told {
            apps: app_clocks(1),
            ..Told::default()
        };
        let current = Told::default();

        let told = changes(&sent, &current);

        assert_eq!(names(&told), [APPS_EVENT]);
        let removed: Value = serde_json::from_str(&told[0].1).unwrap();
        assert_eq!(
            removed,
            json!({ "app": APP_NAME, "revision": null, "state_clock": null, "activity_clock": null, "health_clock": null })
        );
    }

    #[test_case(Arc::default(), json!([]) ; "no_app")]
    #[test_case(app_clocks(1), json!([{ "app": APP_NAME, "revision": APP_REVISION, "state_clock": 1, "activity_clock": 1, "health_clock": 0 }]) ; "an_app")]
    fn a_stream_opens_with_where_each_app_stands(
        apps: Arc<BTreeMap<String, AppStand>>,
        snapshot: Value,
    ) {
        let opened = opening(
            SERVER_INFO,
            &Told {
                apps,
                ..Told::default()
            },
        );

        let told = opened
            .iter()
            .find(|(name, _)| *name == APPS_SNAPSHOT_EVENT)
            .map(|(_, data)| serde_json::from_str::<Value>(data).unwrap());
        assert_eq!(told, Some(snapshot));
    }

    #[test]
    fn an_app_published_then_changed_elsewhere_is_told_to_an_open_stream() {
        let server = TestServer::start();
        let mut events = Events::open(&server);
        events.next_named(&server, SESSIONS_EVENT);
        let apps = caudra_agent::apps::shared(&server.state_dir).unwrap();
        let bundle = Bundle::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join(STANDUP)).unwrap();

        let revision = apps.publish(&bundle, None, &[]).unwrap().digest;

        assert_eq!(
            events.next_named(&server, APPS_EVENT),
            json!({ "app": APP_NAME, "revision": revision, "state_clock": 0, "activity_clock": 0, "health_clock": 0 })
        );
        let host = home_host(&server.state_dir, APP_NAME, CancelToken::none()).unwrap();
        let caller = Caller {
            principal: RunPrincipal::Session,
            id: None,
        };
        apps.invoke(
            APP_NAME,
            ADD_NOTE,
            json!({ "text": NOTE }),
            &revision,
            caller,
            &host,
        )
        .unwrap();
        let finished = loop {
            let told = events.next_named(&server, APPS_EVENT);
            if told["activity_clock"] == RUN_BEGUN_AND_ENDED {
                break told;
            }
        };
        assert_eq!(
            finished,
            json!({ "app": APP_NAME, "revision": revision, "state_clock": 1, "activity_clock": RUN_BEGUN_AND_ENDED, "health_clock": 0 })
        );
    }

    #[test]
    fn a_device_signed_in_is_told_to_an_open_stream() {
        let (server, _feed) = serve(Vec::new(), SERVE_LIMITS);
        let mut events = Events::open(&server);
        let opened = events.next_named(&server, DEVICES_EVENT)["clock"]
            .as_u64()
            .unwrap();

        server.device_token();

        let told = events.next_named(&server, DEVICES_EVENT)["clock"]
            .as_u64()
            .unwrap();
        assert!(told > opened, "{told} <= {opened}");
    }

    #[cfg(caudra_computers)]
    #[test]
    fn a_computer_created_then_stopped_is_told_to_an_open_stream() {
        let (server, _feed) = serve(Vec::new(), SERVE_LIMITS);
        let mut events = Events::open(&server);
        let mut clock = || {
            let told = events.next_named(&server, COMPUTERS_EVENT);
            assert_eq!(told[NODE_FIELD], SELF_NODE);
            told[CLOCK_FIELD].as_u64().unwrap()
        };
        let secret = server.server.secret().expose().to_owned();
        let path = self_path(COMPUTERS_PATH);
        let opened = clock();

        let created = server.send(Method::POST, &path, |request| {
            request
                .bearer_auth(&secret)
                .json(&json!({ "name": COMPUTER_NAME, "image": COMPUTER_IMAGE }))
        });
        let told_created = clock();
        let computer_path = self_path(&COMPUTER_PATH.replace(NAME_PLACEHOLDER, COMPUTER_NAME));
        while server
            .send(Method::GET, &computer_path, |request| {
                request.bearer_auth(&secret)
            })
            .body
            .contains(CREATING_STATE)
        {
            thread::sleep(COMPUTER_POLL);
        }
        let stop_path = self_path(&STOP_PATH.replace(NAME_PLACEHOLDER, COMPUTER_NAME));
        let stopped = server.send(Method::POST, &stop_path, |request| {
            request.bearer_auth(&secret)
        });
        let told_stopped = clock();

        assert_eq!(created.status, StatusCode::ACCEPTED, "{}", created.body);
        assert_eq!(stopped.status, StatusCode::OK, "{}", stopped.body);
        assert!(told_created > opened, "{told_created} <= {opened}");
        assert!(
            told_stopped > told_created,
            "{told_stopped} <= {told_created}"
        );
    }

    #[test]
    fn a_renamed_hub_is_told_to_an_open_stream() {
        let (server, _feed) = serve(Vec::new(), SERVE_LIMITS);
        let mut events = Events::open(&server);
        events.next_named(&server, INFO_EVENT);

        let reply = server.send(Method::PATCH, HUB_PATH, |request| {
            request
                .bearer_auth(server.server.secret().expose())
                .json(&json!({ HUB_LABEL_FIELD: HUB_LABEL }))
        });

        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(
            events.next_named(&server, INFO_EVENT)[HUB_NAME_FIELD],
            HUB_LABEL
        );
    }

    #[test]
    fn a_device_holding_a_stream_open_lists_the_route_it_holds() {
        let (server, _feed) = serve(Vec::new(), SERVE_LIMITS);
        let token = server.device_token();
        let request = server.request(Method::GET, EVENTS_PATH).bearer_auth(&token);
        let _stream = server.block_on(async { request.send().await.unwrap() });

        let reply = server.send(Method::GET, DEVICES_PATH, |request| {
            request.bearer_auth(&token)
        });

        let listed: Vec<Value> = serde_json::from_str(&reply.body).unwrap();
        let routes: Vec<_> = listed[0]["routes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|route| (&route["path"], &route["transport"], &route["protocol"]))
            .collect();
        assert_eq!(
            routes,
            [(&json!("local"), &json!("tcp"), &json!("http/1.1"))]
        );
        assert_eq!(listed[0]["last_route"]["path"], "local");
    }

    #[test]
    fn a_stream_opens_with_the_lists_of_the_node() {
        let (server, _feed) = serve(Vec::new(), SERVE_LIMITS);
        let mut events = Events::open(&server);
        let mut opened: Vec<(String, Value)> = Vec::new();
        while opened
            .last()
            .is_none_or(|(name, _)| name != APPS_SNAPSHOT_EVENT)
        {
            opened.push(events.next(&server).expect(NEVER_SENT));
        }

        let opened_names: Vec<&str> = opened.iter().map(|(name, _)| name.as_str()).collect();
        let computers = cfg!(caudra_computers).then_some(COMPUTERS_EVENT);
        let expected: Vec<&str> = [
            INFO_EVENT,
            SNAPSHOT_EVENT,
            PROJECTS_EVENT,
            TERMINALS_EVENT,
            SESSIONS_EVENT,
        ]
        .into_iter()
        .chain(computers)
        .chain([DEVICES_EVENT, APPS_SNAPSHOT_EVENT])
        .collect();
        assert_eq!(opened_names, expected);
        assert_eq!(opened[0].1["pid"], process::id());
        assert_eq!(opened[2].1, json!({"node": SELF_NODE, "tree": []}));
        assert_eq!(opened[3].1, json!({"node": SELF_NODE, "terminals": []}));
    }

    #[test]
    fn a_project_added_is_told_to_an_open_stream() {
        let (server, _feed) = serve(Vec::new(), SERVE_LIMITS);
        let mut events = Events::open(&server);
        events.next_named(&server, SESSIONS_EVENT);
        let directory = TempDir::new().unwrap();
        let root = directory.path().canonicalize().unwrap();

        let added = server.send(Method::POST, &self_path(PROJECTS_PATH), |request| {
            request
                .bearer_auth(server.server.secret().expose())
                .json(&json!({"path": root}))
        });

        assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
        let told = events.next_named(&server, PROJECTS_EVENT);
        assert_eq!(told["tree"][0]["root"], json!(root));
    }

    fn git(dir: &Path, args: &[&str]) {
        let output = process::Command::new("git")
            .envs(GIT_ENV)
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// The roots of the worktrees the only project in a `projects` event
    /// lists.
    fn worktree_roots(told: &Value) -> Vec<PathBuf> {
        told["tree"][0]["worktrees"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|worktree| worktree["root"].as_str().map(PathBuf::from))
            .collect()
    }

    /// The next `projects` event whose worktrees `wanted` accepts.
    fn projects_until(
        events: &mut Events,
        server: &TestServer,
        wanted: impl Fn(&[PathBuf]) -> bool,
    ) -> Value {
        loop {
            let told = events.next_named(server, PROJECTS_EVENT);
            if wanted(&worktree_roots(&told)) {
                return told;
            }
        }
    }

    /// Git writes a worktree's records itself, so a worktree added or
    /// removed outside the server reaches the stream only through the watch
    /// on them.
    #[test]
    fn a_worktree_git_adds_or_removes_outside_the_server_is_told_to_an_open_stream() {
        let (server, _feed) = serve(Vec::new(), SERVE_LIMITS);
        let mut events = Events::open(&server);
        events.next_named(&server, SESSIONS_EVENT);
        let directory = TempDir::new().unwrap();
        let base = directory.path().canonicalize().unwrap();
        let root = base.join(REPOSITORY_DIR);
        let linked = base.join(LINKED_DIR);
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "--quiet", "--initial-branch=main"]);
        git(
            &root,
            &["commit", "--allow-empty", "--quiet", "--message", "initial"],
        );
        let added = server.send(Method::POST, &self_path(PROJECTS_PATH), |request| {
            request
                .bearer_auth(server.server.secret().expose())
                .json(&json!({"path": root}))
        });
        assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
        projects_until(&mut events, &server, |roots| roots == [root.clone()]);

        git(
            &root,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                LINKED_BRANCH,
                &linked.to_string_lossy(),
            ],
        );
        projects_until(&mut events, &server, |roots| roots.contains(&linked));

        git(&root, &["worktree", "remove", &linked.to_string_lossy()]);
        projects_until(&mut events, &server, |roots| roots == [root.clone()]);
    }

    /// A removed project leaves the tree, and the sessions it archived move
    /// the session list clock, so open pages list their sessions again.
    #[test]
    fn a_project_removed_is_told_with_its_sessions_archived() {
        let (server, _feed) = serve(Vec::new(), SERVE_LIMITS);
        let directory = TempDir::new().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let session = Session::<Message, Value, Value>::new(MODEL, &root.to_string_lossy());
        SessionDatabase::open_state(&server.state_dir)
            .unwrap()
            .save(&session, None)
            .unwrap();
        let mut events = Events::open(&server);
        let before = events.next_named(&server, SESSIONS_EVENT);

        let removed = server.send(
            Method::DELETE,
            &self_path(&PROJECT_PATH.replace("{id}", &path_id(&root))),
            |request| request.bearer_auth(server.server.secret().expose()),
        );

        assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
        let (mut emptied, mut clock_moved) = (false, false);
        while !(emptied && clock_moved) {
            let (name, data) = events.next(&server).expect(NEVER_SENT);
            emptied |= name == PROJECTS_EVENT && data["tree"] == json!([]);
            clock_moved |= name == SESSIONS_EVENT && data != before;
        }
    }

    #[test]
    fn a_stream_whose_client_went_is_dropped_though_nothing_changed() {
        let (events, received) = mpsc::channel(STREAM_BUFFER);
        let mut streams = vec![joined(events)];
        drop(received);

        tell(
            &mut streams,
            SERVER_INFO,
            &Told::default(),
            &Told::default(),
        );

        assert!(streams.is_empty());
    }

    #[test]
    fn streams_past_the_cap_are_refused() {
        let (server, _feed) = serve(Vec::new(), SERVE_LIMITS);
        let _open: Vec<Events> = (0..MAX_STREAMS).map(|_| Events::open(&server)).collect();
        let token = server.device_token();

        let reply = server.send(Method::GET, EVENTS_PATH, |request| {
            request.bearer_auth(token)
        });

        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(reply.body, TOO_MANY_STREAMS);
    }

    #[test]
    fn a_stream_needs_a_credential() {
        let (server, _feed) = serve(Vec::new(), SERVE_LIMITS);

        let reply = server.send(Method::GET, EVENTS_PATH, |request| request);

        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn a_stream_outlives_the_connection_lifetime() {
        let own = SessionId::generate();
        let (server, feed) = serve(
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
