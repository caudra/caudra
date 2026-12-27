mod child_states;
mod live_child;
mod queue;
mod run_buffer;
pub(crate) mod shape;

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use std::{iter, slice};

use agent_client_protocol_schema::v1::{
    AgentNotification, AgentRequest, AgentResponse, AvailableCommand, AvailableCommandsUpdate,
    CancelRequestNotification, CurrentModeUpdate, Error as AcpError, JsonRpcMessage, Meta,
    Notification, Request, RequestId, Response, SessionId, SessionInfoUpdate, SessionNotification,
    SessionUpdate, StopReason,
};
use caudra_agent::headless::SavedRun;
use caudra_agent::session::SessionSnapshot;
use caudra_agent::session::control::Controller;
use caudra_agent::task_guidance::{GuidancePresence, TaskGuidance, TaskGuidanceChange};
use caudra_agent::tools::native::plan::PlanWriteResult;
use caudra_agent::types::{TodoItem, ToolDoneEvent, ToolOutput, todo_summary};
use caudra_agent::{HistorySnapshot, ProviderStall, stored_todos};
use caudra_link::todos::TodoSummary;
use caudra_storage::commission_spans::CommissionSpan;
use caudra_storage::id::ControllerId;
use caudra_terminal_host::status::{BlockKind, PaneMode, PaneShell, RequestDelay};
#[cfg(test)]
use flume::Receiver;
use serde::Serialize;
use serde_json::{Value, json};
use tracing::warn;

pub(crate) use self::child_states::ChildFrame;
#[cfg(test)]
pub(crate) use self::child_states::KEPT_CHILDREN;
use self::child_states::{ChildLines, ChildStates};
#[cfg(test)]
pub(crate) use self::live_child::LIVE_CHILD_BYTES;
use self::live_child::{LiveChildren, LiveFrame, Superseded, known_call};
pub(crate) use self::queue::{Frame, Frames, Written};
use self::queue::{Pushed, Queue, Reserved, Shaped, ShapedReplay};
use self::run_buffer::{RUN_BUFFER_BYTES, RunBuffer, Tail};
use crate::activity::{Activity, ActivitySink, session_state};
use crate::child_work::{ChildView, project, projected_id};
use crate::claims::SESSION_CLOSED_METHOD;
use crate::editors::EDITOR_SAVE;
use crate::errors::{OBSERVING, OBSERVING_KIND, not_served, replay_changed};
use crate::locked;
use crate::structured::{self, Legacy, OutputCache, OutputRequest};
use crate::task_queue::{self, TASK_QUEUE_CHANGED};
use crate::translate::{META_COMMISSION, META_NAMESPACE, Media};
use crate::turn::{CancelSignal, Turns};

const FIRST_OUTGOING_REQUEST_ID: i64 = 1000;
const REPLAY_READ_ATTEMPTS: usize = 8;
const SESSION_UPDATE_METHOD: &str = "session/update";
pub(crate) const CANCEL_REQUEST_METHOD: &str = "$/cancel_request";
pub(crate) const REQUEST_REFUSED: &str = "_caudra/request/refused";
/// Tells a connection that another one answered a request both were asked:
/// `requestId`.
pub(crate) const REQUEST_RESOLVED_METHOD: &str = "_caudra/request/resolved";
/// Tells a connection attached to a session that another one's prompt started
/// a turn: `sessionId`, `promptId`. One attaching mid-turn is told on attach.
pub(crate) const TURN_STARTED_METHOD: &str = "_caudra/turn/started";
/// Tells every connection told a turn started how it ended: `sessionId`,
/// `promptId`, and the `stopReason` or `error` its prompt was answered with.
pub(crate) const TURN_ENDED_METHOD: &str = "_caudra/turn/ended";
/// Tells every connection attached to a session that the work it opened on
/// cut off is no longer open, because a run started: `sessionId`.
pub(crate) const INTERRUPTION_ENDED_METHOD: &str = "_caudra/interruption/ended";
/// Tells a connection that it was sent nothing of an update of the session
/// whose routing takes more than its line limit: `sessionId`. Once a turn.
pub(crate) const UNSHOWN_METHOD: &str = "_caudra/session/unshown";
pub(crate) const BOUNDARY_METHOD: &str = "_caudra/session/boundary";
/// A session started or stopped working on a commission.
pub(crate) const COMMISSION_SPAN_METHOD: &str = "_caudra/commission/span";
/// Asks a page to open an app's UI, for the agent's `apps.open`.
pub(crate) const APPS_OPEN_METHOD: &str = "_caudra/apps/open";
/// Asks a page to show a computer's terminal in a tab, for the agent's `computer.open`.
pub(crate) const COMPUTERS_OPEN_METHOD: &str = "_caudra/computers/open";
/// The `view` of a `_caudra/computers/open` that shows a computer's desktop.
const DESKTOP_VIEW: &str = "desktop";
const NODE_FIELD: &str = "node";
/// What a load counts against its connection's budget from when it is
/// admitted until what its conversation holds as stored, or once read, the
/// conversation itself, is counted instead.
pub(crate) const LOAD_ADMITTED_BYTES: usize = 8 * 1024 * 1024;

/// Ids come from here and are never reused, so a late answer for a closed
/// session cannot match a request of another session, nor of another
/// connection.
static NEXT_OUTGOING_REQUEST_ID: AtomicI64 = AtomicI64::new(FIRST_OUTGOING_REQUEST_ID);
const UNNAMED_PREFIX: &str = "ACP ";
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

    /// Who holds the connection when its hub named no one, as a plain
    /// `caudra acp` client is.
    fn unnamed(self) -> Controller {
        Controller {
            id: ControllerId::generate(),
            label: format!("{UNNAMED_PREFIX}{self}"),
        }
    }
}

/// The number a host owner keeps to name a connection back to the host.
impl From<ConnectionId> for u64 {
    fn from(connection: ConnectionId) -> Self {
        connection.0
    }
}

impl From<u64> for ConnectionId {
    fn from(number: u64) -> Self {
        Self(number)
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
    pub(crate) announced_run: Option<u64>,
    pub(crate) turns: Turns,
    pub(crate) asks: HashMap<i64, AskKind>,
    pub(crate) cancel_signal: CancelSignal,
    /// The agent's events stopped, so no turn will answer another prompt.
    pub(crate) agent_gone: bool,
}

pub(crate) enum AskKind {
    Permission {
        request_id: String,
        exact_project_deny: bool,
        /// Whether it acts in a computer, so a client's pick of one of its own grants answers it.
        in_computer: bool,
        /// The card it was asked on, which a change to it is shown on too.
        tool_call_id: String,
    },
    ResolvedPermission,
    Elicitation {
        request_id: String,
        reply: crate::elicitation::ReplyFormat,
    },
}

impl AskKind {
    fn block(&self) -> BlockKind {
        match self {
            Self::Permission { .. } | Self::ResolvedPermission => BlockKind::Permission,
            Self::Elicitation { reply, .. } if reply.asks_secret() => BlockKind::Secret,
            Self::Elicitation { .. } => BlockKind::Question,
        }
    }
}

pub(crate) type PendingState = Arc<Mutex<Pending>>;

/// What a connection must render to be asked something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rendering {
    NativeQuestion,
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
    /// Whether the connection makes the Plan choice, and so hears which mode stays in force
    /// while a move into Plan waits.
    pub(crate) plan_choice: bool,
    /// Whether the connection keeps task guidance queues, and so is told how they change and
    /// counts present to the sessions it attaches to.
    pub(crate) task_queue: bool,
    /// Whether the connection shows files in editors, and so is asked to save them before an
    /// agent call works on one.
    pub(crate) editor_saves: bool,
    /// Whether the connection opens an app's UI when the agent's `apps.open` asks.
    pub(crate) apps_open: bool,
    /// Whether the connection shows a computer's terminal when the agent's `computer.open` asks.
    pub(crate) computers_open: bool,
    /// Whether the connection shows a computer's desktop when the agent's `computer.open` asks.
    pub(crate) computer_desktops_open: bool,
}

impl AskCaps {
    fn renders(&self, rendering: Rendering) -> bool {
        match rendering {
            Rendering::Permission | Rendering::NativeQuestion => true,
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
        /// What the session reads as waiting on while it is open.
        block: BlockKind,
        sent_to: BTreeSet<ConnectionId>,
        /// The connections among `sent_to` sent it as a stand-in, whose
        /// acceptance of it accepts nothing.
        replaced: BTreeSet<ConnectionId>,
        request: AskLines,
        /// The projected form of `request` each connection reading the
        /// subagent's calls on the parent's transcript was asked in, which it
        /// is asked in again.
        forms: BTreeMap<ConnectionId, usize>,
        /// The subagent that asks it, which every connection sent it knows.
        subagent: Option<String>,
        /// Whether `request` is a stand-in, as it is once a change to what
        /// it shows could not be framed: whoever is sent it from then on is
        /// sent a stand-in.
        stand_in_only: bool,
    },
    /// One connection answered; any other's answer changes nothing.
    Answered,
}

/// What became of a client's answer to a request.
pub(crate) enum Answer {
    /// It settles the request, which the connection answering was sent as
    /// a stand-in where `replaced`.
    First {
        kind: AskKind,
        replaced: bool,
    },
    Late,
    NotAsked,
}

/// A request no connection can be sent, which is to be settled as
/// cancelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Undeliverable;

/// One serialized JSON-RPC message, shared by every connection it goes to.
pub(crate) type Line = Arc<str>;

/// A request, and what a connection that reads a subagent's calls on the
/// parent's transcript is sent in its place.
#[derive(Clone, PartialEq)]
pub(crate) struct AskLines {
    line: Line,
    /// Where they differ, the forms such a connection is asked in instead,
    /// best first: each but the last on a call it must have been sent the
    /// start of, the last on one it reads anyway. No form asks it nothing.
    projected: Option<Vec<ProjectedLine>>,
}

/// A form of a request asked on `call` of the parent's transcript.
#[derive(Clone, PartialEq)]
struct ProjectedLine {
    call: String,
    line: Line,
}

impl AskLines {
    fn lines(&self) -> impl Iterator<Item = &Line> {
        iter::once(&self.line).chain(self.projected.iter().flatten().map(|form| &form.line))
    }

    /// The projected form `member` reads, where it is asked in one: the
    /// first on a call it was sent the start of.
    fn form_for(&self, member: &Member) -> Option<usize> {
        let forms = self
            .projected
            .as_ref()
            .filter(|_| member.child_view == ChildView::Projected)?;
        let (_, earlier) = forms.split_last()?;
        Some(
            earlier
                .iter()
                .position(|form| member.shown_projected(&form.call))
                .unwrap_or(earlier.len()),
        )
    }

    /// What a connection reading child work as `view` is sent, in the
    /// projected `form` where it reads one.
    fn of(&self, view: ChildView, form: Option<usize>) -> Option<&Line> {
        match (&self.projected, view) {
            (Some(forms), ChildView::Projected) => forms.get(form?).map(|form| &form.line),
            _ => Some(&self.line),
        }
    }

    fn map(&self, mut change: impl FnMut(&Line) -> Line) -> Self {
        Self {
            line: change(&self.line),
            projected: self.projected.as_ref().map(|forms| {
                forms
                    .iter()
                    .map(|form| ProjectedLine {
                        call: form.call.clone(),
                        line: change(&form.line),
                    })
                    .collect()
            }),
        }
    }
}

/// What connection `id` is sent of `request`: in the projected form `forms`
/// records it was asked in, or else the one it reads now, recorded so it is
/// asked in that form again.
fn asked_line<'a>(
    request: &'a AskLines,
    forms: &mut BTreeMap<ConnectionId, usize>,
    id: ConnectionId,
    member: &Member,
) -> Option<&'a Line> {
    let form = forms.get(&id).copied().or_else(|| {
        let form = request.form_for(member)?;
        forms.insert(id, form);
        Some(form)
    });
    request.of(member.child_view, form)
}

/// Where a connection that reads a subagent's calls on the parent's
/// transcript is shown one of them.
pub(crate) struct Projection<'a> {
    pub(crate) parent: &'a SessionId,
    pub(crate) label: &'a str,
    pub(crate) meta: Option<Meta>,
}

/// A change to a request asked on `call` of the parent's transcript: the
/// `update` that shows it there, and the `request` as it is asked now.
pub(crate) struct ProjectedAmendment {
    pub(crate) call: String,
    pub(crate) update: SessionUpdate,
    pub(crate) request: AgentRequest,
}

struct Member {
    queue: Queue,
    asks: AskCaps,
    /// How the connection reads child work, as it said on `initialize`.
    child_view: ChildView,
    /// Who holds the connection, in memory only.
    controller: Controller,
    /// The last run the stored conversation this connection was replayed
    /// held. No output of that run or an earlier one reaches it again.
    loaded_through: Option<u64>,
    refresh_after_save: Option<(u64, SessionId)>,
    /// The subagents still running this connection was never introduced
    /// to, which it is shown nothing of.
    strangers: HashSet<String>,
    waiting_children: HashSet<String>,
    child_calls: HashMap<String, HashSet<String>>,
    /// The calls of each subagent this connection, reading them on the
    /// parent's transcript, was sent the start of, by their id there.
    projected_calls: HashMap<String, HashSet<String>>,
    during_replay: Option<DuringReplay>,
    boundary: bool,
    /// The session's event sequence when this connection's last stored replay began. A
    /// boundary at or before it is one that replay already shows.
    replayed_at: Option<u64>,
    /// The newest queue revision an announcement showed this connection.
    queue_revision: Option<u64>,
    /// The newest revision of each task's guidance queue this connection was told, and whether
    /// it was told the task ended there, kept past the end so nothing older shows it again.
    task_revisions: HashMap<String, (u64, bool)>,
    /// Counts the connection's controller present to the session's tasks while it is attached,
    /// where it keeps task guidance queues.
    presence: Option<GuidancePresence>,
    /// What the connection watches when it only observes the session: it is asked nothing,
    /// counts as no controller, and is sent only what its scope covers.
    observer: Option<Observer>,
}

/// What an observing connection watches of a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Observer {
    Whole,
    /// Only the updates tagged with this commission, and its span markers.
    Commission(String),
}

impl Observer {
    /// Whether an update tagged with commission `tag`, or untagged, is shown.
    fn sees(&self, tag: Option<&str>) -> bool {
        match self {
            Self::Whole => true,
            Self::Commission(commission) => tag == Some(commission),
        }
    }

    /// The commission this observer is scoped to.
    pub(crate) fn commission(&self) -> Option<&str> {
        match self {
            Self::Whole => None,
            Self::Commission(commission) => Some(commission),
        }
    }
}

/// What else holds a line sent while a connection's replay is read, which
/// the connection is sent in its place once the replay succeeded.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Retained {
    Nowhere,
    /// The run buffer or the subagents' states, which the replay ends with.
    Replayed,
    /// What its subagent streamed since its latest message started, which a
    /// connection reading child sessions is sent as it meets the subagent.
    Live,
}

impl Retained {
    fn replayed_if(replayed: bool) -> Self {
        if replayed {
            Self::Replayed
        } else {
            Self::Nowhere
        }
    }
}

struct ReplayLine {
    line: Line,
    retained: Retained,
    subagent: Option<String>,
    superseded: Option<Superseded>,
}

#[derive(Default)]
struct DuringReplay {
    owner: Arc<()>,
    lines: Vec<ReplayLine>,
    bytes: usize,
    overflowed: bool,
}

impl DuringReplay {
    /// Holds `line` until the replay is read, in place of the line held of
    /// the same subagent that `about` names as superseded.
    fn keep(&mut self, line: &Line, retained: Retained, about: &RunLine<'_>) -> bool {
        let earlier = about.superseded.as_ref().and_then(|superseded| {
            self.lines.iter().rposition(|held| {
                held.subagent.as_deref() == about.subagent
                    && held
                        .superseded
                        .as_ref()
                        .is_some_and(|earlier| superseded.replaces(earlier))
            })
        });
        let freed = earlier.map_or(0, |at| self.lines[at].line.len());
        let bytes = (self.bytes - freed).saturating_add(line.len());
        if self.overflowed || bytes > RUN_BUFFER_BYTES {
            self.overflowed = true;
            return false;
        }
        self.bytes = bytes;
        let held = ReplayLine {
            line: Arc::clone(line),
            retained,
            subagent: about.subagent.map(str::to_owned),
            superseded: about.superseded.clone(),
        };
        match earlier {
            Some(at) => self.lines[at] = held,
            None => self.lines.push(held),
        }
        true
    }
}

/// What a line of a session run is about: the subagent it shows, the
/// commission it is tagged with, and the line of the run it replaces.
#[derive(Default)]
struct RunLine<'a> {
    subagent: Option<&'a str>,
    tag: Option<&'a str>,
    superseded: Option<Superseded>,
}

impl Member {
    fn new(queue: Queue, asks: AskCaps, controller: Controller) -> Self {
        Self {
            queue,
            asks,
            child_view: ChildView::default(),
            controller,
            loaded_through: None,
            refresh_after_save: None,
            strangers: HashSet::new(),
            waiting_children: HashSet::new(),
            child_calls: HashMap::new(),
            projected_calls: HashMap::new(),
            during_replay: None,
            boundary: false,
            replayed_at: None,
            queue_revision: None,
            task_revisions: HashMap::new(),
            presence: None,
            observer: None,
        }
    }

    /// Whether this connection is sent a line tagged with commission `tag`.
    fn sees(&self, tag: Option<&str>) -> bool {
        self.observer
            .as_ref()
            .is_none_or(|observer| observer.sees(tag))
    }

    /// Counts this connection present to `registry`, where it keeps task guidance queues.
    fn attend(&mut self, registry: Option<&TaskGuidance>) {
        if self.asks.task_queue
            && self.observer.is_none()
            && self.presence.is_none()
            && let Some(registry) = registry
        {
            self.presence = Some(registry.present(self.controller.id));
        }
    }

    fn missed(&self, run: u64) -> bool {
        self.loaded_through.is_none_or(|through| run > through)
    }

    /// Sends what was held back while the replay was read. Once it
    /// succeeded, nothing the replay ends with, nothing of a subagent the
    /// connection waits for, and nothing of what a subagent streamed that
    /// the connection was just sent from its latest message start.
    fn finish_replay(&mut self, succeeded: bool) {
        if let Some(held) = self.during_replay.take() {
            let lines = held
                .lines
                .into_iter()
                .filter_map(|entry| {
                    let keep = !succeeded
                        || (entry.retained != Retained::Replayed
                            && entry.subagent.as_deref().is_none_or(|child| {
                                self.knows(child)
                                    && !self.waits_for(child)
                                    && (entry.retained == Retained::Nowhere
                                        || !self.child_calls.contains_key(child))
                            }));
                    keep.then_some(entry.line)
                })
                .collect::<Vec<_>>();
            self.queue.replay_lines(&lines);
        }
    }

    fn knows(&self, subagent: &str) -> bool {
        !self.strangers.contains(subagent)
    }

    /// Shows this connection, attaching or loading again, the subagents
    /// running as its view of child work reads them: past those `unkept`
    /// names it is introduced only by a question, where its view announces
    /// subagents. A connection reading child sessions is sent what each one
    /// `running` streamed since its latest message started, as `live` keeps
    /// it, and is shown the calls that started there from then on. One it
    /// does not know, or that `live` keeps nothing of, waits for its next
    /// message.
    fn meet_children(
        &mut self,
        unkept: HashSet<String>,
        running: &HashSet<String>,
        live: Option<&LiveChildren>,
    ) {
        self.strangers = match self.child_view {
            ChildView::Sessions | ChildView::Standard => unkept,
            ChildView::Projected => HashSet::new(),
        };
        self.waiting_children.clear();
        self.child_calls.clear();
        self.projected_calls.clear();
        if self.child_view != ChildView::Sessions {
            return;
        }
        for child in running {
            let shown = live
                .filter(|_| self.knows(child) && self.sees(None))
                .and_then(|live| live.shown(child));
            match shown {
                Some((lines, calls)) => {
                    self.queue.replay_lines(&lines);
                    self.child_calls.insert(child.clone(), calls);
                }
                None => {
                    self.waiting_children.insert(child.clone());
                }
            }
        }
    }

    /// Whether this connection was sent the start of `call`, as the
    /// parent's transcript shows a subagent's call.
    fn shown_projected(&self, call: &str) -> bool {
        self.projected_calls
            .values()
            .any(|calls| calls.contains(call))
    }

    /// Whether this connection reads child sessions and joined while
    /// `subagent` was mid-message, so it is shown nothing of it until the
    /// next one starts.
    fn waits_for(&self, subagent: &str) -> bool {
        self.waiting_children.contains(subagent)
    }

    /// Whether this connection is shown `call` of `subagent`: one reading
    /// child sessions only once the call, or the one it is nested in,
    /// started since the message it joined in.
    fn shows_call(&self, subagent: &str, call: Option<&String>) -> bool {
        self.knows(subagent)
            && !self.waits_for(subagent)
            && call.is_none_or(|call| {
                self.child_calls
                    .get(subagent)
                    .is_none_or(|calls| known_call(calls, call))
            })
    }

    /// Introduces this connection to `subagent`, if it never was, by the
    /// announcement `children` keep of it, ahead of a question it asks.
    fn introduce(&mut self, subagent: Option<&str>, children: Option<&ChildStates>) {
        if let Some(subagent) = subagent
            && self.strangers.remove(subagent)
            && let Some(announced) = children
                .and_then(|children| children.unkept.get(subagent))
                .and_then(|announced| announced.of(self.child_view))
        {
            self.queue.push_line(announced, false);
        }
    }
}

/// The turn a prompt started, which every connection but the one that shows
/// it from its own prompt is told of while it runs.
struct OpenTurn {
    shown_by: Option<ConnectionId>,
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Unshown<'a> {
    session_id: &'a SessionId,
}

/// The latest notice of what the running request waits for, for those attaching while it does.
struct StandingWait {
    params: Value,
    told_at: Instant,
    delay: Option<RequestDelay>,
}

#[derive(Default)]
struct Audience {
    session_children: HashSet<String>,
    outputs: OutputCache,
    members: BTreeMap<ConnectionId, Member>,
    attachments: usize,
    deferred_expiry: Option<ConnectionId>,
    asks: HashMap<i64, Ask>,
    /// The latest session run an update came from.
    run: Option<u64>,
    /// `None` where no connection attaches later.
    buffer: Option<RunBuffer>,
    replay_info: bool,
    turn: Option<OpenTurn>,
    /// What the connections were told of the session itself, such as its
    /// name, for those attaching later. `None` where none does.
    info: Option<(SessionId, SessionInfoUpdate)>,
    /// `None` where nobody is told what the session does.
    activity: Option<Activity>,
    /// The shell commands the session runs, in a turn or in the background.
    shells: Vec<PaneShell>,
    /// Whether background work runs or settles, or a result of it waits for
    /// the run that delivers it, so a turn ending before then ends no turn
    /// of the session's.
    work_owed: bool,
    /// The todo list the main agent last committed, kept for a sink told
    /// later. `None` while it never wrote one.
    todos: Option<TodoSummary>,
    /// What the main agent's todo updates returned by call ID, so a replaced
    /// history reads back the list it last committed.
    todo_calls: HashMap<String, Arc<ToolOutput>>,
    /// The mode the session's agent works in now, kept for a sink told later.
    mode: PaneMode,
    /// The run of the session itself in flight, whether a prompt or the
    /// agent started it.
    running: Option<u64>,
    request_wait: Option<StandingWait>,
    /// The plan the main agent finished while planning, which waits for the user to implement
    /// or refine it.
    ready_plan: Option<PlanWriteResult>,
    /// Whether a client implements `ready_plan`, so no other may.
    plan_claimed: bool,
    /// The connections told, since the latest turn started or ended, that
    /// they were sent nothing of an update.
    told_unshown: BTreeSet<ConnectionId>,
    /// Whether a connection besides those the session started with ever
    /// attached.
    joined: bool,
    /// The connection that opened the session. `None` for a connection's
    /// own outbound.
    opened_by: Option<ConnectionId>,
    /// Whether the session was withdrawn, after which its connections hear
    /// nothing more of it but the answers to their own requests.
    closed: bool,
    /// How often the session was released, each release ending the audience
    /// the replay reads begun before it were admitted to.
    releases: u64,
    /// The session's task guidance, which each connection keeping task guidance queues is
    /// present to while it is attached.
    task_guidance: Option<TaskGuidance>,
    /// The commission the session works on, which every update sent names.
    commission: Option<String>,
}

/// Which connections a queue announcement is for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum QueueReach {
    Everyone,
    /// Structured connections only, so a plain client hears of no change it took no part in.
    Structured,
}

impl Audience {
    /// Whether a connection reading child work as `view` is attached.
    fn reads(&self, view: ChildView) -> bool {
        !self.closed
            && self
                .members
                .values()
                .any(|member| member.child_view == view)
    }

    fn clear_session_children(&mut self) {
        self.session_children.clear();
        if let Some(buffer) = self.buffer.as_mut() {
            buffer.live.clear();
        }
        for member in self.members.values_mut() {
            member.waiting_children.clear();
            member.child_calls.clear();
            member.projected_calls.clear();
        }
    }

    /// How a line of `subagent` sent now is retained: with what it streamed
    /// since its latest message started, wherever that passes through what
    /// the session keeps for joiners, kept there or not.
    fn live_retained(&self, subagent: &str) -> Retained {
        if self
            .buffer
            .as_ref()
            .is_some_and(|buffer| buffer.live.tracks(subagent))
        {
            Retained::Live
        } else {
            Retained::Nowhere
        }
    }

    fn keeps_live(&self, subagent: &str) -> bool {
        self.buffer
            .as_ref()
            .is_some_and(|buffer| buffer.live.keeps(subagent))
    }

    /// Keeps `line` of `subagent`, which `frame` describes, for connections
    /// that join later.
    fn keep_live(&mut self, subagent: &str, line: &Line, frame: LiveFrame<'_>) {
        if let Some(buffer) = self.buffer.as_mut() {
            buffer.live.keep(subagent, line, frame);
        }
    }

    /// Starts keeping what `subagent` streams afresh, for connections that
    /// join later, unless the session keeps nothing of the subagent.
    fn restart_live_child(&mut self, subagent: &str) {
        if let Some(buffer) = self.buffer.as_mut() {
            if buffer.children.unkept.contains_key(subagent) {
                buffer.live.remove(subagent);
            } else {
                buffer.live.restart(subagent);
            }
        }
    }

    /// Whether the session was withdrawn, or released other than `releases` times.
    fn released_since(&self, releases: u64) -> bool {
        self.closed || self.releases != releases
    }

    fn join(&mut self, connection: &Outbound) -> Vec<i64> {
        if let Some(buffer) = self.buffer.as_mut() {
            buffer.release_stored();
        }
        let mut unsent = Vec::new();
        for (id, member) in connection.members() {
            if !self.members.contains_key(&id) {
                self.show_info(&member.queue);
                self.show_turn(id, &member.queue);
                self.show_children(&member.queue, member.child_view);
                unsent.extend(admit(self, id, member));
            }
        }
        unsent
    }

    fn detach(&mut self, gone: impl Fn(ConnectionId) -> bool) {
        self.members.retain(|&id, _| !gone(id));
        self.told_unshown.retain(|&id| !gone(id));
        for ask in self.asks.values_mut() {
            if let Ask::Open {
                sent_to, replaced, ..
            } = ask
            {
                sent_to.retain(|&id| !gone(id));
                replaced.retain(|&id| !gone(id));
            }
        }
    }

    fn tell_activity(&mut self) {
        let Some(activity) = self.activity.as_mut() else {
            return;
        };
        let waiting = self.asks.values().filter_map(|ask| match ask {
            Ask::Open { block, .. } => Some(*block),
            Ask::Answered => None,
        });
        let busy = self.turn.is_some()
            || self.running.is_some()
            || activity.running()
            || !self.shells.is_empty()
            || self.work_owed;
        activity.tell(
            session_state(
                waiting,
                activity.is_stalled(),
                busy,
                self.ready_plan.is_some(),
            ),
            &self.shells,
            self.todos.as_ref(),
            self.mode,
            self.request_wait
                .as_ref()
                .and_then(|wait| wait.delay.clone()),
        );
    }

    /// The main agent waits for no answer, as its run ended.
    fn request_over(&mut self) {
        self.request_wait = None;
        if let Some(activity) = self.activity.as_mut() {
            activity.stalled(None, None);
        }
    }

    fn set_todos(&mut self, todos: Option<&[TodoItem]>) {
        let summary = todos.map(todo_summary);
        if self.todos == summary {
            return;
        }
        self.todos = summary;
        self.retell();
    }

    fn set_mode(&mut self, mode: PaneMode) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.retell();
    }

    /// Tells the sink again after something it lists changed.
    fn retell(&mut self) {
        if let Some(activity) = self.activity.as_mut() {
            activity.listed_changed();
            self.tell_activity();
        }
    }

    fn show_turn(&self, id: ConnectionId, queue: &Queue) {
        if let Some(turn) = self.turn.as_ref().filter(|turn| turn.shown_by != Some(id)) {
            queue.push_line(&turn.started, false);
        }
    }

    fn show_request_wait(&self, queue: &Queue) {
        if let Some(wait) = &self.request_wait
            && let Some(line) = frame(Notification {
                method: Arc::from(structured::EVENT_METHOD),
                params: Some(structured::request_wait_later(
                    wait.params.clone(),
                    wait.told_at.elapsed(),
                )),
            })
        {
            queue.push_line(&line, false);
        }
    }

    fn show_info(&self, queue: &Queue) {
        let shown = self.info.as_ref().and_then(|(sid, info)| {
            let update = SessionUpdate::SessionInfoUpdate(info.clone());
            frame(session_notification(sid, update, None))
        });
        queue.replay_lines(shown.as_slice());
    }

    fn show_children(&self, queue: &Queue, view: ChildView) {
        if let Some(buffer) = &self.buffer {
            let children = &buffer.children;
            queue.replay_lines(
                &children
                    .standing(view)
                    .chain(children.ended(view))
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
        let unkept = self.unkept_children();
        let children = self.buffer.as_ref().map(|buffer| &buffer.children);
        let live = self.buffer.as_ref().map(|buffer| &buffer.live);
        let Some(member) = self.members.get_mut(&id) else {
            return;
        };
        member.loaded_through = loaded_through;
        member.meet_children(unkept, &self.session_children, live);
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

    /// Sends `line` to every member `wanted` names, as [`Self::reach`]
    /// does, unless the session was withdrawn.
    fn deliver(
        &self,
        line: &Line,
        flush: bool,
        wanted: impl Fn(ConnectionId, &Member) -> bool,
    ) -> Vec<ConnectionId> {
        self.deliver_tagged(line, flush, None, wanted)
    }

    /// [`Self::deliver`] for a line of commission `tag`, which a connection observing another
    /// commission, or one observing a commission when the line has none, is never sent.
    fn deliver_tagged(
        &self,
        line: &Line,
        flush: bool,
        tag: Option<&str>,
        wanted: impl Fn(ConnectionId, &Member) -> bool,
    ) -> Vec<ConnectionId> {
        if self.closed {
            return Vec::new();
        }
        self.reach(line, flush, |id, member| {
            member.sees(tag) && wanted(id, member)
        })
    }

    /// Sends `line` to every member `wanted` names, shaped once for each
    /// line limit among them it is longer than, and names those it could
    /// send nothing of it.
    fn reach(
        &self,
        line: &Line,
        flush: bool,
        wanted: impl Fn(ConnectionId, &Member) -> bool,
    ) -> Vec<ConnectionId> {
        let targets = || {
            self.members
                .iter()
                .filter(|&(&id, member)| wanted(id, member))
        };
        let shaped = Shaped::live(line, targets().map(|(_, member)| &member.queue));
        targets()
            .filter(|(_, member)| member.queue.push(&shaped, flush) == Pushed::Undeliverable)
            .map(|(&id, _)| id)
            .collect()
    }

    fn deliver_transcript(
        &mut self,
        line: &Line,
        retained: Retained,
        about: &RunLine<'_>,
        wanted: impl Fn(ConnectionId, &Member) -> bool,
    ) -> Vec<ConnectionId> {
        if self.closed {
            return Vec::new();
        }
        let wanted =
            |id, member: &Member| member.sees(about.tag) && wanted(id, member) && !member.boundary;
        let shaped = Shaped::live(
            line,
            self.members
                .iter()
                .filter(|&(&id, member)| wanted(id, member) && member.during_replay.is_none())
                .map(|(_, member)| &member.queue),
        );
        self.members
            .iter_mut()
            .filter_map(|(&id, member)| {
                if !wanted(id, member) {
                    return None;
                }
                let delivered = match member.during_replay.as_mut() {
                    Some(held) => held.keep(line, retained, about),
                    None => member.queue.push(&shaped, false) != Pushed::Undeliverable,
                };
                (!delivered).then_some(id)
            })
            .collect()
    }

    /// Sends each member `wanted` names the line of `lines` its view of
    /// child work reads, as [`Self::deliver_transcript`] does, and names
    /// those it could send nothing of it, each with its view.
    fn deliver_child(
        &mut self,
        lines: &ChildLines,
        retained: Retained,
        subagent: &str,
        superseded: Option<Superseded>,
        wanted: impl Fn(&Member) -> bool,
    ) -> Vec<(ConnectionId, ChildView)> {
        let about = RunLine {
            subagent: Some(subagent),
            tag: None,
            superseded,
        };
        let mut unshown = Vec::new();
        for view in ChildView::ALL {
            if let Some(line) = lines.of(view) {
                let missed = self.deliver_transcript(line, retained, &about, |_, member| {
                    member.child_view == view && wanted(member)
                });
                unshown.extend(missed.into_iter().map(|id| (id, view)));
            }
        }
        unshown
    }

    /// Tells each of `unshown`, sent nothing of an update of `sid`, so, once
    /// a turn: the update's own routing is what it could not take, so the
    /// notice names only the session.
    fn tell_unshown(&mut self, sid: &SessionId, unshown: &[ConnectionId]) {
        let untold: Vec<ConnectionId> = unshown
            .iter()
            .copied()
            .filter(|&id| self.told_unshown.insert(id))
            .collect();
        if untold.is_empty() {
            return;
        }
        if let Some(notice) = frame(Notification {
            method: Arc::from(UNSHOWN_METHOD),
            params: Some(Unshown { session_id: sid }),
        }) {
            self.deliver(&notice, false, |id, _| untold.contains(&id));
        }
    }

    /// Keeps `line` of `run` for connections that attach before storage
    /// holds the run. A new run means the answers of earlier runs' questions
    /// are no longer told apart from strays.
    fn keep(
        &mut self,
        run: u64,
        line: &Line,
        superseded: Option<Superseded>,
        notice: Option<&mut AgentNotification>,
    ) {
        if self.run < Some(run) {
            self.run = Some(run);
            self.asks.retain(|_, ask| matches!(ask, Ask::Open { .. }));
        }
        if let Some(buffer) = self.buffer.as_mut() {
            buffer.keep(run, line, superseded, notice);
        }
    }

    /// Sends `tail` to every connection that missed its run, observes its
    /// commission and, for a subagent's, reads child sessions and knows the
    /// subagent, and keeps it for those that join, in place of the shell's
    /// earlier one. A connection reading a replay is sent it only where the
    /// replay does not end with it, and holds only the shell's latest.
    fn tell_tail(&mut self, tail: Tail, superseded: Option<Superseded>) {
        let kept = self
            .buffer
            .as_ref()
            .is_some_and(|buffer| buffer.keeps_tail_of(tail.run));
        let about = RunLine {
            subagent: tail.subagent.as_deref(),
            tag: tail.tag.as_deref(),
            superseded,
        };
        self.deliver_transcript(
            &tail.line,
            Retained::replayed_if(kept),
            &about,
            |_, member| {
                tail.run.is_none_or(|run| member.missed(run))
                    && tail.subagent.as_deref().is_none_or(|subagent| {
                        member.child_view == ChildView::Sessions && member.knows(subagent)
                    })
            },
        );
        if kept && let Some(buffer) = self.buffer.as_mut() {
            buffer.keep_tail(tail);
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

    /// How the replay carries stored images: by reference only when every
    /// connection it is sent to blanks their data anyway.
    pub(crate) fn media(&self) -> Media {
        if self.0.iter().all(Reserved::structured) {
            Media::Referenced
        } else {
            Media::Inline
        }
    }

    /// Holds the conversation `updates` replay, counted as what is sent.
    pub(crate) fn hold(&mut self, sid: &SessionId, updates: Vec<SessionUpdate>) {
        let lines = replay_lines(sid, updates);
        let replay = ShapedReplay::new(&lines, self.0.iter().map(Reserved::max_line));
        for reserved in &mut self.0 {
            reserved.hold(&replay);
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

/// The release count a native client's join read before it subscribed.
pub(crate) struct Served {
    outbound: Outbound,
    releases: u64,
}

impl Served {
    /// Refuses the join once the session was withdrawn or released since the read, so no
    /// client keeps a subscription it took while the host stopped serving the session.
    pub(crate) fn still(&self) -> Result<(), AcpError> {
        if locked(&self.outbound.0).released_since(self.releases) {
            return Err(not_served());
        }
        Ok(())
    }
}

/// Pins the bounded run buffer while storage is read without either lock.
pub(crate) struct ReplayRead {
    outbound: Outbound,
    saved: Option<SavedRun>,
    paused: Vec<ConnectionId>,
    boundary: Arc<()>,
    releases: u64,
}

impl ReplayRead {
    /// Holds back what reaches `connection` while its replay is read, from `sequence` of the
    /// session's events on.
    pub(crate) fn pause(&mut self, connection: &Outbound, sequence: u64) {
        let joining = connection.members();
        let mut audience = locked(&self.outbound.0);
        for id in joining.keys() {
            if let Some(member) = audience.members.get_mut(id) {
                member.boundary = false;
                member.replayed_at = Some(sequence);
                member.during_replay = Some(DuringReplay {
                    owner: Arc::clone(&self.boundary),
                    ..DuringReplay::default()
                });
                self.paused.push(*id);
            }
        }
    }

    pub(crate) fn belongs_to(&self, outbound: &Outbound) -> bool {
        Arc::ptr_eq(&self.outbound.0, &outbound.0)
    }

    /// Attaches `connection` as [`Outbound::attach_snapshot`] does, unless the session was
    /// withdrawn or released since the read began, which leaves its client as unserved as one
    /// that never asked.
    pub(crate) fn attach(
        &self,
        connection: &Outbound,
        stored: Vec<Line>,
        loaded_through: Option<u64>,
        tail: Option<&SessionId>,
    ) -> Result<Vec<i64>, AcpError> {
        self.outbound.attach_since(
            Some(self.releases),
            connection,
            stored,
            loaded_through,
            None,
            tail,
        )
    }

    /// Attaches `connection` as [`Self::attach`] does, as an observer of what `observer`
    /// covers: it is asked nothing and sent only what its scope shows.
    pub(crate) fn observe(
        &self,
        connection: &Outbound,
        stored: Vec<Line>,
        loaded_through: Option<u64>,
        observer: Observer,
    ) -> Result<(), AcpError> {
        self.outbound
            .attach_since(
                Some(self.releases),
                connection,
                stored,
                loaded_through,
                Some(observer),
                None,
            )
            .map(drop)
    }

    /// What `read` finds in storage, and the last run storage held for it. A
    /// read a save raced is read again, and the last attempt keeps the next
    /// save from starting until it is done.
    pub(crate) fn read<T>(
        &self,
        mut read: impl FnMut() -> Result<T, AcpError>,
    ) -> Result<(T, Option<u64>), AcpError> {
        for _ in 1..REPLAY_READ_ATTEMPTS {
            let before = self.saved.as_ref().map(SavedRun::snapshot);
            let updates = read()?;
            let after = self.saved.as_ref().map(SavedRun::snapshot);
            if before == after {
                return Ok((updates, after.and_then(|(_, run)| run)));
            }
        }
        let held = self.saved.as_ref().map(SavedRun::hold);
        let updates = read()?;
        Ok((updates, held.and_then(|run| *run)))
    }
}

impl Drop for ReplayRead {
    fn drop(&mut self) {
        let mut audience = locked(&self.outbound.0);
        for id in &self.paused {
            if let Some(member) = audience.members.get_mut(id)
                && member
                    .during_replay
                    .as_ref()
                    .is_some_and(|held| Arc::ptr_eq(&held.owner, &self.boundary))
            {
                member.finish_replay(false);
            }
        }
        if self.saved.is_some()
            && let Some(buffer) = audience.buffer.as_mut()
        {
            buffer.readers -= 1;
            buffer.release_stored();
        }
    }
}

impl Outbound {
    pub(crate) fn unattached() -> Self {
        Self(Arc::new(Mutex::new(Audience::default())))
    }

    pub(crate) fn renders_html(&self) -> bool {
        locked(&self.0)
            .members
            .values()
            .any(|member| member.queue.renders_html())
    }
    pub(crate) fn structured(&self, enabled: bool) {
        for member in locked(&self.0).members.values() {
            member.queue.structured(enabled);
        }
    }

    pub(crate) fn keep_output(&self, call: &str, text: Arc<str>) {
        locked(&self.0).outputs.insert(call, text);
    }

    pub(crate) fn output(&self, request: &OutputRequest) -> Option<Arc<str>> {
        locked(&self.0).outputs.get(request)
    }

    pub(crate) fn same_as(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    #[cfg(test)]
    pub(crate) fn channel() -> (Self, Receiver<Frame>) {
        let (outbound, frames) = Self::connection(ConnectionId::TEST, usize::MAX, usize::MAX);
        outbound.renders(&AskCaps {
            form: true,
            url: true,
            questions_as_permission: true,
            plan_choice: false,
            task_queue: false,
            editor_saves: true,
            apps_open: true,
            computers_open: true,
            computer_desktops_open: true,
        });
        (outbound, frames.queue)
    }

    /// Records `id` as asked of every connection attached, as [`Self::ask`]
    /// does.
    #[cfg(test)]
    pub(crate) fn opened(&self, id: i64) {
        let mut audience = locked(&self.0);
        let sent_to = audience.members.keys().copied().collect();
        audience.asks.insert(
            id,
            Ask::Open {
                rendering: Rendering::Permission,
                block: BlockKind::Permission,
                sent_to,
                replaced: BTreeSet::new(),
                request: AskLines {
                    line: Line::from(Value::Null.to_string()),
                    projected: None,
                },
                forms: BTreeMap::new(),
                subagent: None,
                stand_in_only: false,
            },
        );
    }

    /// A connection that queues at most `budget` bytes its client has not
    /// taken yet, in lines of at most `max_line` bytes.
    pub(crate) fn connection(id: ConnectionId, budget: usize, max_line: usize) -> (Self, Frames) {
        let (queue, frames) = Queue::new(budget, max_line);
        let audience = Audience {
            members: BTreeMap::from([(id, Member::new(queue, AskCaps::default(), id.unnamed()))]),
            ..Audience::default()
        };
        (Self(Arc::new(Mutex::new(audience))), frames)
    }

    /// A session's outbound, reaching this outbound's connections until
    /// others attach.
    pub(crate) fn session(&self) -> Self {
        let members = self.members();
        let audience = Audience {
            opened_by: members.keys().next().copied(),
            members,
            ..Audience::default()
        };
        Self(Arc::new(Mutex::new(audience)))
    }

    /// Keeps each run's updates until storage holds the run, for connections
    /// that attach meanwhile.
    pub(crate) fn keep_runs(&self, saved: SavedRun) {
        self.keep_run_output(saved);
        locked(&self.0).replay_info = true;
    }

    pub(crate) fn keep_run_output(&self, saved: SavedRun) {
        let audience = Arc::downgrade(&self.0);
        saved.on_saved(move |run| {
            let Some(audience) = audience.upgrade() else {
                return;
            };
            let mut audience = locked(&audience);
            if let Some(buffer) = audience.buffer.as_mut() {
                buffer.release(Some(run));
            }
            for member in audience.members.values_mut() {
                if let Some((_, session)) = member
                    .refresh_after_save
                    .take_if(|(missing, _)| *missing <= run)
                    && !member.boundary
                    && let Some(notice) = frame(Notification {
                        method: Arc::from(BOUNDARY_METHOD),
                        params: Some(json!({ "sessionId": session, "reason": "replayOverflow" })),
                    })
                {
                    member.queue.replay_lines(&[notice]);
                }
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

    /// How this connection's client said, on `initialize`, it reads child
    /// work.
    pub(crate) fn child_view(&self, view: ChildView) {
        for member in locked(&self.0).members.values_mut() {
            member.child_view = view;
        }
    }

    fn members(&self) -> BTreeMap<ConnectionId, Member> {
        locked(&self.0)
            .members
            .iter()
            .map(|(&id, member)| {
                let mut copy = Member::new(
                    member.queue.clone(),
                    member.asks.clone(),
                    member.controller.clone(),
                );
                copy.child_view = member.child_view;
                (id, copy)
            })
            .collect()
    }

    /// Names whoever holds this connection `label`, as its hub attributes it.
    pub(crate) fn attribute(&self, label: String) {
        for member in locked(&self.0).members.values_mut() {
            member.controller.label.clone_from(&label);
        }
    }

    /// Who holds `connection`, which an attached connection's hub named.
    pub(crate) fn controller(&self, connection: ConnectionId) -> Controller {
        locked(&self.0)
            .members
            .get(&connection)
            .map_or_else(|| connection.unnamed(), |member| member.controller.clone())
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

    /// The main agent's call `done` finished, which commits its todo list
    /// when it updated one.
    pub(crate) fn todo_call_done(&self, done: &ToolDoneEvent) {
        let Some(todos) = done.output.todo_update(done.is_error) else {
            return;
        };
        let mut audience = locked(&self.0);
        audience
            .todo_calls
            .insert(done.id.clone(), Arc::new(done.output.clone()));
        audience.set_todos(Some(todos));
    }

    /// The session opened on `todos`, the list its stored history last
    /// committed, `outputs` holding what its stored calls returned.
    pub(crate) fn todos_restored(
        &self,
        outputs: &HashMap<String, Arc<ToolOutput>>,
        todos: Option<&[TodoItem]>,
    ) {
        let mut audience = locked(&self.0);
        audience.todo_calls.extend(
            outputs
                .iter()
                .filter(|(_, output)| output.todo_update(false).is_some())
                .map(|(id, output)| (id.clone(), Arc::clone(output))),
        );
        audience.set_todos(todos);
    }

    /// The session's agent works in `mode` now.
    pub(crate) fn mode_in_force(&self, mode: PaneMode) {
        locked(&self.0).set_mode(mode);
    }

    /// The session's history was replaced by `history`, as a revert, an
    /// unrevert or a rewind does, which commits the list it last committed.
    pub(crate) fn todos_reread(&self, history: &HistorySnapshot) {
        let mut audience = locked(&self.0);
        let todos = stored_todos(
            history.archived.iter().chain(history.messages.iter()),
            |call_id| audience.todo_calls.get(call_id).map(Arc::as_ref),
        );
        audience.set_todos(todos.as_deref());
    }

    /// The session runs `shells`, background jobs included, which keep it
    /// working, and its runtime lists each agent task in the background or
    /// not as `modes` says. While `work_owed`, the session works on with no
    /// turn or job listed, as its background work settles into a run.
    pub(crate) fn shells_running(
        &self,
        shells: Vec<PaneShell>,
        modes: HashMap<String, bool>,
        work_owed: bool,
    ) {
        let mut audience = locked(&self.0);
        audience.shells = shells;
        audience.work_owed = work_owed;
        if let Some(activity) = audience.activity.as_mut() {
            activity.subagent_modes(modes);
        }
        audience.tell_activity();
    }

    /// The session started `run`, which replaces any run before it, since
    /// a session runs one at a time.
    pub(crate) fn run_started(&self, run: u64) {
        let mut audience = locked(&self.0);
        audience.running = Some(run);
        audience.tell_activity();
    }

    /// Every run below `next` ended, so the late end of a run leaves a
    /// newer one running.
    pub(crate) fn runs_ended_before(&self, next: u64) {
        let mut audience = locked(&self.0);
        if let Some(buffer) = audience.buffer.as_mut() {
            buffer.runs_ended_before(next);
        }
        if audience.running.take_if(|run| *run < next).is_some() {
            audience.request_over();
            audience.tell_activity();
        }
    }

    /// The main agent finished `plan` while planning, so it waits for the user.
    pub(crate) fn plan_ready(&self, plan: PlanWriteResult) {
        let mut audience = locked(&self.0);
        audience.ready_plan = Some(plan);
        audience.tell_activity();
    }

    /// The plan waits for the user no longer: a prompt, a switch out of Plan or a boundary
    /// moved the session on.
    pub(crate) fn plan_settled(&self) {
        let mut audience = locked(&self.0);
        audience.plan_claimed = false;
        if audience.ready_plan.take().is_some() {
            audience.tell_activity();
        }
    }

    /// The plan waiting once the run that wrote it ended, for the one client that implements
    /// it, until [`Self::release_plan`] hands it back or it settles.
    pub(crate) fn claim_plan(&self) -> Option<PlanWriteResult> {
        let mut audience = locked(&self.0);
        let free = audience.running.is_none() && !audience.plan_claimed;
        let plan = audience.ready_plan.clone().filter(|_| free)?;
        audience.plan_claimed = true;
        Some(plan)
    }

    /// The implementation that claimed the plan failed, so the plan waits for a client again.
    pub(crate) fn release_plan(&self) {
        locked(&self.0).plan_claimed = false;
    }

    pub(crate) fn attached(&self, connection: ConnectionId) -> bool {
        locked(&self.0)
            .members
            .get(&connection)
            .is_some_and(|member| !member.boundary)
    }

    /// Whether `connection` only observes the session.
    pub(crate) fn observes(&self, connection: ConnectionId) -> bool {
        locked(&self.0)
            .members
            .get(&connection)
            .is_some_and(|member| member.observer.is_some())
    }

    /// Refuses the answer an observing `from` sent to the open request `id` of session `sid`,
    /// telling it why. False when `from` observes no such request.
    pub(crate) fn refuse_observer_answer(
        &self,
        sid: &SessionId,
        id: i64,
        from: ConnectionId,
    ) -> bool {
        let audience = locked(&self.0);
        let Some(member) = audience
            .members
            .get(&from)
            .filter(|member| member.observer.is_some())
        else {
            return false;
        };
        if !matches!(audience.asks.get(&id), Some(Ask::Open { .. })) {
            return false;
        }
        if let Some(line) = frame(Notification {
            method: Arc::from(REQUEST_REFUSED),
            params: Some(json!({
                "sessionId": sid,
                "requestId": id,
                "kind": OBSERVING_KIND,
                "message": OBSERVING,
            })),
        }) {
            member.queue.push_line(&line, false);
        }
        true
    }

    pub(crate) fn boundary(&self, sid: &SessionId, snapshot: &SessionSnapshot) {
        let mut params = json!({
            "sessionId": sid,
            "sequence": snapshot.sequence,
            "epoch": snapshot.epoch,
            "historyRevision": snapshot.history_revision,
            "runId": snapshot.run_id,
        });
        if let Some(cwd) = &snapshot.cwd {
            params["cwd"] = json!(cwd);
        }
        let Some(notice) = frame(Notification {
            method: Arc::from(BOUNDARY_METHOD),
            params: Some(params),
        }) else {
            return;
        };
        let mut audience = locked(&self.0);
        if audience.closed {
            return;
        }
        for member in audience.members.values_mut() {
            if member.replayed_at.is_some_and(|at| at >= snapshot.sequence) {
                continue;
            }
            if !member.boundary {
                member.queue.replay_lines(&[Arc::clone(&notice)]);
            }
            member.boundary = true;
            if let Some(held) = &mut member.during_replay {
                held.lines.clear();
                held.bytes = 0;
                held.overflowed = true;
            }
        }
    }

    /// An admitted load defers expiry until its attachment succeeds or is
    /// abandoned. The final claim returns that expiry to the dispatcher.
    pub(crate) fn expire_unclaimed(&self, opener: ConnectionId) -> bool {
        let mut audience = locked(&self.0);
        let unclaimed = audience.opened_by == Some(opener)
            && !audience.joined
            && audience.members.keys().all(|&member| member == opener);
        if unclaimed && audience.attachments > 0 {
            audience.deferred_expiry = Some(opener);
            return false;
        }
        unclaimed
    }

    pub(crate) fn claim_attachment(&self) {
        locked(&self.0).attachments += 1;
    }

    pub(crate) fn resume_replay(&self, connection: ConnectionId) {
        if let Some(member) = locked(&self.0).members.get_mut(&connection) {
            member.finish_replay(false);
        }
    }

    pub(crate) fn release_attachment(&self) -> Option<ConnectionId> {
        let mut audience = locked(&self.0);
        audience.attachments -= 1;
        if audience.attachments == 0 {
            audience.deferred_expiry.take()
        } else {
            None
        }
    }

    /// Attaches `connection` without a replay, shown the session's name, the
    /// turn still running, and the session's subagents as they stand; one
    /// already attached stays as it is.
    /// Names the open requests it could send none, as [`admit`] does.
    pub(crate) fn join(&self, connection: &Outbound) -> Vec<i64> {
        locked(&self.0).join(connection)
    }

    /// Attaches `connection` as [`Self::join`] does, unless the session was
    /// withdrawn, which leaves its client as unserved as one that never asked.
    pub(crate) fn join_served(&self, connection: &Outbound) -> Result<Vec<i64>, AcpError> {
        let mut audience = locked(&self.0);
        if audience.closed {
            return Err(not_served());
        }
        Ok(audience.join(connection))
    }

    /// How often the session was released, read before a native client joins it, which the
    /// join checks again once it subscribed. Refused once the session was withdrawn.
    pub(crate) fn served(&self) -> Result<Served, AcpError> {
        let audience = locked(&self.0);
        if audience.closed {
            return Err(not_served());
        }
        Ok(Served {
            outbound: self.clone(),
            releases: audience.releases,
        })
    }

    pub(crate) fn begin_replay(&self) -> ReplayRead {
        let mut audience = locked(&self.0);
        let saved = audience.buffer.as_mut().map(|buffer| {
            buffer.release_stored();
            buffer.readers += 1;
            buffer.saved.clone()
        });
        ReplayRead {
            outbound: self.clone(),
            saved,
            paused: Vec::new(),
            boundary: Arc::new(()),
            releases: audience.releases,
        }
    }

    #[cfg(test)]
    pub(crate) fn attach(
        &self,
        connection: &Outbound,
        sid: &SessionId,
        replay: impl FnMut() -> Result<Vec<SessionUpdate>, AcpError>,
    ) -> Result<Vec<i64>, AcpError> {
        let reading = self.begin_replay();
        let (updates, through) = reading.read(replay)?;
        self.attach_since(
            None,
            connection,
            replay_lines(sid, updates),
            through,
            None,
            None,
        )
    }

    #[cfg(test)]
    pub(crate) fn attach_snapshot(
        &self,
        connection: &Outbound,
        sid: &SessionId,
        updates: Vec<SessionUpdate>,
        loaded_through: Option<u64>,
    ) -> Result<Vec<i64>, AcpError> {
        self.attach_since(
            None,
            connection,
            replay_lines(sid, updates),
            loaded_through,
            None,
            None,
        )
    }

    /// Attaches `connection`: the stored conversation and the
    /// session's name, then the turn still running, then the updates of the
    /// runs storage does not hold yet, then the session's subagents as they
    /// stand, then the questions still open, all ahead of any later update.
    /// The caller keeps its `ReplayRead` until attachment, retaining even runs
    /// saved after the snapshot. Its fence excludes those from `loaded_through`.
    /// One already attached is replayed again, but told of the turn and the
    /// questions only once, and introduced again to each subagent whose
    /// question it holds. Names the open requests it could send none, as
    /// [`admit`] does. Attaches nobody once the session was withdrawn, or
    /// released other than `releases` times. An `observer` is attached as one,
    /// and one scoped to a commission is shown only the kept updates tagged with it.
    fn attach_since(
        &self,
        releases: Option<u64>,
        connection: &Outbound,
        stored: Vec<Line>,
        loaded_through: Option<u64>,
        observer: Option<Observer>,
        tail: Option<&SessionId>,
    ) -> Result<Vec<i64>, AcpError> {
        let joining = connection.members();
        let mut audience = locked(&self.0);
        if releases.is_some_and(|releases| audience.released_since(releases)) {
            return Err(not_served());
        }
        if joining.keys().any(|id| {
            audience
                .members
                .get(id)
                .and_then(|member| member.during_replay.as_ref())
                .is_some_and(|held| held.overflowed)
        }) {
            return Err(replay_changed());
        }
        let mut start = 0;
        let mut refresh = None;
        let mut unshown = None;
        if let Some(buffer) = &mut audience.buffer {
            let (first, missing) = buffer.window(loaded_through, tail.is_some());
            start = first;
            if let Some(run) = missing {
                let session_id = tail.ok_or_else(replay_changed)?;
                if buffer.acknowledged >= Some(run) {
                    return Err(replay_changed());
                }
                unshown = frame(Notification {
                    method: Arc::from(UNSHOWN_METHOD),
                    params: Some(Unshown { session_id }),
                });
                refresh = Some((run, session_id.clone()));
            }
        }
        let scope = observer.as_ref().and_then(Observer::commission);
        let missed = |view| {
            audience
                .buffer
                .as_ref()
                .map(|buffer| buffer.missed(loaded_through, start, view, scope))
                .unwrap_or_default()
        };
        let kept: Vec<(ChildView, Vec<Line>)> = ChildView::ALL
            .into_iter()
            .filter(|&view| joining.values().any(|member| member.child_view == view))
            .map(|view| (view, missed(view)))
            .collect();
        let limits = || joining.values().map(|member| member.queue.max_line());
        let stored = ShapedReplay::new(&stored, limits());
        let kept: Vec<(ChildView, ShapedReplay<'_>)> = kept
            .iter()
            .map(|(view, lines)| (*view, ShapedReplay::new(lines, limits())))
            .collect();
        let mut unsent = Vec::new();
        for (id, mut member) in joining {
            member.queue.replay(&stored);
            let attached = audience.members.contains_key(&id);
            if scope.is_none() {
                audience.show_info(&member.queue);
                if let Some(notice) = &unshown {
                    if let Some(turn) = &audience.turn {
                        member.queue.replay_lines(slice::from_ref(&turn.started));
                    }
                    member.queue.replay_lines(slice::from_ref(notice));
                } else if !attached {
                    audience.show_turn(id, &member.queue);
                }
            }
            if let Some((_, kept)) = kept.iter().find(|(view, _)| *view == member.child_view) {
                member.queue.replay(kept);
            }
            if scope.is_none() {
                audience.show_request_wait(&member.queue);
            }
            member.loaded_through = loaded_through;
            member.refresh_after_save = refresh.clone();
            member.observer.clone_from(&observer);
            if attached {
                if let Some(existing) = audience.members.get_mut(&id) {
                    existing.observer.clone_from(&observer);
                    existing.refresh_after_save = member.refresh_after_save;
                    if observer.is_some() {
                        existing.presence = None;
                    }
                }
                audience.reload(id, loaded_through);
                if let Some(existing) = audience.members.get_mut(&id) {
                    existing.finish_replay(true);
                }
            } else {
                unsent.extend(admit(&mut audience, id, member));
            }
        }
        Ok(unsent)
    }

    /// Counts a load being admitted, before the conversation it replays is
    /// read, against every connection that is to be sent it, as
    /// [`Self::attach_snapshot`] sends it, unless one is already behind on its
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
        locked(&self.0).detach(gone);
    }

    /// Detaches every connection a [`Self::close`] told, and opens the session to the
    /// connections that attach from now on, which the session outlives.
    pub(crate) fn release(&self) {
        let mut audience = locked(&self.0);
        audience.detach(|_| true);
        audience.closed = false;
        audience.releases += 1;
    }

    /// Stops each connection's writer once what is queued ahead is written.
    pub(crate) fn end(&self) {
        let mut audience = locked(&self.0);
        audience.clear_session_children();
        for member in audience.members.values() {
            member.queue.end();
        }
    }

    /// Tells every connection the session closed, with `params`, the last
    /// they hear of it but the answers to their own requests. It takes the
    /// lock every frame of the session takes, so nothing published after it
    /// reaches them.
    pub(crate) fn close(&self, params: Value) {
        let mut audience = locked(&self.0);
        if audience.closed {
            return;
        }
        audience.closed = true;
        audience.clear_session_children();
        if let Some(line) = closed_frame(params) {
            audience.reach(&line, false, |_, _| true);
        }
    }

    /// Tells `connection` alone the session closed for it, with `params`, the last it hears of
    /// the session but the answers to its own requests, and detaches it.
    pub(crate) fn close_for(&self, connection: ConnectionId, params: Value) {
        let mut audience = locked(&self.0);
        if let Some(line) = closed_frame(params) {
            audience.deliver(&line, false, |id, _| id == connection);
        }
        audience.detach(|id| id == connection);
    }

    pub(crate) fn send(&self, message: impl Serialize) {
        if let Some(line) = frame(message) {
            locked(&self.0).deliver(&line, false, |_, _| true);
        }
    }

    pub(crate) fn respond(&self, id: RequestId, result: Result<AgentResponse, AcpError>) {
        if let Some(line) = frame(Response::new(id, result)) {
            locked(&self.0).reach(&line, false, |_, _| true);
        }
    }

    /// Answers in a write of its own, ahead of what is sent after it.
    pub(crate) fn respond_flushed(&self, id: RequestId, result: Result<AgentResponse, AcpError>) {
        if let Some(line) = frame(Response::new(id, result)) {
            locked(&self.0).reach(&line, true, |_, _| true);
        }
    }

    /// Answers `caller` on its own connection, if it is still attached.
    pub(crate) fn reply(&self, caller: Caller, result: Result<AgentResponse, AcpError>) {
        let Caller {
            connection,
            request,
        } = caller;
        if let Some(line) = frame(Response::new(request, result)) {
            locked(&self.0).reach(&line, false, |id, _| id == connection);
        }
    }

    pub(crate) fn session_update(&self, sid: &SessionId, update: SessionUpdate) {
        self.run_update(sid, None, update, None, None);
    }

    /// Tells the connections that make the Plan choice that the session runs in the mode `mode`
    /// names, with `in_force` as its meta. When `everyone`, every other connection hears the
    /// mode alone.
    pub(crate) fn mode_update(
        &self,
        sid: &SessionId,
        mode: &'static str,
        in_force: Option<Meta>,
        everyone: bool,
    ) {
        let update = |meta: Option<Meta>| {
            SessionUpdate::CurrentModeUpdate(CurrentModeUpdate::new(mode).meta(meta))
        };
        if everyone {
            self.send_of_run(sid, None, update(None), None, None, |_, member| {
                !member.asks.plan_choice
            });
        }
        self.send_of_run(sid, None, update(in_force), None, None, |_, member| {
            member.asks.plan_choice
        });
    }

    /// Tells the structured connections that the session offers `structured`, and every other
    /// connection `plain`.
    pub(crate) fn commands_update(
        &self,
        sid: &SessionId,
        structured: Vec<AvailableCommand>,
        plain: Vec<AvailableCommand>,
    ) {
        let update = |commands| {
            SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(commands))
        };
        self.send_of_run(sid, None, update(structured), None, None, |_, member| {
            member.queue.is_structured()
        });
        self.send_of_run(sid, None, update(plain), None, None, |_, member| {
            !member.queue.is_structured()
        });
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
        self.send_of_run(sid, run, update, meta, None, |id, member| {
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
        if audience.replay_info {
            let mut info = update;
            if info.updated_at.is_undefined()
                && let Some((_, known)) = audience.info.take()
            {
                info.updated_at = known.updated_at;
            }
            audience.info = Some((sid.clone(), info));
        }
    }

    /// The latest [`Self::session_info`] update kept for connections that attach later.
    pub(crate) fn told_info(&self) -> Option<SessionInfoUpdate> {
        locked(&self.0).info.as_ref().map(|(_, info)| info.clone())
    }

    fn send_of_run(
        &self,
        sid: &SessionId,
        run: Option<u64>,
        mut update: SessionUpdate,
        meta: Option<Meta>,
        subagent: Option<&str>,
        wanted: impl Fn(ConnectionId, &Member) -> bool,
    ) {
        let superseded = Superseded::content(&update);
        let commission = locked(&self.0).commission.clone();
        if let Some(commission) = &commission {
            structured::extend(&mut update, json!({ META_COMMISSION: commission }));
        }
        let mut notice = session_notification(sid, update, meta);
        if let Some(line) = frame(&notice) {
            let about = RunLine {
                subagent,
                tag: commission.as_deref(),
                superseded,
            };
            self.send_line_of_run(sid, run, &line, notice.params.as_mut(), about, wanted);
        }
    }

    /// Sends the extension notification `method` of session run `run` as
    /// [`Self::run_update`] sends that run's output: it skips the connections
    /// whose replay held the run, waits behind a replay being read, and is
    /// kept for those that attach before storage holds the run.
    pub(crate) fn run_notice(&self, sid: &SessionId, run: u64, method: &str, params: Value) {
        let notice = Notification {
            method: Arc::from(method),
            params: Some(params),
        };
        if let Some(line) = frame(notice) {
            self.send_line_of_run(
                sid,
                Some(run),
                &line,
                None,
                RunLine::default(),
                |_, member| member.missed(run),
            );
        }
    }

    fn send_line_of_run(
        &self,
        sid: &SessionId,
        run: Option<u64>,
        line: &Line,
        notice: Option<&mut AgentNotification>,
        about: RunLine<'_>,
        wanted: impl Fn(ConnectionId, &Member) -> bool,
    ) {
        let mut audience = locked(&self.0);
        if let Some(run) = run {
            audience.keep(run, line, about.superseded.clone(), notice);
        }
        let retained = Retained::replayed_if(run.is_some() && audience.buffer.is_some());
        let unshown = audience.deliver_transcript(line, retained, &about, wanted);
        audience.tell_unshown(sid, &unshown);
    }

    /// Sends the `_caudra/event` notice `params`, the `shellOutput` of the
    /// call `call` running in session run `run`, as [`Self::run_notice`]
    /// sends that run's output, tagged with the commission the session works
    /// on. Only the call's latest is kept for those that attach, until it is
    /// done or its run ended.
    pub(crate) fn call_tail(&self, call: &str, run: u64, params: Value) {
        self.tell_tail(call, Some(run), None, params);
    }

    /// Sends the `_caudra/event` notice `params`, the `taskOutput` of the
    /// background shell run `invocation`, of no session run, to every
    /// connection, or to those reading child sessions that know `subagent`
    /// where its shell is the subagent's. Only the shell's latest is kept for
    /// those that attach, while it runs.
    pub(crate) fn task_tail(&self, invocation: &str, subagent: Option<&str>, params: Value) {
        self.tell_tail(invocation, None, subagent, params);
    }

    fn tell_tail(&self, key: &str, run: Option<u64>, subagent: Option<&str>, params: Value) {
        let superseded = Superseded::of(&params);
        let Some(line) = frame(Notification {
            method: Arc::from(structured::EVENT_METHOD),
            params: Some(params),
        }) else {
            return;
        };
        let mut audience = locked(&self.0);
        let tail = Tail {
            key: key.to_owned(),
            run,
            subagent: subagent.map(str::to_owned),
            tag: run.and_then(|_| audience.commission.clone()),
            line,
        };
        audience.tell_tail(tail, superseded);
    }

    /// The call `call` is done: those that attach are no longer sent what it
    /// or a call nested in it printed last.
    pub(crate) fn shell_done(&self, call: &str) {
        if let Some(buffer) = locked(&self.0).buffer.as_mut() {
            buffer.call_done(call);
        }
    }

    /// Keeps the background shells' latest output only of the invocations
    /// `running` names.
    pub(crate) fn task_outputs_running(&self, running: impl Fn(&str) -> bool) {
        if let Some(buffer) = locked(&self.0).buffer.as_mut() {
            buffer.keep_task_tails(running);
        }
    }

    /// Withdraws a request the client was asked, which it may still be showing.
    pub(crate) fn cancel_request(&self, id: i64) {
        let Some(line) = cancel_notice(id) else {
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

    pub(crate) fn refuse_answer(
        &self,
        sid: &SessionId,
        id: i64,
        from: ConnectionId,
        kind: &str,
        message: &str,
    ) -> bool {
        let Some(line) = frame(Notification {
            method: Arc::from(REQUEST_REFUSED),
            params: Some(json!({
                "sessionId": sid,
                "requestId": id,
                "kind": kind,
                "message": message,
            })),
        }) else {
            return false;
        };
        let mut audience = locked(&self.0);
        let Audience { members, asks, .. } = &mut *audience;
        let Some(Ask::Open {
            sent_to,
            replaced,
            request,
            forms,
            ..
        }) = asks.get_mut(&id)
        else {
            return false;
        };
        if !sent_to.contains(&from) {
            return false;
        }
        if let Some(member) = members.get(&from) {
            member.queue.push_line(&line, false);
            // The client already completed this RPC, so give it a new answer callback.
            if let Some(request) = asked_line(request, forms, from, member)
                && matches!(member.queue.push_line(request, false), Pushed::StandIn)
            {
                replaced.insert(from);
            }
        }
        true
    }

    /// Names the commission `span` opens on every update sent from now on, or
    /// none once `span` ends it, and tells every connection that watches it of the marker.
    pub(crate) fn commission_span(&self, sid: &SessionId, span: &CommissionSpan) {
        self.working_on(Some(span));
        let Some(line) = frame(Notification {
            method: Arc::from(COMMISSION_SPAN_METHOD),
            params: Some(span_notice(sid, span)),
        }) else {
            return;
        };
        let tag = span.commission.to_string();
        locked(&self.0).deliver_tagged(&line, false, Some(&tag), |_, _| true);
    }

    /// Names on every update sent from now on the commission `opened` opens,
    /// as a snapshot of the session tells it.
    pub(crate) fn working_on(&self, opened: Option<&CommissionSpan>) {
        locked(&self.0).commission = opened
            .filter(|span| span.kind.opens())
            .map(|span| span.commission.to_string());
    }

    /// An extension notification, whose method starts with `_`.
    pub(crate) fn notify_ext(&self, method: &str, params: Value) {
        let Some(line) = frame(Notification {
            method: Arc::from(method),
            params: Some(params),
        }) else {
            return;
        };
        locked(&self.0).deliver(&line, false, |_, _| true);
    }

    /// Sends the `_caudra/event` notice `params` of what the session's request waits for, keeping
    /// it for those that attach while it `stands`. A `delay` is told to the activity sink too.
    pub(crate) fn request_wait(&self, params: Value, stands: bool, delay: Option<RequestDelay>) {
        self.notify_ext(structured::EVENT_METHOD, params.clone());
        let mut audience = locked(&self.0);
        audience.request_wait = stands.then(|| StandingWait {
            params,
            told_at: Instant::now(),
            delay,
        });
        audience.tell_activity();
    }

    /// What stalls the main agent, or `subagent`, `None` once its provider answers again.
    pub(crate) fn provider_stalled(&self, subagent: Option<&str>, stall: Option<&ProviderStall>) {
        let mut audience = locked(&self.0);
        if let Some(activity) = audience.activity.as_mut() {
            activity.stalled(subagent, stall);
            audience.tell_activity();
        }
    }

    pub(crate) fn notify_structured(&self, method: &str, params: Value) {
        let Some(line) = frame(Notification {
            method: Arc::from(method),
            params: Some(params),
        }) else {
            return;
        };
        locked(&self.0).deliver(&line, false, |_, member| member.queue.is_structured());
    }

    /// Sends what [`Self::notify_ext`] does to the connections `reach` names, except those an
    /// announcement already showed `revision` or a newer one, so each change reaches a client
    /// once however many paths announce it, and a late one never shows an older queue. Every
    /// queue in a process draws its revisions from one counter, so a queue that replaced
    /// another, after a runtime swap or a reload, still announces above it.
    pub(crate) fn notify_queue(
        &self,
        revision: u64,
        reach: QueueReach,
        method: &str,
        params: Value,
    ) {
        let Some(line) = frame(Notification {
            method: Arc::from(method),
            params: Some(params),
        }) else {
            return;
        };
        let mut audience = locked(&self.0);
        let mut told = BTreeSet::new();
        for (&id, member) in &mut audience.members {
            let meant = reach == QueueReach::Everyone || member.queue.is_structured();
            if meant && member.queue_revision.is_none_or(|shown| shown < revision) {
                member.queue_revision = Some(revision);
                told.insert(id);
            }
        }
        if !told.is_empty() {
            audience.deliver(&line, false, |id, _| told.contains(&id));
        }
    }

    /// Counts each connection keeping task guidance queues present to `registry`, the
    /// session's, while it is attached, those attaching later too.
    pub(crate) fn attend_task_guidance(&self, registry: &TaskGuidance) {
        let mut audience = locked(&self.0);
        for member in audience.members.values_mut() {
            member.attend(Some(registry));
        }
        audience.task_guidance = Some(registry.clone());
    }

    /// Tells each connection keeping task guidance queues how `change` left a task's queue of
    /// session `sid`, unless it was told that revision or a newer one. An end is told at the
    /// revision last told too. What a task ended without reading of a user's goes only to the
    /// connection whose controller sent it, and is logged when that controller detached
    /// after the end took it, since nothing else can take it back.
    pub(crate) fn notify_task_queue(&self, sid: &SessionId, change: &TaskGuidanceChange) {
        let revision = (change.listing.revision, change.ended);
        let mut audience = locked(&self.0);
        let keepers = || {
            audience
                .members
                .iter()
                .filter(|(_, member)| member.asks.task_queue)
        };
        let unheard: Vec<String> = change
            .withdrawn
            .iter()
            .filter(|guidance| {
                guidance
                    .to
                    .is_some_and(|to| keepers().all(|(_, member)| member.controller.id != to))
            })
            .map(|guidance| guidance.id.to_string())
            .collect();
        if !unheard.is_empty() {
            warn!(
                session_id = %sid,
                task_id = %change.task_id,
                withdrawn = ?unheard,
                "dropped guidance a task ended without reading, whose author detached"
            );
        }
        let told: Vec<(ConnectionId, Option<ControllerId>)> = keepers()
            .filter(|(_, member)| {
                member
                    .task_revisions
                    .get(&change.task_id)
                    .is_none_or(|shown| *shown < revision)
            })
            .map(|(&id, member)| {
                let controller = member.controller.id;
                let author = change
                    .withdrawn
                    .iter()
                    .any(|guidance| guidance.to == Some(controller));
                (id, author.then_some(controller))
            })
            .collect();
        let mut lines: Vec<(Option<ControllerId>, Line)> = Vec::new();
        for &(_, to) in &told {
            if lines.iter().any(|(shown, _)| *shown == to) {
                continue;
            }
            let Some(line) = frame(Notification {
                method: Arc::from(TASK_QUEUE_CHANGED),
                params: Some(task_queue::changed(sid, change, to)),
            }) else {
                return;
            };
            lines.push((to, line));
        }
        for (id, to) in told {
            let Some((_, line)) = lines.iter().find(|(shown, _)| *shown == to) else {
                continue;
            };
            if let Some(member) = audience.members.get_mut(&id) {
                member
                    .task_revisions
                    .insert(change.task_id.clone(), revision);
            }
            audience.deliver(line, false, |member, _| member == id);
        }
    }

    /// Sends the extension notification `method`, the `frame` of
    /// `subagent`, to the connections that read child sessions, as
    /// [`Self::show_child`] does.
    pub(crate) fn child_notice(
        &self,
        subagent: &str,
        frame: ChildFrame,
        method: &str,
        params: Value,
    ) {
        self.show_subagent(subagent, frame, Some((method, params)), None);
    }

    /// Shows the `frame` of `subagent`, as [`Self::show_child`] does: the
    /// extension notification `notice` to the connections that read child
    /// sessions, and the ACP update `standard` to those that read ACP
    /// subagent sessions.
    pub(crate) fn show_subagent(
        &self,
        subagent: &str,
        frame: ChildFrame,
        notice: Option<(&str, Value)>,
        standard: Option<(&SessionId, SessionUpdate, Option<Meta>)>,
    ) {
        let lines = ChildLines {
            sessions: notice.and_then(|(method, params)| {
                self::frame(Notification {
                    method: Arc::from(method),
                    params: Some(params),
                })
            }),
            standard: standard.and_then(|(sid, update, meta)| {
                self::frame(session_notification(sid, update, meta))
            }),
            projected: None,
        };
        self.show_child(subagent, frame, &lines);
    }

    /// Sends `lines`, which show `subagent` as it now stands, to every
    /// connection that knows it, an announcement to every connection, each
    /// the line its view of child work reads, and keeps them for those
    /// that attach later, which storage would never show the subagent. A
    /// subagent's events name no session run, so it belongs to the latest
    /// one when it is announced.
    fn show_child(&self, subagent: &str, frame: ChildFrame, lines: &ChildLines) {
        let mut audience = locked(&self.0);
        let announced = matches!(frame, ChildFrame::Announced);
        let retained = Retained::replayed_if(audience.buffer.is_some());
        audience.deliver_child(lines, retained, subagent, None, |member| {
            announced || member.knows(subagent)
        });
        if !matches!(frame, ChildFrame::Progressed) {
            for member in audience.members.values_mut() {
                member.strangers.remove(subagent);
            }
        }
        let run = audience.run;
        if let Some(buffer) = audience.buffer.as_mut() {
            buffer.keep_child(subagent, frame, run, lines);
            if buffer.children.unkept.contains_key(subagent) {
                buffer.live.remove(subagent);
            }
        }
    }

    /// Sends `update` of the child session `sid`, which shows what
    /// `subagent` does, to the connections that know the subagent, and to
    /// those that read its calls on the parent's transcript a call of it
    /// as `projection` shows it there. No session run holds it, so it is
    /// kept for no connection attaching later, whatever run the subagent's
    /// event came in.
    pub(crate) fn subagent_update(
        &self,
        subagent: &str,
        sid: &SessionId,
        update: SessionUpdate,
        projection: Option<Projection<'_>>,
    ) {
        let projection = projection.filter(|_| {
            matches!(
                update,
                SessionUpdate::ToolCall(_) | SessionUpdate::ToolCallUpdate(_)
            )
        });
        let child_line = OnceCell::new();
        let projected_line = OnceCell::new();
        let child = || {
            child_line
                .get_or_init(|| frame(session_notification(sid, update.clone(), None)))
                .clone()
        };
        let projected = || {
            projected_line
                .get_or_init(|| {
                    projection
                        .as_ref()
                        .and_then(|projection| projected_frame(&update, subagent, projection))
                })
                .clone()
        };
        let reads = |audience: &Audience| {
            let [sessions, standard, projects] = ChildView::ALL.map(|view| audience.reads(view));
            (sessions, standard, projects, audience.keeps_live(subagent))
        };
        let plain = plain_only(&update);
        let everywhere = structured::for_every_client(&update);
        let standard_line = OnceCell::new();
        let standard_child = || match &everywhere {
            Some(shown) => standard_line
                .get_or_init(|| frame(session_notification(sid, shown.clone(), None)))
                .clone(),
            None => child(),
        };
        let (sessions, standard, projects, keeps) = reads(&locked(&self.0));
        if sessions || keeps {
            child();
        }
        if standard {
            standard_child();
        }
        if projects {
            projected();
        }
        let mut audience = locked(&self.0);
        let (sessions, standard, projects, keeps) = reads(&audience);
        let lines = ChildLines {
            sessions: sessions.then(child).flatten(),
            standard: standard.then(standard_child).flatten(),
            projected: projects.then(projected).flatten(),
        };
        let started = match &update {
            SessionUpdate::ToolCall(call) => Some(call.tool_call_id.to_string()),
            _ => None,
        };
        let shown_start = started.as_deref().filter(|_| !plain);
        let call = match &update {
            SessionUpdate::ToolCallUpdate(call) => Some(call.tool_call_id.to_string()),
            _ => None,
        };
        let retained = audience.live_retained(subagent);
        let superseded = Superseded::content(&update);
        if keeps
            && !plain
            && let Some(line) = child()
        {
            let frame = LiveFrame {
                starts: shown_start,
                about: call.as_deref(),
                superseded: superseded.clone(),
            };
            audience.keep_live(subagent, &line, frame);
        }
        if let Some(started) = shown_start {
            for member in audience.members.values_mut() {
                if member.knows(subagent)
                    && !member.waits_for(subagent)
                    && let Some(calls) = member.child_calls.get_mut(subagent)
                {
                    calls.insert(started.to_owned());
                }
            }
        }
        let unshown = audience.deliver_child(&lines, retained, subagent, superseded, |member| {
            member.shows_call(subagent, call.as_ref())
        });
        if let Some(started) = started.filter(|_| lines.projected.is_some()) {
            let shown = projected_id(subagent, &started);
            for (id, member) in &mut audience.members {
                if member.child_view == ChildView::Projected
                    && member.sees(None)
                    && !member.boundary
                    && member.shows_call(subagent, None)
                    && !unshown.contains(&(*id, ChildView::Projected))
                {
                    member
                        .projected_calls
                        .entry(subagent.to_owned())
                        .or_default()
                        .insert(shown.clone());
                }
            }
        }
        for view in ChildView::ALL {
            let shown_on = match (&projection, view) {
                (Some(projection), ChildView::Projected) => projection.parent,
                _ => sid,
            };
            let missed: Vec<ConnectionId> = unshown
                .iter()
                .filter(|(_, missed)| *missed == view)
                .map(|(id, _)| *id)
                .collect();
            audience.tell_unshown(shown_on, &missed);
        }
    }

    pub(crate) fn sessions_child_started(&self, subagent: &str) {
        let mut audience = locked(&self.0);
        audience.session_children.insert(subagent.to_owned());
        audience.restart_live_child(subagent);
    }

    /// Sends the extension notification `method` about what `subagent`
    /// does to the connections that read child sessions and know it, and
    /// keeps it for those that join while the subagent runs.
    pub(crate) fn subagent_notice(&self, subagent: &str, method: &str, params: Value) {
        {
            let audience = locked(&self.0);
            if !audience.reads(ChildView::Sessions) && !audience.keeps_live(subagent) {
                return;
            }
        }
        let call = params
            .get("event")
            .filter(|event| event["type"] != structured::TOOL_PENDING)
            .and_then(|event| event.get("toolCallId").or_else(|| event.get("id")))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let superseded = Superseded::of(&params);
        let Some(line) = frame(Notification {
            method: Arc::from(method),
            params: Some(params),
        }) else {
            return;
        };
        let mut audience = locked(&self.0);
        let retained = audience.live_retained(subagent);
        let frame = LiveFrame {
            about: call.as_deref(),
            superseded: superseded.clone(),
            ..LiveFrame::default()
        };
        audience.keep_live(subagent, &line, frame);
        let lines = ChildLines {
            sessions: Some(line),
            ..ChildLines::default()
        };
        audience.deliver_child(&lines, retained, subagent, superseded, |member| {
            member.shows_call(subagent, call.as_ref())
        });
    }

    /// Sends the extension notification `method` to the connections whose
    /// view of child work is one of `views`.
    pub(crate) fn notify_views(&self, method: &str, params: Value, views: &[ChildView]) {
        let Some(line) = frame(Notification {
            method: Arc::from(method),
            params: Some(params),
        }) else {
            return;
        };
        locked(&self.0).deliver(&line, false, |_, member| views.contains(&member.child_view));
    }

    /// `subagent` started a message: those waiting for one are shown it,
    /// and what it streams is kept afresh for those joining later.
    pub(crate) fn sessions_message_started(&self, subagent: &str) {
        let mut audience = locked(&self.0);
        if audience.session_children.contains(subagent) {
            audience.restart_live_child(subagent);
        }
        for member in audience.members.values_mut() {
            if member.waiting_children.remove(subagent) {
                member
                    .child_calls
                    .insert(subagent.to_owned(), HashSet::new());
            }
        }
    }

    pub(crate) fn sessions_child_ended(&self, subagent: &str) {
        let mut audience = locked(&self.0);
        audience.session_children.remove(subagent);
        if let Some(buffer) = audience.buffer.as_mut() {
            buffer.live.remove(subagent);
        }
        for member in audience.members.values_mut() {
            member.waiting_children.remove(subagent);
            member.child_calls.remove(subagent);
            member.projected_calls.remove(subagent);
        }
    }

    pub(crate) fn sessions_ended(&self) {
        locked(&self.0).clear_session_children();
    }

    /// Sends `update`, which changes what the open requests `asks` show, as
    /// [`Self::session_update`] does, or as [`Self::subagent_update`] does
    /// for `subagent`, and asks each as `amended` from then on, so whoever
    /// attaches is asked what it shows now. A browser asked one keeps its
    /// card until it is asked again, so each connection with a line limit
    /// asked one is sent it again under its id, as it takes it. One sent a
    /// stand-in, or nothing, was not shown what it would approve and answers
    /// as one sent a stand-in. Stdio is not asked again, so an ACP client is
    /// never sent two requests under one id. A connection that reads a
    /// subagent's calls on the parent's transcript, session `projected`
    /// names, is shown and asked the form for the call it was asked on, of
    /// the forms `projected` holds, where it holds any.
    pub(crate) fn amend_asks(
        &self,
        asks: &[i64],
        (sid, update, amended): (&SessionId, SessionUpdate, &AgentRequest),
        projected: Option<(&SessionId, &[ProjectedAmendment])>,
        subagent: Option<&str>,
    ) {
        let replaces = Superseded::content(&update);
        let Some(line) = frame(session_notification(sid, update, None)) else {
            return;
        };
        let reframe = |ask: i64, amended: &AgentRequest| {
            frame(Request {
                id: RequestId::Number(ask),
                method: Arc::from(amended.method()),
                params: Some(amended),
            })
        };
        let forms = |line: &dyn Fn(&ProjectedAmendment) -> Option<Line>| {
            projected.map(|(_, forms)| {
                forms
                    .iter()
                    .filter_map(|form| {
                        line(form).map(|line| ProjectedLine {
                            call: form.call.clone(),
                            line,
                        })
                    })
                    .collect()
            })
        };
        let reframed: Vec<(i64, Option<AskLines>)> = asks
            .iter()
            .map(|&ask| {
                let request = reframe(ask, amended).map(|line| AskLines {
                    line,
                    projected: forms(&|form| reframe(ask, &form.request)),
                });
                (ask, request)
            })
            .collect();
        let shown = AskLines {
            line,
            projected: forms(&|form| {
                let (parent, _) = projected?;
                frame(session_notification(parent, form.update.clone(), None))
            }),
        };
        self.amend(&shown, sid, &reframed, subagent, replaces);
    }

    /// Sends `shown` as [`Self::amend_asks`] does, each connection the form
    /// of it for the call it was asked on, and asks each of `asks` as its
    /// line from then on, or only as a stand-in where it has none. One whose
    /// line is the request as it is asked already is left as it is, and
    /// nobody is asked it again. What `subagent` streamed since its latest
    /// message started takes the change in place of what it `replaces`, so
    /// a connection joining is shown the card as it stands.
    fn amend(
        &self,
        shown: &AskLines,
        sid: &SessionId,
        asks: &[(i64, Option<AskLines>)],
        subagent: Option<&str>,
        replaces: Option<Superseded>,
    ) {
        let mut audience = locked(&self.0);
        if audience.closed {
            return;
        }
        let retained = subagent.map_or(Retained::Nowhere, |subagent| {
            audience.live_retained(subagent)
        });
        if let Some(subagent) = subagent {
            let frame = LiveFrame {
                superseded: replaces,
                ..LiveFrame::default()
            };
            audience.keep_live(subagent, &shown.line, frame);
        }
        let tag = subagent
            .is_none()
            .then(|| audience.commission.clone())
            .flatten();
        let reading: BTreeMap<ConnectionId, Line> = audience
            .members
            .iter()
            .filter(|(_, member)| subagent.is_none_or(|subagent| member.knows(subagent)))
            .filter_map(|(&id, member)| {
                let form = asks
                    .iter()
                    .find_map(|(ask, _)| match audience.asks.get(ask) {
                        Some(Ask::Open { forms, .. }) => forms.get(&id).copied(),
                        _ => None,
                    })
                    .or_else(|| shown.form_for(member));
                shown
                    .of(member.child_view, form)
                    .map(|line| (id, Arc::clone(line)))
            })
            .collect();
        let about = RunLine {
            subagent,
            tag: tag.as_deref(),
            superseded: None,
        };
        let mut unshown = Vec::new();
        for line in shown.lines() {
            unshown.extend(
                audience.deliver_transcript(line, retained, &about, |id, _| {
                    reading.get(&id).is_some_and(|read| Arc::ptr_eq(read, line))
                }),
            );
        }
        let Audience {
            members,
            asks: open,
            ..
        } = &mut *audience;
        for (ask, reframed) in asks {
            let Some(Ask::Open {
                sent_to,
                replaced,
                request,
                forms,
                stand_in_only,
                ..
            }) = open.get_mut(ask)
            else {
                continue;
            };
            if reframed.as_ref() == Some(&*request) {
                continue;
            }
            *stand_in_only = reframed.is_none();
            match reframed {
                Some(reframed) => *request = reframed.clone(),
                None => {
                    *request = request.map(|line| {
                        shape::standing_in(line).map_or_else(|| Arc::clone(line), Line::from)
                    });
                }
            }
            let resent: Vec<(ConnectionId, &Member)> = sent_to
                .iter()
                .filter(|id| !replaced.contains(id))
                .filter_map(|id| members.get(id).map(|member| (*id, member)))
                .filter(|(_, member)| member.queue.limited())
                .collect();
            for (id, member) in resent {
                let Some(line) = asked_line(request, forms, id, member) else {
                    continue;
                };
                let pushed = member.queue.push_line(line, false);
                if pushed != Pushed::Queued || *stand_in_only {
                    replaced.insert(id);
                }
            }
        }
        audience.tell_unshown(sid, &unshown);
    }

    pub(crate) fn notify(&self, notification: AgentNotification) {
        self.send(Notification {
            method: Arc::from(notification.method()),
            params: Some(notification),
        });
    }

    /// Opens the turn prompt `prompt_id` started, telling every connection
    /// but `shown_by`, which shows it from its own prompt.
    pub(crate) fn turn_started(
        &self,
        sid: &SessionId,
        shown_by: Option<ConnectionId>,
        prompt_id: &str,
    ) {
        let Some(started) = frame(turn_notice(TURN_STARTED_METHOD, sid, prompt_id, None)) else {
            return;
        };
        let mut audience = locked(&self.0);
        audience.told_unshown.clear();
        audience.deliver(&started, false, |id, _| shown_by != Some(id));
        audience.turn = Some(OpenTurn {
            shown_by,
            session: sid.clone(),
            prompt_id: prompt_id.to_owned(),
            started,
        });
        audience.tell_activity();
    }

    /// Closes the open turn, telling every connection but the one that shows
    /// it from its own prompt how that prompt was answered.
    pub(crate) fn turn_ended(&self, end: &Result<StopReason, AcpError>) {
        let mut audience = locked(&self.0);
        audience.told_unshown.clear();
        audience.request_over();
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
            audience.deliver(&ended, false, |id, _| turn.shown_by != Some(id));
        }
    }

    /// Asks every attached connection that renders `rendering`, and each
    /// that attaches before it is answered, each introduced first to the
    /// `subagent` asking it if it never was. The ask is registered and sent
    /// under both locks, pending first as a turn takes them, so no answer can
    /// race past it and no withdrawal can fall between the two. Undeliverable
    /// where it reaches no connection and none could take it.
    pub(crate) fn ask(
        &self,
        pending: &PendingState,
        kind: AskKind,
        rendering: Rendering,
        request: AgentRequest,
        subagent: Option<&str>,
    ) -> Result<i64, Undeliverable> {
        self.ask_viewed(pending, kind, rendering, request, None, subagent)
    }

    /// [`Self::ask`], asking a connection that reads a subagent's calls on
    /// the parent's transcript in one of the `projected` forms in its place,
    /// best first, each on the call it names: the first on a call it was
    /// sent the start of, else the last. No form asks it nothing.
    pub(crate) fn ask_viewed(
        &self,
        pending: &PendingState,
        kind: AskKind,
        rendering: Rendering,
        request: AgentRequest,
        projected: Option<Vec<(String, AgentRequest)>>,
        subagent: Option<&str>,
    ) -> Result<i64, Undeliverable> {
        let id = next_request_id();
        let method: Arc<str> = Arc::from(request.method());
        let framed = |request: AgentRequest| {
            frame(Request {
                id: RequestId::Number(id),
                method: Arc::from(request.method()),
                params: Some(request),
            })
        };
        let line = framed(request).ok_or(Undeliverable)?;
        let request = AskLines {
            projected: projected.map(|forms| {
                forms
                    .into_iter()
                    .filter_map(|(call, request)| {
                        framed(request).map(|line| ProjectedLine { call, line })
                    })
                    .collect()
            }),
            line,
        };
        let mut owed = locked(pending);
        let mut audience = locked(&self.0);
        let Audience {
            members,
            asks,
            buffer,
            closed,
            ..
        } = &mut *audience;
        let children = buffer.as_ref().map(|buffer| &buffer.children);
        let asked = |member: &Member| {
            !*closed
                && !member.boundary
                && member.observer.is_none()
                && member.asks.renders(rendering)
        };
        let mut forms = BTreeMap::new();
        let chosen: BTreeMap<ConnectionId, Line> = members
            .iter()
            .filter(|(_, member)| asked(member))
            .filter_map(|(&connection, member)| {
                asked_line(&request, &mut forms, connection, member)
                    .map(|line| (connection, Arc::clone(line)))
            })
            .collect();
        let shaped: Vec<Shaped<'_>> = request
            .lines()
            .map(|line| {
                Shaped::live(
                    line,
                    chosen
                        .iter()
                        .filter(|(_, chosen)| Arc::ptr_eq(chosen, line))
                        .filter_map(|(connection, _)| members.get(connection))
                        .map(|member| &member.queue),
                )
            })
            .collect();
        let mut sent_to = BTreeSet::new();
        let mut replaced = BTreeSet::new();
        let mut undeliverable = 0_usize;
        for (&connection, member) in members.iter_mut() {
            let Some(shaped) = chosen.get(&connection).and_then(|chosen| {
                request
                    .lines()
                    .position(|line| Arc::ptr_eq(line, chosen))
                    .map(|at| &shaped[at])
            }) else {
                continue;
            };
            member.introduce(subagent, children);
            match member.queue.push(shaped, false) {
                Pushed::Queued => {}
                Pushed::StandIn => {
                    replaced.insert(connection);
                }
                Pushed::Undeliverable => {
                    undeliverable += 1;
                    continue;
                }
                Pushed::CutOff => continue,
            }
            sent_to.insert(connection);
        }
        // Sent to none, it is cancelled where a connection that renders it
        // was there and could not be sent it, or where what routes it takes
        // more than any connection with a line limit takes, which no
        // browser attaching later could be sent either. Otherwise nobody who
        // could answer it was there, or every such connection was just cut
        // off: it waits for the next connection that attaches, as the
        // terminal waits for its user.
        let unroutable = || {
            !shaped[0]
                .routable()
                .unwrap_or_else(|| shape::routable(&request.line).is_some())
        };
        if rendering != Rendering::NativeQuestion
            && sent_to.is_empty()
            && (undeliverable > 0 || unroutable())
        {
            warn!(
                id,
                method = &*method,
                bytes = request.line.len(),
                connections = undeliverable,
                "settled as cancelled a request no connection could be sent"
            );
            return Err(Undeliverable);
        }
        asks.insert(
            id,
            Ask::Open {
                rendering,
                block: kind.block(),
                sent_to,
                replaced,
                request,
                forms,
                subagent: subagent.map(str::to_owned),
                stand_in_only: false,
            },
        );
        owed.asks.insert(id, kind);
        drop(owed);
        audience.tell_activity();
        Ok(id)
    }

    /// Takes `by`'s answer to `id`, which only a connection asked and not cut
    /// off since can give. The first answer settles the request, and every
    /// other connection asked is told it is resolved, as is `by` where its
    /// lines are limited: it may have been asked again under the same id,
    /// and the notice follows any such request still queued for it.
    pub(crate) fn answer(&self, pending: &PendingState, id: i64, by: ConnectionId) -> Answer {
        let mut owed = locked(pending);
        let mut audience = locked(&self.0);
        let reads = audience.members.get(&by).is_some_and(|member| {
            !member.boundary && member.observer.is_none() && !member.queue.cut_off()
        });
        let replaced = match audience.asks.get(&id) {
            Some(Ask::Answered) => return Answer::Late,
            Some(Ask::Open {
                rendering: Rendering::NativeQuestion,
                replaced,
                ..
            }) if replaced.contains(&by) => return Answer::NotAsked,
            Some(Ask::Open {
                sent_to, replaced, ..
            }) if reads && sent_to.contains(&by) => replaced.contains(&by),
            _ => return Answer::NotAsked,
        };
        let Some(kind) = owed.asks.remove(&id) else {
            return Answer::NotAsked;
        };
        drop(owed);
        if let Some(Ask::Open { sent_to, .. }) = audience.asks.insert(id, Ask::Answered) {
            let told = |connection: ConnectionId, member: &Member| {
                sent_to.contains(&connection) && (connection != by || member.queue.limited())
            };
            if let Some(resolved) = frame(Notification {
                method: Arc::from(REQUEST_RESOLVED_METHOD),
                params: Some(RequestResolved { request_id: id }),
            }) {
                audience.deliver(&resolved, false, |connection, member| {
                    member.child_view != ChildView::Standard && told(connection, member)
                });
            }
            if let Some(cancelled) = cancel_notice(id) {
                audience.deliver(&cancelled, false, |connection, member| {
                    member.child_view == ChildView::Standard && told(connection, member)
                });
            }
        }
        audience.tell_activity();
        Answer::First { kind, replaced }
    }

    /// Withdraws each of `ids` still asked of no connection, which is to be
    /// settled as cancelled, and gives what waits on each. Pending first, as
    /// [`Self::ask`] takes the locks.
    pub(crate) fn withdraw_unsent(
        &self,
        pending: &PendingState,
        ids: &[i64],
    ) -> Vec<(i64, AskKind)> {
        let mut owed = locked(pending);
        let mut audience = locked(&self.0);
        let withdrawn: Vec<(i64, AskKind)> = ids
            .iter()
            .filter_map(|id| {
                let unsent = matches!(
                    audience.asks.get(id),
                    Some(Ask::Open { sent_to, .. }) if sent_to.is_empty()
                );
                if !unsent {
                    return None;
                }
                audience.asks.remove(id);
                owed.asks.remove(id).map(|kind| (*id, kind))
            })
            .collect();
        drop(owed);
        if !withdrawn.is_empty() {
            audience.tell_activity();
        }
        withdrawn
    }

    /// Sends `_caudra/editor/save` request `id`, asking to save the files `params` names, to this
    /// connection when its client shows files in editors, and says whether it went out.
    pub(crate) fn ask_editors(&self, id: i64, params: Value) -> bool {
        let Some(line) = frame(Request {
            id: RequestId::Number(id),
            method: Arc::from(EDITOR_SAVE),
            params: Some(params),
        }) else {
            return false;
        };
        let audience = locked(&self.0);
        let keeps = |_: ConnectionId, member: &Member| {
            !member.boundary && member.sees(None) && member.asks.editor_saves
        };
        let unsent = audience.deliver(&line, false, keeps);
        !audience.closed
            && audience.members.iter().any(|(&connection, member)| {
                keeps(connection, member) && !unsent.contains(&connection)
            })
    }

    /// Sends `_caudra/apps/open` for app `name`, which session `sid` asked for, to the
    /// connections attached that open apps' UIs, and answers how many it reached.
    pub(crate) fn open_app(&self, sid: &SessionId, name: &str) -> usize {
        self.open_tab(
            APPS_OPEN_METHOD,
            json!({ "sessionId": sid, "name": name }),
            |asks| asks.apps_open,
        )
    }

    /// Sends `_caudra/computers/open` for terminal `terminal` of computer `computer` of linked
    /// machine `node`, which session `sid` asked for, to the connections attached that show
    /// computers' terminals, and answers how many it reached.
    pub(crate) fn open_computer_terminal(
        &self,
        sid: &SessionId,
        computer: &str,
        terminal: u64,
        node: Option<&str>,
    ) -> usize {
        self.open_tab(
            COMPUTERS_OPEN_METHOD,
            on_node(
                json!({ "sessionId": sid, "computer": computer, "terminal": terminal }),
                node,
            ),
            |asks| asks.computers_open,
        )
    }

    /// Sends `_caudra/computers/open` for the desktop of computer `computer` of linked machine
    /// `node`, which session `sid` asked for, to the connections attached that show computers'
    /// desktops, and answers how many it reached.
    pub(crate) fn open_computer_desktop(
        &self,
        sid: &SessionId,
        computer: &str,
        node: Option<&str>,
    ) -> usize {
        self.open_tab(
            COMPUTERS_OPEN_METHOD,
            on_node(
                json!({ "sessionId": sid, "computer": computer, "view": DESKTOP_VIEW }),
                node,
            ),
            |asks| asks.computer_desktops_open,
        )
    }

    fn open_tab(&self, method: &str, params: Value, wants: fn(&AskCaps) -> bool) -> usize {
        let Some(line) = frame(Notification {
            method: Arc::from(method),
            params: Some(params),
        }) else {
            return 0;
        };
        let audience = locked(&self.0);
        let keeps = |_: ConnectionId, member: &Member| {
            !member.boundary && member.sees(None) && wants(&member.asks)
        };
        let unsent = audience.deliver(&line, false, keeps);
        if audience.closed {
            return 0;
        }
        audience
            .members
            .iter()
            .filter(|&(&connection, member)| {
                keeps(connection, member) && !unsent.contains(&connection)
            })
            .count()
    }

    /// Drops `id` once nothing waits on its answer, so a late one is refused
    /// and no connection that attaches later is asked it.
    pub(crate) fn forget(&self, pending: &PendingState, id: i64) {
        let mut owed = locked(pending);
        owed.asks.remove(&id);
        let mut audience = locked(&self.0);
        if let Some(Ask::Open { sent_to, .. }) = audience.asks.remove(&id)
            && let Some(notice) = cancel_notice(id)
        {
            audience.deliver(&notice, false, |connection, _| {
                sent_to.contains(&connection)
            });
        }
        audience.tell_activity();
    }
}

/// Adds `member` and sends it every open request it renders, which it may
/// answer too, each subagent asking one introduced ahead of it. Names each
/// it could not be sent that no connection was sent and no other that
/// renders it and still reads could be, which nobody can answer.
fn admit(audience: &mut Audience, id: ConnectionId, mut member: Member) -> Vec<i64> {
    member.attend(audience.task_guidance.as_ref());
    member.meet_children(
        audience.unkept_children(),
        &audience.session_children,
        audience.buffer.as_ref().map(|buffer| &buffer.live),
    );
    audience.joined = true;
    let Audience {
        members,
        asks,
        buffer,
        ..
    } = audience;
    let children = buffer.as_ref().map(|buffer| &buffer.children);
    let mut unsent = Vec::new();
    for (&ask_id, ask) in asks.iter_mut() {
        if let Ask::Open { forms, .. } = ask {
            forms.remove(&id);
        }
        if let Ask::Open {
            rendering,
            sent_to,
            replaced,
            request,
            forms,
            subagent,
            stand_in_only,
            ..
        } = ask
            && member.observer.is_none()
            && member.asks.renders(*rendering)
            && let Some(line) = asked_line(request, forms, id, &member)
        {
            member.introduce(subagent.as_deref(), children);
            match member.queue.push_line(line, false) {
                Pushed::Queued if !*stand_in_only => {}
                Pushed::Queued | Pushed::StandIn => {
                    replaced.insert(id);
                }
                Pushed::Undeliverable => {
                    let rendered_elsewhere = members.values().any(|other| {
                        other.observer.is_none()
                            && other.asks.renders(*rendering)
                            && !other.queue.cut_off()
                    });
                    if *rendering != Rendering::NativeQuestion
                        && sent_to.is_empty()
                        && !rendered_elsewhere
                    {
                        unsent.push(ask_id);
                    }
                    continue;
                }
                Pushed::CutOff => continue,
            }
            sent_to.insert(id);
        }
    }
    members.insert(id, member);
    unsent
}

/// Whether `update` is one no structured client is sent.
fn plain_only(update: &SessionUpdate) -> bool {
    let meta = match update {
        SessionUpdate::ToolCall(call) => &call.meta,
        SessionUpdate::ToolCallUpdate(call) => &call.meta,
        _ => return false,
    };
    meta.as_ref()
        .and_then(|meta| meta.get(META_NAMESPACE))
        .and_then(|meta| meta.get(structured::PLAIN_ONLY))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// `update` of a call of `subagent` as the parent's transcript shows it,
/// with nothing only a client reading child sessions reads; `None` where
/// that leaves nothing to send.
fn projected_frame(
    update: &SessionUpdate,
    subagent: &str,
    projection: &Projection<'_>,
) -> Option<Line> {
    let shown = project(update.clone(), subagent, projection.label);
    let line = frame(session_notification(
        projection.parent,
        shown,
        projection.meta.clone(),
    ))?;
    match structured::legacy(&line) {
        Legacy::Unchanged => Some(line),
        Legacy::Stripped(stripped) => Some(stripped),
        Legacy::Dropped => None,
    }
}

fn frame(message: impl Serialize) -> Option<Line> {
    serde_json::to_string(&JsonRpcMessage::wrap(message))
        .map(Line::from)
        .inspect_err(|error| warn!(%error, "dropped an outbound message that does not serialize"))
        .ok()
}

fn cancel_notice(id: i64) -> Option<Line> {
    frame(Notification {
        method: Arc::from(CANCEL_REQUEST_METHOD),
        params: Some(CancelRequestNotification::new(RequestId::Number(id))),
    })
}

fn closed_frame(params: Value) -> Option<Line> {
    frame(Notification {
        method: Arc::from(SESSION_CLOSED_METHOD),
        params: Some(params),
    })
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

/// The params of the [`COMMISSION_SPAN_METHOD`] notice of `span` in session `sid`.
pub(crate) fn span_notice(sid: &SessionId, span: &CommissionSpan) -> Value {
    json!({
        "sessionId": sid,
        "commission": span.commission,
        "attempt": span.attempt,
        "kind": span.kind,
        "atMs": span.at_ms,
    })
}

/// The commission the session update `line` carries is tagged with.
fn line_commission(line: &str) -> Option<String> {
    let message: Value = serde_json::from_str(line).ok()?;
    message["params"]["update"]["_meta"][META_NAMESPACE][META_COMMISSION]
        .as_str()
        .map(str::to_owned)
}

/// The lines of a replay: each update, then the events it carried, the
/// decisions it hosts, the notices that follow it and, after the last of a
/// turn, the turn's totals, as the events a structured client reads them from.
pub(crate) fn replay_lines(sid: &SessionId, updates: Vec<SessionUpdate>) -> Vec<Line> {
    updates
        .into_iter()
        .flat_map(|mut update| {
            let carried = structured::take_carried(&mut update)
                .into_iter()
                .filter_map(|carried| {
                    let mut params =
                        json!({ "sessionId": sid, "runId": null, "event": carried.event });
                    if let Some(id) = carried.event_id {
                        params["eventId"] = json!(id);
                    }
                    frame(Notification {
                        method: Arc::from(structured::EVENT_METHOD),
                        params: Some(params),
                    })
                });
            frame(session_notification(sid, update, None))
                .into_iter()
                .chain(carried)
        })
        .collect()
}

pub(crate) fn next_request_id() -> i64 {
    NEXT_OUTGOING_REQUEST_ID.fetch_add(1, Ordering::Relaxed)
}

/// `params` naming linked machine `node` too, when it names one.
fn on_node(mut params: Value, node: Option<&str>) -> Value {
    if let Some(node) = node {
        params[NODE_FIELD] = node.into();
    }
    params
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::{slice, thread};

    use agent_client_protocol_schema::v1::{
        ContentBlock, ContentChunk, RequestPermissionRequest, TextContent, ToolCall,
        ToolCallContent, ToolCallId, ToolCallLocation, ToolCallStatus, ToolCallUpdate,
        ToolCallUpdateFields,
    };
    use caudra_agent::background::GuidanceAttachments;
    use caudra_agent::task_guidance::{GuidanceEnd, TaskGuidanceListing, WithdrawnGuidance};
    use caudra_agent::tools::native::plan::PlanTarget;
    use caudra_agent::{QueueDelivery, QueueItemId};
    use caudra_storage::commission_spans::SpanKind;
    use caudra_storage::id::{CommissionId, ItemId};
    use serde_json::json;
    use smol::future;
    use test_case::test_case;

    use super::child_states::{KEPT_CHILD_BYTES, KEPT_CHILDREN};
    use caudra_terminal_host::status::PaneState;

    use super::run_buffer::{MAX_KEPT_TAILS, RUN_BUFFER_BYTES, TAIL_MAX_FRAMES};
    use super::*;
    use crate::activity::{ActivityChange, SessionActivity};
    use crate::asks::REQUEST_PERMISSION_METHOD;
    use crate::elicitation::ReplyFormat;
    use crate::errors::{NOT_SERVED, session_ended};
    use crate::test_support::{guidance_input, hold_task, logged};
    use crate::{permissions, translate};

    const SESSION: &str = "session";
    const DEVICE: &str = "Pixel 8";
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
    const SHELL_CALL: &str = "shell-call";
    const NESTED_SHELL_CALL: &str = "shell-call:0";
    const SHELL_OUTPUT_EVENT: &str = "shellOutput";
    const TASK_OUTPUT_EVENT: &str = "taskOutput";
    const RUNNING_STATE: &str = "running";
    const BACKGROUND_CALL: &str = "background-shell-call";
    const BACKGROUND_TASK: &str = "background-shell-task";
    const FIRST_RUN: u64 = 7;
    const NEXT_RUN: u64 = FIRST_RUN + 1;
    const PLAN_FILE: &str = "/plans/plan.md";
    const PLAN_TEXT: &str = "1. Do the thing";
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
    const QUEUE_NOTICE: &str = "_caudra/queue/changed";
    const QUEUE_REVISION: &str = "revision";
    const GUIDED_TASK: &str = "toolu_guided";
    const AUTHORED_GUIDANCE: &str = "Skip the generated files.";
    const HOSTS_GUIDANCE: &str = "Then run the tests.";
    const REVISION: u64 = 5;
    /// Too short for a long call id, long enough for its stand-in.
    const BROWSER_LINE: usize = 1024;
    const BIG_BROWSER_LINE: usize = 64 * 1024;
    /// A budget a request of [`BROWSER_LINE`] fits, and a chunk of it does not.
    const SENT_BUDGET: usize = 4 * BROWSER_LINE;
    const LOCATION: &str = "/project/src/file-";
    const CAUTION: &str = "Decision engine caution: May delete files (91%).";
    const REJECT_KINDS: [&str; 2] = ["reject_once", "reject_always"];
    /// As deep as serde parses a value on its own, so a tool call wrapping
    /// it nests past that.
    const DEEP_INPUT_LEVELS: usize = 127;
    const APP_NAME: &str = "tracker";
    const COMPUTER_NAME: &str = "box";
    const TERMINAL_ID: u64 = 7;
    const NODE_ID: &str = "4b1d";
    const FORMS: AskCaps = AskCaps {
        form: true,
        url: false,
        questions_as_permission: false,
        plan_choice: false,
        task_queue: false,
        editor_saves: false,
        apps_open: false,
        computers_open: false,
        computer_desktops_open: false,
    };

    /// A queue change meant for structured clients reaches no plain one, each revision
    /// reaches a connection once, whichever path announces it first, and a late
    /// announcement of an older one reaches none.
    #[test]
    fn a_queue_revision_reaches_each_connection_once_and_plain_ones_only_when_meant_for_all() {
        let (plain, plain_frames) = Outbound::channel();
        let (structured, structured_frames) =
            Outbound::connection(ConnectionId::next(), usize::MAX, usize::MAX);
        structured.structured(true);
        let audience = plain.session();
        audience.join(&structured);
        for (revision, reach) in [
            (1, QueueReach::Structured),
            (1, QueueReach::Everyone),
            (2, QueueReach::Everyone),
            (2, QueueReach::Structured),
            (1, QueueReach::Everyone),
            (3, QueueReach::Structured),
        ] {
            audience.notify_queue(
                revision,
                reach,
                QUEUE_NOTICE,
                json!({ QUEUE_REVISION: revision }),
            );
        }
        let revisions = |frames: Vec<Frame>| -> Vec<Value> {
            frames
                .into_iter()
                .map(|frame| frame.message()["params"][QUEUE_REVISION].clone())
                .collect()
        };
        assert_eq!(
            revisions(plain_frames.drain().collect()),
            [json!(1), json!(2)]
        );
        assert_eq!(
            revisions(structured_frames.queue.drain().collect()),
            [json!(1), json!(2), json!(3)]
        );
    }

    fn open_app(audience: &Outbound) -> usize {
        audience.open_app(&sid(), APP_NAME)
    }

    fn open_computer_terminal(audience: &Outbound) -> usize {
        audience.open_computer_terminal(&sid(), COMPUTER_NAME, TERMINAL_ID, None)
    }

    fn open_computer_desktop(audience: &Outbound) -> usize {
        audience.open_computer_desktop(&sid(), COMPUTER_NAME, None)
    }

    fn open_linked_computer_desktop(audience: &Outbound) -> usize {
        audience.open_computer_desktop(&sid(), COMPUTER_NAME, Some(NODE_ID))
    }

    #[test_case(
        open_app,
        APPS_OPEN_METHOD,
        json!({ "sessionId": SESSION, "name": APP_NAME }) ;
        "an_app"
    )]
    #[test_case(
        open_computer_terminal,
        COMPUTERS_OPEN_METHOD,
        json!({ "sessionId": SESSION, "computer": COMPUTER_NAME, "terminal": TERMINAL_ID }) ;
        "a_computer_terminal"
    )]
    #[test_case(
        open_computer_desktop,
        COMPUTERS_OPEN_METHOD,
        json!({ "sessionId": SESSION, "computer": COMPUTER_NAME, "view": DESKTOP_VIEW }) ;
        "a_computer_desktop"
    )]
    #[test_case(
        open_linked_computer_desktop,
        COMPUTERS_OPEN_METHOD,
        json!({ "sessionId": SESSION, "computer": COMPUTER_NAME, "view": DESKTOP_VIEW, "node": NODE_ID }) ;
        "a_linked_machines_computer_desktop"
    )]
    fn a_tab_opens_only_on_connections_that_open_it(
        open: fn(&Outbound) -> usize,
        method: &str,
        params: Value,
    ) {
        let (opener, opener_frames) = Outbound::channel();
        let (plain, plain_frames) =
            Outbound::connection(ConnectionId::next(), usize::MAX, usize::MAX);
        plain.renders(&AskCaps::default());
        let audience = opener.session();
        audience.join(&plain);
        assert_eq!(open(&audience), 1);
        let opened: Vec<Value> = opener_frames
            .drain()
            .map(|frame| frame.message())
            .filter(|message| message["method"] == method)
            .map(|mut message| message["params"].take())
            .collect();
        assert_eq!(opened, [params]);
        assert!(
            plain_frames
                .queue
                .drain()
                .all(|frame| frame.message()["method"] != method)
        );
    }

    /// A connection that keeps task guidance queues where `task_queue`, and what reaches it.
    fn keeping_task_queues(task_queue: bool) -> (ConnectionId, Outbound, Receiver<Frame>) {
        let id = ConnectionId::next();
        let (outbound, frames) = Outbound::connection(id, usize::MAX, usize::MAX);
        outbound.structured(true);
        outbound.renders(&AskCaps {
            task_queue,
            ..AskCaps::default()
        });
        (id, outbound, frames.queue)
    }

    fn task_change(
        revision: u64,
        ended: bool,
        withdrawn: Vec<WithdrawnGuidance>,
    ) -> TaskGuidanceChange {
        TaskGuidanceChange {
            task_id: GUIDED_TASK.into(),
            listing: TaskGuidanceListing {
                revision,
                items: Vec::new(),
                delivery: QueueDelivery::Separate,
            },
            withdrawn,
            ended,
        }
    }

    fn withdrawn_to(text: &str, to: Option<ControllerId>) -> WithdrawnGuidance {
        WithdrawnGuidance {
            id: QueueItemId::new(),
            text: text.into(),
            paste_ranges: Vec::new(),
            attachments: GuidanceAttachments::default(),
            to,
        }
    }

    /// The `_caudra/task/queue/changed` params that reached `frames`.
    fn told_task_queues(frames: &Receiver<Frame>) -> Vec<Value> {
        frames
            .drain()
            .map(|frame| frame.message())
            .filter(|message| message["method"] == TASK_QUEUE_CHANGED)
            .map(|mut message| message["params"].take())
            .collect()
    }

    /// Each revision of a task's queue reaches every connection keeping task queues once,
    /// whichever path tells it first, a late older one none, and a plain connection nothing.
    #[test]
    fn a_task_queue_change_reaches_each_capable_connection_once_per_revision() {
        let (_, plain, plain_frames) = keeping_task_queues(false);
        let audience = plain.session();
        let keepers = [true, true].map(|_| {
            let (_, keeper, frames) = keeping_task_queues(true);
            audience.join(&keeper);
            frames
        });

        for revision in [1, 1, 2, 1, 3] {
            audience.notify_task_queue(
                &SessionId::from(SESSION),
                &task_change(revision, false, Vec::new()),
            );
        }

        assert!(told_task_queues(&plain_frames).is_empty());
        for frames in &keepers {
            let revisions: Vec<Value> = told_task_queues(frames)
                .into_iter()
                .map(|params| params[QUEUE_REVISION].clone())
                .collect();
            assert_eq!(revisions, [json!(1), json!(2), json!(3)]);
        }
    }

    /// Guidance a task handed back to an author that detached before it was told is logged
    /// by its id, since no connection can take it back any more.
    #[test_case(false => false ; "attached")]
    #[test_case(true => true ; "detached")]
    fn withdrawn_guidance_whose_author_detached_is_logged(detaches: bool) -> bool {
        let (_, host, _) = keeping_task_queues(true);
        let audience = host.session();
        let (author, keeper, _) = keeping_task_queues(true);
        audience.join(&keeper);
        let authored = withdrawn_to(AUTHORED_GUIDANCE, Some(audience.controller(author).id));
        if detaches {
            audience.detach(|connection| connection == author);
        }

        let logs = logged(|| {
            audience.notify_task_queue(
                &SessionId::from(SESSION),
                &task_change(REVISION, true, vec![authored.clone()]),
            );
        });

        logs.contains(&format!("withdrawn=[{:?}]", authored.id.to_string()))
            && logs.contains(GUIDED_TASK)
    }

    /// What a task ended without reading reaches only the connection whose controller sent
    /// it, and the host's own share reaches no connection.
    #[test]
    fn withdrawn_guidance_reaches_only_its_author() {
        let (author, first, author_frames) = keeping_task_queues(true);
        let audience = first.session();
        let (_, other, other_frames) = keeping_task_queues(true);
        audience.join(&other);
        let to = audience.controller(author).id;
        let authored = withdrawn_to(AUTHORED_GUIDANCE, Some(to));

        audience.notify_task_queue(
            &SessionId::from(SESSION),
            &task_change(
                REVISION,
                true,
                vec![authored.clone(), withdrawn_to(HOSTS_GUIDANCE, None)],
            ),
        );

        let [told] = told_task_queues(&author_frames).try_into().unwrap();
        assert_eq!(
            told["withdrawn"],
            json!([{"id": authored.id.to_string(), "text": AUTHORED_GUIDANCE}])
        );
        let [others] = told_task_queues(&other_frames).try_into().unwrap();
        assert!(others.get("withdrawn").is_none(), "{others}");
        for told in [told, others] {
            assert_eq!(told["ended"], true);
            assert_eq!(told["items"], json!([]));
        }
    }

    /// A task's end reaches a connection at the revision it was last told, once, and nothing
    /// older reaches it after.
    #[test]
    fn an_ended_task_is_told_at_the_same_revision() {
        let (_, keeper, frames) = keeping_task_queues(true);
        let audience = keeper.session();
        let sid = SessionId::from(SESSION);

        for (revision, ended) in [
            (REVISION, false),
            (REVISION, true),
            (REVISION, true),
            (REVISION, false),
            (REVISION - 1, true),
        ] {
            audience.notify_task_queue(&sid, &task_change(revision, ended, Vec::new()));
        }

        let told: Vec<(Value, bool)> = told_task_queues(&frames)
            .into_iter()
            .map(|params| {
                (
                    params[QUEUE_REVISION].clone(),
                    params.get("ended").is_some(),
                )
            })
            .collect();
        assert_eq!(told, [(json!(REVISION), false), (json!(REVISION), true)]);
    }

    /// A connection keeping task queues counts present to the session's tasks from when it
    /// attaches, joining before or after the session's guidance is attended, until it detaches.
    #[test_case(false, false => Some(true) ; "joined_before")]
    #[test_case(true, false => Some(true) ; "joined_after")]
    #[test_case(false, true => Some(false) ; "detached")]
    fn a_connection_keeping_task_queues_is_present_while_attached(
        joins_late: bool,
        detaches: bool,
    ) -> Option<bool> {
        let registry = TaskGuidance::new(GuidanceEnd::HandBack);
        let (_, host, _) = keeping_task_queues(false);
        let audience = host.session();
        let (author, keeper, _) = keeping_task_queues(true);
        if !joins_late {
            audience.join(&keeper);
        }
        audience.attend_task_guidance(&registry);
        if joins_late {
            audience.join(&keeper);
        }
        let to = audience.controller(author).id;
        if detaches {
            audience.detach(|connection| connection == author);
        }
        let changes = registry.changes();
        let (queue, reader) = hold_task(&registry, GUIDED_TASK);
        registry
            .guide(
                GUIDED_TASK,
                guidance_input(AUTHORED_GUIDANCE),
                false,
                Some(to),
            )
            .unwrap();
        drop(reader);

        registry.guide(GUIDED_TASK, guidance_input(HOSTS_GUIDANCE), false, None);

        drop(queue);
        changes.drain().find(|change| change.ended).map(|ended| {
            ended
                .withdrawn
                .iter()
                .any(|guidance| guidance.to == Some(to))
        })
    }

    #[test_case(false; "event_stream_ended")]
    #[test_case(true; "session_closed")]
    fn stopped_sessions_leave_no_child_waiters(close: bool) {
        let (connection, _) = Outbound::connection(ConnectionId::next(), usize::MAX, usize::MAX);
        let session = connection.session();
        session.sessions_child_started(WORKING);
        let (late, _) = Outbound::connection(ConnectionId::next(), usize::MAX, usize::MAX);
        late.child_view(ChildView::Sessions);
        session.join(&late);
        assert!(
            locked(&session.0)
                .members
                .values()
                .any(|member| member.waiting_children.contains(WORKING))
        );
        if close {
            session.close(json!({ "sessionId": SESSION }));
            session.release();
        } else {
            session.sessions_ended();
        }
        let (next, _) = Outbound::connection(ConnectionId::next(), usize::MAX, usize::MAX);
        next.child_view(ChildView::Sessions);
        session.join(&next);
        let audience = locked(&session.0);
        assert!(audience.session_children.is_empty());
        assert!(
            audience
                .members
                .values()
                .all(|member| member.waiting_children.is_empty() && member.child_calls.is_empty())
        );
    }

    #[test_case(WORKING; "unpublish_and_republish")]
    fn unpublished_sessions_keep_the_late_attach_gate(child: &str) {
        let (connection, _) = Outbound::connection(ConnectionId::next(), usize::MAX, usize::MAX);
        let session = connection.session();
        session.sessions_child_started(child);
        session.release();
        session.end_activity();
        let (late, _) = Outbound::connection(ConnectionId::next(), usize::MAX, usize::MAX);
        late.child_view(ChildView::Sessions);
        session.join(&late);
        let audience = locked(&session.0);
        assert!(audience.session_children.contains(child));
        assert!(
            audience
                .members
                .values()
                .all(|member| member.waiting_children.contains(child))
        );
    }

    fn sid() -> SessionId {
        SessionId::from(SESSION.to_owned())
    }

    fn chunk(text: &str) -> SessionUpdate {
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(
            text,
        ))))
    }

    /// A session knows each attached connection by whom its hub named, and
    /// one its hub named no one by its number, the same in every session.
    #[test]
    fn a_session_names_each_connection_as_its_hub_did() {
        let (named, named_outbound, _named_frames) = connection(&AskCaps::default());
        named_outbound.attribute(DEVICE.into());
        let (unnamed, unnamed_outbound, _unnamed_frames) = connection(&AskCaps::default());
        let session = named_outbound.session();
        session.join(&unnamed_outbound);
        let other = unnamed_outbound.session();

        assert_eq!(session.controller(named).label, DEVICE);
        assert_eq!(
            session.controller(unnamed).label,
            format!("{UNNAMED_PREFIX}{unnamed}")
        );
        assert_eq!(session.controller(unnamed), other.controller(unnamed));
    }

    /// A closed session tells each connection once that it closed, then
    /// nothing more of it but the answers to that connection's requests.
    #[test]
    fn a_closed_session_only_answers_after_its_notice() {
        let (id, session, frames) = opened();
        let pending = PendingState::default();
        let closed = json!({"sessionId": sid()});
        session.close(closed.clone());
        session.close(closed.clone());
        session.session_update(&sid(), chunk(LIVE));
        session.notify_ext(BOUNDARY_METHOD, json!({}));
        session.boundary(&sid(), &SessionSnapshot::default());
        let asked = session.ask(
            &pending,
            AskKind::ResolvedPermission,
            Rendering::Permission,
            request(),
            None,
        );
        let caller = prompted(id);
        session.reply(caller.clone(), Err(session_ended()));

        assert!(asked.is_ok());
        let sent: Vec<Value> = frames.drain().map(|frame| frame.message()).collect();
        assert_eq!(sent.len(), 2, "{sent:#?}");
        assert_eq!(sent[0]["method"], SESSION_CLOSED_METHOD);
        assert_eq!(sent[0]["params"], closed);
        assert_eq!(sent[1]["id"], json!(caller.request));
    }

    #[test]
    fn a_boundary_mutes_each_connection_until_it_loads_again() {
        let (id, first, frames) = connection(&AskCaps::default());
        let session = first.session();
        let snapshot = SessionSnapshot::default();
        session.boundary(&sid(), &snapshot);
        session.boundary(&sid(), &snapshot);
        session.run_update(&sid(), Some(RUN), chunk(LIVE), None, None);
        let notices: Vec<_> = frames.drain().map(|frame| frame.message()).collect();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0]["method"], BOUNDARY_METHOD);
        assert!(!session.attached(id));
        let mut reading = session.begin_replay();
        reading.pause(&first, snapshot.sequence);
        session
            .attach_snapshot(&first, &sid(), vec![chunk(STORED)], None)
            .unwrap();
        drop(reading);
        session.run_update(&sid(), Some(RUN), chunk(NEXT), None, None);
        assert!(session.attached(id));
        assert_eq!(texts(&frames), [STORED, NEXT]);
    }

    /// A replay read attaches only while the session is neither withdrawn nor
    /// released since the read began, so it never outlives the audience its
    /// load was admitted to.
    #[test_case(true, false; "begun_before_the_withdrawal")]
    #[test_case(true, true; "begun_before_the_release")]
    #[test_case(false, false; "begun_while_withdrawn")]
    #[test_case(false, true; "begun_after_the_release")]
    fn a_replay_read_attaches_only_within_the_release_it_began_in(before: bool, released: bool) {
        let (_, session, _) = opened();
        let early = before.then(|| session.begin_replay());
        session.close(json!({ "sessionId": sid() }));
        if released {
            session.release();
        }
        let reading = early.unwrap_or_else(|| session.begin_replay());
        let (id, late, frames) = connection(&AskCaps::default());
        let attached = reading.attach(&late, replay_lines(&sid(), vec![chunk(STORED)]), None, None);
        session.run_update(&sid(), Some(RUN), chunk(LIVE), None, None);

        let attaches = released && !before;
        assert_eq!(attached.is_ok(), attaches, "{attached:?}");
        assert_eq!(session.attached(id), attaches);
        if attaches {
            assert_eq!(texts(&frames), [STORED, LIVE]);
        } else {
            assert_eq!(attached.unwrap_err().message, NOT_SERVED);
            assert!(texts(&frames).is_empty());
        }
    }

    /// A withdrawn session admits no connection that joins it until it is released.
    #[test_case(false; "withdrawn")]
    #[test_case(true; "released")]
    fn a_withdrawn_session_is_joined_only_once_released(released: bool) {
        let (_, session, _) = opened();
        session.close(json!({ "sessionId": sid() }));
        if released {
            session.release();
        }
        let (id, late, frames) = connection(&AskCaps::default());
        let joined = session.join_served(&late);
        session.run_update(&sid(), Some(RUN), chunk(LIVE), None, None);

        assert_eq!(joined.is_ok(), released, "{joined:?}");
        assert_eq!(session.attached(id), released);
        if released {
            assert_eq!(texts(&frames), [LIVE]);
        } else {
            assert_eq!(joined.unwrap_err().message, NOT_SERVED);
            assert!(texts(&frames).is_empty());
        }
    }

    fn amend_asks(
        session: &Outbound,
        asks: &[i64],
        sid: &SessionId,
        update: SessionUpdate,
        amended: &AgentRequest,
        subagent: Option<&str>,
    ) {
        session.amend_asks(asks, (sid, update, amended), None, subagent);
    }

    fn connection(asks: &AskCaps) -> (ConnectionId, Outbound, Receiver<Frame>) {
        let id = ConnectionId::next();
        let (outbound, frames) = Outbound::connection(id, usize::MAX, usize::MAX);
        outbound.renders(asks);
        outbound.child_view(ChildView::Sessions);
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

    #[test]
    fn runs_saved_after_the_snapshot_stay_until_attachment() {
        let (_, session, _) = opened();
        let saved = SavedRun::default();
        session.keep_runs(saved.clone());
        let first = session.begin_replay();
        let second = session.begin_replay();
        let (updates, through) = second.read(|| Ok(vec![chunk(STORED)])).unwrap();
        session.run_update(&sid(), Some(RUN), chunk(LIVE), None, None);
        saved.begin().stored(RUN);
        drop(first);
        let (_, late, frames) = connection(&AskCaps::default());
        session
            .attach_snapshot(&late, &sid(), updates, through)
            .unwrap();
        drop(second);
        session.run_update(&sid(), Some(RUN + 1), chunk(NEXT), None, None);
        assert_eq!(texts(&frames), [STORED, LIVE, NEXT]);
        assert!(
            locked(&session.0)
                .buffer
                .as_ref()
                .unwrap()
                .entries
                .iter()
                .all(|entry| entry.run > RUN)
        );
    }

    #[test]
    fn a_paused_replay_keeps_unstored_updates_but_not_control_notifications() {
        let (connection_id, connection, frames) = connection(&AskCaps::default());
        let session = connection.session();
        session.keep_runs(SavedRun::default());
        let mut reading = session.begin_replay();
        reading.pause(&connection, 0);
        session.run_update(&sid(), Some(RUN), chunk(LIVE), None, None);
        session.session_update(&sid(), chunk(NEXT));
        session.notify_ext(CHILD_NOTICE, json!({}));
        let control: Vec<_> = frames.drain().map(|frame| frame.message()).collect();
        assert_eq!(control.len(), 1);
        assert_eq!(control[0]["method"], CHILD_NOTICE);
        let pending = PendingState::default();
        let request = session
            .ask(
                &pending,
                AskKind::Permission {
                    request_id: PROMPT_ID.to_owned(),
                    exact_project_deny: false,
                    in_computer: false,
                    tool_call_id: CALL.to_owned(),
                },
                Rendering::Permission,
                request(),
                None,
            )
            .unwrap();
        assert_eq!(asked(&frames), [json!(request)]);
        assert!(matches!(
            session.answer(&pending, request, connection_id),
            Answer::First { .. }
        ));
        session
            .attach_snapshot(&connection, &sid(), vec![chunk(STORED)], None)
            .unwrap();
        drop(reading);
        assert_eq!(texts(&frames), [STORED, LIVE, NEXT]);
    }

    #[test]
    fn overflow_after_the_snapshot_never_advances_the_loaded_fence() {
        let (_, session, _) = opened();
        let saved = SavedRun::default();
        session.keep_runs(saved.clone());
        let reading = session.begin_replay();
        let (updates, through) = reading.read(|| Ok(vec![chunk(STORED)])).unwrap();
        let oversized = "x".repeat(RUN_BUFFER_BYTES);
        session.run_update(&sid(), Some(RUN), chunk(&oversized), None, None);
        saved.begin().stored(RUN);
        let (_, late, frames) = connection(&AskCaps::default());
        assert_eq!(
            reading
                .attach(&late, Vec::new(), through, Some(&sid()))
                .unwrap_err(),
            replay_changed()
        );
        assert_eq!(
            session
                .attach_snapshot(&late, &sid(), updates, through)
                .unwrap_err(),
            replay_changed()
        );
        assert!(
            frames.is_empty(),
            "a stale snapshot missing overflowed runs must be refused"
        );
        assert!(!session.attached(late.members().keys().next().copied().unwrap()));
    }

    #[test_case(false ; "new_connection")]
    #[test_case(true ; "reloading_connection")]
    fn a_paged_load_survives_overflow_and_refreshes_only_the_incomplete_view(reload: bool) {
        let (_, session, original) = opened();
        let saved = SavedRun::default();
        session.keep_runs(saved.clone());
        let (id, late, frames) = connection(&AskCaps::default());
        late.structured(true);
        if reload {
            session.join(&late);
        }
        session.turn_started(&sid(), None, PROMPT_ID);
        session.run_update(
            &sid(),
            Some(RUN),
            chunk(&"x".repeat(RUN_BUFFER_BYTES)),
            None,
            None,
        );
        session.run_update(&sid(), Some(RUN), chunk(LIVE), None, None);
        original.drain().for_each(drop);
        frames.drain().for_each(drop);
        let mut reading = session.begin_replay();
        reading.pause(&late, 0);
        reading
            .attach(
                &late,
                replay_lines(&sid(), vec![chunk(STORED)]),
                None,
                Some(&sid()),
            )
            .unwrap();
        drop(reading);
        assert!(session.attached(id));
        let replay: Vec<_> = frames.drain().map(|frame| frame.message()).collect();
        assert_eq!(replay[0]["params"]["update"]["content"]["text"], STORED);
        assert_eq!(replay[1]["method"], TURN_STARTED_METHOD);
        assert_eq!(replay[2]["method"], UNSHOWN_METHOD);
        assert_eq!(replay[3]["params"]["update"]["content"]["text"], LIVE);
        session.run_update(&sid(), Some(RUN), chunk(NEXT), None, None);
        assert_eq!(texts(&frames), [NEXT]);
        saved.begin().stored(RUN);
        saved.begin().stored(RUN + 1);
        assert_eq!(texts(&original), [NEXT]);
        let notices: Vec<_> = frames.drain().map(|frame| frame.message()).collect();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0]["method"], BOUNDARY_METHOD);
        assert_eq!(notices[0]["params"]["sessionId"], SESSION);
    }

    #[test_case(true ; "thoughts")]
    #[test_case(false ; "messages")]
    fn replay_joins_fragments_but_live_connections_still_stream(thought: bool) {
        let (_, session, live) = opened();
        session.keep_runs(SavedRun::default());
        let mut reply = translate::MessageCursor::new(PROMPT_ID.to_owned());
        for text in [LIVE, NEXT] {
            let update = if thought {
                reply.thought(text)
            } else {
                reply.text(text)
            };
            session.run_update(&sid(), Some(RUN), update, None, None);
        }
        let (_, late, frames) = connection(&AskCaps::default());
        session.attach(&late, &sid(), || Ok(Vec::new())).unwrap();
        assert_eq!(texts(&live), [LIVE, NEXT]);
        assert_eq!(texts(&frames), [format!("{LIVE}{NEXT}")]);
    }

    #[test]
    fn replay_keeps_message_stamps_ids_and_runs_separate() {
        let (_, session, _) = opened();
        session.keep_runs(SavedRun::default());
        let mut first = translate::MessageCursor::stamped(PROMPT_ID.to_owned(), SESSION, None);
        let mut second = translate::MessageCursor::new(CALL.to_owned());
        for (run, update) in [
            (RUN, first.text(STORED)),
            (RUN, first.text(LIVE)),
            (RUN, second.text(NEXT)),
            (RUN + 1, second.text(LIVE)),
        ] {
            session.run_update(&sid(), Some(run), update, None, None);
        }
        let (_, late, frames) = connection(&AskCaps::default());
        session.attach(&late, &sid(), || Ok(Vec::new())).unwrap();
        assert_eq!(texts(&frames), [STORED, LIVE, NEXT, LIVE]);
    }

    #[test]
    fn only_a_paged_load_limits_the_number_of_updates() {
        let (_, session, _) = opened();
        let saved = SavedRun::default();
        session.keep_runs(saved.clone());
        session.run_update(&sid(), Some(RUN), chunk(STORED), None, None);
        for _ in 0..TAIL_MAX_FRAMES {
            session.run_update(&sid(), Some(RUN), chunk(LIVE), None, None);
        }
        let (_, late, frames) = connection(&AskCaps::default());
        let reading = session.begin_replay();
        let guard = saved.hold();
        reading
            .attach(&late, Vec::new(), None, Some(&sid()))
            .unwrap();
        drop(guard);
        assert_eq!(
            frames.try_recv().unwrap().message()["method"],
            UNSHOWN_METHOD
        );
        assert_eq!(texts(&frames), vec![LIVE; TAIL_MAX_FRAMES]);
        let (_, full, frames) = connection(&AskCaps::default());
        session.attach(&full, &sid(), || Ok(Vec::new())).unwrap();
        let all = texts(&frames);
        assert_eq!(all.len(), TAIL_MAX_FRAMES + 1);
        assert_eq!(all[0], STORED);
        saved.begin().stored(RUN);
        assert_eq!(
            reading
                .attach(&full, Vec::new(), None, Some(&sid()))
                .unwrap_err(),
            replay_changed()
        );
    }

    #[test]
    fn a_cancelled_reader_cannot_resume_a_later_replay() {
        let (id, connection, frames) = connection(&AskCaps::default());
        let session = connection.session();
        session.keep_runs(SavedRun::default());
        let mut first = session.begin_replay();
        first.pause(&connection, 0);
        session.resume_replay(id);
        let mut second = session.begin_replay();
        second.pause(&connection, 0);
        session.session_update(&sid(), chunk(LIVE));
        drop(first);
        assert!(texts(&frames).is_empty());
        drop(second);
        assert_eq!(texts(&frames), [LIVE]);
    }

    #[test]
    fn expiry_waits_until_every_pending_attachment_is_released() {
        let (id, connection, _) = connection(&AskCaps::default());
        let session = connection.session();
        session.claim_attachment();
        session.claim_attachment();
        assert!(!session.expire_unclaimed(id));
        assert_eq!(session.release_attachment(), None);
        assert!(!session.expire_unclaimed(id));
        assert_eq!(session.release_attachment(), Some(id));
        assert!(session.expire_unclaimed(id));
    }

    #[test]
    fn a_save_racing_the_snapshot_retries_even_for_the_same_run() {
        let (_, session, _) = opened();
        let saved = SavedRun::default();
        session.keep_runs(saved.clone());
        saved.begin().stored(RUN);
        let reading = session.begin_replay();
        let mut reads = 0;
        let (updates, through) = reading
            .read(|| {
                reads += 1;
                if reads == 1 {
                    saved.begin().stored(RUN);
                    Ok(vec![chunk(LIVE)])
                } else {
                    Ok(vec![chunk(STORED)])
                }
            })
            .unwrap();
        let (_, late, frames) = connection(&AskCaps::default());
        session
            .attach_snapshot(&late, &sid(), updates, through)
            .unwrap();
        assert_eq!(reads, 2);
        assert_eq!(texts(&frames), [STORED]);
    }

    /// Saves racing every read but the last cannot refuse the load: the last
    /// read holds the next save off until it is done.
    #[test]
    fn saves_racing_every_read_leave_the_last_holding_the_next_off() {
        let (_, session, _) = opened();
        let saved = SavedRun::default();
        session.keep_runs(saved.clone());
        let reading = session.begin_replay();
        let mut reads = 0;
        let (held, through) = reading
            .read(|| {
                reads += 1;
                if reads < REPLAY_READ_ATTEMPTS {
                    saved.begin().stored(RUN + reads as u64);
                    Ok(false)
                } else {
                    Ok(saved.try_saved().is_none())
                }
            })
            .unwrap();
        assert_eq!(
            (reads, held, through),
            (
                REPLAY_READ_ATTEMPTS,
                true,
                Some(RUN + REPLAY_READ_ATTEMPTS as u64 - 1)
            )
        );
    }

    /// A run whose save is queued but not yet acknowledged may already be in
    /// what a read sees, so the read waits for the fence to settle.
    #[test]
    fn a_read_waits_for_a_run_on_its_way_to_storage() {
        let (_, session, _) = opened();
        let saved = SavedRun::default();
        session.keep_runs(saved.clone());
        let storing = saved.begin();
        let reading = session.begin_replay();
        let reader = thread::spawn({
            let saved = saved.clone();
            move || {
                reading.read(|| {
                    assert_eq!(*saved.lock(), Some(RUN));
                    Ok(vec![chunk(STORED)])
                })
            }
        });

        storing.stored(RUN);

        let (updates, through) = reader.join().unwrap().unwrap();
        assert_eq!(through, Some(RUN));
        assert_eq!(updates.len(), 1);
    }

    /// A run that outgrows the buffer must reach storage before a load can
    /// promise a complete transcript.
    #[test]
    fn a_run_past_the_buffer_cap_is_left_to_storage() {
        let (_, session, _) = opened();
        let saved = SavedRun::default();
        session.keep_runs(saved.clone());
        let large = "x".repeat(RUN_BUFFER_BYTES / OVERFLOWING_CHUNKS);
        for _ in 0..OVERFLOWING_CHUNKS {
            session.run_update(&sid(), Some(RUN), chunk(&large), None, None);
        }
        let (_, late, frames) = connection(&AskCaps::default());

        assert_eq!(
            session
                .attach(&late, &sid(), || Ok(Vec::new()))
                .unwrap_err(),
            replay_changed()
        );
        assert!(frames.is_empty());
        saved.begin().stored(RUN);
        session
            .attach(&late, &sid(), || Ok(vec![chunk(STORED)]))
            .unwrap();
        session.run_update(&sid(), Some(RUN), chunk(LIVE), None, None);
        session.run_update(&sid(), Some(RUN + 1), chunk(NEXT), None, None);

        assert_eq!(texts(&frames), [STORED, NEXT]);
    }

    /// Once storage holds a run, the session keeps none of its updates,
    /// including any its pump sends after, though no connection attached.
    #[test]
    fn a_run_storage_holds_is_kept_no_more() {
        let (_, session, _) = opened();
        let saved = SavedRun::default();
        session.keep_runs(saved.clone());
        session.run_update(&sid(), Some(RUN), chunk(LIVE), None, None);

        saved.begin().stored(RUN);
        session.run_update(&sid(), Some(RUN), chunk(LIVE), None, None);

        let audience = locked(&session.0);
        assert!(audience.buffer.as_ref().unwrap().entries.is_empty());
    }

    /// When a request's usage is sent, against the load of a connection.
    #[derive(Clone, Copy, PartialEq)]
    enum UsageSent {
        BeforeTheLoad,
        WhileTheLoadReads,
        AfterTheLoad,
    }

    /// The event type or the text of each frame `frames` holds.
    fn events_and_texts(frames: &Receiver<Frame>) -> Vec<String> {
        frames
            .drain()
            .map(|frame| {
                let message = frame.message();
                let params = &message["params"];
                let event = params["event"]["type"].as_str();
                let text = params["update"]["content"]["text"].as_str();
                event.or(text).expect("an event or a text").to_owned()
            })
            .collect()
    }

    /// A request's `turnUsage` reaches a loading connection exactly once:
    /// in the replayed `turnTotals` when its replay held the run, else live
    /// or from what the session kept of the run, after the replay. A
    /// connection loading again holds what arrives meanwhile as it does the
    /// run's other frames.
    #[test_case(UsageSent::BeforeTheLoad, true, false ; "sent_before_a_load_that_held_its_run")]
    #[test_case(UsageSent::WhileTheLoadReads, true, false ; "sent_while_a_load_that_held_its_run_reads")]
    #[test_case(UsageSent::AfterTheLoad, true, false ; "sent_after_a_load_that_held_its_run")]
    #[test_case(UsageSent::BeforeTheLoad, false, false ; "sent_before_a_load_without_its_run")]
    #[test_case(UsageSent::WhileTheLoadReads, false, false ; "sent_while_a_load_without_its_run_reads")]
    #[test_case(UsageSent::AfterTheLoad, false, false ; "sent_after_a_load_without_its_run")]
    #[test_case(UsageSent::WhileTheLoadReads, true, true ; "sent_while_a_reload_that_held_its_run_reads")]
    #[test_case(UsageSent::AfterTheLoad, true, true ; "sent_after_a_reload_that_held_its_run")]
    #[test_case(UsageSent::WhileTheLoadReads, false, true ; "sent_while_a_reload_without_its_run_reads")]
    #[test_case(UsageSent::AfterTheLoad, false, true ; "sent_after_a_reload_without_its_run")]
    fn a_requests_usage_reaches_a_loading_connection_once(
        sent: UsageSent,
        stored: bool,
        reload: bool,
    ) {
        let (_, opener, opener_frames) = connection(&AskCaps::default());
        opener.structured(true);
        let session = opener.session();
        let saved = SavedRun::default();
        session.keep_runs(saved.clone());
        let (loader, frames) = if reload {
            (opener, opener_frames)
        } else {
            let (_, late, late_frames) = connection(&AskCaps::default());
            late.structured(true);
            (late, late_frames)
        };
        let send_usage = || {
            let usage = json!({ "sessionId": sid(), "runId": RUN, "event": { "type": structured::TURN_USAGE } });
            session.run_notice(&sid(), RUN, structured::EVENT_METHOD, usage);
        };
        let store = || {
            if stored {
                saved.begin().stored(RUN);
            }
        };
        let mut replay = chunk(STORED);
        if stored {
            let totals = json!({ "type": structured::TURN_TOTALS });
            assert!(structured::carry_turn_totals(&mut replay, &totals));
        }
        let through = Some(if stored { RUN } else { RUN - 1 });

        if sent == UsageSent::BeforeTheLoad {
            send_usage();
        }
        if sent != UsageSent::WhileTheLoadReads {
            store();
        }
        let mut reading = session.begin_replay();
        reading.pause(&loader, 0);
        if sent == UsageSent::WhileTheLoadReads {
            send_usage();
            store();
        }
        reading
            .attach(&loader, replay_lines(&sid(), vec![replay]), through, None)
            .unwrap();
        drop(reading);
        if sent == UsageSent::AfterTheLoad {
            send_usage();
        }

        let counted = if stored {
            structured::TURN_TOTALS
        } else {
            structured::TURN_USAGE
        };
        assert_eq!(events_and_texts(&frames), [STORED, counted]);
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
                saved.begin().stored(RUN);
                session.run_update(&sid(), Some(RUN + 1), chunk(NEXT), None, None);
            }
            session.child_notice(subagent, frame, CHILD_NOTICE, json!({ STEP: step }));
        }
        match stored {
            Stored::AfterTheEnd => saved.begin().stored(RUN),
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

    /// What the request in flight waits for is told once to those attached, and to a connection
    /// attaching while it still does.
    #[test_case(|_: &Outbound| {}, true ; "still_waiting")]
    #[test_case(|session: &Outbound| session.request_wait(request_notice(Value::Null), false, None), false ; "output_came")]
    #[test_case(|session: &Outbound| session.turn_ended(&Ok(StopReason::Cancelled)), false ; "the_turn_ended")]
    fn an_attaching_connection_is_told_what_the_request_waits_for(then: fn(&Outbound), told: bool) {
        let (_, opener, first) = connection(&AskCaps::default());
        opener.structured(true);
        let session = opener.session();
        session.keep_runs(SavedRun::default());
        session.request_wait(request_notice(json!({"elapsed_ms": 0})), true, None);
        assert_eq!(request_waits(&first), 1);
        then(&session);
        let (_, late, frames) = connection(&AskCaps::default());
        late.structured(true);

        session.attach(&late, &sid(), || Ok(Vec::new())).unwrap();

        assert_eq!(request_waits(&frames), usize::from(told));
    }

    /// The delay of a request reaches the activity sink once and ends with the request.
    #[test_case(|session: &Outbound| session.request_wait(request_notice(Value::Null), false, None) ; "output_came")]
    #[test_case(|session: &Outbound| session.runs_ended_before(RUN + 1) ; "the_run_ended")]
    fn a_delayed_request_is_told_until_it_ends(end: fn(&Outbound)) {
        let (_, session, _frames) = opened();
        session.run_started(RUN);
        let told = watched(&session);
        let slow = RequestDelay::Slow {
            provider: LIVE.into(),
        };
        for delay in [None, Some(slow.clone()), Some(slow.clone())] {
            session.request_wait(request_notice(json!({})), true, delay);
        }
        end(&session);

        let delays: Vec<_> = locked(&told)
            .iter()
            .map(|activity| activity.request.clone())
            .collect();
        assert_eq!(delays, [None, Some(slow), None]);
    }

    fn request_notice(wait: Value) -> Value {
        json!({"sessionId": SESSION, "event": {"type": "request_wait", "wait": wait}})
    }

    fn request_waits(frames: &Receiver<Frame>) -> usize {
        frames
            .drain()
            .filter(|frame| frame.message()["method"] == structured::EVENT_METHOD)
            .count()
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

        let mut reading = session.begin_replay();
        reading.pause(&early, 0);
        session.subagent_update(WORKING, &working_session(), chunk(LIVE), None);
        let (updates, through) = reading.read(|| Ok(Vec::new())).unwrap();
        session
            .attach_snapshot(&early, &sid(), updates, through)
            .unwrap();
        drop(reading);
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
        saved.begin().stored(RUN);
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
                    locked(&sink).push(*activity);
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
    fn each_change_of_mode_is_told_once() {
        let (_, session, _frames) = opened();
        let told = watched(&session);

        session.mode_in_force(PaneMode::Plan);
        session.mode_in_force(PaneMode::Plan);
        session.mode_in_force(PaneMode::Build);

        let modes: Vec<PaneMode> = locked(&told).iter().map(|activity| activity.mode).collect();
        assert_eq!(modes, [PaneMode::Build, PaneMode::Plan, PaneMode::Build]);
    }

    #[test]
    fn a_turn_and_its_permission_request_are_told_as_they_change() {
        let (opener, session, _frames) = opened();
        let told = watched(&session);
        let pending = PendingState::default();

        session.turn_started(&sid(), Some(opener), PROMPT_ID);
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
            Answer::First { .. }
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

    #[test_case(crate::test_support::elicitation_ask(), Rendering::Form, BlockKind::Question ; "question")]
    #[test_case(native_ask(false), Rendering::NativeQuestion, BlockKind::Question ; "native_question")]
    #[test_case(elicitation(ReplyFormat::Secret), Rendering::Form, BlockKind::Secret ; "secret_form")]
    #[test_case(native_ask(true), Rendering::NativeQuestion, BlockKind::Secret ; "native_secret")]
    fn an_ask_blocks_on_its_kind_until_it_is_withdrawn(
        kind: AskKind,
        rendering: Rendering,
        block: BlockKind,
    ) {
        let (_, opener, _frames) = connection(&FORMS);
        let session = opener.session();
        let told = watched(&session);
        let pending = PendingState::default();

        let id = session
            .ask(&pending, kind, rendering, request(), None)
            .unwrap();
        session.forget(&pending, id);

        assert_eq!(
            states(&told),
            [
                PaneState::Idle,
                PaneState::Blocked(Some(block)),
                PaneState::Idle,
            ]
        );
    }

    fn elicitation(reply: ReplyFormat) -> AskKind {
        AskKind::Elicitation {
            request_id: String::new(),
            reply,
        }
    }

    fn native_ask(secret: bool) -> AskKind {
        elicitation(ReplyFormat::Native { secret })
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

    fn foreground_shell() -> PaneShell {
        PaneShell {
            call_id: SHELL_CALL.into(),
            subagent: None,
            task: None,
            started_at_ms: 0,
        }
    }

    fn background_shell() -> PaneShell {
        PaneShell {
            call_id: BACKGROUND_CALL.into(),
            subagent: None,
            task: Some(BACKGROUND_TASK.into()),
            started_at_ms: 0,
        }
    }

    fn told_shells(told: &Mutex<Vec<SessionActivity>>) -> Vec<Vec<PaneShell>> {
        locked(told)
            .iter()
            .map(|activity| activity.shells.clone())
            .collect()
    }

    #[test]
    fn running_shells_are_told_as_they_change() {
        let (_, session, _frames) = opened();
        let told = watched(&session);
        let both = vec![foreground_shell(), background_shell()];

        session.shells_running(both.clone(), HashMap::new(), false);
        session.shells_running(both.clone(), HashMap::new(), false);
        session.shells_running(Vec::new(), HashMap::new(), false);

        assert_eq!(told_shells(&told), [Vec::new(), both, Vec::new()]);
    }

    #[test]
    fn a_session_works_while_its_background_shells_run_after_its_turn() {
        let (opener, session, _frames) = opened();
        let told = watched(&session);

        session.turn_started(&sid(), Some(opener), PROMPT_ID);
        session.shells_running(vec![background_shell()], HashMap::new(), false);
        session.turn_ended(&Ok(StopReason::EndTurn));
        session.shells_running(Vec::new(), HashMap::new(), false);

        assert_eq!(
            states(&told),
            [
                PaneState::Idle,
                PaneState::Working,
                PaneState::Working,
                PaneState::Idle,
            ]
        );
        assert_eq!(
            told_shells(&told),
            [Vec::new(), Vec::new(), vec![background_shell()], Vec::new()]
        );
    }

    #[test]
    fn a_session_works_while_its_subagents_run_after_its_turn() {
        let (opener, session, _frames) = opened();
        let told = watched(&session);

        session.turn_started(&sid(), Some(opener), PROMPT_ID);
        session.subagent_started(WORKING, WORKING_SESSION);
        session.turn_ended(&Ok(StopReason::EndTurn));
        session.subagent_ended(WORKING);

        assert_eq!(
            states(&told),
            [
                PaneState::Idle,
                PaneState::Working,
                PaneState::Working,
                PaneState::Idle,
            ]
        );
    }

    /// A job that ends after the turn hands its result to the run that
    /// delivers it with no rest in between.
    #[test_case(true ; "a_subagent")]
    #[test_case(false ; "a_background_shell")]
    fn a_session_works_on_until_the_run_that_delivers_its_last_job(subagent: bool) {
        let (opener, session, _frames) = opened();
        let told = watched(&session);
        let shells = if subagent {
            Vec::new()
        } else {
            vec![background_shell()]
        };

        session.turn_started(&sid(), Some(opener), PROMPT_ID);
        if subagent {
            session.subagent_started(WORKING, WORKING_SESSION);
        }
        session.shells_running(shells, HashMap::new(), true);
        session.turn_ended(&Ok(StopReason::EndTurn));
        session.subagent_ended(WORKING);
        session.shells_running(Vec::new(), HashMap::new(), true);
        session.run_started(FIRST_RUN);
        session.shells_running(Vec::new(), HashMap::new(), false);
        session.runs_ended_before(FIRST_RUN + 1);

        let mut states = states(&told);
        states.dedup();
        assert_eq!(
            states,
            [PaneState::Idle, PaneState::Working, PaneState::Idle]
        );
    }

    #[test]
    fn owed_work_that_settles_without_a_run_rests() {
        let (_, session, _frames) = opened();
        let told = watched(&session);

        session.shells_running(Vec::new(), HashMap::new(), true);
        session.shells_running(Vec::new(), HashMap::new(), false);

        assert_eq!(
            states(&told),
            [PaneState::Idle, PaneState::Working, PaneState::Idle]
        );
    }

    /// The late end of a run another replaced leaves the newer one working.
    #[test_case(&[FIRST_RUN], FIRST_RUN + 1, &[PaneState::Idle, PaneState::Working, PaneState::Idle] ; "a_run_ends")]
    #[test_case(&[FIRST_RUN, NEXT_RUN], FIRST_RUN + 1, &[PaneState::Idle, PaneState::Working] ; "an_older_run_ends_late")]
    #[test_case(&[FIRST_RUN, NEXT_RUN], NEXT_RUN + 1, &[PaneState::Idle, PaneState::Working, PaneState::Idle] ; "the_newer_run_ends")]
    fn a_session_works_while_a_run_is_in_flight(
        started: &[u64],
        ended_before: u64,
        expected: &[PaneState],
    ) {
        let (_, session, _frames) = opened();
        let told = watched(&session);

        for &run in started {
            session.run_started(run);
        }
        session.runs_ended_before(ended_before);

        assert_eq!(states(&told), expected);
    }

    #[test]
    fn a_finished_plan_waits_once_its_run_ends_for_one_implementation_until_it_settles() {
        let (_, session, _frames) = opened();
        let told = watched(&session);
        let plan = PlanWriteResult::new(
            PlanTarget::Local(PathBuf::from(PLAN_FILE)),
            PLAN_TEXT.to_owned(),
        );

        session.run_started(FIRST_RUN);
        session.plan_ready(plan.clone());
        let while_running = session.claim_plan();
        session.runs_ended_before(FIRST_RUN + 1);
        let claims = [session.claim_plan(), session.claim_plan()];
        session.release_plan();
        assert_eq!(
            (while_running, claims, session.claim_plan()),
            (None, [Some(plan.clone()), None], Some(plan))
        );
        session.plan_settled();
        session.plan_settled();

        assert_eq!(
            states(&told),
            [
                PaneState::Idle,
                PaneState::Working,
                PaneState::Blocked(Some(BlockKind::Plan)),
                PaneState::Idle,
            ]
        );
        assert_eq!(session.claim_plan(), None);
    }

    #[test]
    fn a_session_works_while_its_shells_run_and_a_permission_request_still_blocks_it() {
        let (_, session, _frames) = opened();
        let told = watched(&session);
        let pending = PendingState::default();

        session.shells_running(vec![foreground_shell()], HashMap::new(), false);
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
        session.shells_running(Vec::new(), HashMap::new(), false);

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
    }

    #[test]
    fn a_sink_reported_to_later_hears_the_shells_already_running() {
        let (_, session, _frames) = opened();
        session.shells_running(vec![foreground_shell()], HashMap::new(), false);

        let told = watched(&session);

        assert_eq!(told_shells(&told), [vec![foreground_shell()]]);
    }

    /// A connection cut off at its budget is asked nothing more: a request
    /// only such connections render waits for the next that attaches, as
    /// the page reconnecting, which is asked it.
    #[test_case(Rendering::Permission ; "permission")]
    #[test_case(Rendering::Form ; "form")]
    fn a_request_only_cut_off_connections_render_waits_for_the_next(rendering: Rendering) {
        let (cut, cut_frames) =
            Outbound::connection(ConnectionId::next(), STALLED_BUDGET, usize::MAX);
        cut.renders(&FORMS);
        let session = cut.session();
        session.session_update(&sid(), chunk(&LIVE.repeat(STALLED_BUDGET)));
        let pending = PendingState::default();

        let id = session
            .ask(
                &pending,
                crate::test_support::elicitation_ask(),
                rendering,
                request(),
                None,
            )
            .unwrap();
        let (page_id, page, page_frames) = connection(&FORMS);
        let unsent = session.join(&page);

        assert!(asked(&cut_frames.queue).is_empty());
        assert!(unsent.is_empty());
        assert_eq!(asked(&page_frames), [Value::from(id)]);
        assert!(matches!(
            session.answer(&pending, id, page_id),
            Answer::First { .. }
        ));
    }

    /// A request asked while no connection is attached is held, not
    /// cancelled, and sent to the next that attaches.
    #[test]
    fn a_request_asked_of_nobody_waits_for_the_next_connection() {
        let (_, session, _) = opened();
        session.detach(|_| true);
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
        let (_, page, page_frames) = connection(&AskCaps::default());
        let unsent = session.join(&page);

        assert!(unsent.is_empty());
        assert_eq!(asked(&page_frames), [Value::from(id)]);
    }

    /// A connection cut off after it was asked can no longer answer, since
    /// it is sent nothing more, while one still reading can.
    #[test]
    fn an_answer_from_a_connection_cut_off_since_its_ask_is_refused() {
        let (opener, session, _) = opened();
        let cut_id = ConnectionId::next();
        let (cut, _cut_frames) = Outbound::connection(cut_id, STALLED_BUDGET, usize::MAX);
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
            Answer::First {
                kind: AskKind::ResolvedPermission,
                replaced: false
            }
        ));
    }

    /// A connection that stops reading holds no more than its budget and is
    /// cut off, while the others attached keep getting everything.
    #[test]
    fn a_connection_past_its_budget_is_cut_off_while_the_others_stream() {
        let (_, session, read) = opened();
        let (stalled, stalled_frames) =
            Outbound::connection(ConnectionId::next(), STALLED_BUDGET, usize::MAX);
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
        let (stalled, stalled_frames) =
            Outbound::connection(ConnectionId::next(), STALLED_BUDGET, usize::MAX);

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
        let (loader, frames) =
            Outbound::connection(ConnectionId::next(), STALLED_BUDGET, usize::MAX);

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

    /// The totals a replayed turn carries follow its last update as an event
    /// only a structured client reads. Any other client is sent the lines it
    /// was before a turn carried totals.
    #[test_case(true ; "structured_client")]
    #[test_case(false ; "plain_client")]
    fn a_replayed_turns_totals_follow_its_last_update_to_structured_clients_only(structured: bool) {
        let (loader, frames) = Outbound::connection(ConnectionId::next(), usize::MAX, usize::MAX);
        loader.structured(structured);
        let totals = json!({ "type": structured::TURN_TOTALS });
        let mut last = chunk(STORED);
        assert!(structured::carry_turn_totals(&mut last, &totals));

        let mut replay = loader.reserve_load().unwrap();
        replay.hold(&sid(), vec![chunk(STORED), last]);
        replay.send();

        let sent: Vec<_> = frames
            .queue
            .drain()
            .filter_map(|frame| match frame {
                Frame::Replay(line) => Some(line.to_string()),
                Frame::Line { .. } | Frame::End => None,
            })
            .collect();
        let mut expected: Vec<_> = replay_lines(&sid(), vec![chunk(STORED), chunk(STORED)])
            .iter()
            .map(ToString::to_string)
            .collect();
        if structured {
            let event = Notification {
                method: Arc::from(structured::EVENT_METHOD),
                params: Some(json!({ "sessionId": sid(), "runId": null, "event": totals })),
            };
            expected.extend(frame(event).iter().map(ToString::to_string));
        }
        assert_eq!(sent, expected);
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
        let (loader, frames) =
            Outbound::connection(ConnectionId::next(), LOADING_BUDGET, usize::MAX);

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
            Answer::First {
                kind: AskKind::ResolvedPermission,
                replaced: false
            }
        ));
    }

    /// A question goes only to the connections that render it, on asking
    /// and on attaching; with none attached that does, it waits for one.
    #[test]
    fn a_question_reaches_only_the_connections_that_render_it() {
        let (_, session, opener_frames) = opened();
        let pending = PendingState::default();
        let held = session
            .ask(
                &pending,
                crate::test_support::elicitation_ask(),
                Rendering::Form,
                request(),
                None,
            )
            .unwrap();
        let (_, capable, capable_frames) = connection(&FORMS);
        session.join(&capable);

        let id = session
            .ask(
                &pending,
                crate::test_support::elicitation_ask(),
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
        let mut both = [Value::from(held), Value::from(id)];
        assert_eq!(asked(&capable_frames), both);
        let mut joined = asked(&also_capable_frames);
        joined.sort_by_key(|id| id.as_i64());
        both.sort_by_key(|id| id.as_i64());
        assert_eq!(joined, both);
    }

    /// A browser's: one line takes at most this.
    fn browser() -> (ConnectionId, Outbound, Receiver<Frame>) {
        limited(BROWSER_LINE)
    }

    /// A browser whose line limit is past [`shape::MAX_ROUTING_BYTES`].
    fn big_browser() -> (ConnectionId, Outbound, Receiver<Frame>) {
        limited(BIG_BROWSER_LINE)
    }

    fn limited(max_line: usize) -> (ConnectionId, Outbound, Receiver<Frame>) {
        let id = ConnectionId::next();
        let (outbound, frames) = Outbound::connection(id, usize::MAX, max_line);
        (id, outbound, frames.queue)
    }

    /// A permission request on a card `call` names, with `locations`, which
    /// are never cut.
    fn permission_on(call: String, locations: usize) -> AgentRequest {
        let locations: Vec<ToolCallLocation> = (0..locations)
            .map(|index| ToolCallLocation::new(format!("{LOCATION}{index}")))
            .collect();
        AgentRequest::RequestPermissionRequest(RequestPermissionRequest::new(
            sid(),
            ToolCallUpdate::new(
                ToolCallId::from(call),
                ToolCallUpdateFields::new().locations(locations),
            ),
            Vec::new(),
        ))
    }

    fn unroutable() -> AgentRequest {
        permission_on("c".repeat(BROWSER_LINE), 0)
    }

    /// A request no connection attached could be sent, by what routes it,
    /// is asked of none and left to be settled as cancelled, with nothing
    /// waiting, so a connection attaching later is not asked it either.
    #[test]
    fn an_ask_no_connection_can_be_sent_is_undeliverable() {
        let (_, opener, frames) = browser();
        let session = opener.session();
        let pending = PendingState::default();

        let asked_of = session.ask(
            &pending,
            AskKind::ResolvedPermission,
            Rendering::Permission,
            unroutable(),
            None,
        );
        let (_, roomy, roomy_frames) = connection(&AskCaps::default());
        let unsent = session.join(&roomy);

        assert_eq!(asked_of, Err(Undeliverable));
        assert!(frames.is_empty());
        assert!(locked(&pending).asks.is_empty());
        assert!(unsent.is_empty());
        assert!(asked(&roomy_frames).is_empty());
    }

    /// Routing longer than [`shape::MAX_ROUTING_BYTES`] reaches no
    /// connection with a line limit, so a request routed by it is cancelled
    /// at once whoever is attached, unless one without a limit is sent it.
    #[test_case(false, false => None ; "nobody_attached")]
    #[test_case(true, false => None ; "a_browser_attached")]
    #[test_case(false, true => Some(true) ; "a_stdio_client_attached")]
    fn an_ask_routed_past_the_cap_is_cancelled_unless_stdio_takes_it(
        browser_attached: bool,
        stdio_attached: bool,
    ) -> Option<bool> {
        let (_, session, _) = opened();
        session.detach(|_| true);
        let (_, page, page_frames) = big_browser();
        let (_, stdio, stdio_frames) = connection(&AskCaps::default());
        if browser_attached {
            session.join(&page);
        }
        if stdio_attached {
            session.join(&stdio);
        }
        let pending = PendingState::default();

        let asked_of = session.ask(
            &pending,
            AskKind::ResolvedPermission,
            Rendering::Permission,
            permission_on("c".repeat(shape::MAX_ROUTING_BYTES + 1), 0),
            None,
        );

        assert!(asked(&page_frames).is_empty());
        let open = locked(&pending).asks.is_empty();
        asked_of
            .ok()
            .map(|id| asked(&stdio_frames) == [Value::from(id)] && !open)
    }

    /// An ask held for a connection that, once it attaches, cannot be sent
    /// it, which no other could be either, is named for cancelling.
    #[test]
    fn a_held_ask_the_next_connection_cannot_be_sent_is_named_unsent() {
        let (_, session, _) = opened();
        session.detach(|_| true);
        let pending = PendingState::default();
        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                unroutable(),
                None,
            )
            .unwrap();
        let (_, page, page_frames) = browser();

        let unsent = session.join(&page);
        let withdrawn = session.withdraw_unsent(&pending, &unsent);

        assert_eq!(unsent, [id]);
        assert!(matches!(
            withdrawn.as_slice(),
            [(withdrawn_id, AskKind::ResolvedPermission)] if *withdrawn_id == id
        ));
        assert!(page_frames.is_empty());
        assert!(locked(&pending).asks.is_empty());
        assert!(matches!(
            session.answer(&pending, id, ConnectionId::TEST),
            Answer::NotAsked
        ));
    }

    /// Only an ask still sent to nobody is withdrawn as unsent.
    #[test]
    fn an_ask_sent_since_is_not_withdrawn_as_unsent() {
        let (_, session, _) = opened();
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

        assert!(session.withdraw_unsent(&pending, &[id]).is_empty());
        assert!(locked(&pending).asks.contains_key(&id));
    }

    /// A connection that cannot be sent a held ask names it for cancelling
    /// only while no connection was sent it: one cut off before it was sent
    /// does not count, and one sent it before it was cut off keeps it open.
    #[test_case(STALLED_BUDGET => true ; "cut_off_before_it_was_sent")]
    #[test_case(SENT_BUDGET => false ; "cut_off_after_it_was_sent")]
    fn a_held_ask_is_named_unsent_only_while_nobody_was_sent_it(budget: usize) -> bool {
        let (cut, _cut_frames) = Outbound::connection(ConnectionId::next(), budget, usize::MAX);
        let session = cut.session();
        let pending = PendingState::default();
        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                unroutable(),
                None,
            )
            .unwrap();
        session.session_update(&sid(), chunk(&LIVE.repeat(budget)));
        let (_, page, _) = browser();

        session.join(&page) == [id]
    }

    /// A held ask is named for cancelling by the first connection that
    /// cannot be sent it, and not again while that one still reads.
    #[test]
    fn a_held_ask_is_named_unsent_once_while_its_namer_still_reads() {
        let (_, session, _) = opened();
        session.detach(|_| true);
        let pending = PendingState::default();
        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                unroutable(),
                None,
            )
            .unwrap();
        let (_, first, _) = browser();
        let (_, second, _) = browser();

        let named = [session.join(&first), session.join(&second)];

        assert_eq!(named, [vec![id], Vec::new()]);
    }

    /// A held ask the next connection is sent as a stand-in is answered by
    /// that connection as one.
    #[test]
    fn a_held_ask_sent_as_a_stand_in_is_answered_as_one() {
        let (_, session, _) = opened();
        session.detach(|_| true);
        let pending = PendingState::default();
        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                permission_on(CALL.to_owned(), BROWSER_LINE / LOCATION.len()),
                None,
            )
            .unwrap();
        let (page_id, page, page_frames) = browser();

        let unsent = session.join(&page);

        assert!(unsent.is_empty());
        assert_eq!(asked(&page_frames), [Value::from(id)]);
        assert!(matches!(
            session.answer(&pending, id, page_id),
            Answer::First { replaced: true, .. }
        ));
    }

    /// A permission request on the card [`CALL`] that shows `shown` and
    /// offers every option.
    fn permission_showing(shown: &str) -> AgentRequest {
        AgentRequest::RequestPermissionRequest(RequestPermissionRequest::new(
            sid(),
            ToolCallUpdate::new(
                ToolCallId::from(CALL.to_owned()),
                ToolCallUpdateFields::new().content(vec![ToolCallContent::from(
                    ContentBlock::Text(TextContent::new(shown)),
                )]),
            ),
            permissions::permission_options(),
        ))
    }

    /// The option kinds a request `asked` offers.
    fn option_kinds(asked: &Value) -> Vec<Value> {
        asked["params"]["options"]
            .as_array()
            .expect("options")
            .iter()
            .map(|option| option["kind"].clone())
            .collect()
    }

    fn replaced_mark(asked: &Value) -> &Value {
        &asked["params"]["_meta"][translate::META_NAMESPACE][shape::REPLACED_FIELD]
    }

    /// A change to an open request's card that a connection is shown less
    /// of leaves it answering as one sent a stand-in, since it was not shown
    /// what it would approve; a connection shown the change whole answers
    /// as asked.
    #[test_case(true, BROWSER_LINE => true ; "by_a_browser_shown_less")]
    #[test_case(false, BROWSER_LINE => false ; "by_stdio_shown_it_whole")]
    #[test_case(true, 1 => false ; "by_a_browser_shown_a_short_change_whole")]
    fn an_amended_ask_is_answered_as_a_stand_in_where_shown_less(
        by_browser: bool,
        repeats: usize,
    ) -> bool {
        let (browser_id, opener, browser_frames) = browser();
        let session = opener.session();
        let (stdio_id, stdio, _) = connection(&AskCaps::default());
        session.join(&stdio);
        let pending = PendingState::default();
        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                permission_on(CALL.to_owned(), 0),
                None,
            )
            .unwrap();
        assert_eq!(asked(&browser_frames), [Value::from(id)]);

        let amended = permission_showing(&LIVE.repeat(repeats));

        amend_asks(
            &session,
            &[id],
            &sid(),
            tool_output(CALL, repeats),
            &amended,
            None,
        );

        let by = if by_browser { browser_id } else { stdio_id };
        let Answer::First { replaced, .. } = session.answer(&pending, id, by) else {
            panic!("the first answer");
        };
        replaced
    }

    /// A connection shown less of a change to an open request's card is
    /// asked it again under its id, as the stand-in it takes, which offers
    /// only its rejections; stdio, shown the change whole, is not asked again.
    #[test]
    fn an_ask_a_connection_is_shown_less_of_is_asked_again_as_a_stand_in() {
        let (_, opener, browser_frames) = browser();
        let session = opener.session();
        let (_, stdio, stdio_frames) = connection(&AskCaps::default());
        session.join(&stdio);
        let pending = PendingState::default();
        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                permission_showing(CALL),
                None,
            )
            .unwrap();
        let asked_whole = browser_frames.try_recv().unwrap().message();
        assert_eq!(asked(&stdio_frames), [Value::from(id)]);
        let amended = permission_showing(&LIVE.repeat(BROWSER_LINE));

        amend_asks(
            &session,
            &[id],
            &sid(),
            tool_output(CALL, BROWSER_LINE),
            &amended,
            None,
        );

        let shown: Vec<Value> = browser_frames
            .drain()
            .map(|frame| frame.message())
            .collect();
        let [update, asked_again] = shown.as_slice() else {
            panic!("an update and the request again: {shown:?}");
        };
        assert!(replaced_mark(&asked_whole).is_null());
        assert_eq!(update["method"], SESSION_UPDATE_METHOD);
        assert_eq!(asked_again["id"], id);
        assert_eq!(*replaced_mark(asked_again), true);
        assert_eq!(option_kinds(asked_again), REJECT_KINDS);
        assert!(asked(&stdio_frames).is_empty());
    }

    /// A connection that attaches after an open request's card changed is
    /// asked what the request shows now: whole, with the change, where it
    /// takes it, else as a stand-in it answers as one.
    #[test_case(BIG_BROWSER_LINE => (true, false) ; "a_browser_that_takes_it_whole")]
    #[test_case(BROWSER_LINE => (false, true) ; "a_browser_sent_a_stand_in")]
    fn a_connection_joining_after_a_change_is_asked_what_it_shows_now(
        max_line: usize,
    ) -> (bool, bool) {
        let (_, session, _) = opened();
        let pending = PendingState::default();
        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                permission_showing(CALL),
                None,
            )
            .unwrap();
        let shown = format!("{}\n\n{CAUTION}", LIVE.repeat(BROWSER_LINE));
        let update = SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
            ToolCallId::from(CALL.to_owned()),
            ToolCallUpdateFields::new(),
        ));
        amend_asks(
            &session,
            &[id],
            &sid(),
            update,
            &permission_showing(&shown),
            None,
        );
        let (page_id, page, page_frames) = limited(max_line);

        session.join(&page);

        let asked: Vec<Value> = page_frames
            .drain()
            .map(|frame| frame.message())
            .filter(|message| message["id"] == id)
            .collect();
        let [asked] = asked.as_slice() else {
            panic!("the request once: {asked:?}");
        };
        let Answer::First { replaced, .. } = session.answer(&pending, id, page_id) else {
            panic!("the first answer");
        };
        assert_eq!(*replaced_mark(asked) == true, replaced);
        (asked.to_string().contains(CAUTION), replaced)
    }

    /// A browser keeps the card it was asked on until it is asked again, so
    /// a change it is shown whole asks it again under the same id, whole,
    /// caution included, and it answers as asked. Stdio is not asked again.
    #[test]
    fn a_change_a_browser_is_shown_whole_asks_it_again_whole() {
        let (browser_id, opener, browser_frames) = browser();
        let session = opener.session();
        let (_, stdio, stdio_frames) = connection(&AskCaps::default());
        session.join(&stdio);
        let pending = PendingState::default();
        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                permission_showing(CALL),
                None,
            )
            .unwrap();
        browser_frames.drain();
        assert_eq!(asked(&stdio_frames), [Value::from(id)]);
        let shown = format!("{CALL}\n\n{CAUTION}");

        amend_asks(
            &session,
            &[id],
            &sid(),
            tool_output(CALL, 1),
            &permission_showing(&shown),
            None,
        );

        let sent: Vec<Value> = browser_frames
            .drain()
            .map(|frame| frame.message())
            .collect();
        let [update, asked_again] = sent.as_slice() else {
            panic!("an update and the request again: {sent:?}");
        };
        assert_eq!(update["method"], SESSION_UPDATE_METHOD);
        assert_eq!(asked_again["id"], id);
        assert!(asked_again.to_string().contains(CAUTION));
        assert!(replaced_mark(asked_again).is_null());
        assert!(asked(&stdio_frames).is_empty());
        assert!(matches!(
            session.answer(&pending, id, browser_id),
            Answer::First {
                replaced: false,
                ..
            }
        ));
    }

    /// A connection already sent a request as a stand-in is not sent it
    /// again when what it shows changes again: only the change is queued.
    #[test]
    fn a_connection_sent_a_stand_in_is_not_asked_again_on_the_next_change() {
        let page_id = ConnectionId::next();
        let (opener, frames) = Outbound::connection(page_id, usize::MAX, BROWSER_LINE);
        let session = opener.session();
        let pending = PendingState::default();
        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                permission_showing(CALL),
                None,
            )
            .unwrap();
        let amended = |repeats| permission_showing(&LIVE.repeat(repeats));
        let change = || tool_output(CALL, BROWSER_LINE);
        amend_asks(
            &session,
            &[id],
            &sid(),
            change(),
            &amended(BROWSER_LINE),
            None,
        );
        assert_eq!(asked(&frames.queue), [Value::from(id), Value::from(id)]);
        let queued = frames.queued();

        amend_asks(
            &session,
            &[id],
            &sid(),
            change(),
            &amended(BROWSER_LINE + 1),
            None,
        );

        assert_only_updates_queued_since(&frames, queued);
    }

    /// A change that leaves a request as it was asked asks nobody again:
    /// only the change is queued.
    #[test]
    fn a_change_that_leaves_a_request_as_it_was_asks_nobody_again() {
        let (opener, frames) = Outbound::connection(ConnectionId::next(), usize::MAX, BROWSER_LINE);
        let session = opener.session();
        let pending = PendingState::default();
        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                permission_showing(CALL),
                None,
            )
            .unwrap();
        assert_eq!(asked(&frames.queue), [Value::from(id)]);
        let queued = frames.queued();

        amend_asks(
            &session,
            &[id],
            &sid(),
            tool_output(CALL, 1),
            &permission_showing(CALL),
            None,
        );

        assert_only_updates_queued_since(&frames, queued);
    }

    /// Asserts that each line `frames` holds is a session update, and that
    /// they are all it queued since it held `queued` bytes.
    fn assert_only_updates_queued_since(frames: &Frames, queued: usize) {
        let lines: Vec<Line> = frames
            .queue
            .drain()
            .map(|frame| match frame {
                Frame::Line { line, .. } => line,
                other => panic!("a live line: {:?}", other.message()),
            })
            .collect();
        assert!(lines.iter().all(|line| {
            serde_json::from_str::<Value>(line).unwrap()["method"] == SESSION_UPDATE_METHOD
        }));
        assert_eq!(
            frames.queued() - queued,
            lines.iter().map(|line| line.len()).sum::<usize>()
        );
    }

    /// A request whose change could not be framed is asked only as a
    /// stand-in from then on: a browser asked it is sent one under its id,
    /// and so is whoever attaches later, each answering as one sent a
    /// stand-in.
    #[test_case(true ; "by_the_browser_asked_it")]
    #[test_case(false ; "by_a_connection_attaching_later")]
    fn an_ask_whose_change_cannot_be_framed_is_asked_only_as_a_stand_in(by_browser: bool) {
        let (browser_id, opener, browser_frames) = browser();
        let session = opener.session();
        let pending = PendingState::default();
        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                permission_showing(CALL),
                None,
            )
            .unwrap();
        browser_frames.drain();
        let change = AskLines {
            line: frame(session_notification(&sid(), tool_output(CALL, 1), None)).unwrap(),
            projected: None,
        };

        session.amend(&change, &sid(), &[(id, None)], None, None);

        let (late_id, late, late_frames) = connection(&AskCaps::default());
        session.join(&late);
        for frames in [&browser_frames, &late_frames] {
            let stood_in: Vec<Value> = frames
                .drain()
                .map(|frame| frame.message())
                .filter(|message| message["id"] == id)
                .collect();
            let [stood_in] = stood_in.as_slice() else {
                panic!("the request once: {stood_in:?}");
            };
            assert_eq!(*replaced_mark(stood_in), true);
            assert_eq!(option_kinds(stood_in), REJECT_KINDS);
        }
        let by = if by_browser { browser_id } else { late_id };
        assert!(matches!(
            session.answer(&pending, id, by),
            Answer::First { replaced: true, .. }
        ));
    }

    /// The connection that settles a request is told it is resolved where
    /// its lines are limited, after the request queued for it again under
    /// the same id, so a browser that answered before that arrived drops it.
    /// Stdio, never asked twice, is not told.
    #[test_case(true => true ; "a_browser")]
    #[test_case(false => false ; "stdio")]
    fn the_connection_that_answers_is_told_where_its_lines_are_limited(by_browser: bool) -> bool {
        let (browser_id, opener, browser_frames) = browser();
        let session = opener.session();
        let (stdio_id, stdio, stdio_frames) = connection(&AskCaps::default());
        session.join(&stdio);
        let pending = PendingState::default();
        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                permission_showing(CALL),
                None,
            )
            .unwrap();
        amend_asks(
            &session,
            &[id],
            &sid(),
            tool_output(CALL, BROWSER_LINE),
            &permission_showing(&LIVE.repeat(BROWSER_LINE)),
            None,
        );
        let (by, frames) = if by_browser {
            (browser_id, &browser_frames)
        } else {
            (stdio_id, &stdio_frames)
        };

        session.answer(&pending, id, by);

        let sent: Vec<Value> = frames.drain().map(|frame| frame.message()).collect();
        let [.., before, last] = sent.as_slice() else {
            panic!("the request and the change: {sent:?}");
        };
        let told = last["method"] == REQUEST_RESOLVED_METHOD;
        if told {
            assert_eq!(last["params"]["requestId"], id);
            assert_eq!(before["id"], id);
        }
        told
    }

    /// Another connection that takes the request keeps it waiting for its
    /// answer, while the one that cannot take it is not counted as asked.
    #[test]
    fn an_ask_another_connection_can_be_sent_stays_pending_for_it() {
        let (browser_id, opener, browser_frames) = browser();
        let session = opener.session();
        let (other_id, other, other_frames) = connection(&AskCaps::default());
        session.join(&other);
        let pending = PendingState::default();

        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                unroutable(),
                None,
            )
            .unwrap();

        assert!(asked(&browser_frames).is_empty());
        assert_eq!(asked(&other_frames), [Value::from(id)]);
        assert!(locked(&pending).asks.contains_key(&id));
        assert!(matches!(
            session.answer(&pending, id, browser_id),
            Answer::NotAsked
        ));
        assert!(matches!(
            session.answer(&pending, id, other_id),
            Answer::First {
                replaced: false,
                ..
            }
        ));
    }

    /// A connection sent a request as a stand-in answers it as one; a
    /// connection sent it whole answers it as asked.
    #[test_case(true ; "by_the_connection_sent_a_stand_in")]
    #[test_case(false ; "by_the_connection_sent_it_whole")]
    fn an_answer_says_whether_its_connection_was_sent_a_stand_in(by_browser: bool) {
        let (browser_id, opener, browser_frames) = browser();
        let session = opener.session();
        let (other_id, other, _) = connection(&AskCaps::default());
        session.join(&other);
        let pending = PendingState::default();
        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                permission_on(CALL.to_owned(), BROWSER_LINE / LOCATION.len()),
                None,
            )
            .unwrap();
        let stand_in = browser_frames.try_recv().unwrap().message();
        assert!(
            stand_in
                .to_string()
                .contains(shape::NOT_SHOWN_IN_THE_BROWSER),
            "{stand_in}"
        );

        let by = if by_browser { browser_id } else { other_id };
        let answered = session.answer(&pending, id, by);

        assert!(matches!(
            answered,
            Answer::First { replaced, .. } if replaced == by_browser
        ));
    }

    fn tool_call(id: &str) -> SessionUpdate {
        SessionUpdate::ToolCall(ToolCall::new(ToolCallId::from(id.to_owned()), CALL))
    }

    fn tool_done(id: &str) -> SessionUpdate {
        tool_output(id, BIG_BROWSER_LINE)
    }

    /// The end of the call `id`, showing [`LIVE`] `repeats` times.
    fn tool_output(id: &str, repeats: usize) -> SessionUpdate {
        SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
            ToolCallId::from(id.to_owned()),
            ToolCallUpdateFields::new()
                .status(ToolCallStatus::Completed)
                .content(vec![ToolCallContent::from(ContentBlock::Text(
                    TextContent::new(LIVE.repeat(repeats)),
                ))]),
        ))
    }

    /// The longest tool call id whose announcement still fits a line of
    /// [`BIG_BROWSER_LINE`], by what the announcement takes besides it.
    fn longest_announced_id() -> String {
        let overhead = frame(session_notification(&sid(), tool_call(""), None))
            .unwrap()
            .len();
        "c".repeat(BIG_BROWSER_LINE - overhead)
    }

    fn methods_and_calls(frames: &Receiver<Frame>) -> Vec<(Value, Value)> {
        frames
            .drain()
            .map(|frame| frame.message())
            .map(|message| {
                let call = message["params"]["update"]["toolCallId"].clone();
                (message["method"].clone(), call)
            })
            .collect()
    }

    /// A tool call whose id fits its announcement but takes more than any
    /// connection with a line limit takes is never announced to a browser,
    /// so no card of it is left waiting for an end the browser could never
    /// be sent; the browser is told once a turn that something was not
    /// shown, by the session alone, while a stdio client is sent it all.
    #[test]
    fn a_tool_call_routed_past_the_cap_is_never_announced_to_a_browser() {
        let (page_id, page, page_frames) = big_browser();
        let session = page.session();
        let (_, stdio, stdio_frames) = connection(&AskCaps::default());
        session.join(&stdio);
        let id = longest_announced_id();
        assert!(id.len() > shape::MAX_ROUTING_BYTES);

        session.session_update(&sid(), tool_call(&id));
        session.session_update(&sid(), tool_done(&id));
        let first_turn = methods_and_calls(&page_frames);
        session.turn_started(&sid(), Some(page_id), CALL);
        session.session_update(&sid(), tool_call(&id));

        let unshown = || (Value::from(UNSHOWN_METHOD), Value::Null);
        assert_eq!(first_turn, [unshown()]);
        assert_eq!(methods_and_calls(&page_frames), [unshown()]);
        let called = Value::from(id);
        let streamed: Vec<Value> = methods_and_calls(&stdio_frames)
            .into_iter()
            .filter(|(method, _)| method == SESSION_UPDATE_METHOD)
            .map(|(_, call)| call)
            .collect();
        assert_eq!(streamed, [called.clone(), called.clone(), called]);
    }

    /// A tool call whose input parses on its own but nests past what serde
    /// parses once the call wraps it.
    fn deep_tool_call(id: &str) -> SessionUpdate {
        let input = (0..DEEP_INPUT_LEVELS).fold(Value::Null, |inner, _| Value::Array(vec![inner]));
        assert!(serde_json::from_str::<Value>(&input.to_string()).is_ok());
        let call = ToolCall::new(ToolCallId::from(id.to_owned()), CALL).raw_input(input);
        let update = SessionUpdate::ToolCall(call);
        let line = frame(session_notification(&sid(), update.clone(), None)).unwrap();
        assert!(serde_json::from_str::<Value>(&line).is_err());
        update
    }

    fn sent_lines(frames: &Receiver<Frame>) -> Vec<Line> {
        frames
            .drain()
            .map(|frame| match frame {
                Frame::Line { line, .. } => line,
                Frame::Replay(_) | Frame::End => panic!("only live lines were sent"),
            })
            .collect()
    }

    /// A call whose input nests past what serde parses is routed by its id
    /// all the same: one past the cap is never shown to a browser, start or
    /// end, while a stdio client is sent both.
    #[test]
    fn a_deep_tool_call_routed_past_the_cap_reaches_only_stdio() {
        let (_, page, page_frames) = big_browser();
        let session = page.session();
        let (_, stdio, stdio_frames) = connection(&AskCaps::default());
        session.join(&stdio);
        let id = "c".repeat(shape::MAX_ROUTING_BYTES + 1);

        session.session_update(&sid(), deep_tool_call(&id));
        session.session_update(&sid(), tool_done(&id));

        assert_eq!(
            methods_and_calls(&page_frames),
            [(Value::from(UNSHOWN_METHOD), Value::Null)]
        );
        let called = format!(r#""toolCallId":"{id}""#);
        let streamed = sent_lines(&stdio_frames);
        assert_eq!(streamed.len(), 2);
        assert!(streamed.iter().all(|line| line.contains(&called)));
    }

    /// A call whose input nests past what serde parses, routed within the
    /// cap, reaches a browser as it is written, and so does its end.
    #[test]
    fn a_deep_tool_call_routed_within_the_cap_reaches_a_browser() {
        let (_, page, page_frames) = big_browser();
        let session = page.session();
        let started = deep_tool_call(CALL);
        let start = frame(session_notification(&sid(), started.clone(), None)).unwrap();

        session.session_update(&sid(), started);
        session.session_update(&sid(), tool_done(CALL));

        let shown = sent_lines(&page_frames);
        let [shown_start, shown_end] = shown.as_slice() else {
            panic!("a start and an end: {}", shown.len());
        };
        assert_eq!(**shown_start, *start);
        let end: Value = serde_json::from_str(shown_end).unwrap();
        assert_eq!(end["params"]["update"]["toolCallId"], CALL);
        assert_eq!(end["params"]["update"]["status"], "completed");
    }

    /// Connections sharing a line limit are sent the same lines, shaped once.
    #[test]
    fn connections_sharing_a_line_limit_share_the_shaped_lines() {
        let (_, opener, first) = browser();
        let session = opener.session();
        let (_, second_browser, second) = browser();
        session.join(&second_browser);

        session.session_update(&sid(), chunk(&"x".repeat(2 * BROWSER_LINE)));

        let (first, second) = (sent_lines(&first), sent_lines(&second));
        assert!(first.len() > 1, "{}", first.len());
        assert_eq!(first.len(), second.len());
        assert!(first.iter().zip(&second).all(|(a, b)| Arc::ptr_eq(a, b)));
    }

    const BEFORE_THE_CLAIM: &str = "before the claim";
    const ON_THE_COMMISSION: &str = "on the commission";
    const AFTER_THE_FINISH: &str = "after the finish";
    const TAGGED_WITHIN_ITS_SPAN: &str = "only what the session sends between a claim and the marker that ends it names the commission";
    const SCOPED_TO_ITS_COMMISSION: &str =
        "an observer of one commission is sent its markers and tagged updates, nothing untagged";

    fn span(commission: CommissionId, kind: SpanKind) -> CommissionSpan {
        CommissionSpan {
            anchor: ItemId::generate(),
            commission,
            attempt: 1,
            kind,
            at_ms: 0,
        }
    }

    /// Attaches a connection to `session` as `observer` watches it, and what reaches it.
    fn observing(session: &Outbound, observer: Observer) -> (ConnectionId, Receiver<Frame>) {
        let (id, connection, frames) = connection(&AskCaps::default());
        session
            .begin_replay()
            .observe(&connection, Vec::new(), None, observer)
            .unwrap();
        (id, frames)
    }

    /// Each frame as an update's text or a marker's kind, with the commission it names.
    fn shown_with_commission(frames: &Receiver<Frame>) -> Vec<(String, Option<String>)> {
        frames
            .drain()
            .map(|frame| frame.message())
            .map(|message| {
                let params = &message["params"];
                let (shown, named) = if message["method"] == COMMISSION_SPAN_METHOD {
                    (&params["kind"], &params["commission"])
                } else {
                    let update = &params["update"];
                    (
                        &update["content"]["text"],
                        &update["_meta"][META_NAMESPACE][META_COMMISSION],
                    )
                };
                (
                    shown.as_str().unwrap().to_owned(),
                    named.as_str().map(str::to_owned),
                )
            })
            .collect()
    }

    /// A claim mid-turn tags what follows it with the commission and its finish leaves late
    /// output untagged; an observer of the commission is sent only its share.
    #[test]
    fn updates_name_the_commission_only_within_its_span() {
        let (_, opener, opener_frames) = connection(&AskCaps::default());
        let session = opener.session();
        let commission = CommissionId::generate();
        let (_, whole) = observing(&session, Observer::Whole);
        let (_, scoped) = observing(&session, Observer::Commission(commission.to_string()));
        let (_, elsewhere) = observing(
            &session,
            Observer::Commission(CommissionId::generate().to_string()),
        );

        session.session_update(&sid(), chunk(BEFORE_THE_CLAIM));
        session.commission_span(&sid(), &span(commission, SpanKind::Claim));
        session.session_update(&sid(), chunk(ON_THE_COMMISSION));
        session.commission_span(&sid(), &span(commission, SpanKind::Finish));
        session.session_update(&sid(), chunk(AFTER_THE_FINISH));

        let ours = Some(commission.to_string());
        let marker = |kind: SpanKind| (kind.as_str().to_owned(), ours.clone());
        let everything = vec![
            (BEFORE_THE_CLAIM.to_owned(), None),
            marker(SpanKind::Claim),
            (ON_THE_COMMISSION.to_owned(), ours.clone()),
            marker(SpanKind::Finish),
            (AFTER_THE_FINISH.to_owned(), None),
        ];
        assert_eq!(
            shown_with_commission(&opener_frames),
            everything,
            "{TAGGED_WITHIN_ITS_SPAN}"
        );
        assert_eq!(shown_with_commission(&whole), everything);
        assert_eq!(
            shown_with_commission(&scoped),
            [
                marker(SpanKind::Claim),
                (ON_THE_COMMISSION.to_owned(), ours.clone()),
                marker(SpanKind::Finish),
            ],
            "{SCOPED_TO_ITS_COMMISSION}"
        );
        assert!(
            shown_with_commission(&elsewhere).is_empty(),
            "{SCOPED_TO_ITS_COMMISSION}"
        );
    }

    /// A change to an open request's card reaches an observer as any update
    /// of the commission it falls in does, never one scoped to another
    /// commission, and asks no observer again.
    #[test]
    fn an_amended_ask_reaches_only_observers_of_its_commission() {
        let (_, opener, opener_frames) = browser();
        let session = opener.session();
        let commission = CommissionId::generate();
        let (_, whole) = observing(&session, Observer::Whole);
        let (_, scoped) = observing(&session, Observer::Commission(commission.to_string()));
        let (_, elsewhere) = observing(
            &session,
            Observer::Commission(CommissionId::generate().to_string()),
        );
        let pending = PendingState::default();
        let id = session
            .ask(
                &pending,
                AskKind::ResolvedPermission,
                Rendering::Permission,
                permission_showing(CALL),
                None,
            )
            .unwrap();
        session.commission_span(&sid(), &span(commission, SpanKind::Claim));
        for frames in [&opener_frames, &whole, &scoped, &elsewhere] {
            frames.drain().for_each(drop);
        }

        amend_asks(
            &session,
            &[id],
            &sid(),
            tool_output(CALL, BROWSER_LINE),
            &permission_showing(&LIVE.repeat(BROWSER_LINE)),
            None,
        );

        let methods = |frames: &Receiver<Frame>| -> Vec<(Value, Value)> {
            frames
                .drain()
                .map(|frame| frame.message())
                .map(|message| (message["method"].clone(), message["id"].clone()))
                .collect()
        };
        let update = (Value::from(SESSION_UPDATE_METHOD), Value::Null);
        assert_eq!(
            methods(&opener_frames),
            [
                update.clone(),
                (Value::from(REQUEST_PERMISSION_METHOD), Value::from(id))
            ]
        );
        assert_eq!(methods(&whole), slice::from_ref(&update));
        assert_eq!(methods(&scoped), [update], "{SCOPED_TO_ITS_COMMISSION}");
        assert!(methods(&elsewhere).is_empty(), "{SCOPED_TO_ITS_COMMISSION}");
    }

    /// A request another connection answered is withdrawn from a client of
    /// standard subagent sessions as ACP cancels a request, and dismissed
    /// from every other one as resolved.
    #[test]
    fn an_answered_ask_is_cancelled_where_the_client_reads_only_standard_acp() {
        let (opener_id, opener, _) = connection(&AskCaps::default());
        let session = opener.session();
        let (_, standard, standard_frames) = connection(&AskCaps::default());
        standard.child_view(ChildView::Standard);
        session.join(&standard);
        let (_, projected, projected_frames) = connection(&AskCaps::default());
        projected.child_view(ChildView::Projected);
        session.join(&projected);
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
        for frames in [&standard_frames, &projected_frames] {
            assert_eq!(asked(frames), [Value::from(id)]);
        }

        assert!(matches!(
            session.answer(&pending, id, opener_id),
            Answer::First { .. }
        ));

        let dismissed = |frames: &Receiver<Frame>| -> Vec<(Value, Value)> {
            frames
                .drain()
                .map(|frame| frame.message())
                .map(|message| {
                    (
                        message["method"].clone(),
                        message["params"]["requestId"].clone(),
                    )
                })
                .collect()
        };
        assert_eq!(
            dismissed(&standard_frames),
            [(Value::from(CANCEL_REQUEST_METHOD), Value::from(id))]
        );
        assert_eq!(
            dismissed(&projected_frames),
            [(Value::from(REQUEST_RESOLVED_METHOD), Value::from(id))]
        );
    }

    /// An observer is asked nothing, its answer to what others were asked is refused rather
    /// than applied, and it counts as no controller.
    #[test]
    fn an_observer_is_asked_nothing_and_its_answer_is_refused() {
        let (opener_id, opener, opener_frames) = connection(&AskCaps::default());
        let session = opener.session();
        let (observer_id, observer_frames) = observing(&session, Observer::Whole);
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

        assert_eq!(asked(&opener_frames).len(), 1);
        assert!(asked(&observer_frames).is_empty());
        assert!(session.observes(observer_id) && !session.observes(opener_id));
        assert!(session.refuse_observer_answer(&sid(), id, observer_id));
        assert!(!session.refuse_observer_answer(&sid(), id, opener_id));
        let refused: Vec<Value> = observer_frames
            .drain()
            .map(|frame| frame.message())
            .collect();
        assert_eq!(refused.len(), 1, "{refused:#?}");
        assert_eq!(refused[0]["method"], REQUEST_REFUSED);
        assert_eq!(refused[0]["params"]["message"], OBSERVING);
        assert!(matches!(
            session.answer(&pending, id, observer_id),
            Answer::NotAsked
        ));
        assert!(matches!(
            session.answer(&pending, id, opener_id),
            Answer::First { .. }
        ));
    }

    fn running_output(text: &str) -> SessionUpdate {
        structured::running_output(translate::tool_output(SHELL_CALL, None, text))
    }

    /// What a command printed so far is set again whole each time, so the buffer keeps only
    /// the latest, and a command printing past the buffer's cap still leaves a load whole: a
    /// plain client joining reads the latest, a structured one the tail alone.
    #[test_case(false => vec![LIVE.to_owned()] ; "a_plain_client")]
    #[test_case(true => Vec::<String>::new() ; "a_structured_client")]
    fn a_long_command_leaves_a_load_only_its_latest_output(structured: bool) -> Vec<String> {
        let (_, session, _) = opened();
        session.keep_runs(SavedRun::default());
        let large = "x".repeat(RUN_BUFFER_BYTES / OVERFLOWING_CHUNKS);
        for _ in 0..=OVERFLOWING_CHUNKS {
            session.run_update(&sid(), Some(RUN), running_output(&large), None, None);
        }
        session.run_update(&sid(), Some(RUN), running_output(LIVE), None, None);
        let (_, late, frames) = connection(&AskCaps::default());
        late.structured(structured);

        session.attach(&late, &sid(), || Ok(Vec::new())).unwrap();

        shown_output(&frames)
    }

    fn shown_output(frames: &Receiver<Frame>) -> Vec<String> {
        frames
            .drain()
            .filter_map(|frame| {
                let text = frame.message()["params"]["update"]["content"][0]["content"]["text"]
                    .as_str()?
                    .to_owned();
                Some(text.trim_matches('`').trim().to_owned())
            })
            .collect()
    }

    /// A busy command sets its output again many times while a connection's reload is read,
    /// past what a reload holds back in all, and the reload still succeeds: it holds only the
    /// latest of each, which the connection, plain, is told once after the replay.
    #[test]
    fn a_reload_during_a_busy_command_holds_only_its_latest_output() {
        let (_, opener, frames) = connection(&AskCaps::default());
        let session = opener.session();
        let mut reading = session.begin_replay();
        reading.pause(&opener, 0);
        let half = "x".repeat(RUN_BUFFER_BYTES / OVERFLOWING_CHUNKS / 2);
        for _ in 0..=OVERFLOWING_CHUNKS {
            session.run_update(&sid(), Some(RUN), running_output(&half), None, None);
            session.call_tail(SHELL_CALL, RUN, shell_tail_notice(SHELL_CALL, &half));
        }
        session.run_update(&sid(), Some(RUN), running_output(LIVE), None, None);
        let held = shown_output(&frames);

        reading.attach(&opener, Vec::new(), None, None).unwrap();
        drop(reading);

        assert_eq!(
            (held, shown_output(&frames)),
            (Vec::new(), vec![LIVE.to_owned()])
        );
    }

    fn shell_tail_notice(call: &str, tail: &str) -> Value {
        json!({
            "sessionId": SESSION, "runId": RUN,
            "event": { "type": SHELL_OUTPUT_EVENT, "toolCallId": call, "tail": tail, "bytes": tail.len() },
        })
    }

    fn task_tail_notice(subagent: Option<&str>, tail: &str) -> Value {
        let mut event = json!({
            "type": TASK_OUTPUT_EVENT, "taskId": BACKGROUND_TASK, "invocationId": BACKGROUND_TASK,
            "toolCallId": BACKGROUND_CALL, "state": RUNNING_STATE, "tail": tail, "bytes": tail.len(),
        });
        if let Some(subagent) = subagent {
            event[SUBAGENT_FIELD] = json!(subagent);
        }
        json!({ "sessionId": SESSION, "runId": null, "event": event })
    }

    fn tell_call(session: &Outbound, tail: &str) {
        session.call_tail(SHELL_CALL, RUN, shell_tail_notice(SHELL_CALL, tail));
    }

    fn tell_nested_call(session: &Outbound, tail: &str) {
        session.call_tail(
            NESTED_SHELL_CALL,
            RUN,
            shell_tail_notice(NESTED_SHELL_CALL, tail),
        );
    }

    fn tell_task(session: &Outbound, tail: &str) {
        session.task_tail(BACKGROUND_TASK, None, task_tail_notice(None, tail));
    }

    fn tell_childs_task(session: &Outbound, tail: &str) {
        session.task_tail(
            BACKGROUND_TASK,
            Some(WORKING),
            task_tail_notice(Some(WORKING), tail),
        );
    }

    fn told_tails(frames: &Receiver<Frame>) -> Vec<String> {
        frames
            .drain()
            .map(|frame| frame.message())
            .filter(|message| message["method"] == structured::EVENT_METHOD)
            .filter_map(|message| Some(message["params"]["event"]["tail"].as_str()?.to_owned()))
            .collect()
    }

    /// A connection joining mid-command is told what each shell running printed last, once,
    /// after the run's updates, until the call is done or its run ended. A background shell's
    /// is kept while it runs.
    #[test_case(tell_call, |_: &Outbound| () => vec![NEXT.to_owned()] ; "while_it_runs")]
    #[test_case(tell_call, |session: &Outbound| session.shell_done(SHELL_CALL) => Vec::<String>::new() ; "once_it_is_done")]
    #[test_case(tell_nested_call, |session: &Outbound| session.shell_done(SHELL_CALL) => Vec::<String>::new() ; "once_the_call_it_ran_in_is_done")]
    #[test_case(tell_call, |session: &Outbound| session.runs_ended_before(RUN + 1) => Vec::<String>::new() ; "once_its_run_ended")]
    #[test_case(tell_task, |session: &Outbound| session.runs_ended_before(RUN + 1) => vec![NEXT.to_owned()] ; "a_background_shell_past_a_run")]
    #[test_case(tell_task, |session: &Outbound| session.task_outputs_running(|_| false) => Vec::<String>::new() ; "a_background_shell_that_stopped")]
    fn a_joiner_is_told_a_running_shells_latest_tail(
        tell: fn(&Outbound, &str),
        then: fn(&Outbound),
    ) -> Vec<String> {
        let (_, session, _) = opened();
        session.keep_runs(SavedRun::default());
        for tail in [LIVE, NEXT] {
            tell(&session, tail);
        }
        then(&session);
        let (_, late, frames) = connection(&AskCaps::default());
        late.structured(true);

        session.attach(&late, &sid(), || Ok(Vec::new())).unwrap();

        told_tails(&frames)
    }

    /// A subagent's background shell is told, live and to a joiner, only to a connection
    /// reading child sessions, and the session's own to every one.
    #[test_case(tell_childs_task, ChildView::Sessions => (vec![LIVE.to_owned(), NEXT.to_owned()], vec![NEXT.to_owned()]) ; "a_subagents_to_child_sessions")]
    #[test_case(tell_childs_task, ChildView::Standard => (Vec::<String>::new(), Vec::<String>::new()) ; "a_subagents_to_standard_subagent_sessions")]
    #[test_case(tell_childs_task, ChildView::Projected => (Vec::<String>::new(), Vec::<String>::new()) ; "a_subagents_to_the_parents_transcript")]
    #[test_case(tell_task, ChildView::Standard => (vec![LIVE.to_owned(), NEXT.to_owned()], vec![NEXT.to_owned()]) ; "the_sessions_own_to_standard_subagent_sessions")]
    fn a_background_shell_is_told_where_its_owner_is_read(
        tell: fn(&Outbound, &str),
        view: ChildView,
    ) -> (Vec<String>, Vec<String>) {
        let (_, session, _) = opened();
        session.keep_runs(SavedRun::default());
        let (_, watching, watched) = connection(&AskCaps::default());
        watching.structured(true);
        watching.child_view(view);
        session
            .attach(&watching, &sid(), || Ok(Vec::new()))
            .unwrap();
        watched.drain().for_each(drop);

        for tail in [LIVE, NEXT] {
            tell(&session, tail);
        }
        let (_, late, joined) = connection(&AskCaps::default());
        late.structured(true);
        late.child_view(view);
        session.attach(&late, &sid(), || Ok(Vec::new())).unwrap();

        (told_tails(&watched), told_tails(&joined))
    }

    /// A shell's tail tagged with the commission the session works on reaches an observer of
    /// that commission, live and when it attaches, and never one of another.
    #[test_case(true => (vec![LIVE.to_owned()], vec![LIVE.to_owned()]) ; "an_observer_of_its_commission")]
    #[test_case(false => (Vec::<String>::new(), Vec::<String>::new()) ; "an_observer_of_another_commission")]
    fn a_tail_reaches_observers_of_its_commission(ours: bool) -> (Vec<String>, Vec<String>) {
        let (_, opener, _) = connection(&AskCaps::default());
        let session = opener.session();
        session.keep_runs(SavedRun::default());
        let commission = CommissionId::generate();
        let observed = if ours {
            commission
        } else {
            CommissionId::generate()
        };
        let observer = || Observer::Commission(observed.to_string());
        let (_, watching, watched) = connection(&AskCaps::default());
        watching.structured(true);
        session
            .begin_replay()
            .observe(&watching, Vec::new(), None, observer())
            .unwrap();
        session.commission_span(&sid(), &span(commission, SpanKind::Claim));
        watched.drain().for_each(drop);

        tell_call(&session, LIVE);
        let (_, late, joined) = connection(&AskCaps::default());
        late.structured(true);
        session
            .begin_replay()
            .observe(&late, Vec::new(), None, observer())
            .unwrap();

        (told_tails(&watched), told_tails(&joined))
    }

    /// A connection reading standard subagent sessions is sent what a child's running call
    /// printed, structured or not, without what keeps it from structured clients elsewhere, and
    /// never another update a structured client is not sent.
    #[test_case(true, true => true ; "running_output_to_a_structured_client")]
    #[test_case(true, false => true ; "running_output_to_a_plain_client")]
    #[test_case(false, true => false ; "another_plain_update_to_a_structured_client")]
    #[test_case(false, false => true ; "another_plain_update_to_a_plain_client")]
    fn a_standard_subagent_session_is_sent_running_output_alone(
        running: bool,
        structured: bool,
    ) -> bool {
        let (_, session, _) = opened();
        let (_, standard, frames) = connection(&AskCaps::default());
        standard.child_view(ChildView::Standard);
        standard.structured(structured);
        session.join(&standard);
        let printed = translate::tool_output(SHELL_CALL, None, LIVE);
        let update = if running {
            structured::running_output(printed)
        } else {
            structured::only_plain(printed)
        };

        session.subagent_update(WORKING, &SessionId::from(WORKING_SESSION), update, None);

        frames.drain().any(|frame| {
            let update = &frame.message()["params"]["update"];
            update["content"].to_string().contains(LIVE)
                && update["_meta"][META_NAMESPACE]
                    .get(structured::PLAIN_ONLY)
                    .is_none()
        })
    }

    /// A tail told while a connection's reload is read waits behind the replay, which ends
    /// with the latest, so the connection is told it once and never ahead of the replay.
    #[test]
    fn a_tail_told_during_a_reload_reaches_it_once_after_the_replay() {
        let (_, opener, frames) = connection(&AskCaps::default());
        opener.structured(true);
        let session = opener.session();
        session.keep_runs(SavedRun::default());
        tell_call(&session, LIVE);
        let live = told_tails(&frames);
        let mut reading = session.begin_replay();
        reading.pause(&opener, 0);

        tell_call(&session, NEXT);
        let held = told_tails(&frames);
        reading.attach(&opener, Vec::new(), None, None).unwrap();
        drop(reading);

        assert_eq!(
            (live, held, told_tails(&frames)),
            (vec![LIVE.to_owned()], Vec::new(), vec![NEXT.to_owned()])
        );
    }

    #[test]
    fn a_session_keeps_the_tails_of_only_so_many_shells() {
        let (_, session, _) = opened();
        session.keep_runs(SavedRun::default());
        let calls: Vec<String> = (0..=MAX_KEPT_TAILS)
            .map(|n| format!("{SHELL_CALL}-{n}"))
            .collect();
        for call in &calls {
            session.call_tail(call, RUN, shell_tail_notice(call, call));
        }
        let (_, late, frames) = connection(&AskCaps::default());
        late.structured(true);

        session.attach(&late, &sid(), || Ok(Vec::new())).unwrap();

        assert_eq!(told_tails(&frames), calls[1..]);
    }
}
