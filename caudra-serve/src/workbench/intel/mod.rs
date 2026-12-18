mod protocol;
pub(super) mod stream;

use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use std::{env, fs};

use axum::extract::{MatchedPath, Path, Query, State};
use axum::{Extension, Json};
use caudra_code_intel::{Freshness, IndexState, IntelError, RootHandle, hub};
use caudra_config::CodeIntelConfig;
use caudra_files::fs::confined::{self, Root};
use caudra_files::fs::watch::Reach;
use http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use workcell_code_intel::{
    Exactness, IndexError, Position, PositionEncoding, ProviderId, Query as IntelQuery,
    QueryContext, Request, Response, language_of,
};

use super::{Access, ApiError, caudra, run, watch_reach};
use crate::auth::Principal;
use crate::node::NodeState;
use protocol::Reply;
use stream::Connection;

pub(super) const MAX_DOCUMENT_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_INPUT: usize = MAX_DOCUMENT_BYTES * 6 + 64 * 1024;
pub(super) const MAX_FRAME: usize = 8 * 1024 * 1024;
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESULTS: usize = 1000;
const DEFAULT_RESULTS: usize = 100;
const MAX_QUERY_BYTES: usize = 4096;
const DISABLED: &str = "Code intelligence is disabled by code_intel.web";
const NOT_OWNER: &str =
    "This code intelligence connection does not belong to this caller and worktree";
const INVALID_QUERY: &str = "Provide path, line and character for a UTF-16 position";
const QUERY_TOO_LONG: &str = "The symbol query is too long";
const UNKNOWN_QUERY: &str = "Unknown code intelligence query";
pub(crate) const IGNORED_PATH: &str = "Code intelligence skips files the ignore rules leave out";
pub(crate) const NOT_ANALYSED: &str = "Code intelligence skips Caudra's own folders, scratch and temp folders, and folders shown only at their top level";

#[derive(Default)]
pub(crate) struct Intel {
    pub config: CodeIntelConfig,
    connections: Mutex<HashMap<String, Arc<Connection>>>,
}

impl Intel {
    pub(super) fn enabled(&self) -> Result<(), ApiError> {
        if self.config.web {
            Ok(())
        } else {
            Err(ApiError::new(StatusCode::CONFLICT, DISABLED))
        }
    }

    fn connections(&self) -> MutexGuard<'_, HashMap<String, Arc<Connection>>> {
        self.connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn connection(
        &self,
        id: &str,
        worktree: &str,
        principal: &Principal,
    ) -> Result<Arc<Connection>, ApiError> {
        self.connections()
            .get(id)
            .filter(|connection| {
                connection.worktree == worktree
                    && connection.principal == *principal
                    && !connection.closed.is_cancelled()
            })
            .cloned()
            .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, NOT_OWNER))
    }
}

fn deadline() -> Instant {
    Instant::now() + QUERY_TIMEOUT
}

fn failure(error: IntelError) -> ApiError {
    let status = match error {
        IntelError::Path { .. } => StatusCode::FORBIDDEN,
        IntelError::Index(
            IndexError::UnsupportedLanguage { .. } | IndexError::Unparseable { .. },
        ) => StatusCode::UNPROCESSABLE_ENTITY,
        IntelError::Index(IndexError::Oversize { .. }) => StatusCode::PAYLOAD_TOO_LARGE,
        IntelError::Index(_) => StatusCode::CONFLICT,
        IntelError::Timeout => StatusCode::GATEWAY_TIMEOUT,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    };
    ApiError::new(status, error)
}

async fn root(
    state: &Arc<NodeState>,
    id: &str,
    path: Option<String>,
) -> Result<RootHandle, ApiError> {
    analysed(state, id, path)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, NOT_ANALYSED))
}

/// The index of worktree `id`, or `None` for a worktree code intelligence never indexes.
async fn analysed(
    state: &Arc<NodeState>,
    id: &str,
    path: Option<String>,
) -> Result<Option<RootHandle>, ApiError> {
    state.projects.intel.enabled()?;
    let max_files = state.projects.intel.config.max_files;
    let node = Arc::clone(state);
    let worktree = id.to_owned();
    run(
        Arc::clone(state),
        id.to_owned(),
        Access::Read,
        move |root, _| {
            if !indexed(&node, &worktree, root.path()) {
                return Ok(None);
            }
            if let Some(path) = path {
                validate_path(&path)?;
                analysable(root, &path)?;
            }
            hub()
                .root(root.path(), max_files)
                .map(Some)
                .map_err(failure)
        },
    )
    .await
}

/// Whether code intelligence indexes worktree `id` at `root`. It never indexes Caudra's own
/// directories, a tree the workbench watches only at its top, or a tree that holds or lies in
/// the scratch root or holds the temp directory, where builds and tests never stop writing.
/// Blocks.
fn indexed(state: &NodeState, id: &str, root: &FsPath) -> bool {
    caudra::parse(id).is_none()
        && watch_reach(state, id) == Reach::Tree
        && !holds_scratch_or_temp(
            root,
            state.projects.caudra_dirs().scratch(),
            &env::temp_dir(),
        )
}

fn holds_scratch_or_temp(root: &FsPath, scratch: Option<&FsPath>, temp: &FsPath) -> bool {
    let root = canonical(root);
    scratch
        .map(canonical)
        .is_some_and(|scratch| root.starts_with(&scratch) || scratch.starts_with(&root))
        || canonical(temp).starts_with(&root)
}

fn canonical(path: &FsPath) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Refuses a file the ignore rules leave out, which code intelligence never reads.
fn analysable(root: &Root, path: &str) -> Result<(), ApiError> {
    root.resolve(path)?;
    if root.ignored(path) {
        return Err(ApiError::new(StatusCode::NOT_FOUND, IGNORED_PATH));
    }
    Ok(())
}

fn validate_path(path: &str) -> Result<(), ApiError> {
    confined::validate(path)?;
    if path.split('/').any(str::is_empty) {
        return Err(confined::Error::Path.into());
    }
    Ok(())
}

pub(super) async fn status(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !state.projects.intel.config.web {
        run(state, id, Access::Read, |_, _| Ok(())).await?;
        return Ok(Json(json!({"enabled": false, "state": "disabled"})));
    }
    let Some(root) = analysed(&state, &id, None).await? else {
        return Ok(Json(
            json!({"enabled": false, "state": "unavailable", "reason": NOT_ANALYSED}),
        ));
    };
    Ok(Json(json!({"enabled": true, "status": root.status()})))
}

#[derive(Deserialize)]
pub(super) struct FileParameters {
    path: String,
}

/// Whether the graph understands `path`'s language and whether the index holds it, so a client
/// can tell a clean file from one it cannot analyse or has not reached yet.
pub(super) async fn file(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(FileParameters { path }): Query<FileParameters>,
) -> Result<Json<Value>, ApiError> {
    let root = root(&state, &id, Some(path.clone())).await?;
    let supported = language_of(&path).is_some();
    let indexed = supported
        && root
            .file_view(&path, None, deadline())
            .await
            .map_err(failure)?
            .is_some();
    Ok(Json(json!({"supported": supported, "indexed": indexed})))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Parameters {
    path: Option<String>,
    line: Option<u32>,
    character: Option<u32>,
    query: Option<String>,
    limit: Option<usize>,
    #[serde(default)]
    include_declaration: bool,
    connection: Option<String>,
}

impl Parameters {
    fn operation(&self, operation: &str, limit: usize) -> Result<IntelQuery, ApiError> {
        if operation == "workspace-symbols" {
            let query = self.query.clone().unwrap_or_default();
            if query.len() > MAX_QUERY_BYTES {
                return Err(ApiError::bad(QUERY_TOO_LONG));
            }
            return Ok(IntelQuery::WorkspaceSymbols {
                query,
                limit: limit + 1,
            });
        }
        let path = self
            .path
            .clone()
            .ok_or_else(|| ApiError::bad(INVALID_QUERY))?;
        if operation == "document-symbols" {
            return Ok(IntelQuery::DocumentSymbols { path });
        }
        let position = Position {
            line: self.line.ok_or_else(|| ApiError::bad(INVALID_QUERY))?,
            character: self.character.ok_or_else(|| ApiError::bad(INVALID_QUERY))?,
        };
        Ok(match operation {
            "definition" => IntelQuery::Definition { path, position },
            "references" => IntelQuery::References {
                path,
                position,
                include_declaration: self.include_declaration,
            },
            "hover" => IntelQuery::Hover { path, position },
            "completion" => IntelQuery::Completion {
                path,
                position,
                limit,
            },
            _ => {
                return Err(ApiError::new(StatusCode::NOT_FOUND, UNKNOWN_QUERY));
            }
        })
    }
}

pub(super) async fn query(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    route: MatchedPath,
    Extension(principal): Extension<Principal>,
    Query(parameters): Query<Parameters>,
) -> Result<Json<Reply>, ApiError> {
    let limit = parameters
        .limit
        .unwrap_or(DEFAULT_RESULTS)
        .clamp(1, MAX_RESULTS);
    let operation = route.as_str().rsplit('/').next().unwrap_or_default();
    let query = parameters.operation(operation, limit)?;
    let root = root(&state, &id, query.path().map(str::to_owned)).await?;
    let connection = parameters
        .connection
        .as_ref()
        .map(|connection| state.projects.intel.connection(connection, &id, &principal))
        .transpose()?;
    let freshness = if root.status().state == IndexState::Ready {
        Freshness::Wait
    } else {
        Freshness::Latest
    };
    let answer = root
        .query(
            Request {
                context: QueryContext {
                    owner: connection
                        .as_ref()
                        .map(|connection| connection.owner.clone()),
                    encoding: PositionEncoding::Utf16,
                },
                query,
            },
            freshness,
            deadline(),
        )
        .await
        .map_err(failure)?;
    if connection
        .as_ref()
        .is_some_and(|connection| connection.closed.is_cancelled())
    {
        return Err(ApiError::new(StatusCode::FORBIDDEN, NOT_OWNER));
    }
    let mut response = answer
        .response
        .map_err(|error| ApiError::new(StatusCode::CONFLICT, error))?;
    let truncated = bound(&mut response, limit);
    let exactness = exactness(&response);
    Ok(Json(Reply {
        epoch: parameters.connection,
        revision: answer.revision,
        index_generation: answer.generation,
        provider: ProviderId::GRAPH,
        exactness,
        coverage: answer.coverage,
        stale: answer.stale,
        truncated,
        response,
    }))
}

fn truncate<T>(items: &mut Vec<T>, limit: usize) -> bool {
    let truncated = items.len() > limit;
    items.truncate(limit);
    truncated
}

fn bound(response: &mut Response, limit: usize) -> bool {
    match response {
        Response::DocumentSymbols(items) => truncate(items, MAX_RESULTS),
        Response::WorkspaceSymbols(items) => truncate(items, limit),
        Response::Definition(items) => truncate(items, MAX_RESULTS),
        Response::References(items) => truncate(items, MAX_RESULTS),
        Response::Completion(list) => list.incomplete,
        _ => false,
    }
}

fn exactness(response: &Response) -> Exactness {
    match response {
        Response::DocumentSymbols(items) => items.iter().map(|item| item.exactness).max(),
        Response::WorkspaceSymbols(items) | Response::Definition(items) => {
            items.iter().map(|item| item.exactness).max()
        }
        Response::References(items) => items.iter().map(|item| item.exactness).max(),
        Response::Completion(list) => list.items.iter().map(|item| item.exactness).max(),
        Response::Hover(Some(hover)) => hover.symbols.iter().map(|item| item.exactness).max(),
        _ => None,
    }
    .unwrap_or(Exactness::Exact)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use test_case::test_case;

    use super::holds_scratch_or_temp;

    const SCRATCH: &str = "/caudra-intel-test/tmp/caudra";
    const TEMP: &str = "/caudra-intel-test/tmp/caudra/session";

    #[test_case("/caudra-intel-test/tmp/caudra", true; "the_scratch_root")]
    #[test_case("/caudra-intel-test/tmp/caudra/project/src", true; "inside_scratch")]
    #[test_case("/caudra-intel-test/tmp", true; "above_scratch_and_temp")]
    #[test_case("/caudra-intel-test", true; "the_whole_disk")]
    #[test_case("/caudra-intel-test/tmp/elsewhere", false; "beside_scratch")]
    #[test_case("/caudra-intel-test/work/repo", false; "a_checkout")]
    fn a_root_that_holds_or_lies_in_scratch_is_skipped(root: &str, skipped: bool) {
        assert_eq!(
            holds_scratch_or_temp(Path::new(root), Some(Path::new(SCRATCH)), Path::new(TEMP)),
            skipped
        );
    }

    #[test_case("/caudra-intel-test/temp", true; "the_temp_directory")]
    #[test_case("/caudra-intel-test", true; "above_the_temp_directory")]
    #[test_case("/caudra-intel-test/temp/project", false; "a_project_in_the_temp_directory")]
    fn a_root_that_holds_the_temp_directory_is_skipped(root: &str, skipped: bool) {
        assert_eq!(
            holds_scratch_or_temp(Path::new(root), None, Path::new("/caudra-intel-test/temp")),
            skipped
        );
    }
}
