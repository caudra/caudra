//! Taking over a session a terminal holds: the server asks that terminal to
//! let go, waits for its lease to be free and its last save to be stored,
//! then opens the session in its own host, so the lease moves straight from
//! the terminal to this server and the page attaches to it there.

use std::collections::HashSet;
use std::process;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use caudra_agent::peers::{RELEASE_LIMIT, RELEASE_SUPPORTED, ReleaseFailure, ReleaseWhen};
use caudra_storage::id::{SessionId, SessionRef};
use caudra_storage::sessions::{
    OpenSession, SessionDatabase, SessionError, private_sessions_within, session_holder,
};
use caudra_storage::{StateDir, StorageError};
use futures_lite::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use futures_util::future::BoxFuture;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::task::{self, JoinError};
use tokio::time::{self, Instant};

use crate::ServeError;
use crate::acp_socket::{AcpConnector, SOCKET_LIMITS};
use crate::client::Client;
use crate::instance::{read_record, record_path};
use crate::lifetime::Lifetime;
use crate::link::spawn_blocking;
use crate::node::NodeState;
use crate::projects::{ProjectError, SessionDirectories};
use crate::removals::Unsettled;

pub(crate) const TAKE_OVER_PATH: &str = "/sessions/{id}/take-over";
/// How long the terminal holding a session gets to let go of it; shorter
/// in tests, so one that waits it out stays quick.
const TERMINAL_WITHIN: Duration = if cfg!(test) {
    Duration::from_secs(2)
} else {
    RELEASE_LIMIT
};
/// How long a take-over waits for the terminal to let go and its lease to
/// be free.
const TAKE_OVER_WITHIN: Duration = TERMINAL_WITHIN.saturating_add(LEASE_MARGIN);
/// What a take-over keeps back from the terminal's deadline to watch its
/// lease free: the time a terminal that went away while asked takes to
/// store its last save, and the slack a lease takes to free once its
/// process lets go. A terminal that answers has stored its save already.
const LEASE_MARGIN: Duration = if cfg!(test) {
    Duration::from_secs(1)
} else {
    EXIT_SAVE_SLACK.saturating_add(LEASE_SLACK)
};
const EXIT_SAVE_SLACK: Duration = Duration::from_secs(2);
const LEASE_SLACK: Duration = Duration::from_secs(1);
/// How long the server's host gets to open a session freed for it.
const OPEN_WITHIN: Duration = if cfg!(test) {
    Duration::from_secs(2)
} else {
    Duration::from_secs(15)
};
/// How long a whole take-over may take, so one stuck on the lock every
/// lease takes, which a frozen process may hold, still answers, and the
/// next take-over of the session may start.
const HAND_OVER_WITHIN: Duration = TAKE_OVER_WITHIN.saturating_add(OPEN_WITHIN);
/// Long enough past [`HAND_OVER_WITHIN`] for the answer to be written.
const ANSWER_SLACK: Duration = Duration::from_secs(2);
/// How long a session this server opened for a take-over waits for a page
/// to attach before it is closed, freeing it for any process to open.
const UNCLAIMED_PRELOAD_TTL: Duration = if cfg!(test) {
    Duration::from_millis(200)
} else {
    Duration::from_secs(60)
};
/// How often a take-over looks whether the lease is free and the save in.
const LEASE_POLL: Duration = Duration::from_millis(25);
/// How long a take-over waits for the lock every lease takes to see who
/// holds the session, which a process that stopped responding may keep.
const LEASE_PROBE_WITHIN: Duration = if cfg!(test) {
    Duration::from_millis(200)
} else {
    Duration::from_secs(2)
};
/// How many take-overs may be under way on this server at once, each
/// waiting on a thread of its own.
const MAX_TAKE_OVERS: usize = 8;
/// What each way of the connection that opens a taken-over session holds.
const OPEN_PIPE_BYTES: usize = 64 * 1024;
pub(crate) const TAKE_OVER_UNSUPPORTED: &str = "Taking over a session from a terminal is not supported on this platform. Quit Caudra in that terminal, then open the session here.";
pub(crate) const TAKE_OVER_UNDER_WAY: &str =
    "Another take-over of this session is under way, so it stays in use";
const LEASE_LOCKED: &str = "Another Caudra process is holding the session lock and not letting go, so the session cannot be taken over right now. Try again shortly.";
const TAKE_OVERS_CROWDED: &str =
    "Too many take-overs are under way on this server. Try again once one ends.";
const UNKNOWN_SESSION: &str = "No session has that id";
pub(crate) const NOT_SERVING: &str =
    "No Caudra server runs for this state directory. Start one with caudra serve, then try again.";
const STORE_UNREADABLE: &str = "the session store could not be read";
const OPEN_TIMED_OUT: &str = "it did not open in time";
const HOST_HUNG_UP: &str = "the server's host closed the connection";
const JSONRPC_FIELD: &str = "jsonrpc";
const JSONRPC_VERSION: &str = "2.0";
const ID_FIELD: &str = "id";
const METHOD_FIELD: &str = "method";
const PARAMS_FIELD: &str = "params";
const ERROR_FIELD: &str = "error";
const MESSAGE_FIELD: &str = "message";
const SESSION_ID_FIELD: &str = "sessionId";
const CWD_FIELD: &str = "cwd";
const MCP_SERVERS_FIELD: &str = "mcpServers";
const PROTOCOL_VERSION_FIELD: &str = "protocolVersion";
const CLIENT_CAPABILITIES_FIELD: &str = "clientCapabilities";
const CLIENT_INFO_FIELD: &str = "clientInfo";
const ELICITATION_FIELD: &str = "elicitation";
const FORM_FIELD: &str = "form";
const META_FIELD: &str = "_meta";
const NAME_FIELD: &str = "name";
const TITLE_FIELD: &str = "title";
const VERSION_FIELD: &str = "version";
const INITIALIZE_METHOD: &str = "initialize";
const RESUME_METHOD: &str = "session/resume";
const INITIALIZE_ID: u64 = 1;
const RESUME_ID: u64 = 2;
/// What the page says of itself when it connects, which the server says
/// too when it opens a session for a page: a session keeps the profile of
/// the connection that opened it.
const PROTOCOL_VERSION: u16 = 1;
const PAGE_NAME: &str = "caudra-web";
const PAGE_TITLE: &str = "Caudra web";
const PAGE_VERSION: &str = "0";
const CHILD_WORK_META: &str = "caudra/childWork";
const CAUDRA_META: &str = "caudra";
/// Asks the host to leave what a restart cut off for the page that attaches
/// next, which is the one to show it, not this opening.
const LEAVE_INTERRUPTED_META: &str = "leaveInterrupted";

#[derive(Debug, thiserror::Error)]
pub(crate) enum TakeOverRefusal {
    #[error("{TAKE_OVER_UNSUPPORTED}")]
    Unsupported,
    #[error("{UNKNOWN_SESSION}")]
    Unknown,
    #[error("{TAKE_OVER_UNDER_WAY}")]
    UnderWay,
    #[error("{TAKE_OVERS_CROWDED}")]
    Crowded,
    #[error("{LEASE_LOCKED}")]
    LeaseLocked,
    #[error(
        "The program holding this session (pid {0}) cannot be asked to let go of it. Quit it there, then open the session here."
    )]
    NotTerminal(u32),
    #[error(
        "The terminal holding this session (pid {0}) did not let go of it within {within} s, so it keeps it.",
        within = TERMINAL_WITHIN.as_secs()
    )]
    TimedOut(u32),
    #[error("The terminal holding this session (pid {pid}) kept it: {reason}")]
    Refused { pid: u32, reason: String },
    #[error(
        "The terminal holding this session (pid {0}) has unsaved edits in its workbench, so it keeps it. Save or discard them there, then take it over."
    )]
    UnsavedEdits(u32),
    #[error("The session was let go of, but this server could not open it: {0}")]
    NotOpened(String),
    #[error(
        "The session is still moving out of a worktree being removed. Take it over again once the removal ends."
    )]
    StillMoving,
    #[error("The session is being deleted here, so it cannot be opened.")]
    BeingDeleted,
    #[error(
        "The take-over did not finish within {within} s, so the session stays where it is.",
        within = HAND_OVER_WITHIN.as_secs()
    )]
    Stalled,
    #[error("session directory: {0}")]
    Directory(ProjectError),
    #[error("session store: {0}")]
    Store(#[from] SessionError),
    #[error("take-over task: {0}")]
    Task(#[from] JoinError),
}

impl IntoResponse for TakeOverRefusal {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::Unsupported => StatusCode::NOT_IMPLEMENTED,
            Self::Unknown => StatusCode::NOT_FOUND,
            Self::UnderWay
            | Self::NotTerminal(_)
            | Self::Refused { .. }
            | Self::UnsavedEdits(_)
            | Self::NotOpened(_)
            | Self::StillMoving
            | Self::BeingDeleted => StatusCode::CONFLICT,
            Self::TimedOut(_) | Self::Stalled => StatusCode::GATEWAY_TIMEOUT,
            Self::Crowded | Self::LeaseLocked => StatusCode::SERVICE_UNAVAILABLE,
            Self::Store(_) | Self::Task(_) | Self::Directory(_) => {
                tracing::error!(error = %self, "take-over failed");
                return (StatusCode::INTERNAL_SERVER_ERROR, STORE_UNREADABLE).into_response();
            }
        };
        (status, self.to_string()).into_response()
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct TakeOverRequest {
    #[serde(default)]
    when: ReleaseWhen,
}

/// Moves `session`, which a terminal of this machine holds, to the server of `state_dir`: the
/// server asks the terminal to let go of it as `when` says, then opens it in its own host.
/// Blocks until the server answered; the error is why the session stayed where it was.
pub fn move_to_server(
    state_dir: &StateDir,
    session: SessionId,
    when: ReleaseWhen,
) -> Result<(), String> {
    let record = match read_record(&record_path(state_dir)) {
        Ok(Some(record)) => record,
        Ok(None) => return Err(NOT_SERVING.to_owned()),
        Err(error) => return Err(error.to_string()),
    };
    Client::new()
        .and_then(|client| {
            client.take_over(
                &record,
                session,
                &TakeOverRequest { when },
                HAND_OVER_WITHIN + ANSWER_SLACK,
            )
        })
        .map_err(|error| match error {
            ServeError::Refused { said, .. } if !said.is_empty() => said,
            error => error.to_string(),
        })
}

/// The session is open here for the page to attach to, its last save at
/// `write_version`.
#[derive(Debug, PartialEq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct TakenOver {
    #[serde(rename = "writeVersion")]
    write_version: Option<i64>,
}

/// Asks the process of this machine that holds a session to let go of it.
pub(crate) trait Releaser: Send + Sync {
    /// Asks the holder of `session` to let go of it as `when` says, waiting
    /// up to `within`. Answers the write version of the holder's last save.
    fn release(
        &self,
        session: SessionId,
        when: ReleaseWhen,
        within: Duration,
    ) -> BoxFuture<'_, Result<Option<i64>, ReleaseFailure>>;
}

/// What asks the holders a take-over asks, none where nothing can, and the
/// sessions one is under way for, one at a time each.
pub(crate) struct TakeOvers {
    releaser: Option<Arc<dyn Releaser>>,
    under_way: Arc<Mutex<HashSet<SessionId>>>,
}

/// Marks a session's take-over under way until dropped.
struct UnderWay {
    sessions: Arc<Mutex<HashSet<SessionId>>>,
    session: SessionId,
}

impl Drop for UnderWay {
    fn drop(&mut self) {
        under_way(&self.sessions).remove(&self.session);
    }
}

fn under_way(sessions: &Mutex<HashSet<SessionId>>) -> MutexGuard<'_, HashSet<SessionId>> {
    sessions.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Who holds a session's lease.
enum Holding {
    Free,
    /// The server's own host.
    Here,
    /// The server's own host, which is deleting it.
    Deleting,
    /// Another process, named where its lease says.
    Elsewhere(Option<u32>),
}

impl TakeOvers {
    pub(crate) fn new(releaser: Option<Arc<dyn Releaser>>) -> Self {
        Self {
            releaser,
            under_way: Arc::default(),
        }
    }

    /// Marks `session`'s take-over under way, refused while one is, or
    /// [`MAX_TAKE_OVERS`] of any are.
    fn start(&self, session: SessionId) -> Result<UnderWay, TakeOverRefusal> {
        let mut under_way = under_way(&self.under_way);
        if under_way.contains(&session) {
            return Err(TakeOverRefusal::UnderWay);
        }
        if under_way.len() >= MAX_TAKE_OVERS {
            return Err(TakeOverRefusal::Crowded);
        }
        under_way.insert(session);
        Ok(UnderWay {
            sessions: Arc::clone(&self.under_way),
            session,
        })
    }

    /// Opens `session` in the server's host for the page to attach to, by
    /// asking the terminal holding it to let go as `when` says. A session
    /// the host runs already is open at once, and one nothing holds is left
    /// for the page to open. It goes on, one at a time, whether or not the
    /// page waits for it, for at most [`HAND_OVER_WITHIN`].
    async fn take_over(
        &self,
        session: SessionId,
        when: ReleaseWhen,
        state_dir: StateDir,
        directories: SessionDirectories,
        host: Arc<dyn AcpConnector>,
    ) -> Result<TakenOver, TakeOverRefusal> {
        if !RELEASE_SUPPORTED {
            return Err(TakeOverRefusal::Unsupported);
        }
        let under_way = self.start(session)?;
        let releaser = self.releaser.clone();
        task::spawn(async move {
            let _under_way = under_way;
            let handing = hand_over(releaser, session, when, &state_dir, &directories, host);
            time::timeout(HAND_OVER_WITHIN, handing)
                .await
                .unwrap_or(Err(TakeOverRefusal::Stalled))
        })
        .await?
    }
}

/// [`TakeOvers::take_over`] once it is the one under way. The terminal is
/// asked once, given [`TAKE_OVER_WITHIN`] less [`LEASE_MARGIN`], the
/// margin kept to see its lease free and the store hold at least its last
/// save, also once it went away while asked or answered too late, having
/// let go as its time ran out; past [`TAKE_OVER_WITHIN`] the terminal
/// keeps the session. A later save than its last, made meanwhile,
/// is what opens here, where the session works once no removal is moving
/// it, and is closed again should no page attach to it in time.
async fn hand_over(
    releaser: Option<Arc<dyn Releaser>>,
    session: SessionId,
    when: ReleaseWhen,
    state_dir: &StateDir,
    directories: &SessionDirectories,
    host: Arc<dyn AcpConnector>,
) -> Result<TakenOver, TakeOverRefusal> {
    let deadline = Instant::now() + TAKE_OVER_WITHIN;
    let pid = match holding(state_dir, session, Arc::clone(&host)).await? {
        Holding::Here => return stored_version(state_dir, session).await.map(TakenOver::at),
        Holding::Deleting => return Err(TakeOverRefusal::BeingDeleted),
        Holding::Free => {
            let stored = stored_version(state_dir, session).await?;
            return stored
                .map(|stored| TakenOver::at(Some(stored)))
                .ok_or(TakeOverRefusal::Unknown);
        }
        Holding::Elsewhere(None) => return Err(TakeOverRefusal::Unsupported),
        Holding::Elsewhere(Some(pid)) => pid,
    };
    let Some(releaser) = releaser else {
        return Err(TakeOverRefusal::NotTerminal(pid));
    };
    let within = deadline
        .saturating_duration_since(Instant::now())
        .saturating_sub(LEASE_MARGIN);
    let answer = releaser.release(session, when, within).await;
    let (saved, past_deadline) = match answer {
        Ok(saved) => (saved, TakeOverRefusal::TimedOut(pid)),
        Err(ReleaseFailure::TimedOut) => (None, TakeOverRefusal::TimedOut(pid)),
        Err(ReleaseFailure::Gone(reason)) => (None, TakeOverRefusal::Refused { pid, reason }),
        Err(failure) => return Err(refusal(failure, pid)),
    };
    if !free_by(state_dir, session, saved, deadline).await? {
        return Err(past_deadline);
    }
    let cwd = match directories.read(session).await {
        Ok(Some(stored)) => stored.cwd,
        Ok(None) => return Err(TakeOverRefusal::Unknown),
        Err(Unsettled::Moving) => return Err(TakeOverRefusal::StillMoving),
        Err(Unsettled::Read(error)) => return Err(TakeOverRefusal::Directory(error)),
    };
    time::timeout(OPEN_WITHIN, open_here(&host, session, &cwd))
        .await
        .map_err(|_| TakeOverRefusal::NotOpened(OPEN_TIMED_OUT.into()))??;
    stored_version(state_dir, session).await.map(TakenOver::at)
}

fn refusal(failure: ReleaseFailure, pid: u32) -> TakeOverRefusal {
    match failure {
        ReleaseFailure::NotListed => TakeOverRefusal::NotTerminal(pid),
        ReleaseFailure::TimedOut => TakeOverRefusal::TimedOut(pid),
        ReleaseFailure::Unsupported => TakeOverRefusal::Unsupported,
        ReleaseFailure::UnsavedEdits => TakeOverRefusal::UnsavedEdits(pid),
        ReleaseFailure::Refused(reason)
        | ReleaseFailure::Gone(reason)
        | ReleaseFailure::Unavailable(reason) => TakeOverRefusal::Refused { pid, reason },
    }
}

impl TakenOver {
    fn at(write_version: Option<i64>) -> Self {
        Self { write_version }
    }
}

/// Who holds `session`'s lease: the server's own host, as it lists the
/// sessions it has open or is deleting, whose delete lists it before it
/// takes the lease, else whoever probing only that lease finds.
async fn holding(
    state_dir: &StateDir,
    session: SessionId,
    host: Arc<dyn AcpConnector>,
) -> Result<Holding, TakeOverRefusal> {
    let state_dir = state_dir.clone();
    task::spawn_blocking(move || {
        let listed = host
            .open_sessions()
            .and_then(|open| open.into_iter().find(|open| open.id == session));
        match listed {
            Some(OpenSession { cwd: None, .. }) => return Ok(Holding::Deleting),
            Some(_) => return Ok(Holding::Here),
            None => {}
        }
        Ok(
            match probed(session_holder(&state_dir, session, LEASE_PROBE_WITHIN))? {
                None => Holding::Free,
                Some(held) if held.pid == Some(process::id()) => Holding::Here,
                Some(held) => Holding::Elsewhere(held.pid),
            },
        )
    })
    .await?
}

/// What probing a lease found, the lock it takes kept past the probe's
/// wait refusing the take-over with why.
fn probed<T>(probe: Result<T, SessionError>) -> Result<T, TakeOverRefusal> {
    probe.map_err(|error| match error {
        SessionError::LeaseLockBusy { .. } => TakeOverRefusal::LeaseLocked,
        error => TakeOverRefusal::Store(error),
    })
}

/// Closes `session` once [`UNCLAIMED_PRELOAD_TTL`] has passed, should the
/// host's client `opener` have opened it and no page attached to it by
/// then, so a session opened for a page that never came frees its lease.
/// One still starting by then closes once started; a later opening of the
/// session, by a page, is left alone.
fn close_if_unclaimed(host: Arc<dyn AcpConnector>, session: SessionId, opener: u64) {
    task::spawn(async move {
        time::sleep(UNCLAIMED_PRELOAD_TTL).await;
        let closing = task::spawn_blocking(move || host.close_unclaimed(session, opener));
        if let Ok(true) = closing.await {
            tracing::info!(%session, "closed a session taken over that no page attached to");
        }
    });
}

/// Waits until `deadline` for no process to hold `session`'s lease and the
/// store to hold at least the save at `saved`. Whether it came to pass.
async fn free_by(
    state_dir: &StateDir,
    session: SessionId,
    saved: Option<i64>,
    deadline: Instant,
) -> Result<bool, TakeOverRefusal> {
    loop {
        if free_with(state_dir, session, saved).await? {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        time::sleep(LEASE_POLL).await;
    }
}

/// Whether no process holds `session`'s lease and the store holds at least
/// the save at `saved`.
async fn free_with(
    state_dir: &StateDir,
    session: SessionId,
    saved: Option<i64>,
) -> Result<bool, TakeOverRefusal> {
    let probed = state_dir.clone();
    let held = task::spawn_blocking(move || {
        !matches!(
            session_holder(&probed, session, LEASE_PROBE_WITHIN),
            Ok(None)
        )
    })
    .await?;
    if held {
        return Ok(false);
    }
    Ok(stored_version(state_dir, session).await? >= saved)
}

async fn stored_version(
    state_dir: &StateDir,
    session: SessionId,
) -> Result<Option<i64>, TakeOverRefusal> {
    read_store(state_dir, move |database| database.write_version(session)).await
}

/// What `read` finds in the store, `None` while there is none.
async fn read_store<T: Send + 'static>(
    state_dir: &StateDir,
    read: impl FnOnce(&SessionDatabase) -> Result<Option<T>, SessionError> + Send + 'static,
) -> Result<Option<T>, TakeOverRefusal> {
    let state_dir = state_dir.clone();
    Ok(
        task::spawn_blocking(move || match SessionDatabase::open_read_only(&state_dir) {
            Err(SessionError::Storage(StorageError::NotFound(_))) => Ok(None),
            opened => read(&opened?),
        })
        .await??,
    )
}

/// Opens `session`, which works in `cwd`, in the server's host as a page
/// resuming it does, so its lease is held here. The session outlives the
/// connection that opened it, which ends once the host has answered, and
/// is closed again should no page attach to it in time.
async fn open_here(
    host: &Arc<dyn AcpConnector>,
    session: SessionId,
    cwd: &str,
) -> Result<(), TakeOverRefusal> {
    let (host_input, mut input) = piper::pipe(OPEN_PIPE_BYTES);
    let (output, host_output) = piper::pipe(OPEN_PIPE_BYTES);
    let opener = host.connect(
        Box::new(BufReader::new(host_input)),
        Box::new(host_output),
        SOCKET_LIMITS.max_frame_bytes,
        None,
    );
    if let Some(opener) = opener {
        close_if_unclaimed(Arc::clone(host), session, opener);
    }
    let mut output = BufReader::new(output);
    let initialize = json!({
        PROTOCOL_VERSION_FIELD: PROTOCOL_VERSION,
        CLIENT_CAPABILITIES_FIELD: {
            ELICITATION_FIELD: { FORM_FIELD: {} },
            META_FIELD: { CHILD_WORK_META: true },
        },
        CLIENT_INFO_FIELD: { NAME_FIELD: PAGE_NAME, TITLE_FIELD: PAGE_TITLE, VERSION_FIELD: PAGE_VERSION },
    });
    let resume = json!({
        SESSION_ID_FIELD: SessionRef::from(session).to_string(),
        CWD_FIELD: cwd,
        MCP_SERVERS_FIELD: [],
        META_FIELD: { CAUDRA_META: { LEAVE_INTERRUPTED_META: true } },
    });
    for (id, method, params) in [
        (INITIALIZE_ID, INITIALIZE_METHOD, initialize),
        (RESUME_ID, RESUME_METHOD, resume),
    ] {
        let request = json!({
            JSONRPC_FIELD: JSONRPC_VERSION,
            ID_FIELD: id,
            METHOD_FIELD: method,
            PARAMS_FIELD: params,
        });
        let sent = input.write_all(format!("{request}\n").as_bytes()).await;
        sent.map_err(|_| TakeOverRefusal::NotOpened(HOST_HUNG_UP.into()))?;
        answered(&mut output, id).await?;
    }
    Ok(())
}

/// Reads what the host sends until it answers request `id`, skipping
/// whatever else it tells the connection meanwhile.
async fn answered(output: &mut BufReader<piper::Reader>, id: u64) -> Result<(), TakeOverRefusal> {
    let mut line = String::new();
    loop {
        line.clear();
        let read = output.read_line(&mut line).await.unwrap_or(0);
        if read == 0 {
            return Err(TakeOverRefusal::NotOpened(HOST_HUNG_UP.into()));
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if message[ID_FIELD] != json!(id) || message.get(METHOD_FIELD).is_some() {
            continue;
        }
        return match message.get(ERROR_FIELD) {
            Some(error) => Err(TakeOverRefusal::NotOpened(
                error[MESSAGE_FIELD].as_str().unwrap_or_default().to_owned(),
            )),
            None => Ok(()),
        };
    }
}

/// `POST /api/n/<node>/sessions/{id}/take-over`: opens here a session a terminal
/// holds, as [`TakeOvers::take_over`] says, for the page to attach to.
pub(crate) async fn take_over(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<TakeOverRequest>,
) -> Result<Json<TakenOver>, TakeOverRefusal> {
    let session = id
        .parse::<SessionRef>()
        .map_err(|_| TakeOverRefusal::Unknown)?
        .id();
    let host = Arc::clone(&state.host);
    let storage = state.state_dir.clone();
    if !spawn_blocking(move || {
        Ok::<_, TakeOverRefusal>(
            host.session_visibility()
                .excluding(probed(private_sessions_within(
                    &storage,
                    LEASE_PROBE_WITHIN,
                ))?)
                .contains(session),
        )
    })
    .await??
    {
        return Err(TakeOverRefusal::Unknown);
    }
    let _hold = lifetime.hold(HAND_OVER_WITHIN + ANSWER_SLACK);
    state
        .take_overs
        .take_over(
            session,
            request.when,
            state.state_dir.clone(),
            state.projects.directories(),
            Arc::clone(&state.host),
        )
        .await
        .map(Json)
}

#[cfg(all(test, not(any(target_os = "linux", target_os = "macos"))))]
mod windows_tests {
    use http::Method;
    use http::header::CONTENT_TYPE;
    use serde_json::json;

    use super::*;
    use crate::test_server::{TestServer, self_path};

    #[test]
    fn take_over_is_not_supported_on_windows() {
        let server = TestServer::start();
        let token = server.device_token();
        let path = self_path(
            &TAKE_OVER_PATH.replace("{id}", &SessionRef::from(SessionId::generate()).to_string()),
        );

        let reply = server.send(Method::POST, &path, |request| {
            request
                .bearer_auth(&token)
                .header(CONTENT_TYPE, "application/json")
                .body(json!({}).to_string())
        });

        assert_eq!(reply.status, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(reply.body, TAKE_OVER_UNSUPPORTED);
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use std::path::{Path as FilePath, PathBuf};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::thread;

    use caudra_agent::peers::UNKNOWN_SESSION as TERMINAL_UNKNOWN_SESSION;
    use caudra_storage::sessions::{OpenSession, SessionLease, hold_lease_catalog};
    use futures_lite::future;
    use futures_lite::io::{AsyncBufReadExt, AsyncWriteExt};
    use http::Method;
    use http::header::CONTENT_TYPE;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::*;
    use crate::sessions::HostSessions;
    use crate::sessions::tests::{LeaseHolder, seed};
    use crate::test_server::{Reply, TestServer, projects_of, self_path};
    use crate::{AcpConnector, AcpInput, AcpOutput, AcpStopError, HostClaim, IdleClose, Projects};

    const PROMPT: &str = "rotate the deploy keys";
    const UNPARSABLE_ID: &str = "not-an-id";
    const JSON: &str = "application/json";
    const HEARD_WITHIN: Duration = Duration::from_secs(10);
    const NOT_ASKED: &str = "the take-over never asked the terminal";
    const ASKED_TWICE: &str = "a terminal was asked to let go of one session twice";
    const ASKED_NEEDLESSLY: &str = "a terminal was asked to let go of a session it does not hold";
    const NOT_HELD_HERE: &str = "the session taken over is free for any process to take";
    const NO_TIME_TO_WATCH: &str = "the terminal was given the time left to watch its lease";
    const HUNG_UP: &str = "the terminal hung up";
    const UNREACHABLE: &str = "the terminals' directory could not be read";
    const ANSWERED_EARLY: &str = "the take-over was answered before the terminal was asked";
    const CODE_FIELD: &str = "code";
    const RESULT_FIELD: &str = "result";
    const CANNOT_OPEN: &str = "the workspace is being removed";
    const OPENED_NEEDLESSLY: &str = "the server opened a session no page asked it to";
    const NEVER_CLOSED: &str = "a session no page attached to stayed open past its time";
    const NEVER_ASKED: &str = "a take-over's time ran out without the host being asked to close";
    const CLOSED_PAGES_OPENING: &str =
        "a take-over's time running out closed an opening of the session it did not make";
    const WAITED_PAST_LIMIT: &str = "a take-over past the limit waited on the host";
    const PAGE_CLIENT: u64 = u64::MAX;
    const SETTLE_WITHIN: Duration = Duration::from_millis(100);
    const INTERNAL_ERROR: i64 = -32603;

    /// What the terminal holding the session does once asked to let go.
    enum Lets {
        /// Answers with `saved`, and lets go of the lease if `go`.
        Go {
            saved: Option<i64>,
            go: bool,
        },
        Fails(ReleaseFailure),
        /// Exits mid-release, which lets go of its lease.
        Exits,
        /// Answers too late, so the asker hears it timed out, and lets go of
        /// its lease as it closes the session after all.
        ClosesLate,
    }

    /// A terminal holding a session through `holder`, which answers as
    /// `lets` says, the first ask once `gate`, if any, opens.
    struct Terminal {
        lets: Lets,
        holder: Mutex<Option<LeaseHolder>>,
        asked: Mutex<Vec<(SessionId, ReleaseWhen)>>,
        /// How long the last ask gave the terminal.
        given: Mutex<Option<Duration>>,
        gate: Option<(mpsc::Sender<()>, Mutex<mpsc::Receiver<()>>)>,
        asks: AtomicUsize,
    }

    impl Terminal {
        fn new(lets: Lets) -> Self {
            Self {
                lets,
                holder: Mutex::default(),
                asked: Mutex::default(),
                given: Mutex::default(),
                gate: None,
                asks: AtomicUsize::new(0),
            }
        }
    }

    /// Asks `.0` off the runtime's workers, as it blocks.
    struct Asking(Arc<Terminal>);

    impl Releaser for Asking {
        fn release(
            &self,
            session: SessionId,
            when: ReleaseWhen,
            within: Duration,
        ) -> BoxFuture<'_, Result<Option<i64>, ReleaseFailure>> {
            let terminal = Arc::clone(&self.0);
            Box::pin(async move {
                task::spawn_blocking(move || terminal.answer(session, when, within))
                    .await
                    .unwrap()
            })
        }
    }

    fn asking(terminal: &Arc<Terminal>) -> Arc<dyn Releaser> {
        Arc::new(Asking(Arc::clone(terminal)))
    }

    impl Terminal {
        /// Notes the ask, then answers as `lets` says. Blocks.
        fn answer(
            &self,
            session: SessionId,
            when: ReleaseWhen,
            within: Duration,
        ) -> Result<Option<i64>, ReleaseFailure> {
            self.asked.lock().unwrap().push((session, when));
            *self.given.lock().unwrap() = Some(within);
            if self.asks.fetch_add(1, Ordering::SeqCst) == 0
                && let Some((entered, open)) = &self.gate
            {
                let _ = entered.send(());
                let _ = open.lock().unwrap().recv();
            }
            match &self.lets {
                Lets::Go { saved, go } => {
                    if *go {
                        drop(self.holder.lock().unwrap().take());
                    }
                    Ok(*saved)
                }
                Lets::Fails(failure) => Err(failure.clone()),
                Lets::Exits => {
                    drop(self.holder.lock().unwrap().take());
                    Err(ReleaseFailure::Gone(HUNG_UP.into()))
                }
                Lets::ClosesLate => {
                    let holder = self.holder.lock().unwrap().take();
                    thread::spawn(move || drop(holder));
                    Err(ReleaseFailure::TimedOut)
                }
            }
        }
    }

    /// The server's own host, which opens a session by taking its lease, as
    /// resuming one does, and answers every other request.
    #[derive(Clone, Default)]
    struct Opener(Arc<Opened>);

    /// A session the host has open: its lease, none for a stored session
    /// being deleted, where it works, nowhere for that one, and the client
    /// that opened it.
    struct OpenHere {
        id: SessionId,
        _lease: Option<SessionLease>,
        cwd: Option<PathBuf>,
        opener: Option<u64>,
    }

    #[derive(Default)]
    struct Opened {
        state_dir: OnceLock<StateDir>,
        open: Mutex<Vec<OpenHere>>,
        /// Why it fails to open any session, if it does.
        fails: OnceLock<&'static str>,
        /// Hears each session it is asked to close for no page having
        /// attached to it, and whether it did. Without it, a page attached
        /// to every session.
        unclaimed: OnceLock<mpsc::Sender<(SessionId, bool)>>,
        /// The client each session it opens counts as opened by, as one a
        /// page opened again since would: the one asking, if not set.
        reopened_by: OnceLock<u64>,
        /// The number the next client is given.
        clients: AtomicU64,
        /// How often it was asked which sessions it has open.
        listed: AtomicUsize,
        /// What each resume it was sent asked of it.
        resumes: Mutex<Vec<Value>>,
    }

    impl Opener {
        fn holds(&self, session: SessionId) -> bool {
            self.0
                .open
                .lock()
                .unwrap()
                .iter()
                .any(|open| open.id == session)
        }

        /// Lists `session` as being deleted, without its lease, as the host
        /// does before its delete takes it.
        fn deleting(&self, session: SessionId, lease: Option<SessionLease>) {
            self.0.open.lock().unwrap().push(OpenHere {
                id: session,
                _lease: lease,
                cwd: None,
                opener: None,
            });
        }

        fn open(&self, request: &Value, client: u64) -> Value {
            let params = &request[PARAMS_FIELD];
            self.0.resumes.lock().unwrap().push(params.clone());
            let session = params[SESSION_ID_FIELD]
                .as_str()
                .unwrap()
                .parse::<SessionRef>()
                .unwrap()
                .id();
            let opened = match self.0.fails.get() {
                Some(reason) => Err(reason.to_string()),
                None => SessionLease::acquire(self.0.state_dir.get().unwrap(), session)
                    .map_err(|error| error.to_string()),
            };
            match opened {
                Ok(lease) => {
                    self.0.open.lock().unwrap().push(OpenHere {
                        id: session,
                        _lease: Some(lease),
                        cwd: params[CWD_FIELD].as_str().map(PathBuf::from),
                        opener: Some(*self.0.reopened_by.get().unwrap_or(&client)),
                    });
                    json!({ RESULT_FIELD: {} })
                }
                Err(reason) => {
                    json!({ ERROR_FIELD: { CODE_FIELD: INTERNAL_ERROR, MESSAGE_FIELD: reason } })
                }
            }
        }
    }

    impl HostSessions for Opener {
        fn open_sessions(&self) -> Option<Vec<OpenSession>> {
            self.0.listed.fetch_add(1, Ordering::SeqCst);
            let open = self.0.open.lock().unwrap();
            Some(
                open.iter()
                    .map(|open| OpenSession {
                        id: open.id,
                        cwd: open.cwd.clone(),
                    })
                    .collect(),
            )
        }

        fn claim(&self, _: &FilePath) -> Option<HostClaim> {
            Some(HostClaim::new(|_, _| IdleClose::Closed))
        }

        fn close_unclaimed(&self, session: SessionId, opener: u64) -> bool {
            let Some(asked) = self.0.unclaimed.get() else {
                return false;
            };
            let mut open = self.0.open.lock().unwrap();
            let before = open.len();
            open.retain(|open| open.id != session || open.opener != Some(opener));
            let closing = open.len() < before;
            drop(open);
            asked.send((session, closing)).unwrap();
            closing
        }
    }

    impl AcpConnector for Opener {
        fn connect(
            &self,
            mut input: AcpInput,
            mut output: AcpOutput,
            _max_line: usize,
            _controller: Option<String>,
        ) -> Option<u64> {
            let opener = self.clone();
            let client = self.0.clients.fetch_add(1, Ordering::SeqCst);
            thread::spawn(move || {
                future::block_on(async {
                    let mut line = String::new();
                    while input.read_line(&mut line).await.is_ok_and(|read| read > 0) {
                        let request: Value = serde_json::from_str(&line).unwrap();
                        line.clear();
                        let answer = match request[METHOD_FIELD].as_str() {
                            Some(RESUME_METHOD) => opener.open(&request, client),
                            _ => json!({ RESULT_FIELD: {} }),
                        };
                        let mut reply =
                            json!({ JSONRPC_FIELD: JSONRPC_VERSION, ID_FIELD: request[ID_FIELD] });
                        reply
                            .as_object_mut()
                            .unwrap()
                            .extend(answer.as_object().unwrap().clone());
                        if output
                            .write_all(format!("{reply}\n").as_bytes())
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                });
            });
            Some(client)
        }

        fn shutdown(&self) -> Result<(), AcpStopError> {
            Ok(())
        }
    }

    /// A server whose one terminal is `terminal`, and a session saved once.
    fn serve(terminal: &Arc<Terminal>) -> (TestServer, SessionId) {
        let (server, session, _) = serve_opening(terminal);
        (server, session)
    }

    /// [`serve`], and the server's own host.
    fn serve_opening(terminal: &Arc<Terminal>) -> (TestServer, SessionId, Opener) {
        serve_with(terminal, projects_of)
    }

    /// [`serve_opening`] with the projects `projects` makes.
    fn serve_with(
        terminal: &Arc<Terminal>,
        projects: impl FnOnce(&StateDir) -> Projects,
    ) -> (TestServer, SessionId, Opener) {
        let opener = Opener::default();
        let server = TestServer::start_releasing(
            Arc::new(opener.clone()),
            projects,
            asking(terminal),
        );
        opener.0.state_dir.set(server.state_dir.clone()).unwrap();
        let session = seed(&server.state_dir, server.state_dir.path(), PROMPT);
        (server, session, opener)
    }

    /// The terminal holds `session` in a process of its own, whose pid it
    /// answers to.
    fn hold(server: &TestServer, terminal: &Terminal, session: SessionId) -> u32 {
        let holder = LeaseHolder::spawn(&server.state_dir, session);
        let pid = holder.named_pid().unwrap();
        *terminal.holder.lock().unwrap() = Some(holder);
        pid
    }

    fn stored(server: &TestServer, session: SessionId) -> Option<i64> {
        SessionDatabase::open_read_only(&server.state_dir)
            .unwrap()
            .write_version(session)
            .unwrap()
    }

    fn take_over(server: &TestServer, token: &str, session: SessionId, when: &str) -> Reply {
        let path =
            self_path(&TAKE_OVER_PATH.replace("{id}", &SessionRef::from(session).to_string()));
        server.send(Method::POST, &path, |request| {
            request
                .bearer_auth(token)
                .header(CONTENT_TYPE, JSON)
                .body(json!({ "when": when }).to_string())
        })
    }

    fn taken_over(reply: &Reply) -> TakenOver {
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    #[test_case("idle", ReleaseWhen::Idle ; "idle")]
    #[test_case("now", ReleaseWhen::Now ; "now")]
    fn a_terminal_that_lets_go_frees_the_session_for_this_server(said: &str, when: ReleaseWhen) {
        let terminal = Arc::new(Terminal::new(Lets::Go {
            saved: None,
            go: true,
        }));
        let (server, session) = serve(&terminal);
        hold(&server, &terminal, session);
        let token = server.device_token();

        let reply = take_over(&server, &token, session, said);

        assert_eq!(taken_over(&reply), TakenOver::at(stored(&server, session)));
        assert_eq!(*terminal.asked.lock().unwrap(), [(session, when)]);
    }

    /// A terminal that answers but keeps the lease, or never answers, leaves
    /// the session with it, and the page hears the named timeout.
    #[test_case(Lets::Go { saved: None, go: false } ; "answers_but_keeps_the_lease")]
    #[test_case(Lets::Fails(ReleaseFailure::TimedOut) ; "never_answers")]
    fn a_holder_that_never_releases_times_out_with_the_named_error(lets: Lets) {
        let terminal = Arc::new(Terminal::new(lets));
        let (server, session) = serve(&terminal);
        let pid = hold(&server, &terminal, session);
        let token = server.device_token();

        let reply = take_over(&server, &token, session, "idle");

        assert_eq!(reply.status, StatusCode::GATEWAY_TIMEOUT, "{}", reply.body);
        assert_eq!(reply.body, TakeOverRefusal::TimedOut(pid).to_string());
        assert!(terminal.holder.lock().unwrap().is_some());
    }

    /// A terminal whose answer came too late but that let go of the session
    /// as its time ran out still hands it over, so it is never left open
    /// nowhere.
    #[test]
    fn a_terminal_that_lets_go_after_timing_out_hands_the_session_over() {
        let terminal = Arc::new(Terminal::new(Lets::ClosesLate));
        let (server, session, opener) = serve_opening(&terminal);
        hold(&server, &terminal, session);
        let token = server.device_token();

        let reply = take_over(&server, &token, session, "idle");

        assert_eq!(taken_over(&reply), TakenOver::at(stored(&server, session)));
        assert!(opener.holds(session), "{NOT_HELD_HERE}");
    }

    /// The terminal's last save must be in the store before the page loads,
    /// so a session whose save never lands stays with it.
    #[test]
    fn a_take_over_waits_for_the_terminals_last_save() {
        let terminal = Arc::new(Terminal::new(Lets::Go {
            saved: Some(i64::MAX),
            go: true,
        }));
        let (server, session) = serve(&terminal);
        let pid = hold(&server, &terminal, session);
        let token = server.device_token();

        let reply = take_over(&server, &token, session, "now");

        assert_eq!(reply.status, StatusCode::GATEWAY_TIMEOUT, "{}", reply.body);
        assert_eq!(reply.body, TakeOverRefusal::TimedOut(pid).to_string());
    }

    /// A save stored after the terminal's last, as when the session changed
    /// between its release and the load, is what the page loads.
    #[test]
    fn a_later_save_than_the_terminals_is_what_loads() {
        let terminal = Arc::new(Terminal::new(Lets::Go {
            saved: Some(i64::MIN),
            go: true,
        }));
        let (server, session) = serve(&terminal);
        hold(&server, &terminal, session);
        let token = server.device_token();

        let reply = take_over(&server, &token, session, "idle");

        assert_eq!(taken_over(&reply), TakenOver::at(stored(&server, session)));
    }

    /// Two pages taking over one session at once: the first asks the
    /// terminal and wins, the second hears that one is under way, and the
    /// terminal is asked once.
    #[test]
    fn two_take_overs_at_once_end_with_one_winner() {
        let (entered, on_entered) = mpsc::channel();
        let (open, opened) = mpsc::channel();
        let terminal = Arc::new(Terminal {
            gate: Some((entered, Mutex::new(opened))),
            ..Terminal::new(Lets::Go {
                saved: None,
                go: true,
            })
        });
        let (server, session) = serve(&terminal);
        hold(&server, &terminal, session);
        let (first_token, second_token) = (server.device_token(), server.device_token());

        let (first, second) = thread::scope(|scope| {
            let first = scope.spawn(|| take_over(&server, &first_token, session, "idle"));
            on_entered.recv_timeout(HEARD_WITHIN).expect(NOT_ASKED);
            let second = take_over(&server, &second_token, session, "now");
            open.send(()).unwrap();
            (first.join().unwrap(), second)
        });

        taken_over(&first);
        assert_eq!(second.status, StatusCode::CONFLICT, "{}", second.body);
        assert_eq!(second.body, TAKE_OVER_UNDER_WAY);
        assert_eq!(terminal.asks.load(Ordering::SeqCst), 1, "{ASKED_TWICE}");
    }

    /// A session nothing holds is free for the page to open itself, so the
    /// server neither asks a terminal nor opens it.
    #[test]
    fn a_session_no_one_holds_is_free_without_asking_a_terminal() {
        let terminal = Arc::new(Terminal::new(Lets::Fails(ReleaseFailure::NotListed)));
        let (server, session, opener) = serve_opening(&terminal);
        let token = server.device_token();

        let reply = take_over(&server, &token, session, "idle");

        assert_eq!(taken_over(&reply), TakenOver::at(stored(&server, session)));
        assert!(
            terminal.asked.lock().unwrap().is_empty(),
            "{ASKED_NEEDLESSLY}"
        );
        assert!(!opener.holds(session), "{OPENED_NEEDLESSLY}");
    }

    /// A session this server opened for a take-over that no page attached
    /// to is closed once its time is up, so a terminal may open it again.
    #[test]
    fn a_take_over_no_page_attaches_to_is_closed_in_time() {
        let terminal = Arc::new(Terminal::new(Lets::Go {
            saved: None,
            go: true,
        }));
        let (server, session, opener) = serve_opening(&terminal);
        let (closed, on_closed) = mpsc::channel();
        opener.0.unclaimed.set(closed).unwrap();
        hold(&server, &terminal, session);
        let token = server.device_token();

        taken_over(&take_over(&server, &token, session, "idle"));

        let unclaimed = on_closed.recv_timeout(HEARD_WITHIN).expect(NEVER_CLOSED);
        assert_eq!(unclaimed, (session, true));
        assert!(SessionLease::acquire(&server.state_dir, session).is_ok());
    }

    /// A session a page opened again since this server's opening of it for
    /// a take-over closed is the page's: the take-over's time running out
    /// leaves it open.
    #[test]
    fn a_take_over_running_out_leaves_a_later_opening_open() {
        let terminal = Arc::new(Terminal::new(Lets::Go {
            saved: None,
            go: true,
        }));
        let (server, session, opener) = serve_opening(&terminal);
        let (asked, on_asked) = mpsc::channel();
        opener.0.unclaimed.set(asked).unwrap();
        opener.0.reopened_by.set(PAGE_CLIENT).unwrap();
        hold(&server, &terminal, session);
        let token = server.device_token();

        taken_over(&take_over(&server, &token, session, "idle"));

        let unclaimed = on_asked.recv_timeout(HEARD_WITHIN).expect(NEVER_ASKED);
        assert_eq!(unclaimed, (session, false), "{CLOSED_PAGES_OPENING}");
        assert!(opener.holds(session), "{CLOSED_PAGES_OPENING}");
    }

    /// A session a removal is still moving out of its worktree is not
    /// opened where it worked, which may be gone by then.
    #[test]
    fn a_session_a_removal_is_moving_is_not_opened() {
        let terminal = Arc::new(Terminal::new(Lets::Go {
            saved: None,
            go: true,
        }));
        let mut removals = None;
        let (server, session, opener) = serve_with(&terminal, |state_dir| {
            let projects = projects_of(state_dir).settling_within(SETTLE_WITHIN);
            removals = Some(projects.removals());
            projects
        });
        let _removing = removals.unwrap().claim(server.state_dir.path()).unwrap();
        hold(&server, &terminal, session);
        let token = server.device_token();

        let reply = take_over(&server, &token, session, "idle");

        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
        assert_eq!(reply.body, TakeOverRefusal::StillMoving.to_string());
        assert!(!opener.holds(session), "{OPENED_NEEDLESSLY}");
    }

    /// A take-over the lock every lease takes holds up, as a frozen
    /// process keeping it does, answers once its probe gives up, saying
    /// why, and the next take-over of the session goes ahead.
    #[test]
    fn a_take_over_stuck_on_the_lease_lock_answers_in_time() {
        let terminal = Arc::new(Terminal::new(Lets::Fails(ReleaseFailure::NotListed)));
        let (server, session) = serve(&terminal);
        let token = server.device_token();

        let catalog = hold_lease_catalog(&server.state_dir).unwrap();
        let asked = Instant::now();
        let stuck = take_over(&server, &token, session, "idle");
        let answered_within = asked.elapsed();
        drop(catalog);
        let next = take_over(&server, &token, session, "idle");

        assert_eq!(
            stuck.status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{}",
            stuck.body
        );
        assert_eq!(stuck.body, LEASE_LOCKED);
        assert!(
            answered_within < LEASE_PROBE_WITHIN + ANSWER_SLACK,
            "{answered_within:?}"
        );
        assert_eq!(taken_over(&next), TakenOver::at(stored(&server, session)));
    }

    /// A session this server's host lists without a directory is being
    /// deleted there, so the page hears it cannot open it.
    #[test]
    fn a_session_being_deleted_here_is_not_taken_over() {
        let terminal = Arc::new(Terminal::new(Lets::Fails(ReleaseFailure::NotListed)));
        let (server, session, opener) = serve_opening(&terminal);
        let deleting = SessionLease::acquire(&server.state_dir, session).unwrap();
        opener.deleting(session, Some(deleting));
        let token = server.device_token();

        let reply = take_over(&server, &token, session, "idle");

        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
        assert_eq!(reply.body, TakeOverRefusal::BeingDeleted.to_string());
    }

    /// A session this server's host is about to delete, listed before its
    /// delete takes the lease, is not open for the page to open either.
    #[test]
    fn a_session_about_to_be_deleted_here_is_not_taken_over() {
        let terminal = Arc::new(Terminal::new(Lets::Fails(ReleaseFailure::NotListed)));
        let (server, session, opener) = serve_opening(&terminal);
        opener.deleting(session, None);
        let token = server.device_token();

        let reply = take_over(&server, &token, session, "idle");

        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
        assert_eq!(reply.body, TakeOverRefusal::BeingDeleted.to_string());
    }

    /// Take-overs past [`MAX_TAKE_OVERS`] under way at once are refused
    /// with why before they wait on anything.
    #[test]
    fn take_overs_past_the_limit_are_refused_before_they_wait() {
        let terminal = Arc::new(Terminal::new(Lets::Fails(ReleaseFailure::NotListed)));
        let (server, session, opener) = serve_opening(&terminal);
        let take_overs = TakeOvers::new(Some(asking(&terminal)));
        let _under_way: Vec<UnderWay> = (0..MAX_TAKE_OVERS)
            .map(|_| take_overs.start(SessionId::generate()).unwrap())
            .collect();

        let refused = server.block_on(take_overs.take_over(
            session,
            ReleaseWhen::Idle,
            server.state_dir.clone(),
            projects_of(&server.state_dir).directories(),
            Arc::new(opener.clone()),
        ));

        assert!(
            matches!(refused, Err(TakeOverRefusal::Crowded)),
            "{refused:?}"
        );
        assert_eq!(
            opener.0.listed.load(Ordering::SeqCst),
            0,
            "{WAITED_PAST_LIMIT}"
        );
        assert_eq!(
            TakeOverRefusal::Crowded.into_response().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[test_case(ReleaseFailure::NotListed ; "takes_no_requests")]
    #[test_case(ReleaseFailure::Refused(TERMINAL_UNKNOWN_SESSION.into()) ; "refuses")]
    #[test_case(ReleaseFailure::Unavailable(UNREACHABLE.into()) ; "cannot_be_reached")]
    fn a_terminal_that_keeps_the_session_says_why(failure: ReleaseFailure) {
        let terminal = Arc::new(Terminal::new(Lets::Fails(failure.clone())));
        let (server, session) = serve(&terminal);
        let pid = hold(&server, &terminal, session);
        let token = server.device_token();

        let reply = take_over(&server, &token, session, "idle");

        let expected = match failure {
            ReleaseFailure::NotListed => TakeOverRefusal::NotTerminal(pid),
            ReleaseFailure::Refused(reason) | ReleaseFailure::Unavailable(reason) => {
                TakeOverRefusal::Refused { pid, reason }
            }
            _ => unreachable!(),
        };
        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
        assert_eq!(reply.body, expected.to_string());
    }

    #[test]
    fn an_unknown_id_is_not_found() {
        let terminal = Arc::new(Terminal::new(Lets::Fails(ReleaseFailure::NotListed)));
        let (server, _) = serve(&terminal);
        let token = server.device_token();
        let path = self_path(&TAKE_OVER_PATH.replace("{id}", UNPARSABLE_ID));

        let reply = server.send(Method::POST, &path, |request| {
            request
                .bearer_auth(&token)
                .header(CONTENT_TYPE, JSON)
                .body(json!({}).to_string())
        });

        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert_eq!(reply.body, UNKNOWN_SESSION);
    }

    /// The server holds a session it took over until a page loads it, so
    /// a terminal started meanwhile finds it in use, and a second take-over
    /// asks no terminal.
    #[test]
    fn a_session_taken_over_stays_held_here() {
        let terminal = Arc::new(Terminal::new(Lets::Go {
            saved: None,
            go: true,
        }));
        let (server, session, opener) = serve_opening(&terminal);
        hold(&server, &terminal, session);
        let token = server.device_token();

        taken_over(&take_over(&server, &token, session, "idle"));
        let again = take_over(&server, &token, session, "now");

        assert!(opener.holds(session), "{NOT_HELD_HERE}");
        assert!(
            matches!(
                SessionLease::acquire(&server.state_dir, session),
                Err(SessionError::SessionInUse { .. })
            ),
            "{NOT_HELD_HERE}"
        );
        assert_eq!(taken_over(&again), TakenOver::at(stored(&server, session)));
        assert_eq!(terminal.asks.load(Ordering::SeqCst), 1, "{ASKED_TWICE}");
    }

    /// The terminal's deadline leaves the take-over time to see its lease
    /// free after it answers.
    #[test]
    fn a_terminal_is_given_less_than_the_take_over_waits() {
        let terminal = Arc::new(Terminal::new(Lets::Go {
            saved: None,
            go: true,
        }));
        let (server, session) = serve(&terminal);
        hold(&server, &terminal, session);
        let token = server.device_token();

        taken_over(&take_over(&server, &token, session, "idle"));

        let given = terminal.given.lock().unwrap().unwrap();
        assert!(
            given + LEASE_MARGIN <= TAKE_OVER_WITHIN,
            "{NO_TIME_TO_WATCH}: {given:?}"
        );
    }

    /// A terminal that exits while letting go frees the session as letting
    /// go does.
    #[test]
    fn a_terminal_that_exits_mid_release_frees_the_session() {
        let terminal = Arc::new(Terminal::new(Lets::Exits));
        let (server, session) = serve(&terminal);
        hold(&server, &terminal, session);
        let token = server.device_token();

        let reply = take_over(&server, &token, session, "now");

        assert_eq!(taken_over(&reply), TakenOver::at(stored(&server, session)));
    }

    /// The take-over's own opening leaves what a restart cut off for the
    /// page that attaches after it, which is the one to show it.
    #[test]
    fn a_take_over_leaves_the_interrupted_notice_for_the_page() {
        let terminal = Arc::new(Terminal::new(Lets::Go {
            saved: None,
            go: true,
        }));
        let (server, session, opener) = serve_opening(&terminal);
        hold(&server, &terminal, session);
        let token = server.device_token();

        taken_over(&take_over(&server, &token, session, "idle"));

        let resumes = opener.0.resumes.lock().unwrap();
        let left: Vec<&Value> = resumes
            .iter()
            .map(|params| &params[META_FIELD][CAUDRA_META][LEAVE_INTERRUPTED_META])
            .collect();
        assert_eq!(left, [&json!(true)]);
    }

    /// A take-over goes on when its page leaves, so another one meanwhile
    /// hears it is under way and asks the terminal nothing.
    #[test]
    fn a_take_over_whose_page_left_stays_under_way() {
        let (entered, on_entered) = mpsc::channel();
        let (open, opened) = mpsc::channel();
        let terminal = Arc::new(Terminal {
            gate: Some((entered, Mutex::new(opened))),
            ..Terminal::new(Lets::Go {
                saved: None,
                go: true,
            })
        });
        let (server, session, opener) = serve_opening(&terminal);
        hold(&server, &terminal, session);
        let take_overs = Arc::new(TakeOvers::new(Some(asking(&terminal))));
        let host = || Arc::new(opener.clone());
        let directories = || projects_of(&server.state_dir).directories();

        server.block_on(async {
            let first = take_overs.take_over(
                session,
                ReleaseWhen::Idle,
                server.state_dir.clone(),
                directories(),
                host(),
            );
            let asked = task::spawn_blocking(move || on_entered.recv_timeout(HEARD_WITHIN));
            tokio::select! {
                _ = first => panic!("{ANSWERED_EARLY}"),
                asked = asked => asked.unwrap().expect(NOT_ASKED),
            }
        });
        let second = server.block_on(take_overs.take_over(
            session,
            ReleaseWhen::Now,
            server.state_dir.clone(),
            directories(),
            host(),
        ));
        open.send(()).unwrap();

        assert!(
            matches!(second, Err(TakeOverRefusal::UnderWay)),
            "{second:?}"
        );
        assert_eq!(terminal.asks.load(Ordering::SeqCst), 1, "{ASKED_TWICE}");
    }

    /// A session let go of that this server then fails to open stays free,
    /// and the page hears why.
    #[test]
    fn a_session_this_server_cannot_open_says_why() {
        let terminal = Arc::new(Terminal::new(Lets::Go {
            saved: None,
            go: true,
        }));
        let (server, session, opener) = serve_opening(&terminal);
        opener.0.fails.set(CANNOT_OPEN).unwrap();
        hold(&server, &terminal, session);
        let token = server.device_token();

        let reply = take_over(&server, &token, session, "idle");

        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
        assert_eq!(
            reply.body,
            TakeOverRefusal::NotOpened(CANNOT_OPEN.into()).to_string()
        );
    }

    #[test]
    fn a_session_never_saved_is_not_found() {
        let terminal = Arc::new(Terminal::new(Lets::Fails(ReleaseFailure::NotListed)));
        let (server, _) = serve(&terminal);
        let token = server.device_token();

        let reply = take_over(&server, &token, SessionId::generate(), "idle");

        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
        assert_eq!(reply.body, UNKNOWN_SESSION);
    }
}
