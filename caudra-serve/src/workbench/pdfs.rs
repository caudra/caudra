//! The visual diff of two PDFs a viewer already holds, such as the sides of a git diff or of two
//! files compared: pages aligned by their text with each side's size, each pair's text changes,
//! and boxes around the areas that changed, in points from the page's top-left corner as
//! displayed. The PDF engine's bounded child process compares them, off the async runtime and
//! with no claim on a worktree, and bounds the text changes. Nothing is stored.
//!
//! A request's body is the old PDF's bytes, as many as `old_bytes` says, then the new PDF's.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Query, Request};
use caudra_agent::code::pdf::engine::{Engine, PdfEngineError};
use caudra_pdf::{Diff, DiffOptions, PdfError};
use futures_util::StreamExt;
use http::StatusCode;
use http::header::CONTENT_LENGTH;
use serde::Deserialize;
use tokio::sync::Semaphore;
use tokio::task::JoinError;
use tokio::time::timeout;

use super::ApiError;
use super::sheets::{BODY_DEADLINE, blocking_with};

const MEBIBYTE: u64 = 1024 * 1024;
/// The most bytes either side may hold, as many as the Typst preview's PDF.
pub(super) const MAX_SIDE_BYTES: u64 = 64 * MEBIBYTE;
/// The diffs that hold their bodies at once: as many as the PDF engines this process runs.
pub(super) const MAX_DIFFS: usize = 2;
const DIFF_WAIT: Duration = Duration::from_secs(5);
/// How far into a file its `%PDF-` header may start, as readers allow.
const HEADER_REACH: usize = 1024;
const PDF_HEADER: &[u8] = b"%PDF-";
pub(super) const DIFFS_BUSY: &str = "Too many PDFs are being compared. Try again in a moment";
pub(super) const BODY_TOO_SLOW: &str = "The PDFs took too long to arrive. Try again";
const BODY_CUT: &str = "The PDFs did not arrive whole. Try again";
pub(super) const OLD_PAST_BODY: &str = "The request holds fewer bytes than its old PDF";
pub(super) const OLD_NOT_PDF: &str = "Before: the file is not a PDF";
pub(super) const NEW_NOT_PDF: &str = "After: the file is not a PDF";
pub(super) const NOT_COMPARED: &str = "The PDFs could not be compared";
const DIFF_FAILED: &str =
    "The PDFs could not be compared. Try again, and see the server log if it keeps failing";
pub(super) const TOO_COMPLEX: &str = "These PDFs are too large or complex to compare here";

static DIFFS: Semaphore = Semaphore::const_new(MAX_DIFFS);

#[derive(Deserialize)]
pub(super) struct DiffQuery {
    /// How many of the body's bytes are the old PDF.
    old_bytes: u64,
}

/// Set once the request ends, as when the client leaves, which stops a comparison still running
/// for it.
#[derive(Default)]
struct Ended(Arc<AtomicBool>);

impl Drop for Ended {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// What changed from the old PDF to the new one. A body declared past the bounds is refused
/// unread. The rest wait no longer than [`DIFF_WAIT`] for one of [`MAX_DIFFS`] places, so a burst
/// of diffs never holds more bodies than that, and must arrive within [`BODY_DEADLINE`].
pub(super) async fn diff(
    Query(DiffQuery { old_bytes }): Query<DiffQuery>,
    request: Request,
) -> Result<Json<Diff>, ApiError> {
    if old_bytes > MAX_SIDE_BYTES {
        return Err(too_large());
    }
    let limit = old_bytes + MAX_SIDE_BYTES;
    let declared = request
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok());
    match declared {
        Some(size) if size < old_bytes => return Err(ApiError::bad(OLD_PAST_BODY)),
        Some(size) if size > limit => return Err(too_large()),
        _ => {}
    }
    let permit = timeout(DIFF_WAIT, DIFFS.acquire())
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, DIFFS_BUSY))?;
    let body = timeout(BODY_DEADLINE, bounded_body(request.into_body(), limit))
        .await
        .map_err(|_| ApiError::new(StatusCode::REQUEST_TIMEOUT, BODY_TOO_SLOW))??;
    let split = usize::try_from(old_bytes)
        .ok()
        .filter(|&split| split <= body.len())
        .ok_or_else(|| ApiError::bad(OLD_PAST_BODY))?;
    let (old, new) = body.split_at(split);
    for (side, refusal) in [(old, OLD_NOT_PDF), (new, NEW_NOT_PDF)] {
        if !has_pdf_header(side) {
            return Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, refusal));
        }
    }
    let ended = Ended::default();
    let stopped = Arc::clone(&ended.0);
    let diff = blocking_with(permit, move || {
        let (old, new) = body.split_at(split);
        let stop = || stopped.load(Ordering::Relaxed);
        Engine::current()
            .place(&stop)?
            .diff(old, new, DiffOptions::default(), &stop)
    })
    .await
    .map_err(failed)?
    .map_err(refused)?;
    Ok(Json(diff))
}

/// `body` whole, refused once it passes `limit` bytes.
async fn bounded_body(body: Body, limit: u64) -> Result<Vec<u8>, ApiError> {
    let mut stream = body.into_data_stream();
    let mut read = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk: Bytes = chunk.map_err(|_| ApiError::bad(BODY_CUT))?;
        if chunk.len() as u64 > limit - read.len() as u64 {
            return Err(too_large());
        }
        read.extend_from_slice(&chunk);
    }
    Ok(read)
}

fn has_pdf_header(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(HEADER_REACH)]
        .windows(PDF_HEADER.len())
        .any(|window| window == PDF_HEADER)
}

fn too_large() -> ApiError {
    ApiError::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        format!(
            "{NOT_COMPARED}: each PDF may hold at most {} MiB",
            MAX_SIDE_BYTES / MEBIBYTE
        ),
    )
}

pub(super) fn refused(error: PdfEngineError) -> ApiError {
    let status = match &error {
        PdfEngineError::Busy | PdfEngineError::Restart => StatusCode::SERVICE_UNAVAILABLE,
        PdfEngineError::EngineFailed(_) => {
            tracing::error!(%error, "two PDFs could not be compared");
            return ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, DIFF_FAILED);
        }
        PdfEngineError::TooLarge { .. } | PdfEngineError::Pdf(PdfError::TooLarge { .. }) => {
            StatusCode::PAYLOAD_TOO_LARGE
        }
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    let advice = match error.over_a_limit() {
        true => format!(". {TOO_COMPLEX}"),
        false => String::new(),
    };
    ApiError::new(status, format!("{NOT_COMPARED}: {error}{advice}"))
}

fn failed(error: JoinError) -> ApiError {
    tracing::error!(%error, "a PDF comparison stopped");
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, DIFF_FAILED)
}
