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
use caudra_files::scm::engine::{Checked, Engine, MergePreview};
use caudra_files::scm::ops;
use caudra_files::scm::repo::{Commit, CompareRequest, ConflictLabels, Resolved, Side};
use http::header::ETAG;
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use super::conflict::{ConflictReply, PATH_REQUIRED};
use super::files::{WEAK_PREFIX, not_modified};
use super::git::{CommitFile, checked, commit_files, repository};
use super::merges::MergeKey;
use super::{ApiError, run_while_asked};
use crate::node::NodeState;

/// How long a mergeability request waits for the merge before it answers
/// that the merge is still being checked.
const MERGEABILITY_WAIT: Duration = Duration::from_secs(10);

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

/// What `head` changed against `base`, as [`Repo::compare`] reads it in the git engine.
pub(super) async fn compare(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<CompareRequest>,
) -> Result<Json<CompareReply>, ApiError> {
    confined::validate(&query.base_path)?;
    confined::validate(&query.head_path)?;
    run_while_asked(state, id, move |root, stop| {
        let compared = Engine::current().compare(&checked(root)?, &query, stop)?;
        Ok(Json(CompareReply {
            base: compared.base,
            head: compared.head,
            merge_base: compared.merge_base,
            no_merge_base: compared.no_merge_base,
            ahead: compared.range.ahead,
            behind: compared.range.behind,
            commits: compared.range.commits,
            commits_truncated: compared.range.truncated,
            old_id: compared.old_id,
            files: commit_files(compared.files.files),
            truncated: compared.files.truncated,
            total: compared.files.total,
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
/// into the cache for the next request. One every request for which left
/// before it answered ends its git engine.
pub(super) async fn mergeability(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<MergeQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    ops::checked_id(&query.base)?;
    ops::checked_id(&query.head)?;
    let merges = Arc::clone(&state.merges);
    let (repository, key) = run_while_asked(state, id, move |root, stop| {
        let repo = repository(root)?;
        let repository = Checked::worktree(&repo)?;
        let [base, head] =
            Engine::current().resolve(&repository, [&query.base, &query.head], stop)?;
        let key = MergeKey {
            worktree: repo.workdir().to_owned(),
            base: base.id,
            head: head.id,
        };
        Ok((repository, key))
    })
    .await?;
    let etag = mergeability_etag(&key);
    if not_modified(&headers, &etag) {
        return Ok((StatusCode::NOT_MODIFIED, [(ETAG, etag)]).into_response());
    }
    let (base, head) = (key.base.clone(), key.head.clone());
    let known = merges
        .mergeability(key, MERGEABILITY_WAIT, move |stop| {
            Ok(Engine::current().mergeability(&repository, &base, &head, stop)?)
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
    run_while_asked(state, id, move |root, stop| {
        let preview = MergePreview {
            base: query.base,
            head: query.head,
            path: query.path,
            from: query.from,
            labels: ConflictLabels {
                current: query.base_label,
                incoming: query.head_label,
                base: None,
            },
        };
        let sides = Engine::current().merge_preview(&checked(root)?, preview, stop)?;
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
