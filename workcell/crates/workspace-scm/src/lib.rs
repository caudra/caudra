#![forbid(unsafe_code)]

#[cfg(unix)]
use std::path::Component;
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet, VecDeque},
    ffi::OsString,
    fs::{File, Metadata},
    io::Read,
    mem::size_of,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use gix::{bstr::BStr, remote::Direction};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::{
    fs,
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{OwnedSemaphorePermit, Semaphore},
    time::{Instant, sleep, timeout, timeout_at},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use workcell_host_contract::{
    ContractVersion, Cursor, MAX_SCM_COMMIT_BYTES, MAX_SCM_CONFIG_BYTES, MAX_SCM_DIFF_BYTES,
    MAX_SCM_DIFF_LINES, MAX_SCM_DIFF_PARSED_LINES, MAX_SCM_DIFF_SCAN_BYTES, MAX_SCM_LOG_COMMITS,
    MAX_SCM_LOG_ENTRIES, MAX_SCM_LOG_REFS, MAX_SCM_LOG_SCAN_BYTES, MAX_SCM_PATHS,
    MAX_SCM_SHALLOW_BYTES, MAX_SCM_SHALLOW_COMMITS, MAX_SCM_SIDE_BYTES, MAX_SCM_SIDE_LINES,
    MAX_SCM_STATUS_ENTRIES, ResourceId, Revision, ScmChangeKind, ScmCommit, ScmDiffLine,
    ScmDiffLineKind, ScmDiffRequest, ScmDiffResponse, ScmDiffTarget, ScmDiscoverRequest,
    ScmDiscoverResponse, ScmLogRequest, ScmLogResponse, ScmMutation, ScmMutationPreview,
    ScmMutationResponse, ScmReadSideRequest, ScmReadSideResponse, ScmRef, ScmRefKind,
    ScmRepository, ScmRepositoryRevisions, ScmSide, ScmStatusEntry, ScmStatusRequest,
    ScmStatusResponse, ScmText, ScmUpstream, WorkspacePath, WorkspaceRequestBinding,
};
use workcell_mcp_files::{FileToolGroup, WorkspaceError, WorkspaceRepositoryResource};

const MAX_REPOSITORIES: usize = 64;
const MAX_CURSORS: usize = 256;
const MAX_STATUS_OUTPUT_BYTES: usize = 8 * 1_024 * 1_024;
const MAX_INDEX_BYTES: usize = 64 * 1_024 * 1_024;
const MAX_WORKTREE_REVISION_BYTES: usize = 64 * 1_024 * 1_024;
const MAX_DIFF_SOURCE_BYTES: usize = 8 * 1_024 * 1_024;
const MAX_COMMIT_PARENTS: usize = 64;
const MAX_COMMIT_SUMMARY_BYTES: usize = 4_096;
/// A commit body is prose a person wrote, so it is allowed more room than the
/// subject line while still being bounded: a log page carries many of them.
const MAX_COMMIT_BODY_BYTES: usize = 16_384;
const GIT_TIMEOUT: Duration = Duration::from_secs(30);
const GIT_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_GIT_VERSION_BYTES: usize = 128;
const GIT_DIR_OPTION: &str = "--git-dir=";
/// The `GIT_*` variables an object reader keeps, so it reads the user's
/// global config as Git does; any other could point it elsewhere.
const KEPT_GIT_VARIABLES: [&str; 2] = ["GIT_CONFIG_GLOBAL", "GIT_CONFIG_NOSYSTEM"];
const GIT_VARIABLE_PREFIX: &[u8] = b"GIT_";
/// Longer than an object id, its kind and its size on one line.
const MAX_CAT_FILE_HEADER_BYTES: u64 = 128;
const CAT_FILE_MISSING: &[u8] = b"missing";
/// The refs a log request reads, and the bytes of their names in all, so a
/// repository with a great many refs decorates its log from the first of
/// them rather than reading every one.
const MAX_LOG_REF_TARGETS: usize = 100_000;
const MAX_LOG_REF_NAME_BYTES: usize = 4 * 1_024 * 1_024;
/// The namespaces a log lists refs from, in the order `git for-each-ref`
/// sorts them, with the kind of ref each holds.
const LOG_REF_NAMESPACES: [(&str, ScmRefKind); 3] = [
    ("refs/heads/", ScmRefKind::Branch),
    ("refs/remotes/", ScmRefKind::Remote),
    ("refs/tags/", ScmRefKind::Tag),
];
/// Each ref as its object id, the id a tag peels to and that object's kind,
/// `s` when it is symbolic, and its full name. Peeling reads every ref's
/// object, so git fails the listing on a ref at a missing object.
const PEELED_REF_FORMAT: &str = "--format=%(objectname)%00%(*objectname)%00%(*objecttype)%00%(if)%(symref)%(then)s%(end)%00%(refname)";
/// [`PEELED_REF_FORMAT`] without the fields that read objects.
const UNPEELED_REF_FORMAT: &str =
    "--format=%(objectname)%00%00%00%(if)%(symref)%(then)s%(end)%00%(refname)";
/// Longer than a ref's fields besides its short name, with their separators.
const MAX_REF_FIELDS_BYTES: usize = 256;
const TAG_KIND: &[u8] = b"tag";
const CONFIG_FILE_NAME: &str = "config";
const SHALLOW_FILE_NAME: &str = "shallow";
/// The ref a detached `HEAD` is listed as.
const DETACHED_HEAD: &str = "HEAD";
/// Which of `HEAD` and its upstream reach a commit, as bits.
const FROM_HEAD: u8 = 1;
const FROM_UPSTREAM: u8 = 2;
const FROM_BOTH: u8 = FROM_HEAD | FROM_UPSTREAM;
pub const MAX_CONCURRENT_SCM_OPERATIONS: usize = 4;

fn concurrency() -> &'static Arc<Semaphore> {
    static SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEMAPHORE.get_or_init(|| Arc::new(Semaphore::new(MAX_CONCURRENT_SCM_OPERATIONS)))
}

async fn acquire(token: &CancellationToken) -> Result<OwnedSemaphorePermit, ScmError> {
    tokio::select! {
        biased;
        () = token.cancelled() => Err(ScmError::Cancelled),
        permit = concurrency().clone().acquire_owned() => {
            permit.map_err(|_| ScmError::OperationFailed)
        }
    }
}

struct ScmAdmission {
    _permit: OwnedSemaphorePermit,
    #[cfg(test)]
    _observation: Option<AdmissionObservation>,
}

#[cfg(test)]
struct AdmissionObserver {
    active: std::sync::atomic::AtomicUsize,
    maximum: std::sync::atomic::AtomicUsize,
    barrier: tokio::sync::Barrier,
}

#[cfg(test)]
struct AdmissionObservation {
    observer: Arc<AdmissionObserver>,
}

#[cfg(test)]
impl AdmissionObserver {
    fn new(parties: usize) -> Arc<Self> {
        Arc::new(Self {
            active: std::sync::atomic::AtomicUsize::new(0),
            maximum: std::sync::atomic::AtomicUsize::new(0),
            barrier: tokio::sync::Barrier::new(parties),
        })
    }

    async fn enter(self: &Arc<Self>) -> AdmissionObservation {
        let active = self
            .active
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            .saturating_add(1);
        self.maximum
            .fetch_max(active, std::sync::atomic::Ordering::SeqCst);
        self.barrier.wait().await;
        AdmissionObservation {
            observer: self.clone(),
        }
    }
}

#[cfg(test)]
impl Drop for AdmissionObservation {
    fn drop(&mut self) {
        self.observer
            .active
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
fn concurrency_test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

#[cfg(unix)]
type ConfigFileIdentity = (u64, u64, u64, i64, i64, i64, i64);

#[cfg(not(unix))]
type ConfigFileIdentity = (
    u64,
    Option<std::time::SystemTime>,
    Option<std::time::SystemTime>,
);

#[derive(Clone, Debug, Eq, PartialEq)]
enum RepositoryConfigSnapshot {
    Missing,
    Present {
        identity: ConfigFileIdentity,
        digest: [u8; 32],
    },
}

#[derive(Clone)]
pub struct ScmGroup {
    files: FileToolGroup,
    git_executable: Arc<PathBuf>,
    state: Arc<Mutex<ScmState>>,
    #[cfg(test)]
    admission_observer: Option<Arc<AdmissionObserver>>,
}

#[derive(Default)]
struct ScmState {
    repositories: HashMap<ResourceId, RepositoryBinding>,
    repository_order: VecDeque<ResourceId>,
    cursors: HashMap<Cursor, CursorBinding>,
    cursor_order: VecDeque<Cursor>,
}

#[derive(Clone, Debug)]
struct RepositoryBinding {
    resource: WorkspaceRepositoryResource,
    identity: Revision,
    binding: WorkspaceRequestBinding,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum CursorKind {
    Status,
    Log,
    Diff,
}

struct CursorBinding {
    kind: CursorKind,
    binding: WorkspaceRequestBinding,
    request: Revision,
    result: Revision,
    offset: usize,
}

#[derive(Debug)]
pub struct PreparedScmMutation {
    repository: RepositoryBinding,
    mutation: ScmMutation,
    preview: ScmMutationPreview,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScmMutationFailure {
    error: ScmError,
    side_effects_possible: bool,
}

impl ScmMutationFailure {
    #[must_use]
    pub const fn error(self) -> ScmError {
        self.error
    }

    #[must_use]
    pub const fn side_effects_possible(self) -> bool {
        self.side_effects_possible
    }

    const fn clean(error: ScmError) -> Self {
        Self {
            error,
            side_effects_possible: false,
        }
    }

    const fn uncertain(error: ScmError) -> Self {
        Self {
            error,
            side_effects_possible: true,
        }
    }
}

impl PreparedScmMutation {
    /// Conservative retained bytes, excluding filesystem state shared by the repository binding.
    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(self.repository.retained_bytes())
            .saturating_add(scm_mutation_bytes(&self.mutation))
            .saturating_add(scm_preview_bytes(&self.preview))
    }

    #[must_use]
    pub fn repository_resource_id(&self) -> &ResourceId {
        self.repository.resource.resource_id()
    }

    pub fn path_resource_id(&self, path: &WorkspacePath) -> Result<ResourceId, ScmError> {
        self.repository
            .resource
            .path_resource_id(path)
            .map_err(map_workspace_error)
    }
    pub fn repository_resource_scope(&self) -> Result<Vec<ResourceId>, ScmError> {
        self.repository
            .resource
            .resource_scope()
            .map_err(map_workspace_error)
    }

    pub fn path_resource_scope(&self, path: &WorkspacePath) -> Result<Vec<ResourceId>, ScmError> {
        self.repository
            .resource
            .path_resource_scope(path)
            .map_err(map_workspace_error)
    }
}

impl RepositoryBinding {
    fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(self.resource.retained_bytes())
            .saturating_add(self.identity.as_str().len().saturating_mul(2))
            .saturating_add(workspace_binding_retained_bytes(&self.binding))
    }
}

fn scm_mutation_bytes(mutation: &ScmMutation) -> usize {
    mutation.retained_bytes()
}

fn scm_preview_bytes(preview: &ScmMutationPreview) -> usize {
    size_of::<ScmMutationPreview>()
        .saturating_add(scm_mutation_bytes(&preview.mutation))
        .saturating_add(preview.repository_identity.as_str().len().saturating_mul(2))
        .saturating_add(
            [
                &preview.revisions.repository,
                &preview.revisions.head,
                &preview.revisions.index,
                &preview.revisions.worktree,
            ]
            .into_iter()
            .map(|revision| revision.retained_bytes())
            .fold(0, usize::saturating_add),
        )
        .saturating_add(
            preview
                .entries
                .capacity()
                .saturating_mul(size_of::<ScmStatusEntry>()),
        )
        .saturating_add(
            preview
                .entries
                .iter()
                .map(|entry| entry.path.retained_bytes())
                .fold(0, usize::saturating_add),
        )
}

fn workspace_binding_retained_bytes(binding: &WorkspaceRequestBinding) -> usize {
    size_of::<WorkspaceRequestBinding>()
        .saturating_add(binding.host.server_id.retained_bytes())
        .saturating_add(binding.host.instance_id.retained_bytes())
        .saturating_add(binding.host.workspace_id.retained_bytes())
        .saturating_add(binding.host.workspace_generation.retained_bytes())
        .saturating_add(binding.host.root_project_id.retained_bytes())
        .saturating_add(binding.host.principal_id.retained_bytes())
        .saturating_add(binding.host.cwd_handle.retained_bytes())
        .saturating_add(binding.host.catalog_revision.retained_bytes())
        .saturating_add(binding.host.policy_revision.retained_bytes())
        .saturating_add(binding.cwd_handle.retained_bytes())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ScmError {
    #[error("SCM request is invalid")]
    InvalidRequest,
    #[error("SCM repository handle is unknown or stale")]
    StaleRepository,
    #[error("SCM cursor is invalid")]
    InvalidCursor,
    #[error("SCM cursor is stale")]
    StaleCursor,
    #[error("SCM prepared operation is stale")]
    StalePreparedOperation,
    #[error("SCM repository is unavailable")]
    RepositoryUnavailable,
    #[error("Not a Git repository")]
    NotRepository,
    #[error("SCM repository layout is unsupported")]
    UnsupportedRepository,
    #[error("SCM data exceeds a configured limit")]
    LimitExceeded,
    #[error("SCM data is not valid UTF-8")]
    UnsupportedEncoding,
    #[error("SCM index is locked by another operation")]
    Locked,
    #[error("SCM operation was cancelled")]
    Cancelled,
    #[error("SCM operation timed out")]
    TimedOut,
    #[error(
        "Reading the repository took longer than the {}-second limit",
        GIT_TIMEOUT.as_secs()
    )]
    ReadTimeLimit,
    #[error("SCM operation failed")]
    OperationFailed,
}

impl ScmError {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::StaleRepository => "stale_repository",
            Self::InvalidCursor => "invalid_cursor",
            Self::StaleCursor => "stale_cursor",
            Self::StalePreparedOperation => "stale_prepared_operation",
            Self::RepositoryUnavailable => "repository_unavailable",
            Self::NotRepository => "not_repository",
            Self::UnsupportedRepository => "unsupported_repository",
            Self::LimitExceeded => "limit_exceeded",
            Self::UnsupportedEncoding => "unsupported_encoding",
            Self::Locked => "repository_locked",
            Self::Cancelled => "cancelled",
            Self::TimedOut | Self::ReadTimeLimit => "timed_out",
            Self::OperationFailed => "operation_failed",
        }
    }
}

impl ScmGroup {
    #[must_use]
    pub fn new(files: FileToolGroup) -> Self {
        Self::with_executable(files, PathBuf::from("git"))
    }

    pub async fn probe(files: FileToolGroup, executable: PathBuf) -> Option<Self> {
        let _permit = concurrency().clone().acquire_owned().await.ok()?;
        git_available(&executable)
            .await
            .then(|| Self::with_executable(files, executable))
    }

    fn with_executable(files: FileToolGroup, git_executable: PathBuf) -> Self {
        Self {
            files,
            git_executable: Arc::new(git_executable),
            state: Arc::new(Mutex::new(ScmState::default())),
            #[cfg(test)]
            admission_observer: None,
        }
    }

    async fn admit(&self, token: &CancellationToken) -> Result<ScmAdmission, ScmError> {
        let permit = acquire(token).await?;
        Ok(ScmAdmission {
            _permit: permit,
            #[cfg(test)]
            _observation: match &self.admission_observer {
                Some(observer) => Some(observer.enter().await),
                None => None,
            },
        })
    }

    pub async fn discover(
        &self,
        request: &ScmDiscoverRequest,
        token: &CancellationToken,
    ) -> Result<ScmDiscoverResponse, ScmError> {
        check_cancelled(token)?;
        let _admission = self.admit(token).await?;
        let resource = self
            .files
            .workspace_discover_repository(&request.binding.cwd_handle, &request.path)
            .await
            .map_err(map_workspace_error)?;
        verify_repository(&resource)?;
        let identity = repository_identity(&resource)?;
        let revisions = repository_revisions(&self.git_executable, &resource, token).await?;
        let handle = ResourceId::new(format!("scm_{}", Uuid::new_v4()))
            .map_err(|_| ScmError::OperationFailed)?;
        let repository = ScmRepository {
            handle: handle.clone(),
            resource_id: resource.resource_id().clone(),
            root: WorkspacePath::new(resource.relative_path())
                .map_err(|_| ScmError::OperationFailed)?,
            identity: identity.clone(),
            revisions,
        };
        let mut state = lock(&self.state);
        state.repositories.insert(
            handle.clone(),
            RepositoryBinding {
                resource,
                identity,
                binding: request.binding.clone(),
            },
        );
        state.repository_order.push_back(handle);
        while state.repository_order.len() > MAX_REPOSITORIES {
            if let Some(expired) = state.repository_order.pop_front() {
                state.repositories.remove(&expired);
            }
        }
        Ok(ScmDiscoverResponse {
            version: ContractVersion::V1,
            repository,
        })
    }

    pub async fn status(
        &self,
        request: &ScmStatusRequest,
        token: &CancellationToken,
    ) -> Result<ScmStatusResponse, ScmError> {
        validate_page_size(request.page_size, MAX_SCM_STATUS_ENTRIES)?;
        let _admission = self.admit(token).await?;
        let repository = self
            .repository(&request.repository_handle, &request.binding)
            .await?;
        let snapshot = status_snapshot(&self.git_executable, &repository.resource, token).await?;
        let revision = snapshot.revisions.repository.clone();
        let request_revision = digest(&(&request.repository_handle, "status"))?;
        let offset = self.cursor_offset(
            request.cursor.as_ref(),
            CursorKind::Status,
            &request.binding,
            &request_revision,
            &revision,
        )?;
        let page_size = request.page_size as usize;
        let end = offset.saturating_add(page_size).min(snapshot.entries.len());
        let next_cursor = (end < snapshot.entries.len())
            .then(|| {
                self.insert_cursor(
                    CursorKind::Status,
                    request.binding.clone(),
                    request_revision,
                    revision.clone(),
                    end,
                )
            })
            .transpose()?;
        Ok(ScmStatusResponse {
            version: ContractVersion::V1,
            revisions: snapshot.revisions,
            revision,
            entries: snapshot
                .entries
                .into_iter()
                .skip(offset)
                .take(page_size)
                .collect(),
            next_cursor,
        })
    }

    pub async fn log(
        &self,
        request: &ScmLogRequest,
        token: &CancellationToken,
    ) -> Result<ScmLogResponse, ScmError> {
        validate_page_size(request.page_size, MAX_SCM_LOG_ENTRIES)?;
        let admission = self.admit(token).await?;
        let deadline = Instant::now() + GIT_TIMEOUT;
        let repository = self
            .repository(&request.repository_handle, &request.binding)
            .await?;
        check_cancelled(token)?;
        let repo = verify_repository(&repository.resource)?;
        let head_id = head_object_id(&repo)?;
        let head = revision_from_head(head_id.as_ref())?;
        let tracking = tracking(&repo)?;
        let current = repo
            .head_name()
            .map_err(|_| ScmError::RepositoryUnavailable)?;
        let object_hash = repo.object_hash();
        drop(repo);
        let (mut ref_targets, admission) = ref_targets(
            &self.git_executable,
            repository.resource.git_dir(),
            current.as_ref().map(|current| current.as_bstr()),
            object_hash,
            deadline,
            token,
            admission,
        )
        .await?;
        if current.is_none()
            && let Some(head) = head_id
        {
            ref_targets.push(RefTarget {
                name: DETACHED_HEAD.to_owned(),
                kind: ScmRefKind::Head,
                target: head,
            });
        }
        let mut objects = CatFile::spawn(
            &self.git_executable,
            repository.resource.git_dir(),
            deadline,
            token,
            admission,
        )
        .await?;
        let response = async {
            let tracking = match tracking {
                Some((name, Some(target))) => {
                    Some((name, peel(&mut objects, target, &mut Vec::new()).await?))
                }
                tracking => tracking,
            };
            let upstream_tip = tracking.as_ref().and_then(|(_, tip)| *tip);
            let request_revision = digest(&(&request.repository_handle, "log"))?;
            let result_revision =
                digest(&(head.as_str(), upstream_tip.map(|tip| tip.to_string())))?;
            let offset = self.cursor_offset(
                request.cursor.as_ref(),
                CursorKind::Log,
                &request.binding,
                &request_revision,
                &result_revision,
            )?;
            let shallow_commits = if head_id.is_some() || upstream_tip.is_some() {
                read_shallow_commits(object_hash, repository.resource.git_dir(), token)?
            } else {
                HashSet::new()
            };
            let page = collect_log_page(
                &mut objects,
                head_id,
                upstream_tip,
                &shallow_commits,
                offset,
                request.page_size as usize,
                token,
            )
            .await?;
            let refs = page_refs(ref_targets, &page.commits)?;
            let next_offset = offset.saturating_add(page.commits.len());
            let next_cursor = page
                .has_more
                .then(|| {
                    self.insert_cursor(
                        CursorKind::Log,
                        request.binding.clone(),
                        request_revision,
                        result_revision.clone(),
                        next_offset,
                    )
                })
                .transpose()?;
            let divergence = page.divergence.unwrap_or_default();
            let upstream = tracking
                .map(|(name, tip)| {
                    Ok::<_, ScmError>(ScmUpstream {
                        name: ScmText::new(name).map_err(|_| ScmError::LimitExceeded)?,
                        tip: tip.as_ref().map(object_revision).transpose()?,
                        ahead: divergence.ahead,
                        behind: divergence.behind,
                        merge_base: divergence
                            .merge_base
                            .as_ref()
                            .map(object_revision)
                            .transpose()?,
                    })
                })
                .transpose()?;
            Ok::<_, ScmError>(ScmLogResponse {
                version: ContractVersion::V1,
                head_revision: head,
                revision: result_revision,
                commits: page.commits,
                refs,
                head: head_id.as_ref().map(object_revision).transpose()?,
                upstream,
                truncated: page.has_more || !page.complete,
                next_cursor,
            })
        }
        .await;
        objects.close().await;
        response
    }

    pub async fn diff(
        &self,
        request: &ScmDiffRequest,
        token: &CancellationToken,
    ) -> Result<ScmDiffResponse, ScmError> {
        validate_read_limits(
            request.max_lines,
            request.max_bytes,
            MAX_SCM_DIFF_LINES,
            MAX_SCM_DIFF_BYTES,
        )?;
        validate_diff_target(&request.target)?;
        let _admission = self.admit(token).await?;
        let repository = self
            .repository(&request.repository_handle, &request.binding)
            .await?;
        let revisions =
            repository_revisions(&self.git_executable, &repository.resource, token).await?;
        let repository_revision = revisions.repository.clone();
        let path = match &request.path {
            Some(path) => Some(
                repository
                    .resource
                    .resolve_path(path)
                    .await
                    .map_err(map_workspace_error)?
                    .relative_to_repository()
                    .clone(),
            ),
            None => None,
        };
        let collected = collect_diff(
            &self.git_executable,
            &repository.resource,
            &request.target,
            path.as_ref(),
            token,
        )
        .await?;
        let revision = digest(&(&collected.lines, collected.truncated))?;
        let request_revision = digest(&(
            &request.repository_handle,
            &request.target,
            &path,
            request.max_lines,
            request.max_bytes,
        ))?;
        let offset = self.cursor_offset(
            request.cursor.as_ref(),
            CursorKind::Diff,
            &request.binding,
            &request_revision,
            &revision,
        )?;
        let mut bytes = 0usize;
        let mut page = Vec::new();
        for line in collected.lines.iter().skip(offset) {
            if page.len() >= request.max_lines as usize {
                break;
            }
            let line_bytes = serde_json::to_vec(line)
                .map_err(|_| ScmError::OperationFailed)?
                .len();
            if bytes.saturating_add(line_bytes) > request.max_bytes as usize {
                if page.is_empty() {
                    return Err(ScmError::LimitExceeded);
                }
                break;
            }
            bytes = bytes.saturating_add(line_bytes);
            page.push(line.clone());
        }
        let end = offset.saturating_add(page.len());
        let retained_more = end < collected.lines.len();
        let truncated = retained_more || collected.truncated;
        let next_cursor = retained_more
            .then(|| {
                self.insert_cursor(
                    CursorKind::Diff,
                    request.binding.clone(),
                    request_revision,
                    revision.clone(),
                    end,
                )
            })
            .transpose()?;
        Ok(ScmDiffResponse {
            version: ContractVersion::V1,
            repository_revision,
            revision,
            lines: page,
            truncated,
            next_cursor,
        })
    }

    pub async fn read_side(
        &self,
        request: &ScmReadSideRequest,
        token: &CancellationToken,
    ) -> Result<ScmReadSideResponse, ScmError> {
        validate_read_limits(
            request.max_lines,
            request.max_bytes,
            MAX_SCM_SIDE_LINES,
            MAX_SCM_SIDE_BYTES,
        )?;
        if request.start_line == 0 {
            return Err(ScmError::InvalidRequest);
        }
        if let ScmSide::Commit { revision } = &request.side {
            validate_object_id(revision)?;
        }
        let _admission = self.admit(token).await?;
        let repository = self
            .repository(&request.repository_handle, &request.binding)
            .await?;
        let resolved = repository
            .resource
            .resolve_path(&request.path)
            .await
            .map_err(map_workspace_error)?;
        let path = resolved.relative_to_repository().clone();
        let bytes = match &request.side {
            ScmSide::Worktree => {
                read_file_bounded(resolved.path(), MAX_DIFF_SOURCE_BYTES, token).await?
            }
            ScmSide::Head => {
                git_blob(
                    &self.git_executable,
                    &repository.resource,
                    &format!("HEAD:{}", path.as_str()),
                    token,
                )
                .await?
            }
            ScmSide::Index => {
                git_blob(
                    &self.git_executable,
                    &repository.resource,
                    &format!(":{}", path.as_str()),
                    token,
                )
                .await?
            }
            ScmSide::Commit { revision } => {
                git_blob(
                    &self.git_executable,
                    &repository.resource,
                    &format!("{}:{}", revision.as_str(), path.as_str()),
                    token,
                )
                .await?
            }
        };
        let text = String::from_utf8(bytes.clone()).map_err(|_| ScmError::UnsupportedEncoding)?;
        let all_lines = split_lines(&text);
        let start = request.start_line as usize - 1;
        let mut content = String::new();
        let mut consumed = 0usize;
        for line in all_lines
            .iter()
            .skip(start)
            .take(request.max_lines as usize)
        {
            let separator = usize::from(consumed > 0);
            if content
                .len()
                .saturating_add(separator)
                .saturating_add(line.len())
                > request.max_bytes as usize
            {
                break;
            }
            if separator == 1 {
                content.push('\n');
            }
            content.push_str(line);
            consumed = consumed.saturating_add(1);
        }
        if consumed == 0 && start < all_lines.len() && !all_lines[start].is_empty() {
            return Err(ScmError::LimitExceeded);
        }
        let end = start.saturating_add(consumed);
        let truncated = end < all_lines.len();
        Ok(ScmReadSideResponse {
            version: ContractVersion::V1,
            repository_revision: repository_revisions(
                &self.git_executable,
                &repository.resource,
                token,
            )
            .await?
            .repository,
            resource_id: repository
                .resource
                .path_resource_id(&path)
                .map_err(map_workspace_error)?,
            revision: digest_bytes(&bytes)?,
            path,
            side: request.side.clone(),
            content: ScmText::new(content).map_err(|_| ScmError::OperationFailed)?,
            start_line: request.start_line,
            end_line: u32::try_from(end).unwrap_or(u32::MAX),
            total_lines: u32::try_from(all_lines.len()).unwrap_or(u32::MAX),
            truncated,
            next_start_line: truncated.then(|| u32::try_from(end + 1).unwrap_or(u32::MAX)),
        })
    }

    pub async fn prepare_mutation(
        &self,
        repository_handle: &ResourceId,
        binding: &WorkspaceRequestBinding,
        mutation: ScmMutation,
        token: &CancellationToken,
    ) -> Result<PreparedScmMutation, ScmError> {
        self.prepare_mutation_bounded(repository_handle, binding, mutation, usize::MAX, token)
            .await
    }

    pub async fn prepare_mutation_bounded(
        &self,
        repository_handle: &ResourceId,
        binding: &WorkspaceRequestBinding,
        mutation: ScmMutation,
        maximum_retained_bytes: usize,
        token: &CancellationToken,
    ) -> Result<PreparedScmMutation, ScmError> {
        let _admission = self.admit(token).await?;
        let repository = self.repository(repository_handle, binding).await?;
        if !repository.resource.allow_write() {
            return Err(ScmError::InvalidRequest);
        }
        let paths = validate_mutation_paths(&repository.resource, &mutation).await?;
        let mutation = match mutation {
            ScmMutation::Stage { .. } => ScmMutation::Stage {
                paths: paths.clone(),
            },
            ScmMutation::Unstage { .. } => ScmMutation::Unstage {
                paths: paths.clone(),
            },
            ScmMutation::Discard { .. } => ScmMutation::Discard {
                paths: paths.clone(),
            },
        };
        let snapshot = status_snapshot(&self.git_executable, &repository.resource, token).await?;
        let entries = mutation_entries(&snapshot.entries, &paths, &mutation)?;
        let preview = ScmMutationPreview {
            mutation: mutation.clone(),
            repository_identity: repository.identity.clone(),
            revisions: snapshot.revisions,
            entries,
        };
        let prepared = PreparedScmMutation {
            repository,
            mutation,
            preview,
        };
        if prepared.retained_bytes() > maximum_retained_bytes {
            return Err(ScmError::LimitExceeded);
        }
        Ok(prepared)
    }

    pub async fn execute_mutation(
        &self,
        prepared: PreparedScmMutation,
        token: &CancellationToken,
    ) -> Result<ScmMutationResponse, ScmError> {
        self.execute_mutation_tracked(prepared, token)
            .await
            .map_err(ScmMutationFailure::error)
    }

    pub async fn execute_mutation_tracked(
        &self,
        prepared: PreparedScmMutation,
        token: &CancellationToken,
    ) -> Result<ScmMutationResponse, ScmMutationFailure> {
        check_cancelled(token).map_err(ScmMutationFailure::clean)?;
        let _admission = self.admit(token).await.map_err(ScmMutationFailure::clean)?;
        let _guard = prepared
            .repository
            .resource
            .mutation_guard()
            .await
            .map_err(map_workspace_error)
            .map_err(ScmMutationFailure::clean)?;
        prepared
            .repository
            .resource
            .revalidate()
            .await
            .map_err(|_| ScmMutationFailure::clean(ScmError::StalePreparedOperation))?;
        if repository_identity(&prepared.repository.resource).map_err(ScmMutationFailure::clean)?
            != prepared.repository.identity
        {
            return Err(ScmMutationFailure::clean(ScmError::StalePreparedOperation));
        }
        let current =
            repository_revisions(&self.git_executable, &prepared.repository.resource, token)
                .await
                .map_err(ScmMutationFailure::clean)?;
        if current != prepared.preview.revisions {
            return Err(ScmMutationFailure::clean(ScmError::StalePreparedOperation));
        }
        if fs::try_exists(prepared.repository.resource.git_dir().join("index.lock"))
            .await
            .unwrap_or(true)
        {
            return Err(ScmMutationFailure::clean(ScmError::Locked));
        }
        let paths = prepared
            .mutation
            .paths()
            .iter()
            .map(|path| path.as_str())
            .collect::<Vec<_>>();
        let mut arguments = match &prepared.mutation {
            ScmMutation::Stage { .. } => vec!["add"],
            ScmMutation::Unstage { .. } => vec!["restore", "--staged"],
            ScmMutation::Discard { .. } => vec!["restore", "--worktree"],
        };
        arguments.push("--");
        arguments.extend(paths);
        git_mutation(
            &self.git_executable,
            &prepared.repository.resource,
            &arguments,
            token,
        )
        .await
        .map_err(ScmMutationFailure::uncertain)?;
        let revisions =
            repository_revisions(&self.git_executable, &prepared.repository.resource, token)
                .await
                .map_err(ScmMutationFailure::uncertain)?;
        Ok(ScmMutationResponse {
            version: ContractVersion::V1,
            mutation: prepared.mutation,
            revisions,
        })
    }

    #[must_use]
    pub const fn preview(prepared: &PreparedScmMutation) -> &ScmMutationPreview {
        &prepared.preview
    }

    async fn repository(
        &self,
        handle: &ResourceId,
        binding: &WorkspaceRequestBinding,
    ) -> Result<RepositoryBinding, ScmError> {
        let repository = lock(&self.state)
            .repositories
            .get(handle)
            .cloned()
            .ok_or(ScmError::StaleRepository)?;
        if !same_workspace_binding(&repository.binding, binding) {
            return Err(ScmError::StaleRepository);
        }
        repository
            .resource
            .revalidate()
            .await
            .map_err(|_| ScmError::StaleRepository)?;
        if repository_identity(&repository.resource)? != repository.identity {
            return Err(ScmError::StaleRepository);
        }
        verify_repository(&repository.resource)?;
        Ok(repository)
    }

    fn cursor_offset(
        &self,
        cursor: Option<&Cursor>,
        kind: CursorKind,
        workspace_binding: &WorkspaceRequestBinding,
        request: &Revision,
        result: &Revision,
    ) -> Result<usize, ScmError> {
        let Some(cursor) = cursor else {
            return Ok(0);
        };
        let state = lock(&self.state);
        let binding = state.cursors.get(cursor).ok_or(ScmError::InvalidCursor)?;
        if binding.kind != kind
            || !same_workspace_binding(&binding.binding, workspace_binding)
            || &binding.request != request
        {
            return Err(ScmError::InvalidCursor);
        }
        if &binding.result != result {
            return Err(ScmError::StaleCursor);
        }
        Ok(binding.offset)
    }

    fn insert_cursor(
        &self,
        kind: CursorKind,
        binding: WorkspaceRequestBinding,
        request: Revision,
        result: Revision,
        offset: usize,
    ) -> Result<Cursor, ScmError> {
        let cursor = Cursor::new(format!("scm_cursor_{}", Uuid::new_v4()))
            .map_err(|_| ScmError::OperationFailed)?;
        let mut state = lock(&self.state);
        state.cursors.insert(
            cursor.clone(),
            CursorBinding {
                kind,
                binding,
                request,
                result,
                offset,
            },
        );
        state.cursor_order.push_back(cursor.clone());
        while state.cursor_order.len() > MAX_CURSORS {
            if let Some(expired) = state.cursor_order.pop_front() {
                state.cursors.remove(&expired);
            }
        }
        Ok(cursor)
    }
}

fn same_workspace_binding(left: &WorkspaceRequestBinding, right: &WorkspaceRequestBinding) -> bool {
    left.cwd_handle == right.cwd_handle
        && left.host.server_id == right.host.server_id
        && left.host.workspace_id == right.host.workspace_id
        && left.host.workspace_generation == right.host.workspace_generation
        && left.host.root_project_id == right.host.root_project_id
        && left.host.principal_id == right.host.principal_id
        && left.host.cwd_handle == right.host.cwd_handle
        && left.host.catalog_revision == right.host.catalog_revision
        && left.host.policy_revision == right.host.policy_revision
}

struct StatusSnapshot {
    revisions: ScmRepositoryRevisions,
    entries: Vec<ScmStatusEntry>,
}

#[derive(Debug)]
struct LogPage {
    commits: Vec<ScmCommit>,
    has_more: bool,
    /// Whether the walk reached every commit, rather than stopping at the
    /// commit count or the scan budget.
    complete: bool,
    divergence: Option<Divergence>,
}

/// How far `HEAD` and its upstream have moved apart within the walk.
#[derive(Debug, Default, PartialEq, Eq)]
struct Divergence {
    ahead: u32,
    behind: u32,
    merge_base: Option<gix::ObjectId>,
}

/// One walked commit, as much as ordering it needs.
struct LogNode {
    id: gix::ObjectId,
    parents: Vec<gix::ObjectId>,
    time: i64,
}

struct LogWalk {
    nodes: Vec<LogNode>,
    complete: bool,
}

enum CommitDecode {
    Commit {
        commit: Option<ScmCommit>,
        parents: Vec<gix::ObjectId>,
        time: i64,
    },
    ScanLimitReached,
}

trait CommitObjectStore {
    /// The kind and size of `id`, or `None` when the repository lacks it.
    async fn object_header(
        &mut self,
        id: &gix::ObjectId,
    ) -> Result<Option<(gix::objs::Kind, u64)>, ScmError>;

    async fn load_object<'a>(
        &mut self,
        id: &gix::ObjectId,
        buffer: &'a mut Vec<u8>,
    ) -> Result<gix::objs::Data<'a>, ScmError>;
}

/// An object `git cat-file --batch` named whose body is still unread.
struct Announced {
    id: gix::ObjectId,
    kind: gix::objs::Kind,
    size: u64,
}

/// A child and the admission it runs under, which is released only once the
/// child is reaped: by [`Admitted::reap`], or by a task of its own when this
/// is dropped unreaped, as an aborted request drops it.
struct Admitted(Option<(Child, ScmAdmission)>);

impl Admitted {
    /// Reaps the child in place, so a reap cut short still leaves both to drop.
    async fn reap(&mut self) {
        if let Some((child, _)) = self.0.as_mut() {
            terminate_and_reap(child).await;
        }
        self.0 = None;
    }

    /// Reaps the child, then hands back the admission it ran under.
    async fn release(mut self) -> Result<ScmAdmission, ScmError> {
        if let Some((child, _)) = self.0.as_mut() {
            terminate_and_reap(child).await;
        }
        self.0
            .take()
            .map(|(_, admission)| admission)
            .ok_or(ScmError::OperationFailed)
    }

    /// Whether the child, once its output ends, exits successfully before
    /// `deadline`.
    async fn succeeded(
        &mut self,
        deadline: Instant,
        token: &CancellationToken,
    ) -> Result<bool, ScmError> {
        let (child, _) = self.0.as_mut().ok_or(ScmError::OperationFailed)?;
        Ok(within(token, deadline, child.wait()).await?.success())
    }
}

impl Drop for Admitted {
    fn drop(&mut self) {
        let Some((mut child, admission)) = self.0.take() else {
            return;
        };
        // Without a runtime no child can be waited for; `kill_on_drop` still kills it.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                terminate_and_reap(&mut child).await;
                drop(admission);
            });
        }
    }
}

/// A `git cat-file --batch` child that reads one request's objects by their
/// full ids, and only within the request's deadline. It holds the request's
/// admission until its child is reaped, whether by [`CatFile::close`] or on
/// drop, and replaces its child rather than read a large unwanted body.
struct CatFile {
    admitted: Admitted,
    requests: ChildStdin,
    answers: BufReader<ChildStdout>,
    announced: Option<Announced>,
    git_executable: PathBuf,
    git_dir: PathBuf,
    deadline: Instant,
    token: CancellationToken,
    /// What may still be read of bodies nobody wanted, before the child is
    /// replaced instead.
    remaining_skip_bytes: u64,
}

impl CatFile {
    async fn spawn(
        git_executable: &Path,
        git_dir: &Path,
        deadline: Instant,
        token: &CancellationToken,
        admission: ScmAdmission,
    ) -> Result<Self, ScmError> {
        let (child, requests, answers) =
            spawn_object_reader(git_executable, git_dir, token).await?;
        Ok(Self {
            admitted: Admitted(Some((child, admission))),
            requests,
            answers,
            announced: None,
            git_executable: git_executable.to_owned(),
            git_dir: git_dir.to_owned(),
            deadline,
            token: token.clone(),
            remaining_skip_bytes: MAX_SCM_LOG_SCAN_BYTES,
        })
    }

    async fn close(mut self) {
        self.admitted.reap().await;
    }

    /// Reads past the body of the object asked for last, which nobody wanted,
    /// when it is no larger than a commit may be and the skip budget holds
    /// it, and otherwise reaps the child and starts another in its place.
    async fn skip_announced(&mut self) -> Result<(), ScmError> {
        let Some(announced) = self.announced.take() else {
            return Ok(());
        };
        let body = announced.size.saturating_add(1);
        match self.remaining_skip_bytes.checked_sub(body) {
            Some(remaining) if announced.size <= MAX_SCM_COMMIT_BYTES => {
                self.remaining_skip_bytes = remaining;
                within(
                    &self.token,
                    self.deadline,
                    tokio::io::copy(&mut (&mut self.answers).take(body), &mut tokio::io::sink()),
                )
                .await?;
                Ok(())
            }
            _ => self.respawn().await,
        }
    }

    /// Reaps the child and starts another under the same admission, deadline
    /// and token, so only one runs at a time.
    async fn respawn(&mut self) -> Result<(), ScmError> {
        let Some((child, _)) = self.admitted.0.as_mut() else {
            return Err(ScmError::OperationFailed);
        };
        terminate_and_reap(child).await;
        let (replacement, requests, answers) =
            spawn_object_reader(&self.git_executable, &self.git_dir, &self.token).await?;
        *child = replacement;
        self.requests = requests;
        self.answers = answers;
        Ok(())
    }
}

async fn spawn_object_reader(
    git_executable: &Path,
    git_dir: &Path,
    token: &CancellationToken,
) -> Result<(Child, ChildStdin, BufReader<ChildStdout>), ScmError> {
    check_cancelled(token)?;
    let mut child = git_dir_reader(git_executable, git_dir)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|_| ScmError::OperationFailed)?;
    let (Some(requests), Some(answers)) = (child.stdin.take(), child.stdout.take()) else {
        terminate_and_reap(&mut child).await;
        return Err(ScmError::OperationFailed);
    };
    Ok((child, requests, BufReader::new(answers)))
}

/// A `git for-each-ref` child that lists the refs of [`LOG_REF_NAMESPACES`]
/// in `format`.
async fn spawn_ref_lister(
    git_executable: &Path,
    git_dir: &Path,
    format: &str,
    token: &CancellationToken,
) -> Result<(Child, BufReader<ChildStdout>), ScmError> {
    check_cancelled(token)?;
    let mut child = git_dir_reader(git_executable, git_dir)
        .arg("for-each-ref")
        .arg(format)
        .args(LOG_REF_NAMESPACES.map(|(namespace, _)| namespace))
        .stdin(Stdio::null())
        .spawn()
        .map_err(|_| ScmError::OperationFailed)?;
    let Some(listing) = child.stdout.take() else {
        terminate_and_reap(&mut child).await;
        return Err(ScmError::OperationFailed);
    };
    Ok((child, BufReader::new(listing)))
}

/// A git reader of `git_dir` whose output is piped and whose errors are
/// dropped, killed should it outlive its handle.
fn git_dir_reader(git_executable: &Path, git_dir: &Path) -> Command {
    let mut git_dir_option = OsString::from(GIT_DIR_OPTION);
    git_dir_option.push(git_dir);
    let mut command = object_reader_command(git_executable, std::env::vars_os());
    command
        .arg(git_dir_option)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    command
}

impl CommitObjectStore for CatFile {
    async fn object_header(
        &mut self,
        id: &gix::ObjectId,
    ) -> Result<Option<(gix::objs::Kind, u64)>, ScmError> {
        self.skip_announced().await?;
        let mut request = id.to_string().into_bytes();
        request.push(b'\n');
        let Self {
            requests,
            answers,
            deadline,
            token,
            ..
        } = self;
        within(token, *deadline, async {
            requests.write_all(&request).await?;
            requests.flush().await
        })
        .await?;
        let mut line = Vec::new();
        within(
            token,
            *deadline,
            (&mut *answers)
                .take(MAX_CAT_FILE_HEADER_BYTES)
                .read_until(b'\n', &mut line),
        )
        .await?;
        let line = line
            .strip_suffix(b"\n")
            .ok_or(ScmError::RepositoryUnavailable)?;
        let mut fields = line.split(|byte| *byte == b' ');
        if fields
            .next()
            .is_none_or(|named| gix::ObjectId::from_hex(named).ok().as_ref() != Some(id))
        {
            return Err(ScmError::RepositoryUnavailable);
        }
        let header = match (fields.next(), fields.next(), fields.next()) {
            (Some(CAT_FILE_MISSING), None, None) => return Ok(None),
            (Some(kind), Some(size), None) => (
                gix::objs::Kind::from_bytes(kind).map_err(|_| ScmError::RepositoryUnavailable)?,
                std::str::from_utf8(size)
                    .ok()
                    .and_then(|size| size.parse::<u64>().ok())
                    .ok_or(ScmError::RepositoryUnavailable)?,
            ),
            _ => return Err(ScmError::RepositoryUnavailable),
        };
        self.announced = Some(Announced {
            id: id.to_owned(),
            kind: header.0,
            size: header.1,
        });
        Ok(Some(header))
    }

    async fn load_object<'a>(
        &mut self,
        id: &gix::ObjectId,
        buffer: &'a mut Vec<u8>,
    ) -> Result<gix::objs::Data<'a>, ScmError> {
        if self
            .announced
            .as_ref()
            .is_none_or(|announced| announced.id != *id)
        {
            self.object_header(id)
                .await?
                .ok_or(ScmError::RepositoryUnavailable)?;
        }
        let Announced { kind, size, .. } = self
            .announced
            .take()
            .ok_or(ScmError::RepositoryUnavailable)?;
        if size > MAX_SCM_COMMIT_BYTES {
            return Err(ScmError::LimitExceeded);
        }
        buffer.clear();
        let read = within(
            &self.token,
            self.deadline,
            (&mut self.answers)
                .take(size.saturating_add(1))
                .read_to_end(buffer),
        )
        .await?;
        if u64::try_from(read).ok() != Some(size.saturating_add(1)) || buffer.pop() != Some(b'\n') {
            return Err(ScmError::RepositoryUnavailable);
        }
        Ok(gix::objs::Data {
            kind,
            object_hash: id.kind(),
            data: buffer,
        })
    }
}

/// Runs one read or write of an object reader's pipes, unless the request
/// is cancelled or runs out of time first.
async fn within<T>(
    token: &CancellationToken,
    deadline: Instant,
    operation: impl Future<Output = std::io::Result<T>>,
) -> Result<T, ScmError> {
    tokio::select! {
        biased;
        () = token.cancelled() => Err(ScmError::Cancelled),
        result = timeout_at(deadline, operation) => result
            .map_err(|_| ScmError::ReadTimeLimit)?
            .map_err(|_| ScmError::RepositoryUnavailable),
    }
}

/// The id `id` names once every tag on the way is peeled, or `None` when an
/// object on the way is missing or a tag is too large to read.
async fn peel(
    objects: &mut impl CommitObjectStore,
    mut id: gix::ObjectId,
    buffer: &mut Vec<u8>,
) -> Result<Option<gix::ObjectId>, ScmError> {
    loop {
        match objects.object_header(&id).await? {
            None => return Ok(None),
            Some((gix::objs::Kind::Tag, size)) if size <= MAX_SCM_COMMIT_BYTES => {
                let data = objects.load_object(&id, buffer).await?;
                let Ok(gix::objs::ObjectRef::Tag(tag)) = data.decode() else {
                    return Ok(None);
                };
                id = tag.target();
            }
            Some((gix::objs::Kind::Tag, _)) => return Ok(None),
            Some(_) => return Ok(Some(id)),
        }
    }
}

/// One page of the history of `head` and `upstream`. Every page walks the
/// whole history the bounds allow and orders it before slicing, so pages agree
/// on one order; only the page's own commits are decoded in full, and they
/// were charged to the scan budget when the walk read them.
async fn collect_log_page(
    objects: &mut impl CommitObjectStore,
    head: Option<gix::ObjectId>,
    upstream: Option<gix::ObjectId>,
    shallow_commits: &HashSet<gix::ObjectId>,
    offset: usize,
    page_size: usize,
    token: &CancellationToken,
) -> Result<LogPage, ScmError> {
    let walk = walk_log(
        objects,
        head.into_iter().chain(upstream),
        shallow_commits,
        token,
    )
    .await?;
    let nodes = topological(walk.nodes);
    let divergence = head
        .zip(upstream)
        .map(|(head, upstream)| divergence(&nodes, head, upstream));
    let end = offset.saturating_add(page_size).min(nodes.len());
    let mut buffer = Vec::new();
    let mut remaining_scan_bytes = MAX_SCM_LOG_SCAN_BYTES;
    let mut commits = Vec::new();
    for node in nodes.get(offset..end).unwrap_or_default() {
        check_cancelled(token)?;
        match decode_bounded_commit(
            objects,
            node.id,
            &mut buffer,
            true,
            &mut remaining_scan_bytes,
        )
        .await?
        {
            CommitDecode::Commit {
                commit: Some(commit),
                ..
            } => commits.push(commit),
            _ => return Err(ScmError::OperationFailed),
        }
    }
    Ok(LogPage {
        commits,
        has_more: end < nodes.len(),
        complete: walk.complete,
        divergence,
    })
}

/// The commits `tips` reach, newest first, up to [`MAX_SCM_LOG_COMMITS`] and
/// the scan budget. A shallow boundary's parents are never followed.
async fn walk_log(
    objects: &mut impl CommitObjectStore,
    tips: impl IntoIterator<Item = gix::ObjectId>,
    shallow_commits: &HashSet<gix::ObjectId>,
    token: &CancellationToken,
) -> Result<LogWalk, ScmError> {
    let limit = usize::try_from(MAX_SCM_LOG_COMMITS).unwrap_or(usize::MAX);
    let mut buffer = Vec::new();
    let mut remaining_scan_bytes = MAX_SCM_LOG_SCAN_BYTES;
    let mut seen = HashSet::new();
    let mut ready = BinaryHeap::new();
    let mut nodes = Vec::new();
    let mut discovered: Vec<gix::ObjectId> = tips.into_iter().collect();
    loop {
        for id in discovered.drain(..) {
            if !seen.insert(id) {
                continue;
            }
            check_cancelled(token)?;
            let CommitDecode::Commit { parents, time, .. } =
                decode_bounded_commit(objects, id, &mut buffer, false, &mut remaining_scan_bytes)
                    .await?
            else {
                return Ok(LogWalk {
                    nodes,
                    complete: false,
                });
            };
            ready.push((time, Reverse(seen.len()), id, parents));
        }
        if nodes.len() == limit {
            return Ok(LogWalk {
                complete: ready.is_empty(),
                nodes,
            });
        }
        let Some((time, _, id, parents)) = ready.pop() else {
            return Ok(LogWalk {
                nodes,
                complete: true,
            });
        };
        if !shallow_commits.contains(&id) {
            discovered.extend_from_slice(&parents);
        }
        nodes.push(LogNode { id, parents, time });
    }
}

/// Orders `nodes` so every commit comes before its parents, taking the newest
/// commit among those whose children have all been placed. Parents outside
/// the walk impose nothing.
fn topological(nodes: Vec<LogNode>) -> Vec<LogNode> {
    let index = node_index(&nodes);
    let mut children = vec![0_usize; nodes.len()];
    for parent in nodes.iter().flat_map(|node| &node.parents) {
        if let Some(&position) = index.get(parent) {
            children[position] += 1;
        }
    }
    let mut ready: BinaryHeap<(i64, Reverse<usize>)> = children
        .iter()
        .enumerate()
        .filter(|(_, count)| **count == 0)
        .map(|(position, _)| (nodes[position].time, Reverse(position)))
        .collect();
    let mut order = Vec::with_capacity(nodes.len());
    while let Some((_, Reverse(position))) = ready.pop() {
        order.push(position);
        for parent in &nodes[position].parents {
            if let Some(&parent) = index.get(parent) {
                children[parent] -= 1;
                if children[parent] == 0 {
                    ready.push((nodes[parent].time, Reverse(parent)));
                }
            }
        }
    }
    let mut slots: Vec<Option<LogNode>> = nodes.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|position| slots[position].take())
        .collect()
}

/// Counts the commits only `head` reaches and those only `upstream` reaches,
/// and takes the first commit both reach as their merge base. `nodes` come
/// children first, so a commit's reach is whole by the time it is counted.
fn divergence(nodes: &[LogNode], head: gix::ObjectId, upstream: gix::ObjectId) -> Divergence {
    let index = node_index(nodes);
    let mut reach = vec![0_u8; nodes.len()];
    for (tip, side) in [(head, FROM_HEAD), (upstream, FROM_UPSTREAM)] {
        if let Some(&position) = index.get(&tip) {
            reach[position] |= side;
        }
    }
    let mut divergence = Divergence::default();
    for (position, node) in nodes.iter().enumerate() {
        let sides = reach[position];
        match sides {
            FROM_HEAD => divergence.ahead += 1,
            FROM_UPSTREAM => divergence.behind += 1,
            FROM_BOTH => {
                divergence.merge_base.get_or_insert(node.id);
            }
            _ => {}
        }
        for parent in &node.parents {
            if let Some(&parent) = index.get(parent) {
                reach[parent] |= sides;
            }
        }
    }
    divergence
}

fn node_index(nodes: &[LogNode]) -> HashMap<gix::ObjectId, usize> {
    nodes
        .iter()
        .enumerate()
        .map(|(position, node)| (node.id, position))
        .collect()
}

/// A ref a log page may name, and the object it points at once peeled.
#[derive(Debug, PartialEq, Eq)]
struct RefTarget {
    name: String,
    kind: ScmRefKind,
    target: gix::ObjectId,
}

/// The refs one listing names, and whether a bound cut the listing short.
struct ListedRefs {
    targets: Vec<RefTarget>,
    cut_short: bool,
}

/// Every branch, remote branch and tag that points at an object, peeled, and
/// the checked-out branch `current` as `HEAD`'s, listed by a
/// `git for-each-ref` child under `admission`, which comes back once the
/// child is reaped. A remote's symbolic `HEAD` only repeats one of its
/// branches. Only the first [`MAX_LOG_REF_TARGETS`] refs, and names of up to
/// [`MAX_LOG_REF_NAME_BYTES`] in all, in that order, and only until
/// `deadline`.
///
/// Known limits: when git fails the listing, as it does on a ref at a missing
/// object, a second child lists the refs unpeeled, so annotated tags decorate
/// nothing. Git before 2.44 peels a tag only once, so there a tag of a tag
/// decorates nothing.
async fn ref_targets(
    git_executable: &Path,
    git_dir: &Path,
    current: Option<&BStr>,
    object_hash: gix::hash::Kind,
    deadline: Instant,
    token: &CancellationToken,
    mut admission: ScmAdmission,
) -> Result<(Vec<RefTarget>, ScmAdmission), ScmError> {
    for format in [PEELED_REF_FORMAT, UNPEELED_REF_FORMAT] {
        let (child, mut listing) = spawn_ref_lister(git_executable, git_dir, format, token).await?;
        let mut lister = Admitted(Some((child, admission)));
        let listed = read_ref_targets(&mut listing, current, object_hash, deadline, token).await;
        let succeeded = match &listed {
            Ok(listed) if !listed.cut_short => lister.succeeded(deadline, token).await,
            _ => Ok(true),
        };
        admission = lister.release().await?;
        if succeeded? {
            return Ok((listed?.targets, admission));
        }
    }
    Err(ScmError::RepositoryUnavailable)
}

/// The refs a listing in [`PEELED_REF_FORMAT`] or [`UNPEELED_REF_FORMAT`]
/// names, until a bound of [`ref_targets`] cuts it short.
async fn read_ref_targets(
    listing: &mut (impl AsyncBufRead + Unpin),
    current: Option<&BStr>,
    object_hash: gix::hash::Kind,
    deadline: Instant,
    token: &CancellationToken,
) -> Result<ListedRefs, ScmError> {
    let mut targets = Vec::new();
    let mut name_bytes = 0_usize;
    let mut record = Vec::new();
    loop {
        if targets.len() == MAX_LOG_REF_TARGETS {
            return Ok(ListedRefs {
                targets,
                cut_short: true,
            });
        }
        if Instant::now() >= deadline {
            return Err(ScmError::ReadTimeLimit);
        }
        let limit = MAX_REF_FIELDS_BYTES + (MAX_LOG_REF_NAME_BYTES - name_bytes);
        record.clear();
        within(
            token,
            deadline,
            (&mut *listing)
                .take(limit as u64)
                .read_until(b'\n', &mut record),
        )
        .await?;
        let Some(fields) = record.strip_suffix(b"\n") else {
            return Ok(ListedRefs {
                targets,
                cut_short: record.len() == limit,
            });
        };
        let Some(target) = ref_target(fields, current, object_hash)? else {
            continue;
        };
        name_bytes = name_bytes.saturating_add(target.name.len());
        if name_bytes > MAX_LOG_REF_NAME_BYTES {
            return Ok(ListedRefs {
                targets,
                cut_short: true,
            });
        }
        targets.push(target);
    }
}

/// The ref one listed record names, or `None` for a symbolic ref or a tag
/// git peeled only as far as another tag.
fn ref_target(
    record: &[u8],
    current: Option<&BStr>,
    object_hash: gix::hash::Kind,
) -> Result<Option<RefTarget>, ScmError> {
    let mut fields = record.splitn(5, |byte| *byte == 0);
    let (Some(object), Some(peeled), Some(peeled_kind), Some(symbolic), Some(name)) = (
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
    ) else {
        return Err(ScmError::RepositoryUnavailable);
    };
    if !symbolic.is_empty() || peeled_kind == TAG_KIND {
        return Ok(None);
    }
    let (short_name, kind) = LOG_REF_NAMESPACES
        .iter()
        .find_map(|(namespace, kind)| Some((name.strip_prefix(namespace.as_bytes())?, *kind)))
        .ok_or(ScmError::RepositoryUnavailable)?;
    let object = full_object_id(object, object_hash)?;
    let target = if peeled.is_empty() {
        object
    } else {
        full_object_id(peeled, object_hash)?
    };
    let checked_out = current.is_some_and(|current| current == name);
    Ok(Some(RefTarget {
        name: String::from_utf8_lossy(short_name).into_owned(),
        kind: match kind {
            ScmRefKind::Branch if checked_out => ScmRefKind::Head,
            kind => kind,
        },
        target,
    }))
}

/// `hex` as an object id, refused unless it is a full id of `object_hash`.
fn full_object_id(hex: &[u8], object_hash: gix::hash::Kind) -> Result<gix::ObjectId, ScmError> {
    gix::ObjectId::from_hex(hex)
        .ok()
        .filter(|id| id.kind() == object_hash)
        .ok_or(ScmError::RepositoryUnavailable)
}

/// The refs of `targets` naming one of `commits`, by kind and then name.
fn page_refs(targets: Vec<RefTarget>, commits: &[ScmCommit]) -> Result<Vec<ScmRef>, ScmError> {
    let page: HashSet<&str> = commits.iter().map(|commit| commit.id.as_str()).collect();
    let mut refs = Vec::new();
    for RefTarget { name, kind, target } in targets {
        let target = target.to_string();
        if page.contains(target.as_str()) {
            refs.push(scm_ref(name, kind, target)?);
        }
    }
    refs.sort_by(|left, right| {
        (left.kind, left.name.as_str()).cmp(&(right.kind, right.name.as_str()))
    });
    refs.truncate(MAX_SCM_LOG_REFS as usize);
    Ok(refs)
}

fn scm_ref(name: String, kind: ScmRefKind, target: String) -> Result<ScmRef, ScmError> {
    Ok(ScmRef {
        name: ScmText::new(name).map_err(|_| ScmError::LimitExceeded)?,
        kind,
        target: Revision::new(target).map_err(|_| ScmError::OperationFailed)?,
    })
}

/// The short name of the branch the checked-out branch tracks and the object
/// it points at before peeling, which is `None` when the tracking branch is
/// gone. A detached `HEAD`, or a branch whose upstream cannot be worked out,
/// tracks nothing.
fn tracking(
    repository: &gix::Repository,
) -> Result<Option<(String, Option<gix::ObjectId>)>, ScmError> {
    let Some(branch) = repository
        .head_name()
        .map_err(|_| ScmError::RepositoryUnavailable)?
    else {
        return Ok(None);
    };
    let Some(Ok(tracking)) =
        repository.branch_remote_tracking_ref_name(branch.as_ref(), Direction::Fetch)
    else {
        return Ok(None);
    };
    let target = repository
        .try_find_reference(tracking.as_ref())
        .ok()
        .flatten()
        .and_then(|mut reference| reference.follow_to_object().ok())
        .map(gix::Id::detach);
    Ok(Some((tracking.shorten().to_string(), target)))
}

async fn decode_bounded_commit(
    objects: &mut impl CommitObjectStore,
    id: gix::ObjectId,
    buffer: &mut Vec<u8>,
    retain: bool,
    remaining_scan_bytes: &mut u64,
) -> Result<CommitDecode, ScmError> {
    let (kind, size) = objects
        .object_header(&id)
        .await?
        .ok_or(ScmError::RepositoryUnavailable)?;
    if kind != gix::objs::Kind::Commit {
        return Err(ScmError::RepositoryUnavailable);
    }
    if size > MAX_SCM_COMMIT_BYTES {
        return Err(ScmError::LimitExceeded);
    }
    let Some(remaining) = remaining_scan_bytes.checked_sub(size) else {
        return Ok(CommitDecode::ScanLimitReached);
    };
    *remaining_scan_bytes = remaining;
    let size = usize::try_from(size).map_err(|_| ScmError::LimitExceeded)?;
    buffer.clear();
    buffer
        .try_reserve_exact(size)
        .map_err(|_| ScmError::OperationFailed)?;
    let data = objects.load_object(&id, buffer).await?;
    if data.kind != gix::objs::Kind::Commit {
        return Err(ScmError::RepositoryUnavailable);
    }
    if data.data.len() > usize::try_from(MAX_SCM_COMMIT_BYTES).unwrap_or(usize::MAX) {
        return Err(ScmError::LimitExceeded);
    }
    if data.data.len() != size {
        return Err(ScmError::RepositoryUnavailable);
    }
    let decoded = match data.decode().map_err(|_| ScmError::RepositoryUnavailable)? {
        gix::objs::ObjectRef::Commit(commit) => commit,
        _ => return Err(ScmError::RepositoryUnavailable),
    };
    if decoded.parents.len() > MAX_COMMIT_PARENTS {
        return Err(ScmError::LimitExceeded);
    }
    let parents = decoded.parents().collect();
    let time = decoded
        .time()
        .map_err(|_| ScmError::RepositoryUnavailable)?
        .seconds;
    let commit = retain.then(|| commit_dto(id, &decoded)).transpose()?;
    Ok(CommitDecode::Commit {
        commit,
        parents,
        time,
    })
}

async fn status_snapshot(
    git_executable: &Path,
    resource: &WorkspaceRepositoryResource,
    token: &CancellationToken,
) -> Result<StatusSnapshot, ScmError> {
    let output = git_output(
        git_executable,
        resource,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ],
        MAX_STATUS_OUTPUT_BYTES,
        token,
    )
    .await?;
    let mut entries = parse_status(&output)?;
    if entries.len()
        > usize::try_from(workcell_host_contract::MAX_SCM_STATUS_PATHS).unwrap_or(usize::MAX)
    {
        return Err(ScmError::LimitExceeded);
    }
    entries.sort_by(|left, right| left.path.as_str().cmp(right.path.as_str()));
    let mut worktree_digest = Sha256::new();
    worktree_digest.update(serde_json::to_vec(&entries).map_err(|_| ScmError::OperationFailed)?);
    let mut worktree_bytes = 0usize;
    for entry in &entries {
        let resolved = resource
            .resolve_path(&entry.path)
            .await
            .map_err(map_workspace_error)?;
        match fs::symlink_metadata(resolved.path()).await {
            Ok(metadata) if metadata.is_file() => {
                let bytes =
                    read_file_bounded(resolved.path(), MAX_DIFF_SOURCE_BYTES, token).await?;
                worktree_bytes = worktree_bytes.saturating_add(bytes.len());
                if worktree_bytes > MAX_WORKTREE_REVISION_BYTES {
                    return Err(ScmError::LimitExceeded);
                }
                worktree_digest.update(entry.path.as_str().as_bytes());
                worktree_digest.update(bytes.len().to_be_bytes());
                worktree_digest.update(bytes);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                worktree_digest.update(entry.path.as_str().as_bytes());
                worktree_digest.update(b"missing");
            }
            Ok(_) => return Err(ScmError::UnsupportedRepository),
            Err(_) => return Err(ScmError::OperationFailed),
        }
    }
    let head = head_revision(&verify_repository(resource)?)?;
    let index = index_revision(resource, token).await?;
    let worktree = Revision::new(prefixed_digest(worktree_digest.finalize().as_slice()))
        .map_err(|_| ScmError::OperationFailed)?;
    let repository = digest(&(resource.resource_id(), &head, &index, &worktree))?;
    Ok(StatusSnapshot {
        revisions: ScmRepositoryRevisions {
            repository,
            head,
            index,
            worktree,
        },
        entries,
    })
}

async fn repository_revisions(
    git_executable: &Path,
    resource: &WorkspaceRepositoryResource,
    token: &CancellationToken,
) -> Result<ScmRepositoryRevisions, ScmError> {
    Ok(status_snapshot(git_executable, resource, token)
        .await?
        .revisions)
}

fn parse_status(output: &[u8]) -> Result<Vec<ScmStatusEntry>, ScmError> {
    let mut entries = Vec::new();
    for record in output
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        let text = std::str::from_utf8(record).map_err(|_| ScmError::UnsupportedEncoding)?;
        let entry = if let Some(path) = text.strip_prefix("? ") {
            ScmStatusEntry {
                path: scm_path(path)?,
                staged: None,
                unstaged: None,
                untracked: true,
                conflicted: false,
            }
        } else if text.starts_with("1 ") {
            let mut fields = text.splitn(9, ' ');
            if fields.next() != Some("1") {
                return Err(ScmError::OperationFailed);
            }
            let xy = fields.next().ok_or(ScmError::OperationFailed)?;
            for _ in 0..6 {
                fields.next().ok_or(ScmError::OperationFailed)?;
            }
            let path = fields.next().ok_or(ScmError::OperationFailed)?;
            parse_tracked_status(path, xy)?
        } else if text.starts_with("u ") {
            let mut fields = text.splitn(11, ' ');
            if fields.next() != Some("u") {
                return Err(ScmError::OperationFailed);
            }
            let xy = fields.next().ok_or(ScmError::OperationFailed)?;
            for _ in 0..8 {
                fields.next().ok_or(ScmError::OperationFailed)?;
            }
            let path = fields.next().ok_or(ScmError::OperationFailed)?;
            let mut entry = parse_tracked_status(path, xy)?;
            entry.conflicted = true;
            entry.staged = Some(ScmChangeKind::Unmerged);
            entry.unstaged = Some(ScmChangeKind::Unmerged);
            entry
        } else {
            return Err(ScmError::OperationFailed);
        };
        entries.push(entry);
    }
    Ok(entries)
}

fn parse_tracked_status(path: &str, xy: &str) -> Result<ScmStatusEntry, ScmError> {
    let bytes = xy.as_bytes();
    if bytes.len() != 2 {
        return Err(ScmError::OperationFailed);
    }
    let staged = change_kind(bytes[0])?;
    let unstaged = change_kind(bytes[1])?;
    Ok(ScmStatusEntry {
        path: scm_path(path)?,
        staged,
        unstaged,
        untracked: false,
        conflicted: matches!(bytes, [b'U', _] | [_, b'U']),
    })
}

fn change_kind(value: u8) -> Result<Option<ScmChangeKind>, ScmError> {
    Ok(match value {
        b'.' => None,
        b'A' => Some(ScmChangeKind::Added),
        b'M' => Some(ScmChangeKind::Modified),
        b'D' => Some(ScmChangeKind::Deleted),
        b'R' => Some(ScmChangeKind::Renamed),
        b'C' => Some(ScmChangeKind::Copied),
        b'T' => Some(ScmChangeKind::TypeChanged),
        b'U' => Some(ScmChangeKind::Unmerged),
        _ => return Err(ScmError::OperationFailed),
    })
}

struct DiffCollection {
    lines: Vec<ScmDiffLine>,
    truncated: bool,
}

struct ParsedPatch {
    lines: Vec<ScmDiffLine>,
    scanned_lines: usize,
    truncated: bool,
}

async fn collect_diff(
    git_executable: &Path,
    resource: &WorkspaceRepositoryResource,
    target: &ScmDiffTarget,
    requested_path: Option<&WorkspacePath>,
    token: &CancellationToken,
) -> Result<DiffCollection, ScmError> {
    let mut name_arguments = diff_arguments(target);
    name_arguments.extend(["--name-status", "-z", "--no-renames", "--"]);
    if let Some(path) = requested_path {
        name_arguments.push(path.as_str());
    }
    let names = git_output(
        git_executable,
        resource,
        &name_arguments,
        MAX_STATUS_OUTPUT_BYTES,
        token,
    )
    .await?;
    let paths = parse_name_status(&names)?;
    if paths.len()
        > usize::try_from(workcell_host_contract::MAX_SCM_DIFF_FILES).unwrap_or(usize::MAX)
    {
        return Err(ScmError::LimitExceeded);
    }
    let mut lines = Vec::new();
    let mut scanned_bytes = names.len();
    let mut parsed_lines = 0usize;
    let mut truncated = false;
    for (change, path) in paths {
        resource
            .resolve_path(&path)
            .await
            .map_err(map_workspace_error)?;
        let mut arguments = diff_arguments(target);
        arguments.extend([
            "--patch",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--unified=3",
            "--no-renames",
            "--",
            path.as_str(),
        ]);
        lines.push(ScmDiffLine {
            path: path.clone(),
            kind: ScmDiffLineKind::File,
            change: Some(change),
            old_line: None,
            new_line: None,
            text: ScmText::new("").map_err(|_| ScmError::OperationFailed)?,
        });
        let remaining_bytes = (MAX_SCM_DIFF_SCAN_BYTES as usize).saturating_sub(scanned_bytes);
        if remaining_bytes == 0 {
            truncated = true;
            break;
        }
        let patch = match git_output(
            git_executable,
            resource,
            &arguments,
            remaining_bytes.min(MAX_DIFF_SOURCE_BYTES),
            token,
        )
        .await
        {
            Ok(patch) => patch,
            Err(ScmError::LimitExceeded) => {
                truncated = true;
                break;
            }
            Err(error) => return Err(error),
        };
        scanned_bytes = scanned_bytes.saturating_add(patch.len());
        let parsed = parse_patch(
            &path,
            &patch,
            (MAX_SCM_DIFF_PARSED_LINES as usize).saturating_sub(parsed_lines),
        )?;
        parsed_lines = parsed_lines.saturating_add(parsed.scanned_lines);
        lines.extend(parsed.lines);
        if parsed.truncated {
            truncated = true;
            break;
        }
    }
    Ok(DiffCollection { lines, truncated })
}

fn diff_arguments(target: &ScmDiffTarget) -> Vec<&str> {
    let mut arguments = vec!["diff", "--no-ext-diff", "--no-textconv", "--no-color"];
    match target {
        ScmDiffTarget::Staged => arguments.push("--cached"),
        ScmDiffTarget::Unstaged => {}
        ScmDiffTarget::Tree { base, target } => {
            arguments.extend([base.as_str(), target.as_str()]);
        }
    }
    arguments
}

fn parse_name_status(output: &[u8]) -> Result<Vec<(ScmChangeKind, WorkspacePath)>, ScmError> {
    let mut fields = output
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty());
    let mut paths = Vec::new();
    while let Some(status) = fields.next() {
        let path = fields.next().ok_or(ScmError::OperationFailed)?;
        if paths.len() == workcell_host_contract::MAX_SCM_DIFF_FILES as usize {
            return Err(ScmError::LimitExceeded);
        }
        let status = std::str::from_utf8(status).map_err(|_| ScmError::UnsupportedEncoding)?;
        let change = match status {
            "A" => ScmChangeKind::Added,
            "M" => ScmChangeKind::Modified,
            "D" => ScmChangeKind::Deleted,
            "T" => ScmChangeKind::TypeChanged,
            "U" => ScmChangeKind::Unmerged,
            _ => return Err(ScmError::OperationFailed),
        };
        let path = std::str::from_utf8(path).map_err(|_| ScmError::UnsupportedEncoding)?;
        paths.push((change, scm_path(path)?));
    }
    paths.sort_by(|left, right| left.1.as_str().cmp(right.1.as_str()));
    paths.dedup();
    Ok(paths)
}

fn parse_patch(
    path: &WorkspacePath,
    output: &[u8],
    maximum_scanned_lines: usize,
) -> Result<ParsedPatch, ScmError> {
    let text = std::str::from_utf8(output).map_err(|_| ScmError::UnsupportedEncoding)?;
    if text.contains("GIT binary patch")
        || text.lines().any(|line| line.starts_with("Binary files "))
    {
        return Ok(ParsedPatch {
            lines: vec![ScmDiffLine {
                path: path.clone(),
                kind: ScmDiffLineKind::Binary,
                change: None,
                old_line: None,
                new_line: None,
                text: ScmText::new("").map_err(|_| ScmError::OperationFailed)?,
            }],
            scanned_lines: output
                .iter()
                .filter(|byte| **byte == b'\n')
                .count()
                .min(maximum_scanned_lines),
            truncated: output.iter().filter(|byte| **byte == b'\n').count() > maximum_scanned_lines,
        });
    }
    let mut result = Vec::new();
    let mut old_line = 0u32;
    let mut new_line = 0u32;
    let mut in_hunk = false;
    let mut scanned_lines = 0usize;
    for line in text.lines() {
        if scanned_lines == maximum_scanned_lines {
            return Ok(ParsedPatch {
                lines: result,
                scanned_lines,
                truncated: true,
            });
        }
        scanned_lines = scanned_lines.saturating_add(1);
        if line.starts_with("@@ ") {
            (old_line, new_line) = parse_hunk_header(line)?;
            in_hunk = true;
            continue;
        }
        if !in_hunk || line == "\\ No newline at end of file" {
            continue;
        }
        let (kind, old, new, content) = match line.as_bytes().first() {
            Some(b' ') => {
                let record = (
                    ScmDiffLineKind::Context,
                    Some(old_line),
                    Some(new_line),
                    &line[1..],
                );
                old_line = old_line.saturating_add(1);
                new_line = new_line.saturating_add(1);
                record
            }
            Some(b'+') => {
                let record = (ScmDiffLineKind::Addition, None, Some(new_line), &line[1..]);
                new_line = new_line.saturating_add(1);
                record
            }
            Some(b'-') => {
                let record = (ScmDiffLineKind::Deletion, Some(old_line), None, &line[1..]);
                old_line = old_line.saturating_add(1);
                record
            }
            _ => return Err(ScmError::OperationFailed),
        };
        result.push(ScmDiffLine {
            path: path.clone(),
            kind,
            change: None,
            old_line: old,
            new_line: new,
            text: ScmText::new(content).map_err(|_| ScmError::LimitExceeded)?,
        });
    }
    Ok(ParsedPatch {
        lines: result,
        scanned_lines,
        truncated: false,
    })
}

fn parse_hunk_header(line: &str) -> Result<(u32, u32), ScmError> {
    let rest = line.strip_prefix("@@ -").ok_or(ScmError::OperationFailed)?;
    let (old, rest) = rest.split_once(" +").ok_or(ScmError::OperationFailed)?;
    let (new, _) = rest.split_once(" @@").ok_or(ScmError::OperationFailed)?;
    let parse_start = |range: &str| {
        range
            .split(',')
            .next()
            .ok_or(ScmError::OperationFailed)?
            .parse::<u32>()
            .map_err(|_| ScmError::OperationFailed)
    };
    Ok((parse_start(old)?, parse_start(new)?))
}

async fn validate_mutation_paths(
    resource: &WorkspaceRepositoryResource,
    mutation: &ScmMutation,
) -> Result<Vec<WorkspacePath>, ScmError> {
    if mutation.paths().is_empty() || mutation.paths().len() > MAX_SCM_PATHS {
        return Err(ScmError::InvalidRequest);
    }
    let mut seen = HashSet::new();
    let mut paths = Vec::with_capacity(mutation.paths().len());
    for path in mutation.paths() {
        let resolved = resource
            .resolve_path(path)
            .await
            .map_err(map_workspace_error)?;
        let relative = resolved.relative_to_repository().clone();
        if !seen.insert(relative.clone()) {
            return Err(ScmError::InvalidRequest);
        }
        paths.push(relative);
    }
    paths.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    Ok(paths)
}

fn mutation_entries(
    status: &[ScmStatusEntry],
    paths: &[WorkspacePath],
    mutation: &ScmMutation,
) -> Result<Vec<ScmStatusEntry>, ScmError> {
    let mut entries = Vec::with_capacity(paths.len());
    for path in paths {
        let entry = status
            .iter()
            .find(|entry| &entry.path == path)
            .ok_or(ScmError::InvalidRequest)?;
        let allowed = match mutation {
            ScmMutation::Stage { .. } => true,
            ScmMutation::Unstage { .. } => entry.staged.is_some() && !entry.conflicted,
            ScmMutation::Discard { .. } => {
                !entry.untracked && entry.unstaged.is_some() && !entry.conflicted
            }
        };
        if !allowed {
            return Err(ScmError::InvalidRequest);
        }
        entries.push(entry.clone());
    }
    Ok(entries)
}

#[expect(
    clippy::disallowed_methods,
    reason = "callers read only HEAD, refs and config here; objects go through git cat-file"
)]
fn verify_repository(resource: &WorkspaceRepositoryResource) -> Result<gix::Repository, ScmError> {
    verify_repository_with(resource, || {
        workcell_git::open_opts(
            resource.worktree(),
            gix::open::Options::isolated().strict_config(true),
        )
        .map_err(|_| ScmError::RepositoryUnavailable)
    })
}

fn verify_repository_with(
    resource: &WorkspaceRepositoryResource,
    open_repository: impl FnOnce() -> Result<gix::Repository, ScmError>,
) -> Result<gix::Repository, ScmError> {
    let config = repository_config_snapshot(resource.git_dir())?;
    open_repository_after_config_snapshot(resource, &config, open_repository)
}

fn open_repository_after_config_snapshot(
    resource: &WorkspaceRepositoryResource,
    config: &RepositoryConfigSnapshot,
    open_repository: impl FnOnce() -> Result<gix::Repository, ScmError>,
) -> Result<gix::Repository, ScmError> {
    revalidate_repository_config(resource.git_dir(), config)?;
    let repository = open_repository();
    revalidate_repository_config(resource.git_dir(), config)?;
    let repository = repository?;
    let worktree = repository
        .workdir()
        .ok_or(ScmError::UnsupportedRepository)?;
    let canonical_worktree =
        std::fs::canonicalize(worktree).map_err(|_| ScmError::RepositoryUnavailable)?;
    let canonical_git_dir =
        std::fs::canonicalize(repository.path()).map_err(|_| ScmError::RepositoryUnavailable)?;
    if canonical_worktree != resource.worktree() || canonical_git_dir != resource.git_dir() {
        return Err(ScmError::UnsupportedRepository);
    }
    let config = repository.config_snapshot();
    if config
        .raw_values_by("gitoxide", "core", "shallowFile")
        .is_ok()
        || repository
            .shallow_file()
            .map_err(|_| ScmError::UnsupportedRepository)?
            != canonical_git_dir.join(SHALLOW_FILE_NAME)
    {
        return Err(ScmError::UnsupportedRepository);
    }
    for section in ["diff", "filter", "include", "includeIf"] {
        if config
            .sections_by_name(section)
            .is_some_and(|mut sections| sections.next().is_some())
        {
            return Err(ScmError::UnsupportedRepository);
        }
    }
    Ok(repository)
}

fn revalidate_repository_config(
    git_dir: &Path,
    expected: &RepositoryConfigSnapshot,
) -> Result<(), ScmError> {
    let current = repository_config_snapshot(git_dir).map_err(|_| ScmError::StaleRepository)?;
    if &current != expected {
        return Err(ScmError::StaleRepository);
    }
    Ok(())
}

fn repository_config_snapshot(git_dir: &Path) -> Result<RepositoryConfigSnapshot, ScmError> {
    let Some(mut file) = open_repository_config(git_dir)? else {
        return Ok(RepositoryConfigSnapshot::Missing);
    };
    let before = file
        .metadata()
        .map_err(|_| ScmError::RepositoryUnavailable)?;
    if !before.is_file() {
        return Err(ScmError::UnsupportedRepository);
    }
    if before.len() > MAX_SCM_CONFIG_BYTES {
        return Err(ScmError::LimitExceeded);
    }
    let capacity =
        usize::try_from(before.len().saturating_add(1)).map_err(|_| ScmError::LimitExceeded)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(capacity)
        .map_err(|_| ScmError::OperationFailed)?;
    file.by_ref()
        .take(MAX_SCM_CONFIG_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| ScmError::RepositoryUnavailable)?;
    let bytes_len = u64::try_from(bytes.len()).map_err(|_| ScmError::LimitExceeded)?;
    if bytes_len > MAX_SCM_CONFIG_BYTES {
        return Err(ScmError::LimitExceeded);
    }
    let after = file
        .metadata()
        .map_err(|_| ScmError::RepositoryUnavailable)?;
    let before_identity = config_file_identity(&before);
    if !after.is_file()
        || bytes_len != after.len()
        || before_identity != config_file_identity(&after)
    {
        return Err(ScmError::StaleRepository);
    }
    Ok(RepositoryConfigSnapshot::Present {
        identity: before_identity,
        digest: Sha256::digest(&bytes).into(),
    })
}

#[cfg(unix)]
fn open_repository_config(git_dir: &Path) -> Result<Option<File>, ScmError> {
    use rustix::{
        fs::{Mode, OFlags, open, openat},
        io::Errno,
    };

    let directory_flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::NOFOLLOW;
    let mut directory =
        open("/", directory_flags, Mode::empty()).map_err(|_| ScmError::RepositoryUnavailable)?;
    let mut absolute = false;
    for component in git_dir.components() {
        match component {
            Component::RootDir => absolute = true,
            Component::Normal(name) if absolute => {
                directory = openat(&directory, name, directory_flags, Mode::empty())
                    .map_err(|_| ScmError::RepositoryUnavailable)?;
            }
            _ => return Err(ScmError::UnsupportedRepository),
        }
    }
    let file_flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    match openat(&directory, CONFIG_FILE_NAME, file_flags, Mode::empty()) {
        Ok(descriptor) => Ok(Some(File::from(descriptor))),
        Err(Errno::NOENT) => Ok(None),
        Err(Errno::LOOP) => Err(ScmError::UnsupportedRepository),
        Err(_) => Err(ScmError::RepositoryUnavailable),
    }
}

#[cfg(not(unix))]
fn open_repository_config(git_dir: &Path) -> Result<Option<File>, ScmError> {
    let path = git_dir.join(CONFIG_FILE_NAME);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(ScmError::UnsupportedRepository)
        }
        Ok(_) => File::open(path)
            .map(Some)
            .map_err(|_| ScmError::RepositoryUnavailable),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(ScmError::RepositoryUnavailable),
    }
}

#[cfg(unix)]
fn config_file_identity(metadata: &Metadata) -> ConfigFileIdentity {
    use std::os::unix::fs::MetadataExt;

    (
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    )
}

#[cfg(not(unix))]
fn config_file_identity(metadata: &Metadata) -> ConfigFileIdentity {
    (
        metadata.len(),
        metadata.modified().ok(),
        metadata.created().ok(),
    )
}

fn read_shallow_commits(
    object_hash: gix::hash::Kind,
    git_dir: &Path,
    token: &CancellationToken,
) -> Result<HashSet<gix::ObjectId>, ScmError> {
    check_cancelled(token)?;
    let Some(mut file) = open_shallow_file(git_dir)? else {
        return Ok(HashSet::new());
    };
    let metadata = file
        .metadata()
        .map_err(|_| ScmError::RepositoryUnavailable)?;
    if !metadata.is_file() {
        return Err(ScmError::UnsupportedRepository);
    }
    if metadata.len() > u64::try_from(MAX_SCM_SHALLOW_BYTES).unwrap_or(u64::MAX) {
        return Err(ScmError::LimitExceeded);
    }
    let capacity = usize::try_from(metadata.len())
        .map_err(|_| ScmError::LimitExceeded)?
        .saturating_add(1);
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(capacity)
        .map_err(|_| ScmError::OperationFailed)?;
    file.by_ref()
        .take(
            u64::try_from(MAX_SCM_SHALLOW_BYTES)
                .unwrap_or(u64::MAX)
                .saturating_add(1),
        )
        .read_to_end(&mut bytes)
        .map_err(|_| ScmError::RepositoryUnavailable)?;
    check_cancelled(token)?;
    if bytes.len() > MAX_SCM_SHALLOW_BYTES {
        return Err(ScmError::LimitExceeded);
    }
    parse_shallow_commits(object_hash, &bytes)
}

fn parse_shallow_commits(
    object_hash: gix::hash::Kind,
    bytes: &[u8],
) -> Result<HashSet<gix::ObjectId>, ScmError> {
    if bytes.is_empty() {
        return Ok(HashSet::new());
    }
    let content = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    if content.is_empty() {
        return Err(ScmError::RepositoryUnavailable);
    }
    let commit_count = content
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
        .saturating_add(1);
    if commit_count > MAX_SCM_SHALLOW_COMMITS {
        return Err(ScmError::LimitExceeded);
    }
    let mut commits = HashSet::new();
    commits
        .try_reserve(commit_count)
        .map_err(|_| ScmError::OperationFailed)?;
    for line in content.split(|byte| *byte == b'\n') {
        let id = gix::ObjectId::from_hex(line).map_err(|_| ScmError::RepositoryUnavailable)?;
        if id.kind() != object_hash {
            return Err(ScmError::RepositoryUnavailable);
        }
        commits.insert(id);
    }
    Ok(commits)
}

#[cfg(unix)]
fn open_shallow_file(git_dir: &Path) -> Result<Option<File>, ScmError> {
    use rustix::{
        fs::{Mode, OFlags, open, openat},
        io::Errno,
    };

    let path = git_dir.join(SHALLOW_FILE_NAME);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(ScmError::UnsupportedRepository);
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ScmError::RepositoryUnavailable),
    }

    let directory_flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::NOFOLLOW;
    let mut directory =
        open("/", directory_flags, Mode::empty()).map_err(|_| ScmError::RepositoryUnavailable)?;
    let mut absolute = false;
    for component in git_dir.components() {
        match component {
            Component::RootDir => absolute = true,
            Component::Normal(name) if absolute => {
                directory = openat(&directory, name, directory_flags, Mode::empty())
                    .map_err(|_| ScmError::RepositoryUnavailable)?;
            }
            _ => return Err(ScmError::UnsupportedRepository),
        }
    }
    let file_flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    match openat(&directory, SHALLOW_FILE_NAME, file_flags, Mode::empty()) {
        Ok(descriptor) => Ok(Some(File::from(descriptor))),
        Err(Errno::NOENT) => Ok(None),
        Err(_) => Err(ScmError::RepositoryUnavailable),
    }
}

#[cfg(not(unix))]
fn open_shallow_file(git_dir: &Path) -> Result<Option<File>, ScmError> {
    let path = git_dir.join(SHALLOW_FILE_NAME);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(ScmError::UnsupportedRepository)
        }
        Ok(_) => File::open(path)
            .map(Some)
            .map_err(|_| ScmError::RepositoryUnavailable),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(ScmError::RepositoryUnavailable),
    }
}

fn repository_identity(resource: &WorkspaceRepositoryResource) -> Result<Revision, ScmError> {
    digest(&(
        resource.resource_id(),
        resource.relative_path(),
        resource.git_dir().to_string_lossy(),
    ))
}

fn head_object_id(repository: &gix::Repository) -> Result<Option<gix::ObjectId>, ScmError> {
    let head = repository
        .head()
        .map_err(|_| ScmError::RepositoryUnavailable)?;
    Ok(head.id().map(gix::Id::detach))
}

fn head_revision(repository: &gix::Repository) -> Result<Revision, ScmError> {
    revision_from_head(head_object_id(repository)?.as_ref())
}

fn revision_from_head(head: Option<&gix::ObjectId>) -> Result<Revision, ScmError> {
    if let Some(head) = head {
        object_revision(head)
    } else {
        Revision::new("unborn").map_err(|_| ScmError::OperationFailed)
    }
}

fn object_revision(id: &gix::ObjectId) -> Result<Revision, ScmError> {
    Revision::new(id.to_string()).map_err(|_| ScmError::OperationFailed)
}

async fn index_revision(
    resource: &WorkspaceRepositoryResource,
    token: &CancellationToken,
) -> Result<Revision, ScmError> {
    let path = resource.git_dir().join("index");
    match read_file_bounded(&path, MAX_INDEX_BYTES, token).await {
        Ok(bytes) => digest_bytes(&bytes),
        Err(ScmError::OperationFailed) if !fs::try_exists(&path).await.unwrap_or(true) => {
            Revision::new("missing").map_err(|_| ScmError::OperationFailed)
        }
        Err(error) => Err(error),
    }
}

fn commit_dto(
    id: gix::ObjectId,
    decoded: &gix::objs::CommitRef<'_>,
) -> Result<ScmCommit, ScmError> {
    let author = decoded
        .author()
        .map_err(|_| ScmError::RepositoryUnavailable)?;
    let time = decoded
        .time()
        .map_err(|_| ScmError::RepositoryUnavailable)?;
    let message =
        std::str::from_utf8(decoded.message).map_err(|_| ScmError::UnsupportedEncoding)?;
    let summary = message.lines().next().unwrap_or_default();
    let summary = truncate_utf8(summary, MAX_COMMIT_SUMMARY_BYTES);
    let body = message
        .split_once('\n')
        .map(|(_, body)| body.trim())
        .unwrap_or_default();
    let body = truncate_utf8(body, MAX_COMMIT_BODY_BYTES);
    Ok(ScmCommit {
        id: Revision::new(id.to_string()).map_err(|_| ScmError::OperationFailed)?,
        parents: decoded
            .parents()
            .map(|parent| Revision::new(parent.to_string()).map_err(|_| ScmError::OperationFailed))
            .collect::<Result<Vec<_>, _>>()?,
        author_name: ScmText::new(
            std::str::from_utf8(author.name).map_err(|_| ScmError::UnsupportedEncoding)?,
        )
        .map_err(|_| ScmError::LimitExceeded)?,
        author_email: ScmText::new(
            std::str::from_utf8(author.email).map_err(|_| ScmError::UnsupportedEncoding)?,
        )
        .map_err(|_| ScmError::LimitExceeded)?,
        committed_unix_seconds: time.seconds,
        summary: ScmText::new(summary).map_err(|_| ScmError::LimitExceeded)?,
        body: Some(ScmText::new(body).map_err(|_| ScmError::LimitExceeded)?),
    })
}

async fn git_blob(
    git_executable: &Path,
    resource: &WorkspaceRepositoryResource,
    object: &str,
    token: &CancellationToken,
) -> Result<Vec<u8>, ScmError> {
    git_output(
        git_executable,
        resource,
        &["show", "--no-textconv", object],
        MAX_DIFF_SOURCE_BYTES,
        token,
    )
    .await
}

async fn git_available(executable: &Path) -> bool {
    let mut child = match git_command(executable)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return false,
    };
    let Some(stdout) = child.stdout.take() else {
        terminate_and_reap(&mut child).await;
        return false;
    };
    let mut output = Vec::new();
    let mut bounded = stdout.take(
        u64::try_from(MAX_GIT_VERSION_BYTES)
            .unwrap_or(u64::MAX)
            .saturating_add(1),
    );
    if !matches!(
        timeout(GIT_PROBE_TIMEOUT, bounded.read_to_end(&mut output)).await,
        Ok(Ok(_))
    ) || output.len() > MAX_GIT_VERSION_BYTES
    {
        let _ = child.kill().await;
        let _ = child.wait().await;
        return false;
    }
    let status = match timeout(GIT_PROBE_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) => status,
        _ => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return false;
        }
    };
    status.success()
        && std::str::from_utf8(&output).is_ok_and(|version| version.starts_with("git version "))
}

fn git_command(executable: &Path) -> Command {
    let mut command = Command::new(executable);
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_DIFF_OPTS")
        .env_remove("GIT_EXEC_PATH")
        .env_remove("GIT_EXTERNAL_DIFF")
        .env_remove("GIT_EXTERNAL_DIFF_TRUST_EXIT_CODE")
        .env_remove("GIT_PAGER")
        .env_remove("PAGER")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES");
    command
}

/// A git child for object reads that keeps of `environment` everything but
/// the `GIT_*` variables outside [`KEPT_GIT_VARIABLES`], and never prompts or
/// fetches an object a partial clone lacks.
fn object_reader_command(
    executable: &Path,
    environment: impl IntoIterator<Item = (OsString, OsString)>,
) -> Command {
    let mut command = Command::new(executable);
    for (name, _) in environment {
        let bytes = name.as_encoded_bytes();
        let from_git = bytes
            .get(..GIT_VARIABLE_PREFIX.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(GIT_VARIABLE_PREFIX));
        let kept = KEPT_GIT_VARIABLES
            .iter()
            .any(|kept| bytes.eq_ignore_ascii_case(kept.as_bytes()));
        if from_git && !kept {
            command.env_remove(name);
        }
    }
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1");
    command
}

async fn git_output(
    git_executable: &Path,
    resource: &WorkspaceRepositoryResource,
    arguments: &[&str],
    maximum: usize,
    token: &CancellationToken,
) -> Result<Vec<u8>, ScmError> {
    check_cancelled(token)?;
    let mut child = git_command(git_executable)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .arg("-C")
        .arg(resource.worktree())
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| ScmError::OperationFailed)?;
    let Some(stdout) = child.stdout.take() else {
        terminate_and_reap(&mut child).await;
        return Err(ScmError::OperationFailed);
    };
    let mut output = Vec::new();
    let mut bounded_stdout =
        stdout.take(u64::try_from(maximum).unwrap_or(u64::MAX).saturating_add(1));
    let read = bounded_stdout.read_to_end(&mut output);
    tokio::pin!(read);
    let read_result = tokio::select! {
        biased;
        () = token.cancelled() => Err(ScmError::Cancelled),
        result = timeout(GIT_TIMEOUT, &mut read) => {
            result
                .map_err(|_| ScmError::TimedOut)
                .and_then(|result| result.map_err(|_| ScmError::OperationFailed))
        }
    };
    if let Err(error) = read_result {
        terminate_and_reap(&mut child).await;
        return Err(error);
    }
    if output.len() > maximum {
        terminate_and_reap(&mut child).await;
        return Err(ScmError::LimitExceeded);
    }
    let status = tokio::select! {
        biased;
        () = token.cancelled() => Err(ScmError::Cancelled),
        status = timeout(GIT_TIMEOUT, child.wait()) => {
            status
                .map_err(|_| ScmError::TimedOut)
                .and_then(|status| status.map_err(|_| ScmError::OperationFailed))
        }
    };
    let status = match status {
        Ok(status) => status,
        Err(error) => {
            terminate_and_reap(&mut child).await;
            return Err(error);
        }
    };
    if !status.success() {
        return Err(
            if fs::try_exists(resource.git_dir().join("index.lock"))
                .await
                .unwrap_or(true)
            {
                ScmError::Locked
            } else {
                ScmError::OperationFailed
            },
        );
    }
    Ok(output)
}

async fn git_mutation(
    git_executable: &Path,
    resource: &WorkspaceRepositoryResource,
    arguments: &[&str],
    token: &CancellationToken,
) -> Result<(), ScmError> {
    check_cancelled(token)?;
    let mut child = git_command(git_executable)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .arg("-C")
        .arg(resource.worktree())
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| ScmError::OperationFailed)?;
    let status = tokio::select! {
        biased;
        () = token.cancelled() => Err(ScmError::Cancelled),
        status = timeout(GIT_TIMEOUT, child.wait()) => {
            status
                .map_err(|_| ScmError::TimedOut)
                .and_then(|status| status.map_err(|_| ScmError::OperationFailed))
        }
    };
    let status = match status {
        Ok(status) => status,
        Err(error) => {
            terminate_and_reap(&mut child).await;
            return Err(error);
        }
    };
    if !status.success() {
        sleep(Duration::from_millis(1)).await;
        return Err(
            if fs::try_exists(resource.git_dir().join("index.lock"))
                .await
                .unwrap_or(true)
            {
                ScmError::Locked
            } else {
                ScmError::OperationFailed
            },
        );
    }
    Ok(())
}

async fn terminate_and_reap(child: &mut tokio::process::Child) {
    let _ = child.kill().await;
    let _ = child.wait().await;
}

async fn read_file_bounded(
    path: &Path,
    maximum: usize,
    token: &CancellationToken,
) -> Result<Vec<u8>, ScmError> {
    check_cancelled(token)?;
    let file = fs::File::open(path)
        .await
        .map_err(|_| ScmError::OperationFailed)?;
    let mut bounded_file = file.take(u64::try_from(maximum).unwrap_or(u64::MAX).saturating_add(1));
    let mut bytes = Vec::new();
    tokio::select! {
        biased;
        () = token.cancelled() => return Err(ScmError::Cancelled),
        result = bounded_file.read_to_end(&mut bytes) => {
            result.map_err(|_| ScmError::OperationFailed)?;
        }
    }
    if bytes.len() > maximum {
        return Err(ScmError::LimitExceeded);
    }
    Ok(bytes)
}

fn validate_page_size(value: u32, maximum: u32) -> Result<(), ScmError> {
    if value == 0 || value > maximum {
        return Err(ScmError::InvalidRequest);
    }
    Ok(())
}

fn validate_read_limits(
    lines: u32,
    bytes: u32,
    maximum_lines: u32,
    maximum_bytes: u32,
) -> Result<(), ScmError> {
    if lines == 0 || lines > maximum_lines || bytes == 0 || bytes > maximum_bytes {
        return Err(ScmError::InvalidRequest);
    }
    Ok(())
}

fn validate_diff_target(target: &ScmDiffTarget) -> Result<(), ScmError> {
    if let ScmDiffTarget::Tree { base, target } = target {
        validate_object_id(base)?;
        validate_object_id(target)?;
    }
    Ok(())
}

fn validate_object_id(revision: &Revision) -> Result<(), ScmError> {
    let value = revision.as_str();
    if !matches!(value.len(), 40 | 64) || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(ScmError::InvalidRequest);
    }
    Ok(())
}

fn scm_path(path: &str) -> Result<WorkspacePath, ScmError> {
    if path == "." || path.is_empty() {
        return Err(ScmError::OperationFailed);
    }
    WorkspacePath::new(path).map_err(|_| ScmError::OperationFailed)
}

fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split_terminator('\n').collect()
    }
}

fn truncate_utf8(value: &str, maximum: usize) -> &str {
    if value.len() <= maximum {
        return value;
    }
    let mut end = maximum;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

fn check_cancelled(token: &CancellationToken) -> Result<(), ScmError> {
    if token.is_cancelled() {
        Err(ScmError::Cancelled)
    } else {
        Ok(())
    }
}

fn map_workspace_error(error: WorkspaceError) -> ScmError {
    match error {
        WorkspaceError::StaleCwd | WorkspaceError::StaleResource => ScmError::StaleRepository,
        WorkspaceError::RepositoryUnavailable => ScmError::RepositoryUnavailable,
        WorkspaceError::NotRepository => ScmError::NotRepository,
        WorkspaceError::FileTooLarge { .. } => ScmError::LimitExceeded,
        WorkspaceError::UnsupportedRepository => ScmError::UnsupportedRepository,
        WorkspaceError::InvalidRequest
        | WorkspaceError::InvalidCursor
        | WorkspaceError::StaleCursor
        | WorkspaceError::WatchUnavailable { .. }
        | WorkspaceError::RolledBack(_)
        | WorkspaceError::PartialFailure(_)
        | WorkspaceError::Filesystem(_) => ScmError::InvalidRequest,
    }
}

fn digest(value: &impl Serialize) -> Result<Revision, ScmError> {
    let bytes = serde_json::to_vec(value).map_err(|_| ScmError::OperationFailed)?;
    digest_bytes(&bytes)
}

fn digest_bytes(bytes: &[u8]) -> Result<Revision, ScmError> {
    Revision::new(hex_digest(bytes)).map_err(|_| ScmError::OperationFailed)
}

fn hex_digest(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut value = String::from("sha256:");
    for byte in Sha256::digest(bytes) {
        let _ = write!(value, "{byte:02x}");
    }
    value
}

fn prefixed_digest(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut value = String::from("sha256:");
    for byte in bytes {
        let _ = write!(value, "{byte:02x}");
    }
    value
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, fs as std_fs, process::Command as StdCommand};

    use tempfile::TempDir;
    use test_case::test_case;
    use workcell_host_contract::{
        HostBinding, Identifier, ScmDiscoverRequest, ScmLogRequest, ScmStatusRequest,
        WorkspaceRequestBinding,
    };

    use super::*;

    const NOT_REPOSITORY_CODE: &str = "not_repository";
    /// Commit times past the fixture's own initial commit, so the tests order
    /// their commits whatever the clock says.
    const BASE_TIME: i64 = 1_900_000_000;
    const ORIGIN: &str = "origin";
    const UPSTREAM: &str = "origin/main";
    const OBJECT_ID: &str = "1111111111111111111111111111111111111111";
    const OTHER_OBJECT_ID: &str = "2222222222222222222222222222222222222222";
    const SHA256_OBJECT_ID: &str =
        "1111111111111111111111111111111111111111111111111111111111111111";
    const STALL_LIMIT: Duration = Duration::from_millis(50);
    /// Wide enough for every index a test names a tag by, so packed tags sort.
    const SHORT_REF_NAME: usize = 6;
    const MAIN_BRANCH: &str = "main";
    const CURRENT_BRANCH: &str = "refs/heads/main";
    /// Divides what [`MAIN_BRANCH`] leaves of a log's ref name bytes, so
    /// [`LONG_REF_NAMES`] tags fill them exactly.
    const LONG_REF_NAME: usize = 1_023;
    const LONG_REF_NAMES: usize = (MAX_LOG_REF_NAME_BYTES - MAIN_BRANCH.len()) / LONG_REF_NAME;
    /// A tag that sorts after every tag named by a padded index.
    const LAST_TAG: &str = "zz";
    const NESTED_TAG: &str = "nested";
    const FOR_EACH_REF: &str = "for-each-ref";
    const CAT_FILE: &str = "cat-file";

    #[tokio::test]
    async fn discovery_distinguishes_absent_repositories_from_corrupt_or_missing_roots() {
        let parent = tempfile::tempdir().unwrap();
        init_repository(parent.path());
        let root = parent.path().join("workspace");
        std_fs::create_dir(&root).unwrap();
        std_fs::create_dir(root.join("nested")).unwrap();
        let files = FileToolGroup::new(&root, false, None).await.unwrap();
        let cwd = files.workspace_root().await.unwrap();
        let group = ScmGroup::new(files);
        let request = ScmDiscoverRequest {
            version: ContractVersion::V1,
            binding: WorkspaceRequestBinding {
                host: host_binding(cwd.handle.clone()),
                cwd_handle: cwd.handle,
            },
            path: path("nested"),
        };
        let error = group
            .discover(&request, &CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(error, ScmError::NotRepository);
        assert_eq!(error.code(), NOT_REPOSITORY_CODE);
        std_fs::create_dir(root.join(".git")).unwrap();
        assert_eq!(
            group
                .discover(&request, &CancellationToken::new())
                .await
                .unwrap_err(),
            ScmError::RepositoryUnavailable
        );
        std_fs::remove_dir(root.join("nested")).unwrap();
        assert_eq!(
            group
                .discover(&request, &CancellationToken::new())
                .await
                .unwrap_err(),
            ScmError::RepositoryUnavailable
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn inaccessible_repository_discovery_remains_a_failure_not_confirmed_absence() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let denied = root.path().join("denied");
        std_fs::create_dir(&denied).unwrap();
        let files = FileToolGroup::new(root.path(), false, None).await.unwrap();
        let cwd = files.workspace_root().await.unwrap();
        let group = ScmGroup::new(files);
        let request = ScmDiscoverRequest {
            version: ContractVersion::V1,
            binding: WorkspaceRequestBinding {
                host: host_binding(cwd.handle.clone()),
                cwd_handle: cwd.handle,
            },
            path: path("denied"),
        };
        std_fs::set_permissions(&denied, std_fs::Permissions::from_mode(0o0)).unwrap();
        let result = group.discover(&request, &CancellationToken::new()).await;
        std_fs::set_permissions(&denied, std_fs::Permissions::from_mode(0o700)).unwrap();
        if !rustix::process::geteuid().is_root() {
            assert_eq!(result.unwrap_err(), ScmError::RepositoryUnavailable);
        }
    }

    struct Fixture {
        _root: TempDir,
        group: ScmGroup,
        binding: WorkspaceRequestBinding,
        repository: ScmRepository,
    }

    struct ObservedCommitStore {
        objects: CatFile,
        header_reads: Vec<gix::ObjectId>,
        body_loads: Vec<gix::ObjectId>,
    }

    impl ObservedCommitStore {
        async fn new(resource: &WorkspaceRepositoryResource) -> Self {
            Self {
                objects: cat_file(resource).await,
                header_reads: Vec::new(),
                body_loads: Vec::new(),
            }
        }
    }

    impl CommitObjectStore for ObservedCommitStore {
        async fn object_header(
            &mut self,
            id: &gix::ObjectId,
        ) -> Result<Option<(gix::objs::Kind, u64)>, ScmError> {
            self.header_reads.push(id.to_owned());
            self.objects.object_header(id).await
        }

        async fn load_object<'a>(
            &mut self,
            id: &gix::ObjectId,
            buffer: &'a mut Vec<u8>,
        ) -> Result<gix::objs::Data<'a>, ScmError> {
            self.body_loads.push(id.to_owned());
            self.objects.load_object(id, buffer).await
        }
    }

    async fn cat_file(resource: &WorkspaceRepositoryResource) -> CatFile {
        object_reader(
            Path::new("git"),
            resource.git_dir(),
            GIT_TIMEOUT,
            &CancellationToken::new(),
        )
        .await
    }

    /// An object reader admitted as a request would be, reading for `limit`.
    async fn object_reader(
        git: &Path,
        git_dir: &Path,
        limit: Duration,
        token: &CancellationToken,
    ) -> CatFile {
        let admission = ScmAdmission {
            _permit: acquire(token).await.unwrap(),
            _observation: None,
        };
        CatFile::spawn(git, git_dir, Instant::now() + limit, token, admission)
            .await
            .unwrap()
    }

    #[cfg(unix)]
    fn reader_pid(objects: &CatFile) -> rustix::process::Pid {
        let (child, _) = objects.admitted.0.as_ref().unwrap();
        rustix::process::Pid::from_raw(i32::try_from(child.id().unwrap()).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn status_log_diffs_sides_and_prepared_mutations_are_structured() {
        let fixture = fixture(true).await;
        let root = fixture._root.path();
        std_fs::create_dir(root.join("nested")).unwrap();
        let alias = fixture
            .group
            .discover(
                &ScmDiscoverRequest {
                    version: ContractVersion::V1,
                    binding: fixture.binding.clone(),
                    path: path("nested/.."),
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap()
            .repository;
        assert_ne!(alias.handle, fixture.repository.handle);
        assert_eq!(alias.resource_id, fixture.repository.resource_id);
        let first_commit = git_text(root, &["rev-parse", "HEAD"]);
        std_fs::write(root.join("tracked.txt"), "one\ntwo committed\nthree\n").unwrap();
        git(root, &["add", "--", "tracked.txt"]);
        git(root, &["commit", "-m", "second"]);
        let second_commit = git_text(root, &["rev-parse", "HEAD"]);
        std_fs::write(root.join("tracked.txt"), "one\ntwo changed\nthree\n").unwrap();
        std_fs::write(root.join("untracked.txt"), "new\n").unwrap();

        let first = fixture
            .group
            .status(
                &status_request(&fixture, 1, None),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(first.entries.len(), 1);
        assert!(first.next_cursor.is_some());
        let second = fixture
            .group
            .status(
                &status_request(&fixture, 1, first.next_cursor),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(second.entries.len(), 1);
        assert!(second.entries.iter().any(|entry| entry.untracked));

        let log = fixture
            .group
            .log(
                &ScmLogRequest {
                    version: ContractVersion::V1,
                    binding: fixture.binding.clone(),
                    repository_handle: fixture.repository.handle.clone(),
                    page_size: 1,
                    cursor: None,
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(log.commits[0].summary.as_str(), "second");
        let older = fixture
            .group
            .log(
                &ScmLogRequest {
                    version: ContractVersion::V1,
                    binding: fixture.binding.clone(),
                    repository_handle: fixture.repository.handle.clone(),
                    page_size: 1,
                    cursor: log.next_cursor,
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(older.commits[0].summary.as_str(), "initial");

        let diff = fixture
            .group
            .diff(
                &ScmDiffRequest {
                    version: ContractVersion::V1,
                    binding: fixture.binding.clone(),
                    repository_handle: fixture.repository.handle.clone(),
                    target: ScmDiffTarget::Unstaged,
                    path: Some(path("tracked.txt")),
                    max_lines: 100,
                    max_bytes: 32_768,
                    cursor: None,
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(diff.lines.iter().any(|line| {
            line.kind == ScmDiffLineKind::Addition && line.text.as_str() == "two changed"
        }));
        let first_diff_page = fixture
            .group
            .diff(
                &ScmDiffRequest {
                    version: ContractVersion::V1,
                    binding: fixture.binding.clone(),
                    repository_handle: fixture.repository.handle.clone(),
                    target: ScmDiffTarget::Unstaged,
                    path: Some(path("tracked.txt")),
                    max_lines: 1,
                    max_bytes: 32_768,
                    cursor: None,
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(first_diff_page.truncated);
        assert_eq!(first_diff_page.lines[0].kind, ScmDiffLineKind::File);
        let continued_diff = fixture
            .group
            .diff(
                &ScmDiffRequest {
                    version: ContractVersion::V1,
                    binding: fixture.binding.clone(),
                    repository_handle: fixture.repository.handle.clone(),
                    target: ScmDiffTarget::Unstaged,
                    path: Some(path("tracked.txt")),
                    max_lines: 1,
                    max_bytes: 32_768,
                    cursor: first_diff_page.next_cursor,
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(continued_diff.lines.len(), 1);
        let tree_diff = fixture
            .group
            .diff(
                &ScmDiffRequest {
                    version: ContractVersion::V1,
                    binding: fixture.binding.clone(),
                    repository_handle: fixture.repository.handle.clone(),
                    target: ScmDiffTarget::Tree {
                        base: Revision::new(first_commit).unwrap(),
                        target: Revision::new(second_commit).unwrap(),
                    },
                    path: Some(path("tracked.txt")),
                    max_lines: 100,
                    max_bytes: 32_768,
                    cursor: None,
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(tree_diff.lines.iter().any(|line| {
            line.kind == ScmDiffLineKind::Addition && line.text.as_str() == "two committed"
        }));

        let head = fixture
            .group
            .read_side(
                &side_request(&fixture, ScmSide::Head),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            head.resource_id,
            workcell_mcp_files::root_relative_resource_id(
                workcell_mcp_files::RootResourceKind::Path,
                "tracked.txt",
            )
            .unwrap()
        );
        let worktree = fixture
            .group
            .read_side(
                &side_request(&fixture, ScmSide::Worktree),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(head.content.as_str(), "one\ntwo committed\nthree");
        assert_eq!(worktree.content.as_str(), "one\ntwo changed\nthree");
        let mut side_page_request = side_request(&fixture, ScmSide::Worktree);
        side_page_request.max_lines = 1;
        let side_page = fixture
            .group
            .read_side(&side_page_request, &CancellationToken::new())
            .await
            .unwrap();
        assert!(side_page.truncated);
        side_page_request.start_line = side_page.next_start_line.unwrap();
        let side_continuation = fixture
            .group
            .read_side(&side_page_request, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(side_continuation.content.as_str(), "two changed");

        let staged = fixture
            .group
            .prepare_mutation(
                &fixture.repository.handle,
                &fixture.binding,
                ScmMutation::Stage {
                    paths: vec![path("tracked.txt"), path("untracked.txt")],
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(ScmGroup::preview(&staged).entries.len(), 2);
        assert!(
            staged.retained_bytes()
                >= serde_json::to_vec(ScmGroup::preview(&staged))
                    .unwrap()
                    .len()
        );
        fixture
            .group
            .execute_mutation(staged, &CancellationToken::new())
            .await
            .unwrap();
        let staged_status = current_status(&fixture).await;
        assert!(
            staged_status
                .entries
                .iter()
                .all(|entry| entry.staged.is_some())
        );

        let unstaged = fixture
            .group
            .prepare_mutation(
                &fixture.repository.handle,
                &fixture.binding,
                ScmMutation::Unstage {
                    paths: vec![path("tracked.txt"), path("untracked.txt")],
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        fixture
            .group
            .execute_mutation(unstaged, &CancellationToken::new())
            .await
            .unwrap();

        let discard = fixture
            .group
            .prepare_mutation(
                &fixture.repository.handle,
                &fixture.binding,
                ScmMutation::Discard {
                    paths: vec![path("tracked.txt")],
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        fixture
            .group
            .execute_mutation(discard, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            std_fs::read_to_string(root.join("tracked.txt")).unwrap(),
            "one\ntwo committed\nthree\n"
        );
        assert!(root.join("untracked.txt").exists());
        assert_eq!(
            fixture
                .group
                .prepare_mutation(
                    &fixture.repository.handle,
                    &fixture.binding,
                    ScmMutation::Discard {
                        paths: vec![path("untracked.txt")],
                    },
                    &CancellationToken::new(),
                )
                .await
                .unwrap_err(),
            ScmError::InvalidRequest
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn mixed_scm_requests_share_the_process_wide_concurrency_bound() {
        let _serial = concurrency_test_lock().lock().await;
        let mut fixture = fixture(true).await;
        std_fs::write(fixture._root.path().join("tracked.txt"), "changed\n").unwrap();
        let observer = AdmissionObserver::new(MAX_CONCURRENT_SCM_OPERATIONS);
        fixture.group.admission_observer = Some(observer.clone());
        let mut tasks = tokio::task::JoinSet::new();
        for index in 0..MAX_CONCURRENT_SCM_OPERATIONS * 10 {
            let group = fixture.group.clone();
            let status = status_request(&fixture, MAX_SCM_STATUS_ENTRIES, None);
            let log = log_request(&fixture, MAX_SCM_LOG_ENTRIES);
            let diff = ScmDiffRequest {
                version: ContractVersion::V1,
                binding: fixture.binding.clone(),
                repository_handle: fixture.repository.handle.clone(),
                target: ScmDiffTarget::Unstaged,
                path: Some(path("tracked.txt")),
                max_lines: MAX_SCM_DIFF_LINES,
                max_bytes: MAX_SCM_DIFF_BYTES,
                cursor: None,
            };
            let side = side_request(&fixture, ScmSide::Head);
            let repository_handle = fixture.repository.handle.clone();
            let binding = fixture.binding.clone();
            tasks.spawn(async move {
                match index % 5 {
                    0 => group
                        .status(&status, &CancellationToken::new())
                        .await
                        .map(|_| ()),
                    1 => group.log(&log, &CancellationToken::new()).await.map(|_| ()),
                    2 => group
                        .diff(&diff, &CancellationToken::new())
                        .await
                        .map(|_| ()),
                    3 => group
                        .read_side(&side, &CancellationToken::new())
                        .await
                        .map(|_| ()),
                    _ => group
                        .prepare_mutation(
                            &repository_handle,
                            &binding,
                            ScmMutation::Stage {
                                paths: vec![path("tracked.txt")],
                            },
                            &CancellationToken::new(),
                        )
                        .await
                        .map(|_| ()),
                }
            });
        }
        while let Some(result) = tasks.join_next().await {
            result.unwrap().unwrap();
        }
        assert_eq!(
            observer.maximum.load(std::sync::atomic::Ordering::SeqCst),
            MAX_CONCURRENT_SCM_OPERATIONS
        );
        assert_eq!(observer.active.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn cancellation_while_queued_for_scm_admission_is_honored() {
        let _serial = concurrency_test_lock().lock().await;
        let fixture = fixture(false).await;
        let mut permits = Vec::new();
        for _ in 0..MAX_CONCURRENT_SCM_OPERATIONS {
            permits.push(concurrency().clone().acquire_owned().await.unwrap());
        }
        let group = fixture.group.clone();
        let request = status_request(&fixture, MAX_SCM_STATUS_ENTRIES, None);
        let token = CancellationToken::new();
        let task_token = token.clone();
        let task = tokio::spawn(async move { group.status(&request, &task_token).await });
        tokio::task::yield_now().await;
        token.cancel();
        assert_eq!(task.await.unwrap().unwrap_err(), ScmError::Cancelled);
        drop(permits);
    }

    #[tokio::test]
    async fn cursors_are_request_bound_and_become_stale_after_repository_changes() {
        let fixture = fixture(true).await;
        let mut wrong_generation = status_request(&fixture, 1, None);
        wrong_generation.binding.host.workspace_generation =
            Identifier::new("other-generation").unwrap();
        assert_eq!(
            fixture
                .group
                .status(&wrong_generation, &CancellationToken::new())
                .await
                .unwrap_err(),
            ScmError::StaleRepository
        );
        std_fs::write(fixture._root.path().join("a.txt"), "a").unwrap();
        std_fs::write(fixture._root.path().join("b.txt"), "b").unwrap();
        let first = fixture
            .group
            .status(
                &status_request(&fixture, 1, None),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        let cursor = first.next_cursor.unwrap();
        let mut log_request = ScmLogRequest {
            version: ContractVersion::V1,
            binding: fixture.binding.clone(),
            repository_handle: fixture.repository.handle.clone(),
            page_size: 1,
            cursor: Some(cursor.clone()),
        };
        assert_eq!(
            fixture
                .group
                .log(&log_request, &CancellationToken::new())
                .await
                .unwrap_err(),
            ScmError::InvalidCursor
        );
        log_request.cursor = None;
        std_fs::write(fixture._root.path().join("c.txt"), "c").unwrap();
        assert_eq!(
            fixture
                .group
                .status(
                    &status_request(&fixture, 1, Some(cursor)),
                    &CancellationToken::new(),
                )
                .await
                .unwrap_err(),
            ScmError::StaleCursor
        );
        assert_eq!(
            fixture
                .group
                .status(
                    &status_request(&fixture, 1, Some(Cursor::new("forged").unwrap()),),
                    &CancellationToken::new(),
                )
                .await
                .unwrap_err(),
            ScmError::InvalidCursor
        );
    }

    #[tokio::test]
    async fn prepared_mutations_reject_stale_repositories_locks_and_cancellation() {
        let fixture = fixture(true).await;
        std_fs::write(fixture._root.path().join("tracked.txt"), "changed").unwrap();
        let prepared = fixture
            .group
            .prepare_mutation(
                &fixture.repository.handle,
                &fixture.binding,
                ScmMutation::Stage {
                    paths: vec![path("tracked.txt")],
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        std_fs::write(fixture._root.path().join("tracked.txt"), "changed again").unwrap();
        assert_eq!(
            fixture
                .group
                .execute_mutation(prepared, &CancellationToken::new())
                .await
                .unwrap_err(),
            ScmError::StalePreparedOperation
        );

        let prepared = fixture
            .group
            .prepare_mutation(
                &fixture.repository.handle,
                &fixture.binding,
                ScmMutation::Stage {
                    paths: vec![path("tracked.txt")],
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        std_fs::write(fixture._root.path().join(".git/index.lock"), "locked").unwrap();
        assert_eq!(
            fixture
                .group
                .execute_mutation(prepared, &CancellationToken::new())
                .await
                .unwrap_err(),
            ScmError::Locked
        );
        std_fs::remove_file(fixture._root.path().join(".git/index.lock")).unwrap();

        let token = CancellationToken::new();
        token.cancel();
        assert_eq!(
            fixture
                .group
                .status(&status_request(&fixture, 10, None), &token)
                .await
                .unwrap_err(),
            ScmError::Cancelled
        );
    }

    #[tokio::test]
    async fn discovery_rejects_escape_linked_gitdirs_and_read_only_mutations() {
        let outside = tempfile::tempdir().unwrap();
        init_repository(outside.path());
        let root = tempfile::tempdir().unwrap();
        std_fs::write(
            root.path().join(".git"),
            format!("gitdir: {}", outside.path().join(".git").display()),
        )
        .unwrap();
        let files = FileToolGroup::new(root.path(), false, None).await.unwrap();
        let cwd = files.workspace_root().await.unwrap();
        assert_eq!(
            files
                .workspace_discover_repository(&cwd.handle, &path("."))
                .await
                .unwrap_err()
                .code(),
            "unsupported_repository"
        );

        let submodule_root = tempfile::tempdir().unwrap();
        init_repository(submodule_root.path());
        std_fs::write(
            submodule_root.path().join(".gitmodules"),
            "[submodule \"nested\"]\npath = nested\nurl = ../nested\n",
        )
        .unwrap();
        let files = FileToolGroup::new(submodule_root.path(), false, None)
            .await
            .unwrap();
        let cwd = files.workspace_root().await.unwrap();
        assert_eq!(
            files
                .workspace_discover_repository(&cwd.handle, &path("."))
                .await
                .unwrap_err()
                .code(),
            "unsupported_repository"
        );

        let filter_root = tempfile::tempdir().unwrap();
        init_repository(filter_root.path());
        git(
            filter_root.path(),
            &["config", "filter.external.clean", "printf forbidden"],
        );
        let files = FileToolGroup::new(filter_root.path(), false, None)
            .await
            .unwrap();
        let cwd = files.workspace_root().await.unwrap();
        let group = ScmGroup::new(files);
        assert_eq!(
            group
                .discover(
                    &ScmDiscoverRequest {
                        version: ContractVersion::V1,
                        binding: WorkspaceRequestBinding {
                            host: host_binding(cwd.handle.clone()),
                            cwd_handle: cwd.handle,
                        },
                        path: path("."),
                    },
                    &CancellationToken::new(),
                )
                .await
                .unwrap_err(),
            ScmError::UnsupportedRepository
        );

        let plain = tempfile::tempdir().unwrap();
        let files = FileToolGroup::new(plain.path(), false, None).await.unwrap();
        let cwd = files.workspace_root().await.unwrap();
        assert!(
            files
                .workspace_discover_repository(&cwd.handle, &path("../outside"))
                .await
                .is_err()
        );

        let fixture = fixture(false).await;
        std_fs::write(fixture._root.path().join("tracked.txt"), "changed").unwrap();
        assert_eq!(
            fixture
                .group
                .prepare_mutation(
                    &fixture.repository.handle,
                    &fixture.binding,
                    ScmMutation::Stage {
                        paths: vec![path("tracked.txt")],
                    },
                    &CancellationToken::new(),
                )
                .await
                .unwrap_err(),
            ScmError::InvalidRequest
        );
    }

    #[tokio::test]
    #[expect(
        clippy::disallowed_methods,
        reason = "the open a raced config reaches, as verify_repository opens"
    )]
    async fn oversized_and_raced_configs_do_not_enter_the_gix_open_path() {
        let root = tempfile::tempdir().unwrap();
        init_repository(root.path());
        let files = FileToolGroup::new(root.path(), false, None).await.unwrap();
        let cwd = files.workspace_root().await.unwrap();
        let resource = files
            .workspace_discover_repository(&cwd.handle, &path("."))
            .await
            .unwrap();
        let config_path = resource.git_dir().join(CONFIG_FILE_NAME);
        let original = std_fs::read(&config_path).unwrap();
        let mut at_limit = original.clone();
        at_limit.push(b'#');
        at_limit.resize(usize::try_from(MAX_SCM_CONFIG_BYTES).unwrap(), b'x');
        std_fs::write(&config_path, at_limit).unwrap();
        assert!(verify_repository(&resource).is_ok());

        let oversized = vec![b'x'; usize::try_from(MAX_SCM_CONFIG_BYTES).unwrap() + 1];
        std_fs::write(&config_path, &oversized).unwrap();
        let open_called = RefCell::new(false);
        assert_eq!(
            verify_repository_with(&resource, || {
                *open_called.borrow_mut() = true;
                Err(ScmError::OperationFailed)
            })
            .unwrap_err(),
            ScmError::LimitExceeded
        );
        assert!(!*open_called.borrow());

        std_fs::write(&config_path, &original).unwrap();
        let snapshot = repository_config_snapshot(resource.git_dir()).unwrap();
        std_fs::write(&config_path, oversized).unwrap();
        assert_eq!(
            open_repository_after_config_snapshot(&resource, &snapshot, || {
                *open_called.borrow_mut() = true;
                Err(ScmError::OperationFailed)
            })
            .unwrap_err(),
            ScmError::StaleRepository
        );
        assert!(!*open_called.borrow());

        std_fs::write(&config_path, &original).unwrap();
        let snapshot = repository_config_snapshot(resource.git_dir()).unwrap();
        let mut changed = original.clone();
        changed.extend_from_slice(b"# changed\n");
        assert_eq!(
            open_repository_after_config_snapshot(&resource, &snapshot, || {
                let repository = gix::open_opts(
                    resource.worktree(),
                    gix::open::Options::isolated().strict_config(true),
                )
                .map_err(|_| ScmError::RepositoryUnavailable);
                std_fs::write(&config_path, changed).unwrap();
                repository
            })
            .unwrap_err(),
            ScmError::StaleRepository
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let outside = tempfile::tempdir().unwrap();
            let outside_config = outside.path().join(CONFIG_FILE_NAME);
            std_fs::write(&outside_config, &original).unwrap();
            std_fs::remove_file(&config_path).unwrap();
            symlink(outside_config, &config_path).unwrap();
            assert_eq!(
                verify_repository_with(&resource, || {
                    *open_called.borrow_mut() = true;
                    Err(ScmError::OperationFailed)
                })
                .unwrap_err(),
                ScmError::UnsupportedRepository
            );
            assert!(!*open_called.borrow());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn repository_diff_helpers_are_rejected_without_running_the_sentinel() {
        use std::os::unix::fs::PermissionsExt;

        let fixture = fixture(true).await;
        let sentinel = fixture._root.path().join("helper-ran");
        let helper = fixture._root.path().join("diff-helper");
        std_fs::write(
            &helper,
            format!("#!/bin/sh\ntouch '{}'\n", sentinel.display()),
        )
        .unwrap();
        let mut permissions = std_fs::metadata(&helper).unwrap().permissions();
        permissions.set_mode(0o700);
        std_fs::set_permissions(&helper, permissions).unwrap();
        git(
            fixture._root.path(),
            &["config", "diff.external", helper.to_str().unwrap()],
        );
        std_fs::write(fixture._root.path().join("tracked.txt"), "changed\n").unwrap();

        let error = fixture
            .group
            .diff(
                &ScmDiffRequest {
                    version: ContractVersion::V1,
                    binding: fixture.binding.clone(),
                    repository_handle: fixture.repository.handle.clone(),
                    target: ScmDiffTarget::Unstaged,
                    path: None,
                    max_lines: 100,
                    max_bytes: 32_768,
                    cursor: None,
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();

        assert_eq!(error, ScmError::UnsupportedRepository);
        assert!(!sentinel.exists());
    }

    #[tokio::test]
    async fn status_represents_unmerged_conflicts_without_flattening_them() {
        let fixture = fixture(true).await;
        let root = fixture._root.path();
        git(root, &["checkout", "-b", "other"]);
        std_fs::write(root.join("tracked.txt"), "other\n").unwrap();
        git(root, &["add", "--", "tracked.txt"]);
        git(root, &["commit", "-m", "other"]);
        git(root, &["checkout", "main"]);
        std_fs::write(root.join("tracked.txt"), "main\n").unwrap();
        git(root, &["add", "--", "tracked.txt"]);
        git(root, &["commit", "-m", "main"]);
        let status = StdCommand::new("git")
            .arg("-C")
            .arg(root)
            .args(["merge", "other"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(!status.success());
        let status = current_status(&fixture).await;
        let conflict = status
            .entries
            .iter()
            .find(|entry| entry.path.as_str() == "tracked.txt")
            .unwrap();
        assert!(conflict.conflicted);
        assert_eq!(conflict.staged, Some(ScmChangeKind::Unmerged));
        assert_eq!(conflict.unstaged, Some(ScmChangeKind::Unmerged));
    }

    #[tokio::test]
    async fn diff_caps_aggregate_scanned_bytes_before_materializing_every_file() {
        let fixture = fixture(true).await;
        let root = fixture._root.path();
        for index in 0..4 {
            let name = format!("large-{index}.txt");
            std_fs::write(root.join(&name), "before\n").unwrap();
            git(root, &["add", "--", &name]);
        }
        git(root, &["commit", "-m", "large-base"]);
        let line = "x".repeat(4_096);
        let content = format!("{line}\n").repeat(1_280);
        for index in 0..4 {
            std_fs::write(root.join(format!("large-{index}.txt")), &content).unwrap();
        }
        let resource = lock(&fixture.group.state)
            .repositories
            .get(&fixture.repository.handle)
            .unwrap()
            .resource
            .clone();

        let collected = collect_diff(
            fixture.group.git_executable.as_ref(),
            &resource,
            &ScmDiffTarget::Unstaged,
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(collected.truncated);
        let retained_text_bytes = collected
            .lines
            .iter()
            .map(|line| line.text.as_str().len())
            .sum::<usize>();
        assert!(retained_text_bytes <= MAX_SCM_DIFF_SCAN_BYTES as usize);
    }

    #[tokio::test]
    async fn diff_caps_aggregate_parsed_lines_before_allocating_the_complete_patch() {
        let fixture = fixture(true).await;
        let root = fixture._root.path();
        std_fs::write(root.join("tracked.txt"), "changed\n".repeat(25_000)).unwrap();
        let resource = lock(&fixture.group.state)
            .repositories
            .get(&fixture.repository.handle)
            .unwrap()
            .resource
            .clone();

        let collected = collect_diff(
            fixture.group.git_executable.as_ref(),
            &resource,
            &ScmDiffTarget::Unstaged,
            Some(&path("tracked.txt")),
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(collected.truncated);
        assert!(collected.lines.len() <= MAX_SCM_DIFF_PARSED_LINES as usize + 1);
    }

    #[tokio::test]
    #[expect(
        clippy::disallowed_methods,
        reason = "the sizes the budget counts, read beside the cat-file reads under test"
    )]
    async fn individually_valid_commits_stop_at_the_aggregate_budget_before_body_load() {
        let fixture = fixture(true).await;
        let root = fixture._root.path();
        commit_large_history(root);
        let binding = fixture
            .group
            .repository(&fixture.repository.handle, &fixture.binding)
            .await
            .unwrap();
        let repository = verify_repository(&binding.resource).unwrap();
        let head = head_object_id(&repository).unwrap().unwrap();
        let mut objects = ObservedCommitStore::new(&binding.resource).await;

        let collected = collect_log_page(
            &mut objects,
            Some(head),
            None,
            &HashSet::new(),
            0,
            MAX_SCM_LOG_ENTRIES as usize,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        objects.objects.close().await;

        assert!(!collected.complete);
        let body_load_count = {
            let header_reads = &objects.header_reads;
            let body_loads = &objects.body_loads;
            let walked = body_loads.len() / 2;
            let (walk, page) = body_loads.split_at(walked);
            assert_eq!(walk, page);
            assert_eq!(collected.commits.len(), walked);
            assert_eq!(header_reads.len(), body_loads.len() + 1);
            assert_eq!(&header_reads[..walked], walk);
            let scanned_bytes = walk
                .iter()
                .map(|id| repository.find_header(*id).unwrap().size())
                .sum::<u64>();
            let blocked_bytes = repository.find_header(header_reads[walked]).unwrap().size();
            assert!(
                header_reads
                    .iter()
                    .all(|id| repository.find_header(*id).unwrap().size() <= MAX_SCM_COMMIT_BYTES)
            );
            assert!(scanned_bytes <= MAX_SCM_LOG_SCAN_BYTES);
            assert!(scanned_bytes.saturating_add(blocked_bytes) > MAX_SCM_LOG_SCAN_BYTES);
            walked
        };

        let response = fixture
            .group
            .log(
                &ScmLogRequest {
                    version: ContractVersion::V1,
                    binding: fixture.binding.clone(),
                    repository_handle: fixture.repository.handle.clone(),
                    page_size: MAX_SCM_LOG_ENTRIES,
                    cursor: None,
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(response.commits.len(), body_load_count);
        assert!(response.truncated);
        assert!(response.next_cursor.is_none());
    }

    #[tokio::test]
    async fn deep_log_pages_charge_skipped_commits_and_withhold_an_unusable_cursor() {
        let fixture = fixture(true).await;
        commit_large_history(fixture._root.path());
        let binding = fixture
            .group
            .repository(&fixture.repository.handle, &fixture.binding)
            .await
            .unwrap();
        let repository = verify_repository(&binding.resource).unwrap();
        let head = head_object_id(&repository).unwrap().unwrap();
        let fitting_commits = collect_log_page(
            &mut cat_file(&binding.resource).await,
            Some(head),
            None,
            &HashSet::new(),
            0,
            MAX_SCM_LOG_ENTRIES as usize,
            &CancellationToken::new(),
        )
        .await
        .unwrap()
        .commits
        .len();
        let page_size = fitting_commits / 2 + 1;

        let first = fixture
            .group
            .log(
                &ScmLogRequest {
                    version: ContractVersion::V1,
                    binding: fixture.binding.clone(),
                    repository_handle: fixture.repository.handle.clone(),
                    page_size: u32::try_from(page_size).unwrap(),
                    cursor: None,
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(first.commits.len(), page_size);
        assert!(first.truncated);
        assert!(first.next_cursor.is_some());

        let deep = fixture
            .group
            .log(
                &ScmLogRequest {
                    version: ContractVersion::V1,
                    binding: fixture.binding.clone(),
                    repository_handle: fixture.repository.handle.clone(),
                    page_size: u32::try_from(page_size).unwrap(),
                    cursor: first.next_cursor,
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(deep.commits.len(), fitting_commits - page_size);
        assert!(deep.commits.len() < page_size);
        assert!(deep.truncated);
        assert!(deep.next_cursor.is_none());
    }

    #[tokio::test]
    async fn deep_log_pages_return_only_the_current_page_and_lookahead() {
        let fixture = fixture(true).await;
        let root = fixture._root.path();
        for index in 0..32 {
            git(
                root,
                &[
                    "commit",
                    "--allow-empty",
                    "-m",
                    &format!("commit-{index:02}"),
                ],
            );
        }
        let mut cursor = None;
        for _ in 0..30 {
            let page = fixture
                .group
                .log(
                    &ScmLogRequest {
                        version: ContractVersion::V1,
                        binding: fixture.binding.clone(),
                        repository_handle: fixture.repository.handle.clone(),
                        page_size: 1,
                        cursor,
                    },
                    &CancellationToken::new(),
                )
                .await
                .unwrap();
            assert_eq!(page.commits.len(), 1);
            assert!(page.truncated);
            cursor = page.next_cursor;
        }
        let deep = fixture
            .group
            .log(
                &ScmLogRequest {
                    version: ContractVersion::V1,
                    binding: fixture.binding.clone(),
                    repository_handle: fixture.repository.handle.clone(),
                    page_size: 2,
                    cursor,
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(deep.commits.len(), 2);
        assert!(deep.commits[0].summary.as_str().starts_with("commit-"));
    }

    #[tokio::test]
    async fn log_stops_at_boundaries_from_the_fixed_shallow_file() {
        let fixture = fixture(true).await;
        let root = fixture._root.path();
        git(root, &["commit", "--allow-empty", "-m", "second"]);
        let boundary = git_text(root, &["rev-parse", "HEAD"]);
        git(root, &["commit", "--allow-empty", "-m", "third"]);
        std_fs::write(root.join(".git/shallow"), format!("{boundary}\n")).unwrap();

        let log = fixture
            .group
            .log(&log_request(&fixture, 10), &CancellationToken::new())
            .await
            .unwrap();

        assert_eq!(log.commits.len(), 2);
        assert_eq!(log.commits[0].summary.as_str(), "third");
        assert_eq!(log.commits[1].id.as_str(), boundary);
        assert!(!log.truncated);
    }

    #[tokio::test]
    async fn a_commit_body_is_the_trimmed_message_past_its_subject_and_is_empty_rather_than_absent()
    {
        let fixture = fixture(true).await;
        git(
            fixture._root.path(),
            &[
                "commit",
                "--allow-empty",
                "-m",
                "subject line",
                "-m",
                "first body line\nsecond body line",
            ],
        );

        let log = fixture
            .group
            .log(&log_request(&fixture, 10), &CancellationToken::new())
            .await
            .unwrap();

        assert_eq!(log.commits[0].summary.as_str(), "subject line");
        assert_eq!(
            log.commits[0].body.as_ref().unwrap().as_str(),
            "first body line\nsecond body line"
        );
        assert_eq!(log.commits[1].summary.as_str(), "initial");
        assert_eq!(log.commits[1].body.as_ref().unwrap().as_str(), "");
    }

    #[tokio::test]
    async fn log_rejects_oversized_and_malformed_shallow_files() {
        let fixture = fixture(true).await;
        let shallow = fixture._root.path().join(".git/shallow");
        std_fs::write(&shallow, vec![b'x'; MAX_SCM_SHALLOW_BYTES + 1]).unwrap();
        assert_eq!(
            fixture
                .group
                .log(&log_request(&fixture, 1), &CancellationToken::new())
                .await
                .unwrap_err(),
            ScmError::LimitExceeded
        );

        let head = git_text(fixture._root.path(), &["rev-parse", "HEAD"]);
        std_fs::write(
            &shallow,
            format!("{head}\n").repeat(MAX_SCM_SHALLOW_COMMITS + 1),
        )
        .unwrap();
        assert_eq!(
            fixture
                .group
                .log(&log_request(&fixture, 1), &CancellationToken::new())
                .await
                .unwrap_err(),
            ScmError::LimitExceeded
        );

        std_fs::write(&shallow, b"not-an-object-id\n").unwrap();
        assert_eq!(
            fixture
                .group
                .log(&log_request(&fixture, 1), &CancellationToken::new())
                .await
                .unwrap_err(),
            ScmError::RepositoryUnavailable
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shallow_reader_rejects_symlinks_and_special_files() {
        use std::{os::unix::fs::symlink, os::unix::net::UnixListener};

        let fixture = fixture(true).await;
        let binding = fixture
            .group
            .repository(&fixture.repository.handle, &fixture.binding)
            .await
            .unwrap();
        let repository = verify_repository(&binding.resource).unwrap();
        let shallow = binding.resource.git_dir().join(SHALLOW_FILE_NAME);
        let outside = tempfile::tempdir().unwrap();
        let outside_shallow = outside.path().join(SHALLOW_FILE_NAME);
        std_fs::write(
            &outside_shallow,
            format!("{}\n", head_revision(&repository).unwrap().as_str()),
        )
        .unwrap();
        symlink(&outside_shallow, &shallow).unwrap();
        assert_eq!(
            read_shallow_commits(
                repository.object_hash(),
                binding.resource.git_dir(),
                &CancellationToken::new()
            )
            .unwrap_err(),
            ScmError::UnsupportedRepository
        );

        std_fs::remove_file(&shallow).unwrap();
        let _listener = UnixListener::bind(&shallow).unwrap();
        assert_eq!(
            read_shallow_commits(
                repository.object_hash(),
                binding.resource.git_dir(),
                &CancellationToken::new()
            )
            .unwrap_err(),
            ScmError::UnsupportedRepository
        );
    }

    #[tokio::test]
    async fn discovery_rejects_out_of_root_shallow_path_overrides() {
        let outside = tempfile::tempdir().unwrap();
        let outside_shallow = outside.path().join(SHALLOW_FILE_NAME);
        std_fs::write(
            &outside_shallow,
            "0000000000000000000000000000000000000000\n",
        )
        .unwrap();
        let root = tempfile::tempdir().unwrap();
        init_repository(root.path());
        std_fs::write(root.path().join("tracked.txt"), "tracked\n").unwrap();
        git(root.path(), &["add", "--", "tracked.txt"]);
        git(root.path(), &["commit", "-m", "initial"]);
        git(
            root.path(),
            &[
                "config",
                "gitoxide.core.shallowFile",
                outside_shallow.to_str().unwrap(),
            ],
        );
        let files = FileToolGroup::new(root.path(), false, None).await.unwrap();
        let cwd = files.workspace_root().await.unwrap();
        let group = ScmGroup::new(files);

        assert_eq!(
            group
                .discover(
                    &ScmDiscoverRequest {
                        version: ContractVersion::V1,
                        binding: WorkspaceRequestBinding {
                            host: host_binding(cwd.handle.clone()),
                            cwd_handle: cwd.handle,
                        },
                        path: path("."),
                    },
                    &CancellationToken::new(),
                )
                .await
                .unwrap_err(),
            ScmError::UnsupportedRepository
        );
    }

    #[tokio::test]
    async fn an_oversized_head_is_rejected_before_the_body_loader_is_called() {
        let fixture = fixture(true).await;
        let root = fixture._root.path();
        commit_oversized_message(root);

        let binding = fixture
            .group
            .repository(&fixture.repository.handle, &fixture.binding)
            .await
            .unwrap();
        let repository = verify_repository(&binding.resource).unwrap();
        let head = head_object_id(&repository).unwrap().unwrap();
        let mut objects = ObservedCommitStore::new(&binding.resource).await;
        assert_eq!(
            collect_log_page(
                &mut objects,
                Some(head),
                None,
                &HashSet::new(),
                0,
                1,
                &CancellationToken::new(),
            )
            .await
            .unwrap_err(),
            ScmError::LimitExceeded
        );
        objects.objects.close().await;
        assert_eq!(objects.header_reads.as_slice(), &[head]);
        assert!(objects.body_loads.is_empty());

        assert_eq!(
            fixture
                .group
                .log(
                    &ScmLogRequest {
                        version: ContractVersion::V1,
                        binding: fixture.binding.clone(),
                        repository_handle: fixture.repository.handle.clone(),
                        page_size: 1,
                        cursor: None,
                    },
                    &CancellationToken::new(),
                )
                .await
                .unwrap_err(),
            ScmError::LimitExceeded
        );
    }

    #[tokio::test]
    async fn an_oversized_ancestor_is_rejected_before_the_body_loader_is_called() {
        let fixture = fixture(true).await;
        let root = fixture._root.path();
        commit_oversized_message(root);
        let oversized = git_text(root, &["rev-parse", "HEAD"]);
        git(root, &["commit", "--allow-empty", "-m", "child"]);

        let binding = fixture
            .group
            .repository(&fixture.repository.handle, &fixture.binding)
            .await
            .unwrap();
        let repository = verify_repository(&binding.resource).unwrap();
        let head = head_object_id(&repository).unwrap().unwrap();
        let mut objects = ObservedCommitStore::new(&binding.resource).await;
        assert_eq!(
            collect_log_page(
                &mut objects,
                Some(head),
                None,
                &HashSet::new(),
                0,
                2,
                &CancellationToken::new(),
            )
            .await
            .unwrap_err(),
            ScmError::LimitExceeded
        );
        objects.objects.close().await;
        assert_eq!(
            objects
                .header_reads
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            vec![head.to_string(), oversized]
        );
        assert_eq!(objects.body_loads.as_slice(), &[head]);

        assert_eq!(
            fixture
                .group
                .log(
                    &ScmLogRequest {
                        version: ContractVersion::V1,
                        binding: fixture.binding.clone(),
                        repository_handle: fixture.repository.handle.clone(),
                        page_size: 2,
                        cursor: None,
                    },
                    &CancellationToken::new(),
                )
                .await
                .unwrap_err(),
            ScmError::LimitExceeded
        );
    }

    #[cfg(unix)]
    fn fake_git(directory: &Path, script: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let path = directory.join("git");
        std_fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std_fs::set_permissions(&path, std_fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test_case(STALL_LIMIT, false, ScmError::ReadTimeLimit ; "past its time limit")]
    #[test_case(GIT_TIMEOUT, true, ScmError::Cancelled ; "cancelled")]
    #[tokio::test]
    async fn a_stalled_object_reader_is_refused_and_reaped(
        limit: Duration,
        cancel: bool,
        expected: ScmError,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let git = fake_git(directory.path(), "exec sleep 600");
        let token = CancellationToken::new();
        let mut objects = object_reader(&git, directory.path(), limit, &token).await;
        let pid = reader_pid(&objects);
        if cancel {
            token.cancel();
        }

        assert_eq!(
            objects
                .object_header(&gix::ObjectId::from_hex(OBJECT_ID.as_bytes()).unwrap())
                .await
                .unwrap_err(),
            expected
        );
        objects.close().await;
        assert!(rustix::process::test_kill_process(pid).is_err());
    }

    /// A git that adds its process id and subcommand to `spawned`, then runs
    /// as git does.
    #[cfg(unix)]
    fn spawn_logging_git(directory: &Path, spawned: &Path) -> PathBuf {
        fake_git(
            directory,
            &format!("echo \"$$ $2\" >> '{}'\nexec git \"$@\"", spawned.display()),
        )
    }

    /// The process id and subcommand of every child [`spawn_logging_git`]
    /// started, in the order it started them.
    #[cfg(unix)]
    fn spawned_children(spawned: &Path) -> Vec<(rustix::process::Pid, String)> {
        std_fs::read_to_string(spawned)
            .unwrap()
            .lines()
            .map(|line| {
                let (pid, subcommand) = line.split_once(' ').unwrap();
                (
                    rustix::process::Pid::from_raw(pid.parse().unwrap()).unwrap(),
                    subcommand.to_owned(),
                )
            })
            .collect()
    }

    #[cfg(unix)]
    fn subcommands(spawned: &Path) -> Vec<String> {
        spawned_children(spawned)
            .into_iter()
            .map(|(_, subcommand)| subcommand)
            .collect()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_log_reaps_its_git_readers() {
        let _serial = concurrency_test_lock().lock().await;
        let fixture = fixture(true).await;
        let scripts = tempfile::tempdir().unwrap();
        let spawned = scripts.path().join("spawned");
        let group = ScmGroup {
            git_executable: Arc::new(spawn_logging_git(scripts.path(), &spawned)),
            ..fixture.group.clone()
        };

        group
            .log(&log_request(&fixture, 10), &CancellationToken::new())
            .await
            .unwrap();

        let children = spawned_children(&spawned);
        assert!(!children.is_empty());
        for (pid, _) in children {
            assert!(rustix::process::test_kill_process(pid).is_err());
        }
        assert!(
            concurrency()
                .try_acquire_many(u32::try_from(MAX_CONCURRENT_SCM_OPERATIONS).unwrap())
                .is_ok()
        );
    }

    #[cfg(unix)]
    fn pids(text: &str) -> Vec<rustix::process::Pid> {
        text.lines()
            .map(|pid| rustix::process::Pid::from_raw(pid.parse().unwrap()).unwrap())
            .collect()
    }

    /// A log aborted while a git child of `subcommand` has written `written`
    /// and stalls keeps its admission until that child is reaped.
    #[cfg(unix)]
    #[test_case(FOR_EACH_REF, true ; "mid listing")]
    #[test_case(CAT_FILE, false ; "reading objects")]
    #[tokio::test]
    async fn an_aborted_log_holds_its_admission_until_its_git_reader_is_reaped(
        subcommand: &str,
        written: bool,
    ) {
        let _serial = concurrency_test_lock().lock().await;
        let fixture = fixture(true).await;
        let scripts = tempfile::tempdir().unwrap();
        let started = scripts.path().join("started");
        assert!(
            StdCommand::new("mkfifo")
                .arg(&started)
                .status()
                .unwrap()
                .success()
        );
        let output = if written {
            format!("printf '{OBJECT_ID}\\000\\000\\000\\000{CURRENT_BRANCH}\\n'")
        } else {
            String::new()
        };
        let git = fake_git(
            scripts.path(),
            &format!(
                "if [ \"$2\" = {subcommand} ]; then\n{output}\necho $$ > '{}'\nexec sleep 600\nfi\nexec git \"$@\"",
                started.display()
            ),
        );
        let group = ScmGroup {
            git_executable: Arc::new(git),
            ..fixture.group.clone()
        };
        let request = log_request(&fixture, 10);
        let log = tokio::spawn(async move { group.log(&request, &CancellationToken::new()).await });
        let reader = pids(&tokio::fs::read_to_string(&started).await.unwrap());

        log.abort();
        assert!(log.await.unwrap_err().is_cancelled());
        let _every_admission = concurrency()
            .acquire_many(u32::try_from(MAX_CONCURRENT_SCM_OPERATIONS).unwrap())
            .await
            .unwrap();

        assert!(rustix::process::test_kill_process(reader[0]).is_err());
    }

    /// Git peels every tag as it lists the refs, so a log reads no tagged
    /// object itself, however large, and runs one child of each kind.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_log_peels_its_tags_without_reading_what_they_tag() {
        let fixture = fixture(true).await;
        let root = fixture._root.path();
        std_fs::write(
            root.join(".git/large"),
            vec![b'x'; usize::try_from(MAX_SCM_COMMIT_BYTES).unwrap() + 1],
        )
        .unwrap();
        let blob = git_text(root, &["hash-object", "-w", ".git/large"]);
        git(root, &["tag", "-a", "a-large-blob", &blob, "-m", "a blob"]);
        git(root, &["tag", "b-head"]);
        let scripts = tempfile::tempdir().unwrap();
        let spawned = scripts.path().join("spawned");
        let group = ScmGroup {
            git_executable: Arc::new(spawn_logging_git(scripts.path(), &spawned)),
            ..fixture.group.clone()
        };

        let log = group
            .log(&log_request(&fixture, 10), &CancellationToken::new())
            .await
            .unwrap();

        let refs: Vec<_> = log
            .refs
            .iter()
            .map(|reference| (reference.kind, reference.name.as_str()))
            .collect();
        assert_eq!(
            refs,
            [(ScmRefKind::Head, MAIN_BRANCH), (ScmRefKind::Tag, "b-head")]
        );
        assert_eq!(subcommands(&spawned), [FOR_EACH_REF, CAT_FILE]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_object_reader_is_replaced_once_bodies_nobody_wanted_spend_its_skip_budget() {
        let fixture = fixture(true).await;
        let root = fixture._root.path();
        let head =
            gix::ObjectId::from_hex(git_text(root, &["rev-parse", "HEAD"]).as_bytes()).unwrap();
        let mut objects = object_reader(
            Path::new("git"),
            &root.join(".git"),
            GIT_TIMEOUT,
            &CancellationToken::new(),
        )
        .await;
        let first = reader_pid(&objects);
        let (_, size) = objects.object_header(&head).await.unwrap().unwrap();
        // One byte short of two bodies, each with the newline that ends it.
        objects.remaining_skip_bytes = 2 * (size + 1) - 1;

        objects.object_header(&head).await.unwrap();
        assert_eq!(reader_pid(&objects), first);
        objects.object_header(&head).await.unwrap();
        let second = reader_pid(&objects);
        assert_ne!(second, first);
        assert!(rustix::process::test_kill_process(first).is_err());
        objects.close().await;
        assert!(rustix::process::test_kill_process(second).is_err());
    }

    /// A listing in [`PEELED_REF_FORMAT`] of the branch [`MAIN_BRANCH`] and
    /// then `tags` tags, each at [`OBJECT_ID`] and named by its index padded
    /// to `name_length`.
    fn listing(tags: usize, name_length: usize) -> Vec<u8> {
        let mut listing = format!("{OBJECT_ID}\0\0\0\0{CURRENT_BRANCH}\n");
        for index in 0..tags {
            listing.push_str(&format!(
                "{OBJECT_ID}\0\0\0\0refs/tags/{index:0>name_length$}\n"
            ));
        }
        listing.into_bytes()
    }

    async fn read_listing(
        listing: &[u8],
        deadline: Instant,
        token: &CancellationToken,
    ) -> Result<ListedRefs, ScmError> {
        read_ref_targets(
            &mut &*listing,
            Some(BStr::new(CURRENT_BRANCH)),
            gix::hash::Kind::Sha1,
            deadline,
            token,
        )
        .await
    }

    #[test_case(1, SHORT_REF_NAME, 2, false ; "fewer than fit")]
    #[test_case(MAX_LOG_REF_TARGETS - 1, SHORT_REF_NAME, MAX_LOG_REF_TARGETS, true ; "as many as fit")]
    #[test_case(MAX_LOG_REF_TARGETS, SHORT_REF_NAME, MAX_LOG_REF_TARGETS, true ; "too many")]
    #[test_case(LONG_REF_NAMES, LONG_REF_NAME, LONG_REF_NAMES + 1, false ; "names that fill the bytes")]
    #[test_case(LONG_REF_NAMES + 1, LONG_REF_NAME, LONG_REF_NAMES + 1, true ; "names past the bytes")]
    #[tokio::test]
    async fn a_log_reads_its_refs_within_their_bounds(
        tags: usize,
        name_length: usize,
        listed: usize,
        cut_short: bool,
    ) {
        let read = read_listing(
            &listing(tags, name_length),
            Instant::now() + GIT_TIMEOUT,
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        assert_eq!(read.targets[0].name, MAIN_BRANCH);
        assert_eq!(read.targets.len(), listed);
        assert_eq!(read.cut_short, cut_short);
    }

    #[test_case(true, Instant::now() + GIT_TIMEOUT, ScmError::Cancelled ; "cancelled")]
    #[test_case(false, Instant::now(), ScmError::ReadTimeLimit ; "past its deadline")]
    #[tokio::test]
    async fn a_log_stops_reading_its_refs_when(
        cancelled: bool,
        deadline: Instant,
        expected: ScmError,
    ) {
        let token = CancellationToken::new();
        if cancelled {
            token.cancel();
        }

        let refused = read_listing(&listing(1, SHORT_REF_NAME), deadline, &token).await;

        assert_eq!(refused.err(), Some(expected));
    }

    #[test_case("{id}\0\0\0\0refs/heads/main", Ok(Some((ScmRefKind::Head, "main", OBJECT_ID))) ; "the checked out branch")]
    #[test_case("{id}\0\0\0\0refs/heads/side", Ok(Some((ScmRefKind::Branch, "side", OBJECT_ID))) ; "another branch")]
    #[test_case("{id}\0\0\0\0refs/remotes/origin/main", Ok(Some((ScmRefKind::Remote, UPSTREAM, OBJECT_ID))) ; "a remote branch")]
    #[test_case("{id}\0{other}\0commit\0\0refs/tags/v1", Ok(Some((ScmRefKind::Tag, "v1", OTHER_OBJECT_ID))) ; "an annotated tag")]
    #[test_case("{id}\0\0\0s\0refs/remotes/origin/HEAD", Ok(None) ; "a symbolic ref")]
    #[test_case("{id}\0{other}\0tag\0\0refs/tags/nested", Ok(None) ; "a tag peeled only as far as a tag")]
    #[test_case("{id}\0\0\0\0refs/notes/commits", Err(ScmError::RepositoryUnavailable) ; "a namespace not listed")]
    #[test_case("{id}\0\0\0refs/heads/main", Err(ScmError::RepositoryUnavailable) ; "a field short")]
    #[test_case("111\0\0\0\0refs/heads/main", Err(ScmError::RepositoryUnavailable) ; "a shortened id")]
    #[test_case("{sha256}\0\0\0\0refs/heads/main", Err(ScmError::RepositoryUnavailable) ; "an id of another hash")]
    #[test_case("{id}\0{other}1\0commit\0\0refs/tags/v1", Err(ScmError::RepositoryUnavailable) ; "a peeled id that is no id")]
    fn a_listed_ref_is_read_as_git_writes_it(
        record: &str,
        expected: Result<Option<(ScmRefKind, &str, &str)>, ScmError>,
    ) {
        let record = record
            .replace("{id}", OBJECT_ID)
            .replace("{other}", OTHER_OBJECT_ID)
            .replace("{sha256}", SHA256_OBJECT_ID);

        let target = ref_target(
            record.as_bytes(),
            Some(BStr::new(CURRENT_BRANCH)),
            gix::hash::Kind::Sha1,
        );

        let expected = expected.map(|target| {
            target.map(|(kind, name, id)| RefTarget {
                name: name.to_owned(),
                kind,
                target: gix::ObjectId::from_hex(id.as_bytes()).unwrap(),
            })
        });
        assert_eq!(target, expected);
    }

    #[test]
    fn a_listed_name_past_utf8_reads_as_git_shows_it() {
        let mut record = format!("{OBJECT_ID}\0\0\0\0refs/heads/a").into_bytes();
        record.push(0xff);

        let target = ref_target(&record, None, gix::hash::Kind::Sha1)
            .unwrap()
            .unwrap();

        assert_eq!(target.name, "a\u{fffd}");
    }

    /// A name whose bytes as listed fit what the listing keeps can still
    /// pass it once shown, each byte that is no UTF-8 then taking three.
    #[tokio::test]
    async fn a_name_past_the_bytes_once_shown_cuts_the_listing_short() {
        let mut listing = listing(LONG_REF_NAMES - 1, LONG_REF_NAME);
        listing.extend_from_slice(format!("{OBJECT_ID}\0\0\0\0refs/tags/").as_bytes());
        listing.extend_from_slice(&[0xff; LONG_REF_NAME]);
        listing.push(b'\n');

        let read = read_listing(
            &listing,
            Instant::now() + GIT_TIMEOUT,
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        assert_eq!(read.targets.len(), LONG_REF_NAMES);
        assert!(read.cut_short);
    }

    #[test]
    fn object_readers_keep_global_config_and_drop_other_git_variables() {
        let environment = [
            ("GIT_DIR", "/elsewhere"),
            ("git_object_directory", "/elsewhere"),
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_GLOBAL", "/home/user/.gitconfig"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("git_config_global", "/home/user/.gitconfig"),
            ("GITHUB_TOKEN", "token"),
            ("HOME", "/home/user"),
            ("XDG_CONFIG_HOME", "/home/user/.config"),
        ]
        .map(|(name, value)| (OsString::from(name), OsString::from(value)));

        let command = object_reader_command(Path::new("git"), environment);

        let changes: HashMap<_, _> = command
            .as_std()
            .get_envs()
            .map(|(name, value)| (name.to_owned(), value.map(ToOwned::to_owned)))
            .collect();
        let expected: HashMap<_, _> = [
            ("GIT_DIR", None),
            ("git_object_directory", None),
            ("GIT_CONFIG_COUNT", None),
            ("GIT_TERMINAL_PROMPT", Some("0")),
            ("GIT_NO_LAZY_FETCH", Some("1")),
        ]
        .into_iter()
        .map(|(name, value)| (OsString::from(name), value.map(OsString::from)))
        .collect();
        assert_eq!(changes, expected);
    }

    #[cfg(unix)]
    #[test_case("{id} commit 5\nhello\n", Ok(Some(b"hello".as_slice())) ; "a whole object")]
    #[test_case("{id} missing\n", Ok(None) ; "a missing object")]
    #[test_case("", Err(ScmError::RepositoryUnavailable) ; "no answer")]
    #[test_case("{id} commit 5", Err(ScmError::RepositoryUnavailable) ; "an unended header")]
    #[test_case("{other} commit 5\nhello\n", Err(ScmError::RepositoryUnavailable) ; "another object")]
    #[test_case("{id} widget 5\nhello\n", Err(ScmError::RepositoryUnavailable) ; "an unknown kind")]
    #[test_case("{id} commit five\nhello\n", Err(ScmError::RepositoryUnavailable) ; "a size in words")]
    #[test_case("{id} commit 5 more\nhello\n", Err(ScmError::RepositoryUnavailable) ; "an extra field")]
    #[test_case("{id} commit {padded}5\nhello\n", Err(ScmError::RepositoryUnavailable) ; "an overlong header")]
    #[test_case("{id} commit 5\nhel", Err(ScmError::RepositoryUnavailable) ; "a short body")]
    #[test_case("{id} commit 5\nhe\n", Err(ScmError::RepositoryUnavailable) ; "a short body ending a line")]
    #[test_case("{id} commit 5\nhello!", Err(ScmError::RepositoryUnavailable) ; "an unended body")]
    #[test_case("{id} commit {oversized}\n", Err(ScmError::LimitExceeded) ; "an oversized body")]
    #[tokio::test]
    async fn object_reader_answers_are_read_within_their_bounds(
        answer: &str,
        expected: Result<Option<&[u8]>, ScmError>,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let answer = answer
            .replace("{id}", OBJECT_ID)
            .replace("{other}", OTHER_OBJECT_ID)
            .replace("{padded}", &"0".repeat(MAX_CAT_FILE_HEADER_BYTES as usize))
            .replace("{oversized}", &(MAX_SCM_COMMIT_BYTES + 1).to_string());
        std_fs::write(directory.path().join("answer"), answer).unwrap();
        let git = fake_git(
            directory.path(),
            "read request\ncat \"$(dirname \"$0\")/answer\"",
        );
        let mut objects = object_reader(
            &git,
            directory.path(),
            GIT_TIMEOUT,
            &CancellationToken::new(),
        )
        .await;
        let id = gix::ObjectId::from_hex(OBJECT_ID.as_bytes()).unwrap();
        let mut buffer = Vec::new();

        let read = match objects.object_header(&id).await {
            Ok(Some(_)) => objects
                .load_object(&id, &mut buffer)
                .await
                .map(|data| Some(data.data.to_vec())),
            header => header.map(|_| None),
        };
        objects.close().await;

        assert_eq!(read, expected.map(|body| body.map(<[u8]>::to_vec)));
    }

    #[tokio::test]
    async fn log_puts_children_before_parents_and_the_newer_first_against_the_clock() {
        let fixture = fixture(true).await;
        let root = fixture._root.path();
        git(root, &["checkout", "--quiet", "-b", "side"]);
        commit_at(root, "side-1", BASE_TIME + 100);
        git(root, &["checkout", "--quiet", "main"]);
        commit_at(root, "main-1", BASE_TIME + 200);
        commit_at(root, "main-2", BASE_TIME + 300);
        git_at(
            root,
            BASE_TIME + 400,
            &["merge", "--quiet", "--no-ff", "-m", "merge", "side"],
        );
        commit_at(root, "skewed", BASE_TIME);

        let log = fixture
            .group
            .log(&log_request(&fixture, 10), &CancellationToken::new())
            .await
            .unwrap();

        assert_eq!(
            summaries(&log),
            ["skewed", "merge", "main-2", "main-1", "side-1", "initial"]
        );
        assert!(!log.truncated);
        let mut paged = Vec::new();
        let mut cursor = None;
        loop {
            let mut request = log_request(&fixture, 2);
            request.cursor = cursor;
            let page = fixture
                .group
                .log(&request, &CancellationToken::new())
                .await
                .unwrap();
            paged.extend(summaries(&page).into_iter().map(str::to_owned));
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(paged, summaries(&log));
    }

    #[test_case(false, &[
        (ScmRefKind::Head, "main", "main-1"),
        (ScmRefKind::Remote, UPSTREAM, "initial"),
        (ScmRefKind::Tag, "light", "initial"),
        (ScmRefKind::Tag, "oversized", "main-1"),
        (ScmRefKind::Tag, "v1", "main-1"),
    ] ; "on a branch")]
    #[test_case(true, &[
        (ScmRefKind::Head, "HEAD", "main-1"),
        (ScmRefKind::Branch, "main", "main-1"),
        (ScmRefKind::Remote, UPSTREAM, "initial"),
        (ScmRefKind::Tag, "light", "initial"),
        (ScmRefKind::Tag, "oversized", "main-1"),
        (ScmRefKind::Tag, "v1", "main-1"),
    ] ; "detached")]
    #[tokio::test]
    async fn log_names_the_refs_on_its_commits(
        detached: bool,
        expected: &[(ScmRefKind, &str, &str)],
    ) {
        let fixture = fixture(true).await;
        let root = fixture._root.path();
        git(root, &["tag", "light"]);
        git(root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git(
            root,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        git(root, &["checkout", "--quiet", "-b", "side"]);
        commit_at(root, "side-1", BASE_TIME + 100);
        git(root, &["checkout", "--quiet", "main"]);
        commit_at(root, "main-1", BASE_TIME + 200);
        git(root, &["tag", "-a", "v1", "-m", "release"]);
        git(root, &["tag", "-a", NESTED_TAG, "v1", "-m", "nested"]);
        let message = root.join(".git/oversized-tag-message");
        std_fs::write(&message, "m".repeat(MAX_SCM_COMMIT_BYTES as usize + 1)).unwrap();
        git(
            root,
            &["tag", "-a", "oversized", "-F", message.to_str().unwrap()],
        );
        if detached {
            git(root, &["checkout", "--quiet", "--detach"]);
        }

        let log = fixture
            .group
            .log(&log_request(&fixture, 10), &CancellationToken::new())
            .await
            .unwrap();

        let (nested, refs): (Vec<_>, Vec<_>) = log
            .refs
            .iter()
            .map(|reference| {
                (
                    reference.kind,
                    reference.name.as_str(),
                    summary_of(&log, &reference.target),
                )
            })
            .partition(|(_, name, _)| *name == NESTED_TAG);
        assert_eq!(refs, expected);
        // Git before 2.44 peels a tag of a tag only as far as the inner tag.
        assert!(nested.iter().all(|(_, _, summary)| *summary == "main-1"));
        assert_eq!(log.head.as_ref(), Some(&log.commits[0].id));
    }

    #[cfg(unix)]
    fn ghost_tag(root: &Path) {
        std_fs::write(root.join(".git/refs/tags/ghost"), format!("{OBJECT_ID}\n")).unwrap();
    }

    /// Git fails a peeled listing at a ref whose object the repository lacks,
    /// so the log lists its refs again unpeeled once the first lister is
    /// reaped: every ref but an annotated tag still names its commit.
    #[cfg(unix)]
    #[test_case(ghost_tag ; "a tag")]
    #[test_case(break_origin ; "a remote branch")]
    #[tokio::test]
    async fn log_names_its_refs_beside_a_ref_at_a_missing_object(break_ref: fn(&Path)) {
        let fixture = fixture(true).await;
        let root = fixture._root.path();
        break_ref(root);
        git(root, &["branch", "side"]);
        git(root, &["update-ref", "refs/remotes/origin/other", "HEAD"]);
        git(root, &["tag", "light"]);
        git(root, &["tag", "-a", "v1", "-m", "release"]);
        let scripts = tempfile::tempdir().unwrap();
        let spawned = scripts.path().join("spawned");
        let group = ScmGroup {
            git_executable: Arc::new(spawn_logging_git(scripts.path(), &spawned)),
            ..fixture.group.clone()
        };

        let log = group
            .log(&log_request(&fixture, 10), &CancellationToken::new())
            .await
            .unwrap();

        let refs: Vec<_> = log
            .refs
            .iter()
            .map(|reference| {
                (
                    reference.kind,
                    reference.name.as_str(),
                    log.head.as_ref() == Some(&reference.target),
                )
            })
            .collect();
        assert_eq!(
            refs,
            [
                (ScmRefKind::Head, MAIN_BRANCH, true),
                (ScmRefKind::Branch, "side", true),
                (ScmRefKind::Remote, "origin/other", true),
                (ScmRefKind::Tag, "light", true),
            ]
        );
        assert_eq!(
            subcommands(&spawned),
            [FOR_EACH_REF, FOR_EACH_REF, CAT_FILE]
        );
    }

    /// `count` tags at `HEAD`'s parent, each named by its padded index and
    /// packed as `git pack-refs` packs them, and [`LAST_TAG`] at `HEAD`.
    #[cfg(unix)]
    fn pack_tags(root: &Path, count: usize) {
        let parent = git_text(root, &["rev-parse", "HEAD~1"]);
        let head = git_text(root, &["rev-parse", "HEAD"]);
        let mut packed = String::from("# pack-refs with: peeled fully-peeled sorted \n");
        for index in 0..count {
            packed.push_str(&format!("{parent} refs/tags/{index:0>SHORT_REF_NAME$}\n"));
        }
        packed.push_str(&format!("{head} refs/tags/{LAST_TAG}\n"));
        std_fs::write(root.join(".git/packed-refs"), packed).unwrap();
    }

    /// Branches come first, so `main` takes one of the places a log lists
    /// refs in, and [`LAST_TAG`] gets one only while the numbered tags leave
    /// it one. A lister cut short is reaped all the same.
    #[cfg(unix)]
    #[test_case(MAX_LOG_REF_TARGETS - 2, true ; "the last ref that fits")]
    #[test_case(MAX_LOG_REF_TARGETS - 1, false ; "past the refs a log lists")]
    #[tokio::test]
    async fn a_log_lists_as_many_refs_as_it_may_within_its_time_limit(
        tags: usize,
        last_listed: bool,
    ) {
        let fixture = fixture(true).await;
        let root = fixture._root.path();
        commit_at(root, "second", BASE_TIME);
        pack_tags(root, tags);
        let scripts = tempfile::tempdir().unwrap();
        let spawned = scripts.path().join("spawned");
        let group = ScmGroup {
            git_executable: Arc::new(spawn_logging_git(scripts.path(), &spawned)),
            ..fixture.group.clone()
        };

        let log = group
            .log(&log_request(&fixture, 1), &CancellationToken::new())
            .await
            .unwrap();

        let refs: Vec<_> = log
            .refs
            .iter()
            .map(|reference| (reference.kind, reference.name.as_str()))
            .collect();
        let last = last_listed.then_some((ScmRefKind::Tag, LAST_TAG));
        let expected: Vec<_> = [(ScmRefKind::Head, MAIN_BRANCH)]
            .into_iter()
            .chain(last)
            .collect();
        assert_eq!(refs, expected);
        for (pid, _) in spawned_children(&spawned) {
            assert!(rustix::process::test_kill_process(pid).is_err());
        }
    }

    #[test_case(diverge_from_origin, Some((Some("upstream-1"), 2, 1, Some("initial"))), &["local-2", "local-1", "upstream-1", "initial"] ; "diverged")]
    #[test_case(lose_origin, Some((None, 0, 0, None)), &["local-2", "local-1", "initial"] ; "gone")]
    #[test_case(break_origin, Some((None, 0, 0, None)), &["local-2", "local-1", "initial"] ; "missing")]
    #[test_case(tag_origin, Some((Some("upstream-1"), 2, 1, Some("initial"))), &["local-2", "local-1", "upstream-1", "initial"] ; "a tag")]
    #[test_case(commit_locally, None, &["local-2", "local-1", "initial"] ; "untracked")]
    #[test_case(detach_from_origin, None, &["local-2", "local-1", "initial"] ; "detached")]
    #[tokio::test]
    async fn log_walks_the_upstream_and_counts_how_far_it_moved_apart(
        setup: fn(&Path),
        expected: Option<(Option<&str>, u32, u32, Option<&str>)>,
        expected_summaries: &[&str],
    ) {
        let fixture = fixture(true).await;
        setup(fixture._root.path());

        let log = fixture
            .group
            .log(&log_request(&fixture, 10), &CancellationToken::new())
            .await
            .unwrap();

        assert_eq!(summaries(&log), expected_summaries);
        let upstream = log.upstream.as_ref().map(|upstream| {
            assert_eq!(upstream.name.as_str(), UPSTREAM);
            (
                upstream.tip.as_ref().map(|tip| summary_of(&log, tip)),
                upstream.ahead,
                upstream.behind,
                upstream
                    .merge_base
                    .as_ref()
                    .map(|base| summary_of(&log, base)),
            )
        });
        assert_eq!(upstream, expected);
    }

    #[tokio::test]
    async fn moving_the_upstream_makes_a_log_cursor_stale() {
        let fixture = fixture(true).await;
        let root = fixture._root.path();
        diverge_from_origin(root);
        let first = fixture
            .group
            .log(&log_request(&fixture, 1), &CancellationToken::new())
            .await
            .unwrap();
        git(root, &["update-ref", "refs/remotes/origin/main", "main"]);

        let mut request = log_request(&fixture, 1);
        request.cursor = first.next_cursor;
        assert_eq!(
            fixture
                .group
                .log(&request, &CancellationToken::new())
                .await
                .unwrap_err(),
            ScmError::StaleCursor
        );
    }

    fn track_origin(root: &Path) {
        for (key, value) in [
            (
                "remote.origin.url",
                "https://example.invalid/repository.git",
            ),
            ("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"),
            ("branch.main.remote", ORIGIN),
            ("branch.main.merge", "refs/heads/main"),
        ] {
            git(root, &["config", key, value]);
        }
    }

    fn commit_locally(root: &Path) {
        commit_at(root, "local-1", BASE_TIME + 200);
        commit_at(root, "local-2", BASE_TIME + 300);
    }

    fn diverge_from_origin(root: &Path) {
        track_origin(root);
        git(root, &["checkout", "--quiet", "-b", "incoming"]);
        commit_at(root, "upstream-1", BASE_TIME + 100);
        git(
            root,
            &["update-ref", "refs/remotes/origin/main", "incoming"],
        );
        git(root, &["checkout", "--quiet", "main"]);
        git(root, &["branch", "--quiet", "-D", "incoming"]);
        commit_locally(root);
    }

    fn lose_origin(root: &Path) {
        track_origin(root);
        commit_locally(root);
    }

    fn break_origin(root: &Path) {
        lose_origin(root);
        let remote = root.join(".git/refs/remotes/origin");
        std_fs::create_dir_all(&remote).unwrap();
        std_fs::write(remote.join("main"), format!("{OBJECT_ID}\n")).unwrap();
    }

    fn tag_origin(root: &Path) {
        diverge_from_origin(root);
        git(
            root,
            &[
                "tag",
                "-a",
                "incoming",
                "refs/remotes/origin/main",
                "-m",
                "incoming",
            ],
        );
        git(
            root,
            &[
                "update-ref",
                "refs/remotes/origin/main",
                "refs/tags/incoming",
            ],
        );
    }

    fn detach_from_origin(root: &Path) {
        diverge_from_origin(root);
        git(root, &["checkout", "--quiet", "--detach"]);
    }

    fn commit_at(root: &Path, message: &str, seconds: i64) {
        git_at(root, seconds, &["commit", "--allow-empty", "-m", message]);
    }

    fn git_at(path: &Path, seconds: i64, arguments: &[&str]) {
        let date = format!("@{seconds} +0000");
        let status = StdCommand::new("git")
            .arg("-C")
            .arg(path)
            .args(arguments)
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git command failed: {arguments:?}");
    }

    fn summaries(log: &ScmLogResponse) -> Vec<&str> {
        log.commits
            .iter()
            .map(|commit| commit.summary.as_str())
            .collect()
    }

    fn summary_of<'a>(log: &'a ScmLogResponse, id: &Revision) -> &'a str {
        log.commits
            .iter()
            .find(|commit| &commit.id == id)
            .unwrap()
            .summary
            .as_str()
    }

    fn commit_oversized_message(root: &Path) {
        let message = root.join("oversized-message");
        std_fs::write(
            &message,
            vec![b'x'; usize::try_from(MAX_SCM_COMMIT_BYTES).unwrap() + 1],
        )
        .unwrap();
        git(
            root,
            &["commit", "--allow-empty", "-F", "oversized-message"],
        );
    }

    fn commit_large_history(root: &Path) {
        let message_bytes = usize::try_from(MAX_SCM_COMMIT_BYTES / 2).unwrap();
        let commit_count =
            usize::try_from(MAX_SCM_LOG_SCAN_BYTES / (MAX_SCM_COMMIT_BYTES / 2)).unwrap() + 4;
        std_fs::write(root.join("large-message"), vec![b'x'; message_bytes]).unwrap();
        for _ in 0..commit_count {
            git(root, &["commit", "--allow-empty", "-F", "large-message"]);
        }
    }

    async fn fixture(allow_write: bool) -> Fixture {
        let root = tempfile::tempdir().unwrap();
        init_repository(root.path());
        std_fs::write(root.path().join("tracked.txt"), "one\ntwo\nthree\n").unwrap();
        git(root.path(), &["add", "--", "tracked.txt"]);
        git(root.path(), &["commit", "-m", "initial"]);
        let files = FileToolGroup::new(root.path(), allow_write, None)
            .await
            .unwrap();
        let cwd = files.workspace_root().await.unwrap();
        let binding = WorkspaceRequestBinding {
            host: host_binding(cwd.handle.clone()),
            cwd_handle: cwd.handle,
        };
        let group = ScmGroup::new(files);
        let repository = group
            .discover(
                &ScmDiscoverRequest {
                    version: ContractVersion::V1,
                    binding: binding.clone(),
                    path: path("."),
                },
                &CancellationToken::new(),
            )
            .await
            .unwrap()
            .repository;
        Fixture {
            _root: root,
            group,
            binding,
            repository,
        }
    }

    fn init_repository(path: &Path) {
        git(path, &["init", "--quiet", "--initial-branch=main"]);
        git(path, &["config", "user.name", "Workcell Test"]);
        git(path, &["config", "user.email", "workcell@example.invalid"]);
    }

    fn git(path: &Path, arguments: &[&str]) {
        let status = StdCommand::new("git")
            .arg("-C")
            .arg(path)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git command failed: {arguments:?}");
    }

    fn git_text(path: &Path, arguments: &[&str]) -> String {
        let output = StdCommand::new("git")
            .arg("-C")
            .arg(path)
            .args(arguments)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "git command failed: {arguments:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn host_binding(cwd_handle: ResourceId) -> HostBinding {
        HostBinding {
            server_id: Identifier::new("server").unwrap(),
            instance_id: Identifier::new("instance").unwrap(),
            workspace_id: Identifier::new("workspace").unwrap(),
            workspace_generation: Identifier::new("generation").unwrap(),
            root_project_id: Identifier::new("project").unwrap(),
            principal_id: Identifier::new("principal").unwrap(),
            cwd_handle,
            catalog_revision: Revision::new("sha256:catalog").unwrap(),
            policy_revision: Revision::new("sha256:policy").unwrap(),
        }
    }

    fn path(value: &str) -> WorkspacePath {
        WorkspacePath::new(value).unwrap()
    }

    fn status_request(
        fixture: &Fixture,
        page_size: u32,
        cursor: Option<Cursor>,
    ) -> ScmStatusRequest {
        ScmStatusRequest {
            version: ContractVersion::V1,
            binding: fixture.binding.clone(),
            repository_handle: fixture.repository.handle.clone(),
            page_size,
            cursor,
        }
    }

    fn log_request(fixture: &Fixture, page_size: u32) -> ScmLogRequest {
        ScmLogRequest {
            version: ContractVersion::V1,
            binding: fixture.binding.clone(),
            repository_handle: fixture.repository.handle.clone(),
            page_size,
            cursor: None,
        }
    }

    fn side_request(fixture: &Fixture, side: ScmSide) -> ScmReadSideRequest {
        ScmReadSideRequest {
            version: ContractVersion::V1,
            binding: fixture.binding.clone(),
            repository_handle: fixture.repository.handle.clone(),
            path: path("tracked.txt"),
            side,
            start_line: 1,
            max_lines: 100,
            max_bytes: 32_768,
        }
    }

    async fn current_status(fixture: &Fixture) -> ScmStatusResponse {
        fixture
            .group
            .status(
                &status_request(fixture, MAX_SCM_STATUS_ENTRIES, None),
                &CancellationToken::new(),
            )
            .await
            .unwrap()
    }
}
