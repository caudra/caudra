//! Comparing two sides of a worktree's repository: two revisions, or a
//! revision and the working tree, whole or at a folder in each.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use caudra_diff::ENGINE_REVISION;
use caudra_diff::wire::content_hash;
use caudra_files::fs::confined;
use caudra_files::scm::ops;
use caudra_files::scm::repo::{
    Commit, CommitFiles, CommitRange, ConflictLabels, Resolved, Side, SideAt,
};
use http::header::ETAG;
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use super::conflict::{ConflictReply, PATH_REQUIRED};
use super::files::{WEAK_PREFIX, not_modified};
use super::git::{CommitFile, commit_files, repository};
use super::merges::MergeKey;
use super::{Access, ApiError, run};
use crate::node::NodeState;

/// How long a mergeability request waits for the merge before it answers
/// that the merge is still being checked.
const MERGEABILITY_WAIT: Duration = Duration::from_secs(10);

/// `base` and `head` are revision specs, each absent for the working tree.
/// `base_path` and `head_path` pick a folder on each side, the whole tree
/// when empty.
#[derive(Deserialize)]
pub(super) struct CompareQuery {
    base: Option<String>,
    head: Option<String>,
    #[serde(default)]
    base_path: String,
    #[serde(default)]
    head_path: String,
    /// Diffs `base` against `head` itself rather than against where the two
    /// met.
    #[serde(default)]
    direct: bool,
    /// Lists only the files, leaving out the commits and how far apart the
    /// sides are, which take a walk of the history.
    #[serde(default)]
    files_only: bool,
}

/// What `head` changed against `base`. Two whole revisions also list the
/// commits `head` has that `base` lacks; a side that is `None` is the
/// working tree.
#[derive(Serialize)]
pub(super) struct CompareReply {
    pub base: Option<Resolved>,
    pub head: Option<Resolved>,
    pub merge_base: Option<String>,
    /// Set when the files read against where the two met, and they never
    /// did: `files` is then empty, and only a direct compare reads them.
    pub no_merge_base: bool,
    /// Commits `head` has that `base` lacks, `None` where uncounted.
    pub ahead: Option<usize>,
    pub behind: Option<usize>,
    pub commits: Vec<Commit>,
    pub commits_truncated: bool,
    /// The commit `files` are read against, `None` for the working tree.
    pub old_id: Option<String>,
    pub files: Vec<CommitFile>,
    pub truncated: bool,
    /// How many paths changed, those left out of `files` included.
    pub total: usize,
}

/// Two whole revisions read `head` against where it left `base`, unless
/// `direct`. The working tree as `head` reads against where `HEAD` left
/// `base`, which is what committing it would bring. Folders always compare
/// as they are.
pub(super) async fn compare(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<CompareQuery>,
) -> Result<Json<CompareReply>, ApiError> {
    confined::validate(&query.base_path)?;
    confined::validate(&query.head_path)?;
    run(state, id, Access::Read, move |root, _| {
        let repo = repository(root)?;
        let resolve = |spec: &Option<String>| {
            spec.as_deref()
                .map(|spec| repo.resolve_revision(spec))
                .transpose()
        };
        let (base, head) = (resolve(&query.base)?, resolve(&query.head)?);
        let whole = query.base_path.is_empty() && query.head_path.is_empty();
        let met = whole && !query.direct;
        let range = match (&base, &head) {
            (Some(base), Some(head)) if whole && !query.files_only => {
                repo.compare_commits(&base.id, &head.id)?
            }
            _ => CommitRange::default(),
        };
        let merge_base = match (&base, &head) {
            (Some(base), Some(head)) if whole => repo.merge_base(&base.id, &head.id)?,
            (Some(base), None) if whole => match repo.head_commit()? {
                Some(current) => repo.merge_base(&base.id, &current.id)?,
                None => None,
            },
            _ => None,
        };
        let no_merge_base = met && base.is_some() && merge_base.is_none();
        let old_id = base.as_ref().map(|base| {
            merge_base
                .clone()
                .filter(|_| met)
                .unwrap_or_else(|| base.id.clone())
        });
        let listed = match no_merge_base {
            true => CommitFiles::default(),
            false => repo.compare_files(
                &SideAt {
                    side: old_id.clone().map_or(Side::Working, Side::Commit),
                    path: query.base_path,
                },
                &SideAt {
                    side: head
                        .as_ref()
                        .map_or(Side::Working, |head| Side::Commit(head.id.clone())),
                    path: query.head_path,
                },
            )?,
        };
        Ok(Json(CompareReply {
            base,
            head,
            merge_base,
            no_merge_base,
            ahead: range.ahead,
            behind: range.behind,
            commits: range.commits,
            commits_truncated: range.truncated,
            old_id,
            files: commit_files(listed.files),
            truncated: listed.truncated,
            total: listed.total,
        }))
    })
    .await
}

/// Two commits by id, `head` merged into `base`.
#[derive(Deserialize)]
pub(super) struct MergeQuery {
    base: String,
    head: String,
}

/// One file of merging `head` into `base`: each side read at `path`, or at
/// `from` on a side without `path`. The labels name `base` and `head` in the
/// reply.
#[derive(Deserialize)]
pub(super) struct MergePreviewQuery {
    base: String,
    head: String,
    path: String,
    from: Option<String>,
    base_label: Option<String>,
    head_label: Option<String>,
}

/// What a mergeability request answers while the merge is still being
/// worked out.
#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum Pending {
    Checking,
}

/// How merging `head` into `base` goes. A merge still being worked out after
/// [`MERGEABILITY_WAIT`] answers `checking`, without an ETag, and finishes
/// into the cache for the next request.
pub(super) async fn mergeability(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<MergeQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    ops::checked_id(&query.base)?;
    ops::checked_id(&query.head)?;
    let merges = Arc::clone(&state.merges);
    let (repo, key) = run(state, id, Access::Read, move |root, _| {
        let repo = repository(root)?;
        let key = MergeKey {
            worktree: repo.workdir().to_owned(),
            base: repo.resolve_revision(&query.base)?.id,
            head: repo.resolve_revision(&query.head)?.id,
        };
        Ok((repo, key))
    })
    .await?;
    let etag = mergeability_etag(&key);
    if not_modified(&headers, &etag) {
        return Ok((StatusCode::NOT_MODIFIED, [(ETAG, etag)]).into_response());
    }
    let (base, head) = (key.base.clone(), key.head.clone());
    let known = merges
        .mergeability(key, MERGEABILITY_WAIT, move || {
            Ok(repo.mergeability(&base, &head)?)
        })
        .await?;
    Ok(match known {
        Some(known) => ([(ETAG, etag)], Json(known)).into_response(),
        None => Json(Pending::Checking).into_response(),
    })
}

/// Names the merge of two commits in one worktree, the identity the merge
/// is remembered by, which only another merge engine can answer differently.
/// Weak, as the gzipped and the plain reply share it.
fn mergeability_etag(key: &MergeKey) -> String {
    let identity = [
        key.worktree.to_string_lossy().as_ref(),
        &key.base,
        &key.head,
    ]
    .join("\0");
    format!(
        "{WEAK_PREFIX}\"{ENGINE_REVISION}-{}\"",
        content_hash(identity.as_bytes())
    )
}

/// One file as merging `head` into `base` would leave it, in the shape the
/// merge editor reads a conflict in. Its result is what the merge reaches on
/// its own, and nothing on disk or in the index stands behind it.
pub(super) async fn conflict_preview(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<MergePreviewQuery>,
) -> Result<Json<ConflictReply>, ApiError> {
    if query.path.is_empty() {
        return Err(ApiError::bad(PATH_REQUIRED));
    }
    ops::checked_id(&query.base)?;
    ops::checked_id(&query.head)?;
    confined::validate(&query.path)?;
    if let Some(from) = &query.from {
        confined::validate(from)?;
    }
    run(state, id, Access::Read, move |root, _| {
        let sides = repository(root)?.merge_preview(
            &query.base,
            &query.head,
            &query.path,
            query.from.as_deref(),
            ConflictLabels {
                current: query.base_label,
                incoming: query.head_label,
                base: None,
            },
        )?;
        let reply = ConflictReply::new(sides);
        Ok(Json(ConflictReply {
            result: reply.auto_result.clone(),
            ..reply
        }))
    })
    .await
}

/// The side a diff of `target=compare` names by commit id, the working tree
/// when absent.
pub(super) fn side(id: Option<&str>) -> Result<Side, ApiError> {
    let Some(id) = id else {
        return Ok(Side::Working);
    };
    ops::checked_id(id)?;
    Ok(Side::Commit(id.to_owned()))
}
