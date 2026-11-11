use std::fs;
use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::{Extension, Json};
use caudra_files::fs::confined::{self, MAX_FILE_BYTES, Root};
use caudra_files::fs::tree::GitMark;
use caudra_files::scm::ops::{
    self, BranchRequest, CommitRequest, DeleteBranchRequest, DeleteTagRequest, FetchRequest,
    GitOutput, OpsError, PullRequest, PushRequest, Ran, RevisionRequest, Runner, StashAction,
    StashEntryRequest, StashRequest, SwitchRequest, TagRequest, Undone,
};
use caudra_files::scm::repo::{
    Commit, CommitPath, GraphPage, HISTORY_WALK_LIMIT, HistorySource, IndexKind, IndexedFile,
    LineStats, Ref, RefKind, Refs, Repo, Stash, Upstream,
};
use caudra_terminal_host::bounded_process::{ProcessGroups, run_apart};
use http::StatusCode;
use serde::{Deserialize, Serialize};

use super::{Access, ApiError, run};
use crate::lifetime::Lifetime;
use crate::node::NodeState;

const MAX_STATUS: usize = 10_000;
const MAX_PATHS: usize = 1000;
const GRAPH_PAGE: usize = 100;
const MAX_GRAPH_PAGE: usize = 200;
/// How long a git operation holds the connection open: past
/// [`ops::GIT_TIMEOUT`], so the reply reports git's own deadline.
const GIT_LIFETIME: Duration = Duration::from_secs(125);
const PATHS_REQUIRED: &str = "Provide between 1 and 1000 file paths";
const NOT_ROOT: &str = "The repository must be rooted at this worktree";
pub(super) const GRAPH_RANGE: &str =
    "Use a graph page size of 1 to 200 and an offset at most 10000";
pub(super) const REF_REQUIRED: &str = "Name the branch, remote branch or tag whose history to show";

#[derive(Clone, Serialize, PartialEq, Eq)]
pub(super) struct StatusEntry {
    pub path: String,
    /// Where a rename moved the file from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub status: String,
}

#[derive(Clone, Serialize, PartialEq, Eq)]
pub(super) struct StatusReply {
    pub branch: Option<String>,
    /// Paths a merge, rebase, cherry-pick or stash left conflicted. They are
    /// listed here only, never under staged or unstaged.
    pub conflicts: Vec<StatusEntry>,
    pub staged: Vec<StatusEntry>,
    pub unstaged: Vec<StatusEntry>,
    pub untracked: Vec<StatusEntry>,
    pub truncated: bool,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum GraphSource {
    #[default]
    Auto,
    All,
    Ref,
}

#[derive(Deserialize)]
pub(super) struct GraphQuery {
    #[serde(default)]
    source: GraphSource,
    #[serde(rename = "ref")]
    reference: Option<String>,
    #[serde(default)]
    offset: usize,
    #[serde(default = "graph_page")]
    limit: usize,
}

fn graph_page() -> usize {
    GRAPH_PAGE
}

#[derive(Serialize)]
pub(super) struct RefsReply {
    #[serde(flatten)]
    pub refs: Refs,
    pub upstream: Option<Upstream>,
    pub remote_names: Vec<String>,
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
    /// The commit's page on the code host the upstream remote lives on.
    pub web_url: Option<String>,
    /// Whether the commit sits at a shallow clone's edge, its parents never
    /// fetched.
    pub boundary: bool,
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
    #[serde(default)]
    unified: bool,
}

#[derive(Serialize)]
pub(super) struct DiffReply {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub old: String,
    pub new: String,
    pub binary: bool,
    pub unified: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct PathsRequest {
    paths: Vec<String>,
}

/// Runs git apart from this process, in a group of its own that the
/// worktree's project tracks.
struct Apart<'a>(&'a ProcessGroups);

impl Runner for Apart<'_> {
    fn run(&self, command: Command, timeout: Duration) -> Result<Ran, String> {
        let finished = run_apart(command, timeout, self.0).map_err(|error| error.to_string())?;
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
}

pub(super) fn repository(root: &Root) -> Result<Repo, ApiError> {
    let repo = Repo::discover(root.path())?;
    if repo.workdir().canonicalize().ok().as_deref() != Some(root.path()) {
        return Err(ApiError::bad(NOT_ROOT));
    }
    Ok(repo)
}

pub(super) async fn status(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
) -> Result<Json<StatusReply>, ApiError> {
    run(state, id, Access::Read, |root, _| status_of(root).map(Json)).await
}

/// What `git status` says of the worktree at `root`, as the workbench lists it.
pub(super) fn status_of(root: &Root) -> Result<StatusReply, ApiError> {
    let repo = repository(root)?;
    let changes = repo.status()?;
    let mut reply = StatusReply {
        branch: repo.head_label(),
        conflicts: Vec::new(),
        staged: Vec::new(),
        unstaged: Vec::new(),
        untracked: Vec::new(),
        truncated: changes.len() > MAX_STATUS,
    };
    for change in changes.into_iter().take(MAX_STATUS) {
        if confined::validate(&change.relative).is_err()
            || change
                .from
                .as_deref()
                .is_some_and(|from| confined::validate(from).is_err())
        {
            continue;
        }
        let entry = StatusEntry {
            path: change.relative,
            from: change.from,
            status: change.mark.letter().to_owned(),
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
) -> Result<Json<GraphPage>, ApiError> {
    if query.limit == 0 || query.limit > MAX_GRAPH_PAGE || query.offset > HISTORY_WALK_LIMIT {
        return Err(ApiError::bad(GRAPH_RANGE));
    }
    let source = match query.source {
        GraphSource::Auto => HistorySource::Auto,
        GraphSource::All => HistorySource::All,
        GraphSource::Ref => HistorySource::Ref(
            query
                .reference
                .filter(|name| !name.is_empty())
                .ok_or_else(|| ApiError::bad(REF_REQUIRED))?,
        ),
    };
    run(state, id, Access::Read, move |root, _| {
        Ok(Json(repository(root)?.graph(
            &source,
            query.offset,
            query.limit,
        )?))
    })
    .await
}

pub(super) async fn refs(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
) -> Result<Json<RefsReply>, ApiError> {
    run(state, id, Access::Read, |root, _| {
        let repo = repository(root)?;
        Ok(Json(RefsReply {
            refs: repo.refs()?,
            upstream: repo.upstream()?,
            remote_names: repo.remote_names()?,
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
    run(state, id, Access::Read, move |root, _| {
        let repo = repository(root)?;
        let commit = repo.commit(&query.id)?;
        let listed = repo.commit_files(&commit.id)?;
        Ok(Json(CommitDetail {
            refs: refs_at(repo.refs()?, &commit.id),
            files: commit_files(listed.files),
            truncated: listed.truncated,
            web_url: repo.web_remote()?.map(|web| web.commit_url(&commit.id)),
            boundary: repo.boundary(&commit.id)?,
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
    run(state, id, Access::Read, move |root, _| {
        let listed = repository(root)?.range_files(&query.base, &query.head)?;
        Ok(Json(RangeReply {
            files: commit_files(listed.files),
            truncated: listed.truncated,
        }))
    })
    .await
}

fn commit_files(files: Vec<CommitPath>) -> Vec<CommitFile> {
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

/// The refs naming `id`, the checked-out branch first.
fn refs_at(refs: Refs, id: &str) -> Vec<Ref> {
    let current = refs.current;
    let mut named: Vec<Ref> = [
        (RefKind::Branch, refs.branches),
        (RefKind::Remote, refs.remotes),
        (RefKind::Tag, refs.tags),
    ]
    .into_iter()
    .flat_map(|(kind, targets)| targets.into_iter().map(move |target| (kind, target)))
    .filter(|(_, target)| target.target == id)
    .map(|(kind, target)| Ref {
        kind: if kind == RefKind::Branch && current.as_deref() == Some(&target.name) {
            RefKind::Head
        } else {
            kind
        },
        name: target.name,
    })
    .collect();
    named.sort();
    named
}

pub(super) async fn stashes(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
) -> Result<Json<StashesReply>, ApiError> {
    run(state, id, Access::Read, |root, _| {
        Ok(Json(StashesReply {
            stashes: repository(root)?.stashes()?,
        }))
    })
    .await
}

pub(super) async fn diff(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<DiffQuery>,
) -> Result<Json<DiffReply>, ApiError> {
    run(state, id, Access::Read, move |root, _| {
        if query.path.is_empty() {
            return Err(ApiError::bad(PATHS_REQUIRED));
        }
        root.entry_path(&query.path, true)?;
        if let Some(from) = &query.from {
            root.entry_path(from, true)?;
        }
        let from = query.from.as_deref();
        let before = from.unwrap_or(&query.path);
        let repo = repository(root)?;
        let (old, new) = match query.target {
            DiffTarget::Working => {
                let old = repo
                    .indexed_file(before)?
                    .map(|file| file.bytes)
                    .unwrap_or_default();
                let new = working_file(root, &query.path)?
                    .map(|file| file.bytes)
                    .unwrap_or_default();
                (old, new)
            }
            DiffTarget::Staged => (
                repo.head_bytes(before)?,
                repo.indexed_file(&query.path)?
                    .map(|file| file.bytes)
                    .unwrap_or_default(),
            ),
            DiffTarget::Commit => repo.commit_bytes(
                query
                    .revision
                    .as_deref()
                    .ok_or_else(|| ApiError::bad("A commit revision is required"))?,
                &query.path,
                from,
            )?,
            DiffTarget::Range => repo.range_sides(
                query
                    .base
                    .as_deref()
                    .ok_or_else(|| ApiError::bad("A base revision is required"))?,
                query.revision.as_deref().unwrap_or("HEAD"),
                &query.path,
                from,
            )?,
        };
        if old.len() as u64 > MAX_FILE_BYTES || new.len() as u64 > MAX_FILE_BYTES {
            return Err(confined::Error::TooLarge.into());
        }
        let binary = old.contains(&0)
            || new.contains(&0)
            || str::from_utf8(&old).is_err()
            || str::from_utf8(&new).is_err();
        let old = if binary {
            String::new()
        } else {
            String::from_utf8(old).map_err(ApiError::bad)?
        };
        let new = if binary {
            String::new()
        } else {
            String::from_utf8(new).map_err(ApiError::bad)?
        };
        let unified = (query.unified && !binary)
            .then(|| caudra_diff::unified_text(&old, &new, "", &query.path));
        Ok(Json(DiffReply {
            from: query.from,
            path: query.path,
            old,
            new,
            binary,
            unified,
        }))
    })
    .await
}

enum Mutation {
    Stage,
    Unstage,
    Discard,
}

fn working_file(root: &Root, path: &str) -> Result<Option<IndexedFile>, ApiError> {
    let entry = root.entry_path(path, true)?;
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
            root.entry_path(path, true)?;
        }
        for path in request.paths {
            match mutation {
                Mutation::Stage => repo.stage_bytes(&path, working_file(root, &path)?)?,
                Mutation::Unstage => repo.unstage(&path)?,
                Mutation::Discard => match repo.indexed_file(&path)? {
                    Some(file) => match file.kind {
                        IndexKind::Symlink => root.restore_symlink(
                            &path,
                            str::from_utf8(&file.bytes).map_err(ApiError::bad)?,
                        )?,
                        kind => {
                            root.restore(&path, &file.bytes)?;
                            root.executable(&path, matches!(kind, IndexKind::Executable))?;
                        }
                    },
                    None => match root.delete(&path) {
                        Ok(()) => (),
                        Err(confined::Error::Io(error)) if error.kind() == ErrorKind::NotFound => {}
                        Err(error) => return Err(error.into()),
                    },
                },
            }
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
