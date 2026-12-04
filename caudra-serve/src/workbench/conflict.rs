use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use caudra_diff::MergeRegion;
use caudra_files::scm::engine::{Checked, ConflictRead, Engine};
use caudra_files::scm::repo::{
    Choice, ConflictKind, ConflictLabels, ConflictStages, Expected, Resolution, ResolveError,
};
use http::StatusCode;
use serde::{Deserialize, Serialize};

use super::git::repository;
use super::{Access, ApiError, run, run_while_asked};
use crate::node::NodeState;

pub(super) const PATH_REQUIRED: &str = "Provide the path of a conflicted file";
pub(super) const NOT_CONFLICTED: &str = "This file has no merge conflict";
pub(super) const ONE_RESOLUTION: &str = "Send exactly one of the resolved contents or a choice";

#[derive(Deserialize)]
pub(super) struct ConflictQuery {
    path: String,
}

/// A conflicted file: each side, the file on disk the merge editor's result
/// starts from, and the regions a three-way merge of the sides cuts it into.
#[derive(Serialize)]
pub(super) struct ConflictReply {
    pub kind: ConflictKind,
    pub labels: ConflictLabels,
    pub base: Option<String>,
    pub current: Option<String>,
    pub incoming: Option<String>,
    /// The file on disk, `None` when there is none or it is not text.
    pub result: Option<String>,
    /// The blob id of the file on disk, `None` when there is none.
    pub result_hash: Option<String>,
    pub stage_ids: ConflictStages,
    /// Empty unless the sides merge as text.
    pub regions: Vec<MergeRegion>,
    pub auto_result: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct ResolveRequest {
    path: String,
    contents: Option<String>,
    choice: Option<Choice>,
    expected: Expected,
    stage: bool,
}

impl From<ResolveError> for ApiError {
    fn from(error: ResolveError) -> Self {
        match error {
            ResolveError::Stale => Self::new(StatusCode::CONFLICT, error),
            ResolveError::Scm(error) => error.into(),
            ResolveError::File(error) => error.into(),
        }
    }
}

pub(super) async fn conflict(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<ConflictQuery>,
) -> Result<Json<ConflictReply>, ApiError> {
    if query.path.is_empty() {
        return Err(ApiError::bad(PATH_REQUIRED));
    }
    run_while_asked(state, id, move |root, stop| {
        root.entry_path(&query.path)?;
        let repo = repository(root)?;
        let read = Engine::current()
            .conflict_sides(&Checked::worktree(&repo)?, &query.path, stop)?
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, NOT_CONFLICTED))?;
        let (result, result_hash) = match repo.working_result(root, &query.path)? {
            Some(file) => (
                String::from_utf8(file.bytes)
                    .ok()
                    .filter(|text| !text.contains('\0')),
                Some(file.hash),
            ),
            None => (None, None),
        };
        Ok(Json(ConflictReply {
            result,
            result_hash,
            ..ConflictReply::new(read)
        }))
    })
    .await
}

impl ConflictReply {
    /// `read`'s sides and the regions their merge cuts the file into, with no file on disk.
    pub(super) fn new(read: ConflictRead) -> Self {
        let ConflictRead { sides, merge } = read;
        let (regions, auto_result) = merge
            .map(|merge| (merge.regions, Some(merge.auto_result)))
            .unwrap_or_default();
        Self {
            kind: sides.kind,
            labels: sides.labels,
            base: sides.base,
            current: sides.current,
            incoming: sides.incoming,
            result: None,
            result_hash: None,
            stage_ids: sides.stages,
            regions,
            auto_result,
        }
    }
}

pub(super) async fn resolve(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<ResolveRequest>,
) -> Result<StatusCode, ApiError> {
    if request.path.is_empty() {
        return Err(ApiError::bad(PATH_REQUIRED));
    }
    let resolution = match (request.contents, request.choice) {
        (Some(contents), None) => Resolution::Contents(contents),
        (None, Some(choice)) => Resolution::Choice(choice),
        _ => return Err(ApiError::bad(ONE_RESOLUTION)),
    };
    run(state, id, Access::Write, move |root, _| {
        root.entry_path(&request.path)?;
        repository(root)?.resolve(
            root,
            &request.path,
            &resolution,
            &request.expected,
            request.stage,
        )?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}
