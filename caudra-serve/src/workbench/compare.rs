//! Comparing two sides of a worktree's repository: two revisions, or a
//! revision and the working tree, whole or at a folder in each.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use caudra_files::fs::confined;
use caudra_files::scm::ops;
use caudra_files::scm::repo::{Commit, CommitRange, Resolved, Side, SideAt};
use serde::{Deserialize, Serialize};

use super::git::{CommitFile, commit_files, repository};
use super::{Access, ApiError, run};
use crate::node::NodeState;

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
}

/// What `head` changed against `base`. Two whole revisions also list the
/// commits `head` has that `base` lacks; a side that is `None` is the
/// working tree.
#[derive(Serialize)]
pub(super) struct CompareReply {
    pub base: Option<Resolved>,
    pub head: Option<Resolved>,
    pub merge_base: Option<String>,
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
        let range = match (&base, &head) {
            (Some(base), Some(head)) if whole => repo.compare_commits(&base.id, &head.id)?,
            _ => CommitRange::default(),
        };
        let merge_base = match (&base, &head) {
            (Some(_), Some(_)) => range.merge_base,
            (Some(base), None) if whole => match repo.head_commit()? {
                Some(current) => repo.merge_base(&base.id, &current.id)?,
                None => None,
            },
            _ => None,
        };
        let old_id = base.as_ref().map(|base| {
            merge_base
                .clone()
                .filter(|_| whole && !query.direct)
                .unwrap_or_else(|| base.id.clone())
        });
        let listed = repo.compare_files(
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
        )?;
        Ok(Json(CompareReply {
            base,
            head,
            merge_base,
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

/// The side a diff of `target=compare` names by commit id, the working tree
/// when absent.
pub(super) fn side(id: Option<&str>) -> Result<Side, ApiError> {
    let Some(id) = id else {
        return Ok(Side::Working);
    };
    ops::checked_id(id)?;
    Ok(Side::Commit(id.to_owned()))
}
