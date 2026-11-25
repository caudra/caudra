//! Workbooks as the web viewer's engine loads them: a worktree's `.xlsx` file, or a version a
//! `sheet` call stored, converted to IronCalc's own encoding off the async runtime under the
//! `sheet` module's bounds.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use caudra_agent::code::sheet::{Book, SheetError};
use http::header::{CACHE_CONTROL, CONTENT_TYPE};
use http::{HeaderName, StatusCode};

use super::files::{FileQuery, hash, require_file};
use super::{Access, ApiError, run};
use crate::node::NodeState;
use crate::routes::NO_STORE;

/// The sha256 of the `.xlsx` bytes a reply converted, which a viewer compares with the version
/// it expects.
pub(crate) const SHEET_HASH_HEADER: HeaderName = HeaderName::from_static("x-caudra-sheet-hash");
/// The workbook's features the engine leaves out, such as `charts, pivot tables`, empty for none.
pub(crate) const SHEET_DROPPED_HEADER: HeaderName =
    HeaderName::from_static("x-caudra-sheet-dropped");
const ENGINE_TYPE: &str = "application/octet-stream";
const DROPPED_SEPARATOR: &str = ", ";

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

/// `xlsx` in the engine's encoding, once it passed the bounds. Blocks.
pub(crate) fn convert(xlsx: &[u8]) -> Result<Converted, SheetError> {
    let book = Book::load(xlsx)?;
    Ok(Converted {
        bytes: book.to_bytes(),
        hash: hash(xlsx),
        dropped: book.dropped().join(DROPPED_SEPARATOR),
    })
}

/// How a workbook the engine refused answers: past a bound, or not a workbook it reads.
pub(crate) fn refusal_status(error: &SheetError) -> StatusCode {
    match error {
        SheetError::TooLarge { .. }
        | SheetError::Unpacked
        | SheetError::TooManyParts
        | SheetError::TooManyCells => StatusCode::PAYLOAD_TOO_LARGE,
        SheetError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    }
}

pub(super) async fn sheet(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
) -> Result<Converted, ApiError> {
    run(state, id, Access::Read, move |root, _| {
        require_file(root, &query.path, query.include_ignored)?;
        let bytes = root.read(&query.path)?;
        convert(&bytes).map_err(|error| ApiError::new(refusal_status(&error), error))
    })
    .await
}
