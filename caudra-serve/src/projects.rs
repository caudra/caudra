//! The projects the web UI lists: the directories saved sessions work in, the
//! ones the server's open sessions work in before their first save, and the
//! ones a user added, each git repository once, under its main checkout,
//! or its own directory when it is bare, with every checkout git records for
//! it. Worktrees are created and removed through the same code as
//! `/worktree`, and a removal is refused while the worktree has uncommitted
//! changes, a session open in any Caudra, or a terminal of the server's
//! started in it. A removed project leaves the listing, its sessions
//! archived, until it is used again.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::{self, Display, Formatter};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{fs, io, mem};

use axum::extract::{self, Query, State};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_agent::projects::binding_location;
use caudra_agent::worktree::git::{GitError, QUERY_TIMEOUT, TREE_TIMEOUT};
use caudra_agent::worktree::{
    self, Backend, Changes, Created, FreshWorktree, NewWorktree, Removal, RemoveRequest,
    WorktreeError, counterpart, label,
};
use caudra_code_intel::hub as code_intel_hub;
use caudra_config::{BrowserConfig, CodeIntelConfig};
use caudra_files::fs::watch::{DirWatch, Heard, Reach};
use caudra_files::scm::ops;
use caudra_files::scm::remote::NamedWebRemote;
use caudra_files::scm::repo::Repo;
use caudra_storage::checkout::{self, CheckoutMember, RepositoryKey};
use caudra_storage::id::{SessionId, SessionRef, SpaceId};
use caudra_storage::origin_spool::OriginSpool;
use caudra_storage::paths::home;
use caudra_storage::project_identity::ProjectId;
use caudra_storage::project_registry::{BindingState, ProjectRegistryError};
use caudra_storage::sessions::{SessionDatabase, SessionError, SessionLease, SessionLocation};
use caudra_storage::spaces::ItemKind;
use caudra_storage::state::{SCOPE_GLOBAL, StateKey, StateStore};
use caudra_storage::worktree_origins::WorktreeOrigin as StoredWorktreeOrigin;
use caudra_storage::worktrees::{self as recorded, LeasedMove};
use caudra_storage::{StateClass, StateDir, StorageError, now_epoch};
use caudra_terminal_host::bounded_process::{ProcessGroups, run_detached};
use http::StatusCode;
use serde::{Deserialize, Serialize, Serializer};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::task::JoinError;

use crate::browser::Browsers;
use crate::lifetime::Lifetime;
use crate::link::{CheckoutRoot, LentRoots, POLICY_REVISION_HEADER, spawn_blocking};
use crate::node::{NodeChanges, NodeState};
use crate::plain_text::plain;
#[cfg(all(test, unix))]
use crate::removals::Wait;
use crate::removals::{
    Holders, HostClaim, IdleClose, Removals, Unsettled, Working, inside, judged,
};
use crate::roots::Roots;
use crate::sessions::{HostSessions, SessionVisibility};
#[cfg(unix)]
use crate::terminal::TerminalHolders;
use crate::terminal::{TerminalId, Terminals, Unclaimed};
use crate::workbench::intel::Intel;
use crate::workbench::{CaudraDirs, RemoteRef};

pub(crate) const PROJECTS_PATH: &str = "/projects";
pub(crate) const PROJECT_PATH: &str = "/projects/{id}";
pub(crate) const PROJECT_WORKTREES_PATH: &str = "/projects/{id}/worktrees";
pub(crate) const FRESH_WORKTREES_PATH: &str = "/projects/{id}/worktrees/fresh";
pub(crate) const WORKTREE_PATH: &str = "/worktrees/{id}";
pub(crate) const SESSION_PATH: &str = "/sessions/{id}";
pub(crate) const FOLDERS_PATH: &str = "/folders";
/// The most subfolders one folder listing names.
const MAX_FOLDERS: usize = 2000;
const HIDDEN_PREFIX: char = '.';
const HOME_SHORTHAND: &str = "~";
/// The roots a user added, kept beside the other small values of the state
/// directory, so they outlive the server.
const ADDED_PROJECTS: StateKey = StateKey {
    name: "serve.projects",
    class: StateClass::Persistent,
};
/// The roots a user removed, each listed again once it is used after its
/// removal.
const REMOVED_PROJECTS: StateKey = StateKey {
    name: "serve.removed_projects",
    class: StateClass::Persistent,
};
/// Enough of a path's SHA-256 that two listed paths never share an ID.
const ID_BYTES: usize = 16;
const DEFAULT_BASE: &str = "HEAD";
/// How many changed files, or open sessions, a refusal names before it
/// counts the rest.
const NAMED: usize = 10;
const LISTING_MOVES_THEM: &str = "Listing the projects again moves them";
#[cfg(test)]
const INJECTED_FAILURE: &str = "the test made this storage step fail";
/// Creating a worktree asks git at most three questions before it adds one:
/// the commit its base names, whether its branch name is one, and whether
/// that branch exists. Removing one asks two: whether it has changes, before
/// its idle sessions close and again before it is removed.
const QUERIES_PER_CHANGE: u32 = 3;
/// As long as git may take to create a worktree tracking nothing, or remove
/// one.
const CHANGE_LIFETIME: Duration =
    TREE_TIMEOUT.saturating_add(QUERY_TIMEOUT.saturating_mul(QUERIES_PER_CHANGE));
/// A worktree that tracks an upstream asks three more: whether the upstream
/// names a commit, whether its branch exists, then what that branch tracks
/// or to track it. Then it fast-forwards to it.
const UPSTREAM_QUERIES: u32 = 3;
/// As long as git may take to create or remove a worktree, which the request
/// keeps its connection open for.
pub(crate) const WORKTREE_LIFETIME: Duration = CHANGE_LIFETIME
    .saturating_add(TREE_TIMEOUT)
    .saturating_add(QUERY_TIMEOUT.saturating_mul(UPSTREAM_QUERIES));
const REMOTE_REFS: &str = "refs/remotes/";
/// What a branch that existed tracks, when it tracks nothing.
const NO_UPSTREAM: &str = "no remote branch";
pub(crate) const TRACKS_ANOTHER: &str =
    "Check it out without an upstream, or choose another branch name";
pub(crate) const CHOOSE_SOURCE_AGAIN: &str = "Choose where the worktree starts again";
const DETACHED: &str = "a detached HEAD";
pub(crate) const CLONE_PATH: &str = "/projects/clone";
pub(crate) const CLONE_RUN_PATH: &str = "/projects/clone/{id}";
/// A large repository over a slow link takes a while.
const CLONE_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// Over SSH, then over HTTPS.
const CLONE_ATTEMPTS: u32 = 2;
const CLONE_LIFETIME: Duration = CLONE_TIMEOUT.saturating_mul(CLONE_ATTEMPTS);
const GIT_INIT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_CLONE_ID: usize = 64;
const MAX_FOLDER_NAME: usize = 255;
const GIT_SUFFIX: &str = ".git";
const GIT_ENTRY: &str = ".git";
const GIT_HEAD: &str = "HEAD";
const GIT_CONFIG: &str = "config";
const URL_SEPARATOR: char = '/';
/// Variables that would point git at another repository than the one asked.
const FOREIGN_REPOSITORY: [&str; 4] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
];
pub(crate) const UPSTREAM_OPTION: &str = "An upstream cannot start with a dash";
pub(crate) const CHOOSE_DESTINATION: &str = "Choose a destination path";
pub(crate) const NOT_A_DIRECTORY: &str = "is not a directory";
pub(crate) const NOT_EMPTY: &str = "is not empty";
pub(crate) const CLONE_CANCELLED: &str = "Cloning was cancelled";
pub(crate) const CLONE_ID: &str = "Name the clone with 1 to 64 letters, digits or dashes";
pub(crate) const CLONE_RUNNING: &str = "A clone with that id is already running";
pub(crate) const FOLDER_NAME: &str = "Name the folder without slashes, colons or control characters, and do not start it with a dot or dash";
pub(crate) const CLONE_THERE: &str = "already has a clone running into it";
/// Follows the name of a session a removal is refused for that closed but
/// has not stopped yet.
const STILL_STOPPING: &str = "still stopping";
/// Follows the name of a session a removal is refused for that the server
/// still has open, doing what it could not say in time.
const STILL_OPEN: &str = "still open";
/// Seconds the time git added a worktree may trail the time its session's
/// hook read, which has whole seconds only.
const ORIGIN_SLACK_SECONDS: u64 = 1;

#[derive(Debug, Error)]
pub(crate) enum ProjectError {
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Worktree(WorktreeError),
    #[error(transparent)]
    Git(GitError),
    #[error("{0} is not an absolute path")]
    Relative(PathBuf),
    #[error("{} is not a directory: {source}", path.display())]
    NotADirectory {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{} does not exist", .0.display())]
    Missing(PathBuf),
    #[error("{} already exists", .0.display())]
    FolderExists(PathBuf),
    #[error("could not create {}: {source}", path.display())]
    Uncreatable {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{FOLDER_NAME}")]
    BadFolderName,
    #[error("git init failed in {}: {}", .0.display(), .1)]
    GitInit(PathBuf, String),
    #[error("{} is outside the directories this machine lets a hub reach", .0.display())]
    OutsideRoots(PathBuf),
    #[error("choose a folder: this machine has no home folder or allowed root")]
    NoStart,
    #[error("{} cannot be read: {source}", path.display())]
    Unreadable {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("there is no project {0}")]
    UnknownProject(String),
    #[error("there is no worktree {0}")]
    UnknownWorktree(String),
    #[error("there is no saved session {0}")]
    UnknownSession(String),
    #[error("{} is not a git repository", .0.display())]
    NotARepository(PathBuf),
    #[error("{} is the main checkout, which cannot be removed", .0.display())]
    MainCheckout(PathBuf),
    #[error("worktree {0} is already being removed")]
    BeingRemoved(String),
    #[error("project {0}, or one of its worktrees, is already being removed")]
    ProjectBeingRemoved(String),
    #[error("worktree {name} stays: its checkouts could not be recorded first: {source}")]
    Unrecorded {
        name: String,
        #[source]
        source: Box<SessionError>,
    },
    /// `files` are the first [`NAMED`] changed, relative to the worktree,
    /// and `more` counts the rest.
    #[error(
        "worktree {name} has uncommitted changes: {}. Commit, stash or discard them first",
        named(.files, *.more)
    )]
    Dirty {
        name: String,
        files: Vec<String>,
        more: usize,
    },
    #[error(
        "{subject} {name} has a session open: {}. Let the turns finish, or close the sessions, first",
        held_names(.holders)
    )]
    Held {
        subject: Subject,
        name: String,
        holders: Vec<HeldSession>,
    },
    #[error("worktree {name} has {}", terminals_open(.terminals.len()))]
    TerminalsOpen {
        name: String,
        terminals: Vec<TerminalId>,
    },
    #[error("project {0} has a terminal still starting. Try again once it has started")]
    TerminalStarting(String),
    #[error(
        "the server is stopping, so no worktree was created or removed. Try again once it has restarted"
    )]
    ServerStopping,
    #[error(
        "the server is stopping, so the project was not removed. Try again once it has restarted"
    )]
    StoppingKeptProject,
    #[error(
        "worktree changes are stuck: too much of the git they ran is still running, so no worktree was created or removed. Restart the server"
    )]
    ChangesStuck,
    #[error(
        "worktree {name} was removed, but its sessions could not be moved out of it: {source}. {}",
        LISTING_MOVES_THEM
    )]
    Unmoved {
        name: String,
        #[source]
        source: Box<SessionError>,
    },
    #[error("the request stopped before it finished: {0}")]
    Stopped(#[from] JoinError),
    #[error("cursor {0} was not issued by this listing")]
    BadCursor(String),
    #[error("archived must be true or false, not {0}")]
    BadArchived(String),
    #[error(
        "session {0} is still moving out of a worktree being removed. Ask again once the removal ends"
    )]
    StillMoving(String),
    #[error(
        "Branch {0} is checked out in the main checkout. Open the main checkout, or use Switch there"
    )]
    CheckedOutInMain(String),
    #[error("{UPSTREAM_OPTION}")]
    OptionLikeUpstream,
    #[error(
        "Branch {branch} already exists and tracks {current}, not {requested}. {TRACKS_ANOTHER}"
    )]
    TracksAnother {
        branch: String,
        current: String,
        requested: String,
    },
    #[error(
        "{} is on {} now, not {}. {CHOOSE_SOURCE_AGAIN}",
        root.display(),
        branch_or_detached(.current.as_deref()),
        branch_or_detached(.expected.as_deref())
    )]
    SourceMoved {
        root: PathBuf,
        expected: Option<String>,
        current: Option<String>,
    },
    #[error(
        "{} has no commit yet, so a worktree has nothing to start from. Commit there first",
        .0.display()
    )]
    NoCommitYet(PathBuf),
    #[error("{0}")]
    BadClone(&'static str),
    #[error("{CHOOSE_DESTINATION}")]
    ChooseDestination,
    #[error("{} {NOT_A_DIRECTORY}", .0.display())]
    DestinationNotDirectory(PathBuf),
    #[error("{} {NOT_EMPTY}", .0.display())]
    DestinationNotEmpty(PathBuf),
    #[error("{} {CLONE_THERE}", .0.display())]
    CloningThere(PathBuf),
    #[error("{CLONE_CANCELLED}")]
    CloneCancelled,
    #[error("{0}")]
    CloneFailed(String),
}

impl ProjectError {
    pub(crate) fn status(&self) -> StatusCode {
        match self {
            Self::Session(_)
            | Self::Storage(_)
            | Self::Git(_)
            | Self::Unrecorded { .. }
            | Self::Unmoved { .. }
            | Self::GitInit(..)
            | Self::Stopped(_) => StatusCode::INTERNAL_SERVER_ERROR,
            Self::Worktree(error) => worktree_status(error),
            Self::Relative(_)
            | Self::NotADirectory { .. }
            | Self::BadCursor(_)
            | Self::BadArchived(_)
            | Self::OptionLikeUpstream
            | Self::BadClone(_)
            | Self::BadFolderName
            | Self::ChooseDestination
            | Self::DestinationNotDirectory(_)
            | Self::DestinationNotEmpty(_) => StatusCode::BAD_REQUEST,
            Self::OutsideRoots(_) | Self::Unreadable { .. } | Self::Uncreatable { .. } => {
                StatusCode::FORBIDDEN
            }
            Self::Missing(_)
            | Self::UnknownProject(_)
            | Self::UnknownWorktree(_)
            | Self::UnknownSession(_) => StatusCode::NOT_FOUND,
            Self::NotARepository(_)
            | Self::MainCheckout(_)
            | Self::BeingRemoved(_)
            | Self::ProjectBeingRemoved(_)
            | Self::Dirty { .. }
            | Self::Held { .. }
            | Self::TerminalsOpen { .. }
            | Self::TerminalStarting(_)
            | Self::CheckedOutInMain(_)
            | Self::TracksAnother { .. }
            | Self::SourceMoved { .. }
            | Self::NoCommitYet(_)
            | Self::CloningThere(_)
            | Self::CloneCancelled
            | Self::FolderExists(_)
            | Self::NoStart => StatusCode::CONFLICT,
            Self::CloneFailed(_) => StatusCode::BAD_GATEWAY,
            Self::ServerStopping
            | Self::StoppingKeptProject
            | Self::ChangesStuck
            | Self::StillMoving(_) => StatusCode::SERVICE_UNAVAILABLE,
        }
    }

    /// The message on one line, with nothing a name put in it that a
    /// terminal would act on.
    pub(crate) fn message(&self) -> String {
        plain(&self.to_string())
    }

    /// What keeps a removal from going ahead, each for the browser to link
    /// to, for the refusals that name them.
    pub(crate) fn blockers(&self) -> Option<Vec<Blocker<'_>>> {
        match self {
            Self::Held { holders, .. } => Some(
                holders
                    .iter()
                    .map(|holder| Blocker::Session {
                        id: holder.id,
                        name: &holder.name,
                        state: holder.state,
                    })
                    .collect(),
            ),
            Self::Dirty { files, .. } => {
                Some(files.iter().map(|path| Blocker::File { path }).collect())
            }
            Self::TerminalsOpen { terminals, .. } => Some(
                terminals
                    .iter()
                    .map(|&id| Blocker::Terminal { id })
                    .collect(),
            ),
            _ => None,
        }
    }
}

/// A session a removal is refused for, and what it was doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HeldSession {
    pub id: SessionId,
    /// Its title, empty when it has none or was never saved.
    pub name: String,
    pub state: HeldState,
}

impl Display for HeldSession {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        if self.name.is_empty() {
            write!(formatter, "{}", self.id)?;
        } else {
            write!(formatter, "\"{}\" ({})", self.name, self.id)?;
        }
        match self.state.said() {
            Some(said) => write!(formatter, " {said}"),
            None => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HeldState {
    /// Runs a turn, waits on its client, or is starting, on the server.
    Working,
    /// Closed on the server, but has not stopped yet.
    Stopping,
    /// Still open on the server, doing what it could not say in time.
    Open,
    /// Open in another process.
    Elsewhere,
}

impl HeldState {
    /// What follows the session's name in the refusal.
    fn said(self) -> Option<&'static str> {
        match self {
            Self::Working | Self::Elsewhere => None,
            Self::Stopping => Some(STILL_STOPPING),
            Self::Open => Some(STILL_OPEN),
        }
    }
}

/// One thing a refused removal names, as the browser reads it.
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Blocker<'a> {
    Session {
        id: SessionId,
        name: &'a str,
        state: HeldState,
    },
    /// A changed file, relative to the worktree.
    File { path: &'a str },
    /// A terminal of the server's, by the id `GET /terminals` lists it with.
    Terminal { id: TerminalId },
}

/// A refusal that names its blockers.
#[derive(Serialize)]
struct BlockedRefusal<'a> {
    error: String,
    blockers: Vec<Blocker<'a>>,
}

/// A refusal for a folder that does not exist yet, which the browser
/// offers to create.
#[derive(Serialize)]
struct MissingRefusal<'a> {
    error: String,
    missing: &'a Path,
}

/// Git a stop kept from starting reads as the stopping server's refusal,
/// and git refused for too much still running as changes stuck: a change
/// here runs no git after the one that changes the worktree, so nothing
/// changed.
impl From<GitError> for ProjectError {
    fn from(error: GitError) -> Self {
        unstarted(&error).unwrap_or(Self::Git(error))
    }
}

impl From<WorktreeError> for ProjectError {
    fn from(error: WorktreeError) -> Self {
        match error {
            WorktreeError::Git(error) => {
                unstarted(&error).unwrap_or(Self::Worktree(WorktreeError::Git(error)))
            }
            error => Self::Worktree(error),
        }
    }
}

/// How many terminals are open in a worktree, and what to do about them.
fn terminals_open(count: usize) -> String {
    if count == 1 {
        "1 terminal open in it. Close it first".to_owned()
    } else {
        format!("{count} terminals open in it. Close them first")
    }
}

fn branch_or_detached(branch: Option<&str>) -> String {
    branch.map_or_else(|| DETACHED.to_owned(), |branch| format!("branch {branch}"))
}

/// What git that never started reads as, if it did not.
fn unstarted(error: &GitError) -> Option<ProjectError> {
    if error.is_stopped() {
        Some(ProjectError::ServerStopping)
    } else if error.is_busy() {
        Some(ProjectError::ChangesStuck)
    } else {
        None
    }
}

/// A revision or branch name git refuses is the request's fault, and what
/// the repository already holds is a conflict with it. Anything else, such as
/// git failing to read the repository or to run, is the server's.
fn worktree_status(error: &WorktreeError) -> StatusCode {
    match error {
        WorktreeError::Git(error) if error.is_bad_input() => StatusCode::BAD_REQUEST,
        WorktreeError::Git(error) if error.is_conflict() => StatusCode::CONFLICT,
        WorktreeError::Exists(_)
        | WorktreeError::CarryNeedsHead
        | WorktreeError::Diverged
        | WorktreeError::MainDirty
        | WorktreeError::MovedPast => StatusCode::CONFLICT,
        WorktreeError::Git(_)
        | WorktreeError::Host(_)
        | WorktreeError::Directory { .. }
        | WorktreeError::BranchName(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

impl IntoResponse for ProjectError {
    fn into_response(self) -> Response {
        let status = self.status();
        if status.is_server_error() {
            tracing::error!(error = %self, "projects request failed");
        }
        if let Self::Missing(missing) = &self {
            let error = self.message();
            return (status, Json(MissingRefusal { error, missing })).into_response();
        }
        match self.blockers() {
            Some(blockers) => (
                status,
                Json(BlockedRefusal {
                    error: self.message(),
                    blockers,
                }),
            )
                .into_response(),
            None => (status, format!("{}\n", self.message())).into_response(),
        }
    }
}

/// What a removal refused for an open session would have removed.
#[derive(Debug)]
pub(crate) enum Subject {
    Worktree,
    Project,
}

impl Display for Subject {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Worktree => "worktree",
            Self::Project => "project",
        })
    }
}

/// A project root a user removed, and when, in Unix seconds as a session's
/// `updated_at` counts them.
#[derive(Debug, Serialize, Deserialize)]
struct RemovedProject {
    root: PathBuf,
    removed_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Project {
    pub id: String,
    #[serde(serialize_with = "lossy")]
    pub root: PathBuf,
    pub name: String,
    /// Every checkout of the repository, the main one first; `None` outside
    /// git.
    pub worktrees: Option<Vec<Worktree>>,
    /// The sessions in none of its checkouts.
    pub sessions: Vec<ProjectSession>,
    /// The space it belongs to, then those it is shared with. Empty while
    /// there is only General, and where its folder is bound to no project.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub spaces: Vec<SpaceId>,
    /// The registry's ID of the project its folder is bound to, by which the
    /// spaces name it. Set where `spaces` is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(skip)]
    repository: Option<RepositoryKey>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Worktree {
    pub id: String,
    #[serde(serialize_with = "lossy")]
    pub root: PathBuf,
    pub branch: Option<String>,
    /// The main checkout, which stays.
    pub main: bool,
    pub sessions: Vec<ProjectSession>,
    /// Where the checkout's branch lives on its code host.
    pub remote: Option<RemoteRef>,
    /// Every remote with a code host page, the one `remote` describes first.
    pub remotes: Vec<NamedRemoteRef>,
    /// The session whose shell added the linked worktree, while the session
    /// list shows it.
    pub origin: Option<WorktreeOrigin>,
}

/// The session that added a linked worktree, as a chat tab opens it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct WorktreeOrigin {
    pub session: SessionId,
    pub title: String,
    pub cwd: String,
    /// Where the session worked when it added the worktree.
    pub added_in: String,
}

impl From<StoredWorktreeOrigin> for WorktreeOrigin {
    fn from(origin: StoredWorktreeOrigin) -> Self {
        Self {
            session: origin.session,
            title: origin.title,
            cwd: origin.cwd,
            added_in: origin.added_in,
        }
    }
}

/// A remote with a code host page, as its fetch URL is configured.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct NamedRemoteRef {
    pub name: String,
    /// Lowercase, with the port an HTTP(S) URL named.
    pub host: String,
    pub path: String,
}

impl From<NamedWebRemote> for NamedRemoteRef {
    fn from(remote: NamedWebRemote) -> Self {
        Self {
            host: remote.web.authority().to_ascii_lowercase(),
            path: remote.web.path().to_owned(),
            name: remote.name,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ProjectSession {
    pub id: SessionId,
    pub title: String,
    pub cwd: String,
    pub updated_at: u64,
    /// As `session/list` names it: absent for General and while nobody uses
    /// spaces, `null` while nobody decided it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space: Option<Option<SpaceId>>,
}

impl From<SessionLocation> for ProjectSession {
    fn from(location: SessionLocation) -> Self {
        Self {
            id: location.id,
            title: location.title,
            cwd: location.cwd,
            updated_at: location.updated_at,
            space: None,
        }
    }
}

/// Where a saved session works.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct SessionDirectory {
    pub cwd: String,
}

/// A repository to clone. The browser makes up `id`, which a cancel names.
#[derive(Deserialize)]
pub(crate) struct CloneProject {
    pub id: String,
    pub https_url: String,
    #[serde(default)]
    pub ssh_url: Option<String>,
    pub parent: PathBuf,
    /// The folder's name, else the repository's.
    #[serde(default)]
    pub name: Option<String>,
}

/// One clone running: where it goes, and the git it runs, which a cancel
/// kills.
struct CloneRun {
    destination: PathBuf,
    processes: ProcessGroups,
    cancelled: AtomicBool,
}

impl CloneRun {
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.processes.stop_within(Duration::ZERO);
    }
}

/// A clone listed as running until dropped.
struct CloneTicket {
    changing: Arc<Changing>,
    id: String,
    run: Arc<CloneRun>,
}

impl Drop for CloneTicket {
    fn drop(&mut self) {
        self.changing.clones().remove(&self.id);
    }
}

/// The worktree a check-out answers, and whether it was there already.
pub(crate) struct Checkout {
    pub worktree: Worktree,
    pub reused: bool,
}

#[derive(Deserialize)]
pub(crate) struct AddProject {
    pub path: PathBuf,
    /// Makes the folder a git repository first, unless one holds it.
    #[serde(default)]
    pub git: bool,
}

#[derive(Deserialize)]
pub(crate) struct CreateFolder {
    pub path: PathBuf,
}

#[derive(Deserialize)]
pub(crate) struct FoldersQuery {
    path: Option<PathBuf>,
    #[serde(default)]
    hidden: bool,
}

/// A folder's subfolders, as a page walks them to pick a project folder.
#[derive(Debug, Serialize)]
pub(crate) struct Folders {
    pub path: PathBuf,
    /// `None` at the filesystem's root, or where the roots stop.
    pub parent: Option<PathBuf>,
    pub repository: bool,
    pub folders: Vec<Folder>,
    /// Whether more subfolders than [`MAX_FOLDERS`] were left out.
    pub truncated: bool,
    /// The user's home folder, when the roots hold it.
    pub home: Option<PathBuf>,
    /// What a hub may reach, `None` for everything.
    pub roots: Option<Vec<PathBuf>>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Folder {
    pub name: String,
    pub repository: bool,
}

#[derive(Deserialize)]
pub(crate) struct CreateWorktree {
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub base: Option<String>,
    /// `<remote>/<branch>`: the branch starts there, when it does not exist
    /// yet and no base is named, and tracks it.
    #[serde(default)]
    pub upstream: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct CreateFreshWorktree {
    pub source: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub expected_branch: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub base: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct FreshSuggestion {
    branch: String,
}

pub(crate) async fn list(
    State(state): State<Arc<NodeState>>,
) -> Result<Json<Vec<Project>>, ProjectError> {
    run(state, Projects::listing).await.map(Json)
}

pub(crate) async fn add(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Json(request): Json<AddProject>,
) -> Result<(StatusCode, Json<Project>), ProjectError> {
    let git = request.git;
    let add = move |projects: &Projects| projects.add_with(&request.path, git);
    let project = if git {
        let _hold = lifetime.hold(GIT_INIT_TIMEOUT);
        change(state, add).await?
    } else {
        run(state, add).await?
    };
    Ok((StatusCode::CREATED, Json(project)))
}

/// `POST /api/n/<node>/folders`: creates the folder `path` names and the
/// missing folders above it, and lists it.
pub(crate) async fn create_folder(
    State(state): State<Arc<NodeState>>,
    Json(request): Json<CreateFolder>,
) -> Result<(StatusCode, Json<Folders>), ProjectError> {
    let folders = run(state, move |projects| projects.create_folder(&request.path)).await?;
    Ok((StatusCode::CREATED, Json(folders)))
}

/// `GET /api/n/<node>/folders`: the subfolders of `path`, or of where
/// picking a project folder starts.
pub(crate) async fn folders(
    State(state): State<Arc<NodeState>>,
    Query(query): Query<FoldersQuery>,
) -> Result<Json<Folders>, ProjectError> {
    run(state, move |projects| {
        projects.folders(query.path.as_deref(), query.hidden)
    })
    .await
    .map(Json)
}

pub(crate) async fn worktrees(
    State(state): State<Arc<NodeState>>,
    extract::Path(id): extract::Path<String>,
) -> Result<Json<Vec<Worktree>>, ProjectError> {
    run(state, move |projects| projects.worktrees(&id))
        .await
        .map(Json)
}

pub(crate) async fn create(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    extract::Path(id): extract::Path<String>,
    Json(request): Json<CreateWorktree>,
) -> Result<(StatusCode, Json<Worktree>), ProjectError> {
    let _hold = lifetime.hold(WORKTREE_LIFETIME);
    let checkout = change(state, move |projects| {
        projects.check_out(
            &id,
            request.branch.as_deref(),
            request.base.as_deref(),
            request.upstream.as_deref(),
        )
    })
    .await?;
    let status = if checkout.reused {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((status, Json(checkout.worktree)))
}

pub(crate) async fn create_fresh(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    extract::Path(id): extract::Path<String>,
    Json(request): Json<CreateFreshWorktree>,
) -> Result<Response, ProjectError> {
    let _hold = lifetime.hold(WORKTREE_LIFETIME);
    let policy = state.policy.clone();
    let worktree = change(state, move |projects| projects.create_fresh(&id, &request)).await?;
    let mut reply = (StatusCode::CREATED, Json(worktree)).into_response();
    if let Some(policy) = policy {
        reply
            .headers_mut()
            .insert(POLICY_REVISION_HEADER, policy.snapshot().revision.0.into());
    }
    Ok(reply)
}

/// `GET /projects/{id}/worktrees/fresh`: a branch name a fresh worktree of the project may
/// take, as it would generate one.
pub(crate) async fn suggest_fresh(
    State(state): State<Arc<NodeState>>,
    extract::Path(id): extract::Path<String>,
) -> Result<Json<FreshSuggestion>, ProjectError> {
    run(state, move |projects| projects.suggest_fresh(&id))
        .await
        .map(|branch| Json(FreshSuggestion { branch }))
}

/// `POST /projects/clone`: clones a repository into a new folder under
/// `parent` with the machine's own git credentials, then adds it as a
/// project.
pub(crate) async fn clone(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Json(request): Json<CloneProject>,
) -> Result<(StatusCode, Json<Project>), ProjectError> {
    let _hold = lifetime.hold(CLONE_LIFETIME);
    let project = change(state, move |projects| projects.clone_project(request)).await?;
    Ok((StatusCode::CREATED, Json(project)))
}

/// `DELETE /projects/clone/{id}`: stops the clone, which then answers that
/// it was cancelled. An id that names no clone running is no error.
pub(crate) async fn cancel_clone(
    State(state): State<Arc<NodeState>>,
    extract::Path(id): extract::Path<String>,
) -> StatusCode {
    state.projects.changing.cancel_clone(&id);
    StatusCode::NO_CONTENT
}

pub(crate) async fn remove(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    extract::Path(id): extract::Path<String>,
) -> Result<StatusCode, ProjectError> {
    let _hold = lifetime.hold(WORKTREE_LIFETIME);
    change(state, move |projects| projects.remove(&id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/n/<node>/projects/{id}`: removes the project from the
/// listing, as [`Projects::remove_project`] does, then forgets its browser.
pub(crate) async fn remove_project(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    extract::Path(id): extract::Path<String>,
) -> Result<StatusCode, ProjectError> {
    let _hold = lifetime.hold(WORKTREE_LIFETIME);
    let browsers = state.projects.browsers();
    let removed = id.clone();
    change(state, move |projects| projects.remove_project(&removed)).await?;
    browsers.remove(&id).await;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/n/<node>/sessions/{id}`: where a saved session works, which a page asks
/// before it reopens a chat a removal closed. It answers once the removal
/// has moved the session, so up to as long as one takes.
pub(crate) async fn session_directory(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    extract::Path(id): extract::Path<String>,
) -> Result<Json<SessionDirectory>, ProjectError> {
    let _hold = lifetime.hold(WORKTREE_LIFETIME);
    state.projects.session_directory(&id).await.map(Json)
}

/// Git and the session database block, so they run off the runtime's
/// workers.
pub(crate) async fn run<T: Send + 'static>(
    state: Arc<NodeState>,
    work: impl FnOnce(&Projects) -> Result<T, ProjectError> + Send + 'static,
) -> Result<T, ProjectError> {
    spawn_blocking(move || work(&state.projects)).await?
}

/// Runs a worktree change as [`run`] does, counted from before it is
/// queued until it ends, so a stop waits for it even once its request is
/// gone. Refused once a stop began waiting.
async fn change<T: Send + 'static>(
    state: Arc<NodeState>,
    work: impl FnOnce(&Projects) -> Result<T, ProjectError> + Send + 'static,
) -> Result<T, ProjectError> {
    #[cfg(test)]
    state.projects.paused(Step::Admitting, Path::new(""));
    let change = state
        .projects
        .changing
        .start()
        .ok_or(ProjectError::ServerStopping)?;
    run(state, move |projects| {
        #[cfg(test)]
        projects.paused(Step::Queued, Path::new(""));
        let _change = change;
        work(projects)
    })
    .await
}

/// The worktree changes still running, which a stop waits for.
#[derive(Default)]
pub(crate) struct Changing {
    admission: Mutex<Admission>,
    changed: Condvar,
    /// The git the changes run, in process groups of its own.
    processes: ProcessGroups,
    /// The clones running by the id their browser gave them, each in process
    /// groups of its own, so a cancel stops that one only.
    clones: Mutex<HashMap<String, Arc<CloneRun>>>,
}

#[derive(Default)]
struct Admission {
    running: usize,
    /// No change starts once a stop began waiting.
    closed: bool,
    /// A second stop request waits for none.
    cut_short: bool,
}

/// One worktree change, running until dropped.
pub(crate) struct Change(Arc<Changing>);

impl Changing {
    pub(crate) fn start(self: &Arc<Self>) -> Option<Change> {
        let mut admission = self.admission();
        if admission.closed {
            return None;
        }
        admission.running += 1;
        Some(Change(Arc::clone(self)))
    }

    /// Refuses every change from now on.
    pub(crate) fn close(&self) {
        self.admission().closed = true;
        self.changed.notify_all();
    }

    /// Ends every wait for the changes at once.
    pub(crate) fn cut_short(&self) {
        self.admission().cut_short = true;
        self.changed.notify_all();
    }

    /// Waits up to `within` for every change to end, or for the wait to be
    /// cut short; whether they all ended.
    pub(crate) fn ended_within(&self, within: Duration) -> bool {
        let (admission, _) = self
            .changed
            .wait_timeout_while(self.admission(), within, |admission| {
                admission.running > 0 && !admission.cut_short
            })
            .unwrap_or_else(PoisonError::into_inner);
        admission.running == 0
    }

    /// Kills the git the changes still run, and waits up to `within` for it
    /// to end; whether it did.
    pub(crate) fn kill_within(&self, within: Duration) -> bool {
        for run in self.clones().values() {
            run.cancel();
        }
        self.processes.stop_within(within)
    }

    /// Lists a clone into `destination` as running under `id`, unless one
    /// already runs under that id or into that folder.
    fn start_clone(
        self: &Arc<Self>,
        id: &str,
        destination: &Path,
    ) -> Result<CloneTicket, ProjectError> {
        let mut clones = self.clones();
        if clones.contains_key(id) {
            return Err(ProjectError::BadClone(CLONE_RUNNING));
        }
        if clones.values().any(|run| run.destination == destination) {
            return Err(ProjectError::CloningThere(destination.to_owned()));
        }
        let run = Arc::new(CloneRun {
            destination: destination.to_owned(),
            processes: ProcessGroups::default(),
            cancelled: AtomicBool::new(false),
        });
        clones.insert(id.to_owned(), Arc::clone(&run));
        Ok(CloneTicket {
            changing: Arc::clone(self),
            id: id.to_owned(),
            run,
        })
    }

    pub(crate) fn cancel_clone(&self, id: &str) {
        if let Some(run) = self.clones().get(id) {
            run.cancel();
        }
    }

    fn clones(&self) -> MutexGuard<'_, HashMap<String, Arc<CloneRun>>> {
        self.clones.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn processes(&self) -> &ProcessGroups {
        &self.processes
    }

    /// Waits up to `within` for a stop to refuse changes; whether it did.
    #[cfg(test)]
    pub(crate) fn closed_within(&self, within: Duration) -> bool {
        let (admission, _) = self
            .changed
            .wait_timeout_while(self.admission(), within, |admission| !admission.closed)
            .unwrap_or_else(PoisonError::into_inner);
        admission.closed
    }

    fn admission(&self) -> MutexGuard<'_, Admission> {
        self.admission
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Change {
    fn drop(&mut self) {
        self.0.admission().running -= 1;
        self.0.changed.notify_all();
    }
}

#[cfg(test)]
type Pause = Box<dyn Fn(&Path) + Send + Sync>;

/// Where a worktree change runs the pause a test gives it.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// Before git changes anything: before a creation runs git, and once a
    /// removal holds its sessions.
    Changing,
    /// Once git has removed the worktree, before its sessions move out.
    Gone,
    /// Before a change is let in.
    Admitting,
    /// Once a change is let in and queued, before it runs.
    Queued,
    /// Before a project removal leases and archives each of its sessions.
    Archiving,
}

/// A storage step a test makes fail.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failing {
    /// Recording the repository's worktrees before a removal.
    Record,
    /// Moving the sessions out once the worktree is gone.
    Move,
}

/// Where projects come from and where worktrees go.
pub struct Projects {
    pub(crate) intel: Intel,
    storage: StateDir,
    backend: Backend,
    removals: Arc<Removals>,
    /// The server's ACP host, which may have a session open or starting
    /// that the session database holds nothing of yet, and which starts
    /// none in a worktree being removed.
    host: Arc<dyn HostSessions>,
    changing: Arc<Changing>,
    /// The server's terminals, each holding the worktree it started in.
    terminals: Arc<Terminals>,
    browsers: Arc<Browsers>,
    /// Told as the projects, the terminals or the browsers change.
    changes: NodeChanges,
    /// Where git records the checkouts of the repositories listed, watched
    /// from the first listing that has one, `None` once the watch could not
    /// start.
    checkouts: OnceLock<Option<Mutex<DirWatch>>>,
    /// The code host of each checkout the last listing held.
    code_hosts: Mutex<HashMap<PathBuf, ReadCodeHost>>,
    /// The project and the spaces of each bound folder, as last read.
    folder_spaces: Mutex<HashMap<String, (ProjectId, Vec<SpaceId>)>>,
    /// The connection the listings keep to each state database they read.
    databases: Mutex<HashMap<PathBuf, SessionDatabase>>,
    /// What a hub across a link may reach, when a hub's are all it serves.
    roots: Option<Arc<Roots>>,
    /// The folders the TUIs of this machine lend the server while they link
    /// to it, each listed as a project in use.
    lent: Mutex<LentRoots>,
    /// Held while the node's own worktrees are found and admitted, so an
    /// older finding never replaces a newer one.
    admitting: Mutex<()>,
    /// Where terminals run so they outlive the server, when they do.
    #[cfg(unix)]
    terminal_holders: Option<TerminalHolders>,
    caudra_dirs: CaudraDirs,
    /// Runs while a worktree changes, at its step.
    #[cfg(test)]
    pause: Option<(Step, Pause)>,
    #[cfg(test)]
    failing: Option<Failing>,
    /// How long a read of a session's directory waits for a removal moving
    /// it, in place of [`WORKTREE_LIFETIME`].
    #[cfg(test)]
    settle_within: Option<Duration>,
}

/// Where saved sessions work, each read once no removal is moving it, apart
/// from the projects, as a take-over reads it.
#[derive(Clone)]
pub(crate) struct SessionDirectories {
    storage: StateDir,
    host: Arc<dyn HostSessions>,
    removals: Arc<Removals>,
    within: Duration,
}

impl SessionDirectories {
    /// Where `session` works, `None` for no session, read once no removal
    /// is moving it, or the removal still moving it once the wait ran out.
    pub(crate) async fn read(
        &self,
        session: SessionId,
    ) -> Result<Option<String>, Unsettled<ProjectError>> {
        let read = || {
            let storage = self.storage.clone();
            let host = Arc::clone(&self.host);
            async move {
                spawn_blocking(move || {
                    if !host
                        .session_visibility()
                        .snapshot(&storage)?
                        .contains(session)
                    {
                        return Ok(None);
                    }
                    Ok(SessionDatabase::open_state(&storage)?.local_session_cwd(session)?)
                })
                .await?
            }
        };
        self.removals.settled(session, self.within, read).await
    }
}

/// The sessions found for one project root, each with where it counts as
/// working, and its repository.
#[derive(Default)]
struct Found {
    repository: Option<RepositoryKey>,
    sessions: Vec<(ProjectSession, PathBuf)>,
}

/// Where a checkout's branch lives on its code host, and every remote with a
/// code host page.
type CodeHost = (Option<RemoteRef>, Vec<NamedRemoteRef>);

/// When a file was last written, its length, and on Unix its inode, which
/// git's lockfile renames change on every write.
type Written = (Option<SystemTime>, u64, u64);

/// The sessions that added linked worktrees, by repository and root.
type WorktreeOrigins = HashMap<RepositoryKey, HashMap<PathBuf, StoredWorktreeOrigin>>;

/// A checkout's [`CodeHost`], with how its `HEAD` and its repository's
/// `config` stood when it was read.
type ReadCodeHost = ([Option<Written>; 2], CodeHost);

/// The code host of each checkout one listing holds, read again only where
/// the files it is read from were written since the listing before.
struct CodeHosts {
    before: HashMap<PathBuf, ReadCodeHost>,
    read: HashMap<PathBuf, ReadCodeHost>,
}

impl CodeHosts {
    fn after(before: HashMap<PathBuf, ReadCodeHost>) -> Self {
        Self {
            before,
            read: HashMap::new(),
        }
    }

    fn read(&mut self, repository: &RepositoryKey, member: &CheckoutMember) -> CodeHost {
        let stamps = [
            written(&member.git_dir(repository).join(GIT_HEAD)),
            written(&repository.as_path().join(GIT_CONFIG)),
        ];
        let host = match self.before.remove(&member.root) {
            Some((before, host)) if before == stamps => host,
            _ => code_host(&member.root),
        };
        self.read
            .insert(member.root.clone(), (stamps, host.clone()));
        host
    }
}

fn written(path: &Path) -> Option<Written> {
    let metadata = fs::metadata(path).ok()?;
    #[cfg(unix)]
    let inode = metadata.ino();
    #[cfg(not(unix))]
    let inode = 0;
    Some((metadata.modified().ok(), metadata.len(), inode))
}

/// A saved session working in a worktree or a project being removed.
enum Leaving {
    /// Moves to the directory once the worktree is gone.
    Moves(ProjectSession, PathBuf),
    /// Saved in the persistent state, which an ephemeral server only reads,
    /// so it stays where it is.
    Stays(ProjectSession),
    /// Stays where it is, archived once its project is removed.
    Archives(ProjectSession),
}

impl Leaving {
    fn session(&self) -> &ProjectSession {
        match self {
            Self::Moves(session, _) | Self::Stays(session) | Self::Archives(session) => session,
        }
    }
}

/// The leases a removal holds until its sessions have moved, and the
/// sessions it archives, each leased again only while it is archived, so a
/// removal of any size keeps few files open.
struct Holding {
    moves: Vec<LeasedMove>,
    /// Those saved persistently, which stay where they are, held until the
    /// removal ends.
    _stays: Vec<SessionLease>,
    archives: Vec<SessionId>,
}

impl Projects {
    /// Runs the git of `backend`'s worktree changes in process groups of its
    /// own, so a stop finishes them, or kills them when cut short.
    pub fn new(storage: StateDir, backend: Backend, host: Arc<dyn HostSessions>) -> Self {
        let changing = Arc::<Changing>::default();
        let changes = NodeChanges::default();
        Self {
            browsers: Arc::new(Browsers::new(&storage).telling(changes.clone())),
            intel: Intel::default(),
            storage,
            backend: backend.running_apart(changing.processes.clone()),
            removals: Arc::default(),
            host,
            changing,
            terminals: Arc::new(Terminals::new(changes.clone())),
            changes,
            checkouts: OnceLock::new(),
            code_hosts: Mutex::default(),
            folder_spaces: Mutex::default(),
            databases: Mutex::default(),
            roots: None,
            lent: Mutex::default(),
            admitting: Mutex::default(),
            #[cfg(unix)]
            terminal_holders: None,
            caudra_dirs: CaudraDirs::resolve(),
            #[cfg(test)]
            pause: None,
            #[cfg(test)]
            failing: None,
            #[cfg(test)]
            settle_within: None,
        }
    }

    /// The worktree changes still running, which a stop waits for.
    pub(crate) fn changing(&self) -> Arc<Changing> {
        Arc::clone(&self.changing)
    }

    pub(crate) fn terminals(&self) -> Arc<Terminals> {
        Arc::clone(&self.terminals)
    }

    /// Starts terminals in holder processes in `holders`, which outlive the
    /// server, and has the server adopt those a server before left there.
    #[cfg(unix)]
    pub fn holding_terminals(mut self, holders: Option<TerminalHolders>) -> Self {
        self.terminal_holders = holders;
        self.renew_terminals();
        self
    }

    /// Lets go of the terminals before it makes new ones, so their holders'
    /// directory is free for the new ones to lock.
    fn renew_terminals(&mut self) {
        self.terminals = Arc::default();
        self.terminals = Arc::new(self.new_terminals());
    }

    fn new_terminals(&self) -> Terminals {
        let terminals = match &self.roots {
            Some(roots) => Terminals::within(Arc::clone(roots), self.changes.clone()),
            None => Terminals::new(self.changes.clone()),
        };
        #[cfg(unix)]
        let terminals = match &self.terminal_holders {
            Some(holders) => terminals.holding(holders.clone()),
            None => terminals,
        };
        terminals
    }

    pub fn with_code_intel(mut self, config: CodeIntelConfig) -> Self {
        self.intel.config = config;
        self
    }

    /// Runs each project's browser as `[browser]` says: its executable in place of the one
    /// discovery finds, without Chromium's sandbox where it cannot run when it allows that, with
    /// its filter lists and extensions, and rendering WebGL as it says. Keeps the browser the user
    /// downloads under `cache`.
    pub fn browsing(mut self, config: BrowserConfig, cache: PathBuf) -> Self {
        self.browsers = Arc::new(
            Browsers::new(&self.storage)
                .configured(config.executable, cache, config.allow_unsandboxed)
                .filtering(config.filter_lists.unwrap_or_default())
                .extending(config.extensions)
                .identifying(config.user_agent.unwrap_or_default())
                .rendering(config.webgl.unwrap_or_default())
                .telling(self.changes.clone()),
        );
        self
    }

    #[cfg(test)]
    pub(crate) fn with_browsers(mut self, browsers: Browsers) -> Self {
        self.browsers = Arc::new(browsers.telling(self.changes.clone()));
        self
    }

    pub(crate) fn caudra_dirs(&self) -> &CaudraDirs {
        &self.caudra_dirs
    }

    #[cfg(test)]
    pub(crate) fn with_caudra_dirs(mut self, dirs: CaudraDirs) -> Self {
        self.caudra_dirs = dirs;
        self
    }

    pub(crate) fn browsers(&self) -> Arc<Browsers> {
        Arc::clone(&self.browsers)
    }

    /// Where the projects, the terminals and the browsers tell they changed.
    pub(crate) fn changes(&self) -> &NodeChanges {
        &self.changes
    }

    /// Lists, adds and opens terminals in only what lies under `roots`, as
    /// a node that serves its hubs does.
    pub(crate) fn within(mut self, roots: Arc<Roots>) -> Self {
        self.roots = Some(roots);
        self.renew_terminals();
        self
    }

    pub(crate) fn roots(&self) -> Option<&Arc<Roots>> {
        self.roots.as_ref()
    }

    /// Lists `roots` too, in place of what `lender` lent before.
    pub(crate) fn lend_roots(&self, lender: u64, roots: Vec<PathBuf>) {
        self.relend(|lent| lent.lend(lender, roots));
    }

    /// Takes back what `lender` lent.
    pub(crate) fn withdraw_roots(&self, lender: u64) {
        self.relend(|lent| lent.withdraw(lender));
    }

    fn relend(&self, edit: impl FnOnce(&mut LentRoots) -> bool) {
        if edit(&mut self.lent.lock().unwrap_or_else(PoisonError::into_inner)) {
            self.changes.projects();
        }
    }

    /// Lets hubs reach the node's own worktrees, as [`own_checkouts`] finds
    /// them, where a live policy holds the roots, and tells the projects
    /// changed when that changed what hubs reach.
    pub(crate) fn admit_checkouts(&self) -> io::Result<()> {
        let Some(policy) = self.roots.as_deref().and_then(Roots::policy) else {
            return Ok(());
        };
        let _admitting = self
            .admitting
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let checkouts = own_checkouts(&self.backend.checkout_directory()?);
        if policy.set_checkout_roots(checkouts)? {
            self.changes.projects();
        }
        Ok(())
    }

    /// Whether hubs may reach a worktree planned at `path` of the
    /// repository whose main checkout is `main`: one in the node's own
    /// checkout directory, while the policy's roots hold `main`.
    fn would_admit(&self, main: &Path, path: &Path) -> bool {
        self.roots
            .as_deref()
            .and_then(Roots::policy)
            .is_some_and(|policy| policy.in_effect().policy.roots.holds(main))
            && self
                .backend
                .checkout_directory()
                .is_ok_and(|directory| path.starts_with(directory))
    }

    #[cfg(test)]
    pub(crate) fn pausing(self, pause: impl Fn(&Path) + Send + Sync + 'static) -> Self {
        self.pausing_at(Step::Changing, pause)
    }

    #[cfg(test)]
    pub(crate) fn pausing_at(
        mut self,
        step: Step,
        pause: impl Fn(&Path) + Send + Sync + 'static,
    ) -> Self {
        self.pause = Some((step, Box::new(pause)));
        self
    }

    /// Runs the git of worktree changes in `processes`, as a test makes
    /// them.
    #[cfg(all(test, unix))]
    pub(crate) fn running_apart_in(mut self, processes: ProcessGroups) -> Self {
        self.backend = self.backend.running_apart(processes.clone());
        self.changing = Arc::new(Changing {
            processes,
            ..Changing::default()
        });
        self
    }

    #[cfg(all(test, unix))]
    pub(crate) fn settling_within(mut self, within: Duration) -> Self {
        self.settle_within = Some(within);
        self
    }

    /// Calls `waiting` as a read of a session's directory starts to wait
    /// for a removal, and as that wait ends.
    #[cfg(all(test, unix))]
    pub(crate) fn hearing_reads_wait(
        mut self,
        waiting: impl Fn(Wait) + Send + Sync + 'static,
    ) -> Self {
        self.removals = Arc::new(Removals::hearing(waiting));
        self
    }

    #[cfg(test)]
    fn paused(&self, step: Step, path: &Path) {
        if let Some((at, pause)) = &self.pause
            && *at == step
        {
            pause(path);
        }
    }

    /// Where saved sessions work, read as [`Self::session_directory`] reads
    /// it.
    pub(crate) fn directories(&self) -> SessionDirectories {
        SessionDirectories {
            storage: self.storage.clone(),
            host: Arc::clone(&self.host),
            removals: Arc::clone(&self.removals),
            within: self.settle_within(),
        }
    }

    pub(crate) fn removals(&self) -> Arc<Removals> {
        Arc::clone(&self.removals)
    }

    fn settle_within(&self) -> Duration {
        #[cfg(test)]
        if let Some(within) = self.settle_within {
            return within;
        }
        WORKTREE_LIFETIME
    }

    #[cfg(test)]
    pub(crate) fn failing(mut self, step: Failing) -> Self {
        self.failing = Some(step);
        self
    }

    /// [`Self::list`], once the sessions left in worktrees removed since have
    /// moved out, as the next change to their repository would move them:
    /// those the host shows, and those a removal recorded as leaving.
    pub(crate) fn listing(&self) -> Result<Vec<Project>, ProjectError> {
        let visibility = self.host.session_visibility();
        let reconciled = self.read(&self.storage, |database| {
            recorded::reconcile_removed_where(database, &self.storage, |id| visibility.contains(id))
        });
        if let Err(error) = reconciled {
            tracing::warn!(%error, "could not move sessions out of removed worktrees");
        }
        self.list()
    }

    /// Every project, ordered by root. A removed one is left out until a
    /// session the server has open works in it, or one of its saved
    /// sessions is unarchived or saved after the removal.
    pub(crate) fn list(&self) -> Result<Vec<Project>, ProjectError> {
        let (added, removed, tree): (Vec<PathBuf>, Vec<RemovedProject>, _) = self.read(
            &self.storage.for_class(StateClass::Persistent),
            |database| {
                Ok((
                    database
                        .state_get(SCOPE_GLOBAL, ADDED_PROJECTS.name)?
                        .unwrap_or_default(),
                    database
                        .state_get(SCOPE_GLOBAL, REMOVED_PROJECTS.name)?
                        .unwrap_or_default(),
                    database.spaces().tree(),
                ))
            },
        )?;
        let open = self.host.open_sessions().unwrap_or_default();
        let (sessions, archived, outside) = self.read(&self.storage, |database| {
            if let Err(error) = database.ingest_origin_spool(&OriginSpool::new(&self.storage)) {
                tracing::warn!(%error, "could not store the origins waiting in the spool");
            }
            let archived = if removed.is_empty() {
                HashMap::new()
            } else {
                database.arrangements()?
            };
            let unused = tree.is_ok_and(|tree| !tree.is_used());
            let outside = if unused {
                HashMap::new()
            } else {
                database.sessions_outside_general()?
            };
            Ok((database.local_session_locations()?, archived, outside))
        })?;
        let visible = self.host.session_visibility().snapshot(&self.storage)?;
        let mut found: BTreeMap<PathBuf, Found> = BTreeMap::new();
        for (root, repository) in added.iter().filter_map(|root| locate(root)) {
            found.entry(root).or_default().repository = repository;
        }
        let mut in_use = HashSet::new();
        let lent: Vec<PathBuf> = self
            .lent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .paths()
            .cloned()
            .collect();
        let opened = open
            .iter()
            .filter(|session| visible.contains(session.id))
            .filter_map(|session| session.cwd.as_deref())
            .chain(lent.iter().map(PathBuf::as_path));
        for (root, repository) in opened.filter_map(locate) {
            found.entry(root.clone()).or_default().repository = repository;
            in_use.insert(root);
        }
        let mut located: HashMap<String, Option<(PathBuf, Option<RepositoryKey>, PathBuf)>> =
            HashMap::new();
        for session in sessions
            .into_iter()
            .filter(|session| visible.contains(session.id))
        {
            let place = located.entry(session.cwd.clone()).or_insert_with(|| {
                let cwd = Path::new(&session.cwd);
                locate(cwd).map(|(root, repository)| (root, repository, judged(cwd)))
            });
            if let Some((root, repository, working)) = place.clone() {
                let project = found.entry(root).or_default();
                project.repository = repository;
                let session = ProjectSession {
                    space: outside.get(&session.id).copied(),
                    ..session.into()
                };
                project.sessions.push((session, working));
            }
        }
        for gone in &removed {
            let used_since = |session: &ProjectSession| {
                session.updated_at > gone.removed_at
                    || archived
                        .get(&session.id)
                        .is_none_or(|arrangement| arrangement.archived_at.is_none())
            };
            let used = in_use.contains(&gone.root)
                || found.get(&gone.root).is_some_and(|project| {
                    project
                        .sessions
                        .iter()
                        .any(|(session, _)| used_since(session))
                });
            if !used {
                found.remove(&gone.root);
            }
        }
        self.watch_checkouts(found.values().filter_map(|found| found.repository.as_ref()));
        let origins = self.worktree_origins(&found, &visible);
        let mut spaces = self.project_spaces(found.keys());
        let mut hosts = CodeHosts::after(mem::take(&mut *self.code_hosts()));
        let listed: Vec<Project> = found
            .into_iter()
            .map(|(root, found)| {
                let (project_id, spaces) = spaces.remove(&root).unzip();
                Project {
                    spaces: spaces.unwrap_or_default(),
                    project_id,
                    ..project(root, found, &mut hosts, &origins)
                }
            })
            .collect();
        *self.code_hosts() = hosts.read;
        Ok(match &self.roots {
            Some(roots) => listed
                .into_iter()
                .filter_map(|listed| reachable(roots, listed))
                .collect(),
            None => listed,
        })
    }

    /// The sessions the session list shows that added linked worktrees of
    /// the repositories in `found`, by repository and root. A failed read
    /// only costs the origins.
    fn worktree_origins(
        &self,
        found: &BTreeMap<PathBuf, Found>,
        visible: &SessionVisibility,
    ) -> WorktreeOrigins {
        let repositories: HashSet<&RepositoryKey> = found
            .values()
            .filter_map(|found| found.repository.as_ref())
            .collect();
        let read = self.read(&self.storage, |database| {
            repositories
                .into_iter()
                .map(|repository| {
                    let origins = database
                        .worktree_origins(repository.as_path())?
                        .into_iter()
                        .filter(|(_, origin)| visible.contains(origin.session))
                        .collect();
                    Ok((repository.clone(), origins))
                })
                .collect()
        });
        read.unwrap_or_else(|error| {
            tracing::warn!(%error, "could not read which sessions added worktrees");
            HashMap::new()
        })
    }

    /// The project each of `roots` is bound to and its spaces, none while there
    /// is only General. A read that fails leaves them as last read.
    fn project_spaces<'a>(
        &self,
        roots: impl Iterator<Item = &'a PathBuf>,
    ) -> HashMap<PathBuf, (ProjectId, Vec<SpaceId>)> {
        let storage = self.storage.for_class(StateClass::Persistent);
        let read = self
            .read(&storage, |database| Ok(folder_spaces(database)))
            .map_err(ProjectRegistryError::from)
            .flatten();
        let mut known = self
            .folder_spaces
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match read {
            Ok(read) => *known = read,
            Err(error) => {
                tracing::warn!(%error, "could not read which spaces the projects are in");
            }
        }
        if known.is_empty() {
            return HashMap::new();
        }
        let folders = known.clone();
        drop(known);
        roots
            .filter_map(|root| {
                let spaces = folders
                    .get(&*root.to_string_lossy())
                    .or_else(|| folders.get(&binding_location(root).0))?;
                Some((root.clone(), spaces.clone()))
            })
            .collect()
    }

    /// Watches where git records the checkouts of `repositories`, and only
    /// there, so a worktree added, removed or switched outside the server
    /// tells the projects changed, as the server's own changes do. A watch
    /// placed afresh missed what git wrote before it, so it tells them
    /// changed too, and the next listing reads them again. The origin spool
    /// is watched beside them, since a session's hook credits a worktree
    /// after git has recorded it.
    fn watch_checkouts<'a>(&self, repositories: impl Iterator<Item = &'a RepositoryKey>) {
        let mut dirs: HashSet<PathBuf> = repositories.flat_map(checkout::record_dirs).collect();
        if !dirs.is_empty() {
            dirs.insert(OriginSpool::new(&self.storage).pending());
        }
        if dirs.is_empty() && self.checkouts.get().is_none() {
            return;
        }
        let Some(watch) = self.checkouts.get_or_init(|| self.watch()) else {
            return;
        };
        if watch
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .sync(&dirs)
        {
            self.changes.projects();
        }
    }

    /// `read` through the connection the listings keep to the database of
    /// `dir`, opened once rather than for every listing, and opened afresh
    /// after a read through it failed.
    fn read<T>(
        &self,
        dir: &StateDir,
        read: impl FnOnce(&SessionDatabase) -> Result<T, SessionError>,
    ) -> Result<T, SessionError> {
        let mut databases = self
            .databases
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let database = match databases.entry(dir.path().to_path_buf()) {
            Entry::Occupied(open) => open.into_mut(),
            Entry::Vacant(closed) => closed.insert(SessionDatabase::open_state(dir)?),
        };
        let read = read(database);
        if read.is_err() {
            databases.remove(dir.path());
        }
        read
    }

    fn code_hosts(&self) -> MutexGuard<'_, HashMap<PathBuf, ReadCodeHost>> {
        self.code_hosts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn watch(&self) -> Option<Mutex<DirWatch>> {
        let changes = self.changes.clone();
        let spool = OriginSpool::new(&self.storage);
        let watch = DirWatch::start(move |heard| {
            let relist = match heard {
                Heard::Changed(path) => {
                    checkout::records_change(path) || spool.worktree_arrived(path)
                }
                Heard::Lost => true,
            };
            if relist {
                changes.projects();
            }
        });
        if watch.is_none() {
            tracing::warn!(
                state_dir = %self.storage.path().display(),
                "could not watch git's records of checkouts, so worktrees changed outside the server show late"
            );
        }
        watch.map(Mutex::new)
    }

    /// Adds the project `path` is in, its main checkout when it is a
    /// checkout of a repository, and keeps it listed from now on.
    pub(crate) fn add(&self, path: &Path) -> Result<Project, ProjectError> {
        self.add_with(path, false)
    }

    /// [`Self::add`], which with `git` first makes the folder a git
    /// repository when none holds it.
    pub(crate) fn add_with(&self, path: &Path, git: bool) -> Result<Project, ProjectError> {
        let directory = absolute_directory(&expand_home(path, home().as_deref()))?;
        let (root, repository) =
            locate(&directory).map_or((directory, false), |(root, found)| (root, found.is_some()));
        if !self.within_roots(&root) {
            return Err(ProjectError::OutsideRoots(root));
        }
        if git && !repository {
            init_repository(&root, self.changing.processes())
                .map_err(|said| ProjectError::GitInit(root.clone(), said))?;
        }
        let mut store = StateStore::open(&self.storage, ADDED_PROJECTS.class)?;
        store.update(SCOPE_GLOBAL, ADDED_PROJECTS, |roots: &mut Vec<PathBuf>| {
            if !roots.contains(&root) {
                roots.push(root.clone());
            }
        })?;
        store.update(
            SCOPE_GLOBAL,
            REMOVED_PROJECTS,
            |removed: &mut Vec<RemovedProject>| removed.retain(|gone| gone.root != root),
        )?;
        self.changes.projects();
        let id = path_id(&root);
        self.project(&id)
    }

    /// Adds the project `folder` is in while no project is listed and none
    /// was ever removed, so the folder a first `caudra serve` starts in is
    /// listed without a step. Never the home folder or the file system root,
    /// where a service starts. The root it added, if any.
    pub fn adopt_first(&self, folder: &Path) -> Option<PathBuf> {
        self.adopt_first_within(folder, home())
            .inspect_err(|error| {
                tracing::warn!(
                    folder = %folder.display(),
                    %error,
                    "could not add the folder the server started in as a project"
                );
            })
            .ok()
            .flatten()
    }

    fn adopt_first_within(
        &self,
        folder: &Path,
        home: Option<PathBuf>,
    ) -> Result<Option<PathBuf>, ProjectError> {
        let directory = absolute_directory(folder)?;
        let root = locate(&directory).map_or(directory, |(root, _)| root);
        let home = home.and_then(|home| home.canonicalize().ok());
        if root.parent().is_none()
            || home.as_ref() == Some(&root)
            || !self.within_roots(&root)
            || !self.untouched()?
        {
            return Ok(None);
        }
        self.add(&root).map(|project| Some(project.root))
    }

    /// Whether no project is listed and none was ever removed.
    fn untouched(&self) -> Result<bool, ProjectError> {
        let removed: Vec<RemovedProject> = self.read(
            &self.storage.for_class(StateClass::Persistent),
            |database| {
                Ok(database
                    .state_get(SCOPE_GLOBAL, REMOVED_PROJECTS.name)?
                    .unwrap_or_default())
            },
        )?;
        Ok(removed.is_empty() && self.list()?.is_empty())
    }

    /// The subfolders of `path`, a leading `~` read as the home folder, its
    /// dot folders only when `hidden`. With no `path`, those of the home
    /// folder, or of the first root when the roots leave home out.
    pub(crate) fn folders(
        &self,
        path: Option<&Path>,
        hidden: bool,
    ) -> Result<Folders, ProjectError> {
        self.folders_within(path, hidden, home(), MAX_FOLDERS)
    }

    /// Creates the folder `path` names, a leading `~` read as the home
    /// folder, with the folders missing above it, and lists it.
    pub(crate) fn create_folder(&self, path: &Path) -> Result<Folders, ProjectError> {
        let home = home();
        let path = expand_home(path, home.as_deref());
        let (existing, missing) = missing_below(&path, |path| self.within_roots(path))?;
        if missing.is_empty() {
            return Err(ProjectError::FolderExists(path));
        }
        let created = existing.join(missing.iter().collect::<PathBuf>());
        fs::create_dir_all(&created).map_err(|source| ProjectError::Uncreatable {
            path: created.clone(),
            source,
        })?;
        self.folders_within(Some(&created), false, home, MAX_FOLDERS)
    }

    /// Whether the roots, when they restrict anything, hold `path`.
    fn within_roots(&self, path: &Path) -> bool {
        self.roots.as_deref().is_none_or(|roots| roots.holds(path))
    }

    /// [`Self::folders`] with `home` as the home folder, naming at most
    /// `most` subfolders.
    fn folders_within(
        &self,
        path: Option<&Path>,
        hidden: bool,
        home: Option<PathBuf>,
        most: usize,
    ) -> Result<Folders, ProjectError> {
        let roots = self.roots.as_deref();
        let held = |path: &Path| self.within_roots(path);
        let typed = path.map(|path| expand_home(path, home.as_deref()));
        let home = home
            .and_then(|home| home.canonicalize().ok())
            .filter(|home| held(home));
        let root_paths = roots.map(|roots| roots.paths().into_owned());
        let start = match typed {
            Some(path) => path,
            None => home
                .clone()
                .or_else(|| root_paths.as_ref()?.first().cloned())
                .ok_or(ProjectError::NoStart)?,
        };
        let directory = match absolute_directory(&start) {
            Err(ProjectError::NotADirectory { source, .. })
                if source.kind() == io::ErrorKind::NotFound =>
            {
                missing_below(&start, held)?;
                return Err(ProjectError::Missing(start));
            }
            directory => directory?,
        };
        if !held(&directory) {
            return Err(ProjectError::OutsideRoots(directory));
        }
        let entries = fs::read_dir(&directory).map_err(|source| ProjectError::Unreadable {
            path: directory.clone(),
            source,
        })?;
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let shown = hidden || !name.starts_with(HIDDEN_PREFIX);
                (shown && fs::metadata(entry.path()).is_ok_and(|metadata| metadata.is_dir()))
                    .then_some(name)
            })
            .collect();
        names.sort_by(|left, right| {
            left.chars()
                .flat_map(char::to_lowercase)
                .cmp(right.chars().flat_map(char::to_lowercase))
                .then_with(|| left.cmp(right))
        });
        let truncated = names.len() > most;
        names.truncate(most);
        let folders = names
            .into_iter()
            .map(|name| Folder {
                repository: repository_at(&directory.join(&name)),
                name,
            })
            .collect();
        Ok(Folders {
            parent: directory
                .parent()
                .filter(|parent| held(parent))
                .map(Path::to_path_buf),
            repository: repository_at(&directory),
            path: directory,
            folders,
            truncated,
            home,
            roots: root_paths,
        })
    }

    pub(crate) fn worktrees(&self, project_id: &str) -> Result<Vec<Worktree>, ProjectError> {
        let project = self.project(project_id)?;
        project
            .worktrees
            .ok_or(ProjectError::NotARepository(project.root))
    }

    #[cfg(test)]
    pub(crate) fn create(
        &self,
        project_id: &str,
        branch: Option<&str>,
        base: Option<&str>,
    ) -> Result<Worktree, ProjectError> {
        self.check_out(project_id, branch, base, None)
            .map(|checkout| checkout.worktree)
    }

    /// Creates a worktree of the project's repository on `branch`, named for
    /// it when `None`, starting at `base`, `HEAD` when `None`, the branch
    /// tracking `upstream` when there is one, then moves the sessions left in
    /// its removed worktrees back out. A branch a linked worktree has checked out already answers that
    /// worktree, fast-forwarded to `upstream` where it can be. A branch the
    /// main checkout has is refused. A branch that existed keeps what it tracks,
    /// so `upstream` must be that already.
    pub(crate) fn check_out(
        &self,
        project_id: &str,
        branch: Option<&str>,
        base: Option<&str>,
        upstream: Option<&str>,
    ) -> Result<Checkout, ProjectError> {
        let project = self.project(project_id)?;
        let Some(repository) = project.repository else {
            return Err(ProjectError::NotARepository(project.root));
        };
        let branch = branch.filter(|branch| !branch.is_empty());
        let git = self.backend.git_in(&project.root);
        let tracked = upstream
            .map(|upstream| {
                if upstream.starts_with('-') {
                    return Err(ProjectError::OptionLikeUpstream);
                }
                let reference = format!("{REMOTE_REFS}{upstream}");
                git.commit(&reference)
                    .map_err(|error| ProjectError::from(WorktreeError::Git(error)))?;
                Ok(reference)
            })
            .transpose()?;
        let existing = branch.and_then(|branch| {
            project
                .worktrees
                .iter()
                .flatten()
                .find(|worktree| worktree.branch.as_deref() == Some(branch))
        });
        if let Some(existing) = existing
            && existing.main
        {
            return Err(ProjectError::CheckedOutInMain(
                branch.unwrap_or_default().to_owned(),
            ));
        }
        let existed = match (branch, &tracked) {
            (Some(branch), Some(_)) if existing.is_none() => git.has_branch(branch)?,
            _ => existing.is_some(),
        };
        if let (Some(branch), Some(tracked)) = (branch, &tracked)
            && existed
        {
            let current = git.upstream_of(branch)?;
            if current.as_ref() != Some(tracked) {
                return Err(ProjectError::TracksAnother {
                    branch: branch.to_owned(),
                    current: current
                        .map_or_else(|| NO_UPSTREAM.to_owned(), |current| short_ref(&current)),
                    requested: short_ref(tracked),
                });
            }
        }
        if let Some(existing) = existing {
            if let Some(tracked) = &tracked {
                self.fast_forward(&existing.root, tracked);
            }
            return Ok(Checkout {
                worktree: existing.clone(),
                reused: true,
            });
        }
        #[cfg(test)]
        self.paused(Step::Changing, &project.root);
        let created = worktree::create(
            &self.backend,
            &NewWorktree {
                source: &project.root,
                main_root: &project.root,
                branch,
                base: base.or(tracked.as_deref()).unwrap_or(DEFAULT_BASE),
                carry: false,
            },
        )?;
        if let Some(tracked) = &tracked {
            let tracks = existed
                || self
                    .backend
                    .git_in(&created.root)
                    .set_upstream(tracked)
                    .inspect_err(|error| {
                        tracing::warn!(%error, root = %created.root.display(), "the worktree tracks nothing");
                    })
                    .is_ok();
            if tracks {
                self.fast_forward(&created.root, tracked);
            }
        }
        Ok(Checkout {
            worktree: self.added(&repository, created)?,
            reused: false,
        })
    }

    pub(crate) fn create_fresh(
        &self,
        project_id: &str,
        request: &CreateFreshWorktree,
    ) -> Result<Worktree, ProjectError> {
        let project = self.project(project_id)?;
        let Some(repository) = &project.repository else {
            return Err(ProjectError::NotARepository(project.root));
        };
        let unknown = || ProjectError::UnknownWorktree(request.source.clone());
        let source = project
            .worktrees
            .iter()
            .flatten()
            .find(|worktree| worktree.id == request.source)
            .ok_or_else(unknown)?;
        #[cfg(test)]
        self.paused(Step::Changing, &source.root);
        let found = checkout::discover(&source.root)
            .filter(|found| {
                found.repository == *repository
                    && source
                        .root
                        .canonicalize()
                        .is_ok_and(|root| root == found.root)
            })
            .ok_or_else(unknown)?;
        if found.branch != request.expected_branch {
            return Err(ProjectError::SourceMoved {
                root: source.root.clone(),
                expected: request.expected_branch.clone(),
                current: found.branch,
            });
        }
        let branch = request
            .branch
            .as_deref()
            .filter(|branch| !branch.is_empty());
        let base = request.base.as_deref().filter(|base| !base.is_empty());
        let fresh = FreshWorktree::plan(
            &self.backend,
            &source.root,
            &project.root,
            branch,
            base.unwrap_or(DEFAULT_BASE),
        )
        .map_err(|error| match error {
            WorktreeError::Git(GitError::NotACommit(_)) if base.is_none() => {
                ProjectError::NoCommitYet(source.root.clone())
            }
            error => error.into(),
        })?;
        if !self.would_hold(&fresh.path) && !self.would_admit(&found.main_root, &fresh.path) {
            return Err(ProjectError::OutsideRoots(fresh.path));
        }
        let created = fresh.create(&self.backend)?;
        if let Err(error) = self.admit_checkouts() {
            tracing::warn!(%error, root = %created.root.display(), "hubs may not reach the new worktree");
        }
        self.added(repository, created)
    }

    pub(crate) fn suggest_fresh(&self, project_id: &str) -> Result<String, ProjectError> {
        let project = self.project(project_id)?;
        if project.repository.is_none() {
            return Err(ProjectError::NotARepository(project.root));
        }
        Ok(FreshWorktree::suggest(&self.backend, &project.root)?)
    }

    fn would_hold(&self, path: &Path) -> bool {
        path.ancestors()
            .find(|ancestor| ancestor.symlink_metadata().is_ok())
            .is_some_and(|nearest| self.within_roots(nearest))
    }

    fn added(
        &self,
        repository: &RepositoryKey,
        created: Created,
    ) -> Result<Worktree, ProjectError> {
        self.changes.projects();
        let visible = self.host.session_visibility().snapshot(&self.storage)?;
        if let Err(error) = recorded::reconcile_repository_where(&self.storage, repository, |id| {
            visible.contains(id)
        }) {
            tracing::warn!(%error, root = %created.root.display(), "could not record worktrees");
        }
        let (remote, remotes) = code_host(&created.root);
        Ok(Worktree {
            id: path_id(&created.root),
            remote,
            remotes,
            root: created.root,
            branch: created.branch,
            main: false,
            sessions: Vec::new(),
            origin: None,
        })
    }

    /// Fast-forwards the worktree at `root` to `target`, the upstream its
    /// branch tracks. A branch that moved past it or a change in the way
    /// leaves it where it is: the worktree opens all the same.
    fn fast_forward(&self, root: &Path, target: &str) {
        if let Err(error) = self.backend.git_in(root).fast_forward(target) {
            tracing::warn!(%error, root = %root.display(), target, "the worktree stays where it is");
        }
    }

    /// Clones `request`'s repository into a new folder and adds it, trying
    /// SSH first when the node's projects use it, then HTTPS. What a failed
    /// or cancelled attempt left goes, as long as the folder holds nothing
    /// else.
    pub(crate) fn clone_project(&self, request: CloneProject) -> Result<Project, ProjectError> {
        if !(1..=MAX_CLONE_ID).contains(&request.id.len())
            || !request
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(ProjectError::BadClone(CLONE_ID));
        }
        if !ops::is_https_url(&request.https_url)
            || request
                .ssh_url
                .as_deref()
                .is_some_and(|url| !ops::is_ssh_url(url))
        {
            return Err(ProjectError::BadClone(ops::INVALID_URL));
        }
        let destination = self.clone_destination(&request)?;
        let ticket = self.changing.start_clone(&request.id, &destination)?;
        let existed = claim(&destination)?;
        let urls = match request.ssh_url {
            Some(ssh) if self.prefers_ssh() => vec![ssh, request.https_url],
            _ => vec![request.https_url],
        };
        let mut failures = Vec::new();
        for url in urls {
            match clone_into(&url, &destination, &ticket.run.processes) {
                Ok(()) => return self.add(&destination),
                Err(said) => {
                    empty_partial(&destination);
                    if ticket.run.cancelled.load(Ordering::SeqCst) {
                        release(&destination, existed);
                        return Err(ProjectError::CloneCancelled);
                    }
                    failures.push(format!("{url}: {said}"));
                }
            }
        }
        release(&destination, existed);
        Err(ProjectError::CloneFailed(failures.join("\n\n")))
    }

    /// The folder a clone goes to, one folder below a directory this
    /// machine lets a hub reach.
    fn clone_destination(&self, request: &CloneProject) -> Result<PathBuf, ProjectError> {
        if request.parent.as_os_str().is_empty() {
            return Err(ProjectError::ChooseDestination);
        }
        if !request.parent.is_absolute() {
            return Err(ProjectError::Relative(request.parent.clone()));
        }
        let parent = request
            .parent
            .canonicalize()
            .ok()
            .filter(|parent| parent.is_dir())
            .ok_or_else(|| ProjectError::DestinationNotDirectory(request.parent.clone()))?;
        if self
            .roots
            .as_ref()
            .is_some_and(|roots| !roots.holds(&parent))
        {
            return Err(ProjectError::OutsideRoots(parent));
        }
        let name = match request.name.as_deref().map(str::trim) {
            Some(name) if !name.is_empty() => name.to_owned(),
            _ => repository_name(&request.https_url),
        };
        if !folder_name(&name) {
            return Err(ProjectError::BadFolderName);
        }
        let destination = parent.join(name);
        if destination.parent() != Some(parent.as_path()) {
            return Err(ProjectError::BadFolderName);
        }
        Ok(destination)
    }

    /// Whether the node's projects reach their code hosts over SSH, so a new
    /// remote tries SSH first.
    pub(crate) fn prefers_ssh(&self) -> bool {
        let projects = match self.list() {
            Ok(projects) => projects,
            Err(error) => {
                tracing::warn!(%error, "could not list the projects to pick SSH or HTTPS");
                return false;
            }
        };
        projects
            .iter()
            .filter(|project| project.worktrees.is_some())
            .any(|project| {
                Repo::discover(&project.root).is_ok_and(|repo| repo.uses_ssh().unwrap_or(false))
            })
    }

    /// Removes a linked worktree, keeping its branch, and moves its sessions
    /// to the same directory in the main checkout, or the main checkout
    /// itself; a bare repository's go to the repository's own directory.
    /// The host's idle sessions there leave it first, each through the
    /// runtime that owns it, a terminal's tab closing. Refused while one of them
    /// is busy or open elsewhere, or a terminal of the server's started in
    /// it, so no running session or shell loses its directory, while it has
    /// uncommitted changes, checked before any closes and again once they
    /// are leased, or while the server is stopping, and then nothing else
    /// has changed. Its sessions stay leased until they have moved, and
    /// neither the host nor the terminals start one in it meanwhile; a
    /// session another process started there moves too once the worktree is
    /// gone and it is closed.
    /// The sessions found are recorded before git deletes anything, so the
    /// next listing moves any that could not move now, and are forgotten when
    /// git leaves the worktree in place.
    pub(crate) fn remove(&self, worktree_id: &str) -> Result<(), ProjectError> {
        let (project, worktree) = self.worktree(worktree_id)?;
        if worktree.main {
            return Err(ProjectError::MainCheckout(worktree.root));
        }
        let Some(repository) = project.repository else {
            return Err(ProjectError::NotARepository(project.root));
        };
        let name = label(worktree.branch.as_deref(), &worktree.root);
        let removing = self
            .removals
            .claim(&worktree.root)
            .ok_or_else(|| ProjectError::BeingRemoved(name.clone()))?;
        unchanged(&self.backend, &worktree.root, worktree_id, &name)?;
        let claims = [(
            worktree.root.clone(),
            self.host
                .claim(&worktree.root)
                .ok_or(ProjectError::ServerStopping)?,
        )];
        let _terminals =
            self.terminals
                .claim(&worktree.root)
                .map_err(|unclaimed| match unclaimed {
                    Unclaimed::Open(terminals) => ProjectError::TerminalsOpen {
                        name: name.clone(),
                        terminals,
                    },
                    Unclaimed::Stopping => ProjectError::ServerStopping,
                })?;
        let bare = project.root == repository.as_path();
        let leaving = self.leaving(&worktree.root, &project.root, bare)?;
        let visible = self.host.session_visibility().snapshot(&self.storage)?;
        if leaving
            .iter()
            .any(|leaving| !visible.contains(leaving.session().id))
        {
            return Err(ProjectError::UnknownWorktree(worktree_id.to_owned()));
        }
        let destination = (!bare).then_some(project.root.as_path());
        let holding = self.hold(Subject::Worktree, &name, &claims, &[], destination, leaving)?;
        removing.moving(holding.moves.iter().map(|moving| moving.lease.id()));
        #[cfg(test)]
        self.paused(Step::Changing, &worktree.root);
        unchanged(&self.backend, &worktree.root, worktree_id, &name)?;
        let unrecorded = |source| ProjectError::Unrecorded {
            name: name.clone(),
            source: Box::new(source),
        };
        #[cfg(test)]
        self.fail(Failing::Record).map_err(unrecorded)?;
        let remembered =
            recorded::remember(&self.storage, &repository, &worktree.root, &holding.moves)
                .map_err(unrecorded)?;
        let request = RemoveRequest {
            root: worktree.root,
            main_root: project.root,
            branch: worktree.branch,
            changes: Changes::None,
        };
        let removed = Removal::prepare(&self.backend, &request)
            .and_then(|(removal, _)| removal.run(&self.backend));
        self.changes.projects();
        if removed.is_ok() {
            code_intel_hub().forget(&request.root);
        }
        if let Err(error) = removed {
            if request.root.is_dir()
                && let Err(forgetting) =
                    recorded::forget_leaving(&self.storage, &request.root, &remembered)
            {
                tracing::warn!(
                    %error,
                    %forgetting,
                    worktree = %request.root.display(),
                    "could not forget the sessions a failed removal recorded as leaving"
                );
            }
            return Err(error.into());
        }
        let unmoved = |source| ProjectError::Unmoved {
            name: name.clone(),
            source: Box::new(source),
        };
        #[cfg(test)]
        self.paused(Step::Gone, &request.root);
        #[cfg(test)]
        self.fail(Failing::Move).map_err(unmoved)?;
        recorded::move_leased(&self.storage, &holding.moves).map_err(unmoved)?;
        drop(holding);
        recorded::reconcile_repository(&self.storage, &repository).map_err(unmoved)?;
        Ok(())
    }

    /// Leaves project `id`, its worktrees with it, out of the listing until
    /// it is used again, as [`Self::list`] says, changing nothing on disk:
    /// the host's idle sessions in it close, its saved sessions are
    /// archived, and the server's terminals in it close. The places of the
    /// other projects inside it stay as they are. Refused as a worktree
    /// removal is while one of its sessions is busy or open in another
    /// Caudra, or while a terminal is still starting in it, and then nothing
    /// is archived or left out. Each session is leased only while it is
    /// archived, and one another Caudra opened meanwhile stays unarchived,
    /// which keeps the project listed.
    pub(crate) fn remove_project(&self, id: &str) -> Result<(), ProjectError> {
        let mut listed = self.list()?;
        let at = listed
            .iter()
            .position(|project| project.id == id)
            .ok_or_else(|| ProjectError::UnknownProject(id.to_owned()))?;
        let project = listed.swap_remove(at);
        let roots = outermost(&project);
        let nested = nested(&listed, &roots);
        let except: Vec<&Path> = nested.iter().map(PathBuf::as_path).collect();
        let _removing = roots
            .iter()
            .map(|root| {
                self.removals
                    .claim(root)
                    .ok_or_else(|| ProjectError::ProjectBeingRemoved(project.name.clone()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let claims = roots
            .iter()
            .map(|root| {
                let claim = self
                    .host
                    .claim(root)
                    .ok_or(ProjectError::StoppingKeptProject)?;
                Ok((root.clone(), claim))
            })
            .collect::<Result<Vec<_>, ProjectError>>()?;
        let leaving = self.archiving(&project, &roots, &except)?;
        let holding = self
            .hold(
                Subject::Project,
                &project.name,
                &claims,
                &except,
                None,
                leaving,
            )
            .map_err(|error| match error {
                ProjectError::ServerStopping => ProjectError::StoppingKeptProject,
                error => error,
            })?;
        let inside: Vec<&Path> = roots.iter().map(PathBuf::as_path).collect();
        let terminals = self
            .terminals
            .close_inside(&inside, &except)
            .map_err(|_| ProjectError::TerminalStarting(project.name.clone()))?;
        let database = SessionDatabase::open_state(&self.storage)?;
        let mut opened_since = 0;
        for &session in &holding.archives {
            #[cfg(test)]
            self.paused(Step::Archiving, &project.root);
            let _lease = match SessionLease::acquire(&self.storage, session) {
                Ok(lease) => lease,
                Err(SessionError::SessionInUse { .. }) => {
                    tracing::warn!(
                        project = %project.root.display(),
                        %session,
                        "a session opened while its project was removed stays unarchived"
                    );
                    opened_since += 1;
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            match database.set_archived(session, true) {
                Ok(()) | Err(SessionError::Storage(StorageError::NotFound(_))) => {}
                Err(error) => return Err(error.into()),
            }
        }
        let mut store = StateStore::open(&self.storage, REMOVED_PROJECTS.class)?;
        store.update(SCOPE_GLOBAL, ADDED_PROJECTS, |added: &mut Vec<PathBuf>| {
            added.retain(|root| *root != project.root);
        })?;
        let removed_at = now_epoch();
        store.update(
            SCOPE_GLOBAL,
            REMOVED_PROJECTS,
            |removed: &mut Vec<RemovedProject>| {
                removed.retain(|gone| gone.root != project.root);
                removed.push(RemovedProject {
                    root: project.root.clone(),
                    removed_at,
                });
            },
        )?;
        self.changes.projects();
        tracing::info!(
            project = %project.root.display(),
            archived = holding.archives.len() - opened_since,
            opened_since,
            terminals,
            "removed a project"
        );
        Ok(())
    }

    /// Every visible saved session `project` groups, and every other one
    /// working below `roots`, which the listing leaves out once its
    /// directory is gone, each archived once the project is removed. Of the
    /// others, none below `except`, where the projects inside it are.
    fn archiving(
        &self,
        project: &Project,
        roots: &[PathBuf],
        except: &[&Path],
    ) -> Result<Vec<Leaving>, ProjectError> {
        let listed: HashSet<SessionId> = project
            .sessions
            .iter()
            .chain(
                project
                    .worktrees
                    .iter()
                    .flatten()
                    .flat_map(|worktree| &worktree.sessions),
            )
            .map(|session| session.id)
            .collect();
        let resolved: Vec<PathBuf> = roots.iter().map(|root| judged(root)).collect();
        let below: Vec<&Path> = roots
            .iter()
            .chain(&resolved)
            .map(PathBuf::as_path)
            .collect();
        let visible = self.host.session_visibility().snapshot(&self.storage)?;
        Ok(SessionDatabase::open_state(&self.storage)?
            .local_session_locations()?
            .into_iter()
            .filter(|session| visible.contains(session.id))
            .filter(|session| {
                let working = Working::new(Path::new(&session.cwd));
                listed.contains(&session.id)
                    || working.below(&below).is_some() && working.below(except).is_none()
            })
            .map(|session| Leaving::Archives(session.into()))
            .collect())
    }

    #[cfg(test)]
    fn fail(&self, step: Failing) -> Result<(), SessionError> {
        if self.failing == Some(step) {
            Err(StorageError::Io(io::Error::other(INJECTED_FAILURE)).into())
        } else {
            Ok(())
        }
    }

    pub(crate) fn storage(&self) -> &StateDir {
        &self.storage
    }

    /// Every session a project's own row groups: those in each of its
    /// checkouts, below them too, and those in none of them.
    pub(crate) fn project_sessions(&self, id: &str) -> Result<Vec<ProjectSession>, ProjectError> {
        let project = self.project(id)?;
        let checkouts = project
            .worktrees
            .into_iter()
            .flatten()
            .flat_map(|worktree| worktree.sessions);
        Ok(project.sessions.into_iter().chain(checkouts).collect())
    }

    /// Every session a linked worktree's row groups, below its root too.
    pub(crate) fn worktree_sessions(&self, id: &str) -> Result<Vec<ProjectSession>, ProjectError> {
        Ok(self.worktree(id)?.1.sessions)
    }

    /// Where the saved session `id` works, read once no removal is moving
    /// it.
    pub(crate) async fn session_directory(
        &self,
        id: &str,
    ) -> Result<SessionDirectory, ProjectError> {
        let unknown = || ProjectError::UnknownSession(id.to_owned());
        let session = id.parse::<SessionRef>().map_err(|_| unknown())?.id();
        let stored =
            self.directories()
                .read(session)
                .await
                .map_err(|unsettled| match unsettled {
                    Unsettled::Read(error) => error,
                    Unsettled::Moving => ProjectError::StillMoving(id.to_owned()),
                })?;
        stored
            .map(|cwd| SessionDirectory { cwd })
            .ok_or_else(unknown)
    }

    pub(crate) fn project(&self, id: &str) -> Result<Project, ProjectError> {
        self.list()?
            .into_iter()
            .find(|project| project.id == id)
            .ok_or_else(|| ProjectError::UnknownProject(id.to_owned()))
    }

    /// The listed worktree `id` names, and its project.
    pub(crate) fn worktree(&self, id: &str) -> Result<(Project, Worktree), ProjectError> {
        self.list()?
            .into_iter()
            .find_map(|mut project| {
                let worktree = project
                    .worktrees
                    .take()?
                    .into_iter()
                    .find(|worktree| worktree.id == id)?;
                Some((project, worktree))
            })
            .ok_or_else(|| ProjectError::UnknownWorktree(id.to_owned()))
    }

    /// The root the workbench browses by `id`, and how much of it a watch
    /// covers: a listed worktree, else a listed project outside git, whose
    /// watch keeps to its top folder when it holds the home folder.
    pub(crate) fn browsable(&self, id: &str) -> Result<(PathBuf, Reach), ProjectError> {
        self.browsable_within(id, home())
    }

    fn browsable_within(
        &self,
        id: &str,
        home: Option<PathBuf>,
    ) -> Result<(PathBuf, Reach), ProjectError> {
        let home = home.map(|home| home.canonicalize().unwrap_or(home));
        self.list()?
            .into_iter()
            .find_map(|project| match project.worktrees {
                Some(worktrees) => worktrees
                    .into_iter()
                    .find(|worktree| worktree.id == id)
                    .map(|worktree| (worktree.root, Reach::Tree)),
                None if project.id == id => {
                    let reach = match &home {
                        Some(home) if home.starts_with(&project.root) => Reach::Top,
                        _ => Reach::Tree,
                    };
                    Some((project.root, reach))
                }
                None => None,
            })
            .ok_or_else(|| ProjectError::UnknownWorktree(id.to_owned()))
    }

    /// Every saved session working in the checkout at `root`, taken from the
    /// whole inventory, which holds the sessions the listing leaves out
    /// because their directory is gone, each with the directory it moves to
    /// once the checkout is gone: the same one in `main_root`, else
    /// `main_root`, and `main_root` itself when it is a `bare` repository,
    /// whose directories are git's. An ephemeral server also finds the
    /// sessions saved in the persistent state, which stay where they are.
    fn leaving(
        &self,
        root: &Path,
        main_root: &Path,
        bare: bool,
    ) -> Result<Vec<Leaving>, ProjectError> {
        let resolved = judged(root);
        let below = |session: &SessionLocation| {
            Working::new(Path::new(&session.cwd))
                .below(&[root, &resolved])
                .map(Path::to_path_buf)
        };
        let mut leaving: Vec<Leaving> = SessionDatabase::open_state(&self.storage)?
            .local_session_locations()?
            .into_iter()
            .filter_map(|session| {
                let relative = below(&session)?;
                let destination = if bare {
                    main_root.to_path_buf()
                } else {
                    counterpart(&root.join(relative), root, main_root)
                };
                Some(Leaving::Moves(session.into(), destination))
            })
            .collect();
        leaving.extend(
            self.saved_persistently()?
                .into_iter()
                .filter(|session| below(session).is_some())
                .map(|session| Leaving::Stays(session.into())),
        );
        Ok(leaving)
    }

    /// The sessions saved in the persistent state when this server keeps its
    /// own elsewhere, as an ephemeral one does, read without writing.
    fn saved_persistently(&self) -> Result<Vec<SessionLocation>, ProjectError> {
        if !self.storage.is_ephemeral() {
            return Ok(Vec::new());
        }
        match SessionDatabase::open_read_only(&self.storage.for_class(StateClass::Persistent)) {
            Ok(database) => Ok(database.local_session_locations()?),
            Err(SessionError::Storage(StorageError::NotFound(_))) => Ok(Vec::new()),
            Err(error) => Err(error.into()),
        }
    }

    /// Has the ACP host close its sessions inside each claimed root but not
    /// below `except`, or move those another process owns to `destination`,
    /// the main checkout, then leases every session in `leaving` that did
    /// not move, letting each it archives go again at once. Refused when the
    /// host has one there busy or starting, which keeps the rest open and
    /// asks about no root after, when one closed but has not stopped, when
    /// one is still open once [`caudra_agent::worktree::CLOSING_WITHIN`]
    /// runs out, when another process has one open, or when the host is
    /// stopping. Any answer but closed or moved holds it, naming the sessions
    /// asked about when the host named none. The host is asked once its
    /// claims are in place, so the sessions it has there can only leave
    /// meanwhile.
    fn hold(
        &self,
        subject: Subject,
        name: &str,
        claims: &[(PathBuf, HostClaim)],
        except: &[&Path],
        destination: Option<&Path>,
        leaving: Vec<Leaving>,
    ) -> Result<Holding, ProjectError> {
        let open_now = self
            .host
            .open_sessions()
            .ok_or(ProjectError::ServerStopping)?;
        let places: Vec<(&HostClaim, Vec<SessionId>)> = claims
            .iter()
            .map(|(root, claim)| (claim, inside(open_now.clone(), root, except)))
            .collect();
        let hosted: Vec<SessionId> = places
            .iter()
            .flat_map(|(_, here)| here.iter().copied())
            .collect();
        let mut holders = None;
        let mut moved = Vec::new();
        for (claim, here) in &places {
            match claim.close_idle(here, destination) {
                IdleClose::Closed => {}
                IdleClose::Moved(left) => moved.extend(left),
                IdleClose::Busy(named) | IdleClose::StillClosing(named) => {
                    holders = Some(if named.is_empty() {
                        Holders::open(here.clone())
                    } else {
                        named
                    });
                    break;
                }
                IdleClose::Stopping => return Err(ProjectError::ServerStopping),
            }
        }
        let held = holders.is_some();
        let Holders {
            working,
            stopping,
            open: still_open,
        } = holders.unwrap_or_default();
        let held_as = |id: SessionId, state| HeldSession {
            id,
            name: leaving
                .iter()
                .map(Leaving::session)
                .find(|session| session.id == id)
                .map(|session| session.title.clone())
                .unwrap_or_default(),
            state,
        };
        let mut open: Vec<HeldSession> = [
            (working, HeldState::Working),
            (stopping, HeldState::Stopping),
            (still_open, HeldState::Open),
        ]
        .into_iter()
        .flat_map(|(ids, state)| ids.into_iter().map(move |id| held_as(id, state)))
        .collect();
        let persistent = self.storage.for_class(StateClass::Persistent);
        let mut moves = Vec::with_capacity(leaving.len());
        let mut stays = Vec::new();
        let mut archives = Vec::new();
        for leaving in leaving {
            let session = leaving.session();
            if held && hosted.contains(&session.id) || moved.contains(&session.id) {
                continue;
            }
            let state_dir = match &leaving {
                Leaving::Moves(..) | Leaving::Archives(_) => &self.storage,
                Leaving::Stays(_) => &persistent,
            };
            match SessionLease::acquire(state_dir, session.id) {
                Ok(lease) => match leaving {
                    Leaving::Moves(_, destination) => moves.push(LeasedMove { lease, destination }),
                    Leaving::Stays(_) => stays.push(lease),
                    Leaving::Archives(_) => archives.push(lease.id()),
                },
                Err(SessionError::SessionInUse { .. }) => open.push(HeldSession {
                    id: session.id,
                    name: session.title.clone(),
                    state: HeldState::Elsewhere,
                }),
                Err(error) => return Err(error.into()),
            }
        }
        if open.is_empty() {
            Ok(Holding {
                moves,
                _stays: stays,
                archives,
            })
        } else {
            Err(ProjectError::Held {
                subject,
                name: name.to_owned(),
                holders: open,
            })
        }
    }
}

/// The linked worktrees git put in `directory`, each at
/// `<directory>/<repository>/<branch>`, with their main checkouts.
fn own_checkouts(directory: &Path) -> Vec<CheckoutRoot> {
    let Ok(directory) = directory.canonicalize() else {
        return Vec::new();
    };
    let Ok(repositories) = fs::read_dir(&directory) else {
        return Vec::new();
    };
    repositories
        .flatten()
        .filter_map(|repository| fs::read_dir(repository.path()).ok())
        .flatten()
        .flatten()
        .filter_map(|checkout| {
            let root = checkout.path().canonicalize().ok()?;
            let found = checkout::discover(&root)?;
            if found.linked.is_none() || found.root != root || !root.starts_with(&directory) {
                return None;
            }
            Some(CheckoutRoot {
                main: found.main_root.canonicalize().ok()?,
                root,
            })
        })
        .collect()
}

/// `project` with only its worktrees under `roots`, or `None` when its own
/// root is not.
fn reachable(roots: &Roots, mut project: Project) -> Option<Project> {
    if !roots.holds(&project.root) {
        return None;
    }
    if let Some(worktrees) = &mut project.worktrees {
        worktrees.retain(|worktree| roots.holds(&worktree.root));
    }
    Some(project)
}

/// The roots of `project` and of its checkouts, none inside another, so a
/// removal claims each place once.
fn outermost(project: &Project) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = project
        .worktrees
        .iter()
        .flatten()
        .map(|worktree| worktree.root.clone())
        .chain([project.root.clone()])
        .collect();
    roots.sort();
    let mut kept: Vec<PathBuf> = Vec::with_capacity(roots.len());
    for root in roots {
        if !kept.iter().any(|outer| root.starts_with(outer)) {
            kept.push(root);
        }
    }
    kept
}

/// The roots of the `others` projects and of their checkouts that lie inside
/// one of `roots`, each as written and where it leads, which a removal of
/// the project at `roots` leaves alone.
fn nested(others: &[Project], roots: &[PathBuf]) -> Vec<PathBuf> {
    let resolved: Vec<PathBuf> = roots.iter().map(|root| judged(root)).collect();
    let inner = |path: &PathBuf| {
        roots
            .iter()
            .chain(&resolved)
            .any(|root| path != root && path.starts_with(root))
    };
    others
        .iter()
        .flat_map(outermost)
        .map(|root| {
            let resolved = judged(&root);
            [root, resolved]
        })
        .filter(|forms| forms.iter().any(inner))
        .flatten()
        .collect()
}

/// The id of the project `path` belongs to, `None` when it is gone.
pub(crate) fn project_id(path: &Path) -> Option<String> {
    locate(path).map(|(root, _)| path_id(&root))
}

/// `path` with its leading `~` read as `home`, as a shell reads it, else as
/// it is: `~user` stays relative.
fn expand_home(path: &Path, home: Option<&Path>) -> PathBuf {
    match (path.strip_prefix(HOME_SHORTHAND), home) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => path.to_path_buf(),
    }
}

/// `path` resolved, when it is an absolute path to a directory.
fn absolute_directory(path: &Path) -> Result<PathBuf, ProjectError> {
    if !path.is_absolute() {
        return Err(ProjectError::Relative(path.to_path_buf()));
    }
    path.canonicalize()
        .and_then(|canonical| {
            if canonical.is_dir() {
                Ok(canonical)
            } else {
                Err(io::ErrorKind::NotADirectory.into())
            }
        })
        .map_err(|source| ProjectError::NotADirectory {
            path: path.to_path_buf(),
            source,
        })
}

/// The nearest folder above absolute `path` that exists, resolved, and the
/// names below it that do not exist yet, none when `path` exists. That
/// folder must be one `held` takes, and each name one [`folder_name`] takes.
fn missing_below(
    path: &Path,
    held: impl Fn(&Path) -> bool,
) -> Result<(PathBuf, Vec<String>), ProjectError> {
    let nearest = path
        .ancestors()
        .find(|ancestor| ancestor.symlink_metadata().is_ok())
        .ok_or_else(|| ProjectError::Relative(path.to_path_buf()))?;
    let existing = absolute_directory(nearest)?;
    if !held(&existing) {
        return Err(ProjectError::OutsideRoots(existing));
    }
    let missing = path
        .strip_prefix(nearest)
        .unwrap_or(Path::new(""))
        .components()
        .map(|component| match component {
            Component::Normal(name) => name
                .to_str()
                .filter(|name| folder_name(name))
                .map(str::to_owned)
                .ok_or(ProjectError::BadFolderName),
            _ => Err(ProjectError::BadFolderName),
        })
        .collect::<Result<_, _>>()?;
    Ok((existing, missing))
}

/// Whether `directory` holds a repository's `.git`, a folder or a file.
fn repository_at(directory: &Path) -> bool {
    directory.join(GIT_ENTRY).exists()
}

/// The project root `path` belongs to and its repository: the bare
/// repository it is, or the main checkout of the repository it is in, else
/// the directory itself. `None` when it is gone.
fn locate(path: &Path) -> Option<(PathBuf, Option<RepositoryKey>)> {
    if let Some(repository) = checkout::bare_repository(path) {
        return Some((repository.as_path().to_path_buf(), Some(repository)));
    }
    match checkout::discover(path) {
        Some(checkout) => Some((checkout.main_root, Some(checkout.repository))),
        None => path
            .canonicalize()
            .ok()
            .filter(|path| path.is_dir())
            .map(|path| (path, None)),
    }
}

/// The project each folder is bound to and its spaces, its home first, none
/// while there is only General. A folder goes by its binding's root, which a
/// bare repository shares with its worktrees, and by its id, which a folder
/// inside a marked one shares with that one.
fn folder_spaces(
    database: &SessionDatabase,
) -> Result<HashMap<String, (ProjectId, Vec<SpaceId>)>, ProjectRegistryError> {
    let spaces = database.spaces();
    if !spaces.tree()?.is_divided() {
        return Ok(HashMap::new());
    }
    let registry = database.project_registry();
    let mut bound = Vec::new();
    for binding in registry.bindings()? {
        let decision = binding.decision;
        if let (BindingState::Bound | BindingState::Stale, Some(project)) =
            (decision.state, decision.project)
        {
            let folder = [binding.root, binding.local_id];
            bound.push((folder, registry.canonical(project)?));
        }
    }
    // Read last: an older tree puts a project created since in General.
    let tree = spaces.tree()?;
    Ok(bound
        .into_iter()
        .flat_map(|(folder, project)| {
            let item = project.to_string();
            let home = tree.home(ItemKind::Project, &item);
            let shares = tree.shares(ItemKind::Project, &item);
            let shared = shares.map(|(space, _)| space);
            let spaces: Vec<_> = [home].into_iter().chain(shared).collect();
            folder.map(|name| (name, (project, spaces.clone())))
        })
        .collect())
}

fn project(
    root: PathBuf,
    found: Found,
    hosts: &mut CodeHosts,
    origins: &WorktreeOrigins,
) -> Project {
    let (worktrees, sessions) = match &found.repository {
        Some(repository) => {
            let (worktrees, elsewhere) =
                checkouts(repository, found.sessions, hosts, origins.get(repository));
            (Some(worktrees), elsewhere)
        }
        None => (
            None,
            found
                .sessions
                .into_iter()
                .map(|(session, _)| session)
                .collect(),
        ),
    };
    Project {
        id: path_id(&root),
        name: label(None, &root),
        root,
        worktrees,
        sessions,
        spaces: Vec::new(),
        project_id: None,
        repository: found.repository,
    }
}

/// The live checkouts of `repository`, each with the sessions it holds
/// innermost, so a worktree nested in the main checkout keeps its own, and
/// the sessions none holds. A linked worktree names the session that added
/// it, unless git added it again since.
fn checkouts(
    repository: &RepositoryKey,
    sessions: Vec<(ProjectSession, PathBuf)>,
    hosts: &mut CodeHosts,
    origins: Option<&HashMap<PathBuf, StoredWorktreeOrigin>>,
) -> (Vec<Worktree>, Vec<ProjectSession>) {
    let members: Vec<CheckoutMember> = checkout::members(repository)
        .into_iter()
        .filter(|member| !member.prunable)
        .collect();
    let mut worktrees: Vec<Worktree> = members
        .iter()
        .map(|member| {
            let (remote, remotes) = hosts.read(repository, member);
            let origin = origins
                .and_then(|origins| origins.get(&member.root))
                .filter(|origin| added_by(repository, member, origin))
                .cloned()
                .map(WorktreeOrigin::from);
            Worktree {
                id: path_id(&member.root),
                root: member.root.clone(),
                branch: member.branch.clone(),
                main: member.admin.is_none(),
                sessions: Vec::new(),
                remote,
                remotes,
                origin,
            }
        })
        .collect();
    let mut elsewhere = Vec::new();
    for (session, working) in sessions {
        match innermost(&members, &working) {
            Some(index) => worktrees[index].sessions.push(session),
            None => elsewhere.push(session),
        }
    }
    (worktrees, elsewhere)
}

/// Whether git added `member` no later than `origin` says its session did,
/// so a worktree added again at the same root by someone else names nobody.
fn added_by(
    repository: &RepositoryKey,
    member: &CheckoutMember,
    origin: &StoredWorktreeOrigin,
) -> bool {
    member.added(repository).is_some_and(|added| {
        added
            .duration_since(UNIX_EPOCH)
            .is_ok_and(|added| added.as_secs() <= origin.created_at + ORIGIN_SLACK_SECONDS)
    })
}

/// The folder name a clone of `url` takes: its last segment, without `.git`.
fn repository_name(url: &str) -> String {
    let last = url
        .trim_end_matches(URL_SEPARATOR)
        .rsplit([URL_SEPARATOR, ':'])
        .next()
        .unwrap_or_default();
    last.strip_suffix(GIT_SUFFIX).unwrap_or(last).to_owned()
}

/// Whether `name` is one path component git never reads as an option, on
/// every platform: no separator, no drive or stream colon, no `.` or `..`.
fn folder_name(name: &str) -> bool {
    let mut components = Path::new(name).components();
    (1..=MAX_FOLDER_NAME).contains(&name.len())
        && !name.starts_with(['.', '-'])
        && !name
            .chars()
            .any(|character| matches!(character, '/' | '\\' | ':') || character.is_control())
        && matches!(
            (components.next(), components.next()),
            (Some(Component::Normal(only)), None) if only == name
        )
}

/// Clones `url` into `destination` with the machine's own credentials,
/// never prompting: git runs with no terminal to ask on and ssh in batch
/// mode. The error is what git said.
fn clone_into(url: &str, destination: &Path, processes: &ProcessGroups) -> Result<(), String> {
    let mut git = unprompted_git();
    git.args(["clone", "--quiet", "--", url]).arg(destination);
    ops::batch_ssh(&mut git, None);
    run_git(git, CLONE_TIMEOUT, processes)
}

/// Makes `directory` a git repository with the machine's git defaults. The
/// error is what git said.
fn init_repository(directory: &Path, processes: &ProcessGroups) -> Result<(), String> {
    let mut git = unprompted_git();
    git.args(["init", "--quiet", "--"]).arg(directory);
    run_git(git, GIT_INIT_TIMEOUT, processes)
}

/// Git that never asks on a terminal and reads no other repository than
/// the one it is pointed at.
fn unprompted_git() -> Command {
    let mut git = Command::new("git");
    git.env("GIT_TERMINAL_PROMPT", "0");
    for key in FOREIGN_REPOSITORY {
        git.env_remove(key);
    }
    git
}

/// Runs `git` apart in `processes` for up to `timeout`. The error is what
/// git said.
fn run_git(git: Command, timeout: Duration, processes: &ProcessGroups) -> Result<(), String> {
    let finished = run_detached(git, timeout, processes).map_err(|error| error.to_string())?;
    if finished.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&finished.stderr_tail)
        .trim()
        .to_owned())
}

/// Makes `destination` the folder a clone fills: a new one, else one that
/// is there and empty already, and answers whether it was there.
fn claim(destination: &Path) -> Result<bool, ProjectError> {
    let unusable = |source| ProjectError::NotADirectory {
        path: destination.to_owned(),
        source,
    };
    match fs::create_dir(destination) {
        Ok(()) => return Ok(false),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(unusable(error)),
    }
    if !destination
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_dir())
    {
        return Err(ProjectError::DestinationNotDirectory(
            destination.to_owned(),
        ));
    }
    match destination.read_dir().map_err(unusable)?.next() {
        None => Ok(true),
        Some(_) => Err(ProjectError::DestinationNotEmpty(destination.to_owned())),
    }
}

/// Empties `destination` of what a failed attempt left, when it holds
/// nothing but that: git's own directory and what git checked out beside
/// it. The folder was empty when the clone claimed it, and no other clone
/// fills it meanwhile.
fn empty_partial(destination: &Path) {
    let Ok(entries) = destination.read_dir() else {
        return;
    };
    let entries: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    if !entries.is_empty()
        && !entries
            .iter()
            .any(|entry| entry.file_name().is_some_and(|name| name == GIT_ENTRY))
    {
        tracing::warn!(destination = %destination.display(), "a failed clone left a folder holding more than it, which stays");
        return;
    }
    let removed = entries.iter().try_for_each(|entry| {
        if entry.is_dir() && !entry.is_symlink() {
            fs::remove_dir_all(entry)
        } else {
            fs::remove_file(entry)
        }
    });
    if let Err(error) = removed {
        tracing::warn!(%error, destination = %destination.display(), "could not remove what a failed clone left");
    }
}

/// Removes the folder a clone that failed made, once it is empty again. A
/// folder that was there before stays.
fn release(destination: &Path, existed: bool) {
    if existed {
        return;
    }
    if let Err(error) = fs::remove_dir(destination) {
        tracing::warn!(%error, destination = %destination.display(), "could not remove the folder a failed clone made");
    }
}

/// `reference` as a person names it: `origin/main` for a remote-tracking
/// branch.
fn short_ref(reference: &str) -> String {
    reference
        .strip_prefix(REMOTE_REFS)
        .unwrap_or(reference)
        .to_owned()
}

/// Where the branch checked out at `root` lives on its code host, and every
/// remote with a code host page, read without running git.
fn code_host(root: &Path) -> (Option<RemoteRef>, Vec<NamedRemoteRef>) {
    let Ok(repo) = Repo::discover(root) else {
        return (None, Vec::new());
    };
    let remote = repo.web_remote().ok().flatten().map(RemoteRef::from);
    let remotes = repo
        .web_remotes()
        .unwrap_or_default()
        .into_iter()
        .map(NamedRemoteRef::from)
        .collect();
    (remote, remotes)
}

fn innermost(members: &[CheckoutMember], cwd: &Path) -> Option<usize> {
    members
        .iter()
        .enumerate()
        .filter(|(_, member)| cwd.starts_with(&member.root))
        .max_by_key(|(_, member)| member.root.components().count())
        .map(|(index, _)| index)
}

/// An ID that names a listed path without being one, so an ID can only
/// select what the listing holds.
pub(crate) fn path_id(path: &Path) -> String {
    let digest = Sha256::digest(path.as_os_str().as_encoded_bytes());
    URL_SAFE_NO_PAD.encode(&digest[..ID_BYTES])
}

/// Refuses the removal of the worktree at `root`, listed as `worktree_id`,
/// while it has uncommitted changes, and as unknown once it is gone.
fn unchanged(
    backend: &Backend,
    root: &Path,
    worktree_id: &str,
    name: &str,
) -> Result<(), ProjectError> {
    let mut changed = backend.git_in(root).changed_files().map_err(|error| {
        if root.is_dir() {
            error.into()
        } else {
            ProjectError::UnknownWorktree(worktree_id.to_owned())
        }
    })?;
    if changed.is_empty() {
        Ok(())
    } else {
        let more = changed.len().saturating_sub(NAMED);
        changed.truncate(NAMED);
        Err(ProjectError::Dirty {
            name: name.to_owned(),
            files: changed,
            more,
        })
    }
}

fn named<T: Display>(names: &[T], more: usize) -> String {
    let named = names
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    match more {
        0 => named,
        more => format!("{named} and {more} more"),
    }
}

/// The first [`NAMED`] holders, and how many more there are.
fn held_names(holders: &[HeldSession]) -> String {
    named(
        &holders[..holders.len().min(NAMED)],
        holders.len().saturating_sub(NAMED),
    )
}

fn lossy<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&path.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    #[cfg(unix)]
    use std::ffi::CString;
    use std::fs;
    #[cfg(unix)]
    use std::fs::Permissions;
    use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
    use std::net::TcpStream;
    #[cfg(unix)]
    use std::os::fd::AsRawFd;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStrExt;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    #[cfg(unix)]
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    #[cfg(unix)]
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::thread;
    use std::time::{Duration, Instant};

    #[cfg(unix)]
    use axum::response::IntoResponse;
    use caudra_agent::projects::bind;
    use caudra_agent::worktree::git::recording::Recording;
    use caudra_agent::worktree::git::{Git, GitError};
    use caudra_agent::worktree::{Backend, GENERATED_BRANCH_PREFIX, WorktreeError};
    use caudra_config::LinkService;
    use caudra_files::fs::watch::Reach;
    use caudra_files::scm::ops::INVALID_URL;
    use caudra_storage::id::{SessionId, SessionRef, SpaceId};
    use caudra_storage::origin_spool::{OriginSpool, SpoolEvent};
    use caudra_storage::project_identity::ProjectId;
    use caudra_storage::project_registry::{DecidedBy, LOCAL_NODE, ProjectKind};
    use caudra_storage::sessions::{
        OpenSession, PermissionMode, Session, SessionDatabase, SessionError, SessionLease,
        TitleSource,
    };
    use caudra_storage::spaces::{Access, GENERAL, ItemKind};
    use caudra_storage::worktrees;
    use caudra_storage::{StateDir, now_epoch};
    #[cfg(unix)]
    use caudra_terminal_holder::lock_dir;
    use caudra_terminal_host::bounded_process::{MAX_IN_FLIGHT, ProcessError, ProcessGroups};
    use http::header::CONTENT_TYPE;
    use http::{Method, StatusCode};
    use serde::{Deserialize, Serialize};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::runtime::Builder;
    use tokio::time;
    use url::form_urlencoded;

    use super::{
        CHOOSE_DESTINATION, CHOOSE_SOURCE_AGAIN, CLONE_ID, CLONE_PATH, CLONE_RUN_PATH, CLONE_THERE,
        Changing, CloneProject, CreateFreshWorktree, FOLDER_NAME, FOLDERS_PATH,
        FRESH_WORKTREES_PATH, Failing, Folders, HOME_SHORTHAND, HeldSession, HeldState,
        LISTING_MOVES_THEM, MAX_FOLDERS, NAMED, NO_UPSTREAM, NOT_A_DIRECTORY, NOT_EMPTY,
        NamedRemoteRef, PROJECT_PATH, PROJECT_WORKTREES_PATH, PROJECTS_PATH, Project, ProjectError,
        Projects, SESSION_PATH, STILL_OPEN, STILL_STOPPING, Step, Subject, TRACKS_ANOTHER,
        UPSTREAM_OPTION, WORKTREE_LIFETIME, WORKTREE_PATH, Worktree, WorktreeOrigin, clone_into,
        expand_home, path_id, repository_name, worktree_status,
    };
    use crate::auth::LOCALHOST;
    use crate::grouped::{PROJECT_SESSIONS_PATH, WORKTREE_SESSIONS_PATH};
    use crate::link::{LiveNodePolicy, NodePolicy};
    #[cfg(unix)]
    use crate::removals::Wait;
    use crate::removals::{Holders, IdleClose};
    use crate::roots::Roots;
    use crate::sessions::{ARCHIVED_FIELD, HostSessions};
    #[cfg(unix)]
    use crate::terminal::{
        OpenRequest, TERMINALS_PATH, TerminalHolders, TerminalId, TerminalRefusal, Terminals,
    };
    use crate::test_server::{
        Echo, FakeHost, Hosted, Reply, Stops, TestServer, UNFINISHED_BODY, WORKTREES_DIRECTORY,
        hide_spaces, projects_hosted_by, projects_of, self_path,
    };
    use crate::{DRAIN_BUDGET, Limits, RUNTIME_STOP_BUDGET, SERVE_LIMITS, ServeError, Server};

    const MODEL: &str = "test-model";
    /// Past the moment a stop that cut a removal off would have ended.
    const PAST_THE_BUDGET: Duration = Duration::from_secs(1);
    const LEASE_LET_GO: &str = "the stop let a moving session's lease go";
    const NEVER_CLOSED: &str = "the stop never refused new worktree changes";
    const SESSIONS_LEFT_RUNNING: &str =
        "the stop left the sessions running while it waited for a removal";
    const SERVICE_UNAVAILABLE_STATUS_LINE: &str = "HTTP/1.1 503 Service Unavailable";
    #[cfg(unix)]
    const HOOK_STARTED: &str = "hook-started";
    #[cfg(unix)]
    const POST_CHECKOUT: &str = "post-checkout";
    #[cfg(unix)]
    const FSMONITOR: &str = "fsmonitor";
    /// Runs once: says through a named pipe which process it is, then holds
    /// the pipe and outlives the test.
    #[cfg(unix)]
    const HOOK: &str = "#!/bin/sh\nmkdir '{started}.ran' 2>/dev/null || exit 0\nexec 3> '{started}'\necho $$ >&3\nexec sleep 3600\n";
    #[cfg(unix)]
    const EXECUTABLE: u32 = 0o755;
    #[cfg(unix)]
    const FIFO_MODE: libc::mode_t = 0o600;
    #[cfg(unix)]
    const NOT_APART: &str = "the worktree git runs in the server's process group";
    #[cfg(unix)]
    const GIT_LEFT_RUNNING: &str = "the worktree git still ran once the stop was cut short";
    #[cfg(unix)]
    const GIT_STILL_TRACKED: &str = "the stop cut short returned with worktree git tracked";
    #[cfg(unix)]
    const ACT_ENDED_FIRST: &str = "the worktree change ended before its hook ran";
    #[cfg(unix)]
    const HOOK_NEVER_RAN: &str = "the hook never said it runs";
    #[cfg(unix)]
    const HANDSHAKE_POLL: Duration = Duration::from_millis(10);
    /// Leaves a process holding git's output, and says which.
    #[cfg(unix)]
    const LEAVES_OUTPUT_OPEN: &str =
        "#!/bin/sh\nsh -c 'echo $$ >&3; exec sleep {seconds}' 3>'{left}' &\n";
    #[cfg(unix)]
    const LEFT_RUNNING_FOR: Duration = Duration::from_secs(30);
    #[cfg(unix)]
    const LEFT_RUNNING: &str = "left-running";
    const NO_WORKTREE_CHANGED: &str = "so no worktree was created or removed";
    /// Bounds a failure: the watch tells a switch in milliseconds.
    const SWITCH_TOLD_WITHIN: Duration = Duration::from_secs(10);
    const SWITCH_NEVER_TOLD: &str =
        "a branch switched outside the server never told the projects changed";
    const CREDIT_NEVER_TOLD: &str =
        "a session crediting a worktree never told the projects changed";
    const UNCREDITED: &str =
        "a worktree a shown session added must name it, and one a hidden session added nobody";
    const STALE_CREDIT: &str = "a worktree git added after its session's credit must name nobody";
    /// Seconds before git added a worktree that a stale credit says it was.
    const ADDED_AGAIN_AFTER: u64 = 60;
    const MAKER_DIR: &str = "app";
    const STATUS: &str = "status";
    const MAIN: &str = "main";
    const STATE: &str = "state";
    const VOLATILE: &str = "volatile";
    const BRANCH: &str = "feature/login";
    const OTHER_BRANCH: &str = "feature/signup";
    const HEAD: &str = "HEAD";
    const ORIGIN: &str = "origin";
    const UPSTREAM: &str = "origin/feature/login";
    const UPSTREAM_REF: &str = "refs/remotes/origin/feature/login";
    const OTHER_UPSTREAM: &str = "origin/feature/signup";
    const OTHER_UPSTREAM_REF: &str = "refs/remotes/origin/feature/signup";
    const UPSTREAM_FORMAT: &str = "--format=%(upstream)";
    const HOSTED_URL: &str = "https://github.com/team/repo.git";
    const HOSTED_HOST: &str = "github.com";
    const HOSTED_PATH: &str = "team/repo";
    const TRACKED_REMOTE: &str = "upstream";
    const PORTED_URL: &str = "https://Git.Example.com:8443/team/repo.git";
    const PORTED_HOST: &str = "git.example.com:8443";
    const LOCAL_REMOTE: &str = "backup";
    const REPOSITORY: &str = "repo";
    const CLONE_RUN: &str = "clone-1";
    const OTHER_CLONE_RUN: &str = "clone-2";
    /// Refused at once: nothing listens on port 1.
    const UNREACHABLE_URL: &str = "https://127.0.0.1:1/team/repo.git";
    const LINKED: &str = "linked";
    #[cfg(unix)]
    const LINK: &str = "link";
    const NESTED: &str = "src";
    const BARE: &str = "app.git";
    const LIBRARY: &str = "library";
    const SUBMODULE: &str = "vendor";
    const BLOCKER: &str = "blocker";
    const TRACKED: &str = "tracked.txt";
    const CHANGED: &str = "notes ü.txt";
    #[cfg(unix)]
    const ODD_FILE: &str = "two\nlines\u{202E}.txt";
    #[cfg(unix)]
    const SHOWN_ODD_FILE: &str = "two\\nlines.txt";
    const TITLE: &str = "Fix the login";
    const OTHER_TITLE: &str = "Fix the signup";
    const EVIL_TITLE: &str = "Fix\u{1b}[2J the\nlogin";
    const SHOWN_EVIL_TITLE: &str = "\"Fix[2J the\\nlogin\"";
    const COUNTED_REST: &str = " and 2 more. Let the turns finish, or close the sessions, first";
    const PLAIN: &str = "plain";
    const ODD_NAME: &str = "two  spaces ü";
    const UNICODE_BRANCH: &str = "feature/ünï-項目";
    const NOT_GIT: &str = "notes";
    const HOME_IN_NOT_GIT: &str = "notes/home";
    const SPACE: &str = "Caudra";
    const OTHER_SPACE: &str = "Client";
    const SPACES_ACTOR: &str = "test";
    const EFFORT: &str = "low";
    const RELATIVE: &str = "some/where";
    const FOREIGN: &str = "/elsewhere";
    const BROWSED: &str = "browsed";
    const ALLOWED: &str = "allowed";
    const ALLOWED_FILE: &str = "allowed/notes.txt";
    const OUTSIDE: &str = "outside";
    const NEW_FOLDER: &str = "allowed/new/inner";
    const NEW_PARENT: &str = "allowed/new";
    const NEW_OUTSIDE: &str = "outside/new";
    const CLIMBING_OUT: &str = "allowed/new/../escape";
    const NEW_DOT_FOLDER: &str = "allowed/.hidden";
    const BELOW_A_FILE: &str = "allowed/notes.txt/new";
    const MACHINE: &str = "machine";
    const HOME_FOLDER: &str = "machine/home";
    const WORK_FOLDER: &str = "machine/work";
    const DOT_FOLDER: &str = ".config";
    #[cfg(unix)]
    const INNER_REPOSITORY: &str = "machine/library";
    #[cfg(unix)]
    const GONE_FOLDER: &str = "gone";
    /// A checkout whose `.git` is a file.
    const CHECKOUT: &str = "Delta";
    const CLONED: &str = "gamma";
    const CAPITAL_ALPHA: &str = "Alpha";
    const ALPHA: &str = "alpha";
    const BETA: &str = "beta";
    /// Byte order would put [`CHECKOUT`] before both alphas.
    const SHOWN_FOLDERS: [(&str, bool); 5] = [
        (CAPITAL_ALPHA, false),
        (ALPHA, false),
        (BETA, false),
        (CHECKOUT, true),
        (CLONED, true),
    ];
    const EVERY_FOLDER: [(&str, bool); 6] = [
        (DOT_FOLDER, false),
        (CAPITAL_ALPHA, false),
        (ALPHA, false),
        (BETA, false),
        (CHECKOUT, true),
        (CLONED, true),
    ];
    const GIT_FILE: &str = "gitdir: ../elsewhere";
    const FEW_FOLDERS: usize = 2;
    const PARENT_FIELD: &str = "parent";
    const REPOSITORY_FIELD: &str = "repository";
    const FOLDERS_FIELD: &str = "folders";
    const TRUNCATED_FIELD: &str = "truncated";
    const HOME_FIELD: &str = "home";
    const ROOTS_FIELD: &str = "roots";
    const MISSING_FIELD: &str = "missing";
    const GIT_FIELD: &str = "git";
    const PATH_FIELD: &str = "path";
    const BRANCH_FIELD: &str = "branch";
    const SOURCE_FIELD: &str = "source";
    const EXPECTED_BRANCH_FIELD: &str = "expected_branch";
    const ID_FIELD: &str = "id";
    const ROOT_FIELD: &str = "root";
    const WORKTREES_FIELD: &str = "worktrees";
    const CWD_FIELD: &str = "cwd";
    const SESSIONS_FIELD: &str = "sessions";
    const PIN_ORDER_FIELD: &str = "pinOrder";
    const ARCHIVED_AT_FIELD: &str = "archivedAt";
    const ERROR_FIELD: &str = "error";
    const BLOCKERS_FIELD: &str = "blockers";
    const KIND_FIELD: &str = "kind";
    const NAME_FIELD: &str = "name";
    const STATE_FIELD: &str = "state";
    const SESSION_KIND: &str = "session";
    const FILE_KIND: &str = "file";
    #[cfg(unix)]
    const TERMINAL_KIND: &str = "terminal";
    const WORKING_STATE: &str = "working";
    const ELSEWHERE_STATE: &str = "elsewhere";
    const JSON_TYPE: &str = "application/json";
    const TEXT_TYPE: &str = "text/plain; charset=utf-8";
    #[cfg(unix)]
    const NEXT_CURSOR_FIELD: &str = "nextCursor";
    #[cfg(unix)]
    const UNGROUPED: &str =
        "a row must list every session working in its checkout, however its directory is written";
    const NO_CONFIG_FILE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };
    /// Keeps the user's own git config out of the repositories tests make.
    const NO_CONFIG: [(&str, &str); 2] = [
        ("GIT_CONFIG_GLOBAL", NO_CONFIG_FILE),
        ("GIT_CONFIG_NOSYSTEM", "1"),
    ];
    const ALLOW_FILE_SUBMODULES: &str = "protocol.file.allow=always";
    const HOOKS: &str = "hooks";
    const UNUSABLE_BRANCH: &str = "two words";
    /// Git's refusal of it would span two lines.
    const CONTROL_BRANCH: &str = "two\nwords";
    /// A control character outside ASCII, which git takes.
    const C1_BRANCH: &str = "feature/a\u{80}b";
    const GIT_DIR: &str = ".git";
    const CONFIG_FILE: &str = "config";
    #[cfg(unix)]
    const INFO_DIR: &str = "info";
    /// Where a repository ignores files in every worktree of its own.
    #[cfg(unix)]
    const EXCLUDE_FILE: &str = "exclude";
    const BROKEN_CONFIG: &str = "[[[\n";
    const SHORT_LIFETIME: Duration = Duration::from_millis(200);
    const SHORT_WAIT: Duration = Duration::from_millis(20);
    /// Far past any answer a test waits for, and past the short lifetime and
    /// the drain budget after it, so a server that never answers or keeps a
    /// connection fails the test instead of hanging it.
    const HEARD_WITHIN: Duration = Duration::from_secs(30);
    const NOT_FOUND_STATUS_LINE: &str = "HTTP/1.1 404 Not Found";
    const NOT_DROPPED: &str = "the server must drop a connection past its lifetime";
    #[cfg(unix)]
    const LEFT_WAITING: &str = "a read whose page hung up must leave nothing waiting";
    const NOT_LEASED: &str = "a session must stay leased while its worktree goes";
    const REMOVED_UNDER_A_SESSION: &str =
        "a worktree must stay while a session still stopping runs in it";
    const LEASE_KEPT: &str = "a refused removal must let go of the sessions it leased";
    const NOT_CLAIMED: &str = "a removal must claim its worktree from the host";
    const CLAIM_KEPT: &str = "a removal must let go of its claim once it ends";
    const CLOSED_BUSY: &str = "a removal held off must close none of the host's sessions";
    const STILL_LISTED: &str = "a removed project must leave the listing until it is used again";
    const NOT_ARCHIVED: &str = "removing a project must archive its sessions";
    const ARCHIVED_ON_REFUSAL: &str = "a refused project removal must archive nothing";
    #[cfg(unix)]
    const NESTED_ARCHIVED: &str =
        "removing a project must leave the sessions of the projects inside it alone";
    const ARCHIVED_SESSIONS: usize = 3;
    const LEASED_AT_ONCE: &str = "a project removal must lease no session it is not archiving";
    const OPENED_ARCHIVED: &str =
        "a session opened elsewhere during a project removal must stay unarchived";
    const CLAIMED_DIRTY: &str =
        "a worktree with changes must be refused before the host is claimed";
    const SERVER_STOPPING: &str = "the server is stopping";
    const CHANGES_STUCK: &str = "worktree changes are stuck";
    /// A shell that runs until its terminal closes.
    #[cfg(unix)]
    const KEEPS_RUNNING: &str = "exec cat";
    #[cfg(unix)]
    const REMOVED_UNDER_A_TERMINAL: &str =
        "a worktree must stay while a terminal started in it runs";
    #[cfg(unix)]
    const ONE_TERMINAL_OPEN: &str = "1 terminal open in it. Close it first";
    #[cfg(unix)]
    const TWO_TERMINALS_OPEN: &str = "2 terminals open in it. Close them first";
    #[cfg(unix)]
    const TERMINALS_LEFT_RUNNING: &str =
        "the stop left the terminals running while it waited for a worktree change";
    const SERVE_API_DOCS: &str = include_str!("../../docs/content/serve/api.md");
    const STUCK_DOCS_BEFORE: &str = "So does one while ";
    const STUCK_DOCS_AFTER: &str =
        " git commands the server started are still starting, running or left behind";

    #[derive(Clone, Serialize, Deserialize)]
    struct Message;

    impl TitleSource for Message {
        fn first_user_text(&self) -> Option<&str> {
            None
        }
    }

    type TestSession = Session<Message, Value, Value>;

    struct Fixture {
        temp: TempDir,
        state_dir: StateDir,
        host: Arc<FakeHost>,
        projects: Projects,
    }

    impl Fixture {
        fn new() -> Self {
            Self::with_state(|base| StateDir::from_path(base.join(STATE)))
        }

        /// Sessions in a volatile directory of their own, as `--ephemeral`
        /// keeps them.
        fn ephemeral() -> Self {
            Self::with_state(|base| StateDir::split(base.join(VOLATILE), base.join(STATE)))
        }

        fn with_state(state_dir: impl FnOnce(&Path) -> StateDir) -> Self {
            let temp = TempDir::new().unwrap();
            let state_dir = state_dir(&temp.path().canonicalize().unwrap());
            fs::create_dir(state_dir.persistent_path()).unwrap();
            let host = Arc::new(FakeHost::default());
            let projects = projects_hosted_by(&state_dir, Arc::clone(&host));
            Self {
                temp,
                state_dir,
                host,
                projects,
            }
        }

        fn pausing(mut self, pause: impl Fn(&Path) + Send + Sync + 'static) -> Self {
            self.projects = self.rebuilt().pausing(pause);
            self
        }

        fn failing(mut self, step: Failing) -> Self {
            self.projects = self.rebuilt().failing(step);
            self
        }

        fn rebuilt(&self) -> Projects {
            projects_hosted_by(&self.state_dir, Arc::clone(&self.host))
        }

        /// Has the host open one session working in `cwd`, holding its lease
        /// when `leased`, as it does once the session has opened.
        fn hosting(&self, id: SessionId, cwd: &Path, busy: bool, leased: bool) {
            self.hosts(id, cwd, busy, false, leased);
        }

        /// Has the host still stopping one session it closed in `cwd`, which
        /// holds its lease until it has stopped.
        fn stopping(&self, id: SessionId, cwd: &Path) {
            self.hosts(id, cwd, false, true, true);
        }

        fn hosts(&self, id: SessionId, cwd: &Path, busy: bool, stopping: bool, leased: bool) {
            let lease = leased.then(|| SessionLease::acquire(&self.state_dir, id).unwrap());
            self.host.hosts(Hosted {
                open: open_in(id, cwd),
                busy,
                stopping,
                _lease: lease,
            });
        }

        fn saved_state(&self) -> StateDir {
            StateDir::from_path(self.state_dir.persistent_path().to_path_buf())
        }

        /// A bare clone of a repository with one commit, and a worktree of it
        /// with a `hooks` directory, as the clone has, both listed.
        fn bare_with_worktree(&self) -> (PathBuf, PathBuf) {
            let source = self.repository(MAIN);
            let bare = self.path(BARE);
            git(
                &source,
                &["clone", "--quiet", "--bare", ".", &bare.to_string_lossy()],
            );
            let linked = self.path(LINKED);
            add_worktree(&bare, &linked);
            fs::create_dir(linked.join(HOOKS)).unwrap();
            assert!(bare.join(HOOKS).is_dir());
            self.projects.add(&bare).unwrap();
            (bare, linked)
        }

        fn path(&self, name: &str) -> PathBuf {
            self.temp.path().canonicalize().unwrap().join(name)
        }

        /// A repository with one commit at `name`.
        fn repository(&self, name: &str) -> PathBuf {
            let root = self.path(name);
            fs::create_dir(&root).unwrap();
            git(&root, &["init", "--quiet", "--initial-branch=main"]);
            git(&root, &["config", "user.email", "caudra@example.com"]);
            git(&root, &["config", "user.name", "Caudra"]);
            git(&root, &["config", "commit.gpgsign", "false"]);
            fs::write(root.join(TRACKED), TITLE).unwrap();
            git(&root, &["add", TRACKED]);
            git(&root, &["commit", "--quiet", "--message", "initial"]);
            root
        }

        fn session_in(&self, cwd: &Path) -> SessionId {
            save_session(&self.state_dir, cwd, TITLE)
        }

        fn cwd_of(&self, id: SessionId) -> PathBuf {
            SessionDatabase::open_state(&self.state_dir)
                .unwrap()
                .local_session_cwd(id)
                .unwrap()
                .map(PathBuf::from)
                .unwrap()
        }

        fn archived(&self, id: SessionId) -> bool {
            SessionDatabase::open_state(&self.state_dir)
                .unwrap()
                .arrangements()
                .unwrap()
                .get(&id)
                .is_some_and(|arrangement| arrangement.archived_at.is_some())
        }

        fn only_project(&self) -> Project {
            let mut projects = self.projects.list().unwrap();
            assert_eq!(projects.len(), 1, "{projects:?}");
            projects.remove(0)
        }

        /// Adds the project at `root` and creates a worktree of it.
        fn create(&self, root: &Path, branch: Option<&str>) -> Worktree {
            let project = self.projects.add(root).unwrap();
            self.projects.create(&project.id, branch, None).unwrap()
        }
    }

    fn save_session(state_dir: &StateDir, cwd: &Path, title: &str) -> SessionId {
        let mut session = TestSession::new(MODEL, &cwd.to_string_lossy());
        session.title = title.into();
        session.save(state_dir).unwrap();
        session.id
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .envs(NO_CONFIG)
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// Adds a worktree on `BRANCH` at `root` the way `git worktree add` does,
    /// so Caudra has not recorded it.
    fn add_worktree(repository: &Path, root: &Path) {
        git(
            repository,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                BRANCH,
                &root.to_string_lossy(),
            ],
        );
    }

    fn has_branch(root: &Path, branch: &str) -> bool {
        Command::new("git")
            .envs(NO_CONFIG)
            .arg("-C")
            .arg(root)
            .args(["show-ref", "--verify", "--quiet"])
            .arg(format!("refs/heads/{branch}"))
            .status()
            .unwrap()
            .success()
    }

    fn roots_and_main(worktrees: Vec<Worktree>) -> Vec<(PathBuf, bool)> {
        worktrees
            .into_iter()
            .map(|worktree| (worktree.root, worktree.main))
            .collect()
    }

    fn open_in(id: SessionId, cwd: &Path) -> OpenSession {
        OpenSession {
            id,
            cwd: Some(cwd.to_path_buf()),
        }
    }

    fn held(id: SessionId, name: &str, state: HeldState) -> HeldSession {
        HeldSession {
            id,
            name: name.to_owned(),
            state,
        }
    }

    #[test]
    fn linked_worktrees_group_under_their_main_checkout_with_their_sessions() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        fs::create_dir(main.join(NESTED)).unwrap();
        let in_main = fixture.session_in(&main.join(NESTED));
        let in_linked = fixture.session_in(&linked);

        let project = fixture.only_project();

        assert_eq!(project.root, main);
        assert_eq!(project.name, MAIN);
        let worktrees = project.worktrees.unwrap();
        let listed: Vec<_> = worktrees
            .iter()
            .map(|worktree| {
                let sessions: Vec<_> = worktree.sessions.iter().map(|session| session.id).collect();
                (
                    worktree.root.clone(),
                    worktree.branch.clone(),
                    worktree.main,
                    sessions,
                )
            })
            .collect();
        assert_eq!(
            listed,
            [
                (main.clone(), Some(MAIN.to_owned()), true, vec![in_main]),
                (linked, Some(BRANCH.to_owned()), false, vec![in_linked]),
            ]
        );
        assert!(project.sessions.is_empty());
    }

    #[test]
    fn a_worktree_inside_the_main_checkout_keeps_its_own_sessions() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = main.join(LINKED);
        add_worktree(&main, &linked);
        let in_linked = fixture.session_in(&linked);

        let worktrees = fixture.only_project().worktrees.unwrap();

        let sessions: Vec<Vec<SessionId>> = worktrees
            .iter()
            .map(|worktree| worktree.sessions.iter().map(|session| session.id).collect())
            .collect();
        assert_eq!(sessions, [vec![], vec![in_linked]]);
    }

    #[test]
    fn a_session_open_before_its_first_save_lists_its_repository() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        assert!(fixture.projects.list().unwrap().is_empty());
        fixture.hosting(SessionId::generate(), &linked, false, false);

        let project = fixture.only_project();

        assert_eq!(project.root, main);
        assert_eq!(
            roots_and_main(project.worktrees.unwrap()),
            [(main, true), (linked, false)]
        );
        assert!(project.sessions.is_empty());
        fixture.host.hosts_none();
        assert!(fixture.projects.list().unwrap().is_empty());
    }

    #[test]
    fn a_worktree_deleted_outside_git_is_not_listed() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        fixture.projects.add(&main).unwrap();
        fs::remove_dir_all(&linked).unwrap();

        assert_eq!(
            roots_and_main(fixture.projects.worktrees(&path_id(&main)).unwrap()),
            [(main, true)]
        );
    }

    #[test_case(Some(BRANCH) ; "named")]
    #[test_case(None ; "generated")]
    fn a_new_worktree_gets_a_branch_and_a_directory_and_is_listed(branch: Option<&str>) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);

        let created = fixture.create(&main, branch);

        assert!(created.root.is_dir());
        let name = created.branch.clone().unwrap();
        match branch {
            Some(branch) => assert_eq!(name, branch),
            None => assert!(name.starts_with(GENERATED_BRANCH_PREFIX), "{name}"),
        }
        assert!(has_branch(&main, &name));
        assert_eq!(
            fixture.projects.worktrees(&path_id(&main)).unwrap()[1],
            created
        );
    }

    #[test]
    fn removing_a_clean_worktree_keeps_its_branch_and_moves_its_sessions_back() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let id = fixture.session_in(&created.root);

        fixture.projects.remove(&created.id).unwrap();

        assert!(!created.root.exists());
        assert!(has_branch(&main, BRANCH));
        assert_eq!(fixture.cwd_of(id), main);
        assert_eq!(
            fixture.projects.worktrees(&path_id(&main)).unwrap().len(),
            1
        );
    }

    #[test]
    fn a_dirty_worktree_stays_and_the_refusal_names_its_changes() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let id = fixture.session_in(&created.root);
        fs::write(created.root.join(CHANGED), TITLE).unwrap();
        fs::write(created.root.join(TRACKED), CHANGED).unwrap();

        let error = fixture.projects.remove(&created.id).unwrap_err();

        assert!(
            matches!(&error, ProjectError::Dirty { files, more: 0, .. } if *files == [TRACKED, CHANGED]),
            "{error}"
        );
        assert_eq!(error.status(), StatusCode::CONFLICT);
        assert!(created.root.join(CHANGED).exists());
        assert_eq!(fixture.cwd_of(id), created.root);
        assert!(
            SessionLease::acquire(&fixture.state_dir, id).is_ok(),
            "{LEASE_KEPT}"
        );
    }

    #[test]
    fn a_worktree_with_an_open_session_stays_and_the_refusal_names_it() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let id = fixture.session_in(&created.root);
        let _open = SessionLease::acquire(&fixture.state_dir, id).unwrap();

        let error = fixture.projects.remove(&created.id).unwrap_err();

        assert!(
            matches!(&error, ProjectError::Held { holders, .. } if *holders == [held(id, TITLE, HeldState::Elsewhere)]),
            "{error}"
        );
        assert!(created.root.is_dir());
        assert_eq!(fixture.cwd_of(id), created.root);
    }

    #[test]
    fn a_worktree_with_a_private_session_stays_without_naming_the_session() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let id = fixture.session_in(&created.root);
        let lease = SessionLease::acquire_private(&fixture.state_dir, id, true).unwrap();
        let error = fixture.projects.remove(&created.id).unwrap_err();
        assert_eq!(
            error.to_string(),
            ProjectError::UnknownWorktree(created.id.clone()).to_string()
        );
        assert!(created.root.is_dir());
        assert_eq!(fixture.cwd_of(id), created.root);
        drop(lease);
        fixture.projects.remove(&created.id).unwrap();
        assert_eq!(fixture.cwd_of(id), main);
    }

    /// A terminal holds the worktree it started in, at its root, in a
    /// directory inside it, or through a symlink that leads into it, and the
    /// refusal counts them.
    #[cfg(unix)]
    #[test_case(&[""], ONE_TERMINAL_OPEN ; "at_its_root")]
    #[test_case(&[NESTED], ONE_TERMINAL_OPEN ; "in_a_subdirectory")]
    #[test_case(&[LINK], ONE_TERMINAL_OPEN ; "through_a_symlink")]
    #[test_case(&["", NESTED], TWO_TERMINALS_OPEN ; "two_of_them")]
    fn a_worktree_with_a_terminal_open_in_it_stays_and_the_refusal_counts_them(
        starts: &[&str],
        counted: &str,
    ) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        fs::create_dir(created.root.join(NESTED)).unwrap();
        symlink(&created.root, fixture.path(LINK)).unwrap();
        let terminals = fixture.projects.terminals();
        let started: Vec<TerminalId> = starts
            .iter()
            .map(|start| {
                let cwd = if *start == LINK {
                    fixture.path(LINK)
                } else {
                    created.root.join(start)
                };
                open_terminal(&terminals, &cwd).unwrap()
            })
            .collect();

        let error = fixture.projects.remove(&created.id).unwrap_err();
        for &id in &started {
            terminals.close(id).unwrap();
        }

        assert!(
            matches!(&error, ProjectError::TerminalsOpen { terminals, .. } if *terminals == started),
            "{error}"
        );
        assert!(error.to_string().ends_with(counted), "{error}");
        assert_eq!(error.status(), StatusCode::CONFLICT);
        assert!(created.root.is_dir(), "{REMOVED_UNDER_A_TERMINAL}");
        assert!(fixture.host.claimed().is_empty(), "{CLAIM_KEPT}");
    }

    #[cfg(unix)]
    #[test]
    fn a_worktree_whose_terminal_closed_is_removed() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let terminals = fixture.projects.terminals();
        let id = open_terminal(&terminals, &created.root).unwrap();
        terminals.close(id).unwrap();

        fixture.projects.remove(&created.id).unwrap();

        assert!(!created.root.exists());
    }

    /// A refused removal lets go of the worktree, so terminals start there
    /// again.
    #[cfg(unix)]
    #[test]
    fn a_refused_removal_lets_terminals_start_in_the_worktree_again() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let id = fixture.session_in(&created.root);
        let _open = SessionLease::acquire(&fixture.state_dir, id).unwrap();
        let terminals = fixture.projects.terminals();

        let refused = fixture.projects.remove(&created.id);
        let started = open_terminal(&terminals, &created.root);

        assert!(
            matches!(refused, Err(ProjectError::Held { .. })),
            "{refused:?}"
        );
        terminals.close(started.unwrap()).unwrap();
    }

    /// No terminal starts in a worktree while it is being removed, and one
    /// elsewhere starts as ever.
    #[cfg(unix)]
    #[test]
    fn a_terminal_inside_a_worktree_being_removed_is_refused() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let terminals = Arc::new(OnceLock::<Arc<Terminals>>::new());
        let started = Arc::new(Mutex::new(Vec::new()));
        let fixture = fixture.pausing({
            let terminals = Arc::clone(&terminals);
            let started = Arc::clone(&started);
            let main = main.clone();
            move |root| {
                let terminals = terminals.get().unwrap();
                let mut started = started.lock().unwrap();
                started.push(open_terminal(terminals, &root.join(NESTED)));
                started.push(open_terminal(terminals, &main));
            }
        });
        fs::create_dir(created.root.join(NESTED)).unwrap();
        assert!(terminals.set(fixture.projects.terminals()).is_ok());

        fixture.projects.remove(&created.id).unwrap();

        let [inside, elsewhere] =
            <[_; 2]>::try_from(std::mem::take(&mut *started.lock().unwrap())).unwrap();
        terminals.get().unwrap().close(elsewhere.unwrap()).unwrap();
        let refused = inside.unwrap_err();
        assert!(
            matches!(refused, TerminalRefusal::BeingRemoved(_)),
            "{refused}"
        );
        assert_eq!(refused.into_response().status(), StatusCode::CONFLICT);
    }

    /// A terminal starting in a worktree and the worktree's removal, let go
    /// at once, end with exactly one of them refused, whichever comes
    /// second.
    #[cfg(unix)]
    #[test]
    fn a_terminal_start_racing_a_removal_leaves_exactly_one_winner() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let terminals = fixture.projects.terminals();
        let barrier = Barrier::new(2);

        let (started, removed) = thread::scope(|scope| {
            let started = scope.spawn(|| {
                barrier.wait();
                open_terminal(&terminals, &created.root)
            });
            barrier.wait();
            let removed = fixture.projects.remove(&created.id);
            (started.join().unwrap(), removed)
        });

        match (&started, &removed) {
            (
                Ok(id),
                Err(ProjectError::TerminalsOpen {
                    terminals: open, ..
                }),
            ) if *open == [*id] => {
                assert!(created.root.is_dir(), "{REMOVED_UNDER_A_TERMINAL}");
                terminals.close(*id).unwrap();
            }
            (Err(TerminalRefusal::BeingRemoved(_) | TerminalRefusal::NoDirectory(_)), Ok(())) => {
                assert!(terminals.list().is_empty())
            }
            _ => panic!("{started:?} {removed:?}"),
        }
    }

    /// A session saved through a symlink, or in a directory deleted since,
    /// is one the listing cannot place, and still works in the worktree.
    #[cfg(unix)]
    #[test_case(true, true ; "symlink_open")]
    #[test_case(true, false ; "symlink_closed")]
    #[test_case(false, true ; "deleted_directory_open")]
    #[test_case(false, false ; "deleted_directory_closed")]
    fn a_session_the_listing_cannot_place_still_counts_for_its_worktree(
        through_symlink: bool,
        open: bool,
    ) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let cwd = if through_symlink {
            let link = fixture.path(LINK);
            symlink(&created.root, &link).unwrap();
            link
        } else {
            created.root.join(NESTED)
        };
        fs::create_dir_all(&cwd).unwrap();
        let id = fixture.session_in(&cwd);
        if !through_symlink {
            fs::remove_dir(&cwd).unwrap();
        }
        let lease = open.then(|| SessionLease::acquire(&fixture.state_dir, id).unwrap());

        let removed = fixture.projects.remove(&created.id);

        if open {
            assert!(
                matches!(&removed, Err(ProjectError::Held { .. })),
                "{removed:?}"
            );
            assert!(created.root.is_dir());
        } else {
            removed.unwrap();
            assert_eq!(fixture.cwd_of(id), main);
        }
        drop(lease);
    }

    #[test]
    fn a_removal_keeps_its_sessions_leased_and_starts_out_until_they_have_moved() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        fixture.projects.add(&main).unwrap();
        let held = fixture.session_in(&linked);
        let state_dir = fixture.state_dir.clone();
        let host = Arc::clone(&fixture.host);
        let started = Arc::new(Mutex::new(None));
        let started_meanwhile = Arc::clone(&started);
        let fixture = fixture.pausing(move |root| {
            assert!(
                matches!(
                    SessionLease::acquire(&state_dir, held),
                    Err(SessionError::SessionInUse { .. })
                ),
                "{NOT_LEASED}"
            );
            assert_eq!(host.claimed(), [root], "{NOT_CLAIMED}");
            *started_meanwhile.lock().unwrap() = Some(save_session(&state_dir, root, TITLE));
        });

        fixture.projects.remove(&path_id(&linked)).unwrap();

        let started = started.lock().unwrap().unwrap();
        assert_eq!(fixture.cwd_of(held), main);
        assert_eq!(fixture.cwd_of(started), main);
        assert!(fixture.host.claimed().is_empty(), "{CLAIM_KEPT}");
    }

    #[test]
    fn a_second_removal_of_a_worktree_being_removed_is_refused() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let (entered, on_entered) = mpsc::channel();
        let (resume, on_resume) = mpsc::channel();
        let gate = Mutex::new((entered, on_resume));
        let first_in = AtomicBool::new(true);
        let fixture = fixture.pausing(move |_| {
            if first_in.swap(false, Ordering::SeqCst) {
                let gate = gate.lock().unwrap();
                gate.0.send(()).unwrap();
                gate.1.recv_timeout(HEARD_WITHIN).unwrap();
            }
        });

        thread::scope(|scope| {
            let first = scope.spawn(|| fixture.projects.remove(&created.id));
            on_entered.recv_timeout(HEARD_WITHIN).unwrap();
            let second = fixture.projects.remove(&created.id);
            resume.send(()).unwrap();

            assert!(
                matches!(&second, Err(ProjectError::BeingRemoved(_))),
                "{second:?}"
            );
            assert_eq!(second.unwrap_err().status(), StatusCode::CONFLICT);
            first.join().unwrap().unwrap();
        });
        assert!(matches!(
            fixture.projects.remove(&created.id),
            Err(ProjectError::UnknownWorktree(_))
        ));
    }

    #[test]
    fn a_worktree_that_vanishes_during_its_removal_is_not_found() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let fixture = fixture.pausing(|root| fs::remove_dir_all(root).unwrap());

        let error = fixture.projects.remove(&created.id).unwrap_err();

        assert!(matches!(error, ProjectError::UnknownWorktree(_)), "{error}");
        assert_eq!(error.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn an_ephemeral_server_moves_sessions_out_in_its_own_database() {
        let fixture = Fixture::ephemeral();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let id = fixture.session_in(&created.root);

        fixture.projects.remove(&created.id).unwrap();

        assert_eq!(fixture.cwd_of(id), main);
    }

    #[test]
    fn a_move_that_fails_after_removal_is_reported_and_the_next_change_makes_it() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let id = fixture.session_in(&created.root);
        let fixture = fixture.failing(Failing::Move);

        let error = fixture.projects.remove(&created.id).unwrap_err();

        assert!(matches!(error, ProjectError::Unmoved { .. }), "{error}");
        assert_eq!(error.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(error.message().ends_with(LISTING_MOVES_THEM), "{error}");
        assert!(!created.root.exists());
        assert_eq!(fixture.cwd_of(id), created.root);
        fixture
            .projects
            .create(&path_id(&main), Some(OTHER_BRANCH), None)
            .unwrap();
        assert_eq!(fixture.cwd_of(id), main);
    }

    /// A session saved in the worktree's `hooks`, written through `link`
    /// when `through_link`, so once the worktree is gone no path under its
    /// root names it.
    #[cfg(unix)]
    #[test_case(false, false ; "main_checkout")]
    #[test_case(false, true ; "main_checkout_through_a_link")]
    #[test_case(true, false ; "bare_repository")]
    #[test_case(true, true ; "bare_repository_through_a_link")]
    fn sessions_a_removal_could_not_move_move_once_the_projects_are_listed(
        bare: bool,
        through_link: bool,
    ) {
        let fixture = Fixture::new();
        let (destination, linked) = if bare {
            fixture.bare_with_worktree()
        } else {
            let main = fixture.repository(MAIN);
            let linked = fixture.path(LINKED);
            add_worktree(&main, &linked);
            fs::create_dir(linked.join(HOOKS)).unwrap();
            fixture.projects.add(&main).unwrap();
            (main, linked)
        };
        let saved_in = if through_link {
            let link = fixture.path(LINK);
            symlink(&linked, &link).unwrap();
            link
        } else {
            linked.clone()
        };
        let cwd = saved_in.join(HOOKS);
        let id = fixture.session_in(&cwd);
        let state_dir = fixture.state_dir.clone();
        let server = TestServer::start_with_projects(SERVE_LIMITS, |_| {
            projects_of(&state_dir).failing(Failing::Move)
        });
        let (status, body) = signed_in(
            &server,
            Method::DELETE,
            &WORKTREE_PATH.replace("{id}", &path_id(&linked)),
            None,
        );
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert!(!linked.exists());
        assert_eq!(fixture.cwd_of(id), cwd);

        let (status, body) = signed_in(&server, Method::GET, PROJECTS_PATH, None);

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(fixture.cwd_of(id), destination);
    }

    /// A session saved at `link`, a symlink inside the worktree to its
    /// `NESTED`, which the main checkout has too, and not `link`.
    #[cfg(unix)]
    #[test]
    fn a_session_saved_through_a_link_inside_the_worktree_moves_where_the_link_led() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        fs::create_dir(main.join(NESTED)).unwrap();
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        fs::create_dir(linked.join(NESTED)).unwrap();
        let info = main.join(GIT_DIR).join(INFO_DIR);
        fs::create_dir_all(&info).unwrap();
        fs::write(info.join(EXCLUDE_FILE), LINK).unwrap();
        let link = linked.join(LINK);
        symlink(linked.join(NESTED), &link).unwrap();
        fixture.projects.add(&main).unwrap();
        let id = fixture.session_in(&link);
        let state_dir = fixture.state_dir.clone();
        let server = TestServer::start_with_projects(SERVE_LIMITS, |_| {
            projects_of(&state_dir).failing(Failing::Move)
        });
        let (status, body) = signed_in(
            &server,
            Method::DELETE,
            &WORKTREE_PATH.replace("{id}", &path_id(&linked)),
            None,
        );
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert!(!linked.exists());

        let (status, body) = signed_in(&server, Method::GET, PROJECTS_PATH, None);

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(fixture.cwd_of(id), main.join(NESTED));
    }

    /// Git refuses to remove a locked worktree, which a session was saved
    /// in through `link`; the worktree goes later by other means.
    #[cfg(unix)]
    #[test]
    fn a_removal_git_refused_moves_nothing_once_the_worktree_goes_otherwise() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        git(&main, &["worktree", "lock", &linked.to_string_lossy()]);
        fixture.projects.add(&main).unwrap();
        let link = fixture.path(LINK);
        symlink(&linked, &link).unwrap();
        let id = fixture.session_in(&link);

        let error = fixture.projects.remove(&path_id(&linked)).unwrap_err();

        assert_eq!(error.status(), StatusCode::CONFLICT, "{error}");
        git(
            &main,
            &[
                "worktree",
                "remove",
                "--force",
                "--force",
                &linked.to_string_lossy(),
            ],
        );
        fixture.projects.listing().unwrap();
        assert_eq!(fixture.cwd_of(id), link);
    }

    #[test]
    fn a_worktree_that_cannot_be_recorded_first_stays() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        fixture.projects.add(&main).unwrap();
        let id = fixture.session_in(&linked);
        let fixture = fixture.failing(Failing::Record);

        let error = fixture.projects.remove(&path_id(&linked)).unwrap_err();

        assert!(matches!(error, ProjectError::Unrecorded { .. }), "{error}");
        assert_eq!(error.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(linked.is_dir());
        assert_eq!(fixture.cwd_of(id), linked);
    }

    /// Sessions in the worktree's root and in its `hooks`, one of them
    /// saved by another Caudra while the removal runs, all move to the bare
    /// repository itself and none into its own `hooks`.
    #[test]
    fn a_bare_repositorys_worktree_sessions_move_to_the_repository_and_not_inside_it() {
        let fixture = Fixture::new();
        let (bare, linked) = fixture.bare_with_worktree();
        let at_root = fixture.session_in(&linked);
        let in_hooks = fixture.session_in(&linked.join(HOOKS));
        let state_dir = fixture.state_dir.clone();
        let started = Arc::new(Mutex::new(None));
        let started_meanwhile = Arc::clone(&started);
        let fixture = fixture.pausing(move |root| {
            *started_meanwhile.lock().unwrap() =
                Some(save_session(&state_dir, &root.join(HOOKS), TITLE));
        });

        fixture.projects.remove(&path_id(&linked)).unwrap();

        let started = started.lock().unwrap().unwrap();
        for id in [at_root, in_hooks, started] {
            assert_eq!(fixture.cwd_of(id), bare);
        }
    }

    #[test_case(true ; "open")]
    #[test_case(false ; "closed")]
    fn an_ephemeral_server_holds_and_leaves_alone_the_sessions_saved_persistently(open: bool) {
        let fixture = Fixture::ephemeral();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let saved_state = fixture.saved_state();
        let id = save_session(&saved_state, &created.root, TITLE);
        let lease = open.then(|| SessionLease::acquire(&saved_state, id).unwrap());
        let paused_state = saved_state.clone();
        let fixture = fixture.pausing(move |_| {
            assert!(
                matches!(
                    SessionLease::acquire(&paused_state, id),
                    Err(SessionError::SessionInUse { .. })
                ),
                "{NOT_LEASED}"
            );
        });

        let removed = fixture.projects.remove(&created.id);

        if open {
            assert!(
                matches!(&removed, Err(ProjectError::Held { holders, .. }) if *holders == [held(id, TITLE, HeldState::Elsewhere)]),
                "{removed:?}"
            );
            assert!(created.root.is_dir());
        } else {
            removed.unwrap();
            assert!(!created.root.exists());
            assert!(
                SessionLease::acquire(&saved_state, id).is_ok(),
                "{LEASE_KEPT}"
            );
        }
        let saved_cwd = SessionDatabase::open_state(&saved_state)
            .unwrap()
            .local_session_cwd(id)
            .unwrap();
        assert_eq!(saved_cwd.map(PathBuf::from), Some(created.root));
        drop(lease);
    }

    /// A session the host has busy inside the worktree holds it, named,
    /// whether the session database holds nothing of it yet, a lease the
    /// host took, or no lease yet as the host reopens it.
    #[test_case(None, false, NESTED ; "unsaved")]
    #[test_case(Some(TITLE), true, "" ; "saved_and_leased_by_the_host")]
    #[test_case(Some(TITLE), false, "" ; "saved_and_being_reopened")]
    fn a_busy_session_the_host_has_holds_its_worktree(
        saved: Option<&str>,
        leased: bool,
        below: &str,
    ) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let cwd = created.root.join(below);
        let id = saved.map_or_else(SessionId::generate, |title| {
            save_session(&fixture.state_dir, &cwd, title)
        });
        fixture.hosting(id, &cwd, true, leased);

        let error = fixture.projects.remove(&created.id).unwrap_err();

        let expected = held(id, saved.unwrap_or_default(), HeldState::Working);
        assert!(
            matches!(&error, ProjectError::Held { holders, .. } if *holders == [expected]),
            "{error}"
        );
        assert_eq!(error.status(), StatusCode::CONFLICT);
        assert!(created.root.is_dir());
        assert!(fixture.host.closed().is_empty(), "{CLOSED_BUSY}");
        assert!(fixture.host.claimed().is_empty(), "{CLAIM_KEPT}");
        if saved.is_some() {
            assert_eq!(fixture.cwd_of(id), cwd);
        }
        fixture.host.hosts_none();
        fixture.projects.remove(&created.id).unwrap();
    }

    /// The host closes its idle sessions inside the worktree, which then
    /// move out with the rest, whether saved yet or not.
    #[test_case(true ; "saved")]
    #[test_case(false ; "unsaved")]
    fn an_idle_session_the_host_has_closes_and_moves_out(saved: bool) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let id = if saved {
            fixture.session_in(&created.root)
        } else {
            SessionId::generate()
        };
        fixture.hosting(id, &created.root, false, saved);

        fixture.projects.remove(&created.id).unwrap();

        assert_eq!(fixture.host.closed(), [id]);
        assert!(!created.root.exists());
        if saved {
            assert_eq!(fixture.cwd_of(id), main);
        }
    }

    /// A session whose owner moved its tab to the main checkout keeps its
    /// lease, and the removal goes ahead without closing or moving it, the
    /// host told where the main checkout is.
    #[test]
    fn a_session_its_owner_moved_in_place_lets_the_removal_go_ahead() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let id = fixture.session_in(&created.root);
        fixture.hosting(id, &created.root, false, true);
        fixture.host.answers(IdleClose::Moved(vec![id]));

        fixture.projects.remove(&created.id).unwrap();

        assert!(!created.root.exists());
        assert!(fixture.host.closed().is_empty());
        assert_eq!(fixture.host.destinations(), [Some(main)]);
        assert_eq!(fixture.cwd_of(id), created.root);
    }

    /// A bare repository has no checkout for a tab to move into, so the
    /// host is asked to close every session instead.
    #[test]
    fn a_bare_repositorys_removal_moves_no_tab() {
        let fixture = Fixture::new();
        let (_bare, linked) = fixture.bare_with_worktree();

        fixture.projects.remove(&path_id(&linked)).unwrap();

        assert_eq!(fixture.host.destinations(), [None]);
    }

    /// A session of the host's still there once the removal stops waiting
    /// keeps the worktree, and the refusal names it as the host says it is:
    /// busy, though the host's answer saying so came too late, still
    /// stopping, or still open when the host could not say. Any answer but
    /// closed holds the worktree, one naming no session included.
    #[test_case(Some(TITLE), |id| IdleClose::StillClosing(Holders { stopping: vec![id], ..Holders::default() }), HeldState::Stopping ; "still_stopping")]
    #[test_case(None, |id| IdleClose::StillClosing(Holders { stopping: vec![id], ..Holders::default() }), HeldState::Stopping ; "unsaved_still_stopping")]
    #[test_case(Some(TITLE), |id| IdleClose::StillClosing(Holders { working: vec![id], ..Holders::default() }), HeldState::Working ; "busy_said_too_late")]
    #[test_case(Some(TITLE), |id| IdleClose::StillClosing(Holders::open(vec![id])), HeldState::Open ; "unsaid")]
    #[test_case(Some(TITLE), |_| IdleClose::StillClosing(Holders::default()), HeldState::Open ; "still_closing_naming_none")]
    #[test_case(Some(TITLE), |_| IdleClose::Busy(Holders::default()), HeldState::Open ; "busy_naming_none")]
    fn a_session_still_there_once_the_wait_runs_out_keeps_the_worktree(
        saved: Option<&str>,
        answer: fn(SessionId) -> IdleClose,
        state: HeldState,
    ) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let id = saved.map_or_else(SessionId::generate, |title| {
            save_session(&fixture.state_dir, &created.root, title)
        });
        fixture.hosting(id, &created.root, false, true);
        fixture.host.answers(answer(id));

        let error = fixture.projects.remove(&created.id).unwrap_err();

        let expected = held(id, saved.unwrap_or_default(), state);
        assert!(
            matches!(&error, ProjectError::Held { holders, .. } if *holders == [expected]),
            "{error}"
        );
        assert_eq!(error.status(), StatusCode::CONFLICT);
        assert!(created.root.is_dir());
        assert!(fixture.host.claimed().is_empty(), "{CLAIM_KEPT}");
    }

    /// A session of the host's that closed but is still stopping keeps the
    /// worktree however often the removal is tried, named as still
    /// stopping, saved or not, and never as open elsewhere for the lease it
    /// still holds. Once it has stopped, the removal goes ahead.
    #[test_case(Some(TITLE) ; "saved")]
    #[test_case(None ; "unsaved")]
    fn a_session_still_stopping_keeps_the_worktree_until_it_stops(saved: Option<&str>) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let id = saved.map_or_else(SessionId::generate, |title| {
            save_session(&fixture.state_dir, &created.root, title)
        });
        fixture.stopping(id, &created.root);

        let refusals = [(); 2].map(|()| fixture.projects.remove(&created.id).unwrap_err());
        let kept = created.root.is_dir();
        fixture.host.hosts_none();
        fixture.projects.remove(&created.id).unwrap();

        let expected = held(id, saved.unwrap_or_default(), HeldState::Stopping);
        for error in refusals {
            assert!(
                matches!(&error, ProjectError::Held { holders, .. } if *holders == [expected.clone()]),
                "{error}"
            );
        }
        assert!(kept, "{REMOVED_UNDER_A_SESSION}");
        assert!(fixture.host.closed().is_empty(), "{CLOSED_BUSY}");
        assert!(!created.root.exists());
    }

    /// One busy session keeps the worktree and every session of the host's
    /// in it open, and the refusal names only it.
    #[test]
    fn a_busy_session_keeps_the_idle_ones_open_and_alone_is_named() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let idle = fixture.session_in(&created.root);
        let busy = save_session(&fixture.state_dir, &created.root, OTHER_TITLE);
        fixture.hosting(idle, &created.root, false, true);
        fixture.hosting(busy, &created.root, true, true);

        let error = fixture.projects.remove(&created.id).unwrap_err();

        let expected = held(busy, OTHER_TITLE, HeldState::Working);
        assert!(
            matches!(&error, ProjectError::Held { holders, .. } if *holders == [expected]),
            "{error}"
        );
        assert!(fixture.host.closed().is_empty(), "{CLOSED_BUSY}");
        assert!(created.root.is_dir());
    }

    /// A worktree with changes keeps the host's sessions in it open: its
    /// changes are checked before any closes, and again once its sessions
    /// are held, so a change made meanwhile keeps it too.
    #[test_case(true ; "changed_before")]
    #[test_case(false ; "changed_while_held")]
    fn a_changed_worktree_stays(before: bool) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let id = fixture.session_in(&created.root);
        fixture.hosting(id, &created.root, false, true);
        let fixture = if before {
            fs::write(created.root.join(CHANGED), TITLE).unwrap();
            fixture
        } else {
            fixture.pausing(|root| fs::write(root.join(CHANGED), TITLE).unwrap())
        };

        let error = fixture.projects.remove(&created.id).unwrap_err();

        assert!(
            matches!(&error, ProjectError::Dirty { files, more: 0, .. } if *files == [CHANGED]),
            "{error}"
        );
        assert!(created.root.join(CHANGED).exists());
        assert_eq!(fixture.host.closed().is_empty(), before, "{error}");
        assert_eq!(fixture.host.claims_made() == 0, before, "{CLAIMED_DIRTY}");
        assert_eq!(fixture.cwd_of(id), created.root);
    }

    /// A removal the host cannot claim for, that it began stopping under as
    /// it was asked to close, or whose host the stop took once claimed, so
    /// that it lists nothing, is refused by name, and nothing has changed:
    /// a stopping host keeps its sessions until it has stopped.
    #[test_case(FakeHost::stop ; "already_stopping")]
    #[test_case(FakeHost::stops_when_asked ; "stopping_during_the_removal")]
    #[test_case(FakeHost::taken_once_claimed ; "taken_between_the_claim_and_the_listing")]
    fn a_removal_while_the_server_stops_is_refused(stopping: fn(&FakeHost)) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let id = fixture.session_in(&created.root);
        stopping(&fixture.host);

        let error = fixture.projects.remove(&created.id).unwrap_err();

        assert!(matches!(&error, ProjectError::ServerStopping), "{error}");
        assert!(error.to_string().contains(SERVER_STOPPING), "{error}");
        assert_eq!(error.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(created.root.is_dir());
        assert_eq!(fixture.cwd_of(id), created.root);
        assert!(
            SessionLease::acquire(&fixture.state_dir, id).is_ok(),
            "{LEASE_KEPT}"
        );
        assert!(fixture.host.claimed().is_empty(), "{CLAIM_KEPT}");
    }

    /// Every git command creating a worktree, or removing one, may take as
    /// long as its timeout, and the request holds its connection that long,
    /// which a worktree on a named branch tracking an upstream takes in full.
    #[test_case(Some(BRANCH), None, false ; "named_branch")]
    #[test_case(None, None, false ; "generated_branch")]
    #[test_case(Some(BRANCH), Some(UPSTREAM), true ; "tracking_an_upstream")]
    fn every_git_command_of_a_worktree_change_fits_the_time_its_request_holds(
        branch: Option<&str>,
        upstream: Option<&str>,
        takes_it_all: bool,
    ) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        git(&main, &["remote", "add", ORIGIN, HOSTED_URL]);
        advanced(&main, HEAD);
        let added = fixture.projects.add(&main).unwrap();

        let creating = Recording::start();
        let created = fixture
            .projects
            .check_out(&added.id, branch, None, upstream)
            .unwrap()
            .worktree;
        let creation = creating.longest();
        drop(creating);
        let removing = Recording::start();
        fixture.projects.remove(&created.id).unwrap();
        let removal = removing.longest();

        assert!(creation <= WORKTREE_LIFETIME, "{creation:?}");
        assert!(removal <= WORKTREE_LIFETIME, "{removal:?}");
        assert_eq!(creation == WORKTREE_LIFETIME, takes_it_all, "{creation:?}");
    }

    #[test]
    fn a_bare_repository_lists_only_linked_worktrees_and_takes_new_ones() {
        let fixture = Fixture::new();
        let source = fixture.repository(MAIN);
        let bare = fixture.path(BARE);
        git(
            &source,
            &["clone", "--quiet", "--bare", ".", &bare.to_string_lossy()],
        );
        let linked = fixture.path(LINKED);
        add_worktree(&bare, &linked);

        let added = fixture.projects.add(&bare).unwrap();
        let from_linked = fixture.projects.add(&linked).unwrap();
        let created = fixture
            .projects
            .create(&added.id, Some(OTHER_BRANCH), None)
            .unwrap();

        assert_eq!(added.root, bare);
        assert_eq!(from_linked.id, added.id);
        assert_eq!(
            roots_and_main(fixture.projects.worktrees(&added.id).unwrap()),
            [(linked, false), (created.root, false)]
        );
    }

    #[test]
    fn a_submodule_groups_its_linked_worktrees_under_its_own_checkout() {
        let fixture = Fixture::new();
        let library = fixture.repository(LIBRARY);
        let main = fixture.repository(MAIN);
        git(
            &main,
            &[
                "-c",
                ALLOW_FILE_SUBMODULES,
                "submodule",
                "add",
                "--quiet",
                &library.to_string_lossy(),
                SUBMODULE,
            ],
        );
        let submodule = main.join(SUBMODULE);
        let linked = fixture.path(LINKED);
        add_worktree(&submodule, &linked);

        let project = fixture.projects.add(&linked).unwrap();

        assert_eq!(project.root, submodule);
        assert_eq!(
            roots_and_main(project.worktrees.unwrap()),
            [(submodule, true), (linked, false)]
        );
    }

    #[test_case(2, "f00, f01" ; "all_named")]
    #[test_case(NAMED + 2, "f00, f01, f02, f03, f04, f05, f06, f07, f08, f09 and 2 more" ; "rest_counted")]
    fn a_refusal_names_the_first_changed_files_and_counts_the_rest(count: usize, named: &str) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let changed: Vec<String> = (0..count).map(|index| format!("f{index:02}")).collect();
        for file in &changed {
            fs::write(created.root.join(file), TITLE).unwrap();
        }

        let error = fixture.projects.remove(&created.id).unwrap_err();

        assert!(
            matches!(
                &error,
                ProjectError::Dirty { files, more, .. }
                    if *files == changed[..count.min(NAMED)] && *more == count.saturating_sub(NAMED)
            ),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            format!(
                "worktree {BRANCH} has uncommitted changes: {named}. Commit, stash or discard them first"
            )
        );
    }

    #[test]
    fn a_held_refusal_says_what_each_session_is_doing() {
        let [working, stopping, open, elsewhere] = [(); 4].map(|()| SessionId::generate());
        let error = ProjectError::Held {
            subject: Subject::Worktree,
            name: BRANCH.to_owned(),
            holders: vec![
                held(working, TITLE, HeldState::Working),
                held(stopping, "", HeldState::Stopping),
                held(open, OTHER_TITLE, HeldState::Open),
                held(elsewhere, PLAIN, HeldState::Elsewhere),
            ],
        };

        assert_eq!(
            error.to_string(),
            format!(
                "worktree {BRANCH} has a session open: \"{TITLE}\" ({working}), {stopping} {STILL_STOPPING}, \"{OTHER_TITLE}\" ({open}) {STILL_OPEN}, \"{PLAIN}\" ({elsewhere}). Let the turns finish, or close the sessions, first"
            )
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_refusal_names_an_odd_file_on_one_line() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        fs::write(created.root.join(ODD_FILE), TITLE).unwrap();

        let error = fixture.projects.remove(&created.id).unwrap_err();

        assert_eq!(
            error.message(),
            format!(
                "worktree {BRANCH} has uncommitted changes: {SHOWN_ODD_FILE}. Commit, stash or discard them first"
            )
        );
    }

    #[test]
    fn a_refusal_names_open_sessions_without_controls_and_counts_the_rest() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let _open: Vec<SessionLease> = (0..NAMED + 2)
            .map(|_| {
                let id = save_session(&fixture.state_dir, &created.root, EVIL_TITLE);
                SessionLease::acquire(&fixture.state_dir, id).unwrap()
            })
            .collect();

        let error = fixture.projects.remove(&created.id).unwrap_err();

        let message = error.message();
        assert!(
            matches!(&error, ProjectError::Held { holders, .. } if holders.len() == NAMED + 2),
            "{message}"
        );
        assert_eq!(
            message.matches(SHOWN_EVIL_TITLE).count(),
            NAMED,
            "{message}"
        );
        assert!(message.ends_with(COUNTED_REST), "{message}");
    }

    #[test_case(Some("-delete"), None ; "option_like_branch")]
    #[test_case(Some(UNUSABLE_BRANCH), None ; "unusable_branch")]
    #[test_case(None, Some("no-such-revision") ; "unknown_base")]
    fn a_branch_or_base_git_refuses_is_a_bad_request(branch: Option<&str>, base: Option<&str>) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let added = fixture.projects.add(&main).unwrap();

        let error = fixture
            .projects
            .create(&added.id, branch, base)
            .unwrap_err();

        assert_eq!(error.status(), StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(fixture.projects.worktrees(&added.id).unwrap().len(), 1);
    }

    /// A creation that fails because of the request, the repository, or git.
    enum Failure {
        UnreadableConfig,
        UnusableBranch,
        ControlInBranch,
        NoCommitYet,
        BranchInUse,
    }

    impl Failure {
        /// Adds a project whose creation fails this way to `projects`, and
        /// names the branch to ask for.
        fn project(&self, fixture: &Fixture, projects: &Projects) -> (String, &'static str) {
            let root = match self {
                Self::NoCommitYet => {
                    let root = fixture.path(MAIN);
                    fs::create_dir(&root).unwrap();
                    git(&root, &["init", "--quiet"]);
                    root
                }
                _ => fixture.repository(MAIN),
            };
            let id = projects.add(&root).unwrap().id;
            let branch = match self {
                Self::UnreadableConfig => {
                    let mut config = fs::OpenOptions::new()
                        .append(true)
                        .open(root.join(GIT_DIR).join(CONFIG_FILE))
                        .unwrap();
                    config.write_all(BROKEN_CONFIG.as_bytes()).unwrap();
                    BRANCH
                }
                Self::UnusableBranch => UNUSABLE_BRANCH,
                Self::ControlInBranch => CONTROL_BRANCH,
                Self::NoCommitYet => BRANCH,
                Self::BranchInUse => MAIN,
            };
            (id, branch)
        }
    }

    #[test_case(Failure::UnreadableConfig, StatusCode::INTERNAL_SERVER_ERROR ; "unreadable_config")]
    #[test_case(Failure::UnusableBranch, StatusCode::BAD_REQUEST ; "unusable_branch")]
    #[test_case(Failure::ControlInBranch, StatusCode::BAD_REQUEST ; "control_in_branch")]
    #[test_case(Failure::NoCommitYet, StatusCode::CONFLICT ; "no_commit_yet")]
    #[test_case(Failure::BranchInUse, StatusCode::CONFLICT ; "branch_in_use")]
    fn a_failed_creation_answers_for_what_failed(failure: Failure, status: StatusCode) {
        let fixture = Fixture::new();
        let (id, branch) = failure.project(&fixture, &fixture.projects);

        let error = fixture
            .projects
            .create(&id, Some(branch), None)
            .unwrap_err();

        assert_eq!(error.status(), status, "{error}");
    }

    #[test_case(Failure::UnreadableConfig, StatusCode::INTERNAL_SERVER_ERROR ; "unreadable_config")]
    #[test_case(Failure::UnusableBranch, StatusCode::BAD_REQUEST ; "unusable_branch")]
    #[test_case(Failure::ControlInBranch, StatusCode::BAD_REQUEST ; "control_in_branch")]
    #[test_case(Failure::NoCommitYet, StatusCode::CONFLICT ; "no_commit_yet")]
    #[test_case(Failure::BranchInUse, StatusCode::CONFLICT ; "branch_in_use")]
    fn a_failed_creation_answers_for_what_failed_over_the_api(
        failure: Failure,
        status: StatusCode,
    ) {
        let fixture = Fixture::new();
        let mut created = None;
        let server = TestServer::start_with_projects(SERVE_LIMITS, |state_dir| {
            let projects = projects_of(state_dir);
            created = Some(failure.project(&fixture, &projects));
            projects
        });
        let (id, branch) = created.unwrap();

        let (answered, body) = signed_in(
            &server,
            Method::POST,
            &PROJECT_WORKTREES_PATH.replace("{id}", &id),
            Some(json!({ BRANCH_FIELD: branch })),
        );

        assert_eq!(answered, status, "{body}");
    }

    /// `check-ref-format` failing to read the repository, rather than
    /// refusing the name, is the server's fault.
    #[test]
    fn a_branch_name_git_could_not_check_is_the_servers_fault() {
        let fixture = Fixture::new();
        let root = fixture.repository(MAIN);
        fs::write(root.join(GIT_DIR).join(CONFIG_FILE), BROKEN_CONFIG).unwrap();
        let error = Git::new(&root).branch_name(BRANCH).unwrap_err();

        let status = worktree_status(&WorktreeError::Git(error));

        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn a_worktree_directory_that_cannot_be_made_is_the_servers_fault() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let blocker = fixture.path(BLOCKER);
        fs::write(&blocker, TITLE).unwrap();
        let projects = Projects::new(
            fixture.state_dir.clone(),
            Backend::git(Some(blocker.join(NESTED))),
            Arc::clone(&fixture.host) as Arc<dyn HostSessions>,
        );
        let added = projects.add(&main).unwrap();

        let error = projects.create(&added.id, Some(BRANCH), None).unwrap_err();

        assert_eq!(error.status(), StatusCode::INTERNAL_SERVER_ERROR, "{error}");
    }

    #[test]
    fn adding_a_project_and_creating_a_worktree_tell_the_projects_changed() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let mut changes = fixture.projects.changes().subscribe();

        fixture.projects.add(&main).unwrap();
        assert!(changes.has_changed().unwrap());
        let added = changes.borrow_and_update().projects;
        fixture.create(&main, None);

        assert!(changes.borrow().projects > added);
    }

    #[test]
    fn a_branch_switched_outside_the_server_tells_the_projects_changed() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        fixture.projects.add(&main).unwrap();
        let mut changes = fixture.projects.changes().subscribe();
        changes.borrow_and_update();

        git(&linked, &["switch", "--quiet", "--create", OTHER_BRANCH]);

        let runtime = Builder::new_current_thread().enable_time().build().unwrap();
        runtime
            .block_on(async { time::timeout(SWITCH_TOLD_WITHIN, changes.changed()).await })
            .expect(SWITCH_NEVER_TOLD)
            .unwrap();
        let branches: Vec<_> = fixture
            .only_project()
            .worktrees
            .unwrap()
            .into_iter()
            .map(|worktree| worktree.branch)
            .collect();
        assert_eq!(branches, [Some(MAIN.into()), Some(OTHER_BRANCH.into())]);
    }

    /// Leaves in the spool what a session's hook writes once `git worktree
    /// add` filled `linked`, as `created` says.
    fn credit(state_dir: &StateDir, session: SessionId, main: &Path, linked: &Path, created: u64) {
        OriginSpool::new(state_dir)
            .write(&[SpoolEvent::WorktreeAdded {
                session,
                repository: main.join(GIT_DIR),
                root: linked.to_path_buf(),
                created,
                added_in: Some(main.join(MAKER_DIR)),
            }])
            .unwrap();
    }

    fn origins(projects: &Projects) -> Vec<Option<WorktreeOrigin>> {
        let mut listed = projects.list().unwrap();
        assert_eq!(listed.len(), 1, "{listed:?}");
        listed
            .remove(0)
            .worktrees
            .unwrap()
            .into_iter()
            .map(|worktree| worktree.origin)
            .collect()
    }

    #[test_case(true ; "shown")]
    #[test_case(false ; "hidden")]
    fn a_worktree_a_session_added_names_it_while_the_session_list_shows_it(shown: bool) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        let maker = fixture.session_in(&main);
        let (host, _detaches) = Echo::new();
        host.show_only(shown.then_some(maker));
        let projects = Projects::new(fixture.state_dir.clone(), Backend::git(None), host);
        projects.add(&main).unwrap();

        credit(&fixture.state_dir, maker, &main, &linked, now_epoch());

        let named = shown.then(|| WorktreeOrigin {
            session: maker,
            title: TITLE.to_owned(),
            cwd: main.to_string_lossy().into_owned(),
            added_in: main.join(MAKER_DIR).to_string_lossy().into_owned(),
        });
        assert_eq!(origins(&projects), [None, named], "{UNCREDITED}");
    }

    #[test]
    fn a_worktree_git_added_again_after_its_session_did_names_nobody() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        let maker = fixture.session_in(&main);
        fixture.projects.add(&main).unwrap();

        credit(
            &fixture.state_dir,
            maker,
            &main,
            &linked,
            now_epoch() - ADDED_AGAIN_AFTER,
        );

        assert_eq!(origins(&fixture.projects), [None, None], "{STALE_CREDIT}");
    }

    #[test]
    fn a_session_crediting_a_worktree_tells_the_projects_changed() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        let maker = fixture.session_in(&main);
        fs::create_dir_all(OriginSpool::new(&fixture.state_dir).pending()).unwrap();
        fixture.projects.add(&main).unwrap();
        fixture.projects.list().unwrap();
        let mut changes = fixture.projects.changes().subscribe();
        changes.borrow_and_update();

        credit(&fixture.state_dir, maker, &main, &linked, now_epoch());

        let runtime = Builder::new_current_thread().enable_time().build().unwrap();
        runtime
            .block_on(async { time::timeout(SWITCH_TOLD_WITHIN, changes.changed()).await })
            .expect(CREDIT_NEVER_TOLD)
            .unwrap();
    }

    #[test]
    fn the_main_checkout_is_never_removed() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        fixture.projects.add(&main).unwrap();

        let error = fixture.projects.remove(&path_id(&main)).unwrap_err();

        assert!(matches!(error, ProjectError::MainCheckout(root) if root == main));
        assert!(main.is_dir());
    }

    /// A TUI host removes a worktree once its tabs there left, and refuses
    /// one holding a session it does not show as it refuses one it never
    /// listed.
    #[test_case(false; "no_hidden_sessions")]
    #[test_case(true; "hidden_sessions")]
    fn restricted_worktree_removal_refuses_only_as_unknown(hidden: bool) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        let (host, _detaches) = Echo::new();
        host.show_only([]);
        let server = TestServer::start_hosting(host.clone(), |state_dir| {
            if hidden {
                save_session(state_dir, &linked, EVIL_TITLE);
            }
            let projects = Projects::new(state_dir.clone(), Backend::git(None), host);
            projects.add(&main).unwrap();
            projects
        });
        let removal = |id: &str| {
            signed_in(
                &server,
                Method::DELETE,
                &WORKTREE_PATH.replace("{id}", id),
                None,
            )
        };

        let foreign = path_id(Path::new(FOREIGN));
        let (status, body) = removal(&foreign);
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(
            body.trim(),
            ProjectError::UnknownWorktree(foreign).message()
        );
        let (status, body) = removal(&path_id(&linked));

        if hidden {
            assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
            let unknown = ProjectError::UnknownWorktree(path_id(&linked));
            assert_eq!(body.trim(), unknown.message());
            assert!(linked.is_dir());
        } else {
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
            assert!(!linked.exists());
        }
    }

    /// A TUI host's removal that stopped once git removed the worktree, its
    /// tab there closed and no longer shown, moves the session on the next
    /// listing, as the removal recorded it leaving.
    #[test]
    fn a_tui_removal_cut_short_after_git_moves_its_vacated_session_on_the_next_listing() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        let id = fixture.session_in(&linked);
        let (host, _detaches) = Echo::new();
        host.show_only([id]);
        let state_dir = fixture.state_dir.clone();
        let server = TestServer::start_hosting(host.clone(), |_| {
            let projects =
                Projects::new(state_dir, Backend::git(None), host.clone()).failing(Failing::Move);
            projects.add(&main).unwrap();
            projects
        });
        let (status, body) = signed_in(
            &server,
            Method::DELETE,
            &WORKTREE_PATH.replace("{id}", &path_id(&linked)),
            None,
        );
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert!(!linked.exists());
        assert_eq!(fixture.cwd_of(id), linked);
        host.show_only([]);

        let (status, body) = signed_in(&server, Method::GET, PROJECTS_PATH, None);

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(fixture.cwd_of(id), main);
    }

    #[test]
    fn restricted_worktree_creation_reconciles_only_visible_sessions() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let (host, _detaches) = Echo::new();
        let mut saved = None;
        let server = TestServer::start_hosting(host.clone(), |state_dir| {
            let projects = Projects::new(
                state_dir.clone(),
                Backend::git(Some(fixture.path(LINKED))),
                host.clone(),
            );
            let project = projects.add(&main).unwrap();
            let created = projects.create(&project.id, Some(BRANCH), None).unwrap();
            let visible = save_session(state_dir, &created.root, TITLE);
            let hidden = save_session(state_dir, &created.root, OTHER_TITLE);
            git(
                &main,
                &["worktree", "remove", created.root.to_str().unwrap()],
            );
            host.show_only([visible]);
            saved = Some((visible, hidden, created.root));
            projects
        });
        let (visible, hidden, removed) = saved.unwrap();
        let (status, body) = signed_in(
            &server,
            Method::POST,
            &PROJECT_WORKTREES_PATH.replace("{id}", &path_id(&main)),
            Some(json!({"branch": OTHER_BRANCH})),
        );
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let database = SessionDatabase::open_state(&server.state_dir).unwrap();
        assert_eq!(
            database.local_session_cwd(visible).unwrap().as_deref(),
            main.to_str()
        );
        assert_eq!(
            database.local_session_cwd(hidden).unwrap().as_deref(),
            removed.to_str()
        );

        worktrees::reconcile_removed(&server.state_dir).unwrap();
        assert_eq!(
            database.local_session_cwd(hidden).unwrap().as_deref(),
            main.to_str()
        );
    }

    #[test_case(false; "main_checkout")]
    #[test_case(true; "linked_checkout")]
    fn restricted_worktree_pages_hide_other_sessions(linked_page: bool) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        let cwd = if linked_page { &linked } else { &main };
        let (host, _detaches) = Echo::new();
        let mut visible = None;
        let server = TestServer::start_hosting(host.clone(), |state_dir| {
            let id = save_session(state_dir, cwd, TITLE);
            save_session(state_dir, cwd, OTHER_TITLE);
            host.show_only([id]);
            visible = Some(id);
            let projects = Projects::new(state_dir.clone(), Backend::git(None), host);
            projects.add(&main).unwrap();
            projects
        });
        let route = if linked_page {
            WORKTREE_SESSIONS_PATH
        } else {
            PROJECT_SESSIONS_PATH
        };
        let path = route.replace("{id}", &path_id(cwd));
        let (status, body) = signed_in(&server, Method::GET, &path, None);
        assert_eq!(status, StatusCode::OK, "{body}");
        let page: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(page[SESSIONS_FIELD].as_array().unwrap().len(), 1);
        assert_eq!(
            page[SESSIONS_FIELD][0][ID_FIELD],
            SessionRef::from(visible.unwrap()).to_string()
        );
        assert!(!body.contains(OTHER_TITLE));
    }

    #[test]
    fn a_directory_outside_git_shows_without_worktrees() {
        let fixture = Fixture::new();
        let notes = fixture.path(NOT_GIT);
        fs::create_dir(&notes).unwrap();
        let id = fixture.session_in(&notes);

        let added = fixture.projects.add(&notes).unwrap();

        assert_eq!(added.worktrees, None);
        assert_eq!(
            added
                .sessions
                .iter()
                .map(|session| session.id)
                .collect::<Vec<_>>(),
            [id]
        );
        assert!(matches!(
            fixture.projects.worktrees(&added.id),
            Err(ProjectError::NotARepository(_))
        ));
        assert!(matches!(
            fixture.projects.create(&added.id, None, None),
            Err(ProjectError::NotARepository(_))
        ));
    }

    #[test_case(None, Reach::Tree ; "no_home")]
    #[test_case(Some(NOT_GIT), Reach::Top ; "the_home_folder")]
    #[test_case(Some(HOME_IN_NOT_GIT), Reach::Top ; "a_folder_above_home")]
    #[test_case(Some(WORK_FOLDER), Reach::Tree ; "a_folder_beside_home")]
    fn a_directory_outside_git_is_browsable_by_its_id(home: Option<&str>, reach: Reach) {
        let fixture = Fixture::new();
        let notes = fixture.path(NOT_GIT);
        fs::create_dir_all(fixture.path(HOME_IN_NOT_GIT)).unwrap();
        fs::create_dir_all(fixture.path(WORK_FOLDER)).unwrap();
        let added = fixture.projects.add(&notes).unwrap();

        let browsed = fixture
            .projects
            .browsable_within(&added.id, home.map(|home| fixture.path(home)))
            .unwrap();

        assert_eq!(browsed, (added.root, reach));
        assert!(matches!(
            fixture
                .projects
                .browsable(&path_id(&fixture.path(WORK_FOLDER))),
            Err(ProjectError::UnknownWorktree(_))
        ));
    }

    /// Git runs with its messages in C, and names outside ASCII still pass
    /// whole.
    #[test_case(PLAIN, BRANCH ; "plain")]
    #[test_case("my project", BRANCH ; "spaces")]
    #[test_case("projét ünï 項目", UNICODE_BRANCH ; "unicode")]
    #[test_case(ODD_NAME, UNICODE_BRANCH ; "spaces_and_unicode")]
    fn a_project_at_an_odd_path_is_added_branched_and_pruned(name: &str, branch: &str) {
        let fixture = Fixture::new();
        let main = fixture.repository(name);

        let added = fixture.projects.add(&main).unwrap();
        let created = fixture.create(&main, Some(branch));
        let listed = fixture.projects.worktrees(&added.id).unwrap();
        fixture.projects.remove(&created.id).unwrap();

        assert_eq!(added.root, main);
        assert_eq!(added.name, name);
        assert_eq!(created.branch.as_deref(), Some(branch));
        assert_eq!(listed[1], created);
        assert!(!created.root.exists());
        assert!(has_branch(&main, branch));
        assert_eq!(fixture.projects.worktrees(&added.id).unwrap().len(), 1);
    }

    #[test]
    fn added_projects_outlive_the_server_and_a_worktree_adds_its_main_checkout() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        fixture.projects.add(&linked).unwrap();

        let restarted = projects_of(&fixture.state_dir);

        let roots: Vec<_> = restarted
            .list()
            .unwrap()
            .into_iter()
            .map(|project| project.root)
            .collect();
        assert_eq!(roots, [main]);
    }

    #[test]
    fn an_added_project_leaves_the_list_once_removed_until_added_again() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let added = fixture.projects.add(&main).unwrap();
        let mut changes = fixture.projects.changes().subscribe();
        changes.borrow_and_update();

        fixture.projects.remove_project(&added.id).unwrap();

        assert!(changes.has_changed().unwrap());
        assert!(
            fixture.projects.list().unwrap().is_empty(),
            "{STILL_LISTED}"
        );
        assert!(
            projects_of(&fixture.state_dir).list().unwrap().is_empty(),
            "{STILL_LISTED}"
        );
        assert!(main.join(TRACKED).is_file());
        fixture.projects.add(&main).unwrap();
        assert_eq!(fixture.only_project().root, main);
    }

    /// A new project that `folder` is bound to.
    fn bind_new(fixture: &Fixture, folder: &Path) -> ProjectId {
        let state = fixture.saved_state();
        let project = SessionDatabase::open_state(&state)
            .unwrap()
            .project_registry()
            .create(NOT_GIT, ProjectKind::Folder, LOCAL_NODE, false)
            .unwrap()
            .id;
        bind(&state, folder, project, DecidedBy::Operator).unwrap();
        project
    }

    /// A listed folder and the project it is bound to.
    fn bound_folder(fixture: &Fixture) -> (PathBuf, ProjectId) {
        let root = fixture.path(NOT_GIT);
        fs::create_dir(&root).unwrap();
        fixture.projects.add(&root).unwrap();
        let project = bind_new(fixture, &root);
        (root, project)
    }

    /// A listed bare repository and the project its worktree is bound to.
    fn bound_bare(fixture: &Fixture) -> (PathBuf, ProjectId) {
        let (bare, linked) = fixture.bare_with_worktree();
        let project = bind_new(fixture, &linked);
        (bare, project)
    }

    /// [`bound_bare`] with a `.git` file beside the repository naming it.
    fn bound_bare_beside_its_git_file(fixture: &Fixture) -> (PathBuf, ProjectId) {
        let bound = bound_bare(fixture);
        fs::write(fixture.path(GIT_DIR), format!("gitdir: ./{BARE}\n")).unwrap();
        bound
    }

    #[test_case(Fixture::new, bound_folder ; "a_lasting_server")]
    #[test_case(Fixture::ephemeral, bound_folder ; "an_ephemeral_server")]
    #[test_case(Fixture::new, bound_bare ; "a_bare_repository")]
    #[test_case(Fixture::new, bound_bare_beside_its_git_file ; "a_bare_repository_beside_its_git_file")]
    fn projects_name_their_spaces_only_when_there_are_two(
        fixture: fn() -> Fixture,
        bound: fn(&Fixture) -> (PathBuf, ProjectId),
    ) {
        let fixture = fixture();
        let (bound, project) = bound(&fixture);
        let unbound = fixture.repository(LIBRARY);
        fixture.projects.add(&unbound).unwrap();
        let database = SessionDatabase::open_state(&fixture.saved_state()).unwrap();
        let (spaces, item) = (database.spaces(), project.to_string());
        let named = |of_bound: &[SpaceId]| {
            let listed: HashMap<_, _> = (fixture.projects.list().unwrap().into_iter())
                .map(|project| (project.root, (project.spaces, project.project_id)))
                .collect();
            let id = (!of_bound.is_empty()).then_some(project);
            assert_eq!(listed[&bound], (of_bound.to_vec(), id));
            assert_eq!(listed[&unbound], (Vec::new(), None));
        };

        spaces.changed(GENERAL, |general| {
            general.limits.effort = Some(EFFORT.into());
        });
        named(&[]);
        let [other, home] = [OTHER_SPACE, SPACE].map(|name| spaces.made(name));
        named(&[GENERAL]);
        spaces
            .set_home(ItemKind::Project, &item, home, SPACES_ACTOR)
            .unwrap();
        let access = Some(Access::Use);
        spaces
            .share(ItemKind::Project, &item, other, access, SPACES_ACTOR)
            .unwrap();
        named(&[home, other]);
    }

    #[test]
    fn projects_stay_in_their_spaces_while_the_store_cannot_be_read() {
        let fixture = Fixture::new();
        let (root, _) = bound_folder(&fixture);
        fixture.session_in(&root);
        let state = fixture.saved_state();
        let database = SessionDatabase::open_state(&state).unwrap();
        database.spaces().made(SPACE);
        let listed = || {
            let project = fixture.only_project();
            (project.spaces, project.sessions[0].space)
        };
        let undecided = Some(None);
        assert_eq!(listed(), (vec![GENERAL], undecided));

        hide_spaces(&state);

        assert_eq!(listed(), (vec![GENERAL], undecided));
    }

    /// Someone who never used spaces reads a project byte for byte as it was
    /// before there were any.
    #[test]
    fn a_project_is_listed_as_before_while_nobody_uses_spaces() {
        let fixture = Fixture::new();
        let (root, _) = bound_folder(&fixture);

        let listed = serde_json::to_string(&fixture.projects.listing().unwrap()).unwrap();

        let (id, root) = (path_id(&root), json!(root));
        assert_eq!(
            listed,
            format!(
                r#"[{{"id":"{id}","root":{root},"name":"notes","worktrees":null,"sessions":[]}}]"#
            )
        );
    }

    #[test_case(None, true ; "a_repository")]
    #[test_case(Some(NESTED), true ; "a_folder_inside_a_repository")]
    #[test_case(None, false ; "a_plain_folder")]
    fn a_first_server_adds_the_project_it_starts_in(inside: Option<&str>, repository: bool) {
        let fixture = Fixture::new();
        let root = if repository {
            fixture.repository(MAIN)
        } else {
            let plain = fixture.path(PLAIN);
            fs::create_dir(&plain).unwrap();
            plain
        };
        let folder = inside.map_or_else(|| root.clone(), |inside| root.join(inside));
        fs::create_dir_all(&folder).unwrap();

        let adopted = fixture.projects.adopt_first_within(&folder, None).unwrap();

        assert_eq!(adopted, Some(root.clone()));
        assert_eq!(fixture.only_project().root, root);
    }

    #[test_case(false ; "another_project_listed")]
    #[test_case(true ; "a_project_removed")]
    fn a_server_that_had_a_project_adds_none(removed: bool) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let added = fixture.projects.add(&main).unwrap();
        if removed {
            fixture.projects.remove_project(&added.id).unwrap();
        }
        let plain = fixture.path(PLAIN);
        fs::create_dir(&plain).unwrap();

        let adopted = fixture.projects.adopt_first_within(&plain, None).unwrap();

        assert_eq!(adopted, None);
        let roots: Vec<PathBuf> = fixture
            .projects
            .list()
            .unwrap()
            .into_iter()
            .map(|project| project.root)
            .collect();
        assert_eq!(roots, if removed { Vec::new() } else { vec![main] });
    }

    #[test_case(None ; "the_home_folder")]
    #[test_case(Some(NESTED) ; "a_folder_of_a_repository_at_home")]
    fn a_server_started_at_home_adds_none(inside: Option<&str>) {
        let fixture = Fixture::new();
        let home = fixture.repository(MAIN);
        let folder = inside.map_or_else(|| home.clone(), |inside| home.join(inside));
        fs::create_dir_all(&folder).unwrap();

        let adopted = fixture
            .projects
            .adopt_first_within(&folder, Some(home))
            .unwrap();

        assert_eq!(adopted, None);
        assert!(
            fixture.projects.list().unwrap().is_empty(),
            "{STILL_LISTED}"
        );
    }

    #[test]
    fn a_server_started_at_the_file_system_root_adds_none() {
        let fixture = Fixture::new();
        let temp = fixture.path(PLAIN);
        let root = temp.ancestors().last().unwrap();

        let adopted = fixture.projects.adopt_first_within(root, None).unwrap();

        assert_eq!(adopted, None);
    }

    #[test]
    fn a_server_started_outside_the_roots_adds_none() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.path(ALLOWED)).unwrap();
        fs::create_dir(fixture.path(OUTSIDE)).unwrap();
        let projects = within(&fixture, &[ALLOWED]);

        let adopted = projects
            .adopt_first_within(&fixture.path(OUTSIDE), None)
            .unwrap();

        assert_eq!(adopted, None);
        assert!(projects.list().unwrap().is_empty(), "{STILL_LISTED}");
    }

    fn saved_again(fixture: &Fixture, id: SessionId, _: &Path) {
        let mut session = TestSession::load(id, &fixture.state_dir).unwrap();
        session.updated_at = now_epoch() + 1;
        SessionDatabase::open(&fixture.state_dir)
            .unwrap()
            .save(&session, None)
            .unwrap();
    }

    fn unarchived(fixture: &Fixture, id: SessionId, _: &Path) {
        SessionDatabase::open_state(&fixture.state_dir)
            .unwrap()
            .set_archived(id, false)
            .unwrap();
    }

    fn opened(fixture: &Fixture, _: SessionId, cwd: &Path) {
        fixture.hosting(SessionId::generate(), cwd, false, false);
    }

    /// Removing a project archives the sessions of every checkout and hides
    /// it, until a session in any of its checkouts is saved after the
    /// removal, is unarchived, or is open on the server.
    #[test_case(saved_again ; "saved_after_the_removal")]
    #[test_case(unarchived ; "unarchived")]
    #[test_case(opened ; "open_on_the_server")]
    fn a_removed_project_comes_back_once_used_again(used_again: fn(&Fixture, SessionId, &Path)) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        let in_main = fixture.session_in(&main);
        let in_linked = fixture.session_in(&linked);

        fixture.projects.remove_project(&path_id(&main)).unwrap();

        assert!(fixture.archived(in_main), "{NOT_ARCHIVED}");
        assert!(fixture.archived(in_linked), "{NOT_ARCHIVED}");
        assert!(
            fixture.projects.list().unwrap().is_empty(),
            "{STILL_LISTED}"
        );
        assert!(linked.is_dir());
        used_again(&fixture, in_linked, &linked);
        assert_eq!(fixture.only_project().root, main);
    }

    /// A session busy on the server, or open in another Caudra, refuses
    /// the removal, which names it and leaves everything as it was.
    #[test_case(true ; "busy_on_the_server")]
    #[test_case(false ; "open_elsewhere")]
    fn a_project_with_an_open_session_stays_and_the_refusal_names_it(hosted: bool) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let id = fixture.session_in(&main);
        let idle = fixture.session_in(&main);
        let (_elsewhere, state) = if hosted {
            fixture.hosting(id, &main, true, true);
            (None, HeldState::Working)
        } else {
            (
                Some(SessionLease::acquire(&fixture.state_dir, id).unwrap()),
                HeldState::Elsewhere,
            )
        };

        let error = fixture
            .projects
            .remove_project(&path_id(&main))
            .unwrap_err();

        assert!(
            matches!(
                &error,
                ProjectError::Held { subject: Subject::Project, holders, .. }
                    if *holders == [held(id, TITLE, state)]
            ),
            "{error}"
        );
        assert!(
            error
                .to_string()
                .starts_with(&format!("project {MAIN} has a session open")),
            "{error}"
        );
        assert_eq!(error.status(), StatusCode::CONFLICT);
        assert!(!fixture.archived(id), "{ARCHIVED_ON_REFUSAL}");
        assert!(!fixture.archived(idle), "{ARCHIVED_ON_REFUSAL}");
        assert_eq!(fixture.only_project().root, main);
        assert!(fixture.host.closed().is_empty(), "{CLOSED_BUSY}");
        assert!(fixture.host.claimed().is_empty(), "{CLAIM_KEPT}");
        assert!(
            SessionLease::acquire(&fixture.state_dir, idle).is_ok(),
            "{LEASE_KEPT}"
        );
    }

    /// The host's idle sessions in the project close, and so do the
    /// server's terminals in any of its checkouts, while one elsewhere runs
    /// on.
    #[cfg(unix)]
    #[test]
    fn removing_a_project_closes_its_idle_sessions_and_terminals() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        let elsewhere = fixture.repository(LIBRARY);
        let id = fixture.session_in(&main);
        fixture.hosting(id, &main, false, true);
        let terminals = fixture.projects.terminals();
        open_terminal(&terminals, &linked).unwrap();
        let kept = open_terminal(&terminals, &elsewhere).unwrap();

        fixture.projects.remove_project(&path_id(&main)).unwrap();
        let running: Vec<TerminalId> = terminals.list().into_iter().map(|info| info.id).collect();
        terminals.close(kept).unwrap();

        assert_eq!(fixture.host.closed(), [id]);
        assert!(fixture.archived(id), "{NOT_ARCHIVED}");
        assert_eq!(running, [kept]);
        assert!(fixture.host.claimed().is_empty(), "{CLAIM_KEPT}");
    }

    /// A folder that holds other projects, as a home folder does, takes
    /// only its own sessions and terminals with it, and those whose
    /// directory is gone, while the projects inside it stay as they were.
    #[cfg(unix)]
    #[test]
    fn removing_a_project_leaves_the_projects_inside_it_alone() {
        let fixture = Fixture::new();
        let parent = fixture.path(MACHINE);
        fs::create_dir(&parent).unwrap();
        let inner = fixture.repository(INNER_REPOSITORY);
        fixture.projects.add(&parent).unwrap();
        let own = fixture.session_in(&parent);
        let gone = fixture.session_in(&parent.join(GONE_FOLDER));
        let inner_saved = fixture.session_in(&inner);
        let inner_folder = inner.join(NESTED);
        fs::create_dir(&inner_folder).unwrap();
        fixture.hosting(own, &parent, false, true);
        fixture.hosting(SessionId::generate(), &inner_folder, false, true);
        let terminals = fixture.projects.terminals();
        open_terminal(&terminals, &parent).unwrap();
        let kept = open_terminal(&terminals, &inner).unwrap();

        fixture.projects.remove_project(&path_id(&parent)).unwrap();
        let running: Vec<TerminalId> = terminals.list().into_iter().map(|info| info.id).collect();
        terminals.close(kept).unwrap();

        assert_eq!(fixture.host.closed(), [own]);
        assert!(fixture.archived(own), "{NOT_ARCHIVED}");
        assert!(fixture.archived(gone), "{NOT_ARCHIVED}");
        assert!(!fixture.archived(inner_saved), "{NESTED_ARCHIVED}");
        assert_eq!(running, [kept]);
        let project = fixture.only_project();
        assert_eq!(project.root, inner);
        let sessions: Vec<SessionId> = fixture
            .projects
            .project_sessions(&project.id)
            .unwrap()
            .into_iter()
            .map(|session| session.id)
            .collect();
        assert_eq!(sessions, [inner_saved], "{NESTED_ARCHIVED}");
    }

    /// A removal leases each session only while it archives it, so it keeps
    /// few files open however many it archives, and one another Caudra
    /// opens meanwhile stays unarchived and keeps the project listed.
    #[test]
    fn a_project_removal_leases_one_session_at_a_time() {
        let mut fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let sessions: Vec<SessionId> = (0..ARCHIVED_SESSIONS)
            .map(|_| fixture.session_in(&main))
            .collect();
        let opened = *sessions.last().unwrap();
        let free = Arc::new(Mutex::new(Vec::new()));
        let counted = Arc::clone(&free);
        let held = Mutex::new(None);
        let (state_dir, ids) = (fixture.state_dir.clone(), sessions.clone());
        fixture.projects = fixture.rebuilt().pausing_at(Step::Archiving, move |_| {
            let leasable = ids
                .iter()
                .filter(|&&id| SessionLease::acquire(&state_dir, id).is_ok())
                .count();
            counted.lock().unwrap().push(leasable);
            held.lock()
                .unwrap()
                .get_or_insert_with(|| SessionLease::acquire(&state_dir, opened).unwrap());
        });

        fixture.projects.remove_project(&path_id(&main)).unwrap();

        let mut expected = vec![ARCHIVED_SESSIONS - 1; ARCHIVED_SESSIONS];
        expected[0] = ARCHIVED_SESSIONS;
        assert_eq!(*free.lock().unwrap(), expected, "{LEASED_AT_ONCE}");
        for &id in &sessions[..ARCHIVED_SESSIONS - 1] {
            assert!(fixture.archived(id), "{NOT_ARCHIVED}");
        }
        assert!(!fixture.archived(opened), "{OPENED_ARCHIVED}");
        assert_eq!(fixture.only_project().root, main);
    }

    #[test]
    fn a_project_is_removed_over_the_api_and_an_unknown_one_is_not_found() {
        let server = TestServer::start();
        let fixture = Fixture::new();
        let root = fixture.repository(MAIN);
        let (status, body) = signed_in(
            &server,
            Method::POST,
            PROJECTS_PATH,
            Some(json!({ PATH_FIELD: root })),
        );
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let project: Value = serde_json::from_str(&body).unwrap();
        let path = PROJECT_PATH.replace("{id}", project[ID_FIELD].as_str().unwrap());

        let (removed, body) = signed_in(&server, Method::DELETE, &path, None);
        assert_eq!(removed, StatusCode::NO_CONTENT, "{body}");
        let (status, body) = signed_in(&server, Method::GET, PROJECTS_PATH, None);
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), json!([]));
        let (again, body) = signed_in(&server, Method::DELETE, &path, None);

        assert_eq!(again, StatusCode::NOT_FOUND, "{body}");
        let unknown = project[ID_FIELD].as_str().unwrap().to_owned();
        assert_eq!(body, format!("{}\n", ProjectError::UnknownProject(unknown)));
    }

    #[test_case("" ; "empty")]
    #[test_case(".." ; "parent")]
    #[test_case("../../etc" ; "traversal")]
    #[test_case(FOREIGN ; "absolute_path")]
    fn an_id_selects_only_what_the_listing_holds(id: &str) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        fixture.projects.add(&main).unwrap();
        let foreign = path_id(Path::new(FOREIGN));

        for id in [id, foreign.as_str()] {
            assert!(matches!(
                fixture.projects.worktrees(id),
                Err(ProjectError::UnknownProject(_))
            ));
            assert!(matches!(
                fixture.projects.remove(id),
                Err(ProjectError::UnknownWorktree(_))
            ));
        }
    }

    /// Every file under `root` with its contents, or `None` for a directory.
    fn files_under(root: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        let mut files = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(&directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    files.push((path.clone(), None));
                    pending.push(path);
                } else {
                    files.push((path.clone(), Some(fs::read(&path).unwrap())));
                }
            }
        }
        files.sort();
        files
    }

    /// The status line of `method` on `target`, sent as written, so no
    /// client resolves its dot segments first.
    fn raw_status(server: &TestServer, method: &Method, target: &str) -> String {
        let mut stream = TcpStream::connect(server.server.url().addr()).unwrap();
        stream.set_read_timeout(Some(HEARD_WITHIN)).unwrap();
        let body = json!({ BRANCH_FIELD: OTHER_BRANCH }).to_string();
        let target = self_path(target);
        let request = format!(
            "{method} {target} HTTP/1.1\r\nhost: {LOCALHOST}\r\nauthorization: {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            server.server.secret().bearer(),
            body.len(),
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut status = String::new();
        BufReader::new(stream).read_line(&mut status).unwrap();
        status.trim_end().to_owned()
    }

    /// IDs that try to climb out of the listing, and the IDs of a repository
    /// and its worktree that exist but are not listed, reach nothing over
    /// HTTP, and change nothing on disk.
    #[test_case("..%2F..%2Fetc" ; "encoded_slashes")]
    #[test_case("%2e%2e" ; "encoded_dots")]
    #[test_case("%2E%2E%2F%2E%2E%2Fetc" ; "encoded_dots_and_slashes")]
    #[test_case(".." ; "parent")]
    fn an_id_reaches_only_what_the_listing_holds_over_the_api(climbing: &str) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let unlisted = fixture.repository(LIBRARY);
        let unlisted_worktree = fixture.path(LINKED);
        add_worktree(&unlisted, &unlisted_worktree);
        let server = TestServer::start_with_projects(SERVE_LIMITS, |state_dir| {
            let projects = projects_of(state_dir);
            projects.add(&main).unwrap();
            projects
        });
        let before = files_under(fixture.temp.path());

        for id in [
            climbing.to_owned(),
            path_id(&unlisted),
            path_id(&unlisted_worktree),
        ] {
            let worktrees = PROJECT_WORKTREES_PATH.replace("{id}", &id);
            let worktree = WORKTREE_PATH.replace("{id}", &id);
            for (method, target) in [
                (Method::GET, &worktrees),
                (Method::POST, &worktrees),
                (Method::DELETE, &worktree),
            ] {
                assert_eq!(
                    raw_status(&server, &method, target),
                    NOT_FOUND_STATUS_LINE,
                    "{method} {target}"
                );
            }
        }

        assert_eq!(files_under(fixture.temp.path()), before);
    }

    #[test_case(RELATIVE ; "relative")]
    #[test_case("/no/such/directory" ; "missing")]
    fn a_path_that_names_no_directory_is_refused(path: &str) {
        let fixture = Fixture::new();
        let path = Path::new(path);

        let error = fixture.projects.add(path).unwrap_err();

        if path.is_absolute() {
            assert!(
                matches!(error, ProjectError::NotADirectory { .. }),
                "{error}"
            );
        } else {
            assert!(matches!(error, ProjectError::Relative(_)), "{error}");
        }
        assert_eq!(error.status(), StatusCode::BAD_REQUEST);
        assert!(fixture.projects.list().unwrap().is_empty());
    }

    fn folders_path(path: &Path) -> String {
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair(PATH_FIELD, &path.to_string_lossy())
            .finish();
        format!("{FOLDERS_PATH}?{query}")
    }

    fn within(fixture: &Fixture, roots: &[&str]) -> Projects {
        let roots: Vec<PathBuf> = roots.iter().map(|root| fixture.path(root)).collect();
        projects_of(&fixture.state_dir).within(Arc::new(Roots::new(&roots).unwrap()))
    }

    /// A node makes its terminals twice, holding and then within its roots,
    /// and the second keeps the holders' directory the first let go of.
    #[cfg(unix)]
    #[test]
    fn a_nodes_terminals_keep_their_holders_directory() {
        let fixture = Fixture::new();
        let holders = TerminalHolders::of_node(&fixture.state_dir).unwrap();
        let roots = Roots::new(&[fixture.path("")]).unwrap();

        let projects = projects_of(&fixture.state_dir)
            .holding_terminals(Some(holders.clone()))
            .within(Arc::new(roots));

        assert!(lock_dir(holders.dir()).unwrap().is_none());
        drop(projects);
    }

    fn listed(folders: &Folders) -> Vec<(&str, bool)> {
        folders
            .folders
            .iter()
            .map(|folder| (folder.name.as_str(), folder.repository))
            .collect()
    }

    #[test_case(false, &SHOWN_FOLDERS ; "dot_folders_left_out")]
    #[test_case(true, &EVERY_FOLDER ; "dot_folders_shown")]
    fn a_listing_names_only_folders_in_order_and_marks_repositories(
        hidden: bool,
        expected: &[(&str, bool)],
    ) {
        let fixture = Fixture::new();
        let browsed = fixture.path(BROWSED);
        for folder in [BETA, ALPHA, CAPITAL_ALPHA, CHECKOUT, DOT_FOLDER] {
            fs::create_dir_all(browsed.join(folder)).unwrap();
        }
        fs::create_dir_all(browsed.join(CLONED).join(GIT_DIR)).unwrap();
        fs::write(browsed.join(CHECKOUT).join(GIT_DIR), GIT_FILE).unwrap();
        fs::write(browsed.join(TRACKED), TITLE).unwrap();

        let folders = fixture.projects.folders(Some(&browsed), hidden).unwrap();

        assert_eq!(listed(&folders), expected);
        assert_eq!(folders.path, browsed);
        assert!(!folders.repository);
        assert!(!folders.truncated);
        let cloned = fixture
            .projects
            .folders(Some(&browsed.join(CLONED)), hidden)
            .unwrap();
        assert!(cloned.repository);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_folder_is_listed_and_a_link_to_a_file_is_not() {
        let fixture = Fixture::new();
        let browsed = fixture.path(BROWSED);
        fs::create_dir(&browsed).unwrap();
        fs::create_dir(fixture.path(NESTED)).unwrap();
        fs::write(fixture.path(TRACKED), TITLE).unwrap();
        symlink(fixture.path(NESTED), browsed.join(LINK)).unwrap();
        symlink(fixture.path(TRACKED), browsed.join(PLAIN)).unwrap();

        let folders = fixture.projects.folders(Some(&browsed), false).unwrap();

        assert_eq!(listed(&folders), [(LINK, false)]);
    }

    #[test_case(None, Some(HOME_FOLDER), Some(HOME_FOLDER), true ; "home_without_roots")]
    #[test_case(Some(&[MACHINE]), Some(HOME_FOLDER), Some(HOME_FOLDER), true ; "home_the_roots_hold")]
    #[test_case(Some(&[WORK_FOLDER]), Some(HOME_FOLDER), Some(WORK_FOLDER), false ; "first_root_when_the_roots_leave_home_out")]
    #[test_case(None, None, None, false ; "no_home_and_no_roots")]
    #[test_case(Some(&[]), Some(HOME_FOLDER), None, false ; "roots_that_hold_nothing")]
    fn picking_a_folder_starts_at_home_or_else_the_first_root(
        roots: Option<&[&str]>,
        home: Option<&str>,
        start: Option<&str>,
        home_listed: bool,
    ) {
        let fixture = Fixture::new();
        for folder in [HOME_FOLDER, WORK_FOLDER] {
            fs::create_dir_all(fixture.path(folder)).unwrap();
        }
        let projects = match roots {
            Some(roots) => within(&fixture, roots),
            None => fixture.rebuilt(),
        };
        let home = home.map(|home| fixture.path(home));

        let answer = projects.folders_within(None, false, home.clone(), MAX_FOLDERS);

        match start {
            Some(start) => {
                let folders = answer.unwrap();
                assert_eq!(folders.path, fixture.path(start));
                assert_eq!(folders.home, home.filter(|_| home_listed));
            }
            None => {
                let error = answer.unwrap_err();
                assert!(matches!(error, ProjectError::NoStart), "{error}");
                assert_eq!(error.status(), StatusCode::CONFLICT);
            }
        }
    }

    #[test_case(FEW_FOLDERS, false ; "at_the_cap")]
    #[test_case(FEW_FOLDERS + 1, true ; "past_the_cap")]
    fn a_listing_past_its_cap_names_the_first_and_says_it_was_truncated(
        count: usize,
        truncated: bool,
    ) {
        let fixture = Fixture::new();
        let browsed = fixture.path(BROWSED);
        for index in 0..count {
            fs::create_dir_all(browsed.join(index.to_string())).unwrap();
        }

        let folders = fixture
            .projects
            .folders_within(Some(&browsed), false, None, FEW_FOLDERS)
            .unwrap();

        assert_eq!(folders.truncated, truncated);
        assert_eq!(folders.folders.len(), FEW_FOLDERS);
    }

    #[test_case("~", Some("/home/me"), "/home/me" ; "home_alone")]
    #[test_case("~/.local/state", Some("/home/me"), "/home/me/.local/state" ; "below_home")]
    #[test_case("~/x", None, "~/x" ; "no_home")]
    #[test_case("~me/x", Some("/home/me"), "~me/x" ; "another_users_home")]
    #[test_case("/srv/~", Some("/home/me"), "/srv/~" ; "tilde_further_on")]
    #[test_case(RELATIVE, Some("/home/me"), RELATIVE ; "relative")]
    fn a_leading_tilde_reads_as_home(path: &str, home: Option<&str>, expected: &str) {
        assert_eq!(
            expand_home(Path::new(path), home.map(Path::new)),
            Path::new(expected)
        );
    }

    #[test_case(None ; "without_roots")]
    #[test_case(Some(&[HOME_FOLDER]) ; "home_the_roots_hold")]
    fn a_folder_below_home_is_reached_through_a_tilde(roots: Option<&[&str]>) {
        let fixture = Fixture::new();
        let home = fixture.path(HOME_FOLDER);
        let inner = home.join(DOT_FOLDER).join(NESTED);
        fs::create_dir_all(&inner).unwrap();
        let projects = match roots {
            Some(roots) => within(&fixture, roots),
            None => fixture.rebuilt(),
        };
        let typed = Path::new(HOME_SHORTHAND).join(DOT_FOLDER).join(NESTED);

        let folders = projects
            .folders_within(Some(&typed), false, Some(home), MAX_FOLDERS)
            .unwrap();

        assert_eq!(folders.path, inner);
    }

    #[test]
    fn a_tilde_outside_the_roots_is_refused_as_outside() {
        let fixture = Fixture::new();
        let home = fixture.path(HOME_FOLDER);
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(fixture.path(WORK_FOLDER)).unwrap();
        let projects = within(&fixture, &[WORK_FOLDER]);

        let error = projects
            .folders_within(
                Some(Path::new(HOME_SHORTHAND)),
                false,
                Some(home),
                MAX_FOLDERS,
            )
            .unwrap_err();

        assert!(matches!(error, ProjectError::OutsideRoots(_)), "{error}");
    }

    #[test_case(RELATIVE, false, StatusCode::BAD_REQUEST ; "relative")]
    #[test_case(ALLOWED_FILE, true, StatusCode::BAD_REQUEST ; "a_file")]
    #[test_case(OUTSIDE, true, StatusCode::FORBIDDEN ; "outside_the_roots")]
    fn listing_what_is_no_folder_in_the_roots_is_refused_over_the_api(
        asked: &str,
        in_fixture: bool,
        status: StatusCode,
    ) {
        let fixture = Fixture::new();
        fs::create_dir(fixture.path(ALLOWED)).unwrap();
        fs::create_dir(fixture.path(OUTSIDE)).unwrap();
        fs::write(fixture.path(ALLOWED_FILE), TITLE).unwrap();
        let server =
            TestServer::start_with_projects(SERVE_LIMITS, |_| within(&fixture, &[ALLOWED]));
        let asked = if in_fixture {
            fixture.path(asked)
        } else {
            PathBuf::from(asked)
        };

        let (answered, body) = signed_in(&server, Method::GET, &folders_path(&asked), None);

        assert_eq!(answered, status, "{body}");
    }

    #[test]
    fn a_root_has_no_parent_over_the_api() {
        let fixture = Fixture::new();
        let allowed = fixture.path(ALLOWED);
        fs::create_dir_all(allowed.join(CLONED).join(GIT_DIR)).unwrap();
        let server =
            TestServer::start_with_projects(SERVE_LIMITS, |_| within(&fixture, &[ALLOWED]));

        let (status, body) = signed_in(&server, Method::GET, &folders_path(&allowed), None);

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({
                PATH_FIELD: allowed,
                PARENT_FIELD: null,
                REPOSITORY_FIELD: false,
                FOLDERS_FIELD: [{ NAME_FIELD: CLONED, REPOSITORY_FIELD: true }],
                TRUNCATED_FIELD: false,
                HOME_FIELD: null,
                ROOTS_FIELD: [allowed],
            })
        );
        let (status, body) = signed_in(
            &server,
            Method::GET,
            &folders_path(&allowed.join(CLONED)),
            None,
        );
        assert_eq!(status, StatusCode::OK, "{body}");
        let inside: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(inside[PARENT_FIELD], json!(allowed));
        assert_eq!(inside[REPOSITORY_FIELD], true);
    }

    #[test_case(NEW_FOLDER, StatusCode::NOT_FOUND ; "below_a_root")]
    #[test_case(NEW_OUTSIDE, StatusCode::FORBIDDEN ; "outside_the_roots")]
    fn listing_a_folder_that_does_not_exist_names_it_over_the_api(asked: &str, status: StatusCode) {
        let fixture = Fixture::new();
        fs::create_dir(fixture.path(ALLOWED)).unwrap();
        fs::create_dir(fixture.path(OUTSIDE)).unwrap();
        let server =
            TestServer::start_with_projects(SERVE_LIMITS, |_| within(&fixture, &[ALLOWED]));
        let asked = fixture.path(asked);

        let (answered, body) = signed_in(&server, Method::GET, &folders_path(&asked), None);

        assert_eq!(answered, status, "{body}");
        if status == StatusCode::NOT_FOUND {
            let refusal: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(refusal[MISSING_FIELD], json!(asked));
        }
    }

    #[test]
    fn creating_a_folder_makes_the_folders_missing_above_it_and_lists_it() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.path(ALLOWED)).unwrap();
        let server =
            TestServer::start_with_projects(SERVE_LIMITS, |_| within(&fixture, &[ALLOWED]));
        let created = fixture.path(NEW_FOLDER);

        let (status, body) = signed_in(
            &server,
            Method::POST,
            FOLDERS_PATH,
            Some(json!({ PATH_FIELD: created })),
        );

        assert_eq!(status, StatusCode::CREATED, "{body}");
        let listed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(listed[PATH_FIELD], json!(created));
        assert_eq!(listed[PARENT_FIELD], json!(fixture.path(NEW_PARENT)));
        assert_eq!(listed[FOLDERS_FIELD], json!([]));
        assert!(created.is_dir());
    }

    #[test_case(ALLOWED, true, StatusCode::CONFLICT ; "one_that_exists")]
    #[test_case(NEW_OUTSIDE, true, StatusCode::FORBIDDEN ; "outside_the_roots")]
    #[test_case(CLIMBING_OUT, true, StatusCode::BAD_REQUEST ; "climbing_out")]
    #[test_case(NEW_DOT_FOLDER, true, StatusCode::BAD_REQUEST ; "a_dot_folder")]
    #[test_case(BELOW_A_FILE, true, StatusCode::BAD_REQUEST ; "below_a_file")]
    #[test_case(RELATIVE, false, StatusCode::BAD_REQUEST ; "relative")]
    fn a_folder_that_may_not_be_created_is_refused_over_the_api(
        asked: &str,
        in_fixture: bool,
        status: StatusCode,
    ) {
        let fixture = Fixture::new();
        fs::create_dir(fixture.path(ALLOWED)).unwrap();
        fs::create_dir(fixture.path(OUTSIDE)).unwrap();
        fs::write(fixture.path(ALLOWED_FILE), TITLE).unwrap();
        let server =
            TestServer::start_with_projects(SERVE_LIMITS, |_| within(&fixture, &[ALLOWED]));
        let asked = if in_fixture {
            fixture.path(asked)
        } else {
            PathBuf::from(asked)
        };
        let watched = [ALLOWED, OUTSIDE].map(|folder| fixture.path(folder));
        let before = watched.each_ref().map(|folder| files_under(folder));

        let (answered, body) = signed_in(
            &server,
            Method::POST,
            FOLDERS_PATH,
            Some(json!({ PATH_FIELD: asked })),
        );

        assert_eq!(answered, status, "{body}");
        assert_eq!(watched.each_ref().map(|folder| files_under(folder)), before);
    }

    #[test]
    fn adding_with_git_makes_a_plain_folder_a_repository_over_the_api() {
        let fixture = Fixture::new();
        let plain = fixture.path(NOT_GIT);
        fs::create_dir(&plain).unwrap();
        let server = TestServer::start_with_projects(SERVE_LIMITS, |_| fixture.rebuilt());

        let (status, body) = signed_in(
            &server,
            Method::POST,
            PROJECTS_PATH,
            Some(json!({ PATH_FIELD: plain, GIT_FIELD: true })),
        );

        assert_eq!(status, StatusCode::CREATED, "{body}");
        let added: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(added[ROOT_FIELD], json!(plain));
        assert_eq!(added[WORKTREES_FIELD][0][ROOT_FIELD], json!(plain));
        assert!(plain.join(GIT_DIR).is_dir());
    }

    #[test]
    fn adding_with_git_inside_a_repository_adds_the_repository_and_nests_none() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAKER_DIR);
        let nested = main.join(NESTED);
        fs::create_dir(&nested).unwrap();

        let added = fixture.projects.add_with(&nested, true).unwrap();

        assert_eq!(added.root, main);
        assert!(!nested.join(GIT_DIR).exists());
    }

    fn signed_in(
        server: &TestServer,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, String) {
        let reply = signed_in_reply(server, method, path, body);
        (reply.status, reply.body)
    }

    fn signed_in_reply(
        server: &TestServer,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Reply {
        server.send(method, &self_path(path), |request| {
            let request = request.bearer_auth(server.server.secret().expose());
            match body {
                Some(body) => request.json(&body),
                None => request,
            }
        })
    }

    /// Starts a server listing a repository with a linked worktree, has
    /// `block` keep that worktree, and asks the server to remove it.
    fn removal_over_the_api<T>(
        block: impl FnOnce(&StateDir, &FakeHost, &Projects, &Path) -> T,
    ) -> (TestServer, Reply, T) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        let host = Arc::new(FakeHost::default());
        let mut blocked = None;
        let server = TestServer::start_with_projects(SERVE_LIMITS, |state_dir| {
            let projects = projects_hosted_by(state_dir, Arc::clone(&host));
            projects.add(&main).unwrap();
            blocked = Some(block(state_dir, &host, &projects, &linked));
            projects
        });
        let worktree = WORKTREE_PATH.replace("{id}", &path_id(&linked));
        let reply = signed_in_reply(&server, Method::DELETE, &worktree, None);
        (server, reply, blocked.unwrap())
    }

    /// `reply` refuses as `refusal` does, as JSON naming `blockers`.
    fn assert_blocked(reply: &Reply, refusal: &ProjectError, blockers: &Value) {
        assert_eq!(reply.status, refusal.status(), "{}", reply.body);
        assert_eq!(reply.headers[CONTENT_TYPE], JSON_TYPE, "{}", reply.body);
        let body: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(
            body,
            json!({ ERROR_FIELD: refusal.message(), BLOCKERS_FIELD: blockers })
        );
    }

    #[test_case(true, WORKING_STATE ; "working_on_the_server")]
    #[test_case(false, ELSEWHERE_STATE ; "open_elsewhere")]
    fn a_removal_held_by_a_session_names_it_as_json_over_the_api(hosted: bool, said: &str) {
        let (_server, reply, (id, _lease)) =
            removal_over_the_api(|state_dir, host, _, worktree| {
                let id = save_session(state_dir, worktree, TITLE);
                let lease = SessionLease::acquire(state_dir, id).unwrap();
                if !hosted {
                    return (id, Some(lease));
                }
                host.hosts(Hosted {
                    open: open_in(id, worktree),
                    busy: true,
                    stopping: false,
                    _lease: Some(lease),
                });
                (id, None)
            });

        let state = if hosted {
            HeldState::Working
        } else {
            HeldState::Elsewhere
        };
        let refusal = ProjectError::Held {
            subject: Subject::Worktree,
            name: BRANCH.to_owned(),
            holders: vec![held(id, TITLE, state)],
        };
        assert_blocked(
            &reply,
            &refusal,
            &json!([{ KIND_FIELD: SESSION_KIND, ID_FIELD: id.to_string(), NAME_FIELD: TITLE, STATE_FIELD: said }]),
        );
    }

    #[test]
    fn a_dirty_removal_names_its_changed_files_as_json_over_the_api() {
        let (_server, reply, ()) = removal_over_the_api(|_, _, _, worktree| {
            fs::write(worktree.join(CHANGED), TITLE).unwrap();
        });

        let refusal = ProjectError::Dirty {
            name: BRANCH.to_owned(),
            files: vec![CHANGED.to_owned()],
            more: 0,
        };
        assert_blocked(
            &reply,
            &refusal,
            &json!([{ KIND_FIELD: FILE_KIND, PATH_FIELD: CHANGED }]),
        );
    }

    /// Each terminal is named by the id the terminal list gives it.
    #[cfg(unix)]
    #[test]
    fn a_removal_held_by_terminals_names_them_as_json_over_the_api() {
        let (server, reply, (terminals, started)) =
            removal_over_the_api(|_, _, projects, worktree| {
                let terminals = projects.terminals();
                let nested = worktree.join(NESTED);
                fs::create_dir(&nested).unwrap();
                let started: Vec<TerminalId> = [worktree, nested.as_path()]
                    .into_iter()
                    .map(|cwd| open_terminal(&terminals, cwd).unwrap())
                    .collect();
                (terminals, started)
            });
        let (status, listing) = signed_in(&server, Method::GET, TERMINALS_PATH, None);
        for &id in &started {
            terminals.close(id).unwrap();
        }

        assert_eq!(status, StatusCode::OK, "{listing}");
        let mut listed: Vec<u64> = serde_json::from_str::<Value>(&listing)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|terminal| terminal[ID_FIELD].as_u64().unwrap())
            .collect();
        listed.sort_unstable();
        let refusal = ProjectError::TerminalsOpen {
            name: BRANCH.to_owned(),
            terminals: started,
        };
        let blockers: Vec<Value> = listed
            .into_iter()
            .map(|id| json!({ KIND_FIELD: TERMINAL_KIND, ID_FIELD: id }))
            .collect();
        assert_blocked(&reply, &refusal, &Value::from(blockers));
    }

    #[test]
    fn a_refusal_naming_no_blockers_stays_plain_text_over_the_api() {
        let server = TestServer::start();
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let (status, body) = signed_in(
            &server,
            Method::POST,
            PROJECTS_PATH,
            Some(json!({ PATH_FIELD: main })),
        );
        assert_eq!(status, StatusCode::CREATED, "{body}");

        let worktree = WORKTREE_PATH.replace("{id}", &path_id(&main));
        let reply = signed_in_reply(&server, Method::DELETE, &worktree, None);

        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
        assert_eq!(reply.headers[CONTENT_TYPE], TEXT_TYPE);
        assert_eq!(
            reply.body,
            format!("{}\n", ProjectError::MainCheckout(main).message())
        );
    }

    #[test_case(C1_BRANCH ; "control_outside_ascii")]
    fn a_branch_name_git_takes_is_created_over_the_api(branch: &str) {
        let server = TestServer::start();
        let fixture = Fixture::new();
        let root = fixture.repository(MAIN);
        let (status, body) = signed_in(
            &server,
            Method::POST,
            PROJECTS_PATH,
            Some(json!({ PATH_FIELD: root })),
        );
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let project: Value = serde_json::from_str(&body).unwrap();
        let worktrees_path =
            PROJECT_WORKTREES_PATH.replace("{id}", project[ID_FIELD].as_str().unwrap());

        let (status, body) = signed_in(
            &server,
            Method::POST,
            &worktrees_path,
            Some(json!({ BRANCH_FIELD: branch })),
        );

        assert_eq!(status, StatusCode::CREATED, "{body}");
        let created: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(created[BRANCH_FIELD], branch);
        assert!(has_branch(&root, branch));
    }

    #[test]
    fn a_worktree_is_created_listed_refused_and_removed_over_the_api() {
        let server = TestServer::start();
        let fixture = Fixture::new();
        let root = fixture.repository(ODD_NAME);

        let (status, body) = signed_in(
            &server,
            Method::POST,
            PROJECTS_PATH,
            Some(json!({ PATH_FIELD: root })),
        );
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let project: Value = serde_json::from_str(&body).unwrap();
        let worktrees_path =
            PROJECT_WORKTREES_PATH.replace("{id}", project[ID_FIELD].as_str().unwrap());
        let (status, body) = signed_in(
            &server,
            Method::POST,
            &worktrees_path,
            Some(json!({ BRANCH_FIELD: BRANCH })),
        );
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let created: Value = serde_json::from_str(&body).unwrap();
        let created_root = PathBuf::from(created[ROOT_FIELD].as_str().unwrap());
        let worktree_path = WORKTREE_PATH.replace("{id}", created[ID_FIELD].as_str().unwrap());

        let (status, body) = signed_in(&server, Method::GET, &worktrees_path, None);
        assert_eq!(status, StatusCode::OK, "{body}");
        let listed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(listed[1], created);
        let (status, body) = signed_in(&server, Method::GET, PROJECTS_PATH, None);
        assert_eq!(status, StatusCode::OK, "{body}");
        let projects: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(projects[0][WORKTREES_FIELD], listed);

        fs::write(created_root.join(CHANGED), TITLE).unwrap();
        let (status, body) = signed_in(&server, Method::DELETE, &worktree_path, None);
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(body.contains(CHANGED), "{body}");

        fs::remove_file(created_root.join(CHANGED)).unwrap();
        let (status, body) = signed_in(&server, Method::DELETE, &worktree_path, None);
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert!(!created_root.exists());
        let (status, _) = signed_in(&server, Method::DELETE, &worktree_path, None);
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    /// A worktree's row lists every session working in it: at its root, in a
    /// directory below, and saved through a link into it, as written; the
    /// project's row lists those and its main checkout's too.
    #[cfg(unix)]
    #[test]
    fn a_row_lists_its_sessions_below_its_root_and_through_a_link_over_the_api() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        fs::create_dir(linked.join(NESTED)).unwrap();
        fs::create_dir(main.join(NESTED)).unwrap();
        let link = fixture.path(LINK);
        symlink(&linked, &link).unwrap();
        let in_linked = [linked.clone(), linked.join(NESTED), link.join(NESTED)];
        let in_main = [main.join(NESTED)];
        let mut saved = Vec::new();
        let server = TestServer::start_with_projects(SERVE_LIMITS, |state_dir| {
            for cwd in in_linked.iter().chain(&in_main) {
                saved.push((
                    SessionRef::from(save_session(state_dir, cwd, TITLE)).to_string(),
                    cwd.clone(),
                ));
            }
            let projects = projects_of(state_dir);
            projects.add(&main).unwrap();
            projects
        });
        let listed = |path: &str| {
            let (status, body) = signed_in(&server, Method::GET, path, None);
            assert_eq!(status, StatusCode::OK, "{body}");
            let page: Value = serde_json::from_str(&body).unwrap();
            assert!(page[NEXT_CURSOR_FIELD].is_null(), "{body}");
            let mut rows: Vec<(String, PathBuf)> = page[SESSIONS_FIELD]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| {
                    (
                        row[ID_FIELD].as_str().unwrap().to_owned(),
                        PathBuf::from(row[CWD_FIELD].as_str().unwrap()),
                    )
                })
                .collect();
            rows.sort();
            rows
        };
        let expected = |cwds: &[PathBuf]| {
            let mut rows: Vec<_> = saved
                .iter()
                .filter(|(_, cwd)| cwds.contains(cwd))
                .cloned()
                .collect();
            rows.sort();
            rows
        };

        let worktree_row = listed(&WORKTREE_SESSIONS_PATH.replace("{id}", &path_id(&linked)));
        let project_row = listed(&PROJECT_SESSIONS_PATH.replace("{id}", &path_id(&main)));

        assert_eq!(worktree_row, expected(&in_linked), "{UNGROUPED}");
        let every_checkout: Vec<_> = in_linked.iter().chain(&in_main).cloned().collect();
        assert_eq!(project_row, expected(&every_checkout), "{UNGROUPED}");
    }

    /// A row lists its pinned sessions first and its archived ones only on
    /// their own, as the browser arranged them.
    #[test]
    fn a_row_lists_pinned_sessions_first_and_archived_ones_apart() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let mut saved = Vec::new();
        let server = TestServer::start_with_projects(SERVE_LIMITS, |state_dir| {
            saved = [TITLE, OTHER_TITLE, PLAIN]
                .map(|title| SessionRef::from(save_session(state_dir, &main, title)).to_string())
                .to_vec();
            let projects = projects_of(state_dir);
            projects.add(&main).unwrap();
            projects
        });
        let [plain, pinned, archived] = &saved[..] else {
            panic!("{saved:?}");
        };
        for (id, change) in [
            (pinned, json!({"pinned": true})),
            (archived, json!({"archived": true})),
        ] {
            let session = SESSION_PATH.replace("{id}", id);
            let (status, body) = signed_in(&server, Method::PATCH, &session, Some(change));
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        let row = PROJECT_SESSIONS_PATH.replace("{id}", &path_id(&main));
        let listed = |path: &str| {
            let (status, body) = signed_in(&server, Method::GET, path, None);
            assert_eq!(status, StatusCode::OK, "{body}");
            serde_json::from_str::<Value>(&body).unwrap()[SESSIONS_FIELD]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| {
                    (
                        row[ID_FIELD].as_str().unwrap().to_owned(),
                        row[PIN_ORDER_FIELD].as_i64(),
                        !row[ARCHIVED_AT_FIELD].is_null(),
                    )
                })
                .collect::<Vec<_>>()
        };

        assert_eq!(
            listed(&row),
            [
                (pinned.clone(), Some(0), false),
                (plain.clone(), None, false)
            ]
        );
        assert_eq!(
            listed(&format!("{row}?{ARCHIVED_FIELD}=true")),
            [(archived.clone(), None, true)]
        );
        let (status, _) = signed_in(
            &server,
            Method::GET,
            &format!("{row}?{ARCHIVED_FIELD}=1"),
            None,
        );
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// A page reopening a chat a removal closed reads where the session
    /// works from the server, which names the directory the removal moved
    /// it to, and no session it never saved.
    #[test]
    fn a_sessions_directory_is_where_its_removal_moved_it_over_the_api() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        fs::create_dir(linked.join(NESTED)).unwrap();
        fs::create_dir(main.join(NESTED)).unwrap();
        let mut saved = None;
        let server = TestServer::start_with_projects(SERVE_LIMITS, |state_dir| {
            saved = Some(save_session(state_dir, &linked.join(NESTED), TITLE));
            let projects = projects_of(state_dir);
            projects.add(&main).unwrap();
            projects
        });
        let session = SESSION_PATH.replace("{id}", &SessionRef::from(saved.unwrap()).to_string());
        let directory = || {
            let (status, body) = signed_in(&server, Method::GET, &session, None);
            assert_eq!(status, StatusCode::OK, "{body}");
            serde_json::from_str::<Value>(&body).unwrap()[CWD_FIELD].clone()
        };
        assert_eq!(directory(), json!(linked.join(NESTED)));

        let worktree = WORKTREE_PATH.replace("{id}", &path_id(&linked));
        let (status, body) = signed_in(&server, Method::DELETE, &worktree, None);
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

        assert_eq!(directory(), json!(main.join(NESTED)));
        for unknown in [
            SessionId::generate().to_string(),
            RELATIVE.replace('/', "%2F"),
        ] {
            let (status, body) = signed_in(
                &server,
                Method::GET,
                &SESSION_PATH.replace("{id}", &unknown),
                None,
            );
            assert_eq!(status, StatusCode::NOT_FOUND, "{unknown}: {body}");
        }
    }

    /// A page asking where a session works while a removal that has deleted
    /// the worktree has yet to move it hears where it moved, though the
    /// symlink the session's directory goes through dangles by then, or,
    /// once its wait runs out first, that the session is still moving.
    #[cfg(unix)]
    #[test_case(None ; "waits_until_moved")]
    #[test_case(Some(SHORT_WAIT) ; "gives_up_when_its_wait_runs_out")]
    fn a_sessions_directory_through_a_link_is_read_once_its_removal_moved_it(
        within: Option<Duration>,
    ) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        fs::create_dir(linked.join(NESTED)).unwrap();
        fs::create_dir(main.join(NESTED)).unwrap();
        let alias = fixture.path(LINK);
        symlink(&linked, &alias).unwrap();
        let (gone, on_gone) = mpsc::channel();
        let (resume, on_resume) = mpsc::channel();
        let gate = Mutex::new((gone, on_resume));
        let (waits, waiting) = mpsc::channel();
        let mut saved = None;
        let server = &TestServer::start_with_projects(SERVE_LIMITS, |state_dir| {
            saved = Some(save_session(state_dir, &alias.join(NESTED), TITLE));
            let projects = projects_of(state_dir);
            projects.add(&main).unwrap();
            let projects = projects
                .pausing_at(Step::Gone, move |_| {
                    let gate = gate.lock().unwrap();
                    gate.0.send(()).unwrap();
                    gate.1.recv_timeout(HEARD_WITHIN).unwrap();
                })
                .hearing_reads_wait(move |wait| {
                    if wait == Wait::Began {
                        let _ = waits.send(());
                    }
                });
            match within {
                Some(within) => projects.settling_within(within),
                None => projects,
            }
        });
        let id = SessionRef::from(saved.unwrap()).to_string();
        let session = &SESSION_PATH.replace("{id}", &id);
        let worktree = &WORKTREE_PATH.replace("{id}", &path_id(&linked));

        let (removed, (status, body)) = thread::scope(|scope| {
            let removal = scope.spawn(|| signed_in(server, Method::DELETE, worktree, None));
            on_gone.recv_timeout(HEARD_WITHIN).unwrap();
            let read = scope.spawn(|| signed_in(server, Method::GET, session, None));
            waiting.recv_timeout(HEARD_WITHIN).unwrap();
            let read = if within.is_some() {
                let read = read.join().unwrap();
                resume.send(()).unwrap();
                read
            } else {
                resume.send(()).unwrap();
                read.join().unwrap()
            };
            (removal.join().unwrap(), read)
        });

        assert_eq!(removed.0, StatusCode::NO_CONTENT, "{}", removed.1);
        if within.is_some() {
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
            assert!(body.contains(&id), "{body}");
        } else {
            assert_eq!(status, StatusCode::OK, "{body}");
            let cwd = serde_json::from_str::<Value>(&body).unwrap()[CWD_FIELD].clone();
            assert_eq!(cwd, json!(main.join(NESTED)));
        }
    }

    /// A page that hangs up while it waits to hear where a session a
    /// removal is moving works leaves nothing of the server waiting on that
    /// removal.
    #[cfg(unix)]
    #[test]
    fn a_page_that_hangs_up_on_a_directory_read_leaves_nothing_waiting() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        let (gone, on_gone) = mpsc::channel();
        let (resume, on_resume) = mpsc::channel();
        let gate = Mutex::new((gone, on_resume));
        let (waits, waiting) = mpsc::channel();
        let mut saved = None;
        let server = &TestServer::start_with_projects(SERVE_LIMITS, |state_dir| {
            saved = Some(save_session(state_dir, &linked, TITLE));
            let projects = projects_of(state_dir);
            projects.add(&main).unwrap();
            projects
                .pausing_at(Step::Gone, move |_| {
                    let gate = gate.lock().unwrap();
                    gate.0.send(()).unwrap();
                    gate.1.recv_timeout(HEARD_WITHIN).unwrap();
                })
                .hearing_reads_wait(move |wait| {
                    let _ = waits.send(wait);
                })
        });
        let session =
            self_path(&SESSION_PATH.replace("{id}", &SessionRef::from(saved.unwrap()).to_string()));
        let worktree = &WORKTREE_PATH.replace("{id}", &path_id(&linked));
        let address = server.server.url().addr();

        let (removed, heard) = thread::scope(|scope| {
            let removal = scope.spawn(|| signed_in(server, Method::DELETE, worktree, None));
            on_gone.recv_timeout(HEARD_WITHIN).unwrap();
            let mut page = TcpStream::connect(address).unwrap();
            write!(
                page,
                "GET {session} HTTP/1.1\r\nhost: {address}\r\nauthorization: Bearer {}\r\n\r\n",
                server.server.secret().expose()
            )
            .unwrap();
            let began = waiting.recv_timeout(HEARD_WITHIN);
            drop(page);
            let ended = waiting.recv_timeout(HEARD_WITHIN);
            resume.send(()).unwrap();
            (removal.join().unwrap(), [began, ended])
        });

        assert_eq!(removed.0, StatusCode::NO_CONTENT, "{}", removed.1);
        assert_eq!(heard, [Ok(Wait::Began), Ok(Wait::Ended)], "{LEFT_WAITING}");
    }

    /// Sends `method` to `path`, signed in, with `body`, on a connection of
    /// its own, which it hands back to read the reply from.
    fn sent(server: &TestServer, method: Method, path: &str, body: Option<Value>) -> TcpStream {
        let address = server.server.url().addr();
        let body = body.map(|body| body.to_string()).unwrap_or_default();
        let mut stream = TcpStream::connect(address).unwrap();
        let path = self_path(path);
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nhost: {address}\r\nauthorization: Bearer {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            server.server.secret().expose(),
            body.len()
        )
        .unwrap();
        stream
    }

    /// Everything the server sent on `stream` until it closed it.
    fn reply_on(mut stream: TcpStream) -> String {
        stream.set_read_timeout(Some(HEARD_WITHIN)).unwrap();
        let mut reply = String::new();
        let _ = stream.read_to_string(&mut reply);
        reply
    }

    #[cfg(unix)]
    fn open_terminal(terminals: &Terminals, cwd: &Path) -> Result<TerminalId, TerminalRefusal> {
        terminals
            .start(OpenRequest::new(
                cwd.to_path_buf(),
                Some(KEEPS_RUNNING.to_owned()),
            ))
            .map(|info| info.id)
    }

    /// Stops `server` on a thread of its own, telling how the stop ended.
    fn stopping(server: Server) -> Receiver<Result<(), ServeError>> {
        let (stopped, stopping) = mpsc::channel();
        thread::spawn(move || {
            let _ = stopped.send(server.stop());
        });
        stopping
    }

    /// Pauses at its step until told to go on, saying it got there.
    fn gate() -> (
        impl Fn(&Path) + Send + Sync + 'static,
        Receiver<()>,
        Sender<()>,
    ) {
        let (entered, on_entered) = mpsc::channel();
        let (resume, on_resume) = mpsc::channel();
        let gate = Mutex::new((entered, on_resume));
        let pause = move |_: &Path| {
            let gate = gate.lock().unwrap();
            gate.0.send(()).unwrap();
            gate.1.recv_timeout(HEARD_WITHIN).unwrap();
        };
        (pause, on_entered, resume)
    }

    /// A worktree creation that reaches admission only once a stop began
    /// waiting for the changes is refused as the server stopping, and never
    /// runs, so the stop ends cleanly with no worktree made.
    #[test]
    fn a_change_let_in_only_once_a_stop_waits_is_refused() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let (pause, on_entered, resume) = gate();
        let mut added = None;
        let server = TestServer::start_with_projects(SERVE_LIMITS, |state_dir| {
            let projects = projects_of(state_dir);
            added = Some((projects.add(&main).unwrap().id, projects.changing()));
            projects.pausing_at(Step::Admitting, pause)
        });
        let (project_id, changing) = added.unwrap();
        let state_dir = server.state_dir.clone();
        let creation = sent(
            &server,
            Method::POST,
            &PROJECT_WORKTREES_PATH.replace("{id}", &project_id),
            Some(json!({ BRANCH_FIELD: OTHER_BRANCH })),
        );
        on_entered.recv_timeout(HEARD_WITHIN).unwrap();
        let stopping = stopping(server.server);

        let closed = changing.closed_within(DRAIN_BUDGET + HEARD_WITHIN);
        resume.send(()).unwrap();
        let reply = reply_on(creation);
        let stopped = stopping.recv_timeout(HEARD_WITHIN);

        assert!(closed, "{NEVER_CLOSED}");
        assert!(
            reply.starts_with(SERVICE_UNAVAILABLE_STATUS_LINE) && reply.contains(SERVER_STOPPING),
            "{reply}"
        );
        assert!(matches!(stopped, Ok(Ok(()))), "{stopped:?}");
        assert_eq!(
            projects_of(&state_dir)
                .worktrees(&project_id)
                .unwrap()
                .len(),
            1
        );
    }

    /// A worktree creation let in and queued before a stop began waiting,
    /// that has not begun to run, is waited for past the budget of the rest
    /// of the server's work, and runs to its end before the stop ends
    /// cleanly.
    #[test]
    fn a_stop_waits_for_a_change_let_in_before_it_runs() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let (pause, on_entered, resume) = gate();
        let mut added = None;
        let server = TestServer::start_with_projects(SERVE_LIMITS, |state_dir| {
            let projects = projects_of(state_dir);
            added = Some((projects.add(&main).unwrap().id, projects.changing()));
            projects.pausing_at(Step::Queued, pause)
        });
        let (project_id, changing) = added.unwrap();
        let state_dir = server.state_dir.clone();
        let _creation = sent(
            &server,
            Method::POST,
            &PROJECT_WORKTREES_PATH.replace("{id}", &project_id),
            Some(json!({ BRANCH_FIELD: OTHER_BRANCH })),
        );
        on_entered.recv_timeout(HEARD_WITHIN).unwrap();
        let stopping = stopping(server.server);

        let closed = changing.closed_within(DRAIN_BUDGET + HEARD_WITHIN);
        let waited = stopping.recv_timeout(RUNTIME_STOP_BUDGET + PAST_THE_BUDGET);
        resume.send(()).unwrap();
        let stopped = stopping.recv_timeout(HEARD_WITHIN);

        assert!(closed, "{NEVER_CLOSED}");
        assert!(
            matches!(waited, Err(RecvTimeoutError::Timeout)),
            "{waited:?}"
        );
        assert!(matches!(stopped, Ok(Ok(()))), "{stopped:?}");
        assert_eq!(
            projects_of(&state_dir)
                .worktrees(&project_id)
                .unwrap()
                .len(),
            2
        );
    }

    /// A stop closes the terminals before it waits for a worktree change, so
    /// none runs on for as long as the change takes, and starts none
    /// meanwhile.
    #[cfg(unix)]
    #[test]
    fn a_stop_closes_the_terminals_before_it_waits_for_a_change() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let (pause, on_entered, resume) = gate();
        let mut added = None;
        let server = TestServer::start_with_projects(SERVE_LIMITS, |state_dir| {
            let projects = projects_of(state_dir);
            added = Some((
                projects.add(&main).unwrap().id,
                projects.changing(),
                projects.terminals(),
            ));
            projects.pausing_at(Step::Queued, pause)
        });
        let (project_id, changing, terminals) = added.unwrap();
        open_terminal(&terminals, &main).unwrap();
        let _creation = sent(
            &server,
            Method::POST,
            &PROJECT_WORKTREES_PATH.replace("{id}", &project_id),
            Some(json!({ BRANCH_FIELD: OTHER_BRANCH })),
        );
        on_entered.recv_timeout(HEARD_WITHIN).unwrap();
        let stopping = stopping(server.server);

        let closed = changing.closed_within(DRAIN_BUDGET + HEARD_WITHIN);
        let listed = terminals.list();
        let refused = open_terminal(&terminals, &main);
        resume.send(()).unwrap();
        let stopped = stopping.recv_timeout(HEARD_WITHIN);

        assert!(closed, "{NEVER_CLOSED}");
        assert!(listed.is_empty(), "{TERMINALS_LEFT_RUNNING}");
        assert!(
            matches!(refused, Err(TerminalRefusal::Stopping)),
            "{refused:?}"
        );
        assert!(matches!(stopped, Ok(Ok(()))), "{stopped:?}");
    }

    /// A stop stops the sessions while a removal that deleted its worktree
    /// is still to move its sessions, then waits, past the budget of the
    /// rest of the server's work, for it to move them, which stay leased
    /// until then, and then stops cleanly.
    #[test]
    fn a_stop_stops_the_sessions_then_waits_for_a_removal_to_move_its_sessions() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        let (pause, on_gone, resume) = gate();
        let (sessions_stopped, on_sessions_stopped) = mpsc::channel();
        let mut saved = None;
        let server = TestServer::start_hosting(Arc::new(Stops(sessions_stopped)), |state_dir| {
            let id = save_session(state_dir, &linked, TITLE);
            let projects = projects_of(state_dir);
            projects.add(&main).unwrap();
            saved = Some((id, projects.changing()));
            projects.pausing_at(Step::Gone, pause)
        });
        let (id, changing) = saved.unwrap();
        let state_dir = server.state_dir.clone();
        let _removal = sent(
            &server,
            Method::DELETE,
            &WORKTREE_PATH.replace("{id}", &path_id(&linked)),
            None,
        );
        on_gone.recv_timeout(HEARD_WITHIN).unwrap();
        let stopping = stopping(server.server);

        let sessions = on_sessions_stopped.recv_timeout(DRAIN_BUDGET + HEARD_WITHIN);
        let closed = changing.closed_within(HEARD_WITHIN);
        let waited = stopping.recv_timeout(RUNTIME_STOP_BUDGET + PAST_THE_BUDGET);
        let leased = SessionLease::acquire(&state_dir, id).is_err();
        resume.send(()).unwrap();
        let stopped = stopping.recv_timeout(HEARD_WITHIN);

        assert_eq!(sessions, Ok(()), "{SESSIONS_LEFT_RUNNING}");
        assert!(closed, "{NEVER_CLOSED}");
        assert!(
            matches!(waited, Err(RecvTimeoutError::Timeout)),
            "{waited:?}"
        );
        assert!(leased, "{LEASE_LET_GO}");
        assert!(matches!(stopped, Ok(Ok(()))), "{stopped:?}");
        assert_eq!(
            SessionDatabase::open_state(&state_dir)
                .unwrap()
                .local_session_cwd(id)
                .unwrap()
                .map(PathBuf::from),
            Some(main)
        );
    }

    /// The change waits until a connection made after it, whose request
    /// never finishes, has been dropped at the end of its lifetime and the
    /// drain budget after it, so a connection that only lived by its
    /// lifetime would be gone by then too.
    #[test_case(Method::DELETE, StatusCode::NO_CONTENT ; "removal")]
    #[test_case(Method::POST, StatusCode::CREATED ; "creation")]
    fn a_worktree_change_that_outlasts_the_connection_lifetime_still_answers(
        method: Method,
        expected: StatusCode,
    ) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let (entered, on_entered) = mpsc::channel();
        let (resume, on_resume) = mpsc::channel();
        let gate = Mutex::new((entered, on_resume));
        let mut ids = None;
        let server = &TestServer::start_with_projects(
            Limits {
                lifetime: SHORT_LIFETIME,
                ..SERVE_LIMITS
            },
            |state_dir| {
                let projects = projects_of(state_dir);
                let added = projects.add(&main).unwrap();
                let created = projects.create(&added.id, Some(BRANCH), None).unwrap();
                ids = Some((added.id, created.id));
                projects.pausing(move |_| {
                    let gate = gate.lock().unwrap();
                    gate.0.send(()).unwrap();
                    gate.1.recv_timeout(HEARD_WITHIN).unwrap();
                })
            },
        );
        let (project_id, worktree_id) = ids.unwrap();
        let (path, body) = if method == Method::POST {
            (
                PROJECT_WORKTREES_PATH.replace("{id}", &project_id),
                Some(json!({ BRANCH_FIELD: OTHER_BRANCH })),
            )
        } else {
            (WORKTREE_PATH.replace("{id}", &worktree_id), None)
        };
        let path = &path;

        let (status, body) = thread::scope(move |scope| {
            let change = scope.spawn(move || signed_in(server, method, path, body));
            on_entered.recv_timeout(HEARD_WITHIN).unwrap();
            let mut later = TcpStream::connect(server.server.url().addr()).unwrap();
            later.set_read_timeout(Some(HEARD_WITHIN)).unwrap();
            later.write_all(UNFINISHED_BODY.as_bytes()).unwrap();
            let dropped = later.read(&mut [0; 1]);
            resume.send(()).unwrap();
            assert!(
                matches!(dropped, Ok(0))
                    || dropped.is_err_and(|error| error.kind() == ErrorKind::ConnectionReset),
                "{NOT_DROPPED}"
            );
            change.join().unwrap()
        });

        assert_eq!(status, expected, "{body}");
    }

    /// The git of a worktree creation runs in a process group of its own,
    /// with the hooks it starts, so the terminal's Ctrl-C never reaches it,
    /// and a stop cut short kills it before it ends.
    #[cfg(unix)]
    #[test]
    fn a_stop_cut_short_kills_the_worktree_git_it_ran_apart() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let hooks = fixture.path(HOOKS);
        fs::create_dir(&hooks).unwrap();
        git(
            &main,
            &["config", "core.hooksPath", &hooks.display().to_string()],
        );
        let project = fixture.projects.add(&main).unwrap();

        assert_a_stop_cut_short_kills(&fixture, &hooks.join(POST_CHECKOUT), || {
            fixture.projects.create(&project.id, Some(BRANCH), None)
        });
    }

    /// A hook that leaves a process holding git's output holds up the
    /// creation no longer than git runs and the output's grace after: it
    /// succeeds, with the process left running.
    #[cfg(unix)]
    #[test]
    fn a_creation_whose_hook_leaves_its_output_open_succeeds() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let hooks = fixture.path(HOOKS);
        fs::create_dir(&hooks).unwrap();
        git(
            &main,
            &["config", "core.hooksPath", &hooks.display().to_string()],
        );
        let pipe = fixture.path(LEFT_RUNNING);
        let mut left = Writer::at(&pipe);
        let hook = hooks.join(POST_CHECKOUT);
        fs::write(
            &hook,
            LEAVES_OUTPUT_OPEN
                .replace("{seconds}", &LEFT_RUNNING_FOR.as_secs().to_string())
                .replace("{left}", &pipe.display().to_string()),
        )
        .unwrap();
        fs::set_permissions(&hook, Permissions::from_mode(EXECUTABLE)).unwrap();
        let project = fixture.projects.add(&main).unwrap();
        let called = Instant::now();

        let created = fixture.projects.create(&project.id, Some(BRANCH), None);

        let took = called.elapsed();
        assert!(created.is_ok(), "{:?}", created.err());
        assert!(took < LEFT_RUNNING_FOR, "{took:?}");
        assert!(left.alive().is_some());
    }

    /// The git status a removal checks the worktree with runs apart too.
    #[cfg(unix)]
    #[test]
    fn a_stop_cut_short_kills_the_status_git_of_a_removal() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let monitor = fixture.path(FSMONITOR);
        git(
            &main,
            &["config", "core.fsmonitor", &monitor.display().to_string()],
        );

        assert_a_stop_cut_short_kills(&fixture, &monitor, || fixture.projects.remove(&created.id));
    }

    /// Installs `hook` for the git `act` starts. Once it runs, a stop is
    /// cut short, and must have killed it, in the group of a git the server
    /// tracked, and with it all the server tracked, by the time it returns.
    #[cfg(unix)]
    fn assert_a_stop_cut_short_kills<T: Send>(
        fixture: &Fixture,
        hook: &Path,
        act: impl FnOnce() -> Result<T, ProjectError> + Send,
    ) {
        let started = fixture.path(HOOK_STARTED);
        fs::write(
            hook,
            HOOK.replace("{started}", &started.display().to_string()),
        )
        .unwrap();
        fs::set_permissions(hook, Permissions::from_mode(EXECUTABLE)).unwrap();
        let mut hook_runs = Writer::at(&started);
        let changing = fixture.projects.changing();
        let _change = changing.start();

        let (finished, apart, ended, all_killed) = thread::scope(|scope| {
            let acting = scope.spawn(act);
            let Some(pid) = hook_runs.pid_within(|| acting.is_finished()) else {
                panic!("{ACT_ENDED_FIRST}: {:?}", acting.join().unwrap().err());
            };
            let tracked = changing.processes().running_within(HEARD_WITHIN);
            // SAFETY: getpgid only reads.
            let apart = tracked.contains(&unsafe { libc::getpgid(pid) });
            changing.cut_short();
            let finished = crate::finish_worktree_changes(&changing);
            let all_killed = changing.kill_within(Duration::ZERO);
            (finished, apart, hook_runs.ended_within(), all_killed)
        });

        assert!(apart, "{NOT_APART}");
        assert!(ended, "{GIT_LEFT_RUNNING}");
        assert!(all_killed, "{GIT_STILL_TRACKED}");
        assert!(
            matches!(finished, Err(crate::ServeError::ChangesUnfinished)),
            "{finished:?}"
        );
    }

    /// A process a test has git start, which writes its process ID to a
    /// named pipe it alone holds open while it lives, so the pipe says
    /// whether it does. Killed when dropped while it does.
    #[cfg(unix)]
    struct Writer {
        pipe: fs::File,
        said: Vec<u8>,
    }

    #[cfg(unix)]
    impl Writer {
        /// Makes the named pipe at `path`, and opens it before the process
        /// starts, so the process can open it to write.
        fn at(path: &Path) -> Self {
            let named = CString::new(path.as_os_str().as_bytes()).unwrap();
            // SAFETY: mkfifo only creates the named pipe at a path this test owns.
            assert_eq!(unsafe { libc::mkfifo(named.as_ptr(), FIFO_MODE) }, 0);
            let pipe = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(path)
                .unwrap();
            Self {
                pipe,
                said: Vec::new(),
            }
        }

        /// Its process ID once it has said it, while it holds the pipe.
        fn alive(&mut self) -> Option<libc::pid_t> {
            let mut chunk = [0; 32];
            loop {
                match (&self.pipe).read(&mut chunk) {
                    Ok(0) => return None,
                    Ok(read) => self.said.extend_from_slice(&chunk[..read]),
                    Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                    Err(error) => panic!("{error}"),
                }
            }
            let line = self.said.strip_suffix(b"\n")?;
            Some(String::from_utf8_lossy(line).parse().unwrap())
        }

        /// Its process ID, heard within [`HEARD_WITHIN`]; `None` when
        /// `ended` says what starts it ended first.
        fn pid_within(&mut self, ended: impl Fn() -> bool) -> Option<libc::pid_t> {
            let called = Instant::now();
            loop {
                if let Some(pid) = self.alive() {
                    return Some(pid);
                }
                if ended() {
                    return None;
                }
                assert!(called.elapsed() < HEARD_WITHIN, "{HOOK_NEVER_RAN}");
                thread::sleep(HANDSHAKE_POLL);
            }
        }

        /// Whether, once it said which it is, it ended within
        /// [`HEARD_WITHIN`]: a kill of its group can reach it a little
        /// after its git has ended.
        fn ended_within(&mut self) -> bool {
            let called = Instant::now();
            while self.alive().is_some() {
                let left = HEARD_WITHIN.saturating_sub(called.elapsed());
                if left.is_zero() {
                    return false;
                }
                let mut ready = libc::pollfd {
                    fd: self.pipe.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                let milliseconds =
                    libc::c_int::try_from(left.as_millis()).unwrap_or(libc::c_int::MAX);
                // SAFETY: poll only writes the events of the one open pipe it
                // is given.
                unsafe { libc::poll(&raw mut ready, 1, milliseconds) };
            }
            true
        }
    }

    #[cfg(unix)]
    impl Drop for Writer {
        fn drop(&mut self) {
            if let Some(pid) = self.alive() {
                // SAFETY: the process is this test's, and its pipe shows it
                // still lives.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
    }

    /// A stop that refuses a removal's git once the host has closed its idle
    /// sessions says only that the worktree was not removed, and the
    /// sessions it closed are closed.
    #[test]
    fn a_removal_a_stop_refuses_after_closing_sessions_says_no_worktree_was_removed() {
        let stopping = Arc::new(OnceLock::<Arc<Changing>>::new());
        let fixture = Fixture::new().pausing({
            let stopping = Arc::clone(&stopping);
            move |_| {
                if let Some(changing) = stopping.get() {
                    changing.kill_within(Duration::ZERO);
                }
            }
        });
        let main = fixture.repository(MAIN);
        let created = fixture.create(&main, Some(BRANCH));
        let id = fixture.session_in(&created.root);
        fixture.hosting(id, &created.root, false, true);
        assert!(stopping.set(fixture.projects.changing()).is_ok());

        let error = fixture.projects.remove(&created.id).unwrap_err();

        assert!(matches!(error, ProjectError::ServerStopping), "{error}");
        assert!(error.message().contains(NO_WORKTREE_CHANGED), "{error}");
        assert_eq!(fixture.host.closed(), [id]);
        assert!(created.root.exists());
    }

    #[test_case(ProjectError::from(stopped_git()) ; "git")]
    #[test_case(ProjectError::from(WorktreeError::Git(stopped_git())) ; "worktree")]
    fn git_a_stop_kept_from_starting_reads_as_the_server_stopping(error: ProjectError) {
        assert_eq!(error.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(error.message().contains(SERVER_STOPPING), "{error}");
    }

    fn stopped_git() -> GitError {
        GitError::Run {
            command: STATUS,
            source: ProcessError::Stopped,
        }
    }

    #[test_case(ProjectError::from(busy_git()) ; "git")]
    #[test_case(ProjectError::from(WorktreeError::Git(busy_git())) ; "worktree")]
    fn git_refused_for_too_much_still_running_reads_as_changes_stuck(error: ProjectError) {
        assert_eq!(error.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(error.message().contains(CHANGES_STUCK), "{error}");
    }

    #[test]
    fn the_docs_say_how_many_git_commands_leave_changes_stuck() {
        assert!(SERVE_API_DOCS.contains(&format!(
            "{STUCK_DOCS_BEFORE}{MAX_IN_FLIGHT}{STUCK_DOCS_AFTER}"
        )));
    }

    fn busy_git() -> GitError {
        GitError::Run {
            command: STATUS,
            source: ProcessError::Busy,
        }
    }

    fn output(root: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .envs(NO_CONFIG)
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Moves `UPSTREAM` to a new commit on top of `from`, leaving the checkout
    /// alone, and answers the commit.
    fn advanced(root: &Path, from: &str) -> String {
        let tree = output(root, &["rev-parse", &format!("{from}^{{tree}}")]);
        let commit = output(root, &["commit-tree", &tree, "-p", from, "-m", OTHER_TITLE]);
        git(root, &["update-ref", UPSTREAM_REF, &commit]);
        commit
    }

    #[test]
    fn a_worktree_tracking_an_upstream_starts_there_and_a_check_out_again_reuses_it() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        git(&main, &["remote", "add", ORIGIN, HOSTED_URL]);
        let first = advanced(&main, HEAD);
        let project = fixture.projects.add(&main).unwrap();
        let check_out = |upstream| {
            fixture
                .projects
                .check_out(&project.id, Some(BRANCH), None, upstream)
                .unwrap()
        };

        let created = check_out(Some(UPSTREAM));
        let root = created.worktree.root.clone();
        assert!(!created.reused);
        assert_eq!(output(&root, &["rev-parse", HEAD]), first);
        assert_eq!(
            output(&root, &["rev-parse", "--symbolic-full-name", "@{upstream}"]),
            UPSTREAM_REF
        );

        let second = advanced(&main, UPSTREAM_REF);
        let reused = check_out(Some(UPSTREAM));
        assert!(reused.reused);
        assert_eq!(reused.worktree, created.worktree);
        assert_eq!(output(&root, &["rev-parse", HEAD]), second);

        advanced(&main, UPSTREAM_REF);
        assert!(check_out(None).reused);
        assert_eq!(output(&root, &["rev-parse", HEAD]), second);
    }

    #[test]
    fn a_branch_tracking_the_upstream_already_is_checked_out_and_fast_forwarded() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        git(&main, &["remote", "add", ORIGIN, HOSTED_URL]);
        git(&main, &["branch", BRANCH]);
        let ahead = advanced(&main, HEAD);
        git(
            &main,
            &["branch", "--set-upstream-to", UPSTREAM_REF, BRANCH],
        );
        let project = fixture.projects.add(&main).unwrap();

        let checkout = fixture
            .projects
            .check_out(&project.id, Some(BRANCH), None, Some(UPSTREAM))
            .unwrap();

        assert!(!checkout.reused);
        assert_eq!(output(&checkout.worktree.root, &["rev-parse", HEAD]), ahead);
    }

    #[test_case(None, false, NO_UPSTREAM ; "local_branch_tracking_nothing")]
    #[test_case(Some(OTHER_UPSTREAM_REF), false, OTHER_UPSTREAM ; "local_branch_tracking_another")]
    #[test_case(Some(OTHER_UPSTREAM_REF), true, OTHER_UPSTREAM ; "worktree_tracking_another")]
    fn a_check_out_never_moves_or_repoints_a_branch_that_exists(
        tracks: Option<&str>,
        in_worktree: bool,
        current: &str,
    ) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        git(&main, &["remote", "add", ORIGIN, HOSTED_URL]);
        git(&main, &["branch", BRANCH]);
        let start = output(&main, &["rev-parse", BRANCH]);
        advanced(&main, HEAD);
        git(&main, &["update-ref", OTHER_UPSTREAM_REF, HEAD]);
        if let Some(tracks) = tracks {
            git(&main, &["branch", "--set-upstream-to", tracks, BRANCH]);
        }
        let project = fixture.projects.add(&main).unwrap();
        if in_worktree {
            fixture
                .projects
                .create(&project.id, Some(BRANCH), None)
                .unwrap();
        }

        let refused = fixture
            .projects
            .check_out(&project.id, Some(BRANCH), None, Some(UPSTREAM))
            .err()
            .unwrap();

        assert!(
            matches!(refused, ProjectError::TracksAnother { .. }),
            "{refused}"
        );
        assert_eq!(refused.status(), StatusCode::CONFLICT);
        assert_eq!(
            refused.message(),
            format!(
                "Branch {BRANCH} already exists and tracks {current}, not {UPSTREAM}. {TRACKS_ANOTHER}"
            )
        );
        assert_eq!(
            output(
                &main,
                &[
                    "for-each-ref",
                    UPSTREAM_FORMAT,
                    &format!("refs/heads/{BRANCH}")
                ]
            ),
            tracks.unwrap_or_default()
        );
        assert_eq!(output(&main, &["rev-parse", BRANCH]), start);
        assert_eq!(
            fixture.only_project().worktrees.unwrap().len(),
            1 + usize::from(in_worktree)
        );
    }

    #[test_case(MAIN, None, StatusCode::CONFLICT ; "branch_of_the_main_checkout")]
    #[test_case(BRANCH, Some("-u"), StatusCode::BAD_REQUEST ; "option_like_upstream")]
    #[test_case(BRANCH, Some("origin/nowhere"), StatusCode::BAD_REQUEST ; "upstream_naming_no_commit")]
    fn a_check_out_git_cannot_make_here_is_refused(
        branch: &str,
        upstream: Option<&str>,
        status: StatusCode,
    ) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let project = fixture.projects.add(&main).unwrap();

        let refused = fixture
            .projects
            .check_out(&project.id, Some(branch), None, upstream)
            .err()
            .unwrap();

        assert_eq!(refused.status(), status, "{refused}");
        match upstream {
            None => assert!(
                matches!(&refused, ProjectError::CheckedOutInMain(named) if named == MAIN),
                "{refused}"
            ),
            Some(upstream) if upstream.starts_with('-') => {
                assert_eq!(refused.message(), UPSTREAM_OPTION);
            }
            Some(upstream) => assert!(refused.message().contains(upstream), "{refused}"),
        }
        assert!(!has_branch(&main, BRANCH));
    }

    fn fresh(source: &Path, expected: Option<&str>) -> CreateFreshWorktree {
        CreateFreshWorktree {
            source: path_id(source),
            expected_branch: expected.map(str::to_owned),
            branch: None,
            base: None,
        }
    }

    fn diverged(fixture: &Fixture) -> (PathBuf, PathBuf, String) {
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        git(
            &linked,
            &[
                "commit",
                "--quiet",
                "--allow-empty",
                "--message",
                OTHER_TITLE,
            ],
        );
        fs::write(linked.join(CHANGED), TITLE).unwrap();
        let id = fixture.projects.add(&main).unwrap().id;
        (main, linked, id)
    }

    #[test_case(Some(BRANCH) ; "on_a_branch")]
    #[test_case(None ; "detached")]
    fn a_fresh_worktree_starts_at_its_checkouts_commit_and_leaves_its_changes(
        expected: Option<&str>,
    ) {
        let fixture = Fixture::new();
        let (main, linked, id) = diverged(&fixture);
        if expected.is_none() {
            git(&linked, &["switch", "--quiet", "--detach"]);
        }
        let head = output(&linked, &["rev-parse", HEAD]);

        let created = fixture
            .projects
            .create_fresh(&id, &fresh(&linked, expected))
            .unwrap();

        assert_ne!(created.root, linked);
        let branch = created.branch.clone().unwrap();
        assert!(branch.starts_with(GENERATED_BRANCH_PREFIX), "{branch}");
        assert_eq!(output(&created.root, &["rev-parse", HEAD]), head);
        assert_ne!(output(&main, &["rev-parse", HEAD]), head);
        assert!(!created.root.join(CHANGED).exists());
        assert!(linked.join(CHANGED).exists());
        assert!(fixture.only_project().worktrees.unwrap().contains(&created));
    }

    #[test]
    fn a_fresh_worktree_takes_the_branch_and_base_it_is_given() {
        let fixture = Fixture::new();
        let (main, linked, id) = diverged(&fixture);

        let created = fixture
            .projects
            .create_fresh(
                &id,
                &CreateFreshWorktree {
                    branch: Some(OTHER_BRANCH.to_owned()),
                    base: Some(MAIN.to_owned()),
                    ..fresh(&linked, Some(BRANCH))
                },
            )
            .unwrap();

        assert_eq!(created.branch.as_deref(), Some(OTHER_BRANCH));
        assert_eq!(
            output(&created.root, &["rev-parse", HEAD]),
            output(&main, &["rev-parse", HEAD])
        );
    }

    #[test_case(MAIN ; "checked_out_in_the_main_checkout")]
    #[test_case(BRANCH ; "checked_out_in_a_linked_worktree")]
    #[test_case(OTHER_BRANCH ; "checked_out_nowhere")]
    fn a_fresh_worktree_never_takes_a_branch_that_exists(branch: &str) {
        let fixture = Fixture::new();
        let (main, _, id) = diverged(&fixture);
        git(&main, &["branch", OTHER_BRANCH]);
        let start = output(&main, &["rev-parse", branch]);
        let before = fixture.only_project().worktrees.unwrap();

        let refused = fixture
            .projects
            .create_fresh(
                &id,
                &CreateFreshWorktree {
                    branch: Some(branch.to_owned()),
                    ..fresh(&main, Some(MAIN))
                },
            )
            .unwrap_err();

        assert_eq!(refused.status(), StatusCode::CONFLICT, "{refused}");
        assert_eq!(fixture.only_project().worktrees.unwrap(), before);
        assert_eq!(output(&main, &["rev-parse", branch]), start);
    }

    #[test_case(Some(MAIN), false, "branch feature/login", "branch main" ; "on_another_branch")]
    #[test_case(None, false, "branch feature/login", "a detached HEAD" ; "on_a_branch_since")]
    #[test_case(Some(BRANCH), true, "a detached HEAD", "branch feature/login" ; "detached_since")]
    fn a_checkout_that_moved_since_it_was_chosen_is_refused(
        expected: Option<&str>,
        detach: bool,
        now: &str,
        was: &str,
    ) {
        let fixture = Fixture::new();
        let (_, linked, id) = diverged(&fixture);
        if detach {
            git(&linked, &["switch", "--quiet", "--detach"]);
        }

        let refused = fixture
            .projects
            .create_fresh(&id, &fresh(&linked, expected))
            .unwrap_err();

        assert_eq!(refused.status(), StatusCode::CONFLICT, "{refused}");
        assert_eq!(
            refused.message(),
            format!(
                "{} is on {now} now, not {was}. {CHOOSE_SOURCE_AGAIN}",
                linked.display()
            )
        );
        assert_eq!(fixture.only_project().worktrees.unwrap().len(), 2);
    }

    enum Unlisted {
        OfAnotherProject,
        OutsideTheRoots,
        Deleted,
    }

    #[test_case(Unlisted::OfAnotherProject ; "of_another_project")]
    #[test_case(Unlisted::OutsideTheRoots ; "outside_the_roots")]
    #[test_case(Unlisted::Deleted ; "deleted")]
    fn a_source_the_project_does_not_list_is_unknown(unlisted: Unlisted) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let linked = fixture.path(LINKED);
        add_worktree(&main, &linked);
        let projects = match unlisted {
            Unlisted::OutsideTheRoots => within(&fixture, &[MAIN]),
            Unlisted::OfAnotherProject | Unlisted::Deleted => fixture.rebuilt(),
        };
        let id = projects.add(&main).unwrap().id;
        let (source, expected) = match unlisted {
            Unlisted::OfAnotherProject => {
                let other = fixture.repository(LIBRARY);
                projects.add(&other).unwrap();
                (other, MAIN)
            }
            Unlisted::OutsideTheRoots => (linked, BRANCH),
            Unlisted::Deleted => {
                fs::remove_dir_all(&linked).unwrap();
                (linked, BRANCH)
            }
        };

        let refused = projects
            .create_fresh(&id, &fresh(&source, Some(expected)))
            .unwrap_err();

        assert!(
            matches!(&refused, ProjectError::UnknownWorktree(named) if *named == path_id(&source)),
            "{refused}"
        );
        assert_eq!(refused.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn a_checkout_with_no_commit_yet_is_refused_as_such() {
        let fixture = Fixture::new();
        let root = fixture.path(MAIN);
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "--quiet", "--initial-branch=main"]);
        let id = fixture.projects.add(&root).unwrap().id;

        let refused = fixture
            .projects
            .create_fresh(&id, &fresh(&root, Some(MAIN)))
            .unwrap_err();

        assert!(
            matches!(&refused, ProjectError::NoCommitYet(named) if *named == root),
            "{refused}"
        );
        assert_eq!(refused.status(), StatusCode::CONFLICT);
    }

    #[test_case(false ; "deleted")]
    #[test_case(true ; "replaced_by_another_repository")]
    fn a_source_that_leaves_the_repository_after_the_listing_is_unknown(replaced: bool) {
        let fixture = Fixture::new().pausing(move |linked| {
            fs::remove_dir_all(linked).unwrap();
            if replaced {
                fs::create_dir(linked).unwrap();
                git(linked, &["init", "--quiet", "--initial-branch", BRANCH]);
            }
        });
        let (main, linked, id) = diverged(&fixture);
        let before = output(&main, &["for-each-ref"]);

        let refused = fixture
            .projects
            .create_fresh(&id, &fresh(&linked, Some(BRANCH)))
            .unwrap_err();

        assert!(
            matches!(&refused, ProjectError::UnknownWorktree(named) if *named == path_id(&linked)),
            "{refused}"
        );
        assert_eq!(output(&main, &["for-each-ref"]), before);
        assert!(
            !fixture
                .state_dir
                .persistent_path()
                .join(WORKTREES_DIRECTORY)
                .exists()
        );
    }

    #[test_case(&[MAIN], false ; "outside_the_roots")]
    #[test_case(&[""], true ; "inside_the_roots")]
    fn a_fresh_worktree_goes_only_where_the_roots_reach(roots: &[&str], reached: bool) {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let projects = within(&fixture, roots);
        let id = projects.add(&main).unwrap().id;
        let destination = fixture
            .state_dir
            .persistent_path()
            .join(WORKTREES_DIRECTORY);

        let created = projects.create_fresh(
            &id,
            &CreateFreshWorktree {
                branch: Some(BRANCH.to_owned()),
                ..fresh(&main, Some(MAIN))
            },
        );

        match created {
            Ok(created) => {
                assert!(reached);
                assert!(created.root.starts_with(&destination), "{created:?}");
            }
            Err(refused) => {
                assert!(!reached, "{refused}");
                assert!(
                    matches!(&refused, ProjectError::OutsideRoots(path) if path.starts_with(&destination)),
                    "{refused}"
                );
                assert_eq!(refused.status(), StatusCode::FORBIDDEN);
                assert!(!destination.exists());
                assert!(!has_branch(&main, BRANCH));
            }
        }
    }

    /// Projects within `roots` as a linked node's live policy holds them.
    fn within_policy(fixture: &Fixture, roots: &[&str]) -> (Projects, LiveNodePolicy) {
        let roots: Vec<PathBuf> = roots.iter().map(|root| fixture.path(root)).collect();
        let policy = LiveNodePolicy::from(NodePolicy {
            roots: Arc::new(Roots::new(&roots).unwrap()),
            services: LinkService::ALL.into(),
            max_permission_mode: PermissionMode::Auto,
            allow_new_sessions: true,
        });
        let projects =
            projects_of(&fixture.state_dir).within(Arc::new(Roots::live(policy.clone())));
        (projects, policy)
    }

    #[test]
    fn a_node_lets_hubs_reach_only_its_own_worktrees_of_repositories_in_its_roots() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        let library = fixture.repository(LIBRARY);
        let elsewhere = fixture.path(LINKED);
        add_worktree(&main, &elsewhere);
        let foreign = fixture
            .state_dir
            .persistent_path()
            .join(WORKTREES_DIRECTORY)
            .join(LIBRARY)
            .join(LINKED);
        add_worktree(&library, &foreign);
        let (projects, policy) = within_policy(&fixture, &[MAIN]);
        let id = projects.add(&main).unwrap().id;

        let created = projects
            .create_fresh(
                &id,
                &CreateFreshWorktree {
                    branch: Some(OTHER_BRANCH.to_owned()),
                    ..fresh(&main, Some(MAIN))
                },
            )
            .unwrap();

        let reached = policy.snapshot();
        assert!(reached.reaches(&created.root));
        assert!(
            reached
                .wire()
                .roots
                .contains(&created.root.display().to_string())
        );
        assert!(!reached.reaches(&elsewhere));
        assert!(!reached.reaches(&foreign));
        assert!(projects.worktrees(&id).unwrap().contains(&created));
    }

    #[test]
    fn a_bare_repository_starts_a_fresh_worktree_from_its_listed_checkout() {
        let fixture = Fixture::new();
        let (bare, linked) = fixture.bare_with_worktree();
        let id = fixture.only_project().id;

        let created = fixture
            .projects
            .create_fresh(&id, &fresh(&linked, Some(BRANCH)))
            .unwrap();

        assert_eq!(
            output(&created.root, &["rev-parse", HEAD]),
            output(&linked, &["rev-parse", HEAD])
        );
        assert_eq!(
            created.root.parent().and_then(Path::file_name),
            bare.file_name()
        );
    }

    #[test]
    fn a_fresh_worktree_is_created_once_and_needs_the_expected_branch_over_the_api() {
        let server = TestServer::start();
        let fixture = Fixture::new();
        let root = fixture.repository(MAIN);
        let (status, body) = signed_in(
            &server,
            Method::POST,
            PROJECTS_PATH,
            Some(json!({ PATH_FIELD: root })),
        );
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let project: Value = serde_json::from_str(&body).unwrap();
        let id = project[ID_FIELD].as_str().unwrap();
        let fresh_path = FRESH_WORKTREES_PATH.replace("{id}", id);
        let source = path_id(&root);
        let create = |expected: Option<Value>| {
            let mut request = json!({ SOURCE_FIELD: source, BRANCH_FIELD: BRANCH });
            if let Some(expected) = expected {
                request[EXPECTED_BRANCH_FIELD] = expected;
            }
            signed_in(&server, Method::POST, &fresh_path, Some(request))
        };

        let (status, body) = create(None);
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        let (status, body) = create(Some(Value::Null));
        assert_eq!(status, StatusCode::CONFLICT, "{body}");

        let (status, body) = create(Some(json!(MAIN)));
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let created: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(created[BRANCH_FIELD], BRANCH);
        let (status, body) = signed_in(
            &server,
            Method::GET,
            &PROJECT_WORKTREES_PATH.replace("{id}", id),
            None,
        );
        assert_eq!(status, StatusCode::OK, "{body}");
        let listed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(listed[1], created);

        let (status, body) = create(Some(json!(MAIN)));
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let (_, body) = signed_in(
            &server,
            Method::GET,
            &PROJECT_WORKTREES_PATH.replace("{id}", id),
            None,
        );
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), listed);
    }

    #[test]
    fn a_suggested_fresh_worktree_name_is_free_and_taken_as_given_over_the_api() {
        let server = TestServer::start();
        let fixture = Fixture::new();
        let root = fixture.repository(MAIN);
        let (_, body) = signed_in(
            &server,
            Method::POST,
            PROJECTS_PATH,
            Some(json!({ PATH_FIELD: root })),
        );
        let project: Value = serde_json::from_str(&body).unwrap();
        let fresh_path = FRESH_WORKTREES_PATH.replace("{id}", project[ID_FIELD].as_str().unwrap());

        let (status, body) = signed_in(&server, Method::GET, &fresh_path, None);
        assert_eq!(status, StatusCode::OK, "{body}");
        let suggested: Value = serde_json::from_str(&body).unwrap();
        let branch = suggested[BRANCH_FIELD].as_str().unwrap();
        assert!(branch.starts_with(GENERATED_BRANCH_PREFIX), "{branch}");
        assert!(!has_branch(&root, branch));

        let (status, body) = signed_in(
            &server,
            Method::POST,
            &fresh_path,
            Some(
                json!({ SOURCE_FIELD: path_id(&root), EXPECTED_BRANCH_FIELD: MAIN, BRANCH_FIELD: branch }),
            ),
        );
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()[BRANCH_FIELD],
            branch
        );

        let unknown = FRESH_WORKTREES_PATH.replace("{id}", &path_id(&fixture.path(LIBRARY)));
        let (status, body) = signed_in(&server, Method::GET, &unknown, None);
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    }

    #[test_case(Some(HOSTED_URL) => Some((HOSTED_HOST.to_owned(), HOSTED_PATH.to_owned())) ; "hosted")]
    #[test_case(None => None ; "unhosted")]
    fn a_worktree_row_says_where_its_code_host_keeps_it(
        url: Option<&str>,
    ) -> Option<(String, String)> {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        if let Some(url) = url {
            git(&main, &["remote", "add", ORIGIN, url]);
        }
        fixture.projects.add(&main).unwrap();

        let worktrees = fixture.only_project().worktrees.unwrap();

        worktrees[0]
            .remote
            .clone()
            .map(|remote| (remote.host, remote.path))
    }

    #[test]
    fn a_remote_added_after_a_listing_shows_in_the_next() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        fixture.projects.add(&main).unwrap();
        assert_eq!(fixture.only_project().worktrees.unwrap()[0].remote, None);
        git(&main, &["remote", "add", ORIGIN, HOSTED_URL]);

        let remote = fixture.only_project().worktrees.unwrap()[0].remote.clone();

        assert_eq!(
            remote.map(|remote| (remote.host, remote.path)),
            Some((HOSTED_HOST.to_owned(), HOSTED_PATH.to_owned()))
        );
    }

    #[test]
    fn a_worktree_row_lists_every_remote_with_a_page_the_tracked_one_first() {
        let fixture = Fixture::new();
        let main = fixture.repository(MAIN);
        git(&main, &["remote", "add", ORIGIN, HOSTED_URL]);
        git(&main, &["remote", "add", TRACKED_REMOTE, PORTED_URL]);
        let local = fixture.path(LOCAL_REMOTE);
        git(
            &main,
            &["remote", "add", LOCAL_REMOTE, &local.to_string_lossy()],
        );
        git(
            &main,
            &["config", &format!("branch.{MAIN}.remote"), TRACKED_REMOTE],
        );
        fixture.projects.add(&main).unwrap();

        let worktrees = fixture.only_project().worktrees.unwrap();

        assert_eq!(
            worktrees[0].remotes,
            [
                NamedRemoteRef {
                    name: TRACKED_REMOTE.to_owned(),
                    host: PORTED_HOST.to_owned(),
                    path: HOSTED_PATH.to_owned(),
                },
                NamedRemoteRef {
                    name: ORIGIN.to_owned(),
                    host: HOSTED_HOST.to_owned(),
                    path: HOSTED_PATH.to_owned(),
                },
            ]
        );
    }

    /// Where a clone request points its parent.
    #[derive(Clone, Copy)]
    enum Parent {
        Unnamed,
        File,
        Directory,
    }

    fn clone_request(fixture: &Fixture, parent: Parent, name: Option<&str>) -> CloneProject {
        let parent = match parent {
            Parent::Unnamed => PathBuf::new(),
            Parent::File => {
                let file = fixture.path(TRACKED);
                fs::write(&file, TITLE).unwrap();
                file
            }
            Parent::Directory => fixture.temp.path().canonicalize().unwrap(),
        };
        CloneProject {
            id: CLONE_RUN.into(),
            https_url: UNREACHABLE_URL.into(),
            ssh_url: None,
            parent,
            name: name.map(Into::into),
        }
    }

    #[test_case(Parent::Unnamed, None, CHOOSE_DESTINATION ; "no_parent")]
    #[test_case(Parent::File, None, NOT_A_DIRECTORY ; "parent_is_a_file")]
    #[test_case(Parent::Directory, Some(BLOCKER), NOT_EMPTY ; "folder_not_empty")]
    #[test_case(Parent::Directory, Some(".hidden"), FOLDER_NAME ; "dot_folder")]
    #[test_case(Parent::Directory, Some("a/b"), FOLDER_NAME ; "nested_folder")]
    #[test_case(Parent::Directory, Some("c:repo"), FOLDER_NAME ; "drive_or_stream_colon")]
    #[test_case(Parent::Directory, Some("a\\.."), FOLDER_NAME ; "backslash_parent")]
    fn a_clone_destination_that_cannot_take_it_is_refused(
        parent: Parent,
        name: Option<&str>,
        sentence: &str,
    ) {
        let fixture = Fixture::new();
        fs::create_dir(fixture.path(BLOCKER)).unwrap();
        fs::write(fixture.path(BLOCKER).join(TRACKED), TITLE).unwrap();

        let refused = fixture
            .projects
            .clone_project(clone_request(&fixture, parent, name))
            .unwrap_err();

        assert_eq!(refused.status(), StatusCode::BAD_REQUEST, "{refused}");
        assert!(refused.message().contains(sentence), "{refused}");
    }

    #[test_case("not an id", UNREACHABLE_URL, CLONE_ID ; "bad_id")]
    #[test_case(CLONE_RUN, "http://127.0.0.1:1/team/repo.git", INVALID_URL ; "plain_http")]
    #[test_case(CLONE_RUN, "--upload-pack=touch", INVALID_URL ; "option_like_url")]
    fn a_clone_request_git_must_not_see_is_refused(id: &str, url: &str, sentence: &str) {
        let fixture = Fixture::new();
        let request = CloneProject {
            id: id.into(),
            https_url: url.into(),
            ..clone_request(&fixture, Parent::Directory, None)
        };

        let refused = fixture.projects.clone_project(request).unwrap_err();

        assert_eq!(refused.status(), StatusCode::BAD_REQUEST, "{refused}");
        assert_eq!(refused.message(), sentence);
    }

    #[test_case(false ; "new_folder")]
    #[test_case(true ; "empty_folder")]
    fn a_failed_clone_says_what_git_said_and_leaves_the_folder_as_it_was(existed: bool) {
        let fixture = Fixture::new();
        let destination = fixture.path(LIBRARY);
        if existed {
            fs::create_dir(&destination).unwrap();
        }

        let refused = fixture
            .projects
            .clone_project(clone_request(&fixture, Parent::Directory, Some(LIBRARY)))
            .unwrap_err();

        assert_eq!(refused.status(), StatusCode::BAD_GATEWAY, "{refused}");
        assert!(
            refused
                .message()
                .starts_with(&format!("{UNREACHABLE_URL}: ")),
            "{refused}"
        );
        assert_eq!(destination.exists(), existed);
        if existed {
            assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
        }
        assert!(fixture.projects.list().unwrap().is_empty());
        assert!(fixture.projects.changing.clones().is_empty());
    }

    #[test]
    fn a_second_clone_into_a_folder_one_fills_is_refused() {
        let fixture = Fixture::new();
        let destination = fixture.path(LIBRARY);
        let _running = fixture
            .projects
            .changing
            .start_clone(OTHER_CLONE_RUN, &destination)
            .unwrap();

        let refused = fixture
            .projects
            .clone_project(clone_request(&fixture, Parent::Directory, Some(LIBRARY)))
            .unwrap_err();

        assert!(
            matches!(refused, ProjectError::CloningThere(_)),
            "{refused}"
        );
        assert_eq!(refused.status(), StatusCode::CONFLICT);
        assert_eq!(
            refused.message(),
            format!("{} {CLONE_THERE}", destination.display())
        );
        assert!(!destination.exists());
    }

    #[test]
    fn a_cancelled_clone_answers_cancelled_and_leaves_nothing() {
        let fixture = Fixture::new();
        let silent = std::net::TcpListener::bind((LOCALHOST, 0)).unwrap();
        let request = CloneProject {
            https_url: format!(
                "https://{LOCALHOST}:{}/team/repo.git",
                silent.local_addr().unwrap().port()
            ),
            ..clone_request(&fixture, Parent::Directory, Some(LIBRARY))
        };

        let refused = thread::scope(|scope| {
            let cloning = scope.spawn(|| fixture.projects.clone_project(request));
            let deadline = Instant::now() + HEARD_WITHIN;
            while !fixture.projects.changing.clones().contains_key(CLONE_RUN) {
                assert!(Instant::now() < deadline, "the clone never started");
                thread::sleep(SHORT_WAIT);
            }
            fixture.projects.changing.cancel_clone(CLONE_RUN);
            cloning.join().unwrap().unwrap_err()
        });

        assert!(matches!(refused, ProjectError::CloneCancelled), "{refused}");
        assert_eq!(refused.status(), StatusCode::CONFLICT);
        assert!(!fixture.path(LIBRARY).exists());
    }

    #[test]
    fn git_clones_into_the_folder_with_the_machines_own_access() {
        let fixture = Fixture::new();
        let source = fixture.repository(MAIN);
        let destination = fixture.path(LIBRARY);

        clone_into(
            &format!("file://{}", source.display()),
            &destination,
            &ProcessGroups::default(),
        )
        .unwrap();

        assert_eq!(
            fs::read_to_string(destination.join(TRACKED)).unwrap(),
            TITLE
        );
        assert_eq!(
            fixture.projects.add(&destination).unwrap().root,
            destination
        );
    }

    #[test_case("https://github.com/team/repo.git" ; "https")]
    #[test_case("git@github.com:team/repo.git" ; "scp_like")]
    #[test_case("https://gitlab.com/group/sub/repo/" ; "trailing_slash")]
    #[test_case("ssh://git@gitlab.com/group/repo" ; "no_suffix")]
    fn a_clone_takes_the_repositorys_name_for_its_folder(url: &str) {
        assert_eq!(repository_name(url), REPOSITORY);
    }

    #[test]
    fn a_reused_worktree_and_a_cancel_answer_over_the_api() {
        let server = TestServer::start();
        let fixture = Fixture::new();
        let root = fixture.repository(MAIN);
        let (_, body) = signed_in(
            &server,
            Method::POST,
            PROJECTS_PATH,
            Some(json!({ PATH_FIELD: root })),
        );
        let project: Value = serde_json::from_str(&body).unwrap();
        let worktrees_path =
            PROJECT_WORKTREES_PATH.replace("{id}", project[ID_FIELD].as_str().unwrap());
        let create = || {
            signed_in(
                &server,
                Method::POST,
                &worktrees_path,
                Some(json!({ BRANCH_FIELD: BRANCH })),
            )
        };

        let (created, first) = create();
        let (reused, second) = create();
        let (cancelled, _) = signed_in(
            &server,
            Method::DELETE,
            &CLONE_RUN_PATH.replace("{id}", CLONE_RUN),
            None,
        );
        let (refused, refusal) = signed_in(
            &server,
            Method::POST,
            CLONE_PATH,
            Some(json!({"id": CLONE_RUN, "https_url": UNREACHABLE_URL, "parent": ""})),
        );

        assert_eq!(created, StatusCode::CREATED, "{first}");
        assert_eq!(reused, StatusCode::OK, "{second}");
        assert_eq!(first, second);
        assert_eq!(cancelled, StatusCode::NO_CONTENT);
        assert_eq!(refused, StatusCode::BAD_REQUEST, "{refusal}");
        assert!(refusal.contains(CHOOSE_DESTINATION), "{refusal}");
    }
}
