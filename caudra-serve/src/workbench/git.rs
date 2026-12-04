use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::ops::Not;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use caudra_agent::media_diff::{self, MediaKind, Summary};
use caudra_diff::wire::{VERSION, content_hash};
use caudra_diff::{ENGINE_REVISION, Effort};
use caudra_files::fs::confined::{self, MAX_FILE_BYTES, Root};
use caudra_files::fs::tree::GitMark;
use caudra_files::scm::engine::{Checked, Engine, GRAPH_PAGE_LIMIT, Sides as ReadSides, SidesOf};
use caudra_files::scm::ops::{
    self, AbortRequest, BranchRequest, CommitRequest, DeleteBranchRequest,
    DeleteRemoteBranchRequest, DeleteTagRequest, FetchRequest, GitOutput, MergeRequest, OpsError,
    PublishRequest, Published, PullRequest, PushRequest, Ran, RevisionRequest, Runner, StashAction,
    StashEntryRequest, StashRequest, SwitchRequest, TagRequest, Undone,
};
use caudra_files::scm::remote::WebRemote;
use caudra_files::scm::repo::{
    BranchStates, Commit, CommitPath, GraphPage, HISTORY_WALK_LIMIT, HistorySource, HunkAction,
    HunkEdit, HunkError, IndexKind, IndexedFile, LineStats, Operation, Ref, Refs, Repo, ScmError,
    SideAt, Stash, Template, TemplatePaths, Upstream,
};
use caudra_storage::commit_origins::CommitOrigin;
use caudra_storage::id::SessionId;
use caudra_storage::origin_spool::OriginSpool;
use caudra_storage::sessions::{SessionDatabase, SessionError};
use caudra_terminal_host::bounded_process::{
    Finished, ProcessError, ProcessGroups, run_apart, run_detached,
};
use http::header::ETAG;
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use thiserror::Error;
use tokio::time::timeout;
use tracing::warn;

use super::compare;
use super::diffs::StructureKey;
use super::files::{WEAK_PREFIX, bytes_response, not_modified, preview_type};
use super::sheets::{self, CONVERSION_WAIT, CONVERSIONS, CONVERSIONS_BUSY, blocking_with};
use super::{Access, ApiError, run, run_while_asked};
use crate::lifetime::Lifetime;
use crate::media;
use crate::node::NodeState;

const MAX_PATHS: usize = 1000;
const GRAPH_PAGE: usize = 100;
pub(super) const MAX_GRAPH_PAGE: usize = GRAPH_PAGE_LIMIT;
/// How long a git operation holds the connection open: past
/// [`ops::GIT_TIMEOUT`], so the reply reports git's own deadline.
const GIT_LIFETIME: Duration = Duration::from_secs(125);
pub(super) const PATHS_REQUIRED: &str = "Provide between 1 and 1000 file paths";
const NOT_ROOT: &str = "The repository must be rooted at this worktree";
pub(super) const GRAPH_RANGE: &str =
    "Use a graph page size of 1 to 200 and an offset at most 10000";
pub(super) const ORIGINS_RANGE: &str = "List 1 to 200 commit IDs, separated by commas";
pub(super) const NO_TEXT_DIFF: &str = "A binary file has no text diff to preview";
pub(super) const NO_SIDE: &str = "This side of the diff has no such file";
pub(super) const NO_SUMMARY: &str = "Only drawings and workbooks have a change summary";
const PREVIEW_LIMITED: &str = "Too many diff previews for this worktree. Try again shortly";
pub(super) const REF_REQUIRED: &str = "Name the branch, remote branch or tag whose history to show";
pub(super) const HIDDEN_REMOTES: &str = "List the remotes to hide as a JSON list of remote names";
pub(super) const HUNK_TARGET: &str =
    "Stage or revert a hunk of the working tree's changes, or unstage a hunk of the staged ones";
pub(super) const TEMPLATE_PATHS: &str =
    "List the template files and directories as JSON lists of at most 16 short paths";
pub(super) const MAX_TEMPLATE_PATHS: usize = 16;
const MAX_TEMPLATE_PATH: usize = 256;
/// Publishing adds or moves the remote and pushes, once over SSH and once
/// over HTTPS at most.
const PUBLISH_COMMANDS: u32 = 4;
const PUBLISH_LIFETIME: Duration = GIT_LIFETIME.saturating_mul(PUBLISH_COMMANDS);

#[derive(Clone, Serialize, PartialEq, Eq)]
pub(super) struct StatusEntry {
    pub path: String,
    /// Where a rename moved the file from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub status: String,
    /// Another repository inside this one, which the browser can only reveal.
    #[serde(skip_serializing_if = "Not::not")]
    pub repository: bool,
}

/// Where the repository lives on its code host, so the hub can find the
/// change requests of its branches.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub(crate) struct RemoteRef {
    /// Lowercase, with the port an HTTP(S) URL named, as a connection's host has.
    pub host: String,
    pub path: String,
}

impl From<WebRemote> for RemoteRef {
    fn from(web: WebRemote) -> Self {
        Self {
            host: web.authority().to_ascii_lowercase(),
            path: web.path().to_owned(),
        }
    }
}

#[derive(Clone, Serialize, PartialEq, Eq)]
pub(super) struct StatusReply {
    pub branch: Option<String>,
    /// The fetch URL of the upstream's remote, else of the default remote.
    pub remote: Option<RemoteRef>,
    /// Paths a merge, rebase, cherry-pick or stash left conflicted. They are
    /// listed here only, never under staged or unstaged.
    pub conflicts: Vec<StatusEntry>,
    pub staged: Vec<StatusEntry>,
    pub unstaged: Vec<StatusEntry>,
    pub untracked: Vec<StatusEntry>,
    pub truncated: bool,
    /// The merge, cherry-pick, revert or rebase that stopped partway, which
    /// the view offers to abort.
    pub operation: Option<Operation>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum GraphSource {
    #[default]
    Auto,
    Local,
    Tracked,
    All,
    Ref,
}

#[derive(Deserialize)]
pub(super) struct GraphQuery {
    #[serde(default)]
    source: GraphSource,
    #[serde(rename = "ref")]
    reference: Option<String>,
    /// A JSON list of the remotes whose branches `all` leaves out.
    hide_remotes: Option<String>,
    #[serde(default)]
    offset: usize,
    #[serde(default = "graph_page")]
    limit: usize,
}

fn graph_page() -> usize {
    GRAPH_PAGE
}

#[derive(Serialize)]
pub(super) struct GraphReply {
    #[serde(flatten)]
    pub page: GraphPage,
    /// The session that made each commit of the page a session made.
    pub origins: BTreeMap<String, CommitOriginReply>,
}

#[derive(Deserialize)]
pub(super) struct OriginsQuery {
    /// The commit IDs to look up, separated by commas.
    #[serde(default)]
    commits: String,
}

#[derive(Serialize)]
pub(super) struct OriginsReply {
    /// The session that made each listed commit a session made.
    pub origins: BTreeMap<String, CommitOriginReply>,
}

#[derive(Serialize)]
pub(super) struct CommitOriginReply {
    pub session: SessionId,
    pub title: String,
    pub cwd: String,
}

impl From<CommitOrigin> for CommitOriginReply {
    fn from(origin: CommitOrigin) -> Self {
        Self {
            session: origin.session,
            title: origin.title,
            cwd: origin.cwd,
        }
    }
}

/// Why the sessions that made some commits could not be read.
#[derive(Debug, Error)]
enum OriginsError {
    #[error(transparent)]
    Repository(#[from] ScmError),
    #[error(transparent)]
    Store(#[from] SessionError),
}

#[derive(Serialize)]
pub(super) struct RefsReply {
    #[serde(flatten)]
    pub refs: Refs,
    pub upstream: Option<Upstream>,
    pub remote_names: Vec<String>,
    pub branch_states: BranchStates,
    /// When the repository last fetched, in Unix seconds.
    pub fetched_at: Option<u64>,
}

#[derive(Deserialize)]
pub(super) struct CommitQuery {
    id: String,
}

#[derive(Serialize)]
pub(super) struct CommitFile {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub status: String,
    pub stats: Option<LineStats>,
}

#[derive(Serialize)]
pub(super) struct CommitDetail {
    #[serde(flatten)]
    pub commit: Commit,
    pub refs: Vec<Ref>,
    pub files: Vec<CommitFile>,
    pub truncated: bool,
    /// How many paths changed, those left out of `files` included.
    pub total: usize,
    /// The commit's page on the code host the upstream remote lives on.
    pub web_url: Option<String>,
    /// Whether the commit sits at a shallow clone's edge, its parents never
    /// fetched.
    pub boundary: bool,
    /// The session that made the commit, when a session did.
    pub origin: Option<CommitOriginReply>,
}

#[derive(Deserialize)]
pub(super) struct RangeQuery {
    base: String,
    head: String,
}

/// What changed from `base` to `head`.
#[derive(Serialize)]
pub(super) struct RangeReply {
    pub files: Vec<CommitFile>,
    pub truncated: bool,
    /// How many paths changed, those left out of `files` included.
    pub total: usize,
}

#[derive(Serialize)]
pub(super) struct StashesReply {
    pub stashes: Vec<Stash>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum DiffTarget {
    #[default]
    Working,
    Staged,
    Commit,
    Range,
    /// `base` against `revision`, each a commit id or, when absent, the
    /// working tree.
    Compare,
}

#[derive(Deserialize)]
pub(super) struct DiffQuery {
    path: String,
    /// The path a rename moved the file from, where its old side is read.
    from: Option<String>,
    #[serde(default)]
    target: DiffTarget,
    revision: Option<String>,
    base: Option<String>,
}

#[derive(Serialize)]
pub(super) struct DiffReply {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub old: String,
    pub new: String,
    pub binary: bool,
    /// The [`Structure`](caudra_diff::wire::Structure) of `old` to `new`,
    /// `None` for a binary file.
    pub structure: Option<Arc<RawValue>>,
    /// What a binary file's sides hold, sent only for a binary file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sides: Option<BinarySides>,
}

/// Both sides of a binary diff, each `None` where the target has no file.
#[derive(Serialize)]
pub(super) struct BinarySides {
    pub old: Option<BinarySide>,
    pub new: Option<BinarySide>,
    /// The first byte offset where the sides differ, `None` when either side
    /// is absent or both are the same.
    pub first_difference: Option<u64>,
}

#[derive(Serialize)]
pub(super) struct BinarySide {
    pub size: u64,
    /// The content type the bytes sniff as.
    pub kind: &'static str,
    pub hash: String,
}

impl BinarySides {
    fn new(old: Option<&[u8]>, new: Option<&[u8]>, old_hash: &str, new_hash: &str) -> Self {
        let side = |bytes: &[u8], hash: &str| BinarySide {
            size: bytes.len() as u64,
            kind: media::content_type(bytes).0,
            hash: hash.to_owned(),
        };
        Self {
            old: old.map(|bytes| side(bytes, old_hash)),
            new: new.map(|bytes| side(bytes, new_hash)),
            first_difference: old
                .zip(new)
                .and_then(|(old, new)| first_difference(old, new)),
        }
    }
}

fn first_difference(old: &[u8], new: &[u8]) -> Option<u64> {
    old.iter()
        .zip(new)
        .position(|(old, new)| old != new)
        .or_else(|| (old.len() != new.len()).then(|| old.len().min(new.len())))
        .map(|offset| offset as u64)
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Side {
    Old,
    New,
}

/// One side of the diff a [`DiffQuery`] names.
#[derive(Deserialize)]
pub(super) struct BlobQuery {
    #[serde(flatten)]
    query: DiffQuery,
    side: Side,
}

/// A draft to diff against the old side of the target `query` names.
#[derive(Deserialize)]
pub(super) struct PreviewRequest {
    #[serde(flatten)]
    query: DiffQuery,
    text: String,
}

/// Both sides of a diff, read and hashed. A side without the file has an
/// empty hash, so an ETag tells it from an empty file. A binary side leaves
/// both texts empty and describes both in `binary`.
struct Sides {
    old: String,
    new: String,
    binary: Option<BinarySides>,
    old_hash: String,
    new_hash: String,
}

/// A hunk of the diff `git/diff` returned for `target`, to move: see
/// [`HunkEdit`] for its sides and how its line ranges are counted.
#[derive(Deserialize)]
pub(super) struct HunkRequest {
    target: DiffTarget,
    #[serde(flatten)]
    edit: HunkEdit,
}

#[derive(Deserialize)]
pub(super) struct PathsRequest {
    paths: Vec<String>,
}

/// `files` and `directories` are JSON lists of paths, as a code host's
/// descriptor names them.
#[derive(Deserialize)]
pub(super) struct TemplatesQuery {
    base: String,
    files: Option<String>,
    directories: Option<String>,
    preferred: Option<String>,
}

#[derive(Serialize)]
pub(super) struct TemplatesReply {
    pub items: Vec<Template>,
}

/// Runs git apart from this process, in a group of its own that the
/// worktree's project tracks.
struct Apart<'a>(&'a ProcessGroups);

impl Runner for Apart<'_> {
    fn run(&self, command: Command, timeout: Duration) -> Result<Ran, String> {
        ran(run_apart(command, timeout, self.0))
    }
}

/// Runs git as [`Apart`] does, but in a session of its own and with ssh
/// that never asks anything: git that reaches a remote this repository
/// may never have reached before, where nobody would see a prompt.
struct Detached<'a> {
    groups: &'a ProcessGroups,
    repo: &'a Repo,
}

impl Runner for Detached<'_> {
    fn run(&self, mut command: Command, timeout: Duration) -> Result<Ran, String> {
        ops::batch_ssh(&mut command, Some(self.repo));
        ran(run_detached(command, timeout, self.groups))
    }
}

fn ran(finished: Result<Finished, ProcessError>) -> Result<Ran, String> {
    let finished = finished.map_err(|error| error.to_string())?;
    Ok(Ran {
        status: finished.status,
        stdout: finished.stdout,
        stderr: finished.stderr,
        stderr_tail: finished.stderr_tail,
        truncated: finished.stdout_truncated
            || finished.stderr_truncated
            || finished.output_held_open,
    })
}

pub(super) fn repository(root: &Root) -> Result<Repo, ApiError> {
    let repo = Repo::discover(root.path())?;
    if repo.workdir().canonicalize().ok().as_deref() != Some(root.path()) {
        return Err(ApiError::bad(NOT_ROOT));
    }
    Ok(repo)
}

/// The repository at `root`, approved for the git engine to read.
pub(super) fn checked(root: &Root) -> Result<Checked, ApiError> {
    Ok(Checked::worktree(&repository(root)?)?)
}

/// The repository rooted at `root` and where it reads its objects from, found by the git engine
/// so this process opens none of its files. The search ends once `stop` answers true.
pub(super) fn checked_repository(
    root: &Root,
    stop: &dyn Fn() -> bool,
) -> Result<Checked, ApiError> {
    let repository = Engine::current().locate(root.path(), stop)?;
    if repository.workdir() != Some(root.path()) {
        return Err(ApiError::bad(NOT_ROOT));
    }
    Ok(repository)
}

pub(super) async fn status(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
) -> Result<Json<StatusReply>, ApiError> {
    run_while_asked(state, id, |root, stop| status_of(root, stop).map(Json)).await
}

/// What `git status` says of the worktree at `root`, as the workbench lists it, read by the git
/// engine until `stop` answers true.
pub(super) fn status_of(root: &Root, stop: &dyn Fn() -> bool) -> Result<StatusReply, ApiError> {
    let read = Engine::current().status(&checked(root)?, stop)?;
    let mut reply = StatusReply {
        branch: read.head.clone(),
        remote: read.remote.clone().map(RemoteRef::from),
        conflicts: Vec::new(),
        staged: Vec::new(),
        unstaged: Vec::new(),
        untracked: Vec::new(),
        truncated: read.truncated,
        operation: read.operation,
    };
    for change in &read.changes {
        if confined::validate(&change.relative).is_err()
            || change
                .from
                .as_deref()
                .is_some_and(|from| confined::validate(from).is_err())
        {
            continue;
        }
        let entry = StatusEntry {
            path: change.relative.clone(),
            from: change.from.clone(),
            status: change.mark.letter().to_owned(),
            repository: change.repository,
        };
        match change.mark {
            GitMark::Conflicted => reply.conflicts.push(entry),
            _ if change.staged => reply.staged.push(entry),
            GitMark::Untracked => reply.untracked.push(entry),
            _ => reply.unstaged.push(entry),
        }
    }
    Ok(reply)
}

pub(super) async fn graph(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<GraphQuery>,
) -> Result<Json<GraphReply>, ApiError> {
    if query.limit == 0 || query.limit > MAX_GRAPH_PAGE || query.offset > HISTORY_WALK_LIMIT {
        return Err(ApiError::bad(GRAPH_RANGE));
    }
    let source = match query.source {
        GraphSource::Auto => HistorySource::Auto,
        GraphSource::Local => HistorySource::Local,
        GraphSource::Tracked => HistorySource::Tracked,
        GraphSource::All => HistorySource::All {
            hidden_remotes: query
                .hide_remotes
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(|_| ApiError::bad(HIDDEN_REMOTES))?
                .unwrap_or_default(),
        },
        GraphSource::Ref => HistorySource::Ref(
            query
                .reference
                .filter(|name| !name.is_empty())
                .ok_or_else(|| ApiError::bad(REF_REQUIRED))?,
        ),
    };
    let node = Arc::clone(&state);
    run_while_asked(state, id, move |root, stop| {
        let repo = repository(root)?;
        let page = Engine::current().graph(
            &Checked::worktree(&repo)?,
            &source,
            query.offset,
            query.limit,
            stop,
        )?;
        let commits: Vec<&str> = page
            .history
            .commits
            .iter()
            .map(|listed| listed.commit.id.as_str())
            .collect();
        let origins = origins_of(&node, &repo, &commits);
        Ok(Json(GraphReply { page, origins }))
    })
    .await
}

pub(super) async fn origins(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<OriginsQuery>,
) -> Result<Json<OriginsReply>, ApiError> {
    let commits: Vec<String> = query
        .commits
        .split_terminator(',')
        .map(str::to_owned)
        .collect();
    if commits.is_empty() || commits.len() > MAX_GRAPH_PAGE {
        return Err(ApiError::bad(ORIGINS_RANGE));
    }
    for commit in &commits {
        ops::checked_id(commit)?;
    }
    let node = Arc::clone(&state);
    run(state, id, Access::Read, move |root, _| {
        let repo = repository(root)?;
        let commits: Vec<&str> = commits.iter().map(String::as_str).collect();
        Ok(Json(OriginsReply {
            origins: origins_of(&node, &repo, &commits),
        }))
    })
    .await
}

/// The sessions this node shows that made any of `commits`. They only
/// annotate the history, so a store that cannot say leaves them out.
pub(super) fn origins_of(
    node: &NodeState,
    repo: &Repo,
    commits: &[&str],
) -> BTreeMap<String, CommitOriginReply> {
    read_origins(node, repo, commits).unwrap_or_else(|error| {
        warn!(
            %error,
            workdir = %repo.workdir().display(),
            commits = commits.len(),
            "could not read which sessions made these commits"
        );
        BTreeMap::new()
    })
}

fn read_origins(
    node: &NodeState,
    repo: &Repo,
    commits: &[&str],
) -> Result<BTreeMap<String, CommitOriginReply>, OriginsError> {
    if commits.is_empty() {
        return Ok(BTreeMap::new());
    }
    let database = SessionDatabase::open_state(&node.state_dir)?;
    if let Err(error) = database.ingest_origin_spool(&OriginSpool::new(&node.state_dir)) {
        warn!(%error, "could not store the commits waiting in the commit spool");
    }
    let visible = node.host.session_visibility().snapshot(&node.state_dir)?;
    Ok(database
        .commit_origins(&repo.common_dir()?, commits)?
        .into_iter()
        .filter(|(_, origin)| visible.contains(origin.session))
        .map(|(commit, origin)| (commit, origin.into()))
        .collect())
}

pub(super) async fn refs(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
) -> Result<Json<RefsReply>, ApiError> {
    run_while_asked(state, id, |root, stop| {
        let repo = repository(root)?;
        let read = Engine::current().branches(&Checked::worktree(&repo)?, stop)?;
        Ok(Json(RefsReply {
            refs: read.refs,
            upstream: read.upstream,
            remote_names: repo.remote_names()?,
            branch_states: read.states,
            fetched_at: repo.fetched_at()?,
        }))
    })
    .await
}

pub(super) async fn commit_detail(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<CommitQuery>,
) -> Result<Json<CommitDetail>, ApiError> {
    ops::checked_id(&query.id)?;
    let node = Arc::clone(&state);
    run_while_asked(state, id, move |root, stop| {
        let repo = repository(root)?;
        let read = Engine::current().commit(&Checked::worktree(&repo)?, &query.id, stop)?;
        let commit = read.commit;
        Ok(Json(CommitDetail {
            refs: read.refs,
            files: commit_files(read.files.files),
            truncated: read.files.truncated,
            total: read.files.total,
            web_url: repo.web_remote()?.map(|web| web.commit_url(&commit.id)),
            boundary: read.boundary,
            origin: origins_of(&node, &repo, &[commit.id.as_str()]).remove(&commit.id),
            commit,
        }))
    })
    .await
}

pub(super) async fn range(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<RangeQuery>,
) -> Result<Json<RangeReply>, ApiError> {
    ops::checked_id(&query.base)?;
    ops::checked_id(&query.head)?;
    run_while_asked(state, id, move |root, stop| {
        let listed =
            Engine::current().range_files(&checked(root)?, &query.base, &query.head, stop)?;
        Ok(Json(RangeReply {
            files: commit_files(listed.files),
            truncated: listed.truncated,
            total: listed.total,
        }))
    })
    .await
}

pub(super) fn commit_files(files: Vec<CommitPath>) -> Vec<CommitFile> {
    files
        .into_iter()
        .map(|file| CommitFile {
            path: file.relative,
            from: file.from,
            status: file.mark.letter().to_owned(),
            stats: file.stats,
        })
        .collect()
}

pub(super) async fn stashes(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
) -> Result<Json<StashesReply>, ApiError> {
    run_while_asked(state, id, |root, stop| {
        Ok(Json(StashesReply {
            stashes: Engine::current().stashes(&checked(root)?, stop)?,
        }))
    })
    .await
}

pub(super) async fn diff(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<DiffQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let diffs = Arc::clone(&state.diffs);
    let (query, sides) = run_while_asked(state, id, move |root, stop| {
        let sides = read_sides(root, &query, stop)?;
        Ok((query, sides))
    })
    .await?;
    let etag = etag(&query, &sides);
    if not_modified(&headers, &etag) {
        return Ok((StatusCode::NOT_MODIFIED, [(ETAG, etag)]).into_response());
    }
    let (structure, old, new, lasting) = match sides.binary {
        Some(_) => (None, sides.old, sides.new, true),
        None => {
            let key = StructureKey {
                old_hash: sides.old_hash,
                new_hash: sides.new_hash,
                path: query.path.clone(),
                effort: Effort::Full,
            };
            let computed = diffs.structure(key, sides.old, sides.new).await?;
            (
                Some(computed.structure),
                computed.old,
                computed.new,
                computed.lasting,
            )
        }
    };
    let reply = DiffReply {
        from: query.from,
        path: query.path,
        old,
        new,
        binary: sides.binary.is_some(),
        structure,
        sides: sides.binary,
    };
    Ok(match lasting {
        true => ([(ETAG, etag)], Json(reply)).into_response(),
        false => Json(reply).into_response(),
    })
}

/// Names one reply: both sides, the paths, the structure's wire version, and
/// the engine revision, any of which can change between two servers a browser
/// talks to. Weak, as the gzipped and the plain reply share it.
fn etag(query: &DiffQuery, sides: &Sides) -> String {
    let identity = [
        sides.old_hash.as_str(),
        &sides.new_hash,
        &query.path,
        query.from.as_deref().unwrap_or_default(),
    ]
    .join("\0");
    format!(
        "{WEAK_PREFIX}\"{VERSION}.{ENGINE_REVISION}-{}\"",
        content_hash(identity.as_bytes())
    )
}

/// The structure of a draft against the old side of a diff, for an editor
/// that re-diffs while its document changes.
pub(super) async fn preview(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<PreviewRequest>,
) -> Result<Json<Arc<RawValue>>, ApiError> {
    if request.text.len() as u64 > MAX_FILE_BYTES {
        return Err(confined::Error::TooLarge.into());
    }
    if request.text.contains('\0') {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            NO_TEXT_DIFF,
        ));
    }
    let diffs = Arc::clone(&state.diffs);
    let limiter = Arc::clone(&diffs);
    let worktree = id.clone();
    let (request, sides) = run_while_asked(state, id, move |root, stop| {
        if !limiter.admit_preview(&worktree, Instant::now()) {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                PREVIEW_LIMITED,
            ));
        }
        let sides = read_sides(root, &request.query, stop)?;
        Ok((request, sides))
    })
    .await?;
    if sides.binary.is_some() {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            NO_TEXT_DIFF,
        ));
    }
    let key = StructureKey {
        old_hash: sides.old_hash,
        new_hash: content_hash(request.text.as_bytes()),
        path: request.query.path,
        effort: Effort::Live,
    };
    let computed = diffs.structure(key, sides.old, request.text).await?;
    Ok(Json(computed.structure))
}

/// The bytes of one side of a diff, for a preview of a binary file.
pub(super) async fn blob(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<BlobQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    run_while_asked(state, id, move |root, stop| {
        let sides = side_bytes(root, &query.query, false, stop)?;
        let bytes = match query.side {
            Side::Old => sides.old,
            Side::New => sides.new,
        }
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, NO_SIDE))?;
        let etag = format!("\"{}\"", content_hash(&bytes));
        let content_type = preview_type(&bytes);
        bytes_response(bytes, &headers, content_type, &etag)
    })
    .await
}

/// What changed between the sides of a drawing's or a workbook's diff, as the summary the agent
/// and the TUI read. It waits for one of the conversions that bytes a viewer sends wait for before
/// either side is read, and keeps it until the comparison ends, even when the page is gone. The
/// sides are read under the worktree's claim and compared once it let go, a workbook in the sheet
/// engine's process under its bounds.
pub(super) async fn summary(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<DiffQuery>,
) -> Result<Json<Summary>, ApiError> {
    let kind = MediaKind::of(&query.path)
        .ok_or_else(|| ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, NO_SUMMARY))?;
    let permit = timeout(CONVERSION_WAIT, CONVERSIONS.acquire())
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, CONVERSIONS_BUSY))?;
    let (permit, sides) = run_while_asked(state, id, move |root, stop| {
        Ok((permit, side_bytes(root, &query, false, stop)?))
    })
    .await?;
    blocking_with(permit, move || {
        media_diff::summarize(kind, sides.old.as_deref(), sides.new.as_deref())
    })
    .await
    .map_err(sheets::failed)?
    .map(Json)
    .map_err(|error| {
        let (status, message) = sheets::summary_refusal(&error);
        ApiError::new(status, message)
    })
}

fn read_sides(root: &Root, query: &DiffQuery, stop: &dyn Fn() -> bool) -> Result<Sides, ApiError> {
    let ReadSides {
        old,
        new,
        diff_unset,
    } = side_bytes(root, query, true, stop)?;
    let hash = |side: &Option<Vec<u8>>| side.as_deref().map(content_hash).unwrap_or_default();
    let (old_hash, new_hash) = (hash(&old), hash(&new));
    let (old, new) = (text(old), text(new));
    let marked_binary = old.is_ok() && new.is_ok() && diff_unset;
    Ok(match (old, new) {
        (Ok(old), Ok(new)) if !marked_binary => Sides {
            old: old.unwrap_or_default(),
            new: new.unwrap_or_default(),
            binary: None,
            old_hash,
            new_hash,
        },
        (old, new) => {
            let (old, new) = (bytes(old), bytes(new));
            Sides {
                binary: Some(BinarySides::new(
                    old.as_deref(),
                    new.as_deref(),
                    &old_hash,
                    &new_hash,
                )),
                old: String::new(),
                new: String::new(),
                old_hash,
                new_hash,
            }
        }
    })
}

/// A side as text, `None` without the file, or its bytes back when they are
/// not text.
fn text(side: Option<Vec<u8>>) -> Result<Option<String>, Vec<u8>> {
    side.map(|bytes| match String::from_utf8(bytes) {
        Ok(text) if !text.contains('\0') => Ok(text),
        Ok(text) => Err(text.into_bytes()),
        Err(error) => Err(error.into_bytes()),
    })
    .transpose()
}

fn bytes(side: Result<Option<String>, Vec<u8>>) -> Option<Vec<u8>> {
    side.map_or_else(Some, |text| text.map(String::into_bytes))
}

/// The sides of the diff `query` names, read in the git engine, which `stop` ends, but for the
/// worktree's file, read from disk. With `attributes`, they tell whether the repository's
/// attributes keep the path out of text diffs.
fn side_bytes(
    root: &Root,
    query: &DiffQuery,
    attributes: bool,
    stop: &dyn Fn() -> bool,
) -> Result<ReadSides, ApiError> {
    if query.path.is_empty() {
        return Err(ApiError::bad(PATHS_REQUIRED));
    }
    root.entry_path(&query.path)?;
    if let Some(from) = &query.from {
        root.entry_path(from)?;
    }
    let path = query.path.clone();
    let before = query.from.clone().unwrap_or_else(|| path.clone());
    let sides = match query.target {
        DiffTarget::Working => SidesOf::Index { before },
        DiffTarget::Staged => SidesOf::Staged { before, path },
        DiffTarget::Commit => SidesOf::Commit {
            revision: query
                .revision
                .clone()
                .ok_or_else(|| ApiError::bad("A commit revision is required"))?,
            path,
            from: query.from.clone(),
        },
        DiffTarget::Range => SidesOf::Range {
            base: query
                .base
                .clone()
                .ok_or_else(|| ApiError::bad("A base revision is required"))?,
            head: query.revision.as_deref().unwrap_or("HEAD").to_owned(),
            path,
            from: query.from.clone(),
        },
        DiffTarget::Compare => SidesOf::Compare {
            old: SideAt {
                side: compare::side(query.base.as_deref())?,
                path: before,
            },
            new: SideAt {
                side: compare::side(query.revision.as_deref())?,
                path,
            },
        },
    };
    let attributes = attributes.then_some(query.path.as_str());
    let mut read = Engine::current().sides(&checked(root)?, sides, attributes, stop)?;
    if let DiffTarget::Working = query.target {
        read.new = working_file(root, &query.path)?.map(|file| file.bytes);
    }
    if [&read.old, &read.new]
        .into_iter()
        .flatten()
        .any(|bytes| bytes.len() as u64 > MAX_FILE_BYTES)
    {
        return Err(confined::Error::TooLarge.into());
    }
    Ok(read)
}

enum Mutation {
    Stage,
    Unstage,
    Discard,
}

fn working_file(root: &Root, path: &str) -> Result<Option<IndexedFile>, ApiError> {
    let entry = root.entry_path(path)?;
    let metadata = match fs::symlink_metadata(entry) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(confined::Error::Io(error).into()),
    };
    if metadata.file_type().is_symlink() {
        return Ok(Some(IndexedFile {
            bytes: root.read_link(path)?,
            kind: IndexKind::Symlink,
        }));
    }
    #[cfg(unix)]
    let executable = metadata.permissions().mode() & 0o111 != 0;
    #[cfg(not(unix))]
    let executable = false;
    Ok(Some(IndexedFile {
        bytes: root.read(path)?,
        kind: if executable {
            IndexKind::Executable
        } else {
            IndexKind::File
        },
    }))
}

async fn mutate(
    state: Arc<NodeState>,
    id: String,
    request: PathsRequest,
    mutation: Mutation,
) -> Result<StatusCode, ApiError> {
    if request.paths.is_empty() || request.paths.len() > MAX_PATHS {
        return Err(ApiError::bad(PATHS_REQUIRED));
    }
    run(state, id, Access::Write, move |root, _| {
        let repo = repository(root)?;
        for path in &request.paths {
            if path.is_empty() {
                return Err(ApiError::bad(PATHS_REQUIRED));
            }
            root.entry_path(path)?;
            if !matches!(mutation, Mutation::Unstage) {
                repo.refuse_repository(path)?;
            }
        }
        let paths: Vec<&str> = request.paths.iter().map(String::as_str).collect();
        match mutation {
            Mutation::Stage => {
                for path in paths {
                    repo.stage_bytes(path, working_file(root, path)?)?;
                }
            }
            Mutation::Unstage => repo.unstage_all(&paths)?,
            Mutation::Discard => repo.each_indexed_file(&paths, |path, indexed| {
                let restored = match indexed {
                    Some(file) => match file.kind {
                        IndexKind::Symlink => root.restore_symlink(
                            path,
                            str::from_utf8(&file.bytes).map_err(ApiError::bad)?,
                        ),
                        kind => root.restore(path, &file.bytes).and_then(|()| {
                            root.executable(path, matches!(kind, IndexKind::Executable))
                        }),
                    },
                    None => match root.delete(path) {
                        Err(confined::Error::Io(error)) if error.kind() == ErrorKind::NotFound => {
                            Ok(())
                        }
                        deleted => deleted,
                    },
                };
                Ok::<_, ApiError>(restored?)
            })?,
        }
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

pub(super) async fn stage(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<PathsRequest>,
) -> Result<StatusCode, ApiError> {
    mutate(state, id, request, Mutation::Stage).await
}
pub(super) async fn unstage(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<PathsRequest>,
) -> Result<StatusCode, ApiError> {
    mutate(state, id, request, Mutation::Unstage).await
}
pub(super) async fn discard(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<PathsRequest>,
) -> Result<StatusCode, ApiError> {
    mutate(state, id, request, Mutation::Discard).await
}

impl From<HunkError> for ApiError {
    fn from(error: HunkError) -> Self {
        let status = match error {
            HunkError::Scm(error) => return error.into(),
            HunkError::File(error) => return error.into(),
            HunkError::Stale | HunkError::Conflicted => StatusCode::CONFLICT,
            HunkError::OutOfRange => StatusCode::BAD_REQUEST,
            HunkError::Missing => StatusCode::NOT_FOUND,
            HunkError::NotText => StatusCode::UNSUPPORTED_MEDIA_TYPE,
        };
        Self::new(status, error)
    }
}

/// Stages, unstages or reverts one hunk. Replies with no content: the
/// client reads the diff again, which its `ETag` keeps cheap.
pub(super) async fn hunk(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<HunkRequest>,
) -> Result<StatusCode, ApiError> {
    let HunkRequest { target, edit } = request;
    if edit.path.is_empty() {
        return Err(ApiError::bad(PATHS_REQUIRED));
    }
    match (target, edit.action) {
        (DiffTarget::Working, HunkAction::Stage | HunkAction::Revert)
        | (DiffTarget::Staged, HunkAction::Unstage) => {}
        _ => return Err(ApiError::bad(HUNK_TARGET)),
    }
    run(state, id, Access::Write, move |root, _| {
        root.entry_path(&edit.path)?;
        if let Some(from) = &edit.from {
            root.entry_path(from)?;
        }
        repository(root)?.apply_hunk(root, &edit)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// Runs the git operation `operation` on the repository, holding the
/// connection open for as long as git may take.
async fn git_command<T: Serialize + Send + 'static>(
    state: Arc<NodeState>,
    lifetime: Lifetime,
    id: String,
    operation: impl FnOnce(&Repo, &dyn Runner) -> Result<T, OpsError> + Send + 'static,
) -> Result<Json<T>, ApiError> {
    let _hold = lifetime.hold(GIT_LIFETIME);
    run(state, id, Access::Write, move |root, projects| {
        let repo = repository(root)?;
        let changing = projects.changing();
        Ok(Json(operation(&repo, &Apart(changing.processes()))?))
    })
    .await
}

pub(super) async fn commit(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<CommitRequest>,
) -> Result<Json<GitOutput>, ApiError> {
    git_command(state, lifetime, id, move |repo, runner| {
        ops::commit(repo, runner, request)
    })
    .await
}

pub(super) async fn undo_commit(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
) -> Result<Json<Undone>, ApiError> {
    git_command(state, lifetime, id, ops::undo_commit).await
}

pub(super) async fn fetch(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<FetchRequest>,
) -> Result<Json<GitOutput>, ApiError> {
    git_command(state, lifetime, id, move |repo, runner| {
        ops::fetch(repo, runner, request)
    })
    .await
}

/// Gives the repository the remote a code host just made, and pushes the
/// checked-out branch there. SSH goes first when the node's projects use it.
pub(super) async fn publish(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<PublishRequest>,
) -> Result<Json<Published>, ApiError> {
    let _hold = lifetime.hold(PUBLISH_LIFETIME);
    run(state, id, Access::Write, move |root, projects| {
        let repo = repository(root)?;
        let prefer_ssh = projects.prefers_ssh();
        let changing = projects.changing();
        let runner = Detached {
            groups: changing.processes(),
            repo: &repo,
        };
        Ok(Json(ops::publish(&repo, &runner, request, prefer_ssh)?))
    })
    .await
}

/// The change request templates the branch `base` holds where the code
/// host looks for them.
pub(super) async fn templates(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<TemplatesQuery>,
) -> Result<Json<TemplatesReply>, ApiError> {
    let files = template_paths(query.files.as_deref())?;
    let directories = template_paths(query.directories.as_deref())?;
    run_while_asked(state, id, move |root, stop| {
        let paths = TemplatePaths {
            files: &files,
            directories: &directories,
            preferred: query.preferred.as_deref(),
        };
        let items = Engine::current().templates(&checked(root)?, &query.base, &paths, stop)?;
        Ok(Json(TemplatesReply { items }))
    })
    .await
}

/// A JSON list of at most [`MAX_TEMPLATE_PATHS`] paths, none of them long.
fn template_paths(listed: Option<&str>) -> Result<Vec<String>, ApiError> {
    let Some(listed) = listed else {
        return Ok(Vec::new());
    };
    serde_json::from_str::<Vec<String>>(listed)
        .ok()
        .filter(|paths| {
            paths.len() <= MAX_TEMPLATE_PATHS
                && paths.iter().all(|path| path.len() <= MAX_TEMPLATE_PATH)
        })
        .ok_or_else(|| ApiError::bad(TEMPLATE_PATHS))
}

pub(super) async fn push(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<PushRequest>,
) -> Result<Json<GitOutput>, ApiError> {
    git_command(state, lifetime, id, move |repo, runner| {
        ops::push(repo, runner, request)
    })
    .await
}

pub(super) async fn pull(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<PullRequest>,
) -> Result<Json<GitOutput>, ApiError> {
    git_command(state, lifetime, id, move |repo, runner| {
        ops::pull(repo, runner, request)
    })
    .await
}

pub(super) async fn switch(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<SwitchRequest>,
) -> Result<Json<GitOutput>, ApiError> {
    git_command(state, lifetime, id, move |repo, runner| {
        ops::switch(repo, runner, request)
    })
    .await
}

pub(super) async fn branch(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<BranchRequest>,
) -> Result<Json<GitOutput>, ApiError> {
    git_command(state, lifetime, id, move |repo, runner| {
        ops::branch(repo, runner, request)
    })
    .await
}

pub(super) async fn delete_branch(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<DeleteBranchRequest>,
) -> Result<Json<GitOutput>, ApiError> {
    git_command(state, lifetime, id, move |repo, runner| {
        ops::delete_branch(repo, runner, request)
    })
    .await
}

pub(super) async fn delete_remote_branch(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<DeleteRemoteBranchRequest>,
) -> Result<Json<GitOutput>, ApiError> {
    git_command(state, lifetime, id, move |repo, runner| {
        ops::delete_remote_branch(repo, runner, request)
    })
    .await
}

pub(super) async fn delete_tag(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<DeleteTagRequest>,
) -> Result<Json<GitOutput>, ApiError> {
    git_command(state, lifetime, id, move |repo, runner| {
        ops::delete_tag(repo, runner, request)
    })
    .await
}

pub(super) async fn checkout_detached(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<RevisionRequest>,
) -> Result<Json<GitOutput>, ApiError> {
    git_command(state, lifetime, id, move |repo, runner| {
        ops::checkout_detached(repo, runner, request)
    })
    .await
}

pub(super) async fn tag(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<TagRequest>,
) -> Result<Json<GitOutput>, ApiError> {
    git_command(state, lifetime, id, move |repo, runner| {
        ops::tag(repo, runner, request)
    })
    .await
}

pub(super) async fn cherry_pick(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<RevisionRequest>,
) -> Result<Json<GitOutput>, ApiError> {
    git_command(state, lifetime, id, move |repo, runner| {
        ops::cherry_pick(repo, runner, request)
    })
    .await
}

pub(super) async fn merge(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<MergeRequest>,
) -> Result<Json<GitOutput>, ApiError> {
    git_command(state, lifetime, id, move |repo, runner| {
        ops::merge(repo, runner, request)
    })
    .await
}

pub(super) async fn abort(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<AbortRequest>,
) -> Result<Json<GitOutput>, ApiError> {
    git_command(state, lifetime, id, move |repo, runner| {
        ops::abort(repo, runner, request)
    })
    .await
}

pub(super) async fn stash(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<StashRequest>,
) -> Result<Json<GitOutput>, ApiError> {
    git_command(state, lifetime, id, move |repo, runner| {
        ops::stash(repo, runner, request)
    })
    .await
}

pub(super) async fn stash_apply(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<StashEntryRequest>,
) -> Result<Json<GitOutput>, ApiError> {
    git_command(state, lifetime, id, move |repo, runner| {
        ops::stash_entry(repo, runner, request, StashAction::Apply)
    })
    .await
}

pub(super) async fn stash_pop(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<StashEntryRequest>,
) -> Result<Json<GitOutput>, ApiError> {
    git_command(state, lifetime, id, move |repo, runner| {
        ops::stash_entry(repo, runner, request, StashAction::Pop)
    })
    .await
}

pub(super) async fn stash_drop(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<StashEntryRequest>,
) -> Result<Json<GitOutput>, ApiError> {
    git_command(state, lifetime, id, move |repo, runner| {
        ops::stash_entry(repo, runner, request, StashAction::Drop)
    })
    .await
}
