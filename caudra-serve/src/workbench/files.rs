use std::ops::Range;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use caudra_files::fs::confined::{EntryKind, MAX_FILE_BYTES, Root};
use caudra_files::quick_open::{self, MAX_MATCHES, PathMatcher};
use http::header::{
    ACCEPT_RANGES, CONTENT_RANGE, CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, IF_NONE_MATCH,
    IF_RANGE, RANGE,
};
use http::{HeaderMap, HeaderValue, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Access, ApiError, run};
use crate::routes::AppState;

const STALE: &str = "The file changed since it was read; reload it before saving";
const BINARY: &str = "Binary files cannot be edited as text";
const EMPTY_PATH: &str = "A file path is required";
const RANGE_ERROR: &str = "Request one satisfiable bytes range";
const BINARY_HEADER: &str = "x-caudra-binary";
const HASH_HEADER: &str = "x-caudra-content-hash";
const MAX_QUERY_BYTES: usize = 4096;
const QUICK_LIMIT: usize = 50;

#[derive(Default, Deserialize)]
pub(super) struct FileQuery {
    #[serde(default)]
    path: String,
    #[serde(default)]
    include_ignored: bool,
}

#[derive(Serialize)]
pub(super) struct TreeEntry {
    pub path: String,
    pub kind: EntryKind,
    pub symlink: bool,
    pub bytes: u64,
}

#[derive(Serialize)]
pub(super) struct TreeReply {
    pub entries: Vec<TreeEntry>,
    pub truncated: bool,
}

#[derive(Serialize)]
pub(super) struct HashReply {
    pub hash: String,
}

#[derive(Deserialize)]
pub(super) struct WriteRequest {
    path: String,
    contents: String,
    expected_hash: String,
    #[serde(default)]
    include_ignored: bool,
}

#[derive(Deserialize)]
pub(super) struct CreateRequest {
    path: String,
    #[serde(default)]
    directory: bool,
}

#[derive(Deserialize)]
pub(super) struct RenameRequest {
    from: String,
    to: String,
}

#[derive(Deserialize)]
pub(super) struct QuickQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    include_ignored: bool,
    #[serde(default = "quick_limit")]
    limit: usize,
}

fn quick_limit() -> usize {
    QUICK_LIMIT
}

pub(super) async fn tree(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
) -> Result<Json<TreeReply>, ApiError> {
    run(state, id, Access::Read, move |root, _| {
        let (entries, truncated) = root.tree(&query.path, query.include_ignored)?;
        Ok(Json(TreeReply {
            entries: entries
                .into_iter()
                .map(|entry| TreeEntry {
                    path: entry.path,
                    kind: entry.kind,
                    symlink: entry.symlink,
                    bytes: entry.bytes,
                })
                .collect(),
            truncated,
        }))
    })
    .await
}

pub(super) fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn binary(bytes: &[u8]) -> bool {
    bytes.contains(&0) || str::from_utf8(bytes).is_err()
}

fn content_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.starts_with(b"%PDF-") {
        "application/pdf"
    } else if binary(bytes) {
        "application/octet-stream"
    } else {
        "text/plain; charset=utf-8"
    }
}

pub(super) async fn read(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    run(state, id, Access::Read, move |root, _| {
        require_file(root, &query.path, query.include_ignored)?;
        let bytes = root.read(&query.path)?;
        let digest = hash(&bytes);
        let etag = format!("\"{digest}\"");
        let not_modified = headers
            .get(IF_NONE_MATCH)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(',')
                    .any(|tag| tag.trim().trim_start_matches("W/") == etag || tag.trim() == "*")
            });
        let mut response = if not_modified {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            let requested = headers.get(RANGE).filter(|_| {
                headers
                    .get(IF_RANGE)
                    .is_none_or(|value| value == etag.as_str())
            });
            let selected = requested.map(|value| {
                value
                    .to_str()
                    .ok()
                    .and_then(|value| byte_range(value, bytes.len()))
            });
            let mut response = match selected {
                Some(Some(range)) => {
                    let content_range =
                        format!("bytes {}-{}/{}", range.start, range.end - 1, bytes.len());
                    (
                        StatusCode::PARTIAL_CONTENT,
                        [(CONTENT_RANGE, content_range)],
                        bytes[range].to_vec(),
                    )
                        .into_response()
                }
                Some(None) => (
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    [(CONTENT_RANGE, format!("bytes */{}", bytes.len()))],
                    RANGE_ERROR,
                )
                    .into_response(),
                None => bytes.clone().into_response(),
            };
            response
                .headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static(content_type(&bytes)));
            response
        };
        let headers = response.headers_mut();
        headers.insert(ETAG, HeaderValue::from_str(&etag).map_err(ApiError::bad)?);
        headers.insert(
            HASH_HEADER,
            HeaderValue::from_str(&digest).map_err(ApiError::bad)?,
        );
        headers.insert(
            BINARY_HEADER,
            HeaderValue::from_static(if binary(&bytes) { "true" } else { "false" }),
        );
        headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        headers.insert(
            CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("sandbox; default-src 'none'"),
        );
        Ok(response)
    })
    .await
}

fn byte_range(value: &str, size: usize) -> Option<Range<usize>> {
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    if size == 0 {
        return None;
    }
    if start.is_empty() {
        let count: usize = end.parse().ok()?;
        return (count > 0).then_some(size.saturating_sub(count)..size);
    }
    let start: usize = start.parse().ok()?;
    let end = if end.is_empty() {
        size
    } else {
        end.parse::<usize>().ok()?.saturating_add(1).min(size)
    };
    (start < end && start < size).then_some(start..end)
}

fn require_file(root: &Root, path: &str, include_ignored: bool) -> Result<(), ApiError> {
    if path.is_empty() {
        return Err(ApiError::bad(EMPTY_PATH));
    }
    root.resolve(path, include_ignored)?;
    Ok(())
}

pub(super) async fn write(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(request): Json<WriteRequest>,
) -> Result<Json<HashReply>, ApiError> {
    run(state, id, Access::Write, move |root, _| {
        require_file(root, &request.path, request.include_ignored)?;
        if request.contents.len() as u64 > MAX_FILE_BYTES {
            return Err(caudra_files::fs::confined::Error::TooLarge.into());
        }
        let original = root.read(&request.path)?;
        if hash(&original) != request.expected_hash {
            return Err(ApiError::new(StatusCode::PRECONDITION_FAILED, STALE));
        }
        let expected = str::from_utf8(&original)
            .ok()
            .filter(|_| !binary(&original))
            .ok_or_else(|| ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, BINARY))?;
        if request.contents.contains('\0') {
            return Err(ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, BINARY));
        }
        root.write(&request.path, &request.contents, expected)?;
        Ok(Json(HashReply {
            hash: hash(request.contents.as_bytes()),
        }))
    })
    .await
}

pub(super) async fn create(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(request): Json<CreateRequest>,
) -> Result<StatusCode, ApiError> {
    run(state, id, Access::Write, move |root, _| {
        root.create(&request.path, request.directory)?;
        Ok(StatusCode::CREATED)
    })
    .await
}

pub(super) async fn rename(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(request): Json<RenameRequest>,
) -> Result<StatusCode, ApiError> {
    run(state, id, Access::Write, move |root, _| {
        root.rename(&request.from, &request.to)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

pub(super) async fn delete(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(request): Json<FileQuery>,
) -> Result<StatusCode, ApiError> {
    run(state, id, Access::Write, move |root, _| {
        if request.path.is_empty() {
            return Err(ApiError::bad(EMPTY_PATH));
        }
        root.entry_path(&request.path, request.include_ignored)?;
        root.delete(&request.path)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

pub(super) async fn quick_open(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<QuickQuery>,
) -> Result<Json<Vec<String>>, ApiError> {
    if query.q.len() > MAX_QUERY_BYTES {
        return Err(ApiError::bad("The query exceeds 4096 bytes"));
    }
    if query.limit == 0 || query.limit > MAX_MATCHES {
        return Err(ApiError::bad("Use a quick-open limit between 1 and 200"));
    }
    run(state, id, Access::Read, move |root, _| {
        let paths = quick_open::walk_confined(root, query.include_ignored);
        let ranked = PathMatcher::default().rank(&paths, &[], &query.q);
        Ok(Json(
            ranked
                .into_iter()
                .take(query.limit)
                .map(|index| paths[index].clone())
                .collect(),
        ))
    })
    .await
}
