//! What a viewer streams past the 8 MiB a read holds: a PDF, audio or video
//! file's type, length and version, then that version's bytes in the ranges
//! the viewer asks for, and any file's SHA-256 at a version. A version is read
//! from the file's metadata, so a rewrite that keeps the length within one
//! timestamp tick goes unseen, and a range already streaming when the file
//! changes can hold bytes of both.

use std::fs::{File, Metadata};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use caudra_files::fs::confined::{self, Root};
use caudra_files::fs::digest::{self, HashError, Version};
use http::header::{CACHE_CONTROL, CONTENT_LENGTH, ETAG, X_CONTENT_TYPE_OPTIONS};
use http::{HeaderMap, HeaderValue, StatusCode};
use serde::{Deserialize, Serialize};

use super::files::{FileQuery, require_file, sniffed};
use super::{Access, ApiError, run};
use crate::auth::Principal;
use crate::link::spawn_blocking;
use crate::media::{self, Kind};
use crate::node::NodeState;
use crate::routes::NO_SNIFF;

pub(super) const VERSION_FIELD: &str = "v";
pub(super) const MAX_HASHED_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const HASH_DEADLINE: Duration = Duration::from_secs(120);
pub(super) const NO_STORE: &str = "no-store";
pub(super) const CHANGED: &str = "The file changed after this version of it was read";
pub(super) const NO_VERSION: &str = "Name the file's version in v";
pub(super) const NOT_STREAMED: &str = "Only a PDF, audio or video streams to the browser";
pub(super) const TOO_LARGE_TO_HASH: &str = "Files over 4 GiB are not hashed";
const HASH_TIMED_OUT: &str = "Hashing the file took longer than 2 minutes";

#[derive(Deserialize)]
pub(super) struct VersionQuery {
    pub v: Option<String>,
}

#[derive(Serialize)]
pub(super) struct VersionHash {
    version: Version,
    bytes: u64,
    sha256: String,
}

impl From<HashError> for ApiError {
    fn from(error: HashError) -> Self {
        match error {
            HashError::TooLarge(_) => Self::new(StatusCode::PAYLOAD_TOO_LARGE, TOO_LARGE_TO_HASH),
            HashError::TimedOut => Self::new(StatusCode::SERVICE_UNAVAILABLE, HASH_TIMED_OUT),
            HashError::Stopped => StatusCode::UNAUTHORIZED.into(),
            HashError::Io(error) => confined::Error::from(error).into(),
        }
    }
}

/// The type, length and version of the PDF, audio or video file `query`
/// names, as the headers of a reply to `HEAD`.
pub(super) async fn probe(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
) -> Result<Response, ApiError> {
    let (_, metadata, kind) = run(state, id, Access::Read, move |root, _| {
        streamed(root, &query)
    })
    .await?;
    let mut response = described(
        StatusCode::OK.into_response(),
        kind,
        &Version::of(&metadata),
    )?;
    response
        .headers_mut()
        .insert(CONTENT_LENGTH, HeaderValue::from(metadata.len()));
    Ok(response)
}

/// The PDF, audio or video file `query` names, in the range `headers` ask
/// for, while it is at the version `v` names. The reply ends when the caller
/// signs out.
pub(super) async fn preview(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Extension(holder): Extension<Principal>,
    Query(query): Query<FileQuery>,
    Query(version): Query<VersionQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let expected = version.v.ok_or_else(|| ApiError::bad(NO_VERSION))?;
    let closed = state.auth.closer(&holder).ok_or(StatusCode::UNAUTHORIZED)?;
    let (file, metadata, kind) = run(state, id, Access::Read, move |root, _| {
        let streamed = streamed(root, &query)?;
        at_version(&streamed.1, &expected)?;
        Ok(streamed)
    })
    .await?;
    let version = Version::of(&metadata);
    let response = media::ranged(
        file,
        metadata.len(),
        Some(&tag(&version)),
        &headers,
        closed.cancelled_owned(),
    )
    .await?;
    described(response, kind, &version)
}

/// The SHA-256 of the file `query` names at the version `v` names, which it
/// must hold before and after hashing. The hash runs once the worktree is
/// free again, and stops when the caller goes away or signs out.
pub(super) async fn hash(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Extension(holder): Extension<Principal>,
    Query(query): Query<FileQuery>,
    Query(version): Query<VersionQuery>,
) -> Result<Response, ApiError> {
    let deadline = Instant::now() + HASH_DEADLINE;
    let expected = version.v.ok_or_else(|| ApiError::bad(NO_VERSION))?;
    let stop = state
        .auth
        .closer(&holder)
        .ok_or(StatusCode::UNAUTHORIZED)?
        .child_token();
    let _stop_when_gone = stop.clone().drop_guard();
    let (file, expected) = run(state, id, Access::Read, move |root, _| {
        require_file(root, &query.path, query.include_ignored)?;
        let file = root.open(&query.path)?;
        let metadata = file.metadata().map_err(confined::Error::from)?;
        at_version(&metadata, &expected)?;
        if metadata.len() > MAX_HASHED_BYTES {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                TOO_LARGE_TO_HASH,
            ));
        }
        Ok((file, expected))
    })
    .await?;
    let reply = spawn_blocking(move || -> Result<VersionHash, ApiError> {
        let hashed = digest::sha256(&file, MAX_HASHED_BYTES, deadline, || stop.is_cancelled())?;
        let metadata = file.metadata().map_err(confined::Error::from)?;
        at_version(&metadata, &expected)?;
        Ok(VersionHash {
            version: Version::of(&metadata),
            bytes: hashed.bytes,
            sha256: hashed.sha256,
        })
    })
    .await
    .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))??;
    Ok(([(CACHE_CONTROL, NO_STORE)], Json(reply)).into_response())
}

/// 412 unless `metadata` is of the version `expected` names.
pub(super) fn at_version(metadata: &Metadata, expected: &str) -> Result<(), ApiError> {
    if Version::of(metadata).as_str() != expected {
        return Err(ApiError::new(StatusCode::PRECONDITION_FAILED, CHANGED));
    }
    Ok(())
}

/// The PDF, audio or video file `query` names, open at its start.
fn streamed(root: &Root, query: &FileQuery) -> Result<(File, Metadata, Kind), ApiError> {
    sniffed(
        root,
        query,
        |kind| kind == media::PDF_KIND || media::playable(kind),
        NOT_STREAMED,
    )
}

/// `response` with what every preview reply carries: the sniffed type, the
/// version as the entity tag, no copy kept, and the media sandbox.
fn described(response: Response, kind: Kind, version: &Version) -> Result<Response, ApiError> {
    let mut response = media::playback(response, kind);
    let headers = response.headers_mut();
    headers.insert(
        ETAG,
        HeaderValue::from_str(&tag(version)).map_err(ApiError::bad)?,
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static(NO_SNIFF));
    Ok(response)
}

fn tag(version: &Version) -> String {
    format!("\"{}\"", version.as_str())
}
