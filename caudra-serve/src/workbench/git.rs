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
use caudra_files::scm::repo::{Commit, IndexKind, IndexedFile, Repo};
use caudra_terminal_host::bounded_process::run_apart;
use http::StatusCode;
use serde::{Deserialize, Serialize};

use super::{Access, ApiError, run};
use crate::lifetime::Lifetime;
use crate::node::NodeState;
use crate::projects::Projects;

const MAX_STATUS: usize = 10_000;
const MAX_PATHS: usize = 1000;
const LOG_PAGE: usize = 50;
const MAX_LOG_PAGE: usize = 100;
const MAX_LOG_OFFSET: usize = 100_000;
const MAX_MESSAGE: usize = 64 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(120);
const GIT_LIFETIME: Duration = Duration::from_secs(125);
const PATHS_REQUIRED: &str = "Provide between 1 and 1000 file paths";
const MESSAGE_REQUIRED: &str = "Provide a nonempty commit message of at most 64 KiB";
const NOT_ROOT: &str = "The repository must be rooted at this worktree";

#[derive(Clone, Serialize, PartialEq, Eq)]
pub(super) struct StatusEntry {
    pub path: String,
    pub status: String,
}

#[derive(Clone, Serialize, PartialEq, Eq)]
pub(super) struct StatusReply {
    pub branch: Option<String>,
    pub staged: Vec<StatusEntry>,
    pub unstaged: Vec<StatusEntry>,
    pub untracked: Vec<StatusEntry>,
    pub truncated: bool,
}

#[derive(Deserialize)]
pub(super) struct LogQuery {
    #[serde(default)]
    offset: usize,
    #[serde(default = "log_page")]
    limit: usize,
}

fn log_page() -> usize {
    LOG_PAGE
}

#[derive(Serialize)]
pub(super) struct LogReply {
    pub commits: Vec<Commit>,
    pub next_offset: Option<usize>,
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
}

#[derive(Serialize)]
pub(super) struct CommandReply {
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

#[derive(Serialize)]
pub(super) struct BranchesReply {
    pub current: Option<String>,
    pub branches: Vec<String>,
}

fn repository(root: &Root) -> Result<Repo, ApiError> {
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
        staged: Vec::new(),
        unstaged: Vec::new(),
        untracked: Vec::new(),
        truncated: changes.len() > MAX_STATUS,
    };
    for change in changes.into_iter().take(MAX_STATUS) {
        if confined::validate(&change.relative).is_err() {
            continue;
        }
        let entry = StatusEntry {
            path: change.relative,
            status: change.mark.letter().to_owned(),
        };
        if change.staged {
            reply.staged.push(entry);
        } else if change.mark == GitMark::Untracked {
            reply.untracked.push(entry);
        } else {
            reply.unstaged.push(entry);
        }
    }
    Ok(reply)
}

pub(super) async fn log(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<LogQuery>,
) -> Result<Json<LogReply>, ApiError> {
    if query.limit == 0 || query.limit > MAX_LOG_PAGE || query.offset > MAX_LOG_OFFSET {
        return Err(ApiError::bad(
            "Use a log page size of 1 to 100 and an offset at most 100000",
        ));
    }
    run(state, id, Access::Read, move |root, _| {
        let mut commits = repository(root)?.log_page(query.offset, query.limit + 1)?;
        let next_offset = (commits.len() > query.limit).then_some(query.offset + query.limit);
        commits.truncate(query.limit);
        Ok(Json(LogReply {
            commits,
            next_offset,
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
        let repo = repository(root)?;
        let (old, new) = match query.target {
            DiffTarget::Working => {
                let old = repo
                    .indexed_file(&query.path)?
                    .map(|file| file.bytes)
                    .unwrap_or_default();
                let new = working_file(root, &query.path)?
                    .map(|file| file.bytes)
                    .unwrap_or_default();
                (old, new)
            }
            DiffTarget::Staged => (
                repo.head_bytes(&query.path)?,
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
            )?,
            DiffTarget::Branch => repo.branch_sides(
                query
                    .base
                    .as_deref()
                    .ok_or_else(|| ApiError::bad("A base revision is required"))?,
                query.revision.as_deref().unwrap_or("HEAD"),
                &query.path,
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

fn command(
    root: &Root,
    projects: &Projects,
    args: &[&str],
) -> Result<Json<CommandReply>, ApiError> {
    repository(root)?;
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
    Ok(Json(reply))
}

pub(super) async fn commit(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
    Json(request): Json<CommitRequest>,
) -> Result<Json<CommandReply>, ApiError> {
    let _hold = lifetime.hold(GIT_LIFETIME);
    if request.message.trim().is_empty() || request.message.len() > MAX_MESSAGE {
        return Err(ApiError::bad(MESSAGE_REQUIRED));
    }
    run(state, id, Access::Write, move |root, projects| {
        command(root, projects, &["commit", "-m", &request.message])
    })
    .await
}
pub(super) async fn push(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
) -> Result<Json<CommandReply>, ApiError> {
    let _hold = lifetime.hold(GIT_LIFETIME);
    run(state, id, Access::Write, |root, projects| {
        command(root, projects, &["push"])
    })
    .await
}
pub(super) async fn pull(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(id): Path<String>,
) -> Result<Json<CommandReply>, ApiError> {
    let _hold = lifetime.hold(GIT_LIFETIME);
    run(state, id, Access::Write, |root, projects| {
        command(root, projects, &["pull", "--ff-only"])
    })
    .await
}
pub(super) async fn branches(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
) -> Result<Json<BranchesReply>, ApiError> {
    run(state, id, Access::Read, |root, _| {
        let repo = repository(root)?;
        Ok(Json(BranchesReply {
            current: repo.head_label(),
            branches: repo.branches()?,
        }))
    })
    .await
}
