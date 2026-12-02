//! Workbooks as the web viewer's engine loads and saves them: a worktree's `.xlsx` file, or a
//! version a `sheet` call stored, converted to and from IronCalc's own encoding off the async
//! runtime by the `sheet` module's engine, under its bounds and limits.

use std::fmt::Display;
use std::fs;
use std::io::ErrorKind;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, Request, State};
use axum::response::{IntoResponse, Response};
use caudra_agent::code::sheet::book::CellNumber;
use caudra_agent::code::sheet::engine::Engine;
use caudra_agent::code::sheet::{SheetError, require_xlsx, within_bound};
use caudra_agent::media_diff::SummaryError;
use caudra_files::fs::confined::{self, Root};
use futures_util::StreamExt;
use http::header::{CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE};
use http::{HeaderName, StatusCode};
use serde::Deserialize;
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio::task::{JoinError, JoinHandle};
use tokio::time::timeout;
use url::form_urlencoded;

use super::files::{EMPTY_PATH, FileQuery, HashReply, STALE, hash, require_file};
use super::{Access, ApiError, run, run_busy_as};
use crate::link::spawn_blocking;
use crate::node::NodeState;
use crate::routes::NO_STORE;

/// The sha256 of the `.xlsx` bytes a reply converted or a save wrote, which a viewer compares
/// with the version it expects.
pub(crate) const SHEET_HASH_HEADER: HeaderName = HeaderName::from_static("x-caudra-sheet-hash");
/// The workbook's features the engine leaves out, such as `charts, pivot tables`, empty for none.
pub(crate) const SHEET_DROPPED_HEADER: HeaderName =
    HeaderName::from_static("x-caudra-sheet-dropped");
/// Why a save of the workbook would be refused, form-encoded, empty when it would not: a formula
/// a save would write past Excel's limits.
pub(crate) const SHEET_SAVE_REFUSED_HEADER: HeaderName =
    HeaderName::from_static("x-caudra-sheet-save-refused");
/// Why the encoding is a read-only copy, form-encoded, empty when it is not: what the copy holds
/// as values in place of formulas past what the viewer's engine takes.
pub(crate) const SHEET_READ_ONLY_HEADER: HeaderName =
    HeaderName::from_static("x-caudra-sheet-read-only");
/// How many cells' exact numbers follow the encoding in the reply's body, each as its sheet's
/// index, row, and column as little-endian 32-bit integers, then the number's 64 bits.
pub(crate) const SHEET_NUMBERS_HEADER: HeaderName =
    HeaderName::from_static("x-caudra-sheet-numbers");
const ENGINE_TYPE: &str = "application/octet-stream";
const DROPPED_SEPARATOR: &str = ", ";
pub(super) const LOSSY: &str =
    "The save would drop features the viewer cannot keep, so it wrote nothing:";
pub(super) const TAKEN: &str = "A file is already at this path, so the save wrote nothing";
/// The conversions of bytes a viewer sends that hold their body at once: both sides of two diffs.
pub(crate) const MAX_CONVERSIONS: usize = 4;
pub(crate) const CONVERSION_WAIT: Duration = Duration::from_secs(5);
pub(crate) const CONVERSIONS_BUSY: &str =
    "Too many workbooks are converting. Try again in a moment";
/// How long an admitted conversion's body may take to arrive whole, so a slow upload never keeps
/// one of [`CONVERSIONS`].
pub(super) const BODY_DEADLINE: Duration = match cfg!(test) {
    true => Duration::from_secs(1),
    false => Duration::from_secs(30),
};
pub(super) const BODY_TOO_SLOW: &str = "The workbook took too long to arrive. Try again";
pub(super) const BODY_CUT: &str = "The workbook did not arrive whole. Try again";
pub(crate) const WORKBOOK_FAILED: &str = "The workbook could not be converted or saved. Try again, and see the server log if it keeps failing";

pub(crate) static CONVERSIONS: Semaphore = Semaphore::const_new(MAX_CONVERSIONS);

/// A workbook in the engine's encoding. Never cached: a file changes in place, and the encoding
/// of a stored version changes with the engine.
pub(crate) struct Converted {
    bytes: Vec<u8>,
    hash: String,
    dropped: String,
    save_refused: String,
    read_only: String,
    numbers: Vec<CellNumber>,
}

impl IntoResponse for Converted {
    fn into_response(self) -> Response {
        let mut body = self.bytes;
        for number in &self.numbers {
            body.extend_from_slice(&number.sheet.to_le_bytes());
            body.extend_from_slice(&number.row.to_le_bytes());
            body.extend_from_slice(&number.column.to_le_bytes());
            body.extend_from_slice(&number.value.to_le_bytes());
        }
        (
            [
                (CONTENT_TYPE, ENGINE_TYPE.to_owned()),
                (CACHE_CONTROL, NO_STORE.to_owned()),
                (SHEET_HASH_HEADER, self.hash),
                (SHEET_DROPPED_HEADER, self.dropped),
                (SHEET_SAVE_REFUSED_HEADER, self.save_refused),
                (SHEET_READ_ONLY_HEADER, self.read_only),
                (SHEET_NUMBERS_HEADER, self.numbers.len().to_string()),
            ],
            body,
        )
            .into_response()
    }
}

#[derive(Clone, Deserialize)]
pub(super) struct SaveQuery {
    path: String,
    /// The hash of the `.xlsx` file the viewer loaded, which the save replaces. Without one, the
    /// save makes a new file.
    expected_hash: Option<String>,
}

/// What a viewer asks of a conversion: the exact number of each cell that holds one, as a diff
/// compares them.
#[derive(Deserialize)]
pub(super) struct ConvertQuery {
    #[serde(default)]
    numbers: bool,
}

/// `xlsx` in the engine's encoding, once it passed the bounds, with the exact number of each cell
/// that holds one when `numbers` asks. Blocks.
pub(crate) fn convert(xlsx: &[u8], numbers: bool) -> Result<Converted, SheetError> {
    let opened = Engine::current().open(xlsx, numbers)?;
    Ok(Converted {
        bytes: opened.encoded,
        hash: hash(xlsx),
        dropped: opened.dropped.join(DROPPED_SEPARATOR),
        save_refused: opened
            .save_refused
            .map(|refusal| form_encoded(&refusal.to_string()))
            .unwrap_or_default(),
        read_only: opened
            .read_only
            .as_deref()
            .map(form_encoded)
            .unwrap_or_default(),
        numbers: opened.numbers,
    })
}

/// `text` as a header carries it.
fn form_encoded(text: &str) -> String {
    form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

/// How a workbook the engine refused answers: past a bound or a limit, not a workbook it reads,
/// an engine that failed, or engines a later try may find: free ones, or ones of this build
/// after a restart.
fn refusal_status(error: &SheetError) -> StatusCode {
    match error {
        SheetError::TooLarge { .. }
        | SheetError::Unpacked
        | SheetError::TooManyParts
        | SheetError::TooManyCells
        | SheetError::FormulaTooLong(_)
        | SheetError::FormulaWrittenTooLong { .. }
        | SheetError::FormulaTooDeep(_)
        | SheetError::TimeLimit(_)
        | SheetError::MemoryLimit(_)
        | SheetError::StackOverflow => StatusCode::PAYLOAD_TOO_LARGE,
        SheetError::ViewerReadOnly(_) => StatusCode::CONFLICT,
        SheetError::Io(_) | SheetError::EngineFailed(_) => StatusCode::INTERNAL_SERVER_ERROR,
        SheetError::Busy | SheetError::Restart => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    }
}

/// How a workbook the engine refused answers, and why: past a bound or a limit, or not a workbook
/// it reads, in the engine's words, but for a read, a write or an engine that failed only that it
/// failed, with the cause in the log.
pub(crate) fn refusal(error: &SheetError) -> (StatusCode, String) {
    match refusal_status(error) {
        StatusCode::INTERNAL_SERVER_ERROR => failure(error),
        status => (status, error.to_string()),
    }
}

/// How a summary of two versions that could not be compared answers, and why: past a bound or a
/// limit, or a side that is no drawing, workbook or graph the engine reads.
pub(crate) fn summary_refusal(error: &SummaryError) -> (StatusCode, String) {
    match error {
        SummaryError::Sheet(error) => refusal(error),
        SummaryError::TooLarge { .. } => (StatusCode::PAYLOAD_TOO_LARGE, error.to_string()),
        SummaryError::NotDrawing { .. } | SummaryError::NotGraph { .. } => {
            (StatusCode::UNPROCESSABLE_ENTITY, error.to_string())
        }
    }
}

fn failure(error: &dyn Display) -> (StatusCode, String) {
    tracing::error!(%error, "a workbook could not be converted or saved");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        WORKBOOK_FAILED.to_owned(),
    )
}

fn refused(error: SheetError) -> ApiError {
    let (status, message) = refusal(&error);
    ApiError::new(status, message)
}

pub(super) fn failed(error: JoinError) -> ApiError {
    let (status, message) = failure(&error);
    ApiError::new(status, message)
}

/// The workbook at `path` in the engine's encoding, converted once the read let go of the
/// worktree, so a save never waits on the engine.
pub(super) async fn sheet(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
) -> Result<Converted, ApiError> {
    let bytes = run(state, id, Access::Read, move |root, _| {
        require_file(root, &query.path)?;
        Ok(root.read(&query.path)?)
    })
    .await?;
    spawn_blocking(move || convert(&bytes, false))
        .await
        .map_err(failed)?
        .map_err(refused)
}

/// The `.xlsx` bytes a viewer already holds, such as a side of a diff, in the engine's encoding,
/// under the bounds and limits a worktree's workbook opens under. Nothing is stored. A body
/// declared past the workbook bound is refused unread. The rest wait no longer than
/// [`CONVERSION_WAIT`] for one of [`CONVERSIONS`], so a burst of uploads never holds more than that
/// many bodies or queues more blocking work, and must arrive within [`BODY_DEADLINE`]. The
/// conversion keeps its slot until the engine is done with the body, even when the page is gone.
pub(super) async fn convert_bytes(
    Query(query): Query<ConvertQuery>,
    request: Request,
) -> Result<Converted, ApiError> {
    let declared = request
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok());
    if let Some(size) = declared {
        within_bound(size).map_err(refused)?;
    }
    let permit = timeout(CONVERSION_WAIT, CONVERSIONS.acquire())
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, CONVERSIONS_BUSY))?;
    let body = timeout(BODY_DEADLINE, bounded_body(request.into_body()))
        .await
        .map_err(|_| ApiError::new(StatusCode::REQUEST_TIMEOUT, BODY_TOO_SLOW))??;
    blocking_with(permit, move || convert(&body, query.numbers))
        .await
        .map_err(failed)?
        .map_err(refused)
}

/// `body` whole, refused once it passes the workbook bound.
async fn bounded_body(body: Body) -> Result<Vec<u8>, ApiError> {
    let mut stream = body.into_data_stream();
    let mut read = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk: Bytes = chunk.map_err(|_| ApiError::bad(BODY_CUT))?;
        read.extend_from_slice(&chunk);
        within_bound(read.len() as u64).map_err(refused)?;
    }
    Ok(read)
}

/// `work` run off the async runtime with `permit` held until it returns, however long the caller
/// waits for it.
pub(crate) fn blocking_with<R: Send + 'static>(
    permit: SemaphorePermit<'static>,
    work: impl FnOnce() -> R + Send + 'static,
) -> JoinHandle<R> {
    spawn_blocking(move || {
        let _permit = permit;
        work()
    })
}

/// Saves the workbook a viewer sends in the engine's encoding as the `.xlsx` file at `path`:
/// over the file whose hash is `expected_hash`, unless the file has features the engine drops or
/// formulas past what the viewer's engine takes, or, without one, as a new file and the folders
/// above it, never replacing an entry there. It checks the file first, runs the engine's jobs
/// with no claim on the worktree, and writes only while the file still holds the bytes it read.
/// A worktree still busy after the wait answers 503, which the viewer retries, where other routes
/// answer 409.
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
    let checked = query.clone();
    let original = run_busy_as(
        Arc::clone(&state),
        id.clone(),
        Access::Read,
        StatusCode::SERVICE_UNAVAILABLE,
        move |root, _| replaced(root, &checked),
    )
    .await?;
    let (xlsx, original) = spawn_blocking(move || {
        let engine = Engine::current();
        if let Some(original) = &original {
            let dropped = engine.replace(original).map_err(refused)?;
            if !dropped.is_empty() {
                let features = dropped.join(DROPPED_SEPARATOR);
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    format!("{LOSSY} {features}"),
                ));
            }
        }
        let xlsx = engine.save(&body).map_err(refused)?;
        Ok((xlsx, original))
    })
    .await
    .map_err(failed)??;
    run_busy_as(
        state,
        id,
        Access::Write,
        StatusCode::SERVICE_UNAVAILABLE,
        move |root, _| {
            let status = match &original {
                Some(original) => {
                    root.replace_bytes(&query.path, &xlsx, original)?;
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
        },
    )
    .await
}

/// The file a save replaces once it holds the version the viewer loaded, or none for a save that
/// makes a new file where nothing is, below folders it may still have to make. Blocks.
fn replaced(root: &Root, query: &SaveQuery) -> Result<Option<Vec<u8>>, ApiError> {
    let Some(expected) = &query.expected_hash else {
        return match fs::symlink_metadata(root.entry_path(&query.path)?) {
            Ok(_) => Err(ApiError::new(StatusCode::CONFLICT, TAKEN)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(confined::Error::Io(error).into()),
        };
    };
    require_file(root, &query.path)?;
    let original = root.read(&query.path)?;
    if hash(&original) != *expected {
        return Err(ApiError::new(StatusCode::PRECONDITION_FAILED, STALE));
    }
    Ok(Some(original))
}
