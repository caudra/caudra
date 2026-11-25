//! Workbooks as the web viewer's engine loads and saves them: a worktree's `.xlsx` file, or a
//! version a `sheet` call stored, converted to and from IronCalc's own encoding off the async
//! runtime by the `sheet` module's engine, under its bounds and limits.

use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use caudra_agent::code::sheet::engine::Engine;
use caudra_agent::code::sheet::{SheetError, archive, require_xlsx};
use http::header::{CACHE_CONTROL, CONTENT_TYPE};
use http::{HeaderName, StatusCode};
use serde::Deserialize;

use super::files::{EMPTY_PATH, FileQuery, HashReply, STALE, hash, require_file};
use super::{Access, ApiError, run};
use crate::link::spawn_blocking;
use crate::node::NodeState;
use crate::routes::NO_STORE;

/// The sha256 of the `.xlsx` bytes a reply converted or a save wrote, which a viewer compares
/// with the version it expects.
pub(crate) const SHEET_HASH_HEADER: HeaderName = HeaderName::from_static("x-caudra-sheet-hash");
/// The workbook's features the engine leaves out, such as `charts, pivot tables`, empty for none.
pub(crate) const SHEET_DROPPED_HEADER: HeaderName =
    HeaderName::from_static("x-caudra-sheet-dropped");
const ENGINE_TYPE: &str = "application/octet-stream";
const DROPPED_SEPARATOR: &str = ", ";
pub(super) const LOSSY: &str =
    "The save would drop features the viewer cannot keep, so it wrote nothing:";

/// A workbook in the engine's encoding. Never cached: a file changes in place, and the encoding
/// of a stored version changes with the engine.
pub(crate) struct Converted {
    bytes: Vec<u8>,
    hash: String,
    dropped: String,
}

impl IntoResponse for Converted {
    fn into_response(self) -> Response {
        (
            [
                (CONTENT_TYPE, ENGINE_TYPE.to_owned()),
                (CACHE_CONTROL, NO_STORE.to_owned()),
                (SHEET_HASH_HEADER, self.hash),
                (SHEET_DROPPED_HEADER, self.dropped),
            ],
            self.bytes,
        )
            .into_response()
    }
}

#[derive(Deserialize)]
pub(super) struct SaveQuery {
    path: String,
    /// The hash of the `.xlsx` file the viewer loaded, which the save replaces. Without one, the
    /// save makes a new file.
    expected_hash: Option<String>,
    #[serde(default)]
    include_ignored: bool,
}

/// `xlsx` in the engine's encoding, once it passed the bounds. Blocks.
pub(crate) fn convert(xlsx: &[u8]) -> Result<Converted, SheetError> {
    let opened = Engine::current().open(xlsx)?;
    Ok(Converted {
        bytes: opened.encoded,
        hash: hash(xlsx),
        dropped: opened.dropped.join(DROPPED_SEPARATOR),
    })
}

/// How a workbook the engine refused answers: past a bound or a limit, not a workbook it reads,
/// an engine that failed, or engines a later try may find: free ones, or ones of this build
/// after a restart.
pub(crate) fn refusal_status(error: &SheetError) -> StatusCode {
    match error {
        SheetError::TooLarge { .. }
        | SheetError::Unpacked
        | SheetError::TooManyParts
        | SheetError::TooManyCells
        | SheetError::FormulaTooLong(_)
        | SheetError::FormulaTooDeep(_)
        | SheetError::TimeLimit(_)
        | SheetError::MemoryLimit(_) => StatusCode::PAYLOAD_TOO_LARGE,
        SheetError::Io(_) | SheetError::EngineFailed(_) => StatusCode::INTERNAL_SERVER_ERROR,
        SheetError::Busy | SheetError::Restart => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    }
}

fn refused(error: SheetError) -> ApiError {
    ApiError::new(refusal_status(&error), error)
}

pub(super) async fn sheet(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
) -> Result<Converted, ApiError> {
    run(state, id, Access::Read, move |root, _| {
        require_file(root, &query.path, query.include_ignored)?;
        let bytes = root.read(&query.path)?;
        convert(&bytes).map_err(refused)
    })
    .await
}

/// Saves the workbook a viewer sends in the engine's encoding as the `.xlsx` file at `path`:
/// over the file whose hash is `expected_hash`, unless the file has features the engine drops,
/// or, without one, as a new file and the folders above it, never replacing an entry there.
pub(super) async fn save(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<SaveQuery>,
    body: Bytes,
) -> Result<impl IntoResponse, ApiError> {
    if query.path.is_empty() {
        return Err(ApiError::bad(EMPTY_PATH));
    }
    require_xlsx(query.path.as_ref()).map_err(refused)?;
    let xlsx = spawn_blocking(move || Engine::current().save(&body))
        .await
        .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?
        .map_err(refused)?;
    run(state, id, Access::Write, move |root, _| {
        let status = match &query.expected_hash {
            Some(expected) => {
                require_file(root, &query.path, query.include_ignored)?;
                let original = root.read(&query.path)?;
                if hash(&original) != *expected {
                    return Err(ApiError::new(StatusCode::PRECONDITION_FAILED, STALE));
                }
                let dropped = archive::inspect(&original).map_err(refused)?;
                if !dropped.is_empty() {
                    let features = dropped.join(DROPPED_SEPARATOR);
                    return Err(ApiError::new(
                        StatusCode::CONFLICT,
                        format!("{LOSSY} {features}"),
                    ));
                }
                root.replace_bytes(&query.path, &xlsx, &original)?;
                StatusCode::OK
            }
            None => {
                root.upload(&query.path, xlsx.as_slice(), false)?;
                StatusCode::CREATED
            }
        };
        let hash = hash(&xlsx);
        Ok((
            status,
            [(SHEET_HASH_HEADER, hash.clone())],
            Json(HashReply { hash }),
        ))
    })
    .await
}
