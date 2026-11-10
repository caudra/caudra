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
use caudra_files::scm::repo::{
    Commit, GraphPage, HISTORY_WALK_LIMIT, HistorySource, IndexKind, IndexedFile, LineStats, Ref,
    RefKind, RefTarget, Refs, Repo, Stash, Upstream, valid_branch_name, valid_tag_name,
};
use caudra_terminal_host::bounded_process::run_apart;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use tracing::debug;

use super::{Access, ApiError, run};
use crate::lifetime::Lifetime;
use crate::node::NodeState;
use crate::projects::Projects;

const MAX_STATUS: usize = 10_000;
const MAX_PATHS: usize = 1000;
const GRAPH_PAGE: usize = 100;
const MAX_GRAPH_PAGE: usize = 200;
const MAX_MESSAGE: usize = 64 * 1024;
const MIN_ID: usize = 4;
const MAX_ID: usize = 64;
const DEFAULT_REMOTE: &str = "origin";
const GIT_TIMEOUT: Duration = Duration::from_secs(120);
const GIT_LIFETIME: Duration = Duration::from_secs(125);
const PATHS_REQUIRED: &str = "Provide between 1 and 1000 file paths";
pub(super) const MESSAGE_REQUIRED: &str = "Provide a nonempty commit message of at most 64 KiB";
const TAG_MESSAGE_TOO_LONG: &str = "Keep the tag message to at most 64 KiB";
const STASH_MESSAGE_TOO_LONG: &str = "Keep the stash message to at most 64 KiB";
const NOT_ROOT: &str = "The repository must be rooted at this worktree";
pub(super) const GRAPH_RANGE: &str =
    "Use a graph page size of 1 to 200 and an offset at most 10000";
pub(super) const REF_REQUIRED: &str = "Name the branch, remote branch or tag whose history to show";
pub(super) const INVALID_ID: &str = "Provide a commit id of 4 to 64 hexadecimal characters";
pub(super) const INVALID_BRANCH: &str = "That is not a valid branch name";
pub(super) const INVALID_TAG: &str = "That is not a valid tag name";
pub(super) const NOTHING_STAGED: &str =
    "Nothing staged to commit; stage changes first, or amend the last commit";
pub(super) const UNRESOLVED: &str = "Resolve every conflict and stage the result before committing";
const NOTHING_TO_AMEND: &str = "There is no commit to amend yet";
const NOTHING_TO_UNDO: &str = "There is no commit to undo yet";
pub(super) const ROOT_COMMIT: &str = "The first commit has no parent to go back to";
pub(super) const DETACHED: &str = "HEAD is detached; switch to a branch first";
pub(super) const NO_REMOTE: &str = "This repository has no remote; add one first";
const NO_SUCH_REMOTE: &str = "No remote is named";
const CHOOSE_REMOTE: &str = "Choose a remote among";
const NO_SUCH_BRANCH: &str = "No branch or remote branch is named";
pub(super) const BRANCH_EXISTS: &str = "A branch already has the name";
const TAG_EXISTS: &str = "A tag already has the name";
pub(super) const NO_SUCH_STASH: &str = "The stash has no entry at index";
pub(super) const STASH_CHANGED: &str =
    "The stash changed since it was listed; reload it and try again";
pub(super) const STASH_EXCLUSIVE: &str =
    "Stash either the staged changes or everything including untracked files, not both";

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
    Branch,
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

#[derive(Deserialize)]
pub(super) struct CommitRequest {
    message: String,
    /// Replaces the last commit. An empty message keeps its message.
    #[serde(default)]
    amend: bool,
}

#[derive(Deserialize)]
pub(super) struct FetchRequest {
    remote: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct PushRequest {
    remote: Option<String>,
    /// Pushes the branch to its own name on the remote and tracks it, which
    /// is how a branch with no upstream, or whose upstream is gone, is
    /// published.
    #[serde(default)]
    set_upstream: bool,
    #[serde(default)]
    force: bool,
}

#[derive(Deserialize)]
pub(super) struct PullRequest {
    remote: Option<String>,
    #[serde(default)]
    rebase: bool,
}

#[derive(Deserialize)]
pub(super) struct SwitchRequest {
    branch: String,
}

#[derive(Deserialize)]
pub(super) struct BranchRequest {
    name: String,
    from: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct RevisionRequest {
    id: String,
}

#[derive(Deserialize)]
pub(super) struct TagRequest {
    name: String,
    id: String,
    message: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct StashRequest {
    message: Option<String>,
    #[serde(default)]
    staged_only: bool,
    #[serde(default)]
    include_untracked: bool,
}

#[derive(Deserialize)]
pub(super) struct StashEntryRequest {
    index: usize,
    /// The stash commit the entry was listed with. When it no longer sits at
    /// `index`, the stash changed since and nothing is done.
    id: Option<String>,
}

#[derive(Serialize)]
pub(super) struct CommandReply {
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

#[derive(Serialize)]
pub(super) struct UndoReply {
    #[serde(flatten)]
    pub output: CommandReply,
    /// The commit taken back, whose message a new commit can start from.
    pub commit: Commit,
    /// Whether the upstream already had the commit, so undoing it rewrites
    /// published history.
    pub pushed: bool,
}

#[derive(Clone, Copy)]
enum StashAction {
    Apply,
    Pop,
    Drop,
}

impl StashAction {
    const fn verb(self) -> &'static str {
        match self {
            Self::Apply => "apply",
            Self::Pop => "pop",
            Self::Drop => "drop",
        }
    }
}

fn repository(root: &Root) -> Result<Repo, ApiError> {
    let repo = Repo::discover(root.path())?;
    if repo.workdir().canonicalize().ok().as_deref() != Some(root.path()) {
        return Err(ApiError::bad(NOT_ROOT));
    }
    Ok(repo)
}

fn is_commit_id(id: &str) -> bool {
    (MIN_ID..=MAX_ID).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn checked_id(id: &str) -> Result<(), ApiError> {
    if is_commit_id(id) {
        Ok(())
    } else {
        Err(ApiError::bad(INVALID_ID))
    }
}

fn checked_message(message: Option<String>, too_long: &str) -> Result<Option<String>, ApiError> {
    match message {
        Some(message) if message.len() > MAX_MESSAGE => Err(ApiError::bad(too_long)),
        Some(message) if message.trim().is_empty() => Ok(None),
        message => Ok(message),
    }
}

fn git_args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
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
    checked_id(&query.id)?;
    run(state, id, Access::Read, move |root, _| {
        let repo = repository(root)?;
        let commit = repo.commit(&query.id)?;
        let listed = repo.commit_files(&commit.id)?;
        Ok(Json(CommitDetail {
            refs: refs_at(repo.refs()?, &commit.id),
            files: listed
                .files
                .into_iter()
                .map(|file| CommitFile {
                    path: file.relative,
                    from: file.from,
                    status: file.mark.letter().to_owned(),
                    stats: file.stats,
                })
                .collect(),
            truncated: listed.truncated,
            commit,
        }))
    })
    .await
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
            DiffTarget::Branch => repo.branch_sides(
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

fn command(root: &Root, projects: &Projects, args: &[String]) -> Result<CommandReply, ApiError> {
    let mut command = Command::new("git");
    command
        .current_dir(root.path())
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0");
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
    ] {
        command.env_remove(key);
    }
    let output = run_apart(command, GIT_TIMEOUT, projects.changing().processes())
        .map_err(|error| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, error))?;
    let reply = CommandReply {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        truncated: output.stdout_truncated || output.stderr_truncated || output.output_held_open,
    };
    debug!(
        root = %root.path().display(),
        subcommand = args.first().map(String::as_str).unwrap_or_default(),
        status = %output.status,
        truncated = reply.truncated,
        "git ran for the workbench"
    );
    if !output.status.success() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "{}\n{}\n{}",
                output.status,
                reply.stdout,
                String::from_utf8_lossy(&output.stderr_tail)
            ),
        ));
    }
    Ok(reply)
}

/// Runs the git command `plan` works out from the repository, holding the
/// connection open for as long as git may take.
async fn git_command(
    state: Arc<NodeState>,
    lifetime: Lifetime,
    id: String,
    plan: impl FnOnce(&Repo) -> Result<Vec<String>, ApiError> + Send + 'static,
) -> Result<Json<CommandReply>, ApiError> {
    let _hold = lifetime.hold(GIT_LIFETIME);
    run(state, id, Access::Write, move |root, projects| {
        let args = plan(&repository(root)?)?;
        command(root, projects, &args).map(Json)
    })
    .await
}

fn current_branch(repo: &Repo) -> Result<String, ApiError> {
    repo.current_branch()?
        .ok_or_else(|| ApiError::conflict(DETACHED))
}

/// The remote `asked` names, or else the only one, or else `origin`.
fn remote_for(repo: &Repo, asked: Option<&str>) -> Result<String, ApiError> {
    let remotes = repo.remote_names()?;
    if let Some(asked) = asked {
        return remotes
            .into_iter()
            .find(|remote| remote == asked)
            .ok_or_else(|| {
                ApiError::new(StatusCode::NOT_FOUND, format!("{NO_SUCH_REMOTE} {asked}"))
            });
    }
    match remotes.as_slice() {
        [] => Err(ApiError::conflict(NO_REMOTE)),
        [only] => Ok(only.clone()),
        _ if remotes.iter().any(|remote| remote == DEFAULT_REMOTE) => Ok(DEFAULT_REMOTE.to_owned()),
        _ => Err(ApiError::conflict(format!(
            "{CHOOSE_REMOTE} {}",
            remotes.join(", ")
        ))),
    }
}

pub(super) async fn commit(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<CommitRequest>,
) -> Result<Json<CommandReply>, ApiError> {
    let keeps_message = request.amend && request.message.is_empty();
    if request.message.len() > MAX_MESSAGE || (!keeps_message && request.message.trim().is_empty())
    {
        return Err(ApiError::bad(MESSAGE_REQUIRED));
    }
    git_command(state, lifetime, id, move |repo| {
        let changes = repo.status()?;
        if changes
            .iter()
            .any(|change| change.mark == GitMark::Conflicted)
        {
            return Err(ApiError::conflict(UNRESOLVED));
        }
        if request.amend {
            if repo.head_commit()?.is_none() {
                return Err(ApiError::conflict(NOTHING_TO_AMEND));
            }
        } else if !changes.iter().any(|change| change.staged) && !repo.merging()? {
            return Err(ApiError::conflict(NOTHING_STAGED));
        }
        let mut args = git_args(&["commit"]);
        if request.amend {
            args.push("--amend".to_owned());
        }
        if keeps_message {
            args.push("--no-edit".to_owned());
        } else {
            args.extend(["-m".to_owned(), request.message]);
        }
        Ok(args)
    })
    .await
}

pub(super) async fn undo_commit(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
) -> Result<Json<UndoReply>, ApiError> {
    let _hold = lifetime.hold(GIT_LIFETIME);
    run(state, id, Access::Write, |root, projects| {
        let repo = repository(root)?;
        let commit = repo
            .head_commit()?
            .ok_or_else(|| ApiError::conflict(NOTHING_TO_UNDO))?;
        if commit.parents.is_empty() {
            return Err(ApiError::conflict(ROOT_COMMIT));
        }
        let pushed = repo
            .upstream()?
            .is_some_and(|upstream| upstream.tip.is_some() && upstream.ahead == 0);
        let output = command(root, projects, &git_args(&["reset", "--soft", "HEAD~1"]))?;
        Ok(Json(UndoReply {
            output,
            commit,
            pushed,
        }))
    })
    .await
}

pub(super) async fn fetch(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<FetchRequest>,
) -> Result<Json<CommandReply>, ApiError> {
    git_command(state, lifetime, id, move |repo| {
        let mut args = git_args(&["fetch", "--prune"]);
        if let Some(remote) = request.remote {
            args.push(remote_for(repo, Some(&remote))?);
        }
        Ok(args)
    })
    .await
}

pub(super) async fn push(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<PushRequest>,
) -> Result<Json<CommandReply>, ApiError> {
    git_command(state, lifetime, id, move |repo| {
        let branch = current_branch(repo)?;
        let mut args = git_args(&["push"]);
        if request.force {
            args.push("--force-with-lease".to_owned());
        }
        if request.set_upstream || request.remote.is_some() {
            let remote = remote_for(repo, request.remote.as_deref())?;
            if request.set_upstream {
                args.push("--set-upstream".to_owned());
            }
            args.extend([remote, branch]);
        }
        Ok(args)
    })
    .await
}

pub(super) async fn pull(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<PullRequest>,
) -> Result<Json<CommandReply>, ApiError> {
    git_command(state, lifetime, id, move |repo| {
        let branch = current_branch(repo)?;
        let mut args = git_args(&[
            "pull",
            if request.rebase {
                "--rebase"
            } else {
                "--ff-only"
            },
        ]);
        if request.remote.is_some() || repo.upstream()?.is_none() {
            args.extend([remote_for(repo, request.remote.as_deref())?, branch]);
        }
        Ok(args)
    })
    .await
}

pub(super) async fn switch(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<SwitchRequest>,
) -> Result<Json<CommandReply>, ApiError> {
    git_command(state, lifetime, id, move |repo| {
        let refs = repo.refs()?;
        let named =
            |targets: &[RefTarget]| targets.iter().any(|target| target.name == request.branch);
        if named(&refs.branches) {
            Ok(git_args(&["switch", &request.branch]))
        } else if named(&refs.remotes) {
            Ok(git_args(&["switch", "--track", &request.branch]))
        } else {
            Err(ApiError::new(
                StatusCode::NOT_FOUND,
                format!("{NO_SUCH_BRANCH} {}", request.branch),
            ))
        }
    })
    .await
}

pub(super) async fn branch(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<BranchRequest>,
) -> Result<Json<CommandReply>, ApiError> {
    if !valid_branch_name(&request.name) {
        return Err(ApiError::bad(INVALID_BRANCH));
    }
    if let Some(from) = &request.from {
        checked_id(from)?;
    }
    git_command(state, lifetime, id, move |repo| {
        if repo
            .refs()?
            .branches
            .iter()
            .any(|branch| branch.name == request.name)
        {
            return Err(ApiError::conflict(format!(
                "{BRANCH_EXISTS} {}",
                request.name
            )));
        }
        let mut args = git_args(&["switch", "-c", &request.name]);
        if let Some(from) = request.from {
            args.push(repo.commit(&from)?.id);
        }
        Ok(args)
    })
    .await
}

pub(super) async fn checkout_detached(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<RevisionRequest>,
) -> Result<Json<CommandReply>, ApiError> {
    checked_id(&request.id)?;
    git_command(state, lifetime, id, move |repo| {
        Ok(git_args(&[
            "switch",
            "--detach",
            &repo.commit(&request.id)?.id,
        ]))
    })
    .await
}

pub(super) async fn tag(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<TagRequest>,
) -> Result<Json<CommandReply>, ApiError> {
    if !valid_tag_name(&request.name) {
        return Err(ApiError::bad(INVALID_TAG));
    }
    checked_id(&request.id)?;
    let message = checked_message(request.message, TAG_MESSAGE_TOO_LONG)?;
    git_command(state, lifetime, id, move |repo| {
        if repo.refs()?.tags.iter().any(|tag| tag.name == request.name) {
            return Err(ApiError::conflict(format!("{TAG_EXISTS} {}", request.name)));
        }
        let target = repo.commit(&request.id)?.id;
        let mut args = git_args(&["tag"]);
        if let Some(message) = message {
            args.extend(["-m".to_owned(), message]);
        }
        args.extend([request.name, target]);
        Ok(args)
    })
    .await
}

pub(super) async fn cherry_pick(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<RevisionRequest>,
) -> Result<Json<CommandReply>, ApiError> {
    checked_id(&request.id)?;
    git_command(state, lifetime, id, move |repo| {
        Ok(git_args(&["cherry-pick", &repo.commit(&request.id)?.id]))
    })
    .await
}

pub(super) async fn stash(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<StashRequest>,
) -> Result<Json<CommandReply>, ApiError> {
    if request.staged_only && request.include_untracked {
        return Err(ApiError::bad(STASH_EXCLUSIVE));
    }
    let message = checked_message(request.message, STASH_MESSAGE_TOO_LONG)?;
    git_command(state, lifetime, id, move |_| {
        let mut args = git_args(&["stash", "push"]);
        if request.staged_only {
            args.push("--staged".to_owned());
        }
        if request.include_untracked {
            args.push("--include-untracked".to_owned());
        }
        if let Some(message) = message {
            args.extend(["-m".to_owned(), message]);
        }
        Ok(args)
    })
    .await
}

async fn stash_entry(
    state: Arc<NodeState>,
    lifetime: Lifetime,
    id: String,
    request: StashEntryRequest,
    action: StashAction,
) -> Result<Json<CommandReply>, ApiError> {
    git_command(state, lifetime, id, move |repo| {
        let stashes = repo.stashes()?;
        let Some(stash) = stashes.get(request.index) else {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                format!("{NO_SUCH_STASH} {}", request.index),
            ));
        };
        if request.id.is_some_and(|id| id != stash.id) {
            return Err(ApiError::conflict(STASH_CHANGED));
        }
        Ok(vec![
            "stash".to_owned(),
            action.verb().to_owned(),
            format!("stash@{{{}}}", request.index),
        ])
    })
    .await
}

pub(super) async fn stash_apply(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<StashEntryRequest>,
) -> Result<Json<CommandReply>, ApiError> {
    stash_entry(state, lifetime, id, request, StashAction::Apply).await
}
pub(super) async fn stash_pop(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<StashEntryRequest>,
) -> Result<Json<CommandReply>, ApiError> {
    stash_entry(state, lifetime, id, request, StashAction::Pop).await
}
pub(super) async fn stash_drop(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<StashEntryRequest>,
) -> Result<Json<CommandReply>, ApiError> {
    stash_entry(state, lifetime, id, request, StashAction::Drop).await
}
