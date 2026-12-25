//! The session routes beside ACP: keyword search over stored history, the
//! directories stored sessions run in, which sessions another process holds
//! open, and how the user arranged them: pinned, archived and named. Listing
//! sessions needs no route of its own, since ACP `session/list` and the
//! grouped listings already list them, a page at a time.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{self, RawQuery, State};
use axum::response::{IntoResponse, Response};
use caudra_agent::peers::RELEASE_SUPPORTED;
use caudra_agent::spaces;
use caudra_storage::history_search::{HistoryHit, HistoryQuery, HistoryScope, ProjectScope};
use caudra_storage::id::{SessionId, SessionRef, SpaceId};
use caudra_storage::sessions::{
    HeldSession as LeasedSession, OpenSession, Pin, SessionArrangement, SessionDatabase,
    SessionError, SessionLease, SessionLocation, normalize_title, private_sessions,
    session_holders,
};
use caudra_storage::spaces::{GENERAL, SpaceError};
use caudra_storage::{StateDir, StorageError};
use http::StatusCode;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::task::JoinError;
use url::form_urlencoded;

use crate::link::spawn_blocking;
use crate::node::NodeState;
use crate::removals::HostClaim;

pub(crate) const SEARCH_PATH: &str = "/sessions/search";
pub(crate) const HELD_PATH: &str = "/sessions/held";
pub(crate) const PROJECTS_PATH: &str = "/sessions/projects";
const QUERY_FIELD: &str = "q";
const PROJECT_FIELD: &str = "project";
const SPACE_FIELD: &str = "space";
pub(crate) const ARCHIVED_FIELD: &str = "archived";
const ARCHIVED_ONLY: &str = "true";
const UNARCHIVED_ONLY: &str = "false";
/// The most sessions one search answers with.
const SEARCH_LIMIT: usize = 50;
/// A session answers a search once, with its best match.
const MATCHES_PER_SESSION: usize = 1;
/// How long a search waits for the index to catch up with its scope, as long
/// as the TUI's search waits, before it searches what is indexed.
const CATCH_UP_BUDGET: Duration = Duration::from_millis(1_500);
const MILLIS_PER_SECOND: u64 = 1_000;
const NO_QUERY: &str =
    "pass the words to search for as q, such as /api/n/self/sessions/search?q=deploy";
const RELATIVE_PROJECT: &str = "project must be the absolute path of a directory";
const STORE_UNREADABLE: &str = "the session store could not be read";
const BAD_SPACE: &str = "space must be the id of a space";
const BAD_ARCHIVED: &str = "archived must be true or false";
const NOTHING_TO_CHANGE: &str = "name what to change: pinned, pinOrder, archived or title";
const UNPINNED_ORDER: &str = "pinOrder pins the session, so it cannot go with pinned: false";
const BLANK_TITLE: &str = "title must have a word in it";

/// Every session whose lease the server's own host holds: starting,
/// running, closing, or being deleted. A lease names its process only on
/// Unix, so this is how the server knows its own sessions on every platform.
pub trait HostSessions: Send + Sync {
    /// `None` once the host is stopping, which never means none is open.
    fn open_sessions(&self) -> Option<Vec<OpenSession>>;

    fn session_visibility(&self) -> SessionVisibility {
        SessionVisibility::All
    }

    /// Refuses the host's new starts inside the worktree at `root` until the
    /// claim is dropped. `None` once the host is stopping.
    fn claim(&self, root: &Path) -> Option<HostClaim>;

    /// Which of `sessions` the host closed but has not stopped yet. A host
    /// that never stops a session slowly has none.
    fn stopping(&self, _sessions: &[SessionId]) -> Vec<SessionId> {
        Vec::new()
    }

    /// Closes `session`, freeing its lease, if the client the host numbered
    /// `opener` opened it, it is idle, and no other client ever attached to
    /// it; one that client is still starting closes so once started.
    /// Whether it closed now. A host that keeps every session closes none.
    fn close_unclaimed(&self, _session: SessionId, _opener: u64) -> bool {
        false
    }
}

#[derive(Default)]
pub enum SessionVisibility {
    #[default]
    All,
    Only(HashSet<SessionId>),
    Except(HashSet<SessionId>),
}

impl SessionVisibility {
    pub fn contains(&self, session: SessionId) -> bool {
        match self {
            Self::All => true,
            Self::Only(sessions) => sessions.contains(&session),
            Self::Except(sessions) => !sessions.contains(&session),
        }
    }

    /// This visibility less every session a held private lease hides: what
    /// a listing or a request on `storage` may show right now.
    pub fn snapshot(self, storage: &StateDir) -> Result<Self, SessionError> {
        Ok(self.excluding(private_sessions(storage)?))
    }

    pub(crate) fn excluding(self, private: HashSet<SessionId>) -> Self {
        match self {
            Self::All if private.is_empty() => Self::All,
            Self::All => Self::Except(private),
            Self::Only(mut sessions) => {
                sessions.retain(|session| !private.contains(session));
                Self::Only(sessions)
            }
            Self::Except(mut sessions) => {
                sessions.extend(private);
                Self::Except(sessions)
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SessionsRefusal {
    #[error("{NO_QUERY}")]
    NoQuery,
    #[error("{RELATIVE_PROJECT}")]
    RelativeProject,
    #[error("{BAD_SPACE}")]
    BadSpace,
    #[error("{BAD_ARCHIVED}")]
    BadArchived,
    #[error("{NOTHING_TO_CHANGE}")]
    NothingToChange,
    #[error("{UNPINNED_ORDER}")]
    UnpinnedOrder,
    #[error("{BLANK_TITLE}")]
    BlankTitle,
    #[error("there is no saved session {0}")]
    UnknownSession(String),
    #[error("session {0} is open, so only what runs it can rename it")]
    Open(String),
    #[error("session store: {0}")]
    Store(#[from] SessionError),
    #[error("spaces: {0}")]
    Spaces(#[from] SpaceError),
    #[error("session store task: {0}")]
    Task(#[from] JoinError),
}

impl IntoResponse for SessionsRefusal {
    fn into_response(self) -> Response {
        match self {
            Self::NoQuery
            | Self::RelativeProject
            | Self::BadSpace
            | Self::BadArchived
            | Self::NothingToChange
            | Self::UnpinnedOrder
            | Self::BlankTitle
            | Self::Store(SessionError::LimitExceeded { .. }) => {
                (StatusCode::BAD_REQUEST, self.to_string()).into_response()
            }
            Self::UnknownSession(_) => (StatusCode::NOT_FOUND, self.to_string()).into_response(),
            Self::Open(_) => (StatusCode::CONFLICT, self.to_string()).into_response(),
            Self::Store(_) | Self::Spaces(_) | Self::Task(_) => {
                tracing::error!(error = %self, "session route failed");
                (StatusCode::INTERNAL_SERVER_ERROR, STORE_UNREADABLE).into_response()
            }
        }
    }
}

/// What a search found, and whether the message index still had sessions to
/// catch up with, so a client asks again rather than reading the answer as
/// the last word.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct SearchAnswer {
    matches: Vec<SessionMatch>,
    indexing: bool,
}

/// One session that matched a search, by its best match.
#[derive(Debug, PartialEq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct SessionMatch {
    id: SessionId,
    title: String,
    /// The directory the session was saved in, as `session/list` lists it.
    cwd: String,
    snippet: Vec<Segment>,
    /// When the matched item was made.
    time: Timestamp,
    /// As `session/list` names it: absent for General and while nobody uses
    /// spaces, `null` while nobody decided it.
    #[serde(skip_serializing_if = "Option::is_none")]
    space: Option<Option<SpaceId>>,
    #[serde(flatten)]
    arrangement: Arrangement,
}

/// Where the user placed a session, as every listed row carries it.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
#[serde(rename_all = "camelCase")]
pub(crate) struct Arrangement {
    pinned: bool,
    /// Its place among the pinned sessions, lowest first; `None` unpinned.
    pin_order: Option<i64>,
    /// Unix seconds.
    archived_at: Option<u64>,
}

impl From<SessionArrangement> for Arrangement {
    fn from(arrangement: SessionArrangement) -> Self {
        Self {
            pinned: arrangement.pin_order.is_some(),
            pin_order: arrangement.pin_order,
            archived_at: arrangement.archived_at,
        }
    }
}

/// What `PATCH /api/n/<node>/sessions/{id}` asks to change. Any field left out stays.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct SessionChange {
    pinned: Option<bool>,
    /// Pins the session at this place, which pinned sessions may share.
    pin_order: Option<i64>,
    archived: Option<bool>,
    title: Option<String>,
}

/// A [`SessionChange`] checked and put in the store's terms.
struct Rearrangement {
    pin: Option<Pin>,
    archived: Option<bool>,
    title: Option<String>,
}

impl TryFrom<SessionChange> for Rearrangement {
    type Error = SessionsRefusal;

    fn try_from(change: SessionChange) -> Result<Self, Self::Error> {
        let pin = match (change.pinned, change.pin_order) {
            (None, None) => None,
            (Some(false), None) => Some(Pin::Unpinned),
            (Some(true), None) => Some(Pin::Pinned),
            (None | Some(true), Some(order)) => Some(Pin::At(order)),
            (Some(false), Some(_)) => return Err(SessionsRefusal::UnpinnedOrder),
        };
        let title = change
            .title
            .map(|title| normalize_title(&title))
            .map(|title| {
                if title.is_empty() {
                    Err(SessionsRefusal::BlankTitle)
                } else {
                    Ok(title)
                }
            })
            .transpose()?;
        if pin.is_none() && change.archived.is_none() && title.is_none() {
            return Err(SessionsRefusal::NothingToChange);
        }
        Ok(Self {
            pin,
            archived: change.archived,
            title,
        })
    }
}

impl Rearrangement {
    /// Renames first, so a session open elsewhere keeps its pin and
    /// archive as they were too. The rename holds the session's lease, as
    /// the TUI's rename of a closed session does. Blocks.
    fn apply(self, state_dir: &StateDir, id: &str) -> Result<SessionPlacement, SessionsRefusal> {
        let unknown = || SessionsRefusal::UnknownSession(id.to_owned());
        let session = id.parse::<SessionRef>().map_err(|_| unknown())?.id();
        let database = SessionDatabase::open_state(state_dir)?;
        let known = |result: Result<(), SessionError>| match result {
            Err(SessionError::Storage(StorageError::NotFound(_))) => Err(unknown()),
            other => other.map_err(SessionsRefusal::from),
        };
        if let Some(title) = &self.title {
            let lease = match SessionLease::acquire(state_dir, session) {
                Err(SessionError::SessionInUse { .. }) => {
                    return Err(SessionsRefusal::Open(id.to_owned()));
                }
                lease => lease?,
            };
            known(database.rename(&lease, title))?;
        }
        if let Some(pin) = self.pin {
            known(database.set_pin(session, pin))?;
        }
        if let Some(archived) = self.archived {
            known(database.set_archived(session, archived))?;
        }
        let arrangement = database
            .arrangements()?
            .remove(&session)
            .unwrap_or_default();
        Ok(SessionPlacement {
            id: id.to_owned(),
            title: self.title,
            arrangement: arrangement.into(),
        })
    }
}

/// How a session stands once a change was made: its new title when the
/// change named one, and where it now sits.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct SessionPlacement {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(flatten)]
    arrangement: Arrangement,
}

/// Whether a listing's `archived` asks for the archived sessions, which
/// it lists alone, or for the others, as it does without it.
pub(crate) fn archived_only(value: Option<&str>) -> Option<bool> {
    match value {
        None | Some(UNARCHIVED_ONLY) => Some(false),
        Some(ARCHIVED_ONLY) => Some(true),
        Some(_) => None,
    }
}

/// A run of snippet text, `matched` where it is one of the searched words.
/// Text, never markup, so a page shows it as written.
#[derive(Debug, PartialEq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct Segment {
    text: String,
    matched: bool,
}

#[derive(Debug, PartialEq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct HeldSession {
    pub id: SessionId,
    /// `None` where the lease does not say, as on Windows.
    pid: Option<u32>,
    /// Whether the server can ask the holder to let go, so the page offers
    /// to take the session over: only where its lease names the process.
    #[serde(rename = "takeOver")]
    take_over: bool,
}

impl HeldSession {
    fn new(id: SessionId, pid: Option<u32>) -> Self {
        Self {
            id,
            pid,
            take_over: RELEASE_SUPPORTED && pid.is_some(),
        }
    }
}

struct SearchRequest {
    words: String,
    project: Option<PathBuf>,
    space: Option<SpaceId>,
    archived: bool,
}

impl SearchRequest {
    /// `q` is required. `project` is optional, and all projects without it.
    /// `space` keeps the sessions of that space and of the spaces inside it.
    /// `archived=true` searches only the archived sessions, which every
    /// other search leaves out.
    fn parse(query: &str) -> Result<Self, SessionsRefusal> {
        let mut words = None;
        let mut project = None;
        let mut space = None;
        let mut archived = None;
        for (name, value) in form_urlencoded::parse(query.as_bytes()) {
            match name.as_ref() {
                QUERY_FIELD if words.is_none() => words = Some(value.into_owned()),
                PROJECT_FIELD if project.is_none() => project = Some(value.into_owned()),
                SPACE_FIELD if space.is_none() => space = Some(value.into_owned()),
                ARCHIVED_FIELD if archived.is_none() => archived = Some(value.into_owned()),
                _ => {}
            }
        }
        let archived = archived_only(archived.as_deref()).ok_or(SessionsRefusal::BadArchived)?;
        let space = space
            .map(|space| space.parse())
            .transpose()
            .map_err(|_| SessionsRefusal::BadSpace)?;
        let words = words
            .filter(|words| !words.trim().is_empty())
            .ok_or(SessionsRefusal::NoQuery)?;
        let project = project
            .filter(|project| !project.is_empty())
            .map(PathBuf::from);
        if project
            .as_ref()
            .is_some_and(|project| !project.is_absolute())
        {
            return Err(SessionsRefusal::RelativeProject);
        }
        Ok(Self {
            words,
            project,
            space,
            archived,
        })
    }

    /// Catches the index up with the scope for up to `budget` first, as the
    /// TUI's search does, then searches on a read-only connection, and says
    /// whether sessions were left to index. Only the sessions `session/list`
    /// lists answer, each with the directory it lists them in, so a page
    /// opens a match where it opens a listed session. A local session's hit
    /// names that directory as its project. Blocks.
    fn run(
        self,
        state_dir: &StateDir,
        visible: &SessionVisibility,
        budget: Duration,
    ) -> Result<SearchAnswer, SessionsRefusal> {
        let scope = match &self.project {
            Some(project) => {
                let (_, scope) = ProjectScope::local(project);
                HistoryScope::Project(scope)
            }
            None => HistoryScope::All,
        };
        let caught_up = SessionDatabase::open_state(state_dir)
            .and_then(|database| database.catch_up_history(&scope, Instant::now() + budget));
        let indexing = match caught_up {
            Ok(caught_up) => caught_up.pending_sessions > 0,
            Err(error) => {
                tracing::warn!(%error, "session search could not catch the index up");
                false
            }
        };
        let query = HistoryQuery {
            limit: SEARCH_LIMIT,
            per_session_cap: Some(MATCHES_PER_SESSION),
            count_matches: false,
            listed_only: true,
            archived: Some(self.archived),
            ..HistoryQuery::new(self.words, scope)
        };
        let database = SessionDatabase::open_read_only(state_dir)?;
        let tree = spaces::open(state_dir)
            .map_err(SessionsRefusal::from)
            .and_then(|opened| Ok(opened.spaces().tree()?));
        let unused = tree.as_ref().is_ok_and(|tree| !tree.is_used());
        let outside = if unused {
            HashMap::new()
        } else {
            database.sessions_outside_general()?
        };
        let within = match self.space {
            Some(space) => Some(tree?.within(space)),
            None => None,
        };
        let picked = |session| {
            within.as_ref().is_none_or(|within| {
                let space = outside.get(&session).copied().unwrap_or(Some(GENERAL));
                space.is_some_and(|space| within.contains(&space))
            })
        };
        let hits = database
            .search_history_where(&query, |session| {
                visible.contains(session) && picked(session)
            })?
            .hits;
        let mut arrangements = database.arrangements()?;
        let matches = hits
            .into_iter()
            .map(|hit| {
                let session = hit.reference.session;
                let arrangement = arrangements.remove(&session).unwrap_or_default();
                session_match(hit, outside.get(&session).copied(), arrangement)
            })
            .collect();
        Ok(SearchAnswer { matches, indexing })
    }
}

/// The sessions `session/list` lists: local ones saved in an absolute
/// directory, newest first.
fn listed_sessions(
    database: &SessionDatabase,
) -> Result<impl Iterator<Item = SessionLocation>, SessionError> {
    Ok(database
        .local_session_locations()?
        .into_iter()
        .filter(|location| Path::new(&location.cwd).is_absolute()))
}

/// Every directory a listed session runs in, newest activity first. A store
/// not made yet holds none. Blocks.
fn listed_projects(
    state_dir: &StateDir,
    visible: &SessionVisibility,
) -> Result<Vec<String>, SessionError> {
    let database = match SessionDatabase::open_read_only(state_dir) {
        Err(SessionError::Storage(StorageError::NotFound(_))) => return Ok(Vec::new()),
        opened => opened?,
    };
    let mut seen = HashSet::new();
    Ok(listed_sessions(&database)?
        .filter(|location| visible.contains(location.id))
        .filter_map(|location| seen.insert(location.cwd.clone()).then_some(location.cwd))
        .collect())
}

/// `GET /api/n/<node>/sessions/search?q=&project=`: the listed sessions whose
/// history matches `q`, best first, one row each, in the local project
/// `project` is in, or in every project without it, and whether the index
/// was still catching up.
pub(crate) async fn search(
    State(state): State<Arc<NodeState>>,
    RawQuery(query): RawQuery,
) -> Result<Json<SearchAnswer>, SessionsRefusal> {
    let request = SearchRequest::parse(query.as_deref().unwrap_or_default())?;
    let answer = spawn_blocking(move || {
        let visible = state.host.session_visibility().snapshot(&state.state_dir)?;
        request.run(&state.state_dir, &visible, CATCH_UP_BUDGET)
    })
    .await??;
    Ok(Json(answer))
}

/// `PATCH /api/n/<node>/sessions/{id}`: pins, unpins or moves a saved session among
/// the pinned ones, archives or unarchives it, or renames it, as the body
/// asks, and answers where it now stands.
pub(crate) async fn arrange(
    State(state): State<Arc<NodeState>>,
    extract::Path(id): extract::Path<String>,
    Json(change): Json<SessionChange>,
) -> Result<Json<SessionPlacement>, SessionsRefusal> {
    let rearrangement = Rearrangement::try_from(change)?;
    let placement = spawn_blocking(move || {
        let session = id
            .parse::<SessionRef>()
            .map_err(|_| SessionsRefusal::UnknownSession(id.clone()))?;
        if !state
            .host
            .session_visibility()
            .snapshot(&state.state_dir)?
            .contains(session.id())
        {
            return Err(SessionsRefusal::UnknownSession(id));
        }
        rearrangement.apply(&state.state_dir, &id)
    })
    .await??;
    Ok(Json(placement))
}

/// `GET /api/n/<node>/sessions/projects`: every directory a session `session/list`
/// lists runs in, newest activity first, so a page offers each project
/// whatever page of sessions it shows.
pub(crate) async fn projects(
    State(state): State<Arc<NodeState>>,
) -> Result<Json<Vec<String>>, SessionsRefusal> {
    let projects = spawn_blocking(move || {
        let visible = state.host.session_visibility().snapshot(&state.state_dir)?;
        listed_projects(&state.state_dir, &visible)
    })
    .await??;
    Ok(Json(projects))
}

/// `GET /api/n/<node>/sessions/held`: the sessions another live process holds open,
/// such as a TUI, so every row is one this server cannot open. A session a
/// TUI linked to this node runs is never offered for a take-over: it runs in
/// that TUI, which a hub reaches through the node.
pub(crate) async fn held(
    State(state): State<Arc<NodeState>>,
) -> Result<Json<Vec<HeldSession>>, SessionsRefusal> {
    let state_dir = state.state_dir.clone();
    let host = Arc::clone(&state.host);
    let tuis = state.tuis.clone();
    let held = spawn_blocking(move || {
        let visible = host.session_visibility().snapshot(&state_dir)?;
        let mut held = held_elsewhere(|| session_holders(&state_dir), host.as_ref(), &visible);
        if let Some(tuis) = tuis {
            let run: Vec<SessionId> = tuis.sessions().iter().map(|tui| tui.id).collect();
            run_by_tuis(&mut held, &run);
        }
        Ok::<_, SessionError>(held)
    })
    .await??;
    Ok(Json(held))
}

/// Offers none of `held` that TUIs linked to the node `run` for a
/// take-over.
fn run_by_tuis(held: &mut [HeldSession], run: &[SessionId]) {
    for held in held.iter_mut().filter(|held| run.contains(&held.id)) {
        held.take_over = false;
    }
}

/// The held sessions but the host's own, as [`split_holders`] tells them.
fn held_elsewhere(
    holders: impl FnOnce() -> Vec<LeasedSession>,
    host: &dyn HostSessions,
    visible: &SessionVisibility,
) -> Vec<HeldSession> {
    split_holders(holders, host, visible).1
}

/// The sessions the host runs, which it names by id, and the held sessions
/// but those. The host lists a session from before it takes its lease until
/// after it lets go, so asking before and after the leases are read keeps a
/// session it closed or opened meanwhile its own. Where a lease names its
/// process, a lease this process holds is left out too; a stopping host
/// names none.
pub(crate) fn split_holders(
    holders: impl FnOnce() -> Vec<LeasedSession>,
    host: &dyn HostSessions,
    visible: &SessionVisibility,
) -> (HashSet<SessionId>, Vec<HeldSession>) {
    let before = host.open_sessions();
    let holders = holders();
    let own: HashSet<SessionId> = before
        .into_iter()
        .chain(host.open_sessions())
        .flatten()
        .filter(|open| visible.contains(open.id))
        .map(|open| open.id)
        .collect();
    let this_process = process::id();
    let elsewhere = holders
        .into_iter()
        .filter(|held| visible.contains(held.id))
        .filter(|LeasedSession { id, pid }| !own.contains(id) && *pid != Some(this_process))
        .map(|LeasedSession { id, pid }| HeldSession::new(id, pid))
        .collect();
    (own, elsewhere)
}

fn session_match(
    hit: HistoryHit,
    space: Option<Option<SpaceId>>,
    arrangement: SessionArrangement,
) -> SessionMatch {
    SessionMatch {
        id: hit.reference.session,
        title: hit.session_title,
        cwd: hit.project,
        snippet: segments(&hit.snippet.text, &hit.snippet.highlights),
        time: timestamp(hit.at_ms),
        space,
        arrangement: arrangement.into(),
    }
}

fn timestamp(at_ms: u64) -> Timestamp {
    i64::try_from(at_ms / MILLIS_PER_SECOND)
        .ok()
        .and_then(|seconds| Timestamp::from_second(seconds).ok())
        .unwrap_or(Timestamp::MAX)
}

/// Splits `text` at `highlights`, byte ranges into it. A highlight that
/// overlaps one before it, or does not fall on char boundaries, is left
/// unmarked.
pub(crate) fn segments(text: &str, highlights: &[Range<usize>]) -> Vec<Segment> {
    let mut segments = Vec::new();
    let mut push = |text: &str, matched: bool| {
        if !text.is_empty() {
            segments.push(Segment {
                text: text.to_owned(),
                matched,
            });
        }
    };
    let mut cursor = 0;
    for range in highlights {
        let start = range.start.max(cursor);
        let (Some(before), Some(matched)) = (text.get(cursor..start), text.get(start..range.end))
        else {
            continue;
        };
        push(before, false);
        push(matched, true);
        cursor = range.end;
    }
    push(&text[cursor..], false);
    segments
}

/// The search route for the words `words` in `project`, or in every project.
#[cfg(test)]
pub(crate) fn search_path(words: &str, project: Option<&str>) -> String {
    let mut query = form_urlencoded::Serializer::new(String::new());
    query.append_pair(QUERY_FIELD, words);
    if let Some(project) = project {
        query.append_pair(PROJECT_FIELD, project);
    }
    format!("{SEARCH_PATH}?{}", query.finish())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::env;
    use std::io::{self, BufRead, BufReader, Write};
    use std::ops::Range;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::sync::Mutex;

    use caudra_storage::id::{ItemId, SessionRef};
    use caudra_storage::sessions::{Session, SessionLease, TitleSource};
    use caudra_storage::spaces::limits::Limits;
    use caudra_storage::spaces::{ALL_SPACES, NewSpace};
    use http::Method;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::SERVE_LIMITS;
    use crate::acp_socket::SOCKET_LIMITS;
    use crate::grouped::{GroupedSession, PROJECT_SESSIONS_PATH, SessionPage};
    use crate::projects::{self, SESSION_PATH};
    use crate::removals::IdleClose;
    use crate::take_over::TAKE_OVER_PATH;
    use crate::test_server::{Echo, Reply, TestServer, hide_spaces, self_path, web_fixture};

    const MODEL: &str = "test/model";
    const BEST: &str = "rotate the deploy keys before the deploy";
    const GOOD: &str = "check the keys";
    const UNRELATED: &str = "bake bread";
    const SEARCHED: &str = "deploy keys";
    const NOTHING_MATCHES: &str = "zeppelin";
    const RELATIVE: &str = "relative/dir";
    const BLANK: &str = "  ";
    const CHILD_STATE_ENV: &str = "CAUDRA_SERVE_LEASE_STATE";
    const CHILD_ID_ENV: &str = "CAUDRA_SERVE_LEASE_ID";
    const CHILD_PRIVATE_ENV: &str = "CAUDRA_SERVE_LEASE_PRIVATE";
    const CHILD_TEST: &str = "sessions::tests::lease_holder_process";
    const CHILD_READY: &str = "lease held";
    const SNIPPET: &str = "café deploy now";
    const MATCH_START: usize = 6;
    const MATCH_END: usize = 12;
    const INSIDE_A_CHAR: usize = 4;
    /// One more session than an ACP `session/list` page holds.
    const PAST_A_PAGE: u64 = 101;
    const TAKE_OVER_FIELD: &str = "takeOver";
    const RENAMED: &str = "Ship the release";
    const UNTIDY_RENAME: &str = "  Ship   the\nrelease ";
    const PIN_PLACE: i64 = 4;
    const UNKNOWN_FIELD_STATUS: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
    /// Where the web client's tests read the session rows the API answers.
    const WEB_FIXTURES: &str = "web/src/sessions/fixtures/serve";
    const FIXTURE_ID: &str = "ses_01k8zpx2scfn79y451pb1x9sfp";
    const FIXTURE_SPACE: &str = "spc_01kd0000000000000000000001";
    const FIXTURE_CWD: &str = "/work/project";
    const FIXTURE_REPLY: &str = "The deploy keys are rotated.";
    const FIXTURE_TIME: i64 = 1_793_000_000;
    const FIXTURE_ARCHIVED_AT: u64 = 1_793_000_600;
    const ID_FIELD: &str = "id";
    const SESSIONS_FIELD: &str = "sessions";
    const MATCHES_FIELD: &str = "matches";
    const NEXT_CURSOR_FIELD: &str = "nextCursor";
    const PRIVATE_ID: &str = "<session>";
    const SPACE: &str = "Client";
    const INNER_SPACE: &str = "Website";
    const OTHER_SPACE: &str = "Research";
    const SPACES_ACTOR: &str = "test";
    /// More prompts than one catch-up batch indexes.
    const PAST_A_BATCH: usize = 300;
    const ALL_THE_TIME: Duration = Duration::from_secs(60);

    /// A stored message the index reads as it reads the agent's own.
    #[derive(Clone, Serialize, Deserialize)]
    #[serde(transparent)]
    pub(crate) struct Message(Value);

    impl TitleSource for Message {
        fn first_user_text(&self) -> Option<&str> {
            self.0["text"].as_str()
        }
    }

    /// Saves a session in `cwd` whose one prompt is `prompt`, and returns its id.
    pub(crate) fn seed(state_dir: &StateDir, cwd: &Path, prompt: &str) -> SessionId {
        let session = Session::<Message, Value, Value>::new(MODEL, &cwd.to_string_lossy());
        save(state_dir, session, prompt)
    }

    /// As [`seed`], with the space the session is saved in.
    fn seed_in(state_dir: &StateDir, cwd: &Path, space: SpaceId) -> SessionId {
        let mut session = Session::<Message, Value, Value>::new(MODEL, &cwd.to_string_lossy());
        session.set_space(Some(space));
        save(state_dir, session, BEST)
    }

    fn create_space(server: &TestServer, name: &str, parent: SpaceId) -> SpaceId {
        let new = NewSpace {
            name: name.to_owned(),
            parent,
            limits: Limits::default(),
            default_mode: None,
        };
        let database = SessionDatabase::open_state(&server.state_dir).unwrap();
        database.spaces().create(new, SPACES_ACTOR).unwrap().id
    }

    /// Saves `session` with the one prompt `prompt`, and returns its id.
    fn save(
        state_dir: &StateDir,
        session: Session<Message, Value, Value>,
        prompt: &str,
    ) -> SessionId {
        save_prompts(state_dir, session, prompt, 1)
    }

    /// Saves `session` with `prompt` sent `count` times, and returns its id.
    fn save_prompts(
        state_dir: &StateDir,
        mut session: Session<Message, Value, Value>,
        prompt: &str,
        count: usize,
    ) -> SessionId {
        session.set_title(prompt.to_owned());
        session.replace_messages(
            (0..count)
                .map(|_| {
                    Message(json!({
                        "id": ItemId::generate().to_string(),
                        "type": "user",
                        "text": prompt,
                        "origin": "turn",
                    }))
                })
                .collect(),
        );
        SessionDatabase::open_state(state_dir)
            .unwrap()
            .save(&session, None)
            .unwrap();
        session.id
    }

    fn project() -> (TempDir, PathBuf) {
        let temp = TempDir::new().unwrap();
        let path = temp.path().canonicalize().unwrap();
        (temp, path)
    }

    fn get(server: &TestServer, path: &str) -> Reply {
        let token = server.device_token();
        server.send(Method::GET, &self_path(path), |request| {
            request.bearer_auth(token)
        })
    }

    fn get_ok<T: for<'de> Deserialize<'de>>(server: &TestServer, path: &str) -> T {
        let reply = get(server, path);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    fn search_matches(server: &TestServer, path: &str) -> Vec<SessionMatch> {
        get_ok::<SearchAnswer>(server, path).matches
    }

    fn search_ids(server: &TestServer, words: &str, project: Option<&str>) -> Vec<SessionId> {
        search_matches(server, &search_path(words, project))
            .into_iter()
            .map(|found| found.id)
            .collect()
    }

    fn archived_search_path(archived: &str) -> String {
        format!(
            "{}&{ARCHIVED_FIELD}={archived}",
            search_path(SEARCHED, None)
        )
    }

    fn space_search_path(space: &str) -> String {
        format!("{}&{SPACE_FIELD}={space}", search_path(SEARCHED, None))
    }

    fn patch(server: &TestServer, id: SessionId, change: Value) -> Reply {
        let token = server.device_token();
        let path = self_path(&SESSION_PATH.replace("{id}", &SessionRef::from(id).to_string()));
        server.send(Method::PATCH, &path, |request| {
            request.bearer_auth(token).json(&change)
        })
    }

    fn patch_ok(server: &TestServer, id: SessionId, change: Value) -> SessionPlacement {
        let reply = patch(server, id, change);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    fn arrangement_of(server: &TestServer, id: SessionId) -> Arrangement {
        search_matches(server, &search_path(SEARCHED, None))
            .into_iter()
            .find(|found| found.id == id)
            .unwrap()
            .arrangement
    }

    fn pinned_at(pin_order: i64) -> Arrangement {
        Arrangement {
            pinned: true,
            pin_order: Some(pin_order),
            archived_at: None,
        }
    }

    /// What the web client parses: the change it sends, where the change
    /// left the session, and the rows a search and a sidebar page list.
    #[test]
    fn session_rows_speak_what_the_web_client_reads() {
        let id: SessionId = FIXTURE_ID.parse().unwrap();
        let change =
            json!({"pinned": true, "pinOrder": PIN_PLACE, "archived": false, "title": RENAMED});
        web_fixture(WEB_FIXTURES, "session-change", &change);
        assert!(serde_json::from_value::<SessionChange>(change).is_ok());
        let placement = SessionPlacement {
            id: SessionRef::from(id).to_string(),
            title: Some(RENAMED.to_owned()),
            arrangement: pinned_at(PIN_PLACE),
        };
        web_fixture(WEB_FIXTURES, "session-placement", &json!(placement));
        let found = SessionMatch {
            id,
            title: RENAMED.to_owned(),
            cwd: FIXTURE_CWD.to_owned(),
            snippet: vec![
                Segment {
                    text: GOOD.to_owned(),
                    matched: false,
                },
                Segment {
                    text: SEARCHED.to_owned(),
                    matched: true,
                },
            ],
            time: Timestamp::from_second(FIXTURE_TIME).unwrap(),
            space: Some(None),
            arrangement: Arrangement {
                pinned: false,
                pin_order: None,
                archived_at: Some(FIXTURE_ARCHIVED_AT),
            },
        };
        web_fixture(
            WEB_FIXTURES,
            "session-search",
            &json!(SearchAnswer {
                matches: vec![found],
                indexing: true,
            }),
        );
        let page = SessionPage {
            sessions: vec![GroupedSession {
                id: SessionRef::from(id).to_string(),
                cwd: FIXTURE_CWD.to_owned(),
                title: RENAMED.to_owned(),
                name: BEST.to_owned(),
                updated_at: Some(Timestamp::from_second(FIXTURE_TIME).unwrap()),
                model: Some(MODEL.to_owned()),
                first_prompt: Some(BEST.to_owned()),
                last_prompt: Some(GOOD.to_owned()),
                last_reply: Some(FIXTURE_REPLY.to_owned()),
                space: Some(Some(FIXTURE_SPACE.parse().unwrap())),
                arrangement: pinned_at(PIN_PLACE),
            }],
            next_cursor: None,
        };

        web_fixture(WEB_FIXTURES, "session-page", &json!(page));
    }

    #[test_case(json!({"pinned": true}), pinned_at(0) ; "pinned_goes_after_the_others")]
    #[test_case(json!({"pinOrder": PIN_PLACE}), pinned_at(PIN_PLACE) ; "pin_order_pins_at_that_place")]
    #[test_case(json!({"pinned": false}), Arrangement::default() ; "unpinning_an_unpinned_session")]
    fn a_change_answers_where_the_session_now_stands(change: Value, expected: Arrangement) {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        let id = seed(&server.state_dir, &cwd, BEST);

        let placement = patch_ok(&server, id, change);

        let expected = SessionPlacement {
            id: SessionRef::from(id).to_string(),
            title: None,
            arrangement: expected,
        };
        assert_eq!(placement, expected);
        assert_eq!(arrangement_of(&server, id), expected.arrangement);
    }

    #[test]
    fn archived_sessions_answer_only_a_search_for_them() {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        let kept = seed(&server.state_dir, &cwd, BEST);
        let archived = seed(&server.state_dir, &cwd, GOOD);

        let placement = patch_ok(&server, archived, json!({"archived": true}));

        assert!(placement.arrangement.archived_at.is_some());
        assert_eq!(search_ids(&server, SEARCHED, None), [kept]);
        let found = search_matches(&server, &archived_search_path(ARCHIVED_ONLY));
        assert_eq!(
            found.iter().map(|found| found.id).collect::<Vec<_>>(),
            [archived]
        );
        assert_eq!(found[0].arrangement, placement.arrangement);
        patch_ok(&server, archived, json!({"archived": false}));
        let mut both = search_ids(&server, SEARCHED, None);
        both.sort();
        let mut expected = [kept, archived];
        expected.sort();
        assert_eq!(both, expected);
    }

    #[test]
    fn a_search_the_index_has_not_caught_up_with_says_it_is_indexing() {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        let session = Session::<Message, Value, Value>::new(MODEL, &cwd.to_string_lossy());
        save_prompts(&server.state_dir, session, BEST, PAST_A_BATCH);
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair(QUERY_FIELD, SEARCHED)
            .finish();
        let search = |budget| {
            SearchRequest::parse(&query)
                .unwrap()
                .run(&server.state_dir, &SessionVisibility::All, budget)
                .unwrap()
        };

        let cut_short = search(Duration::ZERO);
        let caught_up = search(ALL_THE_TIME);

        assert!(cut_short.indexing);
        assert!(!caught_up.indexing);
        assert_eq!(caught_up.matches.len(), 1);
    }

    /// The TUI's session picker lists a closed session by the title stored
    /// for it, which is the one a rename writes.
    #[test]
    fn a_rename_is_the_title_the_tui_lists() {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        let id = seed(&server.state_dir, &cwd, BEST);

        let placement = patch_ok(&server, id, json!({"title": UNTIDY_RENAME, "pinned": true}));

        assert_eq!(placement.title.as_deref(), Some(RENAMED));
        let listed =
            Session::<Message, Value, Value>::list(&cwd.to_string_lossy(), &server.state_dir)
                .unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|summary| (summary.id, summary.title.as_str()))
                .collect::<Vec<_>>(),
            [(id, RENAMED)]
        );
    }

    /// What runs a session owns its title, so a rename waits until it
    /// closes, and the rest of the change waits with it.
    #[test]
    fn renaming_an_open_session_is_refused_whole() {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        let id = seed(&server.state_dir, &cwd, BEST);
        let _holder = LeaseHolder::spawn(&server.state_dir, id);

        let reply = patch(&server, id, json!({"title": RENAMED, "pinned": true}));

        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
        assert_eq!(arrangement_of(&server, id), Arrangement::default());
        assert_eq!(
            patch_ok(&server, id, json!({"pinned": true})).arrangement,
            pinned_at(0)
        );
    }

    #[test_case(json!({}), StatusCode::BAD_REQUEST, Some(NOTHING_TO_CHANGE) ; "nothing_to_change")]
    #[test_case(json!({"pinned": false, "pinOrder": 1}), StatusCode::BAD_REQUEST, Some(UNPINNED_ORDER) ; "order_without_a_pin")]
    #[test_case(json!({"title": BLANK}), StatusCode::BAD_REQUEST, Some(BLANK_TITLE) ; "blank_title")]
    #[test_case(json!({"colour": "red"}), UNKNOWN_FIELD_STATUS, None ; "unknown_field")]
    fn malformed_change_is_refused(change: Value, status: StatusCode, refusal: Option<&str>) {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        let id = seed(&server.state_dir, &cwd, BEST);

        let reply = patch(&server, id, change);

        assert_eq!(reply.status, status, "{}", reply.body);
        if let Some(refusal) = refusal {
            assert_eq!(reply.body, refusal);
        }
        assert_eq!(arrangement_of(&server, id), Arrangement::default());
    }

    #[test_case(json!({"pinned": true}) ; "pin")]
    #[test_case(json!({"title": RENAMED}) ; "rename")]
    fn changing_a_session_never_saved_is_not_found(change: Value) {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        seed(&server.state_dir, &cwd, BEST);

        let reply = patch(&server, SessionId::generate(), change);

        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
    }

    #[test]
    fn best_matching_session_comes_first() {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        let best = seed(&server.state_dir, &cwd, BEST);
        let good = seed(&server.state_dir, &cwd, GOOD);
        seed(&server.state_dir, &cwd, UNRELATED);

        assert_eq!(search_ids(&server, SEARCHED, None), [best, good]);
    }

    #[test]
    fn a_match_names_its_session_and_marks_the_words() {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        let id = seed(&server.state_dir, &cwd, BEST);

        let found = search_matches(&server, &search_path(SEARCHED, None));

        let [found] = found.as_slice() else {
            panic!("{found:?}");
        };
        assert_eq!(found.id, id);
        assert_eq!(found.title, BEST);
        assert_eq!(found.cwd, cwd.to_string_lossy());
        let text: String = found
            .snippet
            .iter()
            .map(|segment| segment.text.as_str())
            .collect();
        assert_eq!(text, BEST);
        assert!(found.snippet.iter().any(|segment| segment.matched));
    }

    #[test]
    fn project_leaves_out_other_projects() {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        let (_other_dir, other) = project();
        let mine = seed(&server.state_dir, &cwd, BEST);
        let theirs = seed(&server.state_dir, &other, BEST);
        let cwd = cwd.to_string_lossy();

        assert_eq!(search_ids(&server, SEARCHED, Some(&cwd)), [mine]);
        let mut everywhere = search_ids(&server, SEARCHED, None);
        everywhere.sort();
        let mut both = [mine, theirs];
        both.sort();
        assert_eq!(everywhere, both);
    }

    /// Someone who never used spaces reads every list as it was before.
    #[test]
    fn every_list_names_the_space_of_its_sessions_once_spaces_are_used() {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        let of_general = seed_in(&server.state_dir, &cwd, GENERAL);
        let undecided = seed(&server.state_dir, &cwd, BEST);
        let named = |expected: &[(SessionId, Option<Value>)]| {
            let projects: Value = get_ok(&server, projects::PROJECTS_PATH);
            let project = projects[0][ID_FIELD].as_str().unwrap();
            let page: Value = get_ok(&server, &PROJECT_SESSIONS_PATH.replace("{id}", project));
            let found: Value = get_ok(&server, &search_path(SEARCHED, None));
            for rows in [
                &projects[0][SESSIONS_FIELD],
                &page[SESSIONS_FIELD],
                &found[MATCHES_FIELD],
            ] {
                let spaces: BTreeMap<SessionId, Option<Value>> = (rows.as_array().unwrap().iter())
                    .map(|row| {
                        let id = serde_json::from_value(row[ID_FIELD].clone()).unwrap();
                        (id, row.get(SPACE_FIELD).cloned())
                    })
                    .collect();
                assert_eq!(spaces, expected.iter().cloned().collect());
            }
        };

        named(&[(of_general, None), (undecided, None)]);
        let space = create_space(&server, SPACE, ALL_SPACES);
        let of_space = seed_in(&server.state_dir, &cwd, space);

        named(&[
            (of_general, None),
            (undecided, Some(Value::Null)),
            (of_space, Some(json!(space))),
        ]);
    }

    #[test]
    fn a_search_in_a_space_finds_what_is_in_it_and_inside_it() {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        let space = create_space(&server, SPACE, ALL_SPACES);
        let inner = create_space(&server, INNER_SPACE, space);
        let other = create_space(&server, OTHER_SPACE, ALL_SPACES);
        let [of_general, of_space, of_inner, of_other] =
            [GENERAL, space, inner, other].map(|space| seed_in(&server.state_dir, &cwd, space));
        seed(&server.state_dir, &cwd, BEST);
        let found = |space: SpaceId| -> BTreeSet<SessionId> {
            search_matches(&server, &space_search_path(&space.to_string()))
                .into_iter()
                .map(|found| found.id)
                .collect()
        };

        assert_eq!(found(GENERAL), [of_general].into());
        assert_eq!(found(space), [of_space, of_inner].into());
        assert_eq!(found(inner), [of_inner].into());
        assert_eq!(found(other), [of_other].into());
        assert_eq!(found(SpaceId::generate()), BTreeSet::new());
    }

    #[test]
    fn a_search_in_every_space_answers_while_the_spaces_cannot_be_read() {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        let id = seed(&server.state_dir, &cwd, BEST);
        hide_spaces(&server.state_dir);

        assert_eq!(search_ids(&server, SEARCHED, None), [id]);
        let refused = get(&server, &space_search_path(&GENERAL.to_string()));
        assert_eq!(refused.status, StatusCode::INTERNAL_SERVER_ERROR);
    }

    /// A page reconnecting a chat hears where its session works.
    #[test]
    fn a_sessions_directory_is_where_it_works() {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        let id = seed(&server.state_dir, &cwd, BEST);

        let directory: Value = get_ok(
            &server,
            &SESSION_PATH.replace("{id}", &SessionRef::from(id).to_string()),
        );

        assert_eq!(directory, json!({"cwd": cwd.to_string_lossy()}));
    }

    /// A match opens where `session/list` lists its session, so only the
    /// sessions it lists answer, with the directory they were saved in.
    #[test]
    fn a_match_is_a_listed_session_with_its_directory() {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        let listed = seed(&server.state_dir, &cwd, BEST);
        seed(&server.state_dir, Path::new(RELATIVE), BEST);

        let found = search_matches(&server, &search_path(SEARCHED, None));

        let found: Vec<(SessionId, &str)> = found
            .iter()
            .map(|found| (found.id, found.cwd.as_str()))
            .collect();
        assert_eq!(found, [(listed, cwd.to_str().unwrap())]);
    }

    /// The unlisted sessions are left out as the search reads its matches, so
    /// a full page of them ranked higher still leaves room for a listed one.
    #[test]
    fn better_matches_in_unlisted_sessions_leave_a_listed_one_its_place() {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        for _ in 0..SEARCH_LIMIT {
            seed(&server.state_dir, Path::new(RELATIVE), BEST);
        }
        let listed = seed(&server.state_dir, &cwd, GOOD);

        assert_eq!(search_ids(&server, SEARCHED, None), [listed]);
    }

    #[test_case(false; "visible_search")]
    #[test_case(true; "archived_search")]
    fn restricted_search_filters_before_ranking_and_projects(archived: bool) {
        let (server, host) = TestServer::start_restricted();
        let (_public, cwd) = project();
        let (_private, private_cwd) = project();
        let listed = seed(&server.state_dir, &cwd, GOOD);
        let database = SessionDatabase::open_state(&server.state_dir).unwrap();
        for _ in 0..=SEARCH_LIMIT {
            let hidden = seed(&server.state_dir, &private_cwd, BEST);
            if archived {
                database.set_archived(hidden, true).unwrap();
            }
        }
        host.show_only([listed]);
        if archived {
            database.set_archived(listed, true).unwrap();
        }

        let found = search_matches(
            &server,
            &archived_search_path(if archived {
                ARCHIVED_ONLY
            } else {
                UNARCHIVED_ONLY
            }),
        );
        assert_eq!(found.iter().map(|hit| hit.id).collect::<Vec<_>>(), [listed]);
        assert_eq!(found[0].title, GOOD);
        assert_eq!(
            get_ok::<Vec<String>>(&server, PROJECTS_PATH),
            [cwd.to_str().unwrap()]
        );
        host.show_only([]);
        assert!(get_ok::<Vec<String>>(&server, PROJECTS_PATH).is_empty());
        assert!(search_ids(&server, SEARCHED, None).is_empty());
    }

    #[test]
    fn restricted_project_pages_exclude_hidden_titles_and_cursors() {
        let (server, host) = TestServer::start_restricted();
        let (_dir, cwd) = project();
        let listed = seed(&server.state_dir, &cwd, GOOD);
        for _ in 0..PAST_A_PAGE {
            seed(&server.state_dir, &cwd, BEST);
        }
        host.show_only([listed]);

        let projects: Value = get_ok(&server, projects::PROJECTS_PATH);
        let [project] = projects.as_array().unwrap().as_slice() else {
            panic!("{projects}");
        };
        assert_eq!(project[SESSIONS_FIELD].as_array().unwrap().len(), 1);
        assert_eq!(project[SESSIONS_FIELD][0][ID_FIELD], listed.to_string());
        let path = PROJECT_SESSIONS_PATH.replace("{id}", project[ID_FIELD].as_str().unwrap());
        let page: Value = get_ok(&server, &path);
        assert_eq!(page[SESSIONS_FIELD].as_array().unwrap().len(), 1);
        assert_eq!(
            page[SESSIONS_FIELD][0][ID_FIELD],
            SessionRef::from(listed).to_string()
        );
        assert!(page[NEXT_CURSOR_FIELD].is_null());
        assert!(!page.to_string().contains(BEST));

        host.show_only([]);
        assert!(get_ok::<Vec<Value>>(&server, projects::PROJECTS_PATH).is_empty());
        assert_eq!(get(&server, &path).status, StatusCode::NOT_FOUND);
    }

    #[test_case(Method::GET, false; "directory")]
    #[test_case(Method::PATCH, false; "arrangement")]
    #[test_case(Method::POST, true; "take_over")]
    fn restricted_session_routes_treat_hidden_ids_as_unknown(method: Method, take_over: bool) {
        let (server, _host) = TestServer::start_restricted();
        let (_dir, cwd) = project();
        let hidden = seed(&server.state_dir, &cwd, BEST);
        let unknown = SessionId::generate();
        let token = server.device_token();
        let replies = [hidden, unknown].map(|id| {
            let session = SessionRef::from(id).to_string();
            let route = if take_over {
                TAKE_OVER_PATH
            } else {
                SESSION_PATH
            };
            let reply = server.send(
                method.clone(),
                &self_path(&route.replace("{id}", &session)),
                |request| {
                    let request = request.bearer_auth(&token);
                    if take_over {
                        request.json(&json!({"when": "idle"}))
                    } else if method == Method::PATCH {
                        request.json(&json!({"title": RENAMED}))
                    } else {
                        request
                    }
                },
            );
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
            reply.body.replace(&session, PRIVATE_ID)
        });
        assert_eq!(replies[0], replies[1]);
        assert_eq!(
            SessionDatabase::open_state(&server.state_dir)
                .unwrap()
                .local_session_locations()
                .unwrap()[0]
                .title,
            BEST
        );
    }

    #[test_case(false; "unarchived")]
    #[test_case(true; "archived")]
    fn private_leases_hide_search_hits_projects_and_paged_previews(archived: bool) {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        let (_hidden_dir, hidden_cwd) = project();
        let listed = seed(&server.state_dir, &cwd, GOOD);
        let database = SessionDatabase::open_state(&server.state_dir).unwrap();
        database.set_archived(listed, archived).unwrap();
        let mut leases = Vec::new();
        for index in 0..PAST_A_PAGE {
            let hidden = seed(
                &server.state_dir,
                if index == 0 { &hidden_cwd } else { &cwd },
                BEST,
            );
            database.set_archived(hidden, archived).unwrap();
            leases.push(SessionLease::acquire_private(&server.state_dir, hidden, true).unwrap());
        }
        let query = if archived {
            ARCHIVED_ONLY
        } else {
            UNARCHIVED_ONLY
        };
        let found = search_matches(&server, &archived_search_path(query));
        assert_eq!(found.iter().map(|hit| hit.id).collect::<Vec<_>>(), [listed]);
        let projects: Value = get_ok(&server, projects::PROJECTS_PATH);
        let [project] = projects.as_array().unwrap().as_slice() else {
            panic!("{projects}");
        };
        assert_eq!(project[SESSIONS_FIELD].as_array().unwrap().len(), 1);
        let path = PROJECT_SESSIONS_PATH.replace("{id}", project[ID_FIELD].as_str().unwrap());
        let page: Value = get_ok(&server, &format!("{path}?{ARCHIVED_FIELD}={query}"));
        assert_eq!(page[SESSIONS_FIELD].as_array().unwrap().len(), 1);
        assert_eq!(
            page[SESSIONS_FIELD][0][ID_FIELD],
            SessionRef::from(listed).to_string()
        );
        assert!(page[NEXT_CURSOR_FIELD].is_null());
        assert!(!page.to_string().contains(BEST));
        let hidden = leases[0].id();
        leases[0].set_private(false).unwrap();
        assert!(
            search_matches(&server, &archived_search_path(query))
                .iter()
                .any(|hit| hit.id == hidden)
        );
        leases[0].set_private(true).unwrap();
        drop(leases);
        assert_eq!(
            get_ok::<Vec<Value>>(&server, projects::PROJECTS_PATH).len(),
            2
        );
    }

    #[test_case(Method::GET, false; "directory")]
    #[test_case(Method::PATCH, false; "arrangement")]
    #[test_case(Method::POST, true; "take_over")]
    fn private_lease_admission_is_indistinguishable_from_unknown(method: Method, take_over: bool) {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        let hidden = seed(&server.state_dir, &cwd, BEST);
        let lease = SessionLease::acquire_private(&server.state_dir, hidden, true).unwrap();
        let token = server.device_token();
        let replies = [hidden, SessionId::generate()].map(|id| {
            let session = SessionRef::from(id).to_string();
            let route = if take_over {
                TAKE_OVER_PATH
            } else {
                SESSION_PATH
            };
            let reply = server.send(
                method.clone(),
                &self_path(&route.replace("{id}", &session)),
                |request| {
                    let request = request.bearer_auth(&token);
                    if take_over {
                        request.json(&json!({"when": "idle"}))
                    } else if method == Method::PATCH {
                        request.json(&json!({"title": RENAMED}))
                    } else {
                        request
                    }
                },
            );
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
            reply.body.replace(&session, PRIVATE_ID)
        });
        assert_eq!(replies[0], replies[1]);
        lease.set_private(false).unwrap();
        assert_eq!(
            get(
                &server,
                &SESSION_PATH.replace("{id}", &SessionRef::from(hidden).to_string())
            )
            .status,
            StatusCode::OK
        );
    }

    /// Every directory a listed session runs in, newest activity first, even
    /// one whose sessions are all older than a page of another's.
    #[test]
    fn projects_are_every_listed_directory_newest_first() {
        let server = TestServer::start();
        let (_older_dir, older) = project();
        let (_newer_dir, newer) = project();
        let at = |cwd: &Path, updated_at: u64| {
            let mut session = Session::new(MODEL, &cwd.to_string_lossy());
            session.updated_at = updated_at;
            save(&server.state_dir, session, GOOD);
        };
        at(&older, 1);
        for updated_at in 2..=PAST_A_PAGE + 1 {
            at(&newer, updated_at);
        }
        let mut unlisted = Session::new(MODEL, RELATIVE);
        unlisted.updated_at = PAST_A_PAGE + 2;
        save(&server.state_dir, unlisted, GOOD);

        let projects: Vec<String> = get_ok(&server, PROJECTS_PATH);

        assert_eq!(
            projects,
            [newer, older].map(|cwd| cwd.to_string_lossy().into_owned())
        );
    }

    #[test]
    fn a_store_not_made_yet_has_no_projects() {
        let server = TestServer::start();

        let projects: Vec<String> = get_ok(&server, PROJECTS_PATH);

        assert!(projects.is_empty());
    }

    #[test]
    fn no_match_is_an_empty_list() {
        let server = TestServer::start();
        let (_dir, cwd) = project();
        seed(&server.state_dir, &cwd, BEST);

        assert!(search_ids(&server, NOTHING_MATCHES, None).is_empty());
    }

    #[test_case(SEARCH_PATH.to_owned(), NO_QUERY ; "no_query")]
    #[test_case(search_path(BLANK, None), NO_QUERY ; "blank_query")]
    #[test_case(search_path(SEARCHED, Some(RELATIVE)), RELATIVE_PROJECT ; "relative_project")]
    #[test_case(archived_search_path(BLANK), BAD_ARCHIVED ; "archived_neither_true_nor_false")]
    #[test_case(space_search_path(SPACE), BAD_SPACE ; "space_not_an_id")]
    fn malformed_search_is_refused(path: String, refusal: &str) {
        let server = TestServer::start();

        let reply = get(&server, &path);

        assert_eq!(reply.status, StatusCode::BAD_REQUEST);
        assert_eq!(reply.body, refusal);
    }

    #[test_case(0..0, &[(SNIPPET, false)] ; "nothing_marked")]
    #[test_case(MATCH_START..MATCH_END, &[("café ", false), ("deploy", true), (" now", false)] ; "word_after_a_wide_char")]
    #[test_case(INSIDE_A_CHAR..MATCH_END, &[(SNIPPET, false)] ; "range_inside_a_char_is_unmarked")]
    fn snippet_splits_at_its_highlights(highlight: Range<usize>, expected: &[(&str, bool)]) {
        let split = segments(SNIPPET, &[highlight]);

        let split: Vec<(&str, bool)> = split
            .iter()
            .map(|segment| (segment.text.as_str(), segment.matched))
            .collect();
        assert_eq!(split, expected);
    }

    /// Holds a lease on the session the environment names until its input
    /// closes, when a test runs it as a child process. A no-op otherwise.
    #[test]
    fn lease_holder_process() {
        let Some(state) = env::var_os(CHILD_STATE_ENV) else {
            return;
        };
        let state_dir = StateDir::from_path(PathBuf::from(state));
        let id = env::var(CHILD_ID_ENV).unwrap().parse().unwrap();
        let _lease =
            SessionLease::acquire_private(&state_dir, id, env::var_os(CHILD_PRIVATE_ENV).is_some())
                .unwrap();
        println!("{CHILD_READY}");
        io::stdout().flush().unwrap();
        io::stdin().read_line(&mut String::new()).unwrap();
    }

    /// A child process that holds the lease on a session until dropped.
    pub(crate) struct LeaseHolder(Child);

    impl LeaseHolder {
        pub(crate) fn spawn(state_dir: &StateDir, id: SessionId) -> Self {
            Self::spawn_with(state_dir, id, false)
        }

        pub(crate) fn spawn_private(state_dir: &StateDir, id: SessionId) -> Self {
            Self::spawn_with(state_dir, id, true)
        }

        fn spawn_with(state_dir: &StateDir, id: SessionId, private: bool) -> Self {
            let mut command = Command::new(env::current_exe().unwrap());
            command
                .args(["--exact", CHILD_TEST, "--nocapture"])
                .env(CHILD_STATE_ENV, state_dir.path())
                .env(CHILD_ID_ENV, id.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped());
            if private {
                command.env(CHILD_PRIVATE_ENV, "1");
            }
            let mut child = command.spawn().unwrap();
            let ready = BufReader::new(child.stdout.take().unwrap())
                .lines()
                .map_while(Result::ok)
                .any(|line| line.contains(CHILD_READY));
            assert!(ready, "the lease holder never held its lease");
            Self(child)
        }

        /// The process its lease names, where a lease names one.
        pub(crate) fn named_pid(&self) -> Option<u32> {
            Some(self.0.id())
        }
    }

    impl Drop for LeaseHolder {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            let _ = self.0.wait();
        }
    }

    /// By id, whatever the directory, so a stored session the host is
    /// deleting, which runs nowhere, is its own too.
    #[test_case(Some(PathBuf::new()) ; "running")]
    #[test_case(None ; "being_deleted")]
    fn held_leaves_out_the_hosts_own_sessions_by_id(cwd: Option<PathBuf>) {
        let own = SessionId::generate();
        let theirs = SessionId::generate();
        let (host, _detaches) = Echo::hosting(vec![OpenSession { id: own, cwd }]);
        let server = TestServer::start_serving(SERVE_LIMITS, SOCKET_LIMITS, host);
        let _own_holder = LeaseHolder::spawn(&server.state_dir, own);
        let their_holder = LeaseHolder::spawn(&server.state_dir, theirs);

        let held: Vec<HeldSession> = get_ok(&server, HELD_PATH);

        assert_eq!(held, [HeldSession::new(theirs, their_holder.named_pid())]);
    }

    /// A page offers to take a held session over only where the server can
    /// ask its holder: where the lease names the process and the platform
    /// tells who answers on a socket.
    #[test]
    fn a_held_session_offers_take_over_where_its_lease_names_the_holder() {
        let server = TestServer::start();
        let theirs = SessionId::generate();
        let _holder = LeaseHolder::spawn(&server.state_dir, theirs);

        let held: Value = get_ok(&server, HELD_PATH);

        assert_eq!(held[0][TAKE_OVER_FIELD], json!(RELEASE_SUPPORTED));
    }

    #[test]
    fn restricted_held_sessions_exclude_private_leases() {
        let (server, host) = TestServer::start_restricted();
        let visible = SessionId::generate();
        let hidden = SessionId::generate();
        let visible_holder = LeaseHolder::spawn(&server.state_dir, visible);
        let _hidden_holder = LeaseHolder::spawn(&server.state_dir, hidden);
        host.show_only([visible]);
        assert_eq!(
            get_ok::<Vec<HeldSession>>(&server, HELD_PATH),
            [HeldSession::new(visible, visible_holder.named_pid())]
        );
        host.show_only([]);
        assert!(get_ok::<Vec<HeldSession>>(&server, HELD_PATH).is_empty());
    }

    #[test]
    fn private_leases_never_offer_take_over_in_a_shared_state_directory() {
        let server = TestServer::start();
        let public = SessionId::generate();
        let hidden = SessionId::generate();
        let holder = LeaseHolder::spawn(&server.state_dir, public);
        let _private = LeaseHolder::spawn_private(&server.state_dir, hidden);
        assert_eq!(
            get_ok::<Vec<HeldSession>>(&server, HELD_PATH),
            [HeldSession::new(public, holder.named_pid())]
        );
    }

    /// A host running `own` while `open` says so.
    struct Running {
        own: SessionId,
        open: Mutex<bool>,
    }

    impl HostSessions for Running {
        fn open_sessions(&self) -> Option<Vec<OpenSession>> {
            let open = *self.open.lock().unwrap();
            let own = open.then_some(OpenSession {
                id: self.own,
                cwd: None,
            });
            Some(Vec::from_iter(own))
        }

        fn claim(&self, _: &Path) -> Option<HostClaim> {
            Some(HostClaim::new(|_, _| IdleClose::Closed))
        }
    }

    /// The host closes or opens its session while the leases are read, which
    /// both name it.
    #[test_case(true ; "closed_while_the_leases_were_read")]
    #[test_case(false ; "opened_while_the_leases_were_read")]
    fn held_leaves_out_a_session_the_host_ran_while_leases_were_read(open_before: bool) {
        let own = SessionId::generate();
        let theirs = SessionId::generate();
        let host = Running {
            own,
            open: Mutex::new(open_before),
        };
        let read_leases = || {
            *host.open.lock().unwrap() = !open_before;
            [own, theirs]
                .map(|id| LeasedSession { id, pid: None })
                .into()
        };

        let held = held_elsewhere(read_leases, &host, &SessionVisibility::All);

        assert_eq!(held, [HeldSession::new(theirs, None)]);
    }

    /// Where a lease names its process, one this process holds is left out
    /// even when the host does not name it.
    #[cfg(unix)]
    #[test]
    fn held_leaves_out_leases_this_process_holds() {
        let server = TestServer::start();
        let theirs = SessionId::generate();
        let _own = SessionLease::acquire(&server.state_dir, SessionId::generate()).unwrap();
        let their_holder = LeaseHolder::spawn(&server.state_dir, theirs);

        let held: Vec<HeldSession> = get_ok(&server, HELD_PATH);

        assert_eq!(held, [HeldSession::new(theirs, their_holder.named_pid())]);
    }

    #[test]
    fn held_offers_no_take_over_of_a_session_a_tui_of_the_node_runs() {
        let (run, other) = (SessionId::generate(), SessionId::generate());
        let mut held = [run, other].map(|id| HeldSession::new(id, Some(process::id())));

        run_by_tuis(&mut held, &[run]);

        assert_eq!(held.map(|held| held.take_over), [false, RELEASE_SUPPORTED]);
    }
}
